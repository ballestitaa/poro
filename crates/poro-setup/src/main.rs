//! Instalador de Poro. Lleva dentro (`payload.bin`) todos los archivos de la aplicación,
//! los copia a la carpeta elegida (sin pedir permisos de administrador), crea los accesos
//! directos y registra el desinstalador. Con `--uninstall` lo quita todo.
//!
//! Opciones para pruebas: `--silent [--dir CARPETA]` instala sin ventana; `--test` además
//! no toca el registro, los accesos directos ni los procesos en marcha.

#![windows_subsystem = "windows"]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText};
use windows::core::{w, Interface, HSTRING};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{RegDeleteTreeW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONINFORMATION, MB_OK, MB_YESNO};

const PAYLOAD: &[u8] = include_bytes!("../payload.bin");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const ACCENT: Color32 = Color32::from_rgb(244, 246, 250);
const ON_ACCENT: Color32 = Color32::from_rgb(14, 16, 22);
const LOGO: &[u8] = include_bytes!("../../../assets/poro.png");
const PROCESSES: [&str; 4] = ["poro.exe", "poro-settings.exe", "poro-hub.exe", "poro-player.exe"];
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Poro";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VERB_KEY: &str = r"Software\Classes\SystemFileAssociations\.mp4\shell\PoroEdit";

struct Entry<'a> {
    path: String,
    raw_len: usize,
    data: &'a [u8],
}

/// Formato de `payload.bin`: por archivo, u16 longitud de ruta, ruta UTF-8, u64 tamaño
/// original, u64 tamaño comprimido y los datos comprimidos con zlib.
fn entries() -> Vec<Entry<'static>> {
    let mut out = Vec::new();
    let mut p = PAYLOAD;
    while p.len() > 18 {
        let plen = u16::from_le_bytes([p[0], p[1]]) as usize;
        let path = String::from_utf8_lossy(&p[2..2 + plen]).into_owned();
        let rest = &p[2 + plen..];
        let raw_len = u64::from_le_bytes(rest[..8].try_into().unwrap()) as usize;
        let comp = u64::from_le_bytes(rest[8..16].try_into().unwrap()) as usize;
        out.push(Entry { path, raw_len, data: &rest[16..16 + comp] });
        p = &rest[16 + comp..];
    }
    out
}

fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map_or_else(|| PathBuf::from(r"C:\Poro"), |p| PathBuf::from(p).join("Programs").join("Poro"))
}

fn hidden(program: &str, args: &[&str]) {
    use std::os::windows::process::CommandExt;
    let _ = Command::new(program).args(args).creation_flags(0x0800_0000).status();
}

fn stop_running() {
    for p in PROCESSES {
        hidden("taskkill", &["/F", "/IM", p]);
    }
    std::thread::sleep(std::time::Duration::from_millis(600));
}

fn reg_str(key: &str, name: &str, value: &str) {
    let v: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_SZ.0, Some(v.as_ptr().cast()), (v.len() * 2) as u32);
    }
}

fn reg_dword(key: &str, name: &str, value: u32) {
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_DWORD.0, Some((&raw const value).cast()), 4);
    }
}

fn reg_read(key: &str, name: &str) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)).ok().ok()?;
    }
    let n = (len as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// Instalación previa de Poro en este usuario, con lo que hay que respetar al actualizar.
struct Existing {
    version: String,
    dir: PathBuf,
    autostart: bool,
    desktop_icon: bool,
}

/// ¿Hay un proceso con este nombre de ejecutable en marcha?
fn running(image: &str) -> bool {
    use std::os::windows::process::CommandExt;
    Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {image}"), "/NH"])
        .creation_flags(0x0800_0000)
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains(image))
}

fn detect_existing() -> Option<Existing> {
    let dir = PathBuf::from(reg_read(UNINSTALL_KEY, "InstallLocation")?);
    if !dir.join("poro.exe").exists() {
        return None;
    }
    Some(Existing {
        version: reg_read(UNINSTALL_KEY, "DisplayVersion").unwrap_or_default(),
        dir,
        autostart: reg_read(RUN_KEY, "Poro").is_some(),
        desktop_icon: desktop().exists(),
    })
}

