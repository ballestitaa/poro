//! Hub de Poro: biblioteca de clips con miniaturas agrupados por juego, favoritos y, en la
//! misma ventana, el reproductor/editor (una línea por pista de audio con volumen, silencio y
//! solo, y exportación de una copia con esos ajustes).

#![windows_subsystem = "windows"]

mod audio;
mod export;
mod library;
mod mp4;
mod video;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText, Stroke};

use audio::{db_to_gain, Output, Shared, Track, PEAK_BINS};
use library::{Clip, Library};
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

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Library,
    Favorites,
    Detail,
}

/// Lo que muestra la barra superior sobre la grabación.
struct Status {
    tray_running: bool,
    hotkey: String,
    voice: Option<String>,
}

struct App {
    exe_dir: PathBuf,
    lib: Library,
    page: Page,
    back_to: Page,
    game_filter: Option<String>,
    search: String,
    loaded: Option<Loaded>,
    error: Option<String>,
    export_open: bool,
    export: ExportState,
    confirm_delete: bool,
    rename_buf: String,
    last_scan: std::time::Instant,
    last_status: std::time::Instant,
    status: Status,
    settings_child: Option<std::process::Child>,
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
            .set_directory(self.lib.root())
            .add_filter("Clips MP4", &["mp4"])
            .pick_file();
        if let Some(p) = picked {
            self.open(&p, ctx);
        }
    }

    /// Abre un clip en la vista de detalle (reproductor y editor) de esta misma ventana.
    fn open(&mut self, path: &Path, ctx: &egui::Context) {
        self.loaded = None;
        self.confirm_delete = false;
        self.export_open = false;
        match load(path, ctx) {
            Ok(l) => {
                self.error = None;
                self.rename_buf = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                self.loaded = Some(l);
            }
            Err(e) => self.error = Some(e),
        }
        if self.page != Page::Detail {
            self.back_to = self.page;
        }
        self.page = Page::Detail;
    }

    fn back(&mut self) {
        self.loaded = None;
        self.confirm_delete = false;
        self.error = None;
        self.page = if self.back_to == Page::Detail { Page::Library } else { self.back_to };
        self.lib.rescan();
    }

    fn open_settings(&mut self) {
        if self.settings_child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_none()) {
            return;
        }
        self.settings_child = std::process::Command::new(self.exe_dir.join("poro-settings.exe")).arg(self.exe_dir.join("config.toml")).spawn().ok();
    }

    fn start_tray(&self) {
        let _ = std::process::Command::new(self.exe_dir.join("poro.exe")).spawn();
    }

    fn rename_current(&mut self, ctx: &egui::Context) {
        let Some(l) = &self.loaded else { return };
        let old = l.path.clone();
        let clean: String = self.rename_buf.chars().filter(|c| !"\\/:*?\"<>|".contains(*c)).collect();
        let clean = clean.trim();
        if clean.is_empty() {
            return;
        }
        let new = old.with_file_name(format!("{clean}.mp4"));
        if new.exists() {
            self.error = Some("Ya existe un clip con ese nombre".into());
            return;
        }
        self.loaded = None;
        match std::fs::rename(&old, &new) {
            Ok(()) => {
                self.lib.moved(&old, &new);
                self.lib.rescan();
                self.open(&new, ctx);
            }
            Err(e) => {
                self.error = Some(format!("No se pudo renombrar: {e}"));
                self.open(&old, ctx);
            }
        }
    }

    fn delete_current(&mut self) {
        let Some(l) = self.loaded.take() else { return };
        let path = l.path.clone();
        drop(l);
        if library::recycle(&path) {
            self.back();
        } else {
            self.error = Some("No se pudo mandar el clip a la papelera".into());
        }
    }

    /// Estado de la grabación y atajos, para la barra superior.
    fn refresh_status(&mut self) {
        self.status.tray_running = tray_running();
        if let Ok(cfg) = clipmachine_core::Config::load(&self.exe_dir.join("config.toml")) {
            self.status.hotkey = cfg.hotkey.clone();
            self.status.voice = cfg.voice.enabled.then(|| cfg.voice.phrase.clone());
            self.lib.set_root(cfg.output_dir);
        }
        self.last_status = std::time::Instant::now();
    }

    /// Otro proceso (la bandeja o un segundo intento de abrir el hub) pide abrir un clip.
    fn take_open_request(&mut self, ctx: &egui::Context) {
        let file = self.exe_dir.join("abrir.txt");
        let Ok(text) = std::fs::read_to_string(&file) else { return };
        let _ = std::fs::remove_file(&file);
        let path = PathBuf::from(text.trim());
        if !text.trim().is_empty() && path.exists() {
            self.open(&path, ctx);
        }
    }

    fn start_export(&mut self) {
        let Some(l) = &self.loaded else { return };
        let stem = l.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "clip".into());
        let Some(out) = rfd::FileDialog::new()
            .set_title("Exportar copia del clip")
            .set_directory(l.path.parent().unwrap_or(self.lib.root()))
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

