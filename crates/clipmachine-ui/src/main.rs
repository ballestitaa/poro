//! Ventana de ajustes de Poro. Es un proceso aparte que lanza la bandeja: solo
//! consume memoria mientras está abierta. Termina con código 10 si guardó cambios.

#![windows_subsystem = "windows"]

use std::path::PathBuf;

use clipmachine_core::{parse_hotkey, Config, TrackConfig, TrackKind, MAX_TRACKS};
use eframe::egui::{self, Color32, RichText, Stroke};

// El aspecto es el mismo que el del hub: se comparte el archivo en vez de duplicarlo.
#[allow(dead_code)]
#[path = "../../clipmachine-player/src/theme.rs"]
mod theme;
use theme::{action_button, anim, bold, bold_font, ic, logo_texture, mix, paint_icon, paint_logo, panel_card, window_icon, Kind, ACCENT, BG, CARD, FIELD, MUTED, ON_ACCENT, RAIL, SELECTED, TEXT};

/// Código de salida que la bandeja interpreta como "guardado, recarga".
const EXIT_SAVED: i32 = 10;

const RESOLUTIONS: [(&str, u32, u32); 4] =
    [("Como mi pantalla", 0, 0), ("1440p (2560×1440)", 2560, 1440), ("1080p (1920×1080)", 1920, 1080), ("720p (1280×720)", 1280, 720)];
const FPS: [u32; 5] = [30, 60, 90, 120, 144];
const QUALITY: [(&str, u32); 5] = [("Ligera · 12 Mbps", 12), ("Equilibrada · 20 Mbps", 20), ("Alta · 24 Mbps", 24), ("Muy alta · 30 Mbps", 30), ("Máxima · 50 Mbps", 50)];

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Clips,
    Voice,
    Alerts,
    Video,
    Tracks,
    About,
}

impl Section {
    const ALL: [Section; 6] = [Section::Clips, Section::Voice, Section::Alerts, Section::Video, Section::Tracks, Section::About];

    fn glyph(self) -> &'static str {
        match self {
            Section::Clips => ic::FOLDER,
            Section::Voice => ic::MIC,
            Section::Alerts => "\u{EA8F}",
            Section::Video => ic::LIBRARY,
            Section::Tracks => "\u{E767}",
            Section::About => ic::INFO,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Section::Clips => "Clips",
            Section::Voice => "Voz",
            Section::Alerts => "Avisos",
            Section::Video => "Vídeo",
            Section::Tracks => "Pistas de audio",
            Section::About => "Acerca de",
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Section::Clips => "Qué se guarda, cuánto dura y dónde",
            Section::Voice => "Guarda un clip diciendo tu frase, sin tocar el teclado",
            Section::Alerts => "Qué pasa cuando se guarda un clip",
            Section::Video => "Resolución, fotogramas por segundo y calidad de lo que se graba",
            Section::Tracks => "Cada pista queda separada dentro del mismo MP4",
            Section::About => "Tu versión de Poro y una tontería",
        }
    }
}

/// Resultado de la búsqueda manual de actualizaciones.
enum UpdateCheck {
    Idle,
    Checking,
    UpToDate,
    Available(clipmachine_core::update::Release),
    Installing,
    Failed(String),
}

struct App {
    update: std::sync::Arc<std::sync::Mutex<UpdateCheck>>,
    logo: egui::TextureHandle,
    section_since: std::time::Instant,
    shown_section: Section,
    section: Section,
    path: PathBuf,
    cfg: Config,
    running: Vec<String>,
    capturing_key: bool,
    new_name: String,
    new_kind: TrackKind,
    new_proc: String,
    new_device: Option<String>,
    mics: Vec<String>,
    outputs: Vec<String>,
    /// Tamaño de cada monitor conectado, en el orden de `monitor` en la configuración.
    monitors: Vec<(u32, u32)>,
    /// Poro está en el arranque de Windows de este usuario.
    autostart: bool,
    error: Option<String>,
}

/// «Iniciar Poro con Windows»: la misma entrada `Run` del usuario que escribe el instalador.
mod autostart {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

    const KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    const NAME: PCWSTR = w!("Poro");

    pub fn is_on() -> bool {
        unsafe { RegGetValueW(HKEY_CURRENT_USER, KEY, NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
    }

    pub fn set(on: bool) -> Result<(), String> {
        let result = if on {
            let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("poro.exe")));
            let exe = exe.filter(|p| p.is_file()).ok_or("no se encontró poro.exe junto a los ajustes")?;
            let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain(Some(0)).collect();
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, KEY, NAME, REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32) }
        } else {
            unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, NAME) }
        };
        if result == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("Windows no dejó cambiar el arranque (error {})", result.0))
        }
    }
}

