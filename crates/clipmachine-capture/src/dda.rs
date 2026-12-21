//! Backend primario: DXGI Desktop Duplication.

use clipmachine_core::now_us;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};

use crate::{CaptureError, CaptureOutputDesc, CapturedFrame, GpuContext, GraphicsError, VideoCaptureSource};

pub struct DxgiCapture {
    device: ID3D11Device,
    output: IDXGIOutput,
    duplication: Option<IDXGIOutputDuplication>,
    desc: CaptureOutputDesc,
    holding: bool,
    /// La primera adquisición trae el escritorio actual aunque no haya "present".
    fresh: bool,
}

// SAFETY: interfaces COM de un device sin D3D11_CREATE_DEVICE_SINGLETHREADED;
// el valor se mueve entre hilos pero nunca se usa concurrentemente.
unsafe impl Send for DxgiCapture {}

impl DxgiCapture {
    pub fn new(gpu: &GpuContext) -> Result<Self, CaptureError> {
        let mut capture = Self {
            device: gpu.device.clone(),
            output: gpu.output.clone(),
            duplication: None,
            desc: CaptureOutputDesc {
                width: 0,
                height: 0,
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                rotation: Default::default(),
            },
            holding: false,
            fresh: true,
        };
        capture.recreate()?;
        Ok(capture)
    }

    fn is_hdr(&self) -> bool {
        self.output
            .cast::<IDXGIOutput6>()
            .and_then(|o| unsafe { o.GetDesc1() })
            .is_ok_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
    }
}

impl VideoCaptureSource for DxgiCapture {
    fn acquire_frame(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>, CaptureError> {
        self.release_frame()?;
        let dup = self.duplication.as_ref().ok_or(CaptureError::AccessLost)?;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        match unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        self.holding = true;
        // LastPresentTime == 0: solo se movió el cursor, la imagen no cambió.
        if info.LastPresentTime == 0 && !self.fresh {
            self.release_frame()?;
            return Ok(None);
        }
        self.fresh = false;
        let texture: ID3D11Texture2D = resource.ok_or(CaptureError::AccessLost)?.cast()?;
        let mut tex = Default::default();
        unsafe { texture.GetDesc(&mut tex) };
        (self.desc.width, self.desc.height, self.desc.format) = (tex.Width, tex.Height, tex.Format);
        Ok(Some(CapturedFrame {
            texture,
            capture_qpc_us: now_us(),
            is_hdr_scrgb: tex.Format == DXGI_FORMAT_R16G16B16A16_FLOAT,
        }))
    }

    fn release_frame(&mut self) -> Result<(), CaptureError> {
        if std::mem::take(&mut self.holding) {
            if let Some(dup) = &self.duplication {
                unsafe { dup.ReleaseFrame()? };
            }
        }
        Ok(())
    }

    fn recreate(&mut self) -> Result<(), CaptureError> {
        let _ = self.release_frame();
        // Solo puede existir una duplicación por salida: soltar antes de crear.
        self.duplication = None;
        self.fresh = true;
        unsafe { self.device.GetDeviceRemovedReason() }.map_err(|_| CaptureError::DeviceLost)?;
        let output: IDXGIOutput5 = self.output.cast().map_err(GraphicsError::from)?;
        // FP16 solo si el escritorio está en HDR; en SDR evitamos conversiones de DWM.
        let formats: &[_] = if self.is_hdr() {
            &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM]
        } else {
            &[DXGI_FORMAT_B8G8R8A8_UNORM]
        };
        let dup = unsafe { output.DuplicateOutput1(&self.device, 0, formats)? };
        let d = unsafe { dup.GetDesc() };
        self.desc = CaptureOutputDesc {
            width: d.ModeDesc.Width,
            height: d.ModeDesc.Height,
            format: d.ModeDesc.Format,
            rotation: d.Rotation,
        };
        self.duplication = Some(dup);
        Ok(())
    }

    fn output_desc(&self) -> CaptureOutputDesc {
        self.desc
    }
}

impl Drop for DxgiCapture {
    fn drop(&mut self) {
        let _ = self.release_frame();
    }
}
