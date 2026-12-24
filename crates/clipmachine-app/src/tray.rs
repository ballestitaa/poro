//! Poro de uso diario: icono en la bandeja, hotkey global y trigger de voz.
//! Sin ventana ni UI web: un bucle de mensajes de Win32 que duerme hasta que pasa algo.

#![windows_subsystem = "windows"]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

mod popup;

use clipmachine_app::Recorder;
use clipmachine_core::{parse_hotkey, Config};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Mensajes propios de la ventana oculta.
const WM_TRAY: u32 = WM_APP + 1;
const WM_VOICE: u32 = WM_APP + 2;
const WM_CLIP_DONE: u32 = WM_APP + 3;

const ID_SAVE: usize = 1;
const ID_FOLDER: usize = 2;
const ID_PAUSE: usize = 3;
const ID_CONFIG: usize = 4;
const ID_RELOAD: usize = 5;
const ID_EXIT: usize = 6;
const ID_SETTINGS: usize = 7;
const ID_EDITOR: usize = 8;
/// `config.toml` cambió en disco (lo guardó la ventana de ajustes, abierta desde aquí o desde el hub).
const WM_SETTINGS_SAVED: u32 = WM_APP + 4;

/// Hay una release más nueva en GitHub (la versión queda en `NEW_VERSION`).
const WM_UPDATE_FOUND: u32 = WM_APP + 6;
/// El borrado automático mandó clips antiguos a la papelera (la cantidad va en `wparam`).
const WM_RETENTION: u32 = WM_APP + 7;
/// Cambió `aspecto.toml`.
const WM_LOOK: u32 = WM_APP + 8;
static NEW_VERSION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

static SETTINGS_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const HOTKEY_ID: i32 = 1;

/// Plantilla de `config.toml`; `@OUTPUT_DIR@` se sustituye por la carpeta de vídeos.
const TEMPLATE: &str = include_str!("../../../config.template.toml");

struct App {
    hwnd: HWND,
    config_path: PathBuf,
    config: Config,
    recorder: Option<Recorder>,
    icon_on: HICON,
    icon_off: HICON,
    taskbar_created: u32,
    hotkey_ok: bool,
    /// Juego en primer plano (o el último abierto), actualizado por un hilo ligero.
    game: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// Último clip guardado y su juego, para el aviso.
    last_clip: Option<(PathBuf, String)>,
    /// Ventana de embeddings del último disparo por voz, para guardarla junto a su clip.
    trigger_window: std::sync::Arc<std::sync::Mutex<Option<Vec<f32>>>>,
}

/// Hilo que cada minuto devuelve a Windows las páginas que el proceso no está usando (buffer de
/// vídeo ya codificado, memoria de los controladores). La memoria que muestra el Administrador
/// de tareas baja mucho y las páginas vuelven solas si se necesitan (por ejemplo al guardar).
fn spawn_memory_trim() {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    let _ = std::thread::Builder::new().name("mem-trim".into()).spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
        unsafe {
            let _ = EmptyWorkingSet(GetCurrentProcess());
        }
    });
}

/// Hilo que mira en GitHub si hay una versión nueva: al arrancar (con un minuto de margen) y
/// luego cada 6 horas. Avisa una sola vez por versión; la actualización se hace desde el hub.
fn spawn_update_watch(hwnd: HWND) {
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("update-watch".into()).spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(60));
        let mut told = String::new();
        loop {
            if let Some(r) = clipmachine_core::update::latest() {
                if clipmachine_core::update::is_newer(env!("CARGO_PKG_VERSION"), &r.version) && r.version != told {
                    told.clone_from(&r.version);
                    if let Ok(mut v) = NEW_VERSION.lock() {
                        *v = Some(r.version);
                    }
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_UPDATE_FOUND, WPARAM(0), LPARAM(0));
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(6 * 3600));
        }
    });
}