/// La primera versión se registró como 0.1.0 y se conoce como 1.0.0.
fn shown_version(v: &str) -> String {
    if v == "0.1.0" { "1.0.0".into() } else { v.into() }
}

fn version_key(v: &str) -> Vec<u32> {
    shown_version(v).split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn shortcut(lnk: &Path, target: &Path, args: &str, dir: &Path) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        link.SetPath(&HSTRING::from(target.as_os_str())).map_err(|e| e.to_string())?;
        link.SetArguments(&HSTRING::from(args)).map_err(|e| e.to_string())?;
        link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str())).map_err(|e| e.to_string())?;
        link.SetDescription(w!("Poro: graba tus mejores momentos")).map_err(|e| e.to_string())?;
        let file: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        if let Some(parent) = lnk.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        file.Save(&HSTRING::from(lnk.as_os_str()), true).map_err(|e| e.to_string())
    }
}

fn start_menu() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join(r"Microsoft\Windows\Start Menu\Programs\Poro.lnk")
}

fn desktop() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join(r"Desktop\Poro.lnk")
}

#[derive(Clone)]
struct Options {
    dir: PathBuf,
    desktop_icon: bool,
    autostart: bool,
    /// Pruebas: solo copia archivos.
    files_only: bool,
    /// Carpeta de una instalación anterior de la que traer la configuración.
    previous_dir: Option<PathBuf>,
}

fn install(opts: &Options, progress: &AtomicUsize) -> Result<(), String> {
    // Lo que estaba abierto (la bandeja y/o el hub, que puede ser quien lanzó la actualización)
    // se vuelve a abrir al terminar. Hay que mirarlo antes de cerrarlo.
    let (tray_was_open, hub_was_open) = (running("poro.exe"), running("poro-hub.exe"));
    if !opts.files_only {
        stop_running();
    }
    // Actualización: la configuración (config.toml) no viaja en el instalador, así que se
    // conserva sola; además se guarda una copia por si acaso y, si se cambia de carpeta, se trae.
    let config = opts.dir.join("config.toml");
    if config.exists() {
        let _ = std::fs::copy(&config, opts.dir.join("config.anterior.toml"));
    } else if let Some(old) = opts.previous_dir.as_ref().filter(|d| **d != opts.dir) {
        let _ = std::fs::create_dir_all(&opts.dir);
        let _ = std::fs::copy(old.join("config.toml"), &config);
    }
    let all = entries();
    for (i, e) in all.iter().enumerate() {
        let target = opts.dir.join(e.path.replace('/', "\\"));
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|er| format!("{}: {er}", parent.display()))?;
        }
        let mut raw = Vec::with_capacity(e.raw_len);
        flate2::read::ZlibDecoder::new(e.data).read_to_end(&mut raw).map_err(|er| format!("{}: {er}", e.path))?;
        std::fs::write(&target, raw).map_err(|er| format!("{}: {er}", target.display()))?;
        progress.store((i + 1) * 100 / all.len().max(1), Relaxed);
    }
    // El hub sustituye al antiguo editor independiente.
    let _ = std::fs::remove_file(opts.dir.join("poro-player.exe"));
    // Vosk y su modelo español (más de 100 MB) ya no se usan: el detector de voz es openWakeWord.
    for stale in ["libvosk.dll", "libgcc_s_seh-1.dll", "libstdc++-6.dll", "libwinpthread-1.dll"] {
        let _ = std::fs::remove_file(opts.dir.join(stale));
    }
    let _ = std::fs::remove_dir_all(opts.dir.join("model"));
    if opts.files_only {
        return Ok(());
    }
    let exe = opts.dir.join("poro.exe");
    let uninstaller = opts.dir.join("uninstall.exe");
    if let Ok(me) = std::env::current_exe() {
        std::fs::copy(me, &uninstaller).map_err(|e| format!("uninstall.exe: {e}"))?;
    }
    // Los accesos directos abren el hub (la biblioteca); `--iniciar` arranca también la grabación
    // si la bandeja no está en marcha.
    let hub = opts.dir.join("poro-hub.exe");
    shortcut(&start_menu(), &hub, "--iniciar", &opts.dir)?;
    if opts.desktop_icon {
        let _ = shortcut(&desktop(), &hub, "--iniciar", &opts.dir);
    }
    if opts.autostart {
        reg_str(RUN_KEY, "Poro", &format!("\"{}\"", exe.display()));
    }
    reg_str(UNINSTALL_KEY, "DisplayName", "Poro");
    reg_str(UNINSTALL_KEY, "DisplayVersion", VERSION);
    reg_str(UNINSTALL_KEY, "Publisher", "Poro");
    reg_str(UNINSTALL_KEY, "InstallLocation", &opts.dir.to_string_lossy());
    reg_str(UNINSTALL_KEY, "DisplayIcon", &exe.to_string_lossy());
    reg_str(UNINSTALL_KEY, "UninstallString", &format!("\"{}\" --uninstall", uninstaller.display()));
    reg_dword(UNINSTALL_KEY, "NoModify", 1);
    reg_dword(UNINSTALL_KEY, "NoRepair", 1);
    reg_dword(UNINSTALL_KEY, "EstimatedSize", (all.iter().map(|e| e.raw_len).sum::<usize>() / 1024) as u32);
    if tray_was_open {
        let _ = Command::new(&exe).current_dir(&opts.dir).spawn();
    }
    if hub_was_open {
        let _ = Command::new(&hub).current_dir(&opts.dir).spawn();
    }
    Ok(())
}

