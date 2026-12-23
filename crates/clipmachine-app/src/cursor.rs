//! Puntero del ratón. La duplicación de escritorio (DDA) entrega la imagen sin él, así que cada
//! forma de puntero se dibuja una vez con GDI, se sube a la GPU y el shader la compone en su sitio.

use clipmachine_capture::CursorSprite;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetObjectW, SelectObject, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HCURSOR, ICONINFO,
};

/// Qué puntero hay y dónde: si no cambia (ni el escritorio), el frame es el mismo que el anterior.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CursorAt {
    shape: isize,
    /// Esquina superior izquierda dentro del monitor capturado.
    pub x: i32,
    pub y: i32,
}

pub struct Cursor {
    pub at: CursorAt,
    pub sprite: CursorSprite,
}

/// Imagen de una forma de puntero y su punto activo.
type Shape = (CursorSprite, (i32, i32));

#[derive(Default)]
pub struct CursorPainter {
    /// Forma ya subida a la GPU y su punto activo; `None` si esa forma no se pudo dibujar.
    cached: Option<(isize, Option<Shape>)>,
}

impl CursorPainter {
    /// El puntero tal como está ahora, o `None` si está oculto o no se puede dibujar.
    pub fn sample(&mut self, device: &ID3D11Device, origin: (i32, i32)) -> Option<Cursor> {
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        unsafe { GetCursorInfo(&mut info) }.ok()?;
        if info.flags.0 & CURSOR_SHOWING.0 == 0 {
            return None;
        }
        let shape = info.hCursor.0 as isize;
        if self.cached.as_ref().is_none_or(|(s, _)| *s != shape) {
            let drawn = render(device, info.hCursor);
            if drawn.is_none() {
                tracing::info!("puntero: no se pudo dibujar su forma");
            }
            self.cached = Some((shape, drawn));
        }
        let (sprite, hotspot) = self.cached.as_ref()?.1.as_ref()?;
        let at = CursorAt { shape, x: info.ptScreenPos.x - origin.0 - hotspot.0, y: info.ptScreenPos.y - origin.1 - hotspot.1 };
        Some(Cursor { at, sprite: sprite.clone() })
    }
}

/// Dibuja la forma sobre negro y sobre blanco y la sube a la GPU.
fn render(device: &ID3D11Device, cursor: HCURSOR) -> Option<Shape> {
    unsafe {
        let mut icon = ICONINFO::default();
        GetIconInfo(cursor.into(), &mut icon).ok()?;
        let size_of_bitmap = |b: HBITMAP| {
            let mut bm = BITMAP::default();
            let n = GetObjectW(b.into(), size_of::<BITMAP>() as i32, Some((&raw mut bm).cast()));
            (n != 0).then_some((bm.bmWidth, bm.bmHeight))
        };
        // Los punteros monocromos no tienen bitmap de color: su máscara apila las dos mitades.
        let size = if icon.hbmColor.is_invalid() {
            size_of_bitmap(icon.hbmMask).map(|(w, h)| (w, h / 2))
        } else {
            size_of_bitmap(icon.hbmColor)
        };
        let _ = DeleteObject(icon.hbmMask.into());
        let _ = DeleteObject(icon.hbmColor.into());
        let (w, h) = size.filter(|&(w, h)| w > 0 && h > 0 && w <= 512 && h <= 512)?;

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // de arriba abajo
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dc = CreateCompatibleDC(None);
        let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bitmap.into());
        let len = w as usize * h as usize * 4;
        let draw = |background: u8| {
            std::ptr::write_bytes(bits.cast::<u8>(), background, len);
            let drawn = DrawIconEx(dc, 0, 0, cursor.into(), w, h, 0, None, DI_NORMAL).is_ok();
            let _ = GdiFlush();
            drawn.then(|| std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec())
        };
        let layers = draw(0).zip(draw(255));
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        let (black, white) = layers?;
        let sprite = CursorSprite::new(device, w as u32, h as u32, &black, &white).ok()?;
        Some((sprite, (icon.xHotspot as i32, icon.yHotspot as i32)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipmachine_capture::{create_nv12_texture, ColorAndScaleParams, ComputeProcessor, GpuContext, GpuFrameProcessor};
    use clipmachine_core::{ColorConfig, StretchMode};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;

    /// Necesita GPU NVIDIA y un puntero visible; el cursor real se coloca en (300, 300).
    #[test]
    fn pointer_is_drawn_onto_the_frame() {
        let gpu = GpuContext::for_monitor(0).expect("gpu");
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 640,
            Height: 640,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        // Fondo gris: se ven tanto las partes claras como las oscuras del puntero.
        let grey = vec![128u8; 640 * 640 * 4];
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: grey.as_ptr().cast(), SysMemPitch: 2560, SysMemSlicePitch: 0 };
        let mut frame = None;
        unsafe { gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut frame)).unwrap() };
        unsafe { SetCursorPos(300, 300).unwrap() };
        let cursor = CursorPainter::default().sample(&gpu.device, (0, 0)).expect("el puntero debería dibujarse");

        let dst = create_nv12_texture(&gpu.device, 640, 640).unwrap();
        let mut processor = ComputeProcessor::new(&gpu).unwrap();
        processor.set_cursor(Some((cursor.sprite, cursor.at.x, cursor.at.y)));
        let params = ColorAndScaleParams { color: ColorConfig::default(), stretch: StretchMode::ForceFill, rotation: Default::default() };
        processor.process_to_nv12(&frame.unwrap(), &dst, &params).unwrap();

        let mut sd = D3D11_TEXTURE2D_DESC::default();
        unsafe { dst.GetDesc(&mut sd) };
        sd.Usage = D3D11_USAGE_STAGING;
        sd.BindFlags = 0;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe {
            gpu.device.CreateTexture2D(&sd, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();
            gpu.context.CopyResource(&staging, &dst);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
            let luma = |x: usize, y: usize| *(map.pData as *const u8).add(y * map.RowPitch as usize + x);
            let background = luma(10, 10);
            let changed = (260..360).flat_map(|y| (260..360).map(move |x| (x, y))).filter(|&(x, y)| luma(x, y).abs_diff(background) > 8).count();
            gpu.context.Unmap(&staging, 0);
            assert!(changed > 20, "solo {changed} píxeles distintos cerca del puntero");
        }
    }
}
