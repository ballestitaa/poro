//! Dibuja el puntero del ratón sobre el frame. La duplicación de escritorio (DDA) entrega
//! la imagen sin cursor, así que se compone aquí con GDI sobre una copia en VRAM.

use clipmachine_capture::GpuContext;
use windows::core::Interface;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_GDI_COMPATIBLE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGISurface1;
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HCURSOR, ICONINFO,
};

#[derive(Default)]
pub struct CursorPainter {
    /// Copia del frame con el puntero encima; solo existe para fuentes BGRA de 8 bits (SDR).
    target: Option<ID3D11Texture2D>,
    size: (u32, u32),
    hotspot: Option<(isize, POINT)>,
    last_note: String,
}

impl CursorPainter {
    /// Devuelve la textura con el puntero dibujado, o `None` si no hay que dibujarlo
    /// (oculto, HDR, o fuera del monitor): entonces se usa el frame original.
    pub fn paint(&mut self, gpu: &GpuContext, frame: &ID3D11Texture2D, origin: (i32, i32)) -> Option<&ID3D11Texture2D> {
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        if let Err(e) = unsafe { GetCursorInfo(&mut info) } {
            self.note(&format!("GetCursorInfo falló: {e}"));
            return None;
        }
        if info.flags.0 & CURSOR_SHOWING.0 == 0 {
            self.note("puntero oculto");
            return None;
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { frame.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            self.note(&format!("formato de captura {:?}: sin puntero", desc.Format));
            return None;
        }
        if self.target.is_none() || self.size != (desc.Width, desc.Height) {
            let d = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32,
                ..desc
            };
            let mut tex = None;
            if let Err(e) = unsafe { gpu.device.CreateTexture2D(&d, None, Some(&mut tex)) } {
                self.note(&format!("no se pudo crear la textura del puntero: {e}"));
                return None;
            }
            self.target = tex;
            self.size = (desc.Width, desc.Height);
        }
        let hotspot = self.hotspot_of(info.hCursor);
        let x = info.ptScreenPos.x - origin.0 - hotspot.x;
        let y = info.ptScreenPos.y - origin.1 - hotspot.y;
        let target = self.target.clone()?;
        unsafe {
            gpu.context.CopyResource(&target, frame);
            let surface: IDXGISurface1 = target.cast().ok()?;
            let dc = match surface.GetDC(false) {
                Ok(dc) => dc,
                Err(e) => {
                    self.note(&format!("GetDC falló: {e}"));
                    return None;
                }
            };
            if let Err(e) = DrawIconEx(dc, x, y, info.hCursor.into(), 0, 0, 0, None, DI_NORMAL) {
                self.note(&format!("DrawIconEx falló: {e}"));
            }
            let _ = surface.ReleaseDC(None);
        }
        self.target.as_ref()
    }

    /// Registra un aviso una sola vez por mensaje distinto.
    fn note(&mut self, msg: &str) {
        if self.last_note != msg {
            tracing::info!("puntero: {msg}");
            self.last_note = msg.to_string();
        }
    }

    /// Punto activo del cursor; se recuerda mientras no cambie la forma.
    fn hotspot_of(&mut self, cursor: HCURSOR) -> POINT {
        if let Some((h, p)) = self.hotspot {
            if h == cursor.0 as isize {
                return p;
            }
        }
        let mut icon = ICONINFO::default();
        let mut p = POINT::default();
        unsafe {
            if GetIconInfo(cursor.into(), &mut icon).is_ok() {
                p = POINT { x: icon.xHotspot as i32, y: icon.yHotspot as i32 };
                let _ = DeleteObject(icon.hbmMask.into());
                let _ = DeleteObject(icon.hbmColor.into());
            }
        }
        self.hotspot = Some((cursor.0 as isize, p));
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;

    /// Necesita GPU NVIDIA y un puntero visible; el cursor real se coloca en (300, 300).
    #[test]
    fn pointer_is_drawn_onto_the_frame() {
        let gpu = GpuContext::for_monitor(0).expect("gpu");
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1000,
            Height: 1000,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let zeros = vec![0u8; 1000 * 1000 * 4];
        let init = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
            pSysMem: zeros.as_ptr().cast(),
            SysMemPitch: 4000,
            SysMemSlicePitch: 0,
        };
        let mut frame = None;
        unsafe { gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut frame)).unwrap() };
        let frame = frame.unwrap();
        unsafe { SetCursorPos(300, 300).unwrap() };
        let mut painter = CursorPainter::default();
        let out = painter.paint(&gpu, &frame, (0, 0)).expect("el puntero debería dibujarse").clone();

        let mut sd = D3D11_TEXTURE2D_DESC::default();
        unsafe { out.GetDesc(&mut sd) };
        sd.Usage = D3D11_USAGE_STAGING;
        sd.BindFlags = 0;
        sd.MiscFlags = 0;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe {
            gpu.device.CreateTexture2D(&sd, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();
            gpu.context.CopyResource(&staging, &out);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
            let mut lit = 0;
            for y in 290..340usize {
                let row = std::slice::from_raw_parts((map.pData as *const u8).add(y * map.RowPitch as usize), 4000);
                lit += row[290 * 4..340 * 4].chunks(4).filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0).count();
            }
            gpu.context.Unmap(&staging, 0);
            assert!(lit > 20, "solo {lit} píxeles dibujados cerca del puntero");
        }
    }
}
