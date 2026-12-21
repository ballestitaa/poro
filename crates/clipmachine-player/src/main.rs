//! Editor/reproductor de clips de Poro: vídeo arriba, una línea por pista de audio
//! abajo con su volumen, silencio y solo, y exportación de una copia con esos ajustes.

#![windows_subsystem = "windows"]

mod audio;
mod export;
mod mp4;
mod video;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText, Stroke};

use audio::{db_to_gain, Output, Shared, Track, PEAK_BINS};
use video::{Cmd, Video};

const ACCENT: Color32 = Color32::from_rgb(255, 99, 71);
const BG: Color32 = Color32::from_rgb(17, 19, 24);
const CARD: Color32 = Color32::from_rgb(27, 30, 38);
const FIELD: Color32 = Color32::from_rgb(38, 42, 52);
const MUTED: Color32 = Color32::from_rgb(140, 148, 165);
const LANE_COLORS: [Color32; 6] = [
    Color32::from_rgb(255, 99, 71),
    Color32::from_rgb(88, 166, 255),
    Color32::from_rgb(86, 211, 100),
    Color32::from_rgb(210, 153, 34),
    Color32::from_rgb(188, 140, 255),
    Color32::from_rgb(57, 197, 207),
];
const HEADER_W: f32 = 250.0;
const LANE_H: f32 = 58.0;

struct Loaded {
    path: PathBuf,
    clip: Arc<mp4::Mp4Clip>,
    names: Vec<String>,
    peaks: Vec<Vec<f32>>,
    shared: Arc<Shared>,
    output: Output,
    video: Video,
    texture: Option<egui::TextureHandle>,
    db: Vec<f32>,
    mute: Vec<bool>,
    solo: Vec<bool>,
    playing: bool,
    duration_us: u64,
    /// Reloj de reserva cuando no hay dispositivo de audio.
    last_tick: std::time::Instant,
    /// Fotogramas dibujados: los primeros se repiten para que los paneles ajusten su tamaño.
    frames_drawn: u32,
}

struct ExportState {
    separate: bool,
    progress: Arc<AtomicU32>,
    result: Arc<Mutex<Option<Result<PathBuf, String>>>>,
    running: bool,
}

struct App {
    default_dir: PathBuf,
    loaded: Option<Loaded>,
    error: Option<String>,
    export_open: bool,
    export: ExportState,
}

fn time_text(us: u64) -> String {
    let t = us / 100_000;
    format!("{:02}:{:02}.{}", t / 600, (t / 10) % 60, t % 10)
}

fn load(path: &Path, ctx: &egui::Context) -> Result<Loaded, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("no se pudo leer {}: {e}", path.display()))?;
    let clip = mp4::parse(&bytes)?;
    drop(bytes);
    let mut tracks = Vec::new();
    for t in &clip.audio {
        let pcm = audio::decode(&t.packets)?;
        let peaks = audio::peaks(&pcm);
        tracks.push(Track { name: t.name.clone(), pcm, peaks });
    }
    let names = tracks.iter().map(|t| t.name.clone()).collect();
    let peaks = tracks.iter().map(|t| t.peaks.clone()).collect();
    let n = tracks.len();
    let shared = Shared::new(tracks.into_iter().map(|t| t.pcm).collect());
    let output = Output::start(shared.clone());
    let repaint_ctx = ctx.clone();
    let video = Video::spawn(path, shared.clone(), move || repaint_ctx.request_repaint());
    let duration_us = clip.duration_us();
    Ok(Loaded {
        path: path.to_path_buf(),
        clip: Arc::new(clip),
        names,
        peaks,
        shared,
        output,
        video,
        texture: None,
        db: vec![0.0; n],
        mute: vec![false; n],
        solo: vec![false; n],
        playing: false,
        duration_us,
        last_tick: std::time::Instant::now(),
        frames_drawn: 0,
    })
}

