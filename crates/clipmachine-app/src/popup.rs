//! Aviso de "clip guardado" al estilo de Medal: una tarjeta oscura arriba a la izquierda con
//! fundido, que no roba el foco, no sale en las grabaciones y al hacer clic abre el editor.
//! Es GDI puro sobre una ventana propia: no añade dependencias ni memoria en reposo.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

/// El usuario hizo clic en la tarjeta: la ventana principal abre el editor con este clip.
pub const WM_OPEN_CLIP: u32 = WM_APP + 5;

const TIMER: usize = 1;
const FADE_IN_MS: u128 = 160;
const HOLD_MS: u128 = 4200;
const FADE_OUT_MS: u128 = 450;
const MAX_ALPHA: u8 = 245;

struct Card {
    title: String,
    subtitle: String,
    clip: Option<PathBuf>,
    parent: isize,
    start: Instant,
    home: (i32, i32),
    scale: f32,
}

static CARD: Mutex<Option<Card>> = Mutex::new(None);

pub fn take_clip() -> Option<PathBuf> {
    CARD.lock().ok().and_then(|c| c.as_ref().and_then(|c| c.clip.clone()))
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Muestra la tarjeta (sustituye a la anterior si aún está visible).
pub fn show(parent: HWND, title: &str, subtitle: &str, clip: Option<PathBuf>) {
    unsafe {
        let scale = GetDpiForSystem() as f32 / 96.0;
        let (w_px, h_px) = ((380.0 * scale) as i32, (68.0 * scale) as i32);
        // Arriba a la derecha, a la altura de la barra de título.
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let home = (screen_w - w_px - (24.0 * scale) as i32, (72.0 * scale) as i32);
        if let Ok(mut c) = CARD.lock() {
            if let Some(old) = c.take() {
                let _ = old; // la ventana anterior se cierra abajo
            }
            *c = Some(Card {
                title: title.into(),
                subtitle: subtitle.into(),
                clip,
                parent: parent.0 as isize,
                start: Instant::now(),
                home,
                scale,
            });
        }
        let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        static CLASS: OnceLock<()> = OnceLock::new();
        CLASS.get_or_init(|| {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: hinst,
                hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                lpszClassName: w!("PoroToast"),
                ..Default::default()
            };
            RegisterClassExW(&class);
        });
        if let Ok(old) = FindWindowW(w!("PoroToast"), PCWSTR::null()) {
            let _ = DestroyWindow(old);
        }
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            w!("PoroToast"),
            w!("Poro"),
            WS_POPUP,
            home.0,
            home.1,
            w_px,
            h_px,
            // Propietaria: la tarjeta cuelga de la ventana oculta de la bandeja, así que no sale
            // como una pestaña propia en Alt+Tab ni en la barra de tareas.
            Some(parent),
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };
        let radius = (16.0 * scale) as i32;
        let region = CreateRoundRectRgn(0, 0, w_px + 1, h_px + 1, radius, radius);
        SetWindowRgn(hwnd, Some(region), true);
        // Se deja visible para la captura: sale en los clips y al compartir pantalla.
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER, 16, None);
    }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    paint_to(hwnd, hdc);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn paint_to(hwnd: HWND, hdc: HDC) {
    let (title, subtitle, s) = match CARD.lock() {
        Ok(c) => match c.as_ref() {
            Some(c) => (c.title.clone(), c.subtitle.clone(), c.scale),
            None => return,
        },
        Err(_) => return,
    };
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let px = |v: f32| (v * s) as i32;

    // Fondo y panel del logo.
    let bg = CreateSolidBrush(rgb(26, 28, 34));
    FillRect(hdc, &rc, bg);
    let _ = DeleteObject(bg.into());
    let panel = CreateSolidBrush(rgb(15, 16, 20));
    FillRect(hdc, &RECT { left: 0, top: 0, right: px(72.0), bottom: rc.bottom }, panel);
    let _ = DeleteObject(panel.into());

    // Logo: botón de grabar (anillo tomate con punto central).
    let accent = CreateSolidBrush(rgb(255, 99, 71));
    let dark = CreateSolidBrush(rgb(15, 16, 20));
    let none = GetStockObject(NULL_PEN);
    let old_pen = SelectObject(hdc, none);
    let (cx, cy) = (px(36.0), rc.bottom / 2);
    let old = SelectObject(hdc, accent.into());
    let _ = Ellipse(hdc, cx - px(17.0), cy - px(17.0), cx + px(17.0), cy + px(17.0));
    SelectObject(hdc, dark.into());
    let _ = Ellipse(hdc, cx - px(11.0), cy - px(11.0), cx + px(11.0), cy + px(11.0));
    SelectObject(hdc, accent.into());
    let _ = Ellipse(hdc, cx - px(6.0), cy - px(6.0), cx + px(6.0), cy + px(6.0));

    // Círculo con tijeras.
    let chip = CreateSolidBrush(rgb(58, 46, 40));
    SelectObject(hdc, chip.into());
    let (tx, ty) = (px(72.0 + 34.0), rc.bottom / 2);
    let _ = Ellipse(hdc, tx - px(19.0), ty - px(19.0), tx + px(19.0), ty + px(19.0));
    SelectObject(hdc, old);
    SelectObject(hdc, old_pen);
    for b in [accent, dark, chip] {
        let _ = DeleteObject(b.into());
    }

    let face = w!("Segoe UI");
    let symbol_face = w!("Segoe UI Symbol");
    let font = |height: f32, weight: i32, face: PCWSTR| {
        CreateFontW(-px(height), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, face)
    };
    SetBkMode(hdc, TRANSPARENT);

    let f = font(20.0, 400, symbol_face);
    let old_font = SelectObject(hdc, f.into());
    SetTextColor(hdc, rgb(255, 160, 80));
    let mut r = RECT { left: tx - px(19.0), top: ty - px(19.0), right: tx + px(19.0), bottom: ty + px(19.0) };
    let mut glyph = wide("\u{2702}");
    DrawTextW(hdc, &mut glyph, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    let _ = DeleteObject(SelectObject(hdc, old_font));

    let left = px(72.0 + 34.0 + 19.0 + 14.0);
    let f = font(18.0, 600, face);
    let old_font = SelectObject(hdc, f.into());
    SetTextColor(hdc, rgb(245, 246, 250));
    let mut r = RECT { left, top: px(11.0), right: rc.right - px(12.0), bottom: px(36.0) };
    let mut t = wide(&title);
    DrawTextW(hdc, &mut t, &mut r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
    let _ = DeleteObject(SelectObject(hdc, old_font));

    let f = font(13.0, 400, face);
    let old_font = SelectObject(hdc, f.into());
    SetTextColor(hdc, rgb(150, 157, 172));
    let mut r = RECT { left, top: px(37.0), right: rc.right - px(12.0), bottom: px(60.0) };
    let mut t = wide(&subtitle);
    DrawTextW(hdc, &mut t, &mut r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
    let _ = DeleteObject(SelectObject(hdc, old_font));
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_PRINTCLIENT | WM_PRINT => {
            paint_to(hwnd, HDC(wparam.0 as *mut _));
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            let parent = CARD.lock().ok().and_then(|c| c.as_ref().map(|c| c.parent)).unwrap_or(0);
            if parent != 0 {
                let _ = PostMessageW(Some(HWND(parent as *mut _)), WM_OPEN_CLIP, WPARAM(0), LPARAM(0));
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            let (elapsed, home, scale) = match CARD.lock() {
                Ok(c) => match c.as_ref() {
                    Some(c) => (c.start.elapsed().as_millis(), c.home, c.scale),
                    None => return LRESULT(0),
                },
                Err(_) => return LRESULT(0),
            };
            if elapsed >= FADE_IN_MS + HOLD_MS + FADE_OUT_MS {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            let k = if elapsed < FADE_IN_MS {
                elapsed as f32 / FADE_IN_MS as f32
            } else if elapsed < FADE_IN_MS + HOLD_MS {
                1.0
            } else {
                1.0 - (elapsed - FADE_IN_MS - HOLD_MS) as f32 / FADE_OUT_MS as f32
            };
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), (f32::from(MAX_ALPHA) * k) as u8, LWA_ALPHA);
            if elapsed < FADE_IN_MS {
                let dx = ((1.0 - k) * 28.0 * scale) as i32;
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), home.0 + dx, home.1, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Sonido de "clip guardado": dos notas breves sintetizadas, sin archivos externos.
pub fn chime() {
    static WAV: OnceLock<Vec<u8>> = OnceLock::new();
    let wav = WAV.get_or_init(|| {
        const RATE: u32 = 44_100;
        let mut pcm: Vec<i16> = Vec::new();
        for (freq, secs, start) in [(880.0f32, 0.20f32, 0.0f32), (1318.5, 0.34, 0.10)] {
            let begin = (start * RATE as f32) as usize;
            let n = (secs * RATE as f32) as usize;
            if pcm.len() < begin + n {
                pcm.resize(begin + n, 0);
            }
            for i in 0..n {
                let t = i as f32 / RATE as f32;
                let env = (1.0 - (i as f32 / n as f32)).powf(2.2) * (1.0 - (-t * 400.0).exp());
                let v = ((t * freq * std::f32::consts::TAU).sin() + 0.25 * (t * freq * 2.0 * std::f32::consts::TAU).sin()) * env * 0.30;
                pcm[begin + i] = pcm[begin + i].saturating_add((v * 32767.0) as i16);
            }
        }
        let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut wav = Vec::with_capacity(44 + data.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&RATE.to_le_bytes());
        wav.extend_from_slice(&(RATE * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    });
    unsafe {
        let _ = PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}