fn uninstall() {
    let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(default_dir);
    let ask = HSTRING::from("¿Quitar Poro de este equipo? Tus clips no se borran.");
    let answer = unsafe { MessageBoxW(None, &ask, w!("Poro"), MB_YESNO | MB_ICONINFORMATION) };
    if answer != IDYES {
        return;
    }
    stop_running();
    let _ = std::fs::remove_file(start_menu());
    let _ = std::fs::remove_file(desktop());
    unsafe {
        for key in [UNINSTALL_KEY, VERB_KEY] {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key));
        }
        let _ = windows::Win32::System::Registry::RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_KEY), &HSTRING::from("Poro"));
    }
    // La carpeta contiene este mismo programa: se borra desde fuera, un momento después.
    use std::os::windows::process::CommandExt;
    let script = format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
    let _ = Command::new("cmd").args(["/C", &script]).creation_flags(0x0800_0000).spawn();
    unsafe {
        MessageBoxW(None, w!("Poro se ha quitado."), w!("Poro"), MB_OK | MB_ICONINFORMATION);
    }
}

#[derive(PartialEq)]
enum Stage {
    Ask,
    Working,
    Done,
}

/// Decodifica el logo (PNG RGBA de 256x256) para la ventana y la cabecera.
fn logo_rgba() -> (Vec<u8>, u32, u32) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(LOGO)).read_info().expect("logo válido");
    let mut buf = vec![0; reader.output_buffer_size().expect("tamaño del logo")];
    let info = reader.next_frame(&mut buf).expect("logo válido");
    buf.truncate(info.buffer_size());
    (buf, info.width, info.height)
}

struct Setup {
    logo: egui::TextureHandle,
    shown: std::time::Instant,
    dir: String,
    desktop_icon: bool,
    autostart: bool,
    existing: Option<Existing>,
    stage: Stage,
    progress: Arc<AtomicUsize>,
    result: Arc<Mutex<Option<Result<(), String>>>>,
}

