//! Hub de Poro: biblioteca de clips con miniaturas agrupados por juego, favoritos y, en la
//! misma ventana, el reproductor/editor (una línea por pista de audio con volumen, silencio y
//! solo, y exportación de una copia con esos ajustes).

#![windows_subsystem = "windows"]

mod audio;
mod discord;
mod export;
mod library;
mod mp4;
mod theme;
mod video;
mod voice_train;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText, Stroke};

use audio::{db_to_gain, Output, Shared, Track, PEAK_BINS};
use library::{Clip, Library};
use theme::{
    action_button, anim, ic, icon, logo_texture, mix, paint_icon, paint_logo, window_icon, Kind,
    ACCENT, ACCENT_HOVER, BG, BORDER, CARD, CARD_HOVER, DANGER, FIELD, GOOD, MUTED, ON_ACCENT, PANEL,
    RAIL, SELECTED, STAR, TEXT,
};
use video::{Cmd, Video};

const LANE_COLORS: [Color32; 6] = [
    Color32::from_rgb(190, 242, 52),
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
    /// Recorte en segundos (inicio, fin); `None` es el clip entero.
    trim: Option<(f32, f32)>,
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

/// Estado de la búsqueda de actualizaciones (la hace un hilo; el hub solo lo pinta).
enum UpdateState {
    None,
    Available(clipmachine_core::update::Release),
    Installing,
    /// El instalador terminó y este hub sigue abierto (no lo cerró): hay que reabrir Poro.
    Done,
    Failed(String),
}

/// Resultado de «Copiar para Discord», que se hace en un hilo.
enum DiscordState {
    Idle,
    Working,
    Done(String),
    Failed(String),
}

/// Mira en GitHub si hay una release nueva al abrir el hub y luego cada 6 horas.
fn spawn_update_check(state: Arc<Mutex<UpdateState>>, ctx: egui::Context) {
    let _ = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || loop {
            if let Some(r) = clipmachine_core::update::latest() {
                if clipmachine_core::update::is_newer(env!("CARGO_PKG_VERSION"), &r.version) {
                    if let Ok(mut st) = state.lock() {
                        if matches!(*st, UpdateState::None) {
                            *st = UpdateState::Available(r);
                        }
                    }
                    ctx.request_repaint();
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(6 * 3600));
        });
}

/// Lo que muestra la barra superior sobre la grabación.
struct Status {
    tray_running: bool,
    clip_seconds: u32,
    disk_free: Option<u64>,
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
    logo: egui::TextureHandle,
    update: Arc<Mutex<UpdateState>>,
    discord: Arc<Mutex<DiscordState>>,
    /// Aviso tras marcar un clip como falso positivo (texto, es_error).
    fp_message: Option<(String, bool)>,
    /// Tras aprender de un falso positivo se pregunta si borrar el clip.
    fp_ask_delete: bool,
    /// Reentrenamiento de la frase en marcha tras marcar un clip como correcto o falso positivo.
    retrain: Option<std::sync::mpsc::Receiver<Result<clipmachine_voice::custom::Retrained, String>>>,
    /// Ventana para entrenar la frase de voz, mientras está abierta.
    voice_modal: Option<voice_train::Modal>,
    /// Vista actual (página y juego filtrado) y desde cuándo se muestra, para el fundido de entrada.
    view: (Page, Option<String>),
    view_since: std::time::Instant,
    fade: f32,
}

fn time_text(us: u64) -> String {
    let t = us / 100_000;
    format!("{:02}:{:02}.{}", t / 600, (t / 10) % 60, t % 10)
}

fn load(path: &Path, ctx: &egui::Context) -> Result<Loaded, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("no se pudo leer {}: {e}", path.display()))?;
    let clip = mp4::parse(&bytes)?;
    drop(bytes);
    let mut tracks = Vec::new();
    for t in &clip.audio {
        let pcm = audio::decode(&t.packets)?;
        let peaks = audio::peaks(&pcm);
        tracks.push(Track {
            name: t.name.clone(),
            pcm,
            peaks,
        });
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
            .map(|i| {
                if self.mute[i] || (any_solo && !self.solo[i]) {
                    0.0
                } else {
                    db_to_gain(self.db[i])
                }
            })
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
        self.export.trim = None;
        if let Ok(mut d) = self.discord.lock() {
            *d = DiscordState::Idle;
        }
        self.fp_message = None;
        self.fp_ask_delete = false;
        match load(path, ctx) {
            Ok(l) => {
                self.error = None;
                self.rename_buf = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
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
        self.page = if self.back_to == Page::Detail {
            Page::Library
        } else {
            self.back_to
        };
        self.lib.rescan();
    }

    fn open_settings(&mut self) {
        if self
            .settings_child
            .as_mut()
            .is_some_and(|c| c.try_wait().ok().flatten().is_none())
        {
            return;
        }
        self.settings_child = std::process::Command::new(self.exe_dir.join("poro-settings.exe"))
            .arg(self.exe_dir.join("config.toml"))
            .spawn()
            .ok();
    }

    fn start_tray(&self) {
        let _ = std::process::Command::new(self.exe_dir.join("poro.exe")).spawn();
    }

    fn rename_current(&mut self, ctx: &egui::Context) {
        let Some(l) = &self.loaded else { return };
        let old = l.path.clone();
        let clean: String = self
            .rename_buf
            .chars()
            .filter(|c| !"\\/:*?\"<>|".contains(*c))
            .collect();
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
                // La ventana del disparo (si la hay) acompaña al clip.
                let _ = std::fs::rename(
                    clipmachine_voice::custom::trigger_sidecar(&old),
                    clipmachine_voice::custom::trigger_sidecar(&new),
                );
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
        if self.lib.is_favorite(&path) {
            // Los favoritos no se eliminan: hay que quitarles la estrella antes.
            self.loaded = Some(l);
            self.error = Some("Es un clip favorito: quítale la estrella para poder eliminarlo".into());
            return;
        }
        drop(l);
        if library::recycle(&path) {
            let _ = std::fs::remove_file(clipmachine_voice::custom::trigger_sidecar(&path));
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
            self.status.clip_seconds = cfg.clip_seconds;
            let phrase = if self.exe_dir.join("custom_wakeword.bin").exists() {
                voice_train::active_phrase(&self.exe_dir).unwrap_or_else(|| "tu frase".to_string())
            } else {
                "poro clipea eso".to_string()
            };
            self.status.voice = cfg.voice.enabled.then_some(phrase);
            self.lib.set_root(cfg.output_dir);
        }
        self.status.disk_free = disk_free(self.lib.root());
        self.last_status = std::time::Instant::now();
    }

    /// Otro proceso (la bandeja o un segundo intento de abrir el hub) pide abrir un clip.
    fn take_open_request(&mut self, ctx: &egui::Context) {
        let file = self.exe_dir.join("abrir.txt");
        let Ok(text) = std::fs::read_to_string(&file) else {
            return;
        };
        let _ = std::fs::remove_file(&file);
        let path = PathBuf::from(text.trim());
        if !text.trim().is_empty() && path.exists() {
            self.open(&path, ctx);
        }
    }

    fn start_export(&mut self) {
        let Some(l) = &self.loaded else { return };
        let stem = l
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "clip".into());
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
                *r = Some(Err(
                    "Elige otro nombre: no se sobrescribe el clip original".into()
                ));
            }
            return;
        }
        let clip = l.clip.clone();
        let names = l.names.clone();
        let shared = l.shared.clone();
        let gains = l.effective_gains();
        let separate = self.export.separate;
        let range = self.export.trim.map_or((0, u64::MAX), |(a, b)| ((a * 1e6) as u64, (b * 1e6) as u64));
        let progress = self.export.progress.clone();
        let result = self.export.result.clone();
        progress.store(0, Relaxed);
        self.export.running = true;
        std::thread::spawn(move || {
            let r = export::export(
                &clip,
                &names,
                &shared.tracks,
                &gains,
                separate,
                range,
                &out,
                &progress,
            )
            .map(|()| out);
            if let Ok(mut slot) = result.lock() {
                *slot = Some(r);
            }
        });
    }
}