const SIDEBAR: Color32 = Color32::from_rgb(13, 15, 19);
const CARD_HOVER: Color32 = Color32::from_rgb(34, 38, 48);
const STAR: Color32 = Color32::from_rgb(255, 196, 0);
const GOOD: Color32 = Color32::from_rgb(86, 211, 100);

/// ¿Está la bandeja (la que graba) en marcha? Se mira su mutex de instancia única.
fn tray_running() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\PoroTray")) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

#[derive(PartialEq)]
enum CardAction {
    None,
    Open,
    Favorite,
}

/// Tarjeta de un clip: miniatura con duración, estrella de favorito, nombre y metadatos.
fn clip_card(ui: &mut egui::Ui, clip: &Clip, favorite: bool, w: f32) -> CardAction {
    let thumb_h = (w - 16.0) * 9.0 / 16.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, thumb_h + 16.0 + 50.0), egui::Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 10.0, if hovered { CARD_HOVER } else { CARD });
    if hovered {
        painter.rect_stroke(rect, 10.0, Stroke::new(1.5_f32, ACCENT), egui::StrokeKind::Inside);
    }
    let thumb = egui::Rect::from_min_size(rect.min + egui::vec2(8.0, 8.0), egui::vec2(w - 16.0, thumb_h));
    match &clip.thumb {
        Some(t) => egui::Image::new((t.id(), thumb.size())).corner_radius(6.0).paint_at(ui, thumb),
        None => {
            painter.rect_filled(thumb, 6.0, FIELD);
            painter.text(thumb.center(), egui::Align2::CENTER_CENTER, "…", egui::FontId::proportional(22.0), MUTED);
        }
    }
    if let Some(d) = clip.duration_us {
        let text = library::duration_text(d);
        let galley = painter.layout_no_wrap(text, egui::FontId::proportional(12.5), Color32::WHITE);
        let badge = egui::Rect::from_min_size(
            egui::pos2(thumb.max.x - galley.size().x - 18.0, thumb.max.y - galley.size().y - 12.0),
            galley.size() + egui::vec2(12.0, 6.0),
        );
        painter.rect_filled(badge, 5.0, Color32::from_black_alpha(190));
        painter.galley(badge.min + egui::vec2(6.0, 3.0), galley, Color32::WHITE);
    }
    // Estrella de favorito: siempre visible si lo es; si no, solo al pasar el ratón.
    let star = egui::Rect::from_center_size(egui::pos2(thumb.max.x - 20.0, thumb.min.y + 20.0), egui::vec2(30.0, 30.0));
    let star_resp = ui.interact(star, ui.id().with(("star", &clip.path)), egui::Sense::click());
    if favorite || hovered {
        painter.circle_filled(star.center(), 15.0, Color32::from_black_alpha(if star_resp.hovered() { 215 } else { 150 }));
        painter.text(
            star.center() + egui::vec2(0.0, -1.0),
            egui::Align2::CENTER_CENTER,
            if favorite { "★" } else { "☆" },
            egui::FontId::proportional(18.0),
            if favorite { STAR } else { Color32::WHITE },
        );
    }
    let text_x = rect.min.x + 12.0;
    let clip_rect = egui::Rect::from_min_max(egui::pos2(text_x, thumb.max.y + 6.0), egui::pos2(rect.max.x - 10.0, rect.max.y));
    let tp = painter.with_clip_rect(clip_rect);
    let name = clip.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    tp.text(egui::pos2(text_x, thumb.max.y + 10.0), egui::Align2::LEFT_TOP, name, egui::FontId::proportional(14.5), Color32::WHITE);
    let meta = format!("{}  ·  {}", library::ago_text(clip.modified), library::size_text(clip.size));
    tp.text(egui::pos2(text_x, thumb.max.y + 32.0), egui::Align2::LEFT_TOP, meta, egui::FontId::proportional(12.0), MUTED);

    if star_resp.clicked() {
        CardAction::Favorite
    } else if resp.clicked() {
        CardAction::Open
    } else {
        CardAction::None
    }
}