impl Loaded {
    fn effective_gains(&self) -> Vec<f32> {
        let any_solo = self.solo.iter().any(|&s| s);
        (0..self.db.len())
            .map(|i| if self.mute[i] || (any_solo && !self.solo[i]) { 0.0 } else { db_to_gain(self.db[i]) })
            .collect()
    }

    fn set_playing(&mut self, play: bool) {
        if play && self.shared.position_us() + 50_000 >= self.duration_us {
            self.seek(0);
        }
        self.playing = play;
        self.shared.playing.store(play, Relaxed);
        self.video.send(Cmd::Play(play));
        self.last_tick = std::time::Instant::now();
    }

    fn seek(&mut self, us: u64) {
        let us = us.min(self.duration_us);
        self.shared.seek_us(us);
        self.video.send(Cmd::Seek(us));
    }
}

impl App {
    fn open_dialog(&mut self, ctx: &egui::Context) {
        let picked = rfd::FileDialog::new()
            .set_title("Abrir clip")
            .set_directory(&self.default_dir)
            .add_filter("Clips MP4", &["mp4"])
            .pick_file();
        if let Some(p) = picked {
            self.open(&p, ctx);
        }
    }

    fn open(&mut self, path: &Path, ctx: &egui::Context) {
        self.loaded = None;
        match load(path, ctx) {
            Ok(l) => {
                self.error = None;
                self.loaded = Some(l);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn start_export(&mut self) {
        let Some(l) = &self.loaded else { return };
        let stem = l.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "clip".into());
        let Some(out) = rfd::FileDialog::new()
            .set_title("Exportar copia del clip")
            .set_directory(l.path.parent().unwrap_or(&self.default_dir))
            .set_file_name(format!("{stem}_editado.mp4"))
            .add_filter("MP4", &["mp4"])
            .save_file()
        else {
            return;
        };
        if out == l.path {
            if let Ok(mut r) = self.export.result.lock() {
                *r = Some(Err("Elige otro nombre: no se sobrescribe el clip original".into()));
            }
            return;
        }
        let clip = l.clip.clone();
        let names = l.names.clone();
        let shared = l.shared.clone();
        let gains = l.effective_gains();
        let separate = self.export.separate;
        let progress = self.export.progress.clone();
        let result = self.export.result.clone();
        progress.store(0, Relaxed);
        self.export.running = true;
        std::thread::spawn(move || {
            let r = export::export(&clip, &names, &shared.tracks, &gains, separate, &out, &progress).map(|()| out);
            if let Ok(mut slot) = result.lock() {
                *slot = Some(r);
            }
        });
    }
}

fn play_button(ui: &mut egui::Ui, playing: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(46.0, 46.0), egui::Sense::click());
    let c = rect.center();
    let fill = if resp.hovered() { Color32::from_rgb(255, 125, 100) } else { ACCENT };
    let p = ui.painter();
    p.circle_filled(c, 23.0, fill);
    if playing {
        for dx in [-6.0_f32, 2.0] {
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(c.x + dx, c.y - 8.5), egui::vec2(4.5, 17.0)), 1.5, Color32::WHITE);
        }
    } else {
        p.add(egui::Shape::convex_polygon(
            vec![egui::pos2(c.x - 6.0, c.y - 10.0), egui::pos2(c.x - 6.0, c.y + 10.0), egui::pos2(c.x + 11.0, c.y)],
            Color32::WHITE,
            Stroke::NONE,
        ));
    }
    resp.on_hover_text(if playing { "Pausa (Espacio)" } else { "Reproducir (Espacio)" })
}

fn chip(ui: &mut egui::Ui, text: &str, on: bool, color: Color32, tip: &str) -> bool {
    let fill = if on { color } else { FIELD };
    let txt = RichText::new(text).strong().size(12.0).color(if on { Color32::WHITE } else { MUTED });
    ui.add(egui::Button::new(txt).fill(fill).corner_radius(6.0).min_size(egui::vec2(26.0, 22.0))).on_hover_text(tip).clicked()
}