fn play_button(ui: &mut egui::Ui, playing: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(46.0, 46.0), egui::Sense::click());
    let c = rect.center();
    let t = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.14);
    let down = anim(ui.ctx(), (resp.id, "down"), resp.is_pointer_button_down_on(), 0.08);
    let radius = 23.0 + 2.5 * t - 2.0 * down;
    let p = ui.painter();
    p.circle_filled(c, radius, mix(ACCENT, ACCENT_HOVER, t));
    if playing {
        for dx in [-6.0_f32, 2.0] {
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(c.x + dx, c.y - 8.5), egui::vec2(4.5, 17.0)),
                1.5,
                ON_ACCENT,
            );
        }
    } else {
        p.add(egui::Shape::convex_polygon(
            vec![
                egui::pos2(c.x - 6.0, c.y - 10.0),
                egui::pos2(c.x - 6.0, c.y + 10.0),
                egui::pos2(c.x + 11.0, c.y),
            ],
            ON_ACCENT,
            Stroke::NONE,
        ));
    }
    resp.on_hover_text(if playing {
        "Pausa (Espacio)"
    } else {
        "Reproducir (Espacio)"
    })
}

fn chip(ui: &mut egui::Ui, text: &str, on: bool, color: Color32, tip: &str) -> bool {
    let fill = if on { color } else { FIELD };
    let txt = RichText::new(text)
        .strong()
        .size(12.0)
        .color(if on { ON_ACCENT } else { MUTED });
    ui.add(
        egui::Button::new(txt)
            .fill(fill)
            .corner_radius(6.0)
            .min_size(egui::vec2(26.0, 22.0)),
    )
    .on_hover_text(tip)
    .clicked()
}

/// Regla de tiempo alineada con las ondas; clic o arrastre para moverse.
/// Cambia el inicio o el fin del recorte (en segundos). Nunca dura menos de medio segundo, y
/// abarcar el clip entero es no recortar.
fn set_trim(trim: &mut Option<(f32, f32)>, total: f32, start: Option<f32>, end: Option<f32>) {
    let (mut a, mut b) = trim.unwrap_or((0.0, total));
    if let Some(t) = start {
        a = t.clamp(0.0, (b - 0.5).max(0.0));
    }
    if let Some(t) = end {
        b = t.clamp((a + 0.5).min(total), total);
    }
    *trim = (a > 0.05 || b < total - 0.05).then_some((a, b));
}

fn ruler(ui: &mut egui::Ui, duration_us: u64, pos_us: u64, seek: &mut Option<u64>, trim: &mut Option<(f32, f32)>) {
    let width = ui.available_width();
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::click_and_drag());
    let wave = egui::Rect::from_min_max(
        egui::pos2(rect.min.x + HEADER_W, rect.min.y),
        egui::pos2(rect.max.x - 4.0, rect.max.y),
    );
    let painter = ui.painter_at(rect);
    let secs = (duration_us / 1_000_000) as usize;
    let step = if wave.width() / (secs.max(1) as f32) > 36.0 {
        1
    } else if wave.width() / (secs.max(1) as f32) > 14.0 {
        5
    } else {
        10
    };
    for s in (0..=secs).step_by(step) {
        let x = wave.min.x + wave.width() * (s as f32 * 1e6 / duration_us.max(1) as f32);
        painter.line_segment(
            [
                egui::pos2(x, rect.max.y - 7.0),
                egui::pos2(x, rect.max.y - 1.0),
            ],
            Stroke::new(1.0_f32, MUTED.gamma_multiply(0.7)),
        );
        painter.text(
            egui::pos2(x + 3.0, rect.min.y + 3.0),
            egui::Align2::LEFT_TOP,
            format!("{}:{:02}", s / 60, s % 60),
            egui::FontId::proportional(10.5),
            MUTED,
        );
    }
    // Topes del recorte: se cogen al empezar a arrastrar cerca de ellos; en el resto, se busca.
    let total = duration_us.max(1) as f32 / 1e6;
    let (mut start, mut end) = trim.unwrap_or((0.0, total));
    let at = |t: f32| wave.min.x + wave.width() * (t / total).clamp(0.0, 1.0);
    let grabbed = resp.id.with("tope");
    if resp.drag_started() {
        let near = ui.input(|i| i.pointer.press_origin()).and_then(|p| {
            let (a, b) = ((p.x - at(start)).abs(), (p.x - at(end)).abs());
            (a.min(b) <= 9.0).then_some(if a <= b { 1u8 } else { 2 })
        });
        ui.data_mut(|d| d.insert_temp(grabbed, near.unwrap_or(0)));
    }
    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let f = ((p.x - wave.min.x) / wave.width()).clamp(0.0, 1.0);
            let handle = if resp.clicked() { 0 } else { ui.data(|d| d.get_temp::<u8>(grabbed)).unwrap_or(0) };
            match handle {
                1 => set_trim(trim, total, Some(f * total), None),
                2 => set_trim(trim, total, None, Some(f * total)),
                _ => *seek = Some((f64::from(f) * duration_us as f64) as u64),
            }
            (start, end) = trim.unwrap_or((0.0, total));
        }
    }
    if trim.is_some() {
        for (a, b) in [(wave.min.x, at(start)), (at(end), wave.max.x)] {
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(a, rect.min.y), egui::pos2(b.max(a), rect.max.y)), 0.0, Color32::from_black_alpha(170));
        }
    }
    for x in [at(start), at(end)] {
        painter.rect_filled(egui::Rect::from_center_size(egui::pos2(x, rect.center().y), egui::vec2(5.0, rect.height())), 2.0, STAR);
    }
    let f = pos_us as f32 / duration_us.max(1) as f32;
    let x = wave.min.x + wave.width() * f.clamp(0.0, 1.0);
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(x - 5.0, rect.max.y - 9.0),
            egui::pos2(x + 5.0, rect.max.y - 9.0),
            egui::pos2(x, rect.max.y - 1.0),
        ],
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
    painter.rect_filled(
        egui::Rect::from_min_size(
            rect.min + egui::vec2(0.0, 8.0),
            egui::vec2(4.0, LANE_H - 16.0),
        ),
        2.0,
        color,
    );

    // Cabecera: nombre, silencio/solo y volumen.
    let head = egui::Rect::from_min_size(
        rect.min + egui::vec2(14.0, 6.0),
        egui::vec2(HEADER_W - 24.0, 24.0),
    );
    let mut head_ui = ui.new_child(egui::UiBuilder::new().max_rect(head));
    head_ui.horizontal(|ui| {
        ui.label(RichText::new(&l.names[i]).strong().size(14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if chip(
                ui,
                "S",
                l.solo[i],
                Color32::from_rgb(210, 153, 34),
                "Solo: oír solo esta pista",
            ) {
                l.solo[i] = !l.solo[i];
            }
            if chip(ui, "M", l.mute[i], DANGER, "Silenciar esta pista") {
                l.mute[i] = !l.mute[i];
            }
        });
    });
    let slider_rect = egui::Rect::from_min_size(
        rect.min + egui::vec2(14.0, 33.0),
        egui::vec2(HEADER_W - 24.0, 20.0),
    );
    let mut slider_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(slider_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // Anchos fijos: el deslizador no cambia de tamaño al mover el volumen.
    slider_ui.spacing_mut().slider_width = HEADER_W - 24.0 - 72.0;
    slider_ui.add(egui::Slider::new(&mut l.db[i], -60.0..=18.0).show_value(false));
    let txt = if l.db[i] <= -60.0 {
        "silencio".to_string()
    } else {
        format!("{:+.0} dB", l.db[i])
    };
    let (lr, _) = slider_ui.allocate_exact_size(egui::vec2(42.0, 18.0), egui::Sense::hover());
    slider_ui.painter().text(
        lr.right_center(),
        egui::Align2::RIGHT_CENTER,
        txt,
        egui::FontId::proportional(11.5),
        MUTED,
    );
    let (rr, rresp) = slider_ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    if l.db[i] != 0.0 {
        slider_ui.painter().text(
            rr.center(),
            egui::Align2::CENTER_CENTER,
            "↺",
            egui::FontId::proportional(15.0),
            if rresp.hovered() {
                Color32::WHITE
            } else {
                MUTED
            },
        );
        if rresp.on_hover_text("Volver a 0 dB").clicked() {
            l.db[i] = 0.0;
        }
    }

    // Onda con la posición de reproducción; clic o arrastre para moverse.
    let wave = egui::Rect::from_min_max(
        egui::pos2(rect.min.x + HEADER_W, rect.min.y + 5.0),
        egui::pos2(rect.max.x - 5.0, rect.max.y - 5.0),
    );
    painter.rect_filled(wave, 6.0, FIELD);
    let gain = if l.mute[i] { 0.0 } else { db_to_gain(l.db[i]) };
    let mid = wave.center().y;
    let half = wave.height() / 2.0 - 2.0;
    let playhead = wave.min.x
        + wave.width()
            * (l.shared.position_us() as f32 / l.duration_us.max(1) as f32).clamp(0.0, 1.0);
    let (played, ahead) = if gain == 0.0 {
        (MUTED.gamma_multiply(0.5), MUTED.gamma_multiply(0.3))
    } else {
        (color, color.gamma_multiply(0.45))
    };
    painter.line_segment(
        [
            egui::pos2(wave.min.x + 4.0, mid),
            egui::pos2(wave.max.x - 4.0, mid),
        ],
        Stroke::new(1.0_f32, MUTED.gamma_multiply(0.25)),
    );
    let cols = wave.width().max(1.0) as usize;
    for x in 0..cols {
        let b0 = x * PEAK_BINS / cols;
        let b1 = ((x + 1) * PEAK_BINS / cols).max(b0 + 1).min(PEAK_BINS);
        let peak = l.peaks[i][b0..b1].iter().copied().fold(0.0f32, f32::max) * gain;
        let h = (peak.min(1.0).sqrt() * half).max(0.6);
        let px = wave.min.x + x as f32 + 0.5;
        painter.line_segment(
            [egui::pos2(px, mid - h), egui::pos2(px, mid + h)],
            Stroke::new(1.0_f32, if px <= playhead { played } else { ahead }),
        );
    }
    let resp = ui.interact(
        wave,
        ui.id().with(("wave", i)),
        egui::Sense::click_and_drag(),
    );
    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let f = ((p.x - wave.min.x) / wave.width()).clamp(0.0, 1.0);
            *changed_seek = Some((f64::from(f) * l.duration_us as f64) as u64);
        }
    }
    painter.line_segment(
        [
            egui::pos2(playhead, rect.min.y + 2.0),
            egui::pos2(playhead, rect.max.y - 2.0),
        ],
        Stroke::new(1.5_f32, Color32::WHITE),
    );
}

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