/// Entrada de la barra lateral: texto a la izquierda y recuento a la derecha.
fn nav_item(ui: &mut egui::Ui, text: &str, count: Option<usize>, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.0), egui::Sense::click());
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 8.0, FIELD);
        p.rect_filled(egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 8.0), egui::vec2(3.0, 20.0)), 1.5, ACCENT);
    } else if resp.hovered() {
        p.rect_filled(rect, 8.0, Color32::from_rgb(24, 27, 34));
    }
    let color = if selected { Color32::WHITE } else { Color32::from_rgb(190, 195, 208) };
    p.text(rect.left_center() + egui::vec2(14.0, 0.0), egui::Align2::LEFT_CENTER, text, egui::FontId::proportional(14.5), color);
    if let Some(n) = count {
        p.text(rect.right_center() - egui::vec2(12.0, 0.0), egui::Align2::RIGHT_CENTER, n.to_string(), egui::FontId::proportional(12.5), MUTED);
    }
    resp.clicked()
}

fn pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new().fill(FIELD).corner_radius(14.0).inner_margin(egui::Margin::symmetric(11, 4)).show(ui, |ui| {
        ui.label(RichText::new(text).size(12.5).color(color));
    });
}

fn big_button(text: &str, fill: Color32, w: f32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).strong().color(Color32::WHITE)).fill(fill).corner_radius(8.0).min_size(egui::vec2(w, 32.0))
}

fn detail_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(RichText::new(label).size(11.5).color(MUTED));
    ui.label(RichText::new(value).size(13.5).color(Color32::from_rgb(225, 228, 236)));
    ui.add_space(6.0);
}

#[derive(PartialEq)]
enum DetailAction {
    None,
    Favorite,
    Export,
    Reveal,
    Rename,
    Delete,
}