/// Regla de tiempo alineada con las ondas; clic o arrastre para moverse.
fn ruler(ui: &mut egui::Ui, duration_us: u64, pos_us: u64, seek: &mut Option<u64>) {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::click_and_drag());
    let wave = egui::Rect::from_min_max(egui::pos2(rect.min.x + HEADER_W, rect.min.y), egui::pos2(rect.max.x - 4.0, rect.max.y));
    let painter = ui.painter_at(rect);
    let secs = (duration_us / 1_000_000) as usize;
    let step = if wave.width() / (secs.max(1) as f32) > 36.0 { 1 } else if wave.width() / (secs.max(1) as f32) > 14.0 { 5 } else { 10 };
    for s in (0..=secs).step_by(step) {
        let x = wave.min.x + wave.width() * (s as f32 * 1e6 / duration_us.max(1) as f32);
        painter.line_segment([egui::pos2(x, rect.max.y - 7.0), egui::pos2(x, rect.max.y - 1.0)], Stroke::new(1.0_f32, MUTED.gamma_multiply(0.7)));
        painter.text(egui::pos2(x + 3.0, rect.min.y + 3.0), egui::Align2::LEFT_TOP, format!("{}:{:02}", s / 60, s % 60), egui::FontId::proportional(10.5), MUTED);
    }
    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let f = ((p.x - wave.min.x) / wave.width()).clamp(0.0, 1.0);
            *seek = Some((f64::from(f) * duration_us as f64) as u64);
        }
    }
    let f = pos_us as f32 / duration_us.max(1) as f32;
    let x = wave.min.x + wave.width() * f.clamp(0.0, 1.0);
    painter.add(egui::Shape::convex_polygon(
        vec![egui::pos2(x - 5.0, rect.max.y - 9.0), egui::pos2(x + 5.0, rect.max.y - 9.0), egui::pos2(x, rect.max.y - 1.0)],
        Color32::WHITE,
        Stroke::NONE,
    ));
}

