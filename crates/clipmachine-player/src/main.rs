//! Hub de Poro: biblioteca de clips con miniaturas agrupados por juego, favoritos y, en la
//! misma ventana, el reproductor/editor (una línea por pista de audio con volumen, silencio y
//! solo, y exportación de una copia con esos ajustes).

#![windows_subsystem = "windows"]

mod audio;
mod covers;
mod discord;
mod edit;
mod export;
mod library;
mod library_ui;
mod look_ui;
mod mp4;
mod theme;
mod video;
mod voice_train;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText, Stroke};

use audio::{db_to_gain, Output, Shared, Track, PEAK_BINS};
use library::Library;
use theme::{
    action_button, anim, bold, ic, icon, icon_button, logo_texture, mix, window_icon, Kind, ACCENT, ACCENT_HOVER, BG, BORDER, CARD, DANGER, FIELD, GOOD, MUTED,
    ON_ACCENT, PANEL, STAR, TEXT,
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
    Voice,
    Look,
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
    /// Dudas del detector sin responder.
    doubts: usize,
}

struct App {
    exe_dir: PathBuf,
    lib: Library,
    covers: covers::Covers,
    page: Page,
    back_to: Page,
    game_filter: Option<String>,
    search: String,
    loaded: Option<Loaded>,
    error: Option<String>,
    export_open: bool,
    export: ExportState,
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
    /// Página «Tu voz», mientras se está en ella.
    voice: Option<voice_train::VoicePage>,
    /// Página «Tu poro»; solo existe mientras se ve.
    look: Option<look_ui::LookPage>,
    peek: egui::TextureHandle,
    hero: egui::TextureHandle,
    layout: library_ui::View,
    selection: std::collections::HashSet<PathBuf>,
    /// Clips que se borrarán si se confirma.
    pending_delete: Vec<PathBuf>,
    toast: Option<(String, bool, std::time::Instant)>,
    fullscreen: bool,
    /// Volumen general de escucha (0 a 1) y el que había antes de silenciar.
    volume: f32,
    volume_before_mute: f32,
    /// Ventana «Mover a un juego nuevo»: los clips y el nombre que se está escribiendo.
    pending_move: Option<(Vec<PathBuf>, String)>,
    /// Tarjeta bajo el ratón (para Ctrl+C).
    hovered_clip: Option<PathBuf>,
    /// Captura de un fotograma en marcha.
    still: Option<std::sync::mpsc::Receiver<Result<PathBuf, String>>>,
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
    /// Los ajustes de ahora mismo, con el recorte dado.
    fn edit(&self, trim: Option<(f32, f32)>) -> edit::Edit {
        let tracks = (0..self.db.len()).map(|i| edit::TrackEdit { db: self.db[i], mute: self.mute[i], solo: self.solo[i] }).collect();
        edit::Edit { trim, tracks }
    }