/// Espacio libre del disco donde están los clips.
fn disk_free(dir: &Path) -> Option<u64> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut free = 0u64;
    let probe = if dir.exists() {
        dir.to_path_buf()
    } else {
        dir.ancestors().find(|p| p.exists())?.to_path_buf()
    };
    unsafe {
        GetDiskFreeSpaceExW(
            &HSTRING::from(probe.as_os_str()),
            Some(&mut free),
            None,
            None,
        )
        .ok()?
    };
    Some(free)
}

#[derive(PartialEq)]
enum CardAction {
    None,
    Open,
    Favorite,
}

#[derive(PartialEq)]
enum DetailAction {
    None,
    Favorite,
    Export,
    Discord,
    FalsePositive,
    Correct,
    Reveal,
    Rename,
    Delete,
}

/// Tarjeta de un clip: miniatura con duración, estrella de favorito, nombre y metadatos.
fn clip_card(ui: &mut egui::Ui, clip: &Clip, favorite: bool, w: f32, index: usize) -> CardAction {
    let thumb_h = (w - 16.0) * 9.0 / 16.0;
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(w, thumb_h + 16.0 + 54.0), egui::Sense::click());
    let hovered = resp.hovered();
    // Aparición: cada tarjeta se desvanece y sube un poco, escalonadas por posición.
    let now = ui.input(|i| i.time);
    let born = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(resp.id.with("born"), || now));
    let appear = ((now - born - (index.min(10) as f64) * 0.035) / 0.32).clamp(0.0, 1.0) as f32;
    let appear = egui::emath::easing::cubic_out(appear);
    if appear < 1.0 {
        ui.ctx().request_repaint();
    }
    let t = anim(ui.ctx(), (resp.id, "hover"), hovered, 0.16);
    if t > 0.0 && t < 1.0 {
        ui.ctx().request_repaint();
    }
    let rect = rect.translate(egui::vec2(0.0, (1.0 - appear) * 14.0 - 3.0 * t));
    let mut painter = ui.painter().clone();
    painter.set_opacity(appear);
    painter.rect_filled(rect, 12.0, mix(CARD, CARD_HOVER, t));
    painter.rect_stroke(rect, 12.0, Stroke::new(1.0_f32, BORDER), egui::StrokeKind::Inside);
    if t > 0.0 {
        painter.rect_stroke(
            rect,
            12.0,
            Stroke::new(1.5_f32, ACCENT.gamma_multiply(t)),
            egui::StrokeKind::Inside,
        );
    }
    let thumb = egui::Rect::from_min_size(
        rect.min + egui::vec2(8.0, 8.0),
        egui::vec2(w - 16.0, thumb_h),
    );
    match &clip.thumb {
        Some(tex) => {
            // La miniatura se acerca un poco al pasar el ratón.
            let z = 0.035 * t;
            let uv = egui::Rect::from_min_max(egui::pos2(z, z), egui::pos2(1.0 - z, 1.0 - z));
            painter.add(egui::epaint::RectShape::filled(
                thumb,
                8.0,
                Color32::WHITE,
            ).with_texture(tex.id(), uv));
        }
        None => {
            painter.rect_filled(thumb, 8.0, FIELD);
            paint_icon(
                &painter,
                thumb.center(),
                ic::LIBRARY,
                30.0,
                MUTED.gamma_multiply(0.6),
            );
        }
    }
    if let Some(d) = clip.duration_us {
        let galley = painter.layout_no_wrap(
            library::duration_text(d),
            egui::FontId::proportional(12.5),
            Color32::WHITE,
        );
        let badge = egui::Rect::from_min_size(
            egui::pos2(
                thumb.max.x - galley.size().x - 18.0,
                thumb.max.y - galley.size().y - 12.0,
            ),
            galley.size() + egui::vec2(12.0, 6.0),
        );
        painter.rect_filled(badge, 6.0, Color32::from_black_alpha(190));
        painter.galley(badge.min + egui::vec2(6.0, 3.0), galley, Color32::WHITE);
    }
    // Estrella de favorito: siempre visible si lo es; si no, solo al pasar el ratón.
    let star = egui::Rect::from_center_size(
        egui::pos2(thumb.max.x - 22.0, thumb.min.y + 22.0),
        egui::vec2(32.0, 32.0),
    );
    let star_resp = ui.interact(
        star,
        ui.id().with(("star", &clip.path)),
        egui::Sense::click(),
    );
    let star_t = anim(ui.ctx(), (resp.id, "star"), star_resp.hovered(), 0.12);
    if favorite || hovered {
        painter.circle_filled(
            star.center(),
            16.0 + 2.0 * star_t,
            Color32::from_black_alpha((150.0 + 70.0 * star_t) as u8),
        );
        paint_icon(
            &painter,
            star.center(),
            if favorite {
                ic::STAR_FILL
            } else {
                ic::STAR_OUT
            },
            16.0,
            if favorite { STAR } else { Color32::WHITE },
        );
    }
    let text_x = rect.min.x + 12.0;
    let clip_rect = egui::Rect::from_min_max(
        egui::pos2(text_x, thumb.max.y + 6.0),
        egui::pos2(rect.max.x - 10.0, rect.max.y),
    );
    let tp = painter.with_clip_rect(clip_rect);
    let name = clip
        .path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    tp.text(
        egui::pos2(text_x, thumb.max.y + 11.0),
        egui::Align2::LEFT_TOP,
        name,
        egui::FontId::proportional(14.5),
        TEXT,
    );
    paint_icon(
        &tp,
        egui::pos2(text_x + 7.0, thumb.max.y + 41.0),
        ic::GAME,
        13.0,
        MUTED,
    );
    let meta = format!(
        "{}  ·  {}  ·  {}",
        clip.game,
        library::size_text(clip.size),
        library::ago_text(clip.modified)
    );
    tp.text(
        egui::pos2(text_x + 20.0, thumb.max.y + 33.0),
        egui::Align2::LEFT_TOP,
        meta,
        egui::FontId::proportional(12.0),
        MUTED,
    );

    if star_resp.clicked() {
        CardAction::Favorite
    } else if resp.clicked() {
        CardAction::Open
    } else {
        CardAction::None
    }
}

