//! Ventana de ajustes de Poro. Es un proceso aparte que lanza la bandeja: solo
//! consume memoria mientras está abierta. Termina con código 10 si guardó cambios.

#![windows_subsystem = "windows"]

use std::path::PathBuf;

use clipmachine_core::{parse_hotkey, Config, TrackConfig, TrackKind, MAX_TRACKS};
use eframe::egui::{self, Color32, RichText, Stroke};

/// Código de salida que la bandeja interpreta como "guardado, recarga".
const EXIT_SAVED: i32 = 10;

const ACCENT: Color32 = Color32::from_rgb(255, 99, 71);
const BG: Color32 = Color32::from_rgb(17, 19, 24);
const CARD: Color32 = Color32::from_rgb(27, 30, 38);
const FIELD: Color32 = Color32::from_rgb(38, 42, 52);
const MUTED: Color32 = Color32::from_rgb(140, 148, 165);

const RESOLUTIONS: [(&str, u32, u32); 4] =
    [("Como mi pantalla", 0, 0), ("1440p (2560×1440)", 2560, 1440), ("1080p (1920×1080)", 1920, 1080), ("720p (1280×720)", 1280, 720)];
const FPS: [u32; 5] = [30, 60, 90, 120, 144];
const QUALITY: [(&str, u32); 4] = [("Ligera · 12 Mbps", 12), ("Equilibrada · 20 Mbps", 20), ("Alta · 30 Mbps", 30), ("Máxima · 50 Mbps", 50)];

struct App {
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
    error: Option<String>,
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
    fn new(path: PathBuf) -> Self {
        let cfg = Config::load(&path).unwrap_or_default();
        Self {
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
            error: None,
        }
    }

    fn save(&mut self) {
        match self.cfg.validate().and_then(|()| self.cfg.save(&self.path)) {
            Ok(()) => std::process::exit(EXIT_SAVED),
            Err(e) => self.error = Some(e.to_string()),
        }
    }
}

fn card(ui: &mut egui::Ui, title: &str, subtitle: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(12.0)
        .inner_margin(egui::Margin::same(16))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(45, 49, 61)))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (bar, _) = ui.allocate_exact_size(egui::vec2(4.0, 18.0), egui::Sense::hover());
                ui.painter().rect_filled(bar, 2.0, ACCENT);
                ui.label(RichText::new(title).size(17.0).strong().color(Color32::WHITE));
            });
            if !subtitle.is_empty() {
                ui.label(RichText::new(subtitle).size(12.0).color(MUTED));
            }
            ui.add_space(8.0);
            body(ui);
        });
    ui.add_space(10.0);
}

/// Interruptor tipo iOS con su texto al lado.
fn toggle(ui: &mut egui::Ui, on: &mut bool, label: &str) {
    ui.horizontal(|ui| {
        let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(40.0, 22.0), egui::Sense::click());
        if resp.clicked() {
            *on = !*on;
            resp.mark_changed();
        }
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let bg = Color32::from_rgb(
            (60.0 + (ACCENT.r() as f32 - 60.0) * t) as u8,
            (65.0 + (ACCENT.g() as f32 - 65.0) * t) as u8,
            (80.0 + (ACCENT.b() as f32 - 80.0) * t) as u8,
        );
        ui.painter().rect_filled(rect, 11.0, bg);
        let x = rect.min.x + 11.0 + t * (rect.width() - 22.0);
        ui.painter().circle_filled(egui::pos2(x, rect.center().y), 8.0, Color32::WHITE);
        ui.label(RichText::new(label).color(Color32::from_rgb(225, 228, 236)));
    });
}