    fn effective_gains(&self) -> Vec<f32> {
        self.edit(None).gains()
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
        self.remember_edit();
        self.loaded = None;
        self.export_open = false;
        self.export.trim = None;
        self.fp_message = None;
        self.fp_ask_delete = false;
        match load(path, ctx) {
            Ok(mut l) => {
                self.error = None;
                self.lib.mark_seen(path);
                // Como se dejó la última vez.
                if let Some(e) = self.lib.edit(path).filter(|e| e.tracks.len() == l.db.len()) {
                    for (i, t) in e.tracks.iter().enumerate() {
                        (l.db[i], l.mute[i], l.solo[i]) = (t.db, t.mute, t.solo);
                    }
                    self.export.trim = e.trim;
                    if let Some((a, _)) = e.trim {
                        l.seek((a * 1e6) as u64);
                    }
                }
                l.shared.set_master(self.volume);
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
        self.voice = None;
        self.selection.clear();
        self.page = Page::Detail;
    }

    /// Recuerda cómo está el clip abierto.
    fn remember_edit(&mut self) {
        if let Some(l) = &self.loaded {
            self.lib.set_edit(&l.path, l.edit(self.export.trim));
        }
    }

    /// Copia un clip para Discord (con sus ajustes) en un hilo; el resultado sale en un aviso.
    fn share_to_discord(&mut self, path: &Path, ctx: &egui::Context) {
        if self.discord.lock().is_ok_and(|s| matches!(*s, DiscordState::Working)) {
            self.toast("Todavía se está preparando el anterior", true);
            return;
        }
        let edit = match &self.loaded {
            Some(l) if l.path == path => Some(l.edit(self.export.trim)),
            _ => self.lib.edit(path).cloned(),
        };
        let (state, ctx, path) = (self.discord.clone(), ctx.clone(), path.to_path_buf());
        if let Ok(mut st) = state.lock() {
            *st = DiscordState::Working;
        }
        self.toast("Preparando para Discord…", false);
        std::thread::spawn(move || {
            let result = discord::share(&path, edit.as_ref());
            if let Ok(mut st) = state.lock() {
                *st = result.map_or_else(DiscordState::Failed, DiscordState::Done);
            }
            ctx.request_repaint();
        });
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        if let Some(l) = &self.loaded {
            l.shared.set_master(self.volume);
        }
        let _ = std::fs::write(self.exe_dir.join("volumen.txt"), format!("{:.2}", self.volume));
    }

    fn back(&mut self) {
        self.remember_edit();
        self.loaded = None;
        self.error = None;
        self.page = if self.back_to == Page::Detail {
            Page::Library
        } else {
            self.back_to
        };
        self.lib.rescan();
    }

    /// Cambia de página soltando lo que solo vive en la que se deja.
    fn go_to(&mut self, page: Page) {
        self.remember_edit();
        if page != Page::Voice {
            self.voice = None;
        }
        if page != Page::Look {
            self.look = None;
        }
        self.selection.clear();
        self.page = page;
        if page != Page::Library {
            self.game_filter = None;
        }
    }

    fn voice_page(&mut self) -> &mut voice_train::VoicePage {
        let dir = &self.exe_dir;
        self.voice.get_or_insert_with(|| {
            let config = clipmachine_core::Config::load(&dir.join("config.toml")).ok();
            voice_train::VoicePage::new(config.as_ref())
        })
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    /// Guarda como PNG, junto al clip y a tamaño completo, el fotograma que se está viendo.
    fn capture_still(&mut self, ctx: &egui::Context) {
        let Some(l) = &self.loaded else { return };
        if self.still.is_some() {
            return;
        }
        let (path, us, ctx) = (l.path.clone(), l.shared.position_us(), ctx.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let out = path.with_file_name(format!("{stem}_{:.2}s.png", us as f64 / 1e6));
            let result = video::init_thread()
                .and_then(|()| video::still(&path, us))
                .and_then(|f| library::write_png(&out, f.width, f.height, &f.rgba).ok_or_else(|| "no se pudo escribir el PNG".to_string()))
                .and_then(|()| discord::copy_file_to_clipboard(&out))
                .map(|()| out);
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.still = Some(rx);
    }

    fn poll_still(&mut self, _ctx: &egui::Context) {
        let Some(result) = self.still.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
        self.still = None;
        match result {
            Ok(_) => self.toast("Captura guardada junto al clip y copiada", false),
            Err(e) => self.toast(&format!("No se pudo capturar: {e}"), true),
        }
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
        self.remember_edit();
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
        self.status.doubts = if voice_train::active_phrase(&self.exe_dir).is_some() {
            let paths = clipmachine_voice::Paths::beside_exe();
            clipmachine_voice::custom::list_doubts(&paths).iter().filter(|d| d.said.is_none()).count()
        } else {
            0
        };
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
        if text.trim() == VOICE_ARG {
            if self.page == Page::Detail {
                self.back();
            }
            self.go_to(Page::Voice);
            return;
        }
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

enum DetailAction {
    None,
    Back,
    /// Abrir otro clip (el anterior o el siguiente).
    Go(Option<PathBuf>),
    Fullscreen,
    Still,
    Favorite,
    Export,
    Discord,
    Volume(f32),
    FalsePositive,
    Correct,
    Reveal,
    Rename,
    /// Preguntar antes de borrar.
    Delete,
    DeleteNow,
}

fn detail_label(ui: &mut egui::Ui, text: &str) {
    ui.label(bold(text, 11.0).color(MUTED));
}

fn detail_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.spacing_mut().item_spacing.y = 2.0;
    detail_label(ui, label);
    ui.label(RichText::new(value).size(13.5).color(TEXT));
    ui.add_space(8.0);
}

impl App {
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

    fn detail_page(&mut self, ctx: &egui::Context) {
        let mut seek_to: Option<u64> = None;
        let mut action = DetailAction::None;
        let fade = self.fade;
        let fullscreen = self.fullscreen;
        let (previous, next) = self.loaded.as_ref().map_or((None, None), |l| self.neighbours(&l.path));
        let Some(l) = &mut self.loaded else {
            let mut back = false;
            egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() / 3.0);
                    ui.label(bold("No se pudo abrir el clip", 20.0));
                    if let Some(e) = &self.error {
                        ui.colored_label(DANGER, e);
                    }
                    ui.add_space(10.0);
                    back = action_button(ui, ic::BACK, "Volver", 120.0, Kind::Normal).clicked();
                });
            });
            if back {
                self.back();
            }
            return;
        };

        let path = l.path.clone();
        let favorite = self.lib.is_favorite(&path);
        let meta = std::fs::metadata(&path).ok();
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let game = self.lib.clips.iter().find(|c| c.path == path).map(|c| c.game.clone()).unwrap_or_else(|| {
            path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        });

        if !fullscreen {
            egui::TopBottomPanel::top("cabecera")
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 18, right: 18, top: 14, bottom: 4 }))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if icon_button(ui, ic::BACK, TEXT, "Volver (Esc)").clicked() {
                            action = DetailAction::Back;
                        }
                        ui.add_space(2.0);
                        // Los botones van primero para que un nombre largo no los empuje fuera.
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if action_button(ui, ic::EXPORT, if self.export.trim.is_some() { "Exportar recorte" } else { "Exportar" }, if self.export.trim.is_some() { 176.0 } else { 124.0 }, Kind::Primary).clicked() {
                                action = DetailAction::Export;
                            }
                            let working = self.discord.lock().is_ok_and(|s| matches!(*s, DiscordState::Working));
                            if action_button(ui, ic::COPY, if working { "Preparando…" } else { "Para Discord" }, 142.0, Kind::Normal)
                                .on_hover_text("Copia el clip, con tu recorte y volúmenes, en menos de 10 MB para pegarlo con Ctrl+V (Ctrl+C)")
                                .clicked()
                                && !working
                            {
                                action = DetailAction::Discord;
                            }
                            if icon_button(ui, if favorite { ic::STAR_FILL } else { ic::STAR_OUT }, if favorite { STAR } else { TEXT }, if favorite { "Quitar de favoritos" } else { "Añadir a favoritos" }).clicked() {
                                action = DetailAction::Favorite;
                            }
                            if icon_button(ui, ic::FOLDER, TEXT, "Mostrar en la carpeta").clicked() {
                                action = DetailAction::Reveal;
                            }
                            if icon_button(ui, ic::DELETE, DANGER, "Eliminar").clicked() {
                                action = DetailAction::Delete;
                            }
                            ui.add_space(8.0);
                            ui.add_enabled_ui(next.is_some(), |ui| {
                                if icon_button(ui, ic::NEXT, TEXT, "Clip siguiente (Av Pág)").clicked() {
                                    action = DetailAction::Go(next.clone());
                                }
                            });
                            ui.add_enabled_ui(previous.is_some(), |ui| {
                                if icon_button(ui, ic::PREV, TEXT, "Clip anterior (Re Pág)").clicked() {
                                    action = DetailAction::Go(previous.clone());
                                }
                            });
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(bold(&stem, 17.0).color(Color32::WHITE)).truncate());
                            });
                        });
                    });
                });

            egui::TopBottomPanel::bottom("lanes")
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::symmetric(18, 12)))
                .show(ctx, |ui| {
                    let total = l.duration_us as f32 / 1e6;
                    ui.horizontal(|ui| {
                        if play_button(ui, l.playing).clicked() {
                            let p = !l.playing;
                            l.set_playing(p);
                        }
                        ui.add_space(6.0);
                        ui.label(bold(time_text(l.shared.position_us()), 21.0).color(Color32::WHITE));
                        ui.label(RichText::new(format!("/ {}", time_text(l.duration_us))).size(15.0).color(MUTED));
                        ui.add_space(12.0);
                        let now = l.shared.position_us() as f32 / 1e6;
                        if action_button(ui, "", "Empezar aquí", 116.0, Kind::Normal).on_hover_text("Recorta lo anterior (tecla I)").clicked() {
                            set_trim(&mut self.export.trim, total, Some(now), None);
                        }
                        if action_button(ui, "", "Acabar aquí", 110.0, Kind::Normal).on_hover_text("Recorta lo posterior (tecla O)").clicked() {
                            set_trim(&mut self.export.trim, total, None, Some(now));
                        }
                        if let Some((a, b)) = self.export.trim {
                            ui.label(bold(format!("{:.1} s", b - a), 13.5).color(STAR)).on_hover_text(format!("De {a:.1} s a {b:.1} s"));
                            if icon_button(ui, ic::CLOSE, MUTED, "Quitar el recorte").clicked() {
                                self.export.trim = None;
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, ic::FULLSCREEN, TEXT, "Pantalla completa (F)").clicked() {
                                action = DetailAction::Fullscreen;
                            }
                            if icon_button(ui, ic::CAMERA, TEXT, "Guardar este fotograma como imagen y copiarlo (C)").clicked() {
                                action = DetailAction::Still;
                            }
                            // Volumen general: solo para escuchar, no cambia la copia exportada.
                            let mut volume = self.volume * 100.0;
                            if ui.available_width() > 190.0 {
                                ui.spacing_mut().slider_width = 70.0;
                                if ui.add(egui::Slider::new(&mut volume, 0.0..=100.0).show_value(false)).on_hover_text(format!("Volumen al escuchar: {volume:.0} % (no cambia el clip)")).changed() {
                                    action = DetailAction::Volume(volume / 100.0);
                                }
                            }
                            if icon_button(ui, if self.volume > 0.0 { ic::VOLUME } else { ic::MUTE }, TEXT, "Silenciar la reproducción (no cambia el clip)").clicked() {
                                action = DetailAction::Volume(if self.volume > 0.0 { 0.0 } else { self.volume_before_mute });
                            }
                            icon_button(ui, ic::HELP, MUTED, "Ctrl+C: copiar para Discord\nEspacio: reproducir\n← / →: 5 s\n, / .: un fotograma\nI / O: recortar\nM: silenciar todo\nF: pantalla completa\nC: capturar imagen\nRe Pág / Av Pág: otro clip\nEsc: volver");
                            if let Some(e) = &l.output.error {
                                ui.label(RichText::new(format!("sin audio: {e}")).color(DANGER).small());
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ruler(ui, l.duration_us, l.shared.position_us(), &mut seek_to, &mut self.export.trim);
                    // Con la ventana baja las pistas ceden altura al vídeo (como mucho un cuarto de la ventana).
                    let visible = ((l.names.len().min(4) as f32) * (LANE_H + 5.0)).min(ctx.screen_rect().height() * 0.25);
                    egui::ScrollArea::vertical().min_scrolled_height(visible).max_height(visible).show(ui, |ui| {
                        for i in 0..l.names.len() {
                            lane(ui, l, i, &mut seek_to);
                            ui.add_space(5.0);
                        }
                    });
                });

            // En ventanas estrechas el panel cede espacio al vídeo (entre 220 y 280 px).
            let side_w = (ctx.screen_rect().width() * 0.22).clamp(220.0, 280.0);
            egui::SidePanel::right("details")
                .exact_width(side_w)
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 0, right: 18, top: 10, bottom: 14 }))
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        let compact = |ui: &mut egui::Ui, body: &mut dyn FnMut(&mut egui::Ui)| {
                            egui::Frame::new().fill(CARD).stroke(Stroke::new(1.0_f32, BORDER)).corner_radius(14.0).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                body(ui);
                            });
                            ui.add_space(8.0);
                        };
                        // Solo los clips guardados por voz tienen la ventana del disparo.
                        let by_voice = clipmachine_voice::custom::trigger_sidecar(&path).exists();
                        if by_voice || self.retrain.is_some() || self.fp_message.is_some() || self.fp_ask_delete {
                            compact(ui, &mut |ui| {
                                let w = ui.available_width();
                                ui.horizontal(|ui| {
                                    ui.label(icon(ic::MIC, 15.0, ACCENT));
                                    ui.label(bold("Guardado por voz", 14.5));
                                });
                                if by_voice {
                                    ui.label(RichText::new("¿Dijiste tu frase? Tu respuesta le enseña.").size(12.5).color(MUTED));
                                    ui.add_space(4.0);
                                    if action_button(ui, ic::CHECK, "Fue correcto", w, Kind::Normal).clicked() {
                                        action = DetailAction::Correct;
                                    }
                                    if action_button(ui, ic::CLOSE, "Falso positivo", w, Kind::Normal).clicked() {
                                        action = DetailAction::FalsePositive;
                                    }
                                }
                                if self.retrain.is_some() {
                                    ui.label(RichText::new("Reentrenando tu frase…").size(12.5).color(MUTED));
                                }
                                if let Some((m, is_error)) = &self.fp_message {
                                    ui.label(RichText::new(m).size(12.5).color(if *is_error { DANGER } else { GOOD }));
                                }
                                if self.fp_ask_delete {
                                    ui.label("¿Quieres borrar el clip?");
                                    ui.horizontal(|ui| {
                                        if action_button(ui, "", "Sí, borrar", (w - 8.0) / 2.0, Kind::Danger).clicked() {
                                            action = DetailAction::DeleteNow;
                                        }
                                        if action_button(ui, "", "No", (w - 8.0) / 2.0, Kind::Normal).clicked() {
                                            self.fp_ask_delete = false;
                                        }
                                    });
                                }
                            });
                        }
                        compact(ui, &mut |ui| {
                            detail_label(ui, "NOMBRE");
                            let field = ui.add(egui::TextEdit::singleline(&mut self.rename_buf).desired_width(f32::INFINITY).margin(egui::vec2(10.0, 8.0)));
                            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if self.rename_buf.trim() != stem && !self.rename_buf.trim().is_empty() {
                                let clicked = action_button(ui, ic::SAVE, "Renombrar", ui.available_width(), Kind::Normal).clicked();
                                if clicked || enter {
                                    action = DetailAction::Rename;
                                }
                            }
                            if let Some(e) = &self.error {
                                ui.colored_label(DANGER, e);
                            }
                            ui.add_space(6.0);
                            detail_row(ui, "JUEGO", covers::display_name(&game));
                            if let Some(t) = meta.as_ref().and_then(|m| m.modified().ok()) {
                                detail_row(ui, "FECHA", &library::date_text(t));
                            }
                            if let Some(m) = &meta {
                                detail_row(ui, "TAMAÑO", &library::size_text(m.len()));
                            }
                            detail_row(ui, "RESOLUCIÓN", &format!("{}×{}", l.clip.width, l.clip.height));
                            detail_row(ui, "PISTAS DE AUDIO", &if l.names.is_empty() { "Ninguna".to_string() } else { l.names.join(", ") });
                        });
                    });
                });
        }

        let mut toggle_play = false;
        let frame = if fullscreen { egui::Frame::new().fill(Color32::BLACK) } else { egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 18, right: 14, top: 10, bottom: 14 }) };
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            ui.set_opacity(fade);
            let area = ui.available_rect_before_wrap();
            if let Some(t) = &l.texture {
                let ratio = l.clip.width as f32 / l.clip.height.max(1) as f32;
                let size = if area.width() / ratio > area.height() { egui::vec2(area.height() * ratio, area.height()) } else { egui::vec2(area.width(), area.width() / ratio) };
                let video = egui::Rect::from_center_size(area.center(), size);
                theme::paint_texture(ui.painter(), t, video, if fullscreen { 0.0 } else { 14.0 }, theme::FULL_UV);
                let resp = ui.interact(video, ui.id().with("video"), egui::Sense::click());
                toggle_play = resp.clicked();
                if resp.double_clicked() {
                    action = DetailAction::Fullscreen;
                }
                if !l.playing {
                    ui.painter().circle_filled(video.center(), 34.0, Color32::from_black_alpha(130));
                    theme::paint_icon(ui.painter(), video.center() + egui::vec2(2.0, 0.0), ic::PLAY, 28.0, Color32::WHITE);
                }
            } else {
                ui.painter().text(area.center(), egui::Align2::CENTER_CENTER, "Cargando vídeo…", egui::FontId::proportional(14.0), MUTED);
            }
            if fullscreen {
                // Barra de progreso: aparece al mover el ratón y se esconde sola.
                let moved = ui.input(|i| i.pointer.time_since_last_movement()) < 2.0;
                let show = anim(ctx, "barra-completa", moved || !l.playing, 0.25);
                ctx.set_cursor_icon(if moved || !l.playing { egui::CursorIcon::Default } else { egui::CursorIcon::None });
                if show > 0.0 {
                    let line = egui::Rect::from_min_max(egui::pos2(area.min.x + 40.0, area.max.y - 44.0), egui::pos2(area.max.x - 40.0, area.max.y - 38.0));
                    let done = (l.shared.position_us() as f32 / l.duration_us.max(1) as f32).clamp(0.0, 1.0);
                    let p = ui.painter();
                    p.rect_filled(line, 3.0, Color32::from_white_alpha(70).gamma_multiply(show));
                    p.rect_filled(line.with_max_x(line.min.x + line.width() * done), 3.0, ACCENT.gamma_multiply(show));
                    let text = format!("{} / {}   ·   Esc para salir", time_text(l.shared.position_us()), time_text(l.duration_us));
                    p.text(line.left_top() - egui::vec2(0.0, 8.0), egui::Align2::LEFT_BOTTOM, text, theme::bold_font(15.0), Color32::WHITE.gamma_multiply(show));
                    let r = ui.interact(line.expand2(egui::vec2(0.0, 12.0)), ui.id().with("progreso"), egui::Sense::click_and_drag());
                    if let Some(at) = r.interact_pointer_pos().filter(|_| r.clicked() || r.dragged()) {
                        let f = ((at.x - line.min.x) / line.width()).clamp(0.0, 1.0);
                        seek_to = Some((f64::from(f) * l.duration_us as f64) as u64);
                    }
                }
            }
        });
        if let Some(t) = seek_to {
            l.seek(t);
        }
        if toggle_play {
            let p = !l.playing;
            l.set_playing(p);
        }
        if ctx.memory(|m| m.focused().is_none()) && self.pending_delete.is_empty() && !self.export_open {
            // Ctrl+C llega como evento de copiar, no como tecla.
            if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
                action = DetailAction::Discord;
            }
            let key = |k| ctx.input(|i| i.key_pressed(k));
            if key(egui::Key::F) {
                action = DetailAction::Fullscreen;
            } else if key(egui::Key::C) {
                action = DetailAction::Still;
            } else if key(egui::Key::PageDown) && next.is_some() {
                action = DetailAction::Go(next);
            } else if key(egui::Key::PageUp) && previous.is_some() {
                action = DetailAction::Go(previous);
            } else if key(egui::Key::Delete) {
                action = DetailAction::Delete;
            }
        }

        match action {
            DetailAction::None | DetailAction::Go(None) => {}
            DetailAction::Back => self.back(),
            DetailAction::Go(Some(p)) => self.open(&p, ctx),
            DetailAction::Fullscreen => self.set_fullscreen(ctx, !fullscreen),
            DetailAction::Still => self.capture_still(ctx),
            DetailAction::Delete => self.pending_delete = vec![path],
            DetailAction::DeleteNow => self.delete_current(),
            DetailAction::Reveal => library_ui::reveal(&path),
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
            DetailAction::Discord => self.share_to_discord(&path, ctx),
            DetailAction::Volume(v) => {
                if v == 0.0 && self.volume > 0.0 {
                    self.volume_before_mute = self.volume;
                }
                self.set_volume(v);
            }
            DetailAction::Rename => self.rename_current(ctx),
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
        let mut close = false;
        let finished = self.export.result.lock().ok().and_then(|r| r.clone());
        if finished.is_some() {
            self.export.running = false;
        }
        // La copia que se acaba de exportar no es un clip «nuevo».
        if let Some(Ok(p)) = &finished {
            self.lib.mark_seen(p);
        }
        let modal = egui::Modal::new("exportar".into()).frame(library_ui::dialog_frame()).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(bold("Exportar copia", 19.0).color(Color32::WHITE));
            ui.label(RichText::new("Un clip nuevo con el recorte, los volúmenes, los silencios y los solos de ahora. El original no se toca y el vídeo no pierde calidad.").color(MUTED));
            ui.add_space(8.0);
            if let (Some(l), Some((start, end))) = (&self.loaded, self.export.trim) {
                let (_, origin) = export::cut_range(&l.clip.video, (start * 1e6) as u64, (end * 1e6) as u64);
                let real = origin as f32 / 1e6;
                ui.label(bold(format!("Recorte: de {real:.1} s a {end:.1} s ({:.1} s)", end - real), 14.0).color(STAR));
                ui.label(RichText::new("El inicio retrocede al segundo completo anterior para no recodificar.").color(MUTED).small());
            } else {
                ui.label(RichText::new("Se exporta entero. Para recortar, arrastra los topes amarillos de la línea de tiempo.").color(MUTED).small());
            }
            ui.add_space(12.0);
            match &finished {
                Some(Ok(p)) => {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.label(bold(format!("Exportado: {name}"), 14.0).color(GOOD));
                    ui.add_space(6.0);
                }
                Some(Err(e)) => {
                    ui.colored_label(DANGER, e);
                    ui.add_space(6.0);
                }
                None => {}
            }
            if self.export.running {
                ui.add(egui::ProgressBar::new(self.export.progress.load(Relaxed) as f32 / 100.0).show_percentage());
                ctx.request_repaint();
                return;
            }
            ui.horizontal(|ui| {
                if let Some(Ok(p)) = &finished {
                    if action_button(ui, ic::FOLDER, "Mostrar en la carpeta", 230.0, Kind::Primary).clicked() {
                        library_ui::reveal(p);
                        close = true;
                    }
                } else if action_button(ui, ic::EXPORT, "Elegir dónde y exportar", 230.0, Kind::Primary).clicked() {
                    if let Ok(mut r) = self.export.result.lock() {
                        *r = None;
                    }
                    self.start_export();
                }
                if action_button(ui, "", "Cerrar", 100.0, Kind::Normal).clicked() {
                    close = true;
                }
            });
        });
        if (close || modal.should_close()) && !self.export.running {
            self.export_open = false;
            if let Ok(mut r) = self.export.result.lock() {
                *r = None;
            }
        }
    }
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
        self.covers.poll(ctx);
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
                let frame = l.duration_us / l.clip.video.len().max(1) as u64;
                for (key, forward) in [(egui::Key::Period, true), (egui::Key::Comma, false)] {
                    if ctx.input(|i| i.key_pressed(key)) {
                        l.set_playing(false);
                        let at = l.shared.position_us();
                        l.seek(if forward { at + frame } else { at.saturating_sub(frame) });
                    }
                }
                if ctx.input(|i| i.key_pressed(egui::Key::M)) {
                    let all = l.mute.iter().all(|m| *m);
                    l.mute.fill(!all);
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
        let dialog = self.export_open || !self.pending_delete.is_empty();
        if self.page == Page::Detail && !typing && !dialog && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.fullscreen {
                self.set_fullscreen(ctx, false);
            } else {
                self.back();
            }
        }
        // El resultado de «Para Discord» se cuenta en un aviso.
        let finished = self.discord.lock().ok().and_then(|mut st| match std::mem::replace(&mut *st, DiscordState::Idle) {
            DiscordState::Done(m) => Some((m, false)),
            DiscordState::Failed(m) => Some((m, true)),
            other => {
                *st = other;
                None
            }
        });
        if let Some((m, error)) = finished {
            self.toast(&m, error);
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

        // Los ajustes del clip se guardan al soltar el ratón, no en cada paso de un deslizador.
        if !ctx.input(|i| i.pointer.any_down()) {
            self.remember_edit();
        }
        self.poll_retrain(ctx);
        if !self.fullscreen {
            self.sidebar(ctx);
            self.update_banner(ctx);
        }
        match self.page {
            Page::Detail => self.detail_page(ctx),
            Page::Voice => {
                let fade = self.fade;
                self.voice_page().show(ctx, fade);
            }
            Page::Look => {
                let changed = self.look.get_or_insert_with(|| look_ui::LookPage::new(ctx)).show(ctx, self.fade);
                if let Some(look) = changed {
                    self.logo = logo_texture(ctx, &look);
                    self.peek = theme::peek_texture(ctx, &look);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(Arc::new(window_icon(&look)))));
                }
            }
            _ => self.library_page(ctx),
        }
        self.poll_still(ctx);
        self.export_window(ctx);
        self.delete_dialog(ctx);
        self.move_dialog(ctx);
        self.show_toast(ctx);
    }
}