/// Botón redondo de la barra de iconos de la izquierda.
fn rail_button(ui: &mut egui::Ui, glyph: &str, selected: bool, tip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(46.0, 46.0), egui::Sense::click());
    let hover = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.14);
    let sel = anim(ui.ctx(), (resp.id, "sel"), selected, 0.2);
    if hover > 0.0 && hover < 1.0 || sel > 0.0 && sel < 1.0 {
        ui.ctx().request_repaint();
    }
    let p = ui.painter();
    let c = rect.center();
    p.circle_filled(c, 23.0 * (0.8 + 0.2 * hover.max(sel)), mix(RAIL, Color32::from_rgb(27, 37, 51), hover));
    if sel > 0.0 {
        p.circle_filled(c, 23.0 * sel, SELECTED);
        p.circle_stroke(
            c,
            23.0 * sel,
            Stroke::new(1.0_f32, Color32::from_rgb(90, 130, 170).gamma_multiply(sel)),
        );
    }
    paint_icon(
        p,
        c,
        glyph,
        20.0 + 1.5 * hover,
        mix(mix(MUTED, TEXT, hover), Color32::WHITE, sel),
    );
    resp.on_hover_text(tip).clicked()
}

/// Fila de la barra lateral de la biblioteca: icono, texto y recuento.
fn nav_row(
    ui: &mut egui::Ui,
    glyph: &str,
    text: &str,
    count: Option<usize>,
    selected: bool,
) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::click());
    let hover = anim(ui.ctx(), (resp.id, "hover"), resp.hovered(), 0.14);
    let sel = anim(ui.ctx(), (resp.id, "sel"), selected, 0.2);
    if hover > 0.0 && hover < 1.0 || sel > 0.0 && sel < 1.0 {
        ui.ctx().request_repaint();
    }
    let p = ui.painter();
    p.rect_filled(
        rect,
        8.0,
        mix(
            mix(PANEL, Color32::from_rgb(27, 37, 51), hover),
            SELECTED,
            sel,
        ),
    );
    // Barra blanca a la izquierda que crece al seleccionar.
    if sel > 0.0 {
        let h = 18.0 * sel;
        p.rect_filled(
            egui::Rect::from_center_size(
                rect.left_center() + egui::vec2(3.0, 0.0),
                egui::vec2(3.0, h),
            ),
            2.0,
            ACCENT,
        );
    }
    let color = mix(Color32::from_rgb(196, 210, 226), Color32::WHITE, sel);
    paint_icon(
        p,
        rect.left_center() + egui::vec2(20.0 + 2.0 * sel, 0.0),
        glyph,
        16.0,
        mix(MUTED, ACCENT, sel.max(hover * 0.6)),
    );
    p.with_clip_rect(rect.with_max_x(rect.max.x - 40.0)).text(
        rect.left_center() + egui::vec2(40.0 + 2.0 * sel, 0.0),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(14.5),
        color,
    );
    if let Some(n) = count {
        p.text(
            rect.right_center() - egui::vec2(14.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            n.to_string(),
            egui::FontId::proportional(12.5),
            MUTED,
        );
    }
    resp.clicked()
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(text).size(11.5).color(MUTED).strong());
    ui.add_space(4.0);
}

/// Tecla (cuadro oscuro) seguida de lo que hace, como en la barra superior de Medal.
fn key_chip(ui: &mut egui::Ui, key: &str, label: &str) {
    egui::Frame::new()
        .fill(FIELD)
        .corner_radius(7.0)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(key).size(12.5).strong().color(TEXT));
        });
    ui.label(
        RichText::new(label)
            .size(14.0)
            .color(Color32::from_rgb(207, 220, 234)),
    );
}

fn detail_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(RichText::new(label).size(11.5).color(MUTED).strong());
    ui.label(RichText::new(value).size(13.5).color(TEXT));
    ui.add_space(6.0);
}