impl App {
    fn top_bar(&mut self, ctx: &egui::Context) {
        let mut go_back = false;
        let mut settings = false;
        let mut start = false;
        egui::TopBottomPanel::top("top").frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(18, 10))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if self.page == Page::Detail {
                    if ui.add(egui::Button::new(RichText::new("←  Biblioteca").strong()).corner_radius(8.0).min_size(egui::vec2(120.0, 30.0))).clicked() {
                        go_back = true;
                    }
                } else {
                    ui.label(RichText::new("●").size(18.0).color(ACCENT));
                    ui.label(RichText::new("Poro").size(21.0).strong().color(Color32::WHITE));
                }
                ui.add_space(14.0);
                if self.status.tray_running {
                    pill(ui, "● Grabando", GOOD);
                } else {
                    pill(ui, "● Sin grabar", ACCENT);
                    if ui.add(egui::Button::new("Iniciar").corner_radius(14.0)).on_hover_text("Arranca Poro en la bandeja").clicked() {
                        start = true;
                    }
                }
                pill(ui, &format!("{}  Guardar clip", self.status.hotkey), Color32::from_rgb(210, 214, 224));
                match &self.status.voice {
                    Some(p) => pill(ui, &format!("Voz: «{p}»"), Color32::from_rgb(210, 214, 224)),
                    None => pill(ui, "Voz desactivada", MUTED),
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new("⚙  Ajustes").corner_radius(8.0).min_size(egui::vec2(100.0, 30.0))).clicked() {
                        settings = true;
                    }
                });
            });
        });
        if go_back {
            self.back();
        }
        if settings {
            self.open_settings();
        }
        if start {
            self.start_tray();
            self.status.tray_running = true;
        }
    }

    fn side_bar(&mut self, ctx: &egui::Context) {
        let games = self.lib.games();
        let total = self.lib.clips.len();
        let favs = self.lib.favorite_count();
        let mut nav: Option<(Page, Option<String>)> = None;
        let mut folder = false;
        egui::SidePanel::left("nav").exact_width(236.0).resizable(false).frame(egui::Frame::new().fill(SIDEBAR).inner_margin(egui::Margin::same(14))).show(ctx, |ui| {
            if nav_item(ui, "▦   Biblioteca", Some(total), self.page == Page::Library && self.game_filter.is_none()) {
                nav = Some((Page::Library, None));
            }
            if nav_item(ui, "★   Favoritos", Some(favs), self.page == Page::Favorites) {
                nav = Some((Page::Favorites, None));
            }
            ui.add_space(16.0);
            ui.label(RichText::new("JUEGOS").size(11.5).color(MUTED).strong());
            ui.add_space(4.0);
            let list_h = (ui.available_height() - 96.0).max(60.0);
            egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                for (g, n) in &games {
                    if nav_item(ui, &format!("▸   {g}"), Some(*n), self.page == Page::Library && self.game_filter.as_deref() == Some(g.as_str())) {
                        nav = Some((Page::Library, Some(g.clone())));
                    }
                }
                if games.is_empty() {
                    ui.label(RichText::new("Aún no hay clips").size(12.5).color(MUTED));
                }
            });
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                if ui.add(egui::Button::new("Abrir carpeta de clips").corner_radius(8.0).min_size(egui::vec2(ui.available_width(), 30.0))).clicked() {
                    folder = true;
                }
                ui.add_space(6.0);
                ui.label(RichText::new(format!("{} clips · {}", total, library::size_text(self.lib.total_size()))).size(12.5).color(MUTED));
                ui.label(RichText::new("ALMACENAMIENTO").size(11.5).color(MUTED).strong());
            });
        });
        if let Some((page, game)) = nav {
            self.page = page;
            self.game_filter = game;
        }
        if folder {
            let _ = std::fs::create_dir_all(self.lib.root());
            let _ = std::process::Command::new("explorer").arg(self.lib.root()).spawn();
        }
    }

    fn library_page(&mut self, ctx: &egui::Context) {
        let mut open: Option<PathBuf> = None;
        let mut toggle: Option<PathBuf> = None;
        let mut import = false;
        let title = match (&self.page, &self.game_filter) {
            (Page::Favorites, _) => "Favoritos".to_string(),
            (_, Some(g)) => g.clone(),
            _ => "Biblioteca".to_string(),
        };
        let needle = self.search.trim().to_lowercase();
        let visible: Vec<usize> = (0..self.lib.clips.len())
            .filter(|&i| {
                let c = &self.lib.clips[i];
                (self.page != Page::Favorites || self.lib.is_favorite(&c.path))
                    && self.game_filter.as_ref().is_none_or(|g| *g == c.game)
                    && (needle.is_empty() || c.path.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase().contains(&needle)) || c.game.to_lowercase().contains(&needle))
            })
            .collect();

        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 22, right: 8, top: 14, bottom: 0 })).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&title).size(24.0).strong().color(Color32::WHITE));
                ui.label(RichText::new(format!("{} clips", visible.len())).size(13.0).color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(14.0);
                    ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Buscar clips…").desired_width(210.0).margin(egui::vec2(8.0, 6.0)));
                    if ui.add(egui::Button::new("Abrir archivo…").corner_radius(8.0).min_size(egui::vec2(110.0, 30.0))).clicked() {
                        import = true;
                    }
                });
            });
            ui.add_space(10.0);

            if self.lib.clips.is_empty() {
                onboarding(ui, &self.status);
                return;
            }
            if visible.is_empty() {
                ui.add_space(60.0);
                ui.vertical_centered(|ui| {
                    let msg = if self.page == Page::Favorites { "Aún no tienes favoritos" } else { "Ningún clip coincide" };
                    ui.label(RichText::new(msg).size(18.0).color(Color32::from_rgb(210, 214, 224)));
                    if self.page == Page::Favorites {
                        ui.label(RichText::new("Pulsa la estrella ☆ de un clip para guardarlo aquí").color(MUTED));
                    }
                });
                return;
            }

            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let gap = 14.0;
                let avail = ui.available_width() - 16.0;
                let cols = (((avail + gap) / (250.0 + gap)).floor() as usize).max(1);
                let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).min(420.0);
                // Grupos por juego, en el orden del clip más reciente de cada uno.
                let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
                for &i in &visible {
                    let g = &self.lib.clips[i].game;
                    match groups.iter_mut().find(|(n, _)| n == g) {
                        Some((_, v)) => v.push(i),
                        None => groups.push((g.clone(), vec![i])),
                    }
                }
                for (game, idxs) in &groups {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(game).size(17.0).strong().color(Color32::from_rgb(235, 238, 245)));
                        ui.label(RichText::new(idxs.len().to_string()).size(13.0).color(MUTED));
                    });
                    ui.add_space(4.0);
                    for row in idxs.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &i in row {
                                let c = &self.lib.clips[i];
                                match clip_card(ui, c, self.lib.is_favorite(&c.path), w) {
                                    CardAction::Open => open = Some(c.path.clone()),
                                    CardAction::Favorite => toggle = Some(c.path.clone()),
                                    CardAction::None => {}
                                }
                            }
                        });
                        ui.add_space(gap - 4.0);
                    }
                    ui.add_space(10.0);
                }
            });
        });

        if let Some(p) = toggle {
            self.lib.toggle_favorite(&p);
        }
        if let Some(p) = open {
            self.open(&p, ctx);
        }
        if import {
            self.open_dialog(ctx);
        }
    }

    fn detail_page(&mut self, ctx: &egui::Context) {
        let mut seek_to: Option<u64> = None;
        let mut action = DetailAction::None;
        let Some(l) = &mut self.loaded else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() / 3.0);
                    ui.label(RichText::new("No se pudo abrir el clip").size(20.0));
                    if let Some(e) = &self.error {
                        ui.colored_label(ACCENT, e);
                    }
                });
            });
            return;
        };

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
                        ui.label(RichText::new("Espacio: reproducir  ·  ←/→: ±5 s  ·  Esc: volver").color(MUTED).small());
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

        let path = l.path.clone();
        let favorite = self.lib.is_favorite(&path);
        let meta = std::fs::metadata(&path).ok();
        let game = self.lib.clips.iter().find(|c| c.path == path).map(|c| c.game.clone()).unwrap_or_else(|| {
            path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        });
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        egui::SidePanel::right("details")
            .exact_width(300.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(egui::Margin::same(16)))
            .show(ctx, |ui| {
                ui.label(RichText::new("Detalles").size(18.0).strong().color(Color32::WHITE));
                ui.add_space(10.0);
                ui.label(RichText::new("NOMBRE").size(11.5).color(MUTED));
                ui.add(egui::TextEdit::singleline(&mut self.rename_buf).desired_width(f32::INFINITY).margin(egui::vec2(8.0, 6.0)));
                if self.rename_buf.trim() != stem && !self.rename_buf.trim().is_empty() && ui.add(egui::Button::new("Renombrar").corner_radius(8.0)).clicked() {
                    action = DetailAction::Rename;
                }
                ui.add_space(8.0);
                if let Some(m) = &meta {
                    if let Ok(t) = m.modified() {
                        detail_row(ui, "FECHA", &library::date_text(t));
                    }
                }
                detail_row(ui, "JUEGO", &game);
                detail_row(ui, "DURACIÓN", &time_text(l.duration_us));
                if let Some(m) = &meta {
                    detail_row(ui, "TAMAÑO", &library::size_text(m.len()));
                }
                detail_row(ui, "RESOLUCIÓN", &format!("{}×{}", l.clip.width, l.clip.height));
                detail_row(ui, "PISTAS DE AUDIO", &if l.names.is_empty() { "Ninguna".to_string() } else { l.names.join(", ") });
                if let Some(e) = &self.error {
                    ui.colored_label(ACCENT, e);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    let w = ui.available_width();
                    if self.confirm_delete {
                        ui.label(RichText::new("Va a la papelera de reciclaje.").size(12.0).color(MUTED));
                        ui.horizontal(|ui| {
                            if ui.add(big_button("Sí, eliminar", Color32::from_rgb(200, 60, 60), (w - 8.0) / 2.0)).clicked() {
                                action = DetailAction::Delete;
                            }
                            if ui.add(egui::Button::new("Cancelar").corner_radius(8.0).min_size(egui::vec2((w - 8.0) / 2.0, 32.0))).clicked() {
                                self.confirm_delete = false;
                            }
                        });
                    } else if ui.add(egui::Button::new(RichText::new("Eliminar").color(Color32::from_rgb(255, 120, 120))).corner_radius(8.0).min_size(egui::vec2(w, 32.0))).clicked() {
                        self.confirm_delete = true;
                    }
                    if ui.add(egui::Button::new("Mostrar en la carpeta").corner_radius(8.0).min_size(egui::vec2(w, 32.0))).clicked() {
                        action = DetailAction::Reveal;
                    }
                    if ui.add(big_button("Exportar copia", ACCENT, w)).clicked() {
                        action = DetailAction::Export;
                    }
                    let fav = egui::Button::new(RichText::new(if favorite { "★  Quitar de favoritos" } else { "☆  Añadir a favoritos" }).color(if favorite { STAR } else { Color32::WHITE }))
                        .corner_radius(8.0)
                        .min_size(egui::vec2(w, 32.0));
                    if ui.add(fav).clicked() {
                        action = DetailAction::Favorite;
                    }
                });
            });

        let mut toggle_play = false;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(10, 11, 14)).inner_margin(egui::Margin::same(12))).show(ctx, |ui| {
            if let Some(t) = &l.texture {
                let avail = ui.available_size();
                let ratio = l.clip.width as f32 / l.clip.height.max(1) as f32;
                let mut size = egui::vec2(avail.x, avail.x / ratio);
                if size.y > avail.y {
                    size = egui::vec2(avail.y * ratio, avail.y);
                }
                ui.centered_and_justified(|ui| {
                    let resp = ui.add(egui::Image::new((t.id(), size)).corner_radius(8.0).sense(egui::Sense::click()));
                    toggle_play = resp.clicked();
                });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("Cargando vídeo…").color(MUTED));
                });
            }
        });
        if toggle_play {
            let p = !l.playing;
            l.set_playing(p);
        }

        match action {
            DetailAction::None => {}
            DetailAction::Favorite => self.lib.toggle_favorite(&path),
            DetailAction::Export => self.export_open = true,
            DetailAction::Reveal => {
                let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
            }
            DetailAction::Rename => self.rename_current(ctx),
            DetailAction::Delete => self.delete_current(),
        }
    }

    fn export_window(&mut self, ctx: &egui::Context) {
        if !self.export_open {
            return;
        }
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
                    ui.colored_label(GOOD, format!("Exportado: {}", p.display()));
                }
                Some(Err(e)) => {
                    ui.colored_label(ACCENT, e);
                }
                None => {}
            }
        });
        self.export_open = open;
    }
}