impl Setup {
    fn start(&mut self, ctx: &egui::Context) {
        self.stage = Stage::Working;
        let opts = Options {
            dir: PathBuf::from(self.dir.trim()),
            desktop_icon: self.desktop_icon,
            autostart: self.autostart,
            files_only: false,
            previous_dir: self.existing.as_ref().map(|e| e.dir.clone()),
        };
        let (progress, result, ctx) = (self.progress.clone(), self.result.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = install(&opts, &progress);
            *result.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::from_rgb(20, 22, 29);
    v.widgets.inactive.bg_fill = Color32::from_rgb(43, 47, 60);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(43, 47, 60);
    v.selection.bg_fill = Color32::from_rgb(86, 92, 108);
    v.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
    ctx.set_visuals(v);
    ctx.style_mut(|s| s.spacing.item_spacing = egui::vec2(10.0, 10.0));
}

impl eframe::App for Setup {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self.stage == Stage::Working && self.result.lock().unwrap().is_some() {
            self.stage = Stage::Done;
        }
        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(egui::Margin::same(28)).fill(Color32::from_rgb(20, 22, 29))).show(ctx, |ui| {
            // Entrada suave: el logo aparece con un pequeño rebote y el texto se desvanece.
            let t = (self.shown.elapsed().as_secs_f32() / 0.45).min(1.0);
            let ease = 1.0 - (1.0 - t).powi(3);
            if t < 1.0 {
                ctx.request_repaint();
            }
            ui.set_opacity(ease);
            ui.horizontal(|ui| {
                let size = 46.0 * (0.7 + 0.3 * ease);
                let (r, _) = ui.allocate_exact_size(egui::vec2(46.0, 46.0), egui::Sense::hover());
                let img = egui::Rect::from_center_size(r.center(), egui::vec2(size, size));
                ui.painter().image(self.logo.id(), img, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                ui.label(RichText::new("Poro").size(32.0).strong().color(Color32::WHITE));
            });
            ui.label(RichText::new("Graba tus mejores momentos: un atajo y el clip se guarda.").color(Color32::from_rgb(150, 156, 172)));
            ui.add_space(14.0);
            match self.stage {
                Stage::Ask => {
                    if let Some(old) = &self.existing {
                        let (from, to) = (version_key(&old.version), version_key(VERSION));
                        let (badge, text, color) = match from.cmp(&to) {
                            std::cmp::Ordering::Less => (
                                format!("ACTUALIZACIÓN  {} → {VERSION}", shown_version(&old.version)),
                                "Ya tienes Poro instalado: se actualiza sin perder tus ajustes, pistas ni clips.".to_string(),
                                ACCENT,
                            ),
                            std::cmp::Ordering::Equal => (
                                format!("YA INSTALADA  {VERSION}"),
                                "Se puede reinstalar sin perder tus ajustes.".to_string(),
                                Color32::from_rgb(90, 110, 160),
                            ),
                            std::cmp::Ordering::Greater => (
                                format!("VERSIÓN MÁS NUEVA INSTALADA  {}", shown_version(&old.version)),
                                format!("Se instalará la {VERSION} y se conservan tus ajustes."),
                                Color32::from_rgb(200, 150, 50),
                            ),
                        };
                        egui::Frame::new().fill(color.gamma_multiply(0.22)).stroke(egui::Stroke::new(1.0_f32, color)).corner_radius(8.0).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(badge).strong().size(15.0).color(Color32::WHITE));
                            ui.label(RichText::new(text).color(Color32::from_rgb(215, 220, 232)));
                        });
                    }
                    ui.label("Carpeta de instalación");
                    ui.add(egui::TextEdit::singleline(&mut self.dir).desired_width(f32::INFINITY));
                    ui.checkbox(&mut self.desktop_icon, "Crear acceso directo en el escritorio");
                    ui.checkbox(&mut self.autostart, "Iniciar Poro con Windows");
                    ui.add_space(8.0);
                    ui.label(RichText::new(if self.existing.is_some() { "Poro se cerrará un momento para actualizarse." } else { "Las pistas de audio y la carpeta de clips se configuran después, desde Ajustes." }).size(12.5).color(Color32::from_rgb(150, 156, 172)));
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                        if ui.add_sized(egui::vec2(140.0, 36.0), egui::Button::new(RichText::new(match &self.existing { None => "Instalar", Some(e) if version_key(&e.version) < version_key(VERSION) => "Actualizar", Some(_) => "Reinstalar" }).strong().color(ON_ACCENT)).fill(ACCENT).corner_radius(8.0)).clicked() {
                            self.start(ctx);
                        }
                    });
                }
                Stage::Working => {
                    ui.label("Instalando…");
                    ui.add(egui::ProgressBar::new(self.progress.load(Relaxed) as f32 / 100.0).fill(ACCENT).animate(true));
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                Stage::Done => {
                    let result = self.result.lock().unwrap().clone().unwrap_or(Ok(()));
                    match result {
                        Ok(()) => {
                            ui.label(RichText::new(if self.existing.is_some() { format!("Listo. Poro está en la versión {VERSION}.") } else { "Listo. Poro está instalado.".into() }).size(18.0).color(Color32::WHITE));
                            ui.label("Aparecerá un icono en la bandeja de Windows (junto al reloj). F9 guarda un clip.");
                            ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                                ui.horizontal(|ui| {
                                    if ui.add_sized(egui::vec2(130.0, 36.0), egui::Button::new(RichText::new("Abrir Poro").strong().color(ON_ACCENT)).fill(ACCENT).corner_radius(8.0)).clicked() {
                                        let _ = Command::new(PathBuf::from(self.dir.trim()).join("poro.exe")).current_dir(self.dir.trim()).spawn();
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                    }
                                    if ui.add_sized(egui::vec2(100.0, 36.0), egui::Button::new("Cerrar").corner_radius(8.0)).clicked() {
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                    }
                                });
                            });
                        }
                        Err(e) => {
                            ui.label(RichText::new("No se pudo instalar").size(18.0).color(Color32::from_rgb(255, 120, 110)));
                            ui.label(e);
                            if ui.button("Cerrar").clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        }
                    }
                }
            }
        });
    }
}