/// Argumento con el que los ajustes abren el hub en la página «Tu voz».
const VOICE_ARG: &str = "--voz";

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
    let voice = args.iter().any(|a| a == VOICE_ARG);
    let request = if voice { Some(PathBuf::from(VOICE_ARG)) } else { arg.clone() };
    if hand_over_to_running_hub(&dir, request.as_deref()) {
        return Ok(());
    }
    let look = poro_look::Look::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Poro — Clips")
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([980.0, 600.0])
            .with_drag_and_drop(true)
            .with_icon(window_icon(&look)),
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
            let layout = library_ui::View::load(&dir);
            let volume = std::fs::read_to_string(dir.join("volumen.txt")).ok().and_then(|t| t.trim().parse::<f32>().ok()).map_or(1.0, |v| v.clamp(0.0, 1.0));
            let mut app = App {
                volume,
                volume_before_mute: if volume > 0.0 { volume } else { 1.0 },
                pending_move: None,
                hovered_clip: None,
                covers: {
                    let ctx = cc.egui_ctx.clone();
                    covers::Covers::new(&dir, move || ctx.request_repaint())
                },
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
                rename_buf: String::new(),
                last_scan: std::time::Instant::now(),
                last_status: std::time::Instant::now(),
                status: Status {
                    tray_running: false,
                    clip_seconds: 30,
                    disk_free: None,
                    hotkey: "F9".into(),
                    voice: None,
                    doubts: 0,
                },
                settings_child: None,
                logo: logo_texture(&cc.egui_ctx, &look),
                update: update_state,
                voice: None,
                look: None,
                peek: theme::peek_texture(&cc.egui_ctx, &look),
                hero: theme::hero_texture(&cc.egui_ctx),
                layout,
                selection: std::collections::HashSet::new(),
                pending_delete: Vec::new(),
                toast: None,
                fullscreen: false,
                still: None,
                discord: Arc::new(Mutex::new(DiscordState::Idle)),
                fp_message: None,
                fp_ask_delete: false,
                retrain: None,
                view: (Page::Library, None),
                view_since: std::time::Instant::now(),
                fade: 1.0,
            };
            app.refresh_status();
            if voice {
                app.go_to(Page::Voice);
            }
            if let Some(p) = arg.filter(|p| p.exists()) {
                app.open(&p, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}
