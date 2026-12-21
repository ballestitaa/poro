//! Aviso de "clip guardado": una tarjeta con el poro arriba a la derecha, con fundido, que no
//! roba el foco y al hacer clic abre el editor. El fondo es `assets/popup.png` en una ventana
//! con transparencia por píxel; el texto se dibuja encima con GDI.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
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
const MAX_ALPHA: u8 = 255;

struct Card {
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

const ART: &[u8] = include_bytes!("../../../assets/popup.png");
/// Ancho de la tarjeta a 96 ppp; el alto sale de la proporción de la imagen.
const WIDTH: f32 = 390.0;

/// Imagen ya compuesta de la tarjeta: BGRA con alfa premultiplicado, de arriba abajo.
pub struct Bitmap {
    pub w: i32,
    pub h: i32,
    pub bgra: Vec<u8>,
}

/// Píxeles RGBA de un PNG incrustado, con su ancho y su alto.
fn decode(png: &'static [u8]) -> Option<(Vec<u8>, usize, usize)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().ok()?;
    let mut src = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut src).ok()?;
    Some((src, info.width as usize, info.height as usize))
}

/// Reduce la imagen del fondo a `w` píxeles de ancho promediando áreas.
fn background(w: i32) -> Option<Bitmap> {
    let (src, sw, sh) = decode(ART)?;
    let (dw, dh) = (w as usize, (w as usize * sh + sw / 2) / sw);
    let mut bgra = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let (y0, y1) = (y * sh / dh, ((y + 1) * sh / dh).max(y * sh / dh + 1));
        for x in 0..dw {
            let (x0, x1) = (x * sw / dw, ((x + 1) * sw / dw).max(x * sw / dw + 1));
            let mut sum = [0u32; 4];
            for sy in y0..y1 {
                for px in src[(sy * sw + x0) * 4..(sy * sw + x1) * 4].as_chunks::<4>().0 {
                    let a = u32::from(px[3]);
                    for c in 0..3 {
                        sum[c] += u32::from(px[c]) * a / 255;
                    }
                    sum[3] += a;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let out = &mut bgra[(y * dw + x) * 4..][..4];
            out.copy_from_slice(&[(sum[2] / n) as u8, (sum[1] / n) as u8, (sum[0] / n) as u8, (sum[3] / n) as u8]);
        }
    }
    Some(Bitmap { w, h: dh as i32, bgra })
}

/// Compone la tarjeta: fondo y textos a la derecha del poro.
pub unsafe fn render(title: &str, subtitle: &str, hint: &str, scale: f32) -> Option<Bitmap> {
    let mut card = background((WIDTH * scale) as i32)?;
    let (w, h) = (card.w, card.h);
    let info = bitmap_info(w, h);
    let mut bits = std::ptr::null_mut();
    let hdc = CreateCompatibleDC(None);
    let Ok(dib) = CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(hdc);
        return None;
    };
    let old_bmp = SelectObject(hdc, dib.into());
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), card.bgra.len());
    pixels.copy_from_slice(&card.bgra);

    let px = |v: f32| (v * scale) as i32;
    let (left, right) = ((w as f32 * 0.385) as i32, w - px(16.0));
    SetBkMode(hdc, TRANSPARENT);
    let line = |text: &str, size: f32, weight: i32, color: COLORREF, top: f32| {
        let f = CreateFontW(-px(size), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"));
        let old = SelectObject(hdc, f.into());
        SetTextColor(hdc, color);
        let mut r = RECT { left, top: px(top), right, bottom: px(top + size * 1.5) };
        DrawTextW(hdc, &mut wide(text), &mut r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        let _ = DeleteObject(SelectObject(hdc, old));
    };
    // El texto va centrado en vertical: con la pista de clic ocupa tres líneas.
    let block = if hint.is_empty() { 52.0 } else { 74.0 };
    let top = (h as f32 / scale - block) / 2.0;
    line(title, 22.0, 700, rgb(30, 55, 82), top);
    line(subtitle, 14.0, 400, rgb(70, 99, 128), top + 32.0);
    if !hint.is_empty() {
        line(hint, 12.0, 600, rgb(96, 134, 170), top + 56.0);
    }
    let _ = GdiFlush();

    // GDI escribe el texto con alfa 0: se recupera el alfa del fondo.
    for (out, bg) in pixels.as_chunks::<4>().0.iter().zip(card.bgra.as_chunks_mut::<4>().0) {
        bg[..3].copy_from_slice(&out[..3]);
    }
    SelectObject(hdc, old_bmp);
    let _ = DeleteObject(dib.into());
    let _ = DeleteDC(hdc);
    Some(card)
}

fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
        ..Default::default()
    }
}

/// Entrega a la ventana la imagen compuesta (contenido y transparencia).
unsafe fn upload(hwnd: HWND, card: &Bitmap, at: (i32, i32)) -> bool {
    let info = bitmap_info(card.w, card.h);
    let mut bits = std::ptr::null_mut();
    let hdc = CreateCompatibleDC(None);
    let Ok(dib) = CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(hdc);
        return false;
    };
    let old = SelectObject(hdc, dib.into());
    std::ptr::copy_nonoverlapping(card.bgra.as_ptr(), bits.cast::<u8>(), card.bgra.len());
    let ok = UpdateLayeredWindow(
        hwnd,
        None,
        Some(&POINT { x: at.0, y: at.1 }),
        Some(&SIZE { cx: card.w, cy: card.h }),
        Some(hdc),
        Some(&POINT::default()),
        COLORREF(0),
        Some(&blend(0)),
        ULW_ALPHA,
    )
    .is_ok();
    SelectObject(hdc, old);
    let _ = DeleteObject(dib.into());
    let _ = DeleteDC(hdc);
    ok
}