fn lane(ui: &mut egui::Ui, l: &mut Loaded, i: usize, changed_seek: &mut Option<u64>) {
    let color = LANE_COLORS[i % LANE_COLORS.len()];
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, LANE_H), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 10.0, CARD);
    painter.rect_filled(egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 8.0), egui::vec2(4.0, LANE_H - 16.0)), 2.0, color);

    // Cabecera: nombre, silencio/solo y volumen.
    let head = egui::Rect::from_min_size(rect.min + egui::vec2(14.0, 6.0), egui::vec2(HEADER_W - 24.0, 24.0));
    let mut head_ui = ui.new_child(egui::UiBuilder::new().max_rect(head));
    head_ui.horizontal(|ui| {
        ui.label(RichText::new(&l.names[i]).strong().size(14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if chip(ui, "S", l.solo[i], Color32::from_rgb(210, 153, 34), "Solo: oír solo esta pista") {
                l.solo[i] = !l.solo[i];
            }
            if chip(ui, "M", l.mute[i], ACCENT, "Silenciar esta pista") {
                l.mute[i] = !l.mute[i];
            }
        });
    });
    let slider_rect = egui::Rect::from_min_size(rect.min + egui::vec2(14.0, 33.0), egui::vec2(HEADER_W - 24.0, 20.0));
    let mut slider_ui = ui.new_child(egui::UiBuilder::new().max_rect(slider_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    // Anchos fijos: el deslizador no cambia de tamaño al mover el volumen.
    slider_ui.spacing_mut().slider_width = HEADER_W - 24.0 - 72.0;
    slider_ui.add(egui::Slider::new(&mut l.db[i], -60.0..=18.0).show_value(false));
    let txt = if l.db[i] <= -60.0 { "silencio".to_string() } else { format!("{:+.0} dB", l.db[i]) };
    let (lr, _) = slider_ui.allocate_exact_size(egui::vec2(42.0, 18.0), egui::Sense::hover());
    slider_ui.painter().text(lr.right_center(), egui::Align2::RIGHT_CENTER, txt, egui::FontId::proportional(11.5), MUTED);
    let (rr, rresp) = slider_ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    if l.db[i] != 0.0 {
        slider_ui.painter().text(rr.center(), egui::Align2::CENTER_CENTER, "↺", egui::FontId::proportional(15.0), if rresp.hovered() { Color32::WHITE } else { MUTED });
        if rresp.on_hover_text("Volver a 0 dB").clicked() {
            l.db[i] = 0.0;
        }
    }

    // Onda con la posición de reproducción; clic o arrastre para moverse.
    let wave = egui::Rect::from_min_max(egui::pos2(rect.min.x + HEADER_W, rect.min.y + 5.0), egui::pos2(rect.max.x - 5.0, rect.max.y - 5.0));
    painter.rect_filled(wave, 6.0, FIELD);
    let gain = if l.mute[i] { 0.0 } else { db_to_gain(l.db[i]) };
    let mid = wave.center().y;
    let half = wave.height() / 2.0 - 2.0;
    let playhead = wave.min.x + wave.width() * (l.shared.position_us() as f32 / l.duration_us.max(1) as f32).clamp(0.0, 1.0);
    let (played, ahead) = if gain == 0.0 {
        (MUTED.gamma_multiply(0.5), MUTED.gamma_multiply(0.3))
    } else {
        (color, color.gamma_multiply(0.45))
    };
    painter.line_segment([egui::pos2(wave.min.x + 4.0, mid), egui::pos2(wave.max.x - 4.0, mid)], Stroke::new(1.0_f32, MUTED.gamma_multiply(0.25)));
    let cols = wave.width().max(1.0) as usize;
    for x in 0..cols {
        let b0 = x * PEAK_BINS / cols;
        let b1 = ((x + 1) * PEAK_BINS / cols).max(b0 + 1).min(PEAK_BINS);
        let peak = l.peaks[i][b0..b1].iter().copied().fold(0.0f32, f32::max) * gain;
        let h = (peak.min(1.0).sqrt() * half).max(0.6);
        let px = wave.min.x + x as f32 + 0.5;
        painter.line_segment([egui::pos2(px, mid - h), egui::pos2(px, mid + h)], Stroke::new(1.0_f32, if px <= playhead { played } else { ahead }));
    }
    let resp = ui.interact(wave, ui.id().with(("wave", i)), egui::Sense::click_and_drag());
    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let f = ((p.x - wave.min.x) / wave.width()).clamp(0.0, 1.0);
            *changed_seek = Some((f64::from(f) * l.duration_us as f64) as u64);
        }
    }
    painter.line_segment([egui::pos2(playhead, rect.min.y + 2.0), egui::pos2(playhead, rect.max.y - 2.0)], Stroke::new(1.5_f32, Color32::WHITE));
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Archivos soltados sobre la ventana.
        if let Some(p) = ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone())) {
            self.open(&p, ctx);
        }
        let mut open_request = false;
        let mut export_request = false;

        if let Some(l) = &mut self.loaded {
            // Reloj y estado de reproducción.
            if l.output.error.is_some() && l.playing {
                let dt = l.last_tick.elapsed().as_micros() as u64;
                l.shared.advance_us(dt);
            }
            l.last_tick = std::time::Instant::now();
            if l.playing && l.shared.finished() {
                l.playing = false;
                l.video.send(Cmd::Play(false));
            }
            for (i, g) in l.effective_gains().into_iter().enumerate() {
                l.shared.set_gain(i, g);
            }
            if let Ok(mut slot) = l.video.latest.lock() {
                if let Some(f) = slot.take() {
                    let image = egui::ColorImage::from_rgba_unmultiplied([f.width, f.height], &f.rgba);
                    match &mut l.texture {
                        Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                        None => l.texture = Some(ctx.load_texture("frame", image, egui::TextureOptions::LINEAR)),
                    }
                }
            }
            l.frames_drawn += 1;
            if l.playing || l.frames_drawn < 8 {
                ctx.request_repaint();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
                let p = !l.playing;
                l.set_playing(p);
            }
            if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                let t = l.shared.position_us() + 5_000_000;
                l.seek(t);
            }
            if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                let t = l.shared.position_us().saturating_sub(5_000_000);
                l.seek(t);
            }
        }

        egui::TopBottomPanel::top("top").frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(18, 12))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").size(18.0).color(ACCENT));
                ui.label(RichText::new("Poro").size(20.0).strong().color(Color32::WHITE));
                ui.label(RichText::new("Editor").size(20.0).color(MUTED));
                if let Some(l) = &self.loaded {
                    ui.add_space(14.0);
                    let name = l.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.label(RichText::new(name).color(Color32::from_rgb(210, 214, 224)));
                    ui.label(RichText::new(format!("{}×{} · {}", l.clip.width, l.clip.height, time_text(l.duration_us))).color(MUTED).small());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let export = egui::Button::new(RichText::new("Exportar copia").strong().color(Color32::WHITE))
                        .fill(ACCENT)
                        .corner_radius(8.0)
                        .min_size(egui::vec2(130.0, 32.0));
                    if ui.add_enabled(self.loaded.is_some(), export).clicked() {
                        export_request = true;
                    }
                    if ui.add(egui::Button::new("Abrir clip…").corner_radius(8.0).min_size(egui::vec2(100.0, 32.0))).clicked() {
                        open_request = true;
                    }
                });
            });
        });

        if let Some(l) = &mut self.loaded {
            let mut seek_to: Option<u64> = None;
            egui::TopBottomPanel::bottom("lanes")
                .resizable(false)
                .frame(egui::Frame::new().fill(Color32::from_rgb(21, 23, 29)).inner_margin(egui::Margin::symmetric(18, 12)))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if play_button(ui, l.playing).clicked() {
                            let p = !l.playing;
                            l.set_playing(p);
                        }
                        ui.add_space(6.0);
                        ui.label(RichText::new(time_text(l.shared.position_us())).monospace().size(22.0).color(Color32::WHITE));
                        ui.label(RichText::new(format!("/ {}", time_text(l.duration_us))).monospace().size(15.0).color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new("Espacio: reproducir  ·  ←/→: ±5 s  ·  clic o arrastre en la onda: moverse").color(MUTED).small());
                            if let Some(e) = &l.output.error {
                                ui.label(RichText::new(format!("sin audio: {e}")).color(ACCENT).small());
                            }
                        });
                    });
                    ui.add_space(8.0);
                    ruler(ui, l.duration_us, l.shared.position_us(), &mut seek_to);
                    let visible = (l.names.len().min(4) as f32) * (LANE_H + 5.0);
                    egui::ScrollArea::vertical().min_scrolled_height(visible).max_height(visible).show(ui, |ui| {
                        for i in 0..l.names.len() {
                            lane(ui, l, i, &mut seek_to);
                            ui.add_space(5.0);
                        }
                    });
                });
            if let Some(t) = seek_to {
                l.seek(t);
            }
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(10, 11, 14)).inner_margin(egui::Margin::same(12))).show(ctx, |ui| {
                if let Some(t) = &l.texture {
                    let avail = ui.available_size();
                    let ratio = l.clip.width as f32 / l.clip.height.max(1) as f32;
                    let mut size = egui::vec2(avail.x, avail.x / ratio);
                    if size.y > avail.y {
                        size = egui::vec2(avail.y * ratio, avail.y);
                    }
                    ui.centered_and_justified(|ui| {
                        ui.add(egui::Image::new((t.id(), size)).corner_radius(8.0));
                    });
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label(RichText::new("Cargando vídeo…").color(MUTED));
                    });
                }
            });
        } else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() / 3.0);
                    ui.label(RichText::new("Abre un clip para editarlo").size(20.0));
                    ui.label(RichText::new("o suelta aquí un archivo .mp4").color(MUTED));
                    ui.add_space(12.0);
                    if ui.add(egui::Button::new("Abrir clip…").fill(ACCENT)).clicked() {
                        open_request = true;
                    }
                    if let Some(e) = &self.error {
                        ui.add_space(12.0);
                        ui.colored_label(ACCENT, e);
                    }
                });
            });
        }

        if export_request {
            self.export_open = true;
        }
        if self.export_open {
            let mut open = true;
            let finished = self.export.result.lock().ok().and_then(|r| r.clone());
            if finished.is_some() {
                self.export.running = false;
            }
            egui::Window::new("Exportar copia").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label("Guarda un clip nuevo con los volúmenes, silencios y solos de ahora. El vídeo no se recodifica y el original no se toca.");
                ui.checkbox(&mut self.export.separate, "Incluir también las pistas separadas (con su volumen)");
                ui.label(RichText::new("La primera pista siempre es «Mezcla»: lo que oyes aquí.").color(MUTED).small());
                ui.add_space(6.0);
                if self.export.running {
                    ui.add(egui::ProgressBar::new(self.export.progress.load(Relaxed) as f32 / 100.0).show_percentage());
                    ctx.request_repaint();
                } else if ui.add(egui::Button::new("Elegir destino y exportar").fill(ACCENT)).clicked() {
                    if let Ok(mut r) = self.export.result.lock() {
                        *r = None;
                    }
                    self.start_export();
                }
                match finished {
                    Some(Ok(p)) => {
                        ui.colored_label(Color32::from_rgb(86, 211, 100), format!("Exportado: {}", p.display()));
                    }
                    Some(Err(e)) => {
                        ui.colored_label(ACCENT, e);
                    }
                    None => {}
                }
            });
            self.export_open = open;
        }
        if open_request {
            self.open_dialog(ctx);
        }
    }
}

