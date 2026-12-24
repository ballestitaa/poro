//! Compute shader fusionado. Escribe directamente en los dos planos de un NV12.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;

use clipmachine_core::StretchMode;
use windows::core::{s, Interface};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_SHADER_MACRO};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};

use crate::{ColorAndScaleParams, CubeLut, GpuContext, GpuFrameProcessor, GraphicsError};

const SHADER: &str = include_str!("shader.hlsl");

#[repr(C)]
#[derive(Clone, Copy)]
struct Constants {
    dst_size: [f32; 2],
    content_min: [f32; 2],
    content_size: [f32; 2],
    rotation: u32,
    flags: u32,
    vibrance: f32,
    saturation: f32,
    inv_gamma: f32,
    contrast: f32,
    brightness: f32,
    hdr_scale: f32,
    lut_size: f32,
    pad0: f32,
    lut_min: [f32; 4],
    lut_max: [f32; 4],
    src_size: [f32; 2],
    cursor_pos: [f32; 2],
    cursor_size: [f32; 2],
    pad3: [f32; 2],
}

/// Imagen del puntero del ratón lista para que el shader la componga sobre el frame.
#[derive(Clone)]
pub struct CursorSprite {
    srv: ID3D11ShaderResourceView,
    size: (u32, u32),
}

impl CursorSprite {
    /// `black` y `white` son el puntero dibujado sobre fondo negro y sobre fondo blanco
    /// (BGRA, `width` x `height`).
    pub fn new(device: &ID3D11Device, width: u32, height: u32, black: &[u8], white: &[u8]) -> Result<Self, GraphicsError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 2,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let bytes = width as usize * height as usize * 4;
        assert!(black.len() >= bytes && white.len() >= bytes);
        let data = [black, white].map(|p| D3D11_SUBRESOURCE_DATA { pSysMem: p.as_ptr().cast(), SysMemPitch: width * 4, SysMemSlicePitch: 0 });
        let mut texture = None;
        let mut srv = None;
        unsafe {
            device.CreateTexture2D(&desc, Some(data.as_ptr()), Some(&mut texture))?;
            device.CreateShaderResourceView(&texture.expect("texture"), None, Some(&mut srv))?;
        }
        Ok(Self { srv: srv.expect("srv"), size: (width, height) })
    }
}

struct Lut {
    srv: ID3D11ShaderResourceView,
    size: u32,
    min: [f32; 3],
    max: [f32; 3],
}

pub struct ComputeProcessor {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    shader: ID3D11ComputeShader,
    /// La misma pasada sin aritmética de color.
    plain: ID3D11ComputeShader,
    /// Puntero y su esquina en el escritorio capturado.
    cursor: Option<(CursorSprite, i32, i32)>,
    constants: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    lut: Option<Lut>,
    /// Vistas cacheadas por puntero de textura (el pool es fijo y pequeño).
    targets: HashMap<usize, (ID3D11Texture2D, [Option<ID3D11UnorderedAccessView>; 2])>,
    source: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
}

// SAFETY: se usa desde un único hilo a la vez (contexto inmediato no compartido).
unsafe impl Send for ComputeProcessor {}

/// Textura NV12 del pool: destino UAV del shader y entrada registrable en NVENC.
pub fn create_nv12_texture(device: &ID3D11Device, width: u32, height: u32) -> Result<ID3D11Texture2D, GraphicsError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_UNORDERED_ACCESS.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    Ok(texture.expect("texture"))
}

fn compile(plain: bool) -> Result<Vec<u8>, GraphicsError> {
    let macros = [
        D3D_SHADER_MACRO { Name: if plain { s!("PLAIN") } else { s!("COLOR") }, Definition: s!("1") },
        D3D_SHADER_MACRO::default(),
    ];
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let bytes = |b: &ID3DBlob| unsafe {
        std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec()
    };
    let result = unsafe {
        D3DCompile(
            SHADER.as_ptr() as *const c_void,
            SHADER.len(),
            s!("shader.hlsl"),
            Some(macros.as_ptr()),
            None,
            s!("main"),
            s!("cs_5_0"),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    match (result, code) {
        (Ok(()), Some(code)) => Ok(bytes(&code)),
        (r, _) => Err(GraphicsError::Shader(
            errors.map(|e| String::from_utf8_lossy(&bytes(&e)).into_owned()).unwrap_or_else(|| format!("{r:?}")),
        )),
    }
}

impl ComputeProcessor {
    pub fn new(gpu: &GpuContext) -> Result<Self, GraphicsError> {
        let device = gpu.device.clone();
        let (bytecode, plain_code) = (compile(false)?, compile(true)?);
        let mut shader = None;
        let mut plain = None;
        let mut constants = None;
        let mut sampler = None;
        unsafe {
            device.CreateComputeShader(&bytecode, None, Some(&mut shader))?;
            device.CreateComputeShader(&plain_code, None, Some(&mut plain))?;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<Constants>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut constants),
            )?;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
        }
        Ok(Self {
            context: gpu.context.clone(),
            device,
            shader: shader.expect("shader"),
            plain: plain.expect("shader"),
            cursor: None,
            constants: constants.expect("buffer"),
            sampler: sampler.expect("sampler"),
            lut: None,
            targets: HashMap::new(),
            source: None,
        })
    }

    /// Puntero que se compone en los siguientes frames; `None` para no dibujarlo.
    pub fn set_cursor(&mut self, cursor: Option<(CursorSprite, i32, i32)>) {
        self.cursor = cursor;
    }

    /// Suelta la última superficie de origen (hay que hacerlo antes de recrear la duplicación).
    pub fn forget_source(&mut self) {
        self.source = None;
    }

    pub fn set_lut(&mut self, lut: &CubeLut) -> Result<(), GraphicsError> {
        let n = lut.size;
        let desc = D3D11_TEXTURE3D_DESC {
            Width: n,
            Height: n,
            Depth: n,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: lut.data.as_ptr() as *const c_void,
            SysMemPitch: n * 16,
            SysMemSlicePitch: n * n * 16,
        };
        let mut texture = None;
        let mut srv = None;
        unsafe {
            self.device.CreateTexture3D(&desc, Some(&data), Some(&mut texture))?;
            self.device.CreateShaderResourceView(&texture.expect("texture3d"), None, Some(&mut srv))?;
        }
        self.lut = Some(Lut { srv: srv.expect("srv"), size: n, min: lut.domain_min, max: lut.domain_max });
        Ok(())
    }

    fn plane_view(&self, tex: &ID3D11Texture2D, format: DXGI_FORMAT) -> Result<ID3D11UnorderedAccessView, GraphicsError> {
        let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 } },
        };
        let mut view = None;
        unsafe { self.device.CreateUnorderedAccessView(tex, Some(&desc), Some(&mut view))? };
        Ok(view.expect("uav"))
    }
}