fn main() -> eframe::Result {
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(windows::core::w!("Poro.Clips"));
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--uninstall") {
        uninstall();
        return Ok(());
    }
    if args.iter().any(|a| a == "--silent") {
        let existing = detect_existing();
        let dir = args
            .iter()
            .position(|a| a == "--dir")
            .and_then(|i| args.get(i + 1))
            .map_or_else(|| existing.as_ref().map_or_else(default_dir, |e| e.dir.clone()), PathBuf::from);
        let opts = Options {
            dir,
            desktop_icon: existing.as_ref().is_some_and(|e| e.desktop_icon),
            autostart: existing.as_ref().is_some_and(|e| e.autostart),
            files_only: args.iter().any(|a| a == "--test"),
            previous_dir: existing.as_ref().map(|e| e.dir.clone()),
        };
        let code = match install(&opts, &AtomicUsize::new(0)) {
            Ok(()) => 0,
            Err(e) => {
                let _ = std::fs::write(std::env::temp_dir().join("poro-setup-error.txt"), e);
                1
            }
        };
        std::process::exit(code);
    }
    let title = if detect_existing().is_some() { format!("Actualizar Poro a la {VERSION}") } else { format!("Instalar Poro {VERSION}") };
    let (rgba, iw, ih) = logo_rgba();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([560.0, 440.0])
            .with_resizable(false)
            .with_icon(egui::IconData { rgba, width: iw, height: ih }),
        ..Default::default()
    };
    eframe::run_native(
        "Instalar Poro",
        options,
        Box::new(|cc| {
            style(&cc.egui_ctx);
            let existing = detect_existing();
            let (rgba, lw, lh) = logo_rgba();
            let logo = cc.egui_ctx.load_texture("logo", egui::ColorImage::from_rgba_unmultiplied([lw as usize, lh as usize], &rgba), egui::TextureOptions::LINEAR);
            Ok(Box::new(Setup {
                logo,
                shown: std::time::Instant::now(),
                dir: existing.as_ref().map_or_else(default_dir, |e| e.dir.clone()).to_string_lossy().into_owned(),
                desktop_icon: existing.as_ref().is_none_or(|e| e.desktop_icon),
                autostart: existing.as_ref().is_some_and(|e| e.autostart),
                existing,
                stage: Stage::Ask,
                progress: Arc::new(AtomicUsize::new(0)),
                result: Arc::new(Mutex::new(None)),
            }))
        }),
    )
}