fn setup(ctx: &egui::Context) {
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\seguisym.ttf") {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("symbols".into(), Arc::new(egui::FontData::from_owned(bytes)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push("symbols".into());
        }
        ctx.set_fonts(fonts);
    }
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = FIELD;
    v.selection.bg_fill = ACCENT;
    let r = egui::CornerRadius::same(6);
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.noninteractive, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.inactive.bg_fill = FIELD;
    v.widgets.inactive.weak_bg_fill = FIELD;
    v.widgets.hovered.bg_fill = Color32::from_rgb(52, 57, 70);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(52, 57, 70);
    v.widgets.active.bg_fill = ACCENT;
    v.widgets.active.weak_bg_fill = ACCENT;
    v.slider_trailing_fill = true;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(225, 228, 236));
    ctx.set_visuals(v);
    ctx.style_mut(|st| {
        st.spacing.item_spacing = egui::vec2(8.0, 6.0);
        st.spacing.button_padding = egui::vec2(10.0, 4.0);
    });
}

fn default_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("config.toml")))
        .and_then(|p| clipmachine_core::Config::load(&p).ok())
        .map_or_else(clipmachine_core::default_output_dir, |c| c.output_dir)
}

/// Clip más reciente de la carpeta de salida (y sus subcarpetas por juego).
fn newest_clip(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    let mut stack = vec![(dir.to_path_buf(), 0)];
    while let Some((d, depth)) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() && depth < 2 {
                stack.push((path, depth + 1));
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
                let t = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                if best.as_ref().is_none_or(|(b, _)| t > *b) {
                    best = Some((t, path));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

fn main() -> eframe::Result {
    let arg = std::env::args_os().nth(1).map(PathBuf::from).or_else(|| newest_clip(&default_dir()));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Poro — Editor")
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([900.0, 560.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Poro — Editor",
        options,
        Box::new(move |cc| {
            setup(&cc.egui_ctx);
            let mut app = App {
                default_dir: default_dir(),
                loaded: None,
                error: None,
                export_open: false,
                export: ExportState {
                    separate: true,
                    progress: Arc::new(AtomicU32::new(0)),
                    result: Arc::new(Mutex::new(None)),
                    running: false,
                },
            };
            if let Some(p) = arg {
                app.open(&p, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}