impl App {
    fn top_bar(&mut self, ctx: &egui::Context) {
        let mut go_back = false;
        let mut start = false;
        let mut train_voice = false;
        egui::TopBottomPanel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (logo, lresp) =
                        ui.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::hover());
                    let hover = anim(ctx, "logo-hover", lresp.hovered(), 0.18);
                    if hover > 0.0 && hover < 1.0 {
                        ctx.request_repaint();
                    }
                    // El poro se agranda un poco al pasar el ratón.
                    let size = 34.0 + 5.0 * hover;
                    paint_logo(
                        ui.painter(),
                        &self.logo,
                        egui::Rect::from_center_size(logo.center(), egui::vec2(size, size)),
                    );
                    ui.add_space(6.0);
                    if self.page == Page::Detail {
                        if action_button(ui, ic::BACK, "Biblioteca", 124.0, Kind::Normal).clicked()
                        {
                            go_back = true;
                        }
                        ui.add_space(6.0);
                    }
                    // Estado siempre visible: grabando o no, y los atajos activos.
                    let (dot, text) = if self.status.tray_running {
                        (GOOD, "Grabando")
                    } else {
                        (DANGER, "Sin grabar")
                    };
                    ui.label(icon(ic::GAME, 18.0, MUTED));
                    // Punto de estado: si graba, late suavemente.
                    let pulse = if self.status.tray_running {
                        ctx.request_repaint_after(std::time::Duration::from_millis(50));
                        0.65 + 0.35 * (ctx.input(|i| i.time) as f32 * 3.2).sin()
                    } else {
                        1.0
                    };
                    ui.label(RichText::new("●").size(11.0).color(dot.gamma_multiply(pulse)));
                    ui.label(
                        RichText::new(text)
                            .size(14.0)
                            .color(Color32::from_rgb(207, 220, 234)),
                    );
                    if !self.status.tray_running
                        && ui
                            .add(egui::Button::new("Iniciar").corner_radius(8.0))
                            .on_hover_text("Arranca Poro en la bandeja")
                            .clicked()
                    {
                        start = true;
                    }
                    ui.add_space(10.0);
                    key_chip(
                        ui,
                        &self.status.hotkey,
                        &format!("Clip {} s", self.status.clip_seconds),
                    );
                    ui.add_space(6.0);
                    match &self.status.voice {
                        Some(p) => {
                            egui::Frame::new()
                                .fill(FIELD)
                                .corner_radius(7.0)
                                .inner_margin(egui::Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.label(icon(ic::MIC, 13.0, ACCENT));
                                });
                            ui.label(
                                RichText::new(format!("«{p}»"))
                                    .size(14.0)
                                    .color(Color32::from_rgb(207, 220, 234)),
                            );
                        }
                        None => {
                            ui.label(RichText::new("Voz desactivada").size(13.0).color(MUTED));
                        }
                    }
                    if self.status.voice.is_some()
                        && ui
                            .add(egui::Button::new("Entrenar voz").corner_radius(8.0))
                            .on_hover_text("Graba 8 tomas para que Poro te entienda con tu propia frase")
                            .clicked()
                    {
                        train_voice = true;
                    }
                });
            });
        if go_back {
            self.back();
        }
        if start {
            self.start_tray();
            self.status.tray_running = true;
        }
        if train_voice && self.voice_modal.is_none() {
            let config = clipmachine_core::Config::load(&self.exe_dir.join("config.toml")).ok();
            self.voice_modal = Some(voice_train::Modal::new(config.as_ref()));
        }
    }

    /// Franja bajo la barra superior cuando hay una versión nueva: un botón la instala.
    fn update_banner(&mut self, ctx: &egui::Context) {
        let mut install: Option<clipmachine_core::update::Release> = None;
        let mut dismiss = false;
        {
            let Ok(st) = self.update.lock() else { return };
            if matches!(*st, UpdateState::None) {
                return;
            }
            let t = anim(ctx, "update-banner", true, 0.35);
            if t < 1.0 {
                ctx.request_repaint();
            }
            egui::TopBottomPanel::top("update")
                .frame(
                    egui::Frame::new()
                        .fill(PANEL)
                        .inner_margin(egui::Margin::symmetric(16, 8)),
                )
                .show(ctx, |ui| {
                    ui.set_opacity(t);
                    ui.horizontal(|ui| {
                        ui.label(icon(ic::EXPORT, 16.0, ACCENT));
                        match &*st {
                            UpdateState::Available(r) => {
                                ui.label(
                                    RichText::new(format!(
                                        "Hay una versión nueva de Poro: {} (tienes la {}).",
                                        r.version,
                                        env!("CARGO_PKG_VERSION")
                                    ))
                                    .size(14.0)
                                    .color(TEXT),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if action_button(ui, "", "Actualizar ahora", 150.0, Kind::Primary)
                                            .clicked()
                                        {
                                            install = Some(r.clone());
                                        }
                                        if action_button(ui, "", "Luego", 80.0, Kind::Normal).clicked() {
                                            dismiss = true;
                                        }
                                    },
                                );
                            }
                            UpdateState::Installing => {
                                ui.label(
                                    RichText::new("Instalando la actualización… Poro se cerrará y se abrirá solo.")
                                        .size(14.0)
                                        .color(TEXT),
                                );
                                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                            }
                            UpdateState::Done => {
                                ui.label(
                                    RichText::new("Poro se ha actualizado. Ciérralo y ábrelo de nuevo para usar la versión nueva.")
                                        .size(14.0)
                                        .color(TEXT),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if action_button(ui, "", "Cerrar", 80.0, Kind::Normal).clicked() {
                                            dismiss = true;
                                        }
                                    },
                                );
                            }
                            UpdateState::Failed(e) => {
                                ui.label(
                                    RichText::new(format!("No se pudo actualizar: {e}"))
                                        .size(14.0)
                                        .color(DANGER),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if action_button(ui, "", "Cerrar", 80.0, Kind::Normal).clicked() {
                                            dismiss = true;
                                        }
                                    },
                                );
                            }
                            UpdateState::None => {}
                        }
                    });
                });
        }
        if dismiss {
            if let Ok(mut st) = self.update.lock() {
                *st = UpdateState::None;
            }
        }
        if let Some(r) = install {
            if let Ok(mut st) = self.update.lock() {
                *st = UpdateState::Installing;
            }
            let state = self.update.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = clipmachine_core::update::download_and_install(&r);
                if let Ok(mut st) = state.lock() {
                    *st = match result {
                        Ok(()) => UpdateState::Done,
                        Err(e) => UpdateState::Failed(e),
                    };
                }
                ctx.request_repaint();
            });
        }
    }

    /// Barra estrecha de iconos de la izquierda.
    fn rail(&mut self, ctx: &egui::Context) {
        let mut nav: Option<Page> = None;
        let mut settings = false;
        egui::SidePanel::left("rail")
            .exact_width(70.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(RAIL)
                    .inner_margin(egui::Margin::symmetric(12, 12)),
            )
            .show(ctx, |ui| {
                let in_library = self.page == Page::Library
                    || (self.page == Page::Detail && self.back_to == Page::Library);
                let in_favs = self.page == Page::Favorites
                    || (self.page == Page::Detail && self.back_to == Page::Favorites);
                if rail_button(ui, ic::LIBRARY, in_library, "Biblioteca") {
                    nav = Some(Page::Library);
                }
                if rail_button(ui, ic::STAR_OUT, in_favs, "Favoritos") {
                    nav = Some(Page::Favorites);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if rail_button(ui, ic::SETTINGS, false, "Ajustes") {
                        settings = true;
                    }
                });
            });
        if let Some(page) = nav {
            if self.page == Page::Detail {
                self.back();
            }
            self.page = page;
            self.game_filter = None;
        }
        if settings {
            self.open_settings();
        }
    }

    /// Panel de la biblioteca: Todos, Favoritos, juegos y almacenamiento.
    fn library_panel(&mut self, ctx: &egui::Context) {
        let games = self.lib.games();
        let total = self.lib.clips.len();
        let favs = self.lib.favorite_count();
        let used = self.lib.total_size();
        let mut nav: Option<(Page, Option<String>)> = None;
        let mut folder = false;
        egui::SidePanel::left("nav")
            .exact_width(236.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Biblioteca")
                        .size(19.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(10.0);
                if nav_row(
                    ui,
                    ic::GRID,
                    "Todos",
                    Some(total),
                    self.page == Page::Library && self.game_filter.is_none(),
                ) {
                    nav = Some((Page::Library, None));
                }
                if nav_row(
                    ui,
                    ic::STAR_OUT,
                    "Favoritos",
                    Some(favs),
                    self.page == Page::Favorites,
                ) {
                    nav = Some((Page::Favorites, None));
                }
                section_label(ui, "JUEGOS");
                let list_h = (ui.available_height() - 120.0).max(60.0);
                egui::ScrollArea::vertical()
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (g, n) in &games {
                            let glyph = if g == "Escritorio" {
                                ic::DESKTOP
                            } else {
                                ic::GAME
                            };
                            if nav_row(
                                ui,
                                glyph,
                                g,
                                Some(*n),
                                self.page == Page::Library
                                    && self.game_filter.as_deref() == Some(g.as_str()),
                            ) {
                                nav = Some((Page::Library, Some(g.clone())));
                            }
                        }
                        if games.is_empty() {
                            ui.label(RichText::new("Aún no hay clips").size(12.5).color(MUTED));
                        }
                    });
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if action_button(
                        ui,
                        ic::FOLDER,
                        "Abrir carpeta de clips",
                        ui.available_width(),
                        Kind::Normal,
                    )
                    .clicked()
                    {
                        folder = true;
                    }
                    ui.add_space(8.0);
                    let free = self.status.disk_free;
                    let text = match free {
                        Some(f) => format!(
                            "{} usados · {} libres",
                            library::size_text(used),
                            library::size_text(f)
                        ),
                        None => format!("{} usados", library::size_text(used)),
                    };
                    ui.label(RichText::new(text).size(12.5).color(MUTED));
                    let (bar, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 6.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(bar, 3.0, FIELD);
                    let frac = free.map_or(0.0, |f| used as f32 / (used + f).max(1) as f32);
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            bar.min,
                            egui::vec2((bar.width() * frac).max(4.0), 6.0),
                        ),
                        3.0,
                        ACCENT,
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("ALMACENAMIENTO")
                            .size(11.5)
                            .color(MUTED)
                            .strong(),
                    );
                });
            });
        if let Some((page, game)) = nav {
            self.page = page;
            self.game_filter = game;
        }
        if folder {
            let _ = std::fs::create_dir_all(self.lib.root());
            let _ = std::process::Command::new("explorer")
                .arg(self.lib.root())
                .spawn();
        }
    }

    fn library_page(&mut self, ctx: &egui::Context) {
        let mut open: Option<PathBuf> = None;
        let mut toggle: Option<PathBuf> = None;
        let mut import = false;
        let title = match (&self.page, &self.game_filter) {
            (Page::Favorites, _) => "Favoritos".to_string(),
            (_, Some(g)) => g.clone(),
            _ => "Todos los clips".to_string(),
        };
        let fade = self.fade;
        let needle = self.search.trim().to_lowercase();
        let visible: Vec<usize> = (0..self.lib.clips.len())
            .filter(|&i| {
                let c = &self.lib.clips[i];
                (self.page != Page::Favorites || self.lib.is_favorite(&c.path))
                    && self.game_filter.as_ref().is_none_or(|g| *g == c.game)
                    && (needle.is_empty()
                        || c.path
                            .file_stem()
                            .is_some_and(|s| s.to_string_lossy().to_lowercase().contains(&needle))
                        || c.game.to_lowercase().contains(&needle))
            })
            .collect();

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin {
                left: 24,
                right: 10,
                top: 16,
                bottom: 0,
            }))
            .show(ctx, |ui| {
                ui.set_opacity(fade);
                ui.add_space((1.0 - fade) * 10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&title)
                            .size(24.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.label(
                        RichText::new(if visible.len() == 1 {
                            "1 clip".to_string()
                        } else {
                            format!("{} clips", visible.len())
                        })
                        .size(13.0)
                        .color(MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(14.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.search)
                                .hint_text("Buscar clips o juegos")
                                .desired_width(230.0)
                                .margin(egui::vec2(10.0, 10.0)),
                        );
                        if action_button(ui, ic::OPEN, "Abrir archivo", 140.0, Kind::Normal)
                            .clicked()
                        {
                            import = true;
                        }
                    });
                });
                ui.add_space(12.0);

                if self.lib.clips.is_empty() {
                    onboarding(ui, &self.status);
                    return;
                }
                if visible.is_empty() {
                    ui.add_space(70.0);
                    ui.vertical_centered(|ui| {
                        paint_icon_label(
                            ui,
                            if self.page == Page::Favorites {
                                ic::STAR_OUT
                            } else {
                                ic::SEARCH
                            },
                        );
                        let msg = if self.page == Page::Favorites {
                            "Aún no tienes favoritos"
                        } else {
                            "Ningún clip coincide"
                        };
                        ui.label(RichText::new(msg).size(18.0).color(TEXT));
                        if self.page == Page::Favorites {
                            ui.label(
                                RichText::new("Pulsa la estrella de un clip para guardarlo aquí")
                                    .color(MUTED),
                            );
                        }
                    });
                    return;
                }

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let gap = 16.0;
                        let avail = ui.available_width() - 18.0;
                        let cols = (((avail + gap) / (270.0 + gap)).floor() as usize).max(1);
                        let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).min(440.0);
                        // Grupos por juego, en el orden del clip más reciente de cada uno.
                        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
                        for &i in &visible {
                            let g = &self.lib.clips[i].game;
                            match groups.iter_mut().find(|(n, _)| n == g) {
                                Some((_, v)) => v.push(i),
                                None => groups.push((g.clone(), vec![i])),
                            }
                        }
                        let mut n = 0;
                        for (game, idxs) in &groups {
                            ui.horizontal(|ui| {
                                ui.label(icon(
                                    if game == "Escritorio" {
                                        ic::DESKTOP
                                    } else {
                                        ic::GAME
                                    },
                                    18.0,
                                    ACCENT,
                                ));
                                ui.label(RichText::new(game).size(17.0).strong().color(TEXT));
                                ui.label(
                                    RichText::new(idxs.len().to_string())
                                        .size(13.0)
                                        .color(MUTED),
                                );
                            });
                            ui.add_space(6.0);
                            for row in idxs.chunks(cols) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for &i in row {
                                        let c = &self.lib.clips[i];
                                        n += 1;
                                        match clip_card(ui, c, self.lib.is_favorite(&c.path), w, n) {
                                            CardAction::Open => open = Some(c.path.clone()),
                                            CardAction::Favorite => toggle = Some(c.path.clone()),
                                            CardAction::None => {}
                                        }
                                    }
                                });
                                ui.add_space(gap - 4.0);
                            }
                            ui.add_space(12.0);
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
        let fade = self.fade;
        let Some(l) = &mut self.loaded else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() / 3.0);
                    ui.label(RichText::new("No se pudo abrir el clip").size(20.0));
                    if let Some(e) = &self.error {
                        ui.colored_label(DANGER, e);
                    }
                });
            });
            return;
        };

        egui::TopBottomPanel::bottom("lanes")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(18, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if play_button(ui, l.playing).clicked() {
                        let p = !l.playing;
                        l.set_playing(p);
                    }
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(time_text(l.shared.position_us()))
                            .monospace()
                            .size(22.0)
                            .color(Color32::WHITE),
                    );
                    ui.label(
                        RichText::new(format!("/ {}", time_text(l.duration_us)))
                            .monospace()
                            .size(15.0)
                            .color(MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // La ayuda de teclas solo se muestra si hay sitio.
                        if ui.available_width() > 420.0 {
                            ui.label(
                                RichText::new("Espacio: reproducir  ·  ←/→: ±5 s  ·  Esc: volver")
                                    .color(MUTED)
                                    .small(),
                            );
                        }
                        if let Some(e) = &l.output.error {
                            ui.label(
                                RichText::new(format!("sin audio: {e}"))
                                    .color(DANGER)
                                    .small(),
                            );
                        }
                    });
                });
                ui.add_space(8.0);
                let total = l.duration_us as f32 / 1e6;
                ui.horizontal(|ui| {
                    let now = l.shared.position_us() as f32 / 1e6;
                    ui.label(RichText::new("Recorte").color(MUTED).small());
                    if ui.button("Empezar aquí").on_hover_text("Tecla I").clicked() {
                        set_trim(&mut self.export.trim, total, Some(now), None);
                    }
                    if ui.button("Acabar aquí").on_hover_text("Tecla O").clicked() {
                        set_trim(&mut self.export.trim, total, None, Some(now));
                    }
                    if let Some((a, b)) = self.export.trim {
                        if ui.button("Quitar").clicked() {
                            self.export.trim = None;
                        }
                        ui.label(RichText::new(format!("{a:.1} s – {b:.1} s ({:.1} s)", b - a)).color(STAR).small());
                    }
                });
                ruler(ui, l.duration_us, l.shared.position_us(), &mut seek_to, &mut self.export.trim);
                // Con la ventana baja las pistas ceden altura al vídeo (como mucho un cuarto de la ventana).
                let visible = ((l.names.len().min(4) as f32) * (LANE_H + 5.0)).min(ctx.screen_rect().height() * 0.25);
                egui::ScrollArea::vertical()
                    .min_scrolled_height(visible)
                    .max_height(visible)
                    .show(ui, |ui| {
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
        let game = self
            .lib
            .clips
            .iter()
            .find(|c| c.path == path)
            .map(|c| c.game.clone())
            .unwrap_or_else(|| {
                path.parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        // En ventanas estrechas el panel cede espacio al vídeo (entre 240 y 310 px).
        let side_w = (ctx.screen_rect().width() * 0.3).clamp(240.0, 310.0);
        egui::SidePanel::right("details")
            .exact_width(side_w)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::same(18)),
            )
            .show(ctx, |ui| {
              // Con la ventana baja, el panel entero se desplaza en vez de cortar los botones.
              egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.label(
                    RichText::new("Detalles")
                        .size(19.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(12.0);
                ui.label(RichText::new("NOMBRE").size(11.5).color(MUTED).strong());
                ui.add(
                    egui::TextEdit::singleline(&mut self.rename_buf)
                        .desired_width(f32::INFINITY)
                        .margin(egui::vec2(10.0, 8.0)),
                );
                if self.rename_buf.trim() != stem
                    && !self.rename_buf.trim().is_empty()
                    && action_button(
                        ui,
                        ic::SAVE,
                        "Renombrar",
                        ui.available_width(),
                        Kind::Normal,
                    )
                    .clicked()
                {
                    action = DetailAction::Rename;
                }
                ui.add_space(10.0);
                let w = ui.available_width();
                if action_button(ui, ic::EXPORT, "Exportar copia", w, Kind::Primary).clicked() {
                    action = DetailAction::Export;
                }
                ui.add_space(6.0);
                let state = self.discord.lock().ok();
                let working = state.as_deref().is_some_and(|s| matches!(s, DiscordState::Working));
                let label = if working { "Preparando para Discord…" } else { "Copiar para Discord" };
                if action_button(ui, ic::OPEN, label, w, Kind::Normal).clicked() && !working {
                    action = DetailAction::Discord;
                }
                match state.as_deref() {
                    Some(DiscordState::Done(m)) => {
                        ui.label(RichText::new(m).size(12.0).color(GOOD));
                    }
                    Some(DiscordState::Failed(m)) => {
                        ui.label(RichText::new(m).size(12.0).color(DANGER));
                    }
                    _ => {}
                }
                // Solo los clips guardados por voz tienen la ventana del disparo.
                if clipmachine_voice::custom::trigger_sidecar(&path).exists() {
                    if action_button(ui, ic::STAR_FILL, "Fue correcto", w, Kind::Normal)
                        .on_hover_text("Dije la frase: Poro aprende de este audio para detectarte mejor")
                        .clicked()
                    {
                        action = DetailAction::Correct;
                    }
                    ui.add_space(6.0);
                    if action_button(ui, ic::DELETE, "Fue un falso positivo", w, Kind::Normal)
                        .on_hover_text("Poro no debió guardar este clip: aprende a no activarse con este audio")
                        .clicked()
                    {
                        action = DetailAction::FalsePositive;
                    }
                }
                if self.retrain.is_some() {
                    ui.label(RichText::new("Reentrenando tu frase…").size(12.0).color(MUTED));
                }
                if let Some((m, is_error)) = &self.fp_message {
                    ui.label(RichText::new(m).size(12.0).color(if *is_error { DANGER } else { GOOD }));
                }
                if self.fp_ask_delete {
                    ui.label(RichText::new("¿Quieres borrar el clip?").size(13.0).color(TEXT));
                    ui.horizontal(|ui| {
                        if action_button(ui, ic::DELETE, "Sí, borrar", (w - 8.0) / 2.0, Kind::Danger).clicked() {
                            action = DetailAction::Delete;
                        }
                        if action_button(ui, "", "No", (w - 8.0) / 2.0, Kind::Normal).clicked() {
                            self.fp_ask_delete = false;
                        }
                    });
                }
                ui.add_space(6.0);
                if action_button(
                    ui,
                    if favorite { ic::STAR_FILL } else { ic::STAR_OUT },
                    if favorite { "Quitar de favoritos" } else { "Añadir a favoritos" },
                    w,
                    Kind::Normal,
                )
                .clicked()
                {
                    action = DetailAction::Favorite;
                }
                ui.add_space(6.0);
                // «Mostrar en la carpeta» y «Eliminar» comparten fila para que quepan en ventanas bajas.
                if favorite || !self.confirm_delete {
                    ui.horizontal(|ui| {
                        if action_button(ui, ic::FOLDER, "Mostrar en la carpeta", w - 44.0, Kind::Normal).clicked() {
                            action = DetailAction::Reveal;
                        }
                        if action_button(ui, ic::DELETE, "", 36.0, Kind::Danger)
                            .on_hover_text(if favorite { "Los favoritos no se pueden eliminar: quita antes la estrella" } else { "Eliminar" })
                            .clicked()
                            && !favorite
                        {
                            self.confirm_delete = true;
                        }
                    });
                } else {
                    ui.label(RichText::new("Va a la papelera de reciclaje.").size(12.0).color(MUTED));
                    ui.horizontal(|ui| {
                        if action_button(ui, ic::DELETE, "Sí, eliminar", (w - 8.0) / 2.0, Kind::Danger).clicked() {
                            action = DetailAction::Delete;
                        }
                        if action_button(ui, "", "Cancelar", (w - 8.0) / 2.0, Kind::Normal).clicked() {
                            self.confirm_delete = false;
                        }
                    });
                }
                ui.add_space(14.0);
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
                detail_row(
                    ui,
                    "RESOLUCIÓN",
                    &format!("{}×{}", l.clip.width, l.clip.height),
                );
                detail_row(
                    ui,
                    "PISTAS DE AUDIO",
                    &if l.names.is_empty() {
                        "Ninguna".to_string()
                    } else {
                        l.names.join(", ")
                    },
                );
                if let Some(e) = &self.error {
                    ui.colored_label(DANGER, e);
                }

              });
            });

        let mut toggle_play = false;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.set_opacity(fade);
                if let Some(t) = &l.texture {
                    let avail = ui.available_size();
                    let ratio = l.clip.width as f32 / l.clip.height.max(1) as f32;
                    let mut size = egui::vec2(avail.x, avail.x / ratio);
                    if size.y > avail.y {
                        size = egui::vec2(avail.y * ratio, avail.y);
                    }
                    ui.centered_and_justified(|ui| {
                        let resp = ui.add(
                            egui::Image::new((t.id(), size))
                                .corner_radius(10.0)
                                .sense(egui::Sense::click()),
                        );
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
            DetailAction::FalsePositive | DetailAction::Correct => {
                let correct = matches!(action, DetailAction::Correct);
                let voice_paths = clipmachine_voice::Paths::beside_exe();
                let phrase = voice_train::active_phrase(&voice_paths.data_dir);
                let result = clipmachine_voice::custom::read_trigger_window(&path)
                    .ok_or_else(|| "este clip no guarda el audio del disparo".to_string())
                    .and_then(|w| match (&phrase, correct) {
                        (Some(name), false) => clipmachine_voice::custom::add_extra_negative(&voice_paths, name, &w),
                        (Some(name), true) => clipmachine_voice::custom::add_extra_positive(&voice_paths, name, &w),
                        (None, _) => Ok(()),
                    });
                self.fp_ask_delete = false;
                self.fp_message = Some(match result {
                    Ok(()) => {
                        let _ = std::fs::remove_file(clipmachine_voice::custom::trigger_sidecar(&path));
                        self.fp_ask_delete = !correct && !self.lib.is_favorite(&path);
                        match (voice_train::start_retrain(&voice_paths), correct) {
                            (Some(rx), _) => {
                                self.retrain = Some(rx);
                                ("Anotado. Reentrenando tu frase…".to_string(), false)
                            }
                            (None, true) => ("«poro clipea eso» no se puede mejorar con tu voz: entrena tu propia frase en Ajustes de voz para que aprenda.".to_string(), false),
                            (None, false) => ("Anotado, pero «poro clipea eso» no se puede corregir: entrena tu propia frase para que aprenda de los falsos positivos.".to_string(), false),
                        }
                    }
                    Err(e) => (format!("No se pudo anotar: {e}"), true),
                });
            }
            DetailAction::Discord => {
                let (state, ctx) = (self.discord.clone(), ctx.clone());
                let (clip, seconds, tracks) = (path.clone(), l.duration_us as f64 / 1e6, l.names.len());
                if let Ok(mut st) = state.lock() {
                    *st = DiscordState::Working;
                }
                std::thread::spawn(move || {
                    let result = discord::prepare(&clip, seconds, tracks).and_then(|file| {
                        discord::copy_file_to_clipboard(&file)?;
                        let mb = std::fs::metadata(&file).map_or(0.0, |m| m.len() as f64 / 1e6);
                        Ok(format!("Copiado ({mb:.1} MB): pégalo en Discord con Ctrl+V."))
                    });
                    if let Ok(mut st) = state.lock() {
                        *st = result.map_or_else(DiscordState::Failed, DiscordState::Done);
                    }
                    ctx.request_repaint();
                });
            }
            DetailAction::Reveal => {
                let _ = std::process::Command::new("explorer")
                    .arg(format!("/select,{}", path.display()))
                    .spawn();
            }
            DetailAction::Rename => self.rename_current(ctx),
            DetailAction::Delete => self.delete_current(),
        }
    }

    /// Recoge el resultado del reentrenamiento lanzado desde un clip.
    fn poll_retrain(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;
        let Some(rx) = &self.retrain else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                return;
            }
            Err(TryRecvError::Disconnected) => Err("el reentrenamiento se interrumpió".into()),
        };
        self.retrain = None;
        self.fp_message = Some(voice_train::retrain_message(result));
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
            ui.label("Guarda un clip nuevo con el recorte y los volúmenes, silencios y solos de ahora. El vídeo no se recodifica y el original no se toca.");
            if let (Some(l), Some((start, end))) = (&self.loaded, self.export.trim) {
                let (_, origin) = export::cut_range(&l.clip.video, (start * 1e6) as u64, (end * 1e6) as u64);
                let real = origin as f32 / 1e6;
                ui.label(RichText::new(format!("Recorte: de {real:.1} s a {end:.1} s ({:.1} s).", end - real)).strong());
                ui.label(RichText::new("El inicio retrocede al segundo completo anterior para no recodificar.").color(MUTED).small());
            } else {
                ui.label(RichText::new("Se exporta el clip entero. Para recortar, arrastra los topes amarillos de la línea de tiempo.").color(MUTED).small());
            }
            ui.add_space(6.0);
            if self.export.running {
                ui.add(egui::ProgressBar::new(self.export.progress.load(Relaxed) as f32 / 100.0).show_percentage());
                ctx.request_repaint();
            } else if action_button(ui, ic::EXPORT, "Elegir destino y exportar", 260.0, Kind::Primary).clicked() {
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
                    ui.colored_label(DANGER, e);
                }
                None => {}
            }
        });
        self.export_open = open;
    }
}