fn blend(alpha: u8) -> BLENDFUNCTION {
    BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 }
}

/// Muestra la tarjeta (sustituye a la anterior si aún está visible).
pub fn show(parent: HWND, title: &str, subtitle: &str, clip: Option<PathBuf>) {
    unsafe {
        let scale = GetDpiForSystem() as f32 / 96.0;
        let hint = if clip.is_some() { "Haz clic para abrirlo" } else { "" };
        let Some(card) = render(title, subtitle, hint, scale) else { return };
        // Arriba a la derecha, a la altura de la barra de título.
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let home = (screen_w - card.w - (24.0 * scale) as i32, (72.0 * scale) as i32);
        if let Ok(mut c) = CARD.lock() {
            *c = Some(Card { clip, parent: parent.0 as isize, start: Instant::now(), home, scale });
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
            card.w,
            card.h,
            // Propietaria: la tarjeta cuelga de la ventana oculta de la bandeja, así que no sale
            // como una pestaña propia en Alt+Tab ni en la barra de tareas.
            Some(parent),
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };
        // Se deja visible para la captura: sale en los clips y al compartir pantalla.
        if !upload(hwnd, &card, home) {
            let _ = DestroyWindow(hwnd);
            return;
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER, 16, None);
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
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
            let _ = UpdateLayeredWindow(hwnd, None, None, None, None, None, COLORREF(0), Some(&blend((f32::from(MAX_ALPHA) * k) as u8)), ULW_ALPHA);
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

const GIANT: &[u8] = include_bytes!("../../../assets/poro_asomado.png");

/// Amplía el poro hasta `h` píxeles de alto con interpolación bilineal.
fn enlarge(h: i32) -> Option<Bitmap> {
    let (src, sw, sh) = decode(GIANT)?;
    let dh = h as usize;
    let dw = sw * dh / sh;
    let mut bgra = vec![0u8; dw * dh * 4];
    let step = |d: usize, from: usize, to: usize| {
        let at = ((d as f32 + 0.5) * from as f32 / to as f32 - 0.5).clamp(0.0, (from - 1) as f32);
        (at as usize, (at as usize + 1).min(from - 1), at.fract())
    };
    for y in 0..dh {
        let (y0, y1, fy) = step(y, sh, dh);
        for x in 0..dw {
            let (x0, x1, fx) = step(x, sw, dw);
            let mut sum = [0f32; 4];
            for (sy, sx, k) in [(y0, x0, (1.0 - fy) * (1.0 - fx)), (y0, x1, (1.0 - fy) * fx), (y1, x0, fy * (1.0 - fx)), (y1, x1, fy * fx)] {
                let p = &src[(sy * sw + sx) * 4..][..4];
                let a = f32::from(p[3]) / 255.0 * k;
                for c in 0..3 {
                    sum[c] += f32::from(p[c]) * a;
                }
                sum[3] += 255.0 * a;
            }
            bgra[(y * dw + x) * 4..][..4].copy_from_slice(&[sum[2] as u8, sum[1] as u8, sum[0] as u8, sum[3] as u8]);
        }
    }
    Some(Bitmap { w: dw as i32, h, bgra })
}

/// Broma: un poro tan alto como la pantalla sube desde abajo, mira y se va. Los clics lo
/// atraviesan y no roba el foco, así que la partida sigue debajo.
pub fn giant_poro() {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("poro-gigante".into()).spawn(|| {
        unsafe {
            if run_giant().is_none() {
                tracing::warn!("no se pudo mostrar el poro gigante");
            }
        }
        BUSY.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::Release);
    }
}

/// Muestra el poro gigante y vuelve cuando se ha ido. Dice si quedó excluido de la captura.
pub unsafe fn run_giant() -> Option<bool> {
    const RISE: f32 = 0.35;
    const STAY: f32 = 0.9;
    const LEAVE: f32 = 0.3;
    let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let poro = enlarge(sh)?;
    let x = (sw - poro.w) / 2;
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
        w!("STATIC"),
        w!("Poro gigante"),
        WS_POPUP,
        x,
        sh,
        poro.w,
        poro.h,
        None,
        None,
        None,
        None,
    )
    .ok()?;
    // Fuera de la captura: si no, taparía medio clip siguiente.
    let hidden = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
    if !hidden {
        tracing::warn!("el poro gigante puede salir en la grabación");
    }
    if !upload(hwnd, &poro, (x, sh)) {
        let _ = DestroyWindow(hwnd);
        return None;
    }
    drop(poro);
    let _ = UpdateLayeredWindow(hwnd, None, None, None, None, None, COLORREF(0), Some(&blend(255)), ULW_ALPHA);
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let start = Instant::now();
    let mut msg = MSG::default();
    loop {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
        let t = start.elapsed().as_secs_f32();
        if t >= RISE + STAY + LEAVE {
            break;
        }
        // Fracción escondida por debajo de la pantalla: frena al llegar y acelera al irse.
        let below = if t < RISE {
            (1.0 - t / RISE).powi(3)
        } else if t < RISE + STAY {
            0.0
        } else {
            ((t - RISE - STAY) / LEAVE).powi(2)
        };
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, (sh as f32 * below) as i32, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        std::thread::sleep(std::time::Duration::from_millis(7));
    }
    let _ = DestroyWindow(hwnd);
    Some(hidden)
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