fn row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(190.0, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_size(egui::vec2(190.0, 24.0));
            ui.label(RichText::new(label).color(Color32::from_rgb(210, 214, 224)));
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
fn open_hub() {
    if let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("poro-hub.exe"))) {
        let _ = std::process::Command::new(exe).spawn();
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
            .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(20, 12)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(e) = &self.error {
                        ui.label(RichText::new(e).color(Color32::from_rgb(255, 120, 120)));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let save = egui::Button::new(RichText::new("Guardar y aplicar").strong().color(Color32::WHITE))
                            .fill(ACCENT)
                            .min_size(egui::vec2(150.0, 32.0))
                            .corner_radius(8.0);
                        if ui.add(save).clicked() {
                            self.save();
                        }
                        if ui.add(egui::Button::new("Cancelar").min_size(egui::vec2(90.0, 32.0)).corner_radius(8.0)).clicked() {
                            std::process::exit(0);
                        }
                    });
                });
            });

        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(20, 16))).show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("●").size(22.0).color(ACCENT));
                    ui.label(RichText::new("Poro").size(24.0).strong().color(Color32::WHITE));
                    ui.label(RichText::new("Ajustes").size(24.0).color(MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new("Biblioteca de clips").corner_radius(8.0).min_size(egui::vec2(130.0, 30.0))).clicked() {
                            open_hub();
                        }
                    });
                });
                ui.add_space(12.0);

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

                card(ui, "Voz", "Di la frase y se guarda el clip, sin tocar el teclado", |ui| {
                    toggle(ui, &mut self.cfg.voice.enabled, "Activar guardado por voz");
                    ui.add_enabled_ui(self.cfg.voice.enabled, |ui| {
                        row(ui, "Frase (en español)", |ui| {
                            ui.add(egui::TextEdit::singleline(&mut self.cfg.voice.phrase).desired_width(220.0));
                        });
                        row(ui, "Espera entre disparos", |ui| {
                            ui.add(egui::Slider::new(&mut self.cfg.voice.cooldown_seconds, 3..=60).suffix(" s"));
                        });
                    });
                    ui.label(RichText::new("Usa el micrófono de las pistas de audio y reconoce español sin conexión. Mejor una frase corta y poco común.").size(12.0).color(MUTED));
                });

                card(ui, "Avisos", "Qué pasa cuando se guarda un clip", |ui| {
                    toggle(ui, &mut self.cfg.popup, "Mostrar tarjeta «Clip guardado» (clic para abrir el clip)");
                    ui.add_space(4.0);
                    toggle(ui, &mut self.cfg.sound, "Reproducir un sonido");
                });

                card(ui, "Vídeo", "Se graba tal cual lo ves: con la pantalla estirada si juegas estirado", |ui| {
                    row(ui, "Resolución", |ui| {
                        let current = RESOLUTIONS
                            .iter()
                            .find(|(_, w, h)| (*w, *h) == (self.cfg.video.width, self.cfg.video.height))
                            .map_or("Personalizada", |r| r.0);
                        egui::ComboBox::from_id_salt("res").selected_text(current).width(220.0).show_ui(ui, |ui| {
                            for (name, w, h) in RESOLUTIONS {
                                ui.selectable_value(&mut (self.cfg.video.width, self.cfg.video.height), (w, h), name);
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
                    row(ui, "Calidad", |ui| {
                        let mbps = self.cfg.video.bitrate_bps / 1_000_000;
                        let current = QUALITY.iter().find(|(_, m)| *m == mbps).map_or(format!("Personalizada · {mbps} Mbps"), |q| q.0.to_string());
                        egui::ComboBox::from_id_salt("q").selected_text(current).width(220.0).show_ui(ui, |ui| {
                            for (name, m) in QUALITY {
                                if ui.selectable_label(mbps == m, name).clicked() {
                                    self.cfg.video.bitrate_bps = m * 1_000_000;
                                }
                            }
                        });
                    });
                    row(ui, "Monitor", |ui| {
                        egui::ComboBox::from_id_salt("mon").selected_text(format!("Monitor {}", self.cfg.monitor + 1)).width(220.0).show_ui(ui, |ui| {
                            for m in 0..4 {
                                ui.selectable_value(&mut self.cfg.monitor, m, format!("Monitor {}", m + 1));
                            }
                        });
                    });
                });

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
            });
        });
    }
}

/// Las fuentes de egui no traen flechas ni símbolos: se añade Segoe UI Symbol como respaldo.
fn fonts(ctx: &egui::Context) {
    let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\seguisym.ttf") else { return };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("symbols".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push("symbols".into());
    }
    ctx.set_fonts(fonts);
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = FIELD;
    v.selection.bg_fill = ACCENT;
    v.hyperlink_color = ACCENT;
    v.slider_trailing_fill = true;
    let r = egui::CornerRadius::same(8);
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.noninteractive, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.inactive.bg_fill = FIELD;
    v.widgets.inactive.weak_bg_fill = FIELD;
    v.widgets.hovered.bg_fill = Color32::from_rgb(52, 57, 70);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(52, 57, 70);
    v.widgets.active.bg_fill = ACCENT;
    v.widgets.active.weak_bg_fill = ACCENT;
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(10.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 5.0);
        s.spacing.slider_width = 220.0;
    });
}

fn main() -> eframe::Result {
    let path = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| "config.toml".into());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Poro — Ajustes")
            .with_inner_size([700.0, 900.0])
            .with_min_inner_size([620.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Poro — Ajustes",
        options,
        Box::new(move |cc| {
            fonts(&cc.egui_ctx);
            style(&cc.egui_ctx);
            Ok(Box::new(App::new(path)))
        }),
    )
}