fn running_exes() -> Vec<String> {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let mut names = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return names };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let n = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            names.push(String::from_utf16_lossy(&entry.szExeFile[..n]));
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
    }
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    // Fuera procesos de sistema que nadie querría grabar.
    names.retain(|n| !["system", "registry", "svchost.exe", "csrss.exe", "conhost.exe", "dwm.exe"].contains(&n.to_lowercase().as_str()));
    names
}

impl App {
    fn new(path: PathBuf, logo: egui::TextureHandle) -> Self {
        let cfg = Config::load(&path).unwrap_or_default();
        Self {
            update: std::sync::Arc::new(std::sync::Mutex::new(UpdateCheck::Idle)),
            logo,
            section_since: std::time::Instant::now(),
            shown_section: Section::Clips,
            section: Section::Clips,
            path,
            cfg,
            running: running_exes(),
            capturing_key: false,
            new_name: String::new(),
            new_kind: TrackKind::Microphone,
            new_proc: String::new(),
            new_device: None,
            mics: clipmachine_audio::list_devices(TrackKind::Microphone),
            outputs: clipmachine_audio::list_devices(TrackKind::System),
            monitors: clipmachine_capture::list_monitors(),
            autostart: autostart::is_on(),
            error: None,
        }
    }

    /// Guarda solo el umbral de voz en `config.toml` (sin los demás cambios sin guardar de esta
    /// ventana) para que la bandeja lo aplique al momento.
    fn apply_threshold(&mut self) {
        if let Ok(mut disk) = Config::load(&self.path) {
            disk.voice.threshold = self.cfg.voice.threshold;
            let _ = disk.save(&self.path);
        }
    }

    /// Guarda al momento solo si la voz está activada (botón de pausa), sin tocar el resto.
    fn apply_voice_enabled(&mut self) {
        if let Ok(mut disk) = Config::load(&self.path) {
            disk.voice.enabled = self.cfg.voice.enabled;
            let _ = disk.save(&self.path);
        }
    }

    /// Barra con la probabilidad que está sacando el detector ahora mismo y una marca en el
    /// umbral: cuando la barra pasa de la marca, cuenta como acierto.
    fn level_meter(&self, ui: &mut egui::Ui) {
        let paths = clipmachine_voice::Paths::beside_exe();
        clipmachine_voice::custom::mark_monitor(&paths);
        let prob = clipmachine_voice::custom::read_level(&paths);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width().min(520.0), 16.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 8.0, FIELD);
        let threshold = self.cfg.voice.threshold;
        if let Some(prob) = prob {
            let fill = egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + rect.width() * prob.clamp(0.0, 1.0), rect.bottom()));
            p.rect_filled(fill, 8.0, if prob >= threshold { Color32::from_rgb(90, 200, 120) } else { ACCENT });
        }
        let x = rect.left() + rect.width() * threshold;
        p.line_segment([egui::pos2(x, rect.top() - 2.0), egui::pos2(x, rect.bottom() + 2.0)], Stroke::new(2.0_f32, Color32::from_rgb(255, 190, 90)));
        let text = match prob {
            Some(prob) => format!("Ahora: {:.0} %  ·  umbral: {:.0} %", prob * 100.0, threshold * 100.0),
            None => "Sin señal: Poro tiene que estar grabando y con la voz activada".to_string(),
        };
        ui.label(RichText::new(text).size(12.0).color(MUTED));
    }

    fn save(&mut self) {
        match self.cfg.validate().and_then(|()| self.cfg.save(&self.path)) {
            Ok(()) => std::process::exit(EXIT_SAVED),
            Err(e) => self.error = Some(e.to_string()),
        }
    }
}

fn card(ui: &mut egui::Ui, title: &str, subtitle: &str, body: impl FnOnce(&mut egui::Ui)) {
    panel_card(ui, |ui| {
        ui.label(bold(title, 17.0).color(Color32::WHITE));
        if !subtitle.is_empty() {
            ui.label(RichText::new(subtitle).size(13.0).color(MUTED));
        }
        ui.add_space(10.0);
        ui.spacing_mut().item_spacing.y = 10.0;
        body(ui);
    });
    ui.add_space(10.0);
}