/// Icono grande y gris para los estados vacíos.
fn paint_icon_label(ui: &mut egui::Ui, glyph: &str) {
    ui.label(icon(glyph, 44.0, MUTED.gamma_multiply(0.6)));
    ui.add_space(6.0);
}

/// Estado vacío: tres pasos con ilustración, en vez de una pantalla en blanco.
fn onboarding(ui: &mut egui::Ui, status: &Status) {
    ui.add_space(ui.available_height() * 0.12);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new("Todavía no hay clips")
                .size(26.0)
                .strong()
                .color(Color32::WHITE),
        );
        ui.label(
            RichText::new(
                "Poro graba en segundo plano y guarda los últimos segundos cuando se lo pides",
            )
            .size(14.0)
            .color(MUTED),
        );
        ui.add_space(26.0);
        let voice = status
            .voice
            .as_ref()
            .map_or_else(String::new, |p| format!(" o di «{p}»"));
        let steps = [
            (
                ic::GAME,
                "Abre un juego",
                "Poro lo detecta solo y empieza a recordar los últimos segundos.".to_string(),
            ),
            (
                ic::KEYBOARD,
                "Guarda el clip",
                format!(
                    "Pulsa {}{voice} y se guardan los últimos {} s.",
                    status.hotkey, status.clip_seconds
                ),
            ),
            (
                ic::LIBRARY,
                "Míralo aquí",
                "Aparece en la biblioteca, agrupado por juego, listo para editar.".to_string(),
            ),
        ];
        let gap = 18.0;
        let w = ((ui.available_width() - 20.0 - 2.0 * gap) / 3.0).clamp(240.0, 440.0);
        ui.horizontal(|ui| {
            ui.add_space(((ui.available_width() - 3.0 * w - 2.0 * gap) / 2.0).max(0.0));
            ui.spacing_mut().item_spacing.x = gap;
            for (glyph, title, text) in steps {
                egui::Frame::new()
                    .fill(CARD)
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(w - 28.0);
                            let (art, _) = ui.allocate_exact_size(
                                egui::vec2(w - 28.0, 150.0),
                                egui::Sense::hover(),
                            );
                            ui.painter()
                                .rect_filled(art, 10.0, Color32::from_rgb(14, 20, 29));
                            paint_icon(
                                ui.painter(),
                                art.center(),
                                glyph,
                                72.0,
                                Color32::from_rgb(96, 128, 160),
                            );
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(title)
                                    .size(17.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.add_sized(
                                [w - 28.0, 44.0],
                                egui::Label::new(RichText::new(text).size(13.5).color(MUTED))
                                    .wrap(),
                            );
                        });
                    });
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
            // Al reproducir un recorte se para al llegar a su final y vuelve al principio.
            if let Some((a, b)) = self.export.trim {
                let (pos, end) = (l.shared.position_us(), (b * 1e6) as u64);
                if l.playing && pos >= end && pos < end + 300_000 {
                    l.set_playing(false);
                    l.seek((a * 1e6) as u64);
                }
            }
            if l.playing && l.shared.finished() {
                l.playing = false;
                l.video.send(Cmd::Play(false));
            }
            for (i, g) in l.effective_gains().into_iter().enumerate() {
                l.shared.set_gain(i, g);
            }
            if let Ok(mut slot) = l.video.latest.lock() {
                if let Some(f) = slot.take() {
                    let image =
                        egui::ColorImage::from_rgba_unmultiplied([f.width, f.height], &f.rgba);
                    match &mut l.texture {
                        Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                        None => {
                            l.texture =
                                Some(ctx.load_texture("frame", image, egui::TextureOptions::LINEAR))
                        }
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
                let (total, now) = (l.duration_us as f32 / 1e6, l.shared.position_us() as f32 / 1e6);
                if ctx.input(|i| i.key_pressed(egui::Key::I)) {
                    set_trim(&mut self.export.trim, total, Some(now), None);
                }
                if ctx.input(|i| i.key_pressed(egui::Key::O)) {
                    set_trim(&mut self.export.trim, total, None, Some(now));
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

        // Fundido de entrada cada vez que cambia la vista (página o juego filtrado).
        let view = (self.page, self.game_filter.clone());
        if view != self.view {
            self.view = view;
            self.view_since = std::time::Instant::now();
        }
        let t = (self.view_since.elapsed().as_secs_f32() / 0.22).min(1.0);
        self.fade = egui::emath::easing::cubic_out(t);
        if t < 1.0 {
            ctx.request_repaint();
        }

        self.poll_retrain(ctx);
        self.top_bar(ctx);
        self.update_banner(ctx);
        self.rail(ctx);
        match self.page {
            Page::Detail => self.detail_page(ctx),
            _ => {
                self.library_panel(ctx);
                self.library_page(ctx);
            }
        }
        self.export_window(ctx);
        if self.voice_modal.as_mut().is_some_and(|m| !m.show(ctx)) {
            self.voice_modal = None;
        }
    }
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

fn clips_dir(exe_dir: &Path) -> PathBuf {
    clipmachine_core::Config::load(&exe_dir.join("config.toml"))
        .map_or_else(|_| clipmachine_core::default_output_dir(), |c| c.output_dir)
}

/// Solo una ventana del hub: si ya hay una, se le pasa el clip (si lo hay) y se trae al frente.
fn hand_over_to_running_hub(dir: &Path, clip: Option<&Path>) -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    unsafe {
        let Ok(_mutex) = CreateMutexW(None, true, w!("Local\\PoroHub")) else {
            return false;
        };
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
    clipmachine_core::set_app_id();
    let dir = exe_dir();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let start_tray = args.iter().any(|a| a == "--iniciar");
    let arg = args
        .iter()
        .find(|a| !a.to_string_lossy().starts_with("--"))
        .map(PathBuf::from);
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
            .with_drag_and_drop(true)
            .with_icon(window_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Poro — Clips",
        options,
        Box::new(move |cc| {
            theme::setup(&cc.egui_ctx);
            let repaint_ctx = cc.egui_ctx.clone();
            let mut lib =
                Library::new(clips_dir(&dir), &dir, move || repaint_ctx.request_repaint());
            lib.rescan();
            let update_state = Arc::new(Mutex::new(UpdateState::None));
            spawn_update_check(update_state.clone(), cc.egui_ctx.clone());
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
                    trim: None,
                    progress: Arc::new(AtomicU32::new(0)),
                    result: Arc::new(Mutex::new(None)),
                    running: false,
                },
                confirm_delete: false,
                rename_buf: String::new(),
                last_scan: std::time::Instant::now(),
                last_status: std::time::Instant::now(),
                status: Status {
                    tray_running: false,
                    clip_seconds: 30,
                    disk_free: None,
                    hotkey: "F9".into(),
                    voice: None,
                },
                settings_child: None,
                logo: logo_texture(&cc.egui_ctx),
                update: update_state,
                voice_modal: None,
                discord: Arc::new(Mutex::new(DiscordState::Idle)),
                fp_message: None,
                fp_ask_delete: false,
                retrain: None,
                view: (Page::Library, None),
                view_since: std::time::Instant::now(),
                fade: 1.0,
            };
            app.refresh_status();
            if let Some(p) = arg.filter(|p| p.exists()) {
                app.open(&p, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}