/// Hilo que vigila `config.toml` y `custom_wakeword.bin`: cuando cambia alguno (la ventana de
/// ajustes guardó, o el hub entrenó o borró la frase de voz) avisa a la bandeja para que
/// recargue. Así da igual quién lo cambió. El aspecto del poro (`aspecto.toml`) va aparte: solo
/// cambia el icono y no reinicia la grabación.
fn spawn_config_watch(hwnd: HWND, path: PathBuf) {
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("config-watch".into()).spawn(move || {
        let custom = clipmachine_voice::Paths::beside_exe().custom_model();
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let both = || (stamp(&path), stamp(&custom));
        let look = poro_look::Look::path();
        let mut last = both();
        let mut last_look = stamp(&look);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let now_look = stamp(&look);
            if now_look != last_look {
                last_look = now_look;
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_LOOK, WPARAM(0), LPARAM(0));
                }
            }
            let now = both();
            if now != last {
                // Deja que termine de escribirse antes de leerlo.
                std::thread::sleep(std::time::Duration::from_millis(400));
                last = both();
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_SETTINGS_SAVED, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}

/// Hilo que cada 2 s mira si hay un juego en primer plano y guarda su nombre.
fn spawn_game_watch() -> std::sync::Arc<std::sync::Mutex<Option<String>>> {
    let shared = std::sync::Arc::new(std::sync::Mutex::new(None));
    let out = shared.clone();
    let _ = std::thread::Builder::new().name("game-watch".into()).spawn(move || {
        let mut watcher = clipmachine_audio::GameWatcher::default();
        loop {
            let name = watcher.name();
            if let Ok(mut g) = out.lock() {
                if *g != name {
                    if let Some(n) = &name {
                        tracing::info!("juego detectado: {n}");
                    }
                    *g = name;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
    shared
}

/// Añade «Editar clip» al clic derecho de los `.mp4` (solo para este usuario). En Windows 11
/// sale en "Mostrar más opciones". Se repite al arrancar por si el programa cambió de sitio.
fn register_shell_verb() {
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("poro-hub.exe"))) else {
        return;
    };
    if !exe.exists() {
        return;
    }
    let exe = exe.to_string_lossy().into_owned();
    let base = r"Software\Classes\SystemFileAssociations\.mp4\shell\PoroEdit";
    let set = |sub: &str, name: Option<&str>, value: &str| unsafe {
        let key = wide(&format!("{base}{sub}"));
        let name = name.map(wide);
        let data = wide(value);
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        );
    };
    set("", None, "Editar clip");
    set("", Some("Icon"), &format!("{exe},0"));
    set(r"\command", None, &format!("\"{exe}\" \"%1\""));
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], text: &str) {
    let mut n = 0;
    for (i, c) in text.encode_utf16().take(N - 1).enumerate() {
        dst[i] = c;
        n = i + 1;
    }
    dst[n] = 0;
}

/// Icono de la bandeja (32x32) con el aspecto del usuario. Grabando va a color; sin grabar, en
/// grises y más oscuro.
fn make_icon(logo: &poro_look::Image, recording: bool) -> HICON {
    let mut bgra = logo.rgba.clone();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        if !recording {
            let gray = (u32::from(px[2]) * 299 + u32::from(px[1]) * 587 + u32::from(px[0]) * 114) / 1000 * 6 / 10;
            px[..3].fill(gray as u8);
        }
    }
    let and = vec![0u8; logo.w * logo.h / 8];
    unsafe { CreateIcon(None, logo.w as i32, logo.h as i32, 1, 32, and.as_ptr(), bgra.as_ptr()).unwrap_or_default() }
}

fn make_icons() -> (HICON, HICON) {
    let logo = poro_look::logo(&poro_look::Look::load(), 32);
    (make_icon(&logo, true), make_icon(&logo, false))
}

impl App {
    fn nid(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    fn tip(&self) -> String {
        if self.recorder.is_some() {
            format!("Poro: grabando ({} guarda un clip)", self.config.hotkey)
        } else {
            "Poro: en pausa".into()
        }
    }

    fn add_icon(&self) {
        let mut nid = self.nid();
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = if self.recorder.is_some() { self.icon_on } else { self.icon_off };
        copy_wide(&mut nid.szTip, &self.tip());
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    fn refresh_icon(&self) {
        let mut nid = self.nid();
        nid.uFlags = NIF_ICON | NIF_TIP;
        nid.hIcon = if self.recorder.is_some() { self.icon_on } else { self.icon_off };
        copy_wide(&mut nid.szTip, &self.tip());
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// El usuario cambió el aspecto del poro: el aviso lo lee cada vez, el icono se rehace.
    fn look_changed(&mut self) {
        let old = (self.icon_on, self.icon_off);
        (self.icon_on, self.icon_off) = make_icons();
        self.refresh_icon();
        for icon in [old.0, old.1] {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }

    fn notify(&self, text: &str, error: bool) {
        let mut nid = self.nid();
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
        copy_wide(&mut nid.szInfoTitle, "Poro");
        copy_wide(&mut nid.szInfo, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
        if error {
            tracing::warn!("{text}");
        } else {
            tracing::info!("{text}");
        }
    }

    fn register_hotkey(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
            let (mods, vk) = parse_hotkey(&self.config.hotkey).unwrap_or((0, 0x78));
            self.hotkey_ok = RegisterHotKey(Some(self.hwnd), HOTKEY_ID, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk).is_ok();
        }
        if !self.hotkey_ok {
            self.notify(&format!("No se pudo registrar el atajo {}: está en uso por otra app", self.config.hotkey), true);
        }
    }

    fn start_recording(&mut self) {
        let hwnd = self.hwnd.0 as isize;
        let slot = self.trigger_window.clone();
        let on_voice: clipmachine_voice::OnTrigger = Arc::new(move |window: &[f32]| unsafe {
            if let Ok(mut w) = slot.lock() {
                *w = Some(window.to_vec());
            }
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_VOICE, WPARAM(0), LPARAM(0));
        });
        // La bandeja solo guarda clips de `clip_seconds`: conservar más es memoria que nadie lee.
        let config = Config { buffer_seconds: self.config.clip_seconds, ..self.config.clone() };
        match Recorder::start_with_voice(config, Some(on_voice)) {
            Ok(r) => self.recorder = Some(r),
            Err(e) => {
                self.recorder = None;
                self.notify(&format!("No se pudo iniciar la grabación: {e}"), true);
            }
        }
        self.refresh_icon();
    }

    fn save_clip(&mut self, source: &str) {
        let Some(recorder) = &self.recorder else {
            self.notify("En pausa: reanuda la grabación para guardar clips", false);
            return;
        };
        // Cada juego tiene su carpeta; sin juego en marcha va a "Desktop".
        let game = self.game.lock().ok().and_then(|g| g.clone()).unwrap_or_else(|| "Desktop".into());
        let dir = &self.config.output_dir.join(&game);
        if let Err(e) = std::fs::create_dir_all(dir) {
            self.notify(&format!("No se pudo crear {}: {e}", dir.display()), true);
            return;
        }
        let t = unsafe { GetLocalTime() };
        let name = format!(
            "clip_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.mp4",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
        tracing::info!("guardando clip ({source}) en '{game}': {name}");
        self.last_clip = Some((dir.join(&name), game.clone()));
        let handle = recorder.dump_clip(f64::from(self.config.clip_seconds), dir.join(&name));
        // Un clip por voz guarda lo que oyó el detector, por si el usuario lo marca como falso positivo.
        let window = self.trigger_window.lock().ok().and_then(|mut w| w.take()).filter(|_| source == "voz");
        if let Some(window) = window {
            if let Err(e) = clipmachine_voice::custom::write_trigger_window(&dir.join(&name), &window) {
                tracing::warn!("no se pudo guardar la ventana del disparo: {e}");
            }
        }
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let msg = match handle.wait() {
                Ok(meta) => Ok(format!("Clip guardado: {name} ({:.1} MB)", meta.bytes as f64 / 1e6)),
                Err(e) => Err(format!("No se pudo guardar el clip: {e}")),
            };
            let boxed = Box::into_raw(Box::new(msg));
            unsafe {
                if PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLIP_DONE, WPARAM(0), LPARAM(boxed as isize)).is_err() {
                    drop(Box::from_raw(boxed));
                }
            }
        });
    }

    fn toggle_pause(&mut self) {
        if self.recorder.is_some() {
            self.recorder = None;
            self.refresh_icon();
            self.notify("Grabación en pausa (buffer descartado)", false);
        } else {
            self.start_recording();
        }
    }

    fn reload(&mut self) {
        match Config::load(&self.config_path) {
            Ok(config) => {
                // Solo cambió el umbral de la voz (el slider de los ajustes): se aplica en vivo,
                // sin reiniciar el grabador ni perder el búfer.
                if let Some(recorder) = &self.recorder {
                    let mut same = self.config.clone();
                    same.voice.threshold = config.voice.threshold;
                    if same == config {
                        recorder.set_voice_threshold(config.voice.threshold);
                        self.config = config;
                        return;
                    }
                }
                let was_running = self.recorder.is_some();
                let retention_changed = self.config.retention != config.retention;
                self.recorder = None;
                self.config = config;
                self.register_hotkey();
                if retention_changed {
                    self.enforce_retention(None);
                }
                if was_running {
                    self.start_recording();
                } else {
                    self.refresh_icon();
                }
                if self.recorder.is_some() || !was_running {
                    self.notify("Configuración recargada", false);
                }
            }
            Err(e) => self.notify(&format!("config.toml no es válido, se mantiene la anterior: {e}"), true),
        }
    }

    fn open(&self, target: &Path, with: Option<&str>) {
        let file = wide(&target.to_string_lossy());
        unsafe {
            match with {
                Some(program) => {
                    let program = wide(program);
                    ShellExecuteW(None, w!("open"), PCWSTR(program.as_ptr()), PCWSTR(file.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
                }
                None => {
                    ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
                }
            }
        }
    }

    /// Lanza la ventana de ajustes como otro proceso (`poro-settings.exe`, junto a
    /// este): así su interfaz solo ocupa memoria mientras está abierta.
    fn open_settings(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if SETTINGS_OPEN.swap(true, SeqCst) {
            return;
        }
        let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("poro-settings.exe")));
        let child = exe.and_then(|exe| std::process::Command::new(exe).arg(&self.config_path).spawn().ok());
        let Some(mut child) = child else {
            SETTINGS_OPEN.store(false, SeqCst);
            self.notify("No se encontró poro-settings.exe junto a la app", true);
            return;
        };
        std::thread::spawn(move || {
            let _ = child.wait();
            SETTINGS_OPEN.store(false, SeqCst);
        });
    }

    /// Aviso de clip guardado: tarjeta y sonido según la config; si no, el globo de siempre.
    /// Aplica los límites de espacio y de días a la carpeta de clips (en un hilo). `protect` es el
    /// clip que se acaba de guardar, que nunca se borra.
    fn enforce_retention(&self, protect: Option<PathBuf>) {
        if !self.config.retention.is_active() {
            return;
        }
        let (config, root, hwnd) = (self.config.retention.clone(), self.config.output_dir.clone(), self.hwnd.0 as isize);
        let state_dir = clipmachine_voice::Paths::beside_exe().data_dir;
        let _ = std::thread::Builder::new().name("retention".into()).spawn(move || {
            let removed = clipmachine_core::retention::enforce(&root, &state_dir, &config, protect.as_deref());
            if removed > 0 {
                tracing::info!("auto-borrado: {removed} clips a la papelera");
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_RETENTION, WPARAM(removed), LPARAM(0));
                }
            }
        });
    }

    fn clip_saved(&self, text: &str) {
        tracing::info!("{text}");
        self.enforce_retention(self.last_clip.as_ref().map(|(p, _)| p.clone()));
        if self.config.giant_poro {
            popup::giant_poro();
        }
        if self.config.popup {
            let (clip, game) = self.last_clip.clone().map_or((None, String::new()), |(p, g)| (Some(p), g));
            let subtitle = format!("Últimos {} s · {game}", self.config.clip_seconds);
            popup::show(self.hwnd, "Clip guardado", &subtitle, clip);
        } else {
            self.notify(text, false);
        }
        if self.config.sound {
            popup::chime();
        }
    }

    /// Lanza el hub (`poro-hub.exe`: biblioteca, reproductor y editor) como proceso aparte.
    /// Si ya está abierto, el propio hub se trae al frente y abre el clip pedido.
    fn open_hub(&self, clip: Option<&Path>) {
        let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("poro-hub.exe")));
        let child = exe.and_then(|exe| {
            let mut cmd = std::process::Command::new(exe);
            if let Some(c) = clip {
                cmd.arg(c);
            }
            cmd.spawn().ok()
        });
        if child.is_none() {
            self.notify("No se encontró poro-hub.exe junto a la app", true);
        }
    }

    fn menu(&self) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let add = |id: usize, text: String| {
                let t = wide(&text);
                let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(t.as_ptr()));
            };
            add(ID_EDITOR, "Abrir Poro (clips)...".into());
            add(ID_SETTINGS, "Ajustes...".into());
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            add(ID_SAVE, format!("Guardar clip ahora\t{}", self.config.hotkey));
            add(ID_FOLDER, "Abrir carpeta de clips".into());
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            add(ID_PAUSE, if self.recorder.is_some() { "Pausar grabación" } else { "Reanudar grabación" }.into());
            add(ID_CONFIG, "Abrir config.toml".into());
            add(ID_RELOAD, "Recargar config".into());
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            add(ID_EXIT, "Salir".into());

            let mut pt = Default::default();
            let _ = GetCursorPos(&mut pt);
            // Necesario para que el menú se cierre al hacer clic fuera.
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), self.hwnd, None);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
    }

    fn command(&mut self, id: usize) {
        match id {
            ID_SETTINGS => self.open_settings(),
            ID_EDITOR => self.open_hub(None),
            ID_SAVE => self.save_clip("menú"),
            ID_FOLDER => {
                let _ = std::fs::create_dir_all(&self.config.output_dir);
                self.open(&self.config.output_dir.clone(), None);
            }
            ID_PAUSE => self.toggle_pause(),
            ID_CONFIG => self.open(&self.config_path.clone(), Some("notepad.exe")),
            ID_RELOAD => self.reload(),
            ID_EXIT => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;
    match msg {
        WM_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if event == WM_RBUTTONUP {
                app.menu();
            } else if event == WM_LBUTTONUP {
                app.open_hub(None);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            app.command(wparam.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_SETTINGS_SAVED => {
            app.reload();
            LRESULT(0)
        }
        WM_LOOK => {
            app.look_changed();
            LRESULT(0)
        }
        WM_RETENTION => {
            let n = wparam.0;
            let text = if n == 1 { "Se envió 1 clip antiguo a la papelera".to_string() } else { format!("Se enviaron {n} clips antiguos a la papelera") };
            app.notify(&format!("{text} (límite de espacio o de días de los ajustes). Los favoritos no se tocan."), false);
            LRESULT(0)
        }
        WM_UPDATE_FOUND => {
            let v = NEW_VERSION.lock().ok().and_then(|v| v.clone()).unwrap_or_default();
            app.notify(&format!("Hay una versión nueva de Poro ({v}). Ábrela desde el hub y pulsa «Actualizar»."), false);
            LRESULT(0)
        }
        WM_HOTKEY => {
            app.save_clip("hotkey");
            LRESULT(0)
        }
        WM_VOICE => {
            app.save_clip("voz");
            LRESULT(0)
        }
        WM_CLIP_DONE => {
            let result = *Box::from_raw(lparam.0 as *mut Result<String, String>);
            match result {
                Ok(text) => app.clip_saved(&text),
                Err(text) => app.notify(&text, true),
            }
            LRESULT(0)
        }
        popup::WM_OPEN_CLIP => {
            app.open_hub(popup::take_clip().as_deref());
            LRESULT(0)
        }
        WM_DESTROY => {
            app.recorder = None;
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
            let nid = app.nid();
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m == app.taskbar_created => {
            // El explorador se reinició: hay que volver a poner el icono.
            app.add_icon();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn message_box(text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("Poro"), MB_OK | MB_ICONERROR);
    }
}

/// Lee `config.toml`; si no existe, lo crea desde la plantilla.
fn load_or_create(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        let dir = clipmachine_core::default_output_dir().to_string_lossy().replace('\\', "\\\\");
        std::fs::write(path, TEMPLATE.replace("@OUTPUT_DIR@", &dir)).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Config::load(path).map_err(|e| e.to_string())
}

fn init_logging(dir: &Path) {
    let path = dir.join("poro.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        tracing_subscriber::fmt()
            .with_writer(Mutex::new(file))
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .init();
    }
}

fn main() {
    clipmachine_core::set_app_id();
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
    let config_path = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| exe_dir.join("config.toml"));
    init_logging(config_path.parent().unwrap_or(&exe_dir));

    unsafe {
        // Los cuadros de carpeta del sistema necesitan COM en el hilo de la interfaz.
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        // Una sola instancia: dos grabadores competirían por la GPU y el hotkey. Abrir Poro otra
        // vez (acceso directo, menú Inicio) con la bandeja ya en marcha abre el hub.
        let _single = CreateMutexW(None, true, w!("Local\\PoroTray")).ok();
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Some(hub) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("poro-hub.exe"))) {
                let _ = std::process::Command::new(hub).spawn();
            }
            return;
        }
        let config = match load_or_create(&config_path) {
            Ok(c) => c,
            Err(e) => return message_box(&format!("No se pudo leer {}:\n{e}", config_path.display())),
        };

        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("PoroTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Poro"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or_default();

        let (icon_on, icon_off) = make_icons();
        let mut app = Box::new(App {
            hwnd,
            config_path,
            config,
            recorder: None,
            icon_on,
            icon_off,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            hotkey_ok: false,
            game: {
                spawn_memory_trim();
                spawn_game_watch()
            },
            last_clip: None,
            trigger_window: Default::default(),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *app as *mut App as isize);
        app.add_icon();
        register_shell_verb();
        spawn_config_watch(hwnd, app.config_path.clone());
        spawn_update_watch(hwnd);
        // Al arrancar se aplican los límites por si los clips crecieron con Poro cerrado.
        app.enforce_retention(None);
        app.register_hotkey();
        app.start_recording();
        tracing::info!("Poro iniciado ({})", app.config_path.display());

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // `app` se suelta aquí, ya sin ventana que lo use.
        drop(app);
    }
}

#[cfg(test)]
mod popup_tests {
    use super::*;

    /// Compone la tarjeta, con un poro disfrazado, y la guarda como BMP (CLIPMACHINE_POPUP_BMP).
    #[test]
    #[ignore]
    fn popup_renders() {
        unsafe {
            let card = popup::render(&poro_look::Look { hat: poro_look::Hat::Wizard, ..Default::default() }, "Clip guardado", "Últimos 30 s · Rust", "Haz clic para abrirlo", 1.5).expect("tarjeta");
            let mut file = b"BM".to_vec();
            file.extend_from_slice(&(54 + card.bgra.len() as u32).to_le_bytes());
            file.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0]);
            file.extend_from_slice(&40u32.to_le_bytes());
            file.extend_from_slice(&card.w.to_le_bytes());
            file.extend_from_slice(&(-card.h).to_le_bytes());
            file.extend_from_slice(&[1, 0, 32, 0, 0, 0, 0, 0]);
            file.extend_from_slice(&(card.bgra.len() as u32).to_le_bytes());
            file.extend_from_slice(&[0; 16]);
            file.extend_from_slice(&card.bgra);
            std::fs::write(std::env::var("CLIPMACHINE_POPUP_BMP").unwrap(), file).unwrap();
        }
    }

    /// Muestra en pantalla un momento el poro gigante y la tarjeta, y suena el aviso.
    #[test]
    #[ignore]
    fn popup_shows() {
        unsafe {
            // La broma, en su propio hilo: tiene que terminar sola y poder quedar fuera de la captura.
            assert!(popup::run_giant().expect("poro gigante"), "no se pudo excluir de la captura");

            popup::show(HWND::default(), "Clip guardado", "Últimos 30 s · Rust", None);
            popup::chime();
            let end = std::time::Instant::now() + std::time::Duration::from_millis(900);
            let mut msg = MSG::default();
            while std::time::Instant::now() < end {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let hwnd = FindWindowW(w!("PoroToast"), PCWSTR::null()).expect("ventana de la tarjeta");
            let _ = DestroyWindow(hwnd);
        }
    }
}