/// Interruptor con su texto al lado.
fn toggle(ui: &mut egui::Ui, on: &mut bool, label: &str) {
    ui.horizontal(|ui| {
        let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(40.0, 22.0), egui::Sense::click());
        if resp.clicked() {
            *on = !*on;
            resp.mark_changed();
        }
        let t = anim(ui.ctx(), (resp.id, "on"), *on, 0.18);
        let hover = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.12);
        if (t > 0.0 && t < 1.0) || (hover > 0.0 && hover < 1.0) {
            ui.ctx().request_repaint();
        }
        let off = Color32::from_rgb(52, 68, 90);
        ui.painter().rect_filled(rect, 11.0, mix(mix(off, Color32::from_rgb(66, 86, 112), hover), ACCENT, t));
        let x = rect.min.x + 11.0 + t * (rect.width() - 22.0);
        ui.painter().circle_filled(egui::pos2(x, rect.center().y), 8.0 + 1.0 * hover, mix(Color32::WHITE, ON_ACCENT, t));
        ui.label(RichText::new(label).color(TEXT));
    });
}

/// Tarjetas de calidad seleccionables (como los preajustes de Medal).
fn quality_cards(ui: &mut egui::Ui, bitrate_bps: &mut u32) {
    let mbps = *bitrate_bps / 1_000_000;
    let gap = 10.0;
    let w = (ui.available_width() - gap * 4.0) / 5.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (name, m) in QUALITY {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 74.0), egui::Sense::click());
            let selected = mbps == m;
            let hover = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.14);
            let sel = anim(ui.ctx(), (resp.id, "sel"), selected, 0.2);
            if (hover > 0.0 && hover < 1.0) || (sel > 0.0 && sel < 1.0) {
                ui.ctx().request_repaint();
            }
            let rect = rect.translate(egui::vec2(0.0, -2.0 * hover));
            let p = ui.painter();
            p.rect_filled(rect, 10.0, mix(mix(FIELD, Color32::from_rgb(40, 56, 76), hover), SELECTED, sel));
            if sel > 0.0 {
                p.rect_stroke(rect, 10.0, Stroke::new(1.5_f32, Color32::WHITE.gamma_multiply(sel)), egui::StrokeKind::Inside);
                paint_icon(p, rect.right_top() + egui::vec2(-16.0, 16.0), "\u{E73E}", 14.0 * sel, ACCENT);
            }
            let (title, detail) = name.split_once(" · ").unwrap_or((name, ""));
            p.text(rect.min + egui::vec2(14.0, 16.0), egui::Align2::LEFT_CENTER, title, bold_font(14.5), Color32::WHITE);
            p.text(rect.min + egui::vec2(14.0, 42.0), egui::Align2::LEFT_CENTER, detail, egui::FontId::proportional(12.5), MUTED);
            if resp.clicked() {
                *bitrate_bps = m * 1_000_000;
            }
        }
    });
    if !QUALITY.iter().any(|(_, m)| *m == mbps) {
        ui.label(RichText::new(format!("Calidad personalizada del config.toml: {mbps} Mbps")).size(12.0).color(MUTED));
    }
}

fn row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(190.0, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_size(egui::vec2(190.0, 24.0));
            ui.label(RichText::new(label).color(Color32::from_rgb(204, 218, 234)));
        });
        add(ui);
    });
}

/// Selector de dispositivo: «Predeterminado de Windows» o uno de la lista.
fn device_picker(ui: &mut egui::Ui, id: impl std::hash::Hash, current: &mut Option<String>, names: &[String], width: f32) {
    let shown = current.clone().unwrap_or_else(|| "Predeterminado de Windows".into());
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(width).show_ui(ui, |ui| {
        ui.selectable_value(current, None, "Predeterminado de Windows");
        for n in names {
            ui.selectable_value(current, Some(n.clone()), n);
        }
    });
}

/// Abre el hub con la biblioteca de clips (otro proceso, junto a este ejecutable).
fn open_hub(page: Option<&str>) {
    if let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("poro-hub.exe"))) {
        let _ = std::process::Command::new(exe).args(page).spawn();
    }
}