impl GpuFrameProcessor for ComputeProcessor {
    fn process_to_nv12(
        &mut self,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        params: &ColorAndScaleParams,
    ) -> Result<(), GraphicsError> {
        let mut s = D3D11_TEXTURE2D_DESC::default();
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            src.GetDesc(&mut s);
            dst.GetDesc(&mut d);
        }
        if self.source.as_ref().is_none_or(|(t, _)| t.as_raw() != src.as_raw()) {
            let mut srv = None;
            unsafe { self.device.CreateShaderResourceView(src, None, Some(&mut srv))? };
            self.source = Some((src.clone(), srv.expect("srv")));
        }
        let key = dst.as_raw() as usize;
        if !self.targets.contains_key(&key) {
            let views = [
                Some(self.plane_view(dst, DXGI_FORMAT_R8_UNORM)?),
                Some(self.plane_view(dst, DXGI_FORMAT_R8G8_UNORM)?),
            ];
            self.targets.insert(key, (dst.clone(), views));
        }

        let rotation = params.rotation.0 as u32;
        let (mut sw, mut sh) = (s.Width as f32, s.Height as f32);
        if rotation == 2 || rotation == 4 {
            std::mem::swap(&mut sw, &mut sh);
        }
        let (dw, dh) = (d.Width as f32, d.Height as f32);
        let content = match params.stretch {
            StretchMode::ForceFill => [dw, dh],
            StretchMode::Letterbox => {
                let k = (dw / sw).min(dh / sh);
                [sw * k, sh * k]
            }
        };
        let c = &params.color;
        let hdr = u32::from(s.Format == DXGI_FORMAT_R16G16B16A16_FLOAT);
        let (lut_size, min, max) = self.lut.as_ref().map_or((2.0, [0.0; 3], [1.0; 3]), |l| (l.size as f32, l.min, l.max));
        let plain = hdr == 0
            && self.lut.is_none()
            && (c.vibrance, c.saturation, c.gamma, c.contrast, c.brightness) == (0.0, 1.0, 1.0, 1.0, 0.0);
        let cursor = self.cursor.as_ref().filter(|_| hdr == 0);
        let constants = Constants {
            dst_size: [dw, dh],
            content_min: [(dw - content[0]) / 2.0, (dh - content[1]) / 2.0],
            content_size: content,
            rotation,
            flags: hdr | if self.lut.is_some() { 2 } else { 0 } | if cursor.is_some() { 4 } else { 0 },
            vibrance: c.vibrance,
            saturation: c.saturation,
            inv_gamma: 1.0 / c.gamma,
            contrast: c.contrast,
            brightness: c.brightness,
            hdr_scale: 80.0 / c.hdr_sdr_white_nits,
            lut_size,
            pad0: 0.0,
            lut_min: [min[0], min[1], min[2], 0.0],
            lut_max: [max[0], max[1], max[2], 0.0],
            src_size: [sw, sh],
            cursor_pos: cursor.map_or([0.0; 2], |&(_, x, y)| [x as f32, y as f32]),
            cursor_size: cursor.map_or([1.0; 2], |(s, ..)| [s.size.0 as f32, s.size.1 as f32]),
            pad3: [0.0; 2],
        };
        let sprite = cursor.map(|(s, ..)| s.srv.clone());

        let srv = self.source.as_ref().expect("fuente").1.clone();
        let views = &self.targets[&key].1;
        let ctx = &self.context;
        unsafe {
            ctx.UpdateSubresource(&self.constants, 0, None, &constants as *const _ as *const c_void, 0, 0);
            ctx.CSSetShader(if plain { &self.plain } else { &self.shader }, None);
            ctx.CSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            ctx.CSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.CSSetShaderResources(0, Some(&[Some(srv), self.lut.as_ref().map(|l| l.srv.clone()), sprite]));
            ctx.CSSetUnorderedAccessViews(0, 2, Some(views.as_ptr()), None);
            ctx.Dispatch(d.Width.div_ceil(16), d.Height.div_ceil(16), 1);
            // Desenlazar: NVENC va a leer la textura.
            let none: [Option<ID3D11UnorderedAccessView>; 2] = [None, None];
            ctx.CSSetUnorderedAccessViews(0, 2, Some(none.as_ptr()), None);
            ctx.CSSetShaderResources(0, Some(&[None, None, None]));
        }
        Ok(())
    }

    fn load_cube_lut(&mut self, lut_path: &Path) -> Result<(), GraphicsError> {
        let text = std::fs::read_to_string(lut_path)
            .map_err(|e| GraphicsError::Lut(format!("{}: {e}", lut_path.display())))?;
        self.set_lut(&CubeLut::parse(&text)?)
    }
}