/// Estado vacío: tres pasos en vez de una pantalla en blanco.
fn onboarding(ui: &mut egui::Ui, status: &Status) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("Todavía no hay clips").size(24.0).strong().color(Color32::WHITE));
        ui.label(RichText::new("Poro graba en segundo plano y guarda los últimos segundos cuando se lo pides").color(MUTED));
        ui.add_space(22.0);
        let voice = status.voice.as_ref().map_or_else(|| "Activa la voz en Ajustes para no tocar el teclado".to_string(), |p| format!("o di «{p}»"));
        let steps = [
            ("1", "Abre un juego", "Poro lo detecta solo y empieza a recordar".to_string()),
            ("2", "Guarda el clip", format!("Pulsa {} {voice}", status.hotkey)),
            ("3", "Míralo aquí", "Aparece en la biblioteca, agrupado por juego".to_string()),
        ];
        ui.horizontal(|ui| {
            ui.add_space((ui.available_width() - 3.0 * 270.0 - 2.0 * 14.0).max(0.0) / 2.0);
            for (n, title, text) in steps {
                egui::Frame::new().fill(CARD).corner_radius(12.0).inner_margin(egui::Margin::same(18)).show(ui, |ui| {
                    ui.set_width(234.0);
                    ui.set_min_height(120.0);
                    ui.label(RichText::new(n).size(26.0).strong().color(ACCENT));
                    ui.label(RichText::new(title).size(16.0).strong().color(Color32::WHITE));
                    ui.label(RichText::new(text).size(13.0).color(MUTED));
                });
                ui.add_space(14.0);
            }
        });
    });
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Archivos soltados sobre la ventana.
        if let Some(p) = ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone())) {
            self.open(&p, ctx);
        }
        // Tareas periódicas: clips nuevos, estado de la bandeja y peticiones de otros procesos.
        if self.last_scan.elapsed() > std::time::Duration::from_secs(3) {
            self.lib.rescan();
            self.last_scan = std::time::Instant::now();
        }
        if self.last_status.elapsed() > std::time::Duration::from_secs(2) {
            self.refresh_status();
        }
        self.take_open_request(ctx);
        self.lib.poll(ctx);
        ctx.request_repaint_after(std::time::Duration::from_millis(500));

        let typing = ctx.memory(|m| m.focused().is_some());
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
            if self.page == Page::Detail && !typing {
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
        }
        if self.page == Page::Detail && !typing && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.back();
        }

        self.top_bar(ctx);
        match self.page {
            Page::Detail => self.detail_page(ctx),
            _ => {
                self.side_bar(ctx);
                self.library_page(ctx);
            }
        }
        self.export_window(ctx);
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

fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
}

fn clips_dir(exe_dir: &Path) -> PathBuf {
    clipmachine_core::Config::load(&exe_dir.join("config.toml")).map_or_else(|_| clipmachine_core::default_output_dir(), |c| c.output_dir)
}

/// Solo una ventana del hub: si ya hay una, se le pasa el clip (si lo hay) y se trae al frente.
fn hand_over_to_running_hub(dir: &Path, clip: Option<&Path>) -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};
    unsafe {
        let Ok(_mutex) = CreateMutexW(None, true, w!("Local\\PoroHub")) else { return false };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            // Este proceso es el primero: el mutex vive hasta que salga.
            return false;
        }
        if let Some(c) = clip {
            let _ = std::fs::write(dir.join("abrir.txt"), c.to_string_lossy().as_bytes());
        }
        if let Ok(hwnd) = FindWindowW(None, w!("Poro — Clips")) {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        true
    }
}

fn main() -> eframe::Result {
    let dir = exe_dir();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let start_tray = args.iter().any(|a| a == "--iniciar");
    let arg = args.iter().find(|a| !a.to_string_lossy().starts_with("--")).map(PathBuf::from);
    if start_tray && !tray_running() {
        let _ = std::process::Command::new(dir.join("poro.exe")).spawn();
    }
    if hand_over_to_running_hub(&dir, arg.as_deref()) {
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Poro — Clips")
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([980.0, 600.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Poro — Clips",
        options,
        Box::new(move |cc| {
            setup(&cc.egui_ctx);
            let repaint_ctx = cc.egui_ctx.clone();
            let mut lib = Library::new(clips_dir(&dir), &dir, move || repaint_ctx.request_repaint());
            lib.rescan();
            let mut app = App {
                exe_dir: dir,
                lib,
                page: Page::Library,
                back_to: Page::Library,
                game_filter: None,
                search: String::new(),
                loaded: None,
                error: None,
                export_open: false,
                export: ExportState {
                    separate: true,
                    progress: Arc::new(AtomicU32::new(0)),
                    result: Arc::new(Mutex::new(None)),
                    running: false,
                },
                confirm_delete: false,
                rename_buf: String::new(),
                last_scan: std::time::Instant::now(),
                last_status: std::time::Instant::now(),
                status: Status { tray_running: false, hotkey: "F9".into(), voice: None },
                settings_child: None,
            };
            app.refresh_status();
            if let Some(p) = arg.filter(|p| p.exists()) {
                app.open(&p, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}