fn key_name(key: egui::Key) -> String {
    key.name().to_string()
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Captura del atajo: la siguiente tecla (con sus modificadores) lo sustituye.
        if self.capturing_key {
            let events = ctx.input(|i| i.events.clone());
            for e in events {
                if let egui::Event::Key { key, pressed: true, modifiers, .. } = e {
                    if key == egui::Key::Escape {
                        self.capturing_key = false;
                        break;
                    }
                    let mut s = String::new();
                    if modifiers.ctrl {
                        s += "Ctrl+";
                    }
                    if modifiers.alt {
                        s += "Alt+";
                    }
                    if modifiers.shift {
                        s += "Shift+";
                    }
                    s += &key_name(key);
                    if parse_hotkey(&s).is_some() {
                        self.cfg.hotkey = s;
                        self.capturing_key = false;
                    }
                }
            }
        }

        egui::TopBottomPanel::bottom("footer")
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(RAIL).inner_margin(egui::Margin::symmetric(20, 12)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(e) = &self.error {
                        ui.label(RichText::new(e).color(Color32::from_rgb(255, 120, 120)));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if action_button(ui, ic::SAVE, "Guardar y aplicar", 180.0, Kind::Primary).clicked() {
                            self.save();
                        }
                        if action_button(ui, "", "Cancelar", 100.0, Kind::Normal).clicked() {
                            std::process::exit(0);
                        }
                    });
                });
            });

        egui::SidePanel::left("nav").exact_width(236.0).resizable(false).show_separator_line(false).frame(egui::Frame::new().fill(RAIL).inner_margin(egui::Margin::same(14))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (logo, lresp) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                let hover = anim(ctx, "logo-hover", lresp.hovered(), 0.18);
                if hover > 0.0 && hover < 1.0 {
                    ctx.request_repaint();
                }
                let size = 32.0 + 4.0 * hover;
                paint_logo(ui.painter(), &self.logo, egui::Rect::from_center_size(logo.center(), egui::vec2(size, size)));
                ui.label(bold("Ajustes", 20.0).color(Color32::WHITE));
            });
            ui.add_space(14.0);
            for s in Section::ALL {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 42.0), egui::Sense::click());
                let selected = self.section == s;
                let hover = anim(ctx, (resp.id, "hover"), resp.hovered(), 0.14);
                let sel = anim(ctx, (resp.id, "sel"), selected, 0.2);
                if (hover > 0.0 && hover < 1.0) || (sel > 0.0 && sel < 1.0) {
                    ctx.request_repaint();
                }
                let p = ui.painter();
                p.rect_filled(rect, 10.0, mix(mix(RAIL, CARD, hover), SELECTED, sel));
                if sel > 0.0 {
                    p.rect_filled(egui::Rect::from_center_size(rect.left_center() + egui::vec2(3.0, 0.0), egui::vec2(3.0, 20.0 * sel)), 2.0, ACCENT);
                }
                paint_icon(p, rect.left_center() + egui::vec2(22.0 + 2.0 * sel, 0.0), s.glyph(), 16.0, mix(MUTED, ACCENT, sel.max(hover * 0.6)));
                p.text(rect.left_center() + egui::vec2(44.0 + 2.0 * sel, 0.0), egui::Align2::LEFT_CENTER, s.title(), if selected { bold_font(14.5) } else { egui::FontId::proportional(14.5) }, mix(Color32::from_rgb(196, 210, 226), Color32::WHITE, sel));
                if resp.clicked() {
                    self.section = s;
                }
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                if action_button(ui, ic::LIBRARY, "Biblioteca de clips", ui.available_width(), Kind::Normal).clicked() {
                    open_hub(None);
                }
            });
        });

        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 32, right: 14, top: 22, bottom: 0 })).show(ctx, |ui| {
            if self.section != self.shown_section {
                self.shown_section = self.section;
                self.section_since = std::time::Instant::now();
            }
            let t = (self.section_since.elapsed().as_secs_f32() / 0.22).min(1.0);
            let fade = egui::emath::easing::cubic_out(t);
            if t < 1.0 {
                ctx.request_repaint();
            }
            ui.set_opacity(fade);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space((1.0 - fade) * 12.0);
                ui.set_max_width((ui.available_width() - 14.0).min(860.0));
                ui.label(bold(self.section.title(), 24.0).color(Color32::WHITE));
                ui.label(RichText::new(self.section.blurb()).color(MUTED));
                ui.add_space(14.0);
                match self.section {
                    Section::Clips => {
                card(ui, "Clips", "Qué se guarda y dónde", |ui| {
                    row(ui, "Carpeta", |ui| {
                        let mut text = self.cfg.output_dir.to_string_lossy().into_owned();
                        if ui.add(egui::TextEdit::singleline(&mut text).desired_width(ui.available_width() - 110.0)).changed() {
                            self.cfg.output_dir = PathBuf::from(text);
                        }
                        if ui.button("Examinar…").clicked() {
                            if let Some(dir) = rfd::FileDialog::new().set_directory(&self.cfg.output_dir).pick_folder() {
                                self.cfg.output_dir = dir;
                            }
                        }
                    });
                    row(ui, "Duración del clip", |ui| {
                        ui.add(egui::Slider::new(&mut self.cfg.clip_seconds, 5..=180).suffix(" s"));
                    });
                    row(ui, "Memoria de grabación", |ui| {
                        ui.add(egui::Slider::new(&mut self.cfg.buffer_seconds, 15..=600).suffix(" s"));
                    });
                    if self.cfg.buffer_seconds < self.cfg.clip_seconds {
                        self.cfg.buffer_seconds = self.cfg.clip_seconds;
                    }
                    let mb = u64::from(self.cfg.buffer_seconds) * u64::from(self.cfg.video.bitrate_bps) / 8 / 1_000_000;
                    ui.label(RichText::new(format!("Ocupa unos {mb} MB de RAM mientras graba")).size(12.0).color(MUTED));
                    row(ui, "Atajo para guardar", |ui| {
                        let label = if self.capturing_key { "Pulsa la combinación… (Esc cancela)".to_string() } else { self.cfg.hotkey.clone() };
                        if ui.add(egui::Button::new(RichText::new(label).strong()).min_size(egui::vec2(200.0, 24.0))).clicked() {
                            self.capturing_key = true;
                        }
                    });
                });
                        card(ui, "Espacio en disco", "Borra solos los clips más antiguos (van a la papelera). Los favoritos nunca se borran", |ui| {
                            let mut gb_on = self.cfg.retention.max_gb.is_some();
                            toggle(ui, &mut gb_on, "Limitar el espacio que ocupan los clips");
                            if gb_on != self.cfg.retention.max_gb.is_some() {
                                self.cfg.retention.max_gb = gb_on.then_some(20.0);
                            }
                            if let Some(gb) = &mut self.cfg.retention.max_gb {
                                row(ui, "Máximo", |ui| {
                                    ui.add(egui::DragValue::new(gb).range(1.0..=2000.0).speed(0.5).suffix(" GB"));
                                });
                            }
                            ui.add_space(4.0);
                            let mut days_on = self.cfg.retention.max_days.is_some();
                            toggle(ui, &mut days_on, "Borrar los clips de más de cierto tiempo");
                            if days_on != self.cfg.retention.max_days.is_some() {
                                self.cfg.retention.max_days = days_on.then_some(30);
                            }
                            if let Some(days) = &mut self.cfg.retention.max_days {
                                row(ui, "Antigüedad máxima", |ui| {
                                    ui.add(egui::DragValue::new(days).range(1..=3650).suffix(" días"));
                                });
                            }
                            ui.label(RichText::new("Se aplica al abrir Poro y cada vez que se guarda un clip.").size(12.0).color(MUTED));
                        });
                        card(ui, "Arranque", "Para no tener que abrir Poro antes de jugar", |ui| {
                            let mut on = self.autostart;
                            toggle(ui, &mut on, "Iniciar Poro con Windows");
                            if on != self.autostart {
                                match autostart::set(on) {
                                    Ok(()) => (self.autostart, self.error) = (on, None),
                                    Err(e) => self.error = Some(e),
                                }
                            }
                            ui.label(RichText::new("Se aplica al momento, sin pulsar Guardar.").size(12.0).color(MUTED));
                        });
                    }
                    Section::Voice => {
                card(ui, "Tu frase", "Crea la tuya, graba voces correctas cuando quieras y responde las dudas del detector", |ui| {
                    if action_button(ui, ic::MIC, "Abrir «Tu voz»", 190.0, Kind::Primary).clicked() {
                        open_hub(Some("--voz"));
                    }
                });
                card(ui, "Detección", "Usa el micrófono de las pistas de audio, sin conexión", |ui| {
                    toggle(ui, &mut self.cfg.voice.enabled, "Activar guardado por voz");
                    let label = if self.cfg.voice.enabled { "Pausar: no guardar clips por voz" } else { "Reanudar el guardado por voz" };
                    if ui.add(egui::Button::new(RichText::new(label).strong()).min_size(egui::vec2(260.0, 28.0))).clicked() {
                        self.cfg.voice.enabled = !self.cfg.voice.enabled;
                        self.apply_voice_enabled();
                    }
                    ui.label(RichText::new("La pausa se aplica al momento, sin pulsar Guardar.").size(12.0).color(MUTED));
                    ui.label(RichText::new("Tras un clip, espera 4 s antes de aceptar otro.").size(12.0).color(MUTED));
                    ui.add_space(8.0);
                    row(ui, "Sensibilidad", |ui| {
                        let slider = ui.add(egui::Slider::new(&mut self.cfg.voice.threshold, 0.45..=0.85).step_by(0.01).fixed_decimals(2));
                        // Al soltar el slider se aplica en vivo: la bandeja cambia el umbral sin reiniciarse.
                        if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
                            self.apply_threshold();
                        }
                    });
                    ui.label(RichText::new("Más bajo detecta la frase más fácil pero se equivoca más; más alto exige decirla claro.").size(12.0).color(MUTED));
                    ui.add_space(6.0);
                    self.level_meter(ui);
                    ui.add_space(8.0);
                    toggle(ui, &mut self.cfg.voice.save_doubts, "Guardar audio de las dudas para que la voz aprenda");
                    ui.label(RichText::new("Con una frase personalizada, si Poro duda sin disparar guarda 3 s de tu micro (máximo 30, se borran a los 3 días) para que los revises en «Tu voz». Se queda en tu PC.").size(12.0).color(MUTED));
                });
                    }
                    Section::Alerts => {
                card(ui, "Avisos", "Qué pasa cuando se guarda un clip", |ui| {
                    toggle(ui, &mut self.cfg.popup, "Mostrar tarjeta «Clip guardado» (clic para abrir el clip)");
                    ui.add_space(4.0);
                    toggle(ui, &mut self.cfg.sound, "Reproducir un sonido");
                });
                    }
                    Section::Video => {
                card(ui, "Vídeo", "Se graba tal cual lo ves: con la pantalla estirada si juegas estirado", |ui| {
                    row(ui, "Resolución", |ui| {
                        let current = RESOLUTIONS
                            .iter()
                            .find(|(_, w, h)| (*w, *h) == (self.cfg.video.width, self.cfg.video.height))
                            .map_or("Personalizada", |r| r.0);
                        egui::ComboBox::from_id_salt("res").selected_text(current).width(220.0).show_ui(ui, |ui| {
                            for (name, w, h) in RESOLUTIONS {
                                let selected = (self.cfg.video.width, self.cfg.video.height) == (w, h);
                                if ui.selectable_label(selected, name).clicked() {
                                    (self.cfg.video.width, self.cfg.video.height) = (w, h);
                                }
                            }
                        });
                    });
                    row(ui, "Fotogramas por segundo", |ui| {
                        egui::ComboBox::from_id_salt("fps").selected_text(format!("{} FPS", self.cfg.video.fps)).width(220.0).show_ui(ui, |ui| {
                            for f in FPS {
                                ui.selectable_value(&mut self.cfg.video.fps, f, format!("{f} FPS"));
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new("Calidad").color(TEXT));
                    ui.label(RichText::new("Más calidad usa más memoria y más GPU. Si notas tirones, baja un escalón.").size(12.5).color(MUTED));
                    ui.add_space(4.0);
                    quality_cards(ui, &mut self.cfg.video.bitrate_bps);
                    ui.add_space(8.0);
                    row(ui, "Monitor", |ui| {
                        let monitors = &self.monitors;
                        let name = |m: u32| match monitors.get(m as usize) {
                            Some((w, h)) => format!("Monitor {} ({w}×{h})", m + 1),
                            None => format!("Monitor {} (no conectado)", m + 1),
                        };
                        egui::ComboBox::from_id_salt("mon").selected_text(name(self.cfg.monitor)).width(220.0).show_ui(ui, |ui| {
                            for m in 0..monitors.len() as u32 {
                                ui.selectable_value(&mut self.cfg.monitor, m, name(m));
                            }
                        });
                    });
                });
                    }
                    Section::About => {
                card(ui, "Poro", "La versión que estás usando ahora", |ui| {
                    row(ui, "Versión", |ui| {
                        ui.label(RichText::new(env!("CARGO_PKG_VERSION")).strong().color(Color32::WHITE));
                    });
                    ui.add_space(6.0);
                    let state = self.update.clone();
                    let mut st = state.lock().unwrap();
                    let busy = matches!(*st, UpdateCheck::Checking | UpdateCheck::Installing);
                    match &*st {
                        UpdateCheck::Checking => {
                            ui.label(RichText::new("Buscando…").color(MUTED));
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
                        }
                        UpdateCheck::UpToDate => {
                            ui.label(RichText::new("Tienes la última versión.").color(Color32::from_rgb(80, 200, 120)));
                        }
                        UpdateCheck::Available(r) => {
                            ui.label(RichText::new(format!("Hay una versión nueva: {}", r.version)).color(Color32::WHITE));
                        }
                        UpdateCheck::Installing => {
                            ui.label(RichText::new("Instalando: Poro se cerrará y volverá a abrirse solo.").color(MUTED));
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
                        }
                        UpdateCheck::Failed(e) => {
                            ui.label(RichText::new(e).color(Color32::from_rgb(235, 100, 100)));
                        }
                        UpdateCheck::Idle => {}
                    }
                    ui.add_space(6.0);
                    let available = if let UpdateCheck::Available(r) = &*st { Some(r.clone()) } else { None };
                    let ctx = ui.ctx().clone();
                    if let Some(r) = available {
                        if ui.add(egui::Button::new(RichText::new("Actualizar ahora").strong()).min_size(egui::vec2(200.0, 28.0))).clicked() {
                            *st = UpdateCheck::Installing;
                            let state = self.update.clone();
                            std::thread::spawn(move || {
                                let res = clipmachine_core::update::download_and_install(&r);
                                *state.lock().unwrap() = match res {
                                    Ok(()) => UpdateCheck::UpToDate,
                                    Err(e) => UpdateCheck::Failed(e),
                                };
                                ctx.request_repaint();
                            });
                        }
                    } else if ui.add_enabled(!busy, egui::Button::new("Buscar actualizaciones").min_size(egui::vec2(200.0, 28.0))).clicked() {
                        *st = UpdateCheck::Checking;
                        let state = self.update.clone();
                        std::thread::spawn(move || {
                            let res = match clipmachine_core::update::latest() {
                                None => UpdateCheck::Failed("No se pudo consultar GitHub: comprueba tu conexión.".into()),
                                Some(r) if clipmachine_core::update::is_newer(env!("CARGO_PKG_VERSION"), &r.version) => UpdateCheck::Available(r),
                                Some(_) => UpdateCheck::UpToDate,
                            };
                            *state.lock().unwrap() = res;
                            ctx.request_repaint();
                        });
                    }
                });
                        card(ui, "Broma", "Porque sí", |ui| {
                            toggle(ui, &mut self.cfg.giant_poro, "Poro gigante en toda la pantalla al guardar un clip");
                            ui.label(RichText::new("Dura segundo y medio, no roba el ratón ni el teclado y no sale en tus clips. Pulsa «Guardar y aplicar» para cambiarlo.").size(12.0).color(MUTED));
                        });
                    }
                    Section::Tracks => {
                card(ui, "Pistas de audio", "Cada pista queda separada dentro del mismo MP4", |ui| {
                    let mut remove = None;
                    let mut swap = None;
                    let count = self.cfg.tracks.len();
                    for (i, t) in self.cfg.tracks.iter_mut().enumerate() {
                        egui::Frame::new().fill(FIELD).corner_radius(8.0).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&t.name).strong().color(Color32::WHITE));
                                let what = match (&t.kind, &t.process) {
                                    (TrackKind::System, _) => "todo el sistema".to_string(),
                                    (TrackKind::Microphone, _) => "micrófono".to_string(),
                                    (TrackKind::Game, _) => "juego en primer plano (automático)".to_string(),
                                    (TrackKind::Process, p) => p.clone().unwrap_or_default(),
                                };
                                ui.label(RichText::new(what).color(MUTED));
                                if matches!(t.kind, TrackKind::Microphone | TrackKind::System) {
                                    let names = if t.kind == TrackKind::Microphone { &self.mics } else { &self.outputs };
                                    device_picker(ui, ("dev", i), &mut t.device, names, 230.0);
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button("×").clicked() {
                                        remove = Some(i);
                                    }
                                    if ui.add_enabled(i + 1 < count, egui::Button::new("↓").small()).clicked() {
                                        swap = Some((i, i + 1));
                                    }
                                    if ui.add_enabled(i > 0, egui::Button::new("↑").small()).clicked() {
                                        swap = Some((i - 1, i));
                                    }
                                    ui.add(egui::DragValue::new(&mut t.gain_db).range(-24.0..=48.0).speed(0.5).suffix(" dB"))
                                        .on_hover_text("Volumen extra de esta pista (si sale muy baja, sube aquí)");
                                });
                            });
                        });
                    }
                    if let Some(i) = remove {
                        self.cfg.tracks.remove(i);
                    }
                    if let Some((a, b)) = swap {
                        self.cfg.tracks.swap(a, b);
                    }
                    if self.cfg.tracks.is_empty() {
                        ui.label(RichText::new("Sin pistas: los clips se graban sin audio. Añade un micrófono para grabar tu voz y usar el guardado por voz.").color(MUTED));
                    }

                    ui.add_space(8.0);
                    ui.label(RichText::new("Añadir pista").strong().color(Color32::WHITE));
                    row(ui, "Nombre", |ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.new_name).desired_width(220.0));
                    });
                    row(ui, "Tipo", |ui| {
                        let name = |k: TrackKind| match k {
                            TrackKind::System => "Todo el sistema",
                            TrackKind::Microphone => "Micrófono",
                            TrackKind::Process => "Una aplicación",
                            TrackKind::Game => "Juego (automático)",
                        };
                        egui::ComboBox::from_id_salt("kind").selected_text(name(self.new_kind)).width(220.0).show_ui(ui, |ui| {
                            for k in [TrackKind::Game, TrackKind::Process, TrackKind::System, TrackKind::Microphone] {
                                ui.selectable_value(&mut self.new_kind, k, name(k));
                            }
                        });
                    });
                    if matches!(self.new_kind, TrackKind::Microphone | TrackKind::System) {
                        let label = if self.new_kind == TrackKind::Microphone { "Micrófono" } else { "Salida" };
                        let names = if self.new_kind == TrackKind::Microphone { &self.mics } else { &self.outputs };
                        row(ui, label, |ui| device_picker(ui, "new_dev", &mut self.new_device, names, 300.0));
                    }
                    if self.new_kind == TrackKind::Process {
                        row(ui, "Aplicación", |ui| {
                            ui.add(egui::TextEdit::singleline(&mut self.new_proc).hint_text("Discord.exe").desired_width(220.0));
                            egui::ComboBox::from_id_salt("running").selected_text("Abiertas ahora").show_ui(ui, |ui| {
                                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                                    for exe in &self.running {
                                        if ui.selectable_label(false, exe).clicked() {
                                            self.new_proc = exe.clone();
                                            if self.new_name.is_empty() {
                                                self.new_name = exe.trim_end_matches(".exe").to_string();
                                            }
                                        }
                                    }
                                });
                            });
                        });
                    }
                    if ui.add(egui::Button::new("Añadir").min_size(egui::vec2(100.0, 28.0)).corner_radius(8.0)).clicked() {
                        let track = TrackConfig {
                            name: self.new_name.trim().to_string(),
                            kind: self.new_kind,
                            process: (self.new_kind == TrackKind::Process).then(|| self.new_proc.trim().to_string()),
                            gain_db: 0.0,
                            device: matches!(self.new_kind, TrackKind::Microphone | TrackKind::System).then(|| self.new_device.clone()).flatten(),
                        };
                        self.error = if self.cfg.tracks.len() >= MAX_TRACKS {
                            Some(format!("Máximo {MAX_TRACKS} pistas"))
                        } else if self.cfg.tracks.iter().any(|t| t.name.eq_ignore_ascii_case(&track.name)) {
                            Some("Ya hay una pista con ese nombre".into())
                        } else {
                            track.validate().err().map(|e| e.to_string())
                        };
                        if self.error.is_none() {
                            self.cfg.tracks.push(track);
                            self.new_name.clear();
                            self.new_proc.clear();
                            self.new_device = None;
                        }
                    }
                });
                    }
                }
            });
        });
    }
}

fn main() -> eframe::Result {
    clipmachine_core::set_app_id();
    // Para leer los monitores en píxeles reales.
    clipmachine_capture::init_process_dpi_awareness();
    let path = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| "config.toml".into());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Poro — Ajustes")
            .with_inner_size([1120.0, 780.0])
            .with_min_inner_size([900.0, 560.0])
            .with_icon(window_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Poro — Ajustes",
        options,
        Box::new(move |cc| {
            theme::setup(&cc.egui_ctx);
            cc.egui_ctx.style_mut(|s| s.spacing.slider_width = 220.0);
            Ok(Box::new(App::new(path, logo_texture(&cc.egui_ctx))))
        }),
    )
}
