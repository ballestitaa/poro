//! Ventana «Entrenar frase de voz»: una biblioteca de frases, cada una con sus 8 tomas, que se
//! pueden escuchar y regrabar una a una. Solo una frase está activa a la vez: al activarla se
//! copia su modelo a `custom_wakeword.bin` junto a `config.toml`, y la bandeja (que vigila ese
//! archivo) reinicia sola el hilo de voz.
//!
//! Disposición en disco, dentro de la carpeta de `config.toml`:
//! `voice_phrases\<nombre>\take1.wav … take8.wav` (16 kHz, mono, 16 bits), `model.bin` (modelo
//! entrenado con esas tomas) y `voice_phrases\active.txt` con el nombre de la frase activa.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, RichText};

use clipmachine_core::TrackKind;
use clipmachine_voice::custom::{self, Report};
use clipmachine_voice::Paths;

use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT, SND_PURGE};

use crate::theme::{action_button, ic, Kind, DANGER, GOOD, MUTED};

const TAKES: usize = 8;
const RATE: usize = 16_000;
/// Silencio previo que se conserva de cada toma: llena los búferes del espectrograma.
const PREROLL: usize = RATE;
/// Lo que dura lo que se dice después de pulsar.
const SPEAK: usize = 2 * RATE;

/// Audio del micro ya convertido a mono, 16 kHz y escala i16, compartido con el callback de cpal.
struct Shared {
    pcm: Mutex<Vec<f32>>,
    recording: AtomicBool,
    level: AtomicU32,
}

/// Micrófono abierto mientras la ventana está visible.
struct Mic {
    _stream: cpal::Stream,
    shared: Arc<Shared>,
}

/// Convierte el audio entrante (cualquier formato, canales y frecuencia) a mono a 16 kHz
/// promediando las muestras de cada intervalo de salida.
fn callback<T: Copy + 'static>(
    shared: Arc<Shared>,
    channels: usize,
    rate: u32,
    to_i16_scale: fn(T) -> f32,
) -> impl FnMut(&[T], &cpal::InputCallbackInfo) + Send + 'static {
    let ratio = rate as f32 / RATE as f32;
    let (mut acc, mut n, mut phase) = (0.0f32, 0.0f32, 0.0f32);
    move |data, _| {
        let mut out = Vec::with_capacity(data.len() / channels / 2);
        for frame in data.chunks_exact(channels) {
            acc += frame.iter().map(|&s| to_i16_scale(s)).sum::<f32>() / channels as f32;
            n += 1.0;
            phase += 1.0;
            if phase >= ratio {
                out.push(acc / n);
                (acc, n, phase) = (0.0, 0.0, phase - ratio);
            }
        }
        if out.is_empty() {
            return;
        }
        let rms = (out.iter().map(|v| v * v).sum::<f32>() / out.len() as f32).sqrt();
        shared.level.store(rms.to_bits(), Relaxed);
        let Ok(mut pcm) = shared.pcm.lock() else { return };
        pcm.extend(out);
        // Fuera de una toma solo se guarda el último segundo, para el silencio previo.
        if !shared.recording.load(Relaxed) {
            let excess = pcm.len().saturating_sub(PREROLL);
            pcm.drain(..excess);
        }
    }
}

impl Mic {
    fn open(device_name: Option<&str>) -> Result<Self, String> {
        let host = cpal::default_host();
        let named = device_name.and_then(|name| {
            host.input_devices().ok()?.find(|d| d.name().is_ok_and(|n| n.contains(name) || name.contains(&n)))
        });
        let device = named.or_else(|| host.default_input_device()).ok_or("no hay micrófono")?;
        let supported = device.default_input_config().map_err(|e| e.to_string())?;
        let (channels, rate) = (usize::from(supported.channels()), supported.sample_rate().0);
        let config: cpal::StreamConfig = supported.config();
        let shared = Arc::new(Shared { pcm: Mutex::new(Vec::new()), recording: AtomicBool::new(false), level: AtomicU32::new(0) });
        let err = |e| tracing::warn!("micrófono: {e}");
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(&config, callback::<f32>(shared.clone(), channels, rate, |s| s * 32768.0), err, None),
            cpal::SampleFormat::I16 => device.build_input_stream(&config, callback::<i16>(shared.clone(), channels, rate, f32::from), err, None),
            cpal::SampleFormat::U16 => device.build_input_stream(&config, callback::<u16>(shared.clone(), channels, rate, |s| f32::from(s) - 32768.0), err, None),
            other => return Err(format!("formato de micrófono no admitido: {other:?}")),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { _stream: stream, shared })
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.shared.level.load(Relaxed))
    }
}

const PHRASES_DIR: &str = "voice_phrases";

fn phrases_root(data_dir: &Path) -> PathBuf {
    data_dir.join(PHRASES_DIR)
}

fn take_path(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("take{}.wav", index + 1))
}

/// Nombre de la frase activa, si se usa una personalizada.
pub fn active_phrase(data_dir: &Path) -> Option<String> {
    if !data_dir.join("custom_wakeword.bin").exists() {
        return None;
    }
    let name = std::fs::read_to_string(phrases_root(data_dir).join("active.txt")).ok()?;
    Some(name.trim().to_string()).filter(|n| !n.is_empty())
}

/// Nombres de las frases guardadas, ordenados.
fn list_phrases(data_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(phrases_root(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// Nombre válido como carpeta de Windows.
fn clean_name(raw: &str) -> String {
    let name: String = raw.trim().chars().map(|c| if r#"\/:*?"<>|"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    name.trim_matches('.').chars().take(40).collect()
}

fn write_wav(path: &Path, pcm: &[f32]) -> Result<(), String> {
    let data_len = (pcm.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + pcm.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&(RATE as u32).to_le_bytes());
    bytes.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for v in pcm {
        bytes.extend_from_slice(&(v.clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Lee una toma guardada por `write_wav` (cabecera de 44 bytes).
fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let data = bytes.get(44..).ok_or_else(|| format!("{} está vacío", path.display()))?;
    Ok(data.as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b))).collect())
}

fn play(path: &Path) {
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
    }
}

fn stop_playing() {
    unsafe {
        let _ = PlaySoundW(PCWSTR::null(), None, SND_PURGE);
    }
}

/// Copia el modelo de la frase a `custom_wakeword.bin` y la marca como activa.
fn activate(data_dir: &Path, name: &str) -> Result<(), String> {
    let root = phrases_root(data_dir);
    let target = data_dir.join("custom_wakeword.bin");
    let tmp = data_dir.join("custom_wakeword.tmp");
    std::fs::copy(root.join(name).join("model.bin"), &tmp)
        .and_then(|_| std::fs::rename(&tmp, &target))
        .map_err(|e| format!("no se pudo activar «{name}»: {e}"))?;
    std::fs::write(root.join("active.txt"), name).map_err(|e| e.to_string())
}

fn deactivate(paths: &Paths) -> Result<(), String> {
    let _ = std::fs::remove_file(phrases_root(&paths.data_dir).join("active.txt"));
    custom::remove_custom(paths)
}

/// Reentrena en segundo plano la frase activa con lo aprendido en el uso real: clips marcados
/// como correctos o falsos positivos y dudas ya revisadas. `None` si no hay frase personalizada
/// activa (con «poro clipea eso» por defecto no hay nada que reentrenar).
pub fn start_retrain(paths: &Paths) -> Option<mpsc::Receiver<Result<custom::Retrained, String>>> {
    let name = active_phrase(&paths.data_dir)?;
    let paths = paths.clone();
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("voice-retrain".into()).spawn(move || {
        let dir = phrases_root(&paths.data_dir).join(&name);
        let takes: Result<Vec<Vec<f32>>, String> = (0..TAKES).map(|i| read_wav(&take_path(&dir, i))).collect();
        let _ = tx.send(takes.and_then(|t| custom::retrain_phrase(&paths, &name, &t)));
    });
    Some(rx)
}

/// Texto para el usuario (y si es un error) con el resultado de [`start_retrain`].
pub fn retrain_message(result: Result<custom::Retrained, String>) -> (String, bool) {
    match result {
        Err(e) => (format!("No se pudo reentrenar: {e}"), true),
        Ok(r) if !r.applied => (
            format!(
                "No he cambiado tu frase: el modelo nuevo solo reconocía {} de tus {} tomas. Se queda el anterior; regraba las tomas que suenen distinto.",
                r.report.takes_detected, r.report.takes
            ),
            true,
        ),
        Ok(r) => {
            let mut text = "Aprendido: tu frase se ha reentrenado y la bandeja la recargará en unos segundos.".to_string();
            if r.doubts_yes + r.doubts_no > 0 {
                text.push_str(&format!(" Se han usado {} dudas confirmadas y {} descartadas como frase.", r.doubts_yes, r.doubts_no));
            }
            (text, false)
        }
    }
}

/// Qué se está haciendo con el micrófono dentro del editor.
enum Rec {
    Idle,
    Recording(usize),
    Training(mpsc::Receiver<Result<Report, String>>),
    /// Grabando una práctica de la frase activa.
    Practicing,
}

/// Frase en edición: su nombre y su carpeta (que no existe hasta la primera toma).
struct Editor {
    name: String,
    existed: bool,
}

enum Screen {
    Home,
    Editor(Editor),
    /// Práctica de una frase (la activa): grabaciones correctas de más, cuando apetezca.
    Practice(String),
}

/// Lo que el usuario pidió en este fotograma; se aplica fuera del dibujo de la ventana.
enum Act {
    Activate(String),
    Edit(String),
    AskDelete(String),
    Delete(String),
    New,
    UseDefault,
    Back,
    Record(usize),
    Play(usize),
    Save,
    PlayDoubt(usize),
    LabelDoubt(usize, bool),
    DiscardDoubt(usize),
    Retrain,
    Practice(String),
    RecordPractice,
    PlayPractice(PathBuf),
    DeletePractice(PathBuf),
}

pub struct Modal {
    paths: Paths,
    device: Option<String>,
    mic: Option<Result<Mic, String>>,
    screen: Screen,
    rec: Rec,
    phrases: Vec<String>,
    confirm_delete: Option<String>,
    /// Aviso o error para el usuario (toma sin voz, fallo al entrenar…).
    message: Option<(String, bool)>,
    /// Dudas guardadas por el detector (de la más reciente a la más antigua).
    doubts: Vec<custom::Doubt>,
    /// Reentrenamiento en marcha con lo aprendido en el uso real.
    retrain: Option<mpsc::Receiver<Result<custom::Retrained, String>>>,
    /// Puntuación que el modelo daba a cada práctica al grabarla (solo mientras dura la ventana).
    scores: HashMap<PathBuf, f32>,
    scoring: Option<mpsc::Receiver<(PathBuf, Result<f32, String>)>>,
}

impl Modal {
    pub fn new(config: Option<&clipmachine_core::Config>) -> Self {
        let device = config.and_then(|c| c.tracks.iter().find(|t| t.kind == TrackKind::Microphone)).and_then(|t| t.device.clone());
        let paths = Paths::beside_exe();
        let phrases = list_phrases(&paths.data_dir);
        let doubts = custom::list_doubts(&paths);
        Self { paths, device, mic: None, screen: Screen::Home, rec: Rec::Idle, phrases, confirm_delete: None, message: None, doubts, retrain: None, scores: HashMap::new(), scoring: None }
    }

    fn dir(&self, name: &str) -> PathBuf {
        phrases_root(&self.paths.data_dir).join(name)
    }

    fn go_home(&mut self) {
        stop_playing();
        self.mic = None;
        self.screen = Screen::Home;
        self.rec = Rec::Idle;
        if let Some(Ok(mic)) = &self.mic {
            mic.shared.recording.store(false, Relaxed);
        }
        self.phrases = list_phrases(&self.paths.data_dir);
    }

    fn open_editor(&mut self, name: String, existed: bool) {
        self.message = None;
        self.mic = Some(Mic::open(self.device.as_deref()));
        self.screen = Screen::Editor(Editor { name, existed });
    }

    fn start_take(&mut self, index: usize) {
        stop_playing();
        let Screen::Editor(editor) = &self.screen else { return };
        let name = clean_name(&editor.name);
        if name.is_empty() {
            self.message = Some(("Ponle un nombre a la frase.".into(), true));
            return;
        }
        if !editor.existed && self.phrases.contains(&name) {
            self.message = Some((format!("Ya hay una frase llamada «{name}»."), true));
            return;
        }
        if let Err(e) = std::fs::create_dir_all(self.dir(&name)) {
            self.message = Some((format!("No se pudo crear la carpeta de la frase: {e}"), true));
            return;
        }
        let Some(Ok(mic)) = &self.mic else { return };
        if let Ok(mut pcm) = mic.shared.pcm.lock() {
            // Se queda el último segundo de silencio como arranque de la toma.
            let excess = pcm.len().saturating_sub(PREROLL);
            pcm.drain(..excess);
        }
        mic.shared.recording.store(true, Relaxed);
        self.message = None;
        self.rec = Rec::Recording(index);
    }

    /// Cierra la toma en curso cuando ya hay audio suficiente y la guarda en su archivo.
    fn poll_take(&mut self) {
        let (Rec::Recording(index), Some(Ok(mic)), Screen::Editor(editor)) = (&self.rec, &self.mic, &self.screen) else { return };
        // Mientras se graba, la bandeja no debe guardar clips por voz con lo que se diga.
        custom::mark_training(&self.paths);
        let mut take = {
            let Ok(pcm) = mic.shared.pcm.lock() else { return };
            if pcm.len() < PREROLL + SPEAK {
                return;
            }
            pcm.clone()
        };
        mic.shared.recording.store(false, Relaxed);
        take.truncate(PREROLL + SPEAK);
        let (index, path) = (*index, take_path(&self.dir(&clean_name(&editor.name)), *index));
        self.rec = Rec::Idle;
        if !custom::has_voice(&take) {
            self.message = Some(("No te he oído. Acércate al micrófono y repite la toma.".into(), true));
        } else if let Err(e) = write_wav(&path, &take) {
            self.message = Some((e, true));
        } else {
            self.message = Some((format!("Toma {} guardada. Escúchala para comprobarla.", index + 1), false));
        }
    }

    fn start_practice_take(&mut self) {
        stop_playing();
        let Some(Ok(mic)) = &self.mic else { return };
        if let Ok(mut pcm) = mic.shared.pcm.lock() {
            let excess = pcm.len().saturating_sub(PREROLL);
            pcm.drain(..excess);
        }
        mic.shared.recording.store(true, Relaxed);
        self.message = None;
        self.rec = Rec::Practicing;
    }

    /// Cierra la práctica en curso, la guarda y pide su puntuación con el modelo actual.
    fn poll_practice(&mut self) {
        let (Rec::Practicing, Some(Ok(mic)), Screen::Practice(name)) = (&self.rec, &self.mic, &self.screen) else { return };
        custom::mark_training(&self.paths);
        let mut take = {
            let Ok(pcm) = mic.shared.pcm.lock() else { return };
            if pcm.len() < PREROLL + SPEAK {
                return;
            }
            pcm.clone()
        };
        mic.shared.recording.store(false, Relaxed);
        take.truncate(PREROLL + SPEAK);
        let dir = self.dir(name);
        self.rec = Rec::Idle;
        if !custom::has_voice(&take) {
            self.message = Some(("No te he oído. Acércate al micrófono y repítelo.".into(), true));
            return;
        }
        match custom::save_practice(&dir, &take) {
            Ok(file) => {
                let paths = self.paths.clone();
                let (tx, rx) = mpsc::channel();
                let _ = std::thread::Builder::new().name("voice-score".into()).spawn(move || {
                    let score = custom::score(&paths, &dir.join("model.bin"), &take);
                    let _ = tx.send((file, score));
                });
                self.scoring = Some(rx);
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    fn poll_score(&mut self) {
        let Some(rx) = &self.scoring else { return };
        match rx.try_recv() {
            Ok((file, Ok(score))) => {
                self.scores.insert(file, score);
                self.scoring = None;
            }
            Ok((_, Err(e))) => {
                self.message = Some((format!("Guardada, pero no se pudo puntuar: {e}"), true));
                self.scoring = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.scoring = None,
        }
    }

    fn save(&mut self) {
        let Screen::Editor(editor) = &self.screen else { return };
        let name = clean_name(&editor.name);
        let dir = self.dir(&name);
        let takes: Result<Vec<Vec<f32>>, String> = (0..TAKES).map(|i| read_wav(&take_path(&dir, i))).collect();
        let takes = match takes {
            Ok(t) => t,
            Err(e) => {
                self.message = Some((e, true));
                return;
            }
        };
        let (paths, out) = (self.paths.clone(), dir.join("model.bin"));
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("voice-train".into()).spawn(move || {
            let _ = tx.send(custom::train_with_extra(&paths, &takes, Some(&dir), &out));
        });
        self.message = None;
        self.rec = Rec::Training(rx);
    }

    fn poll_training(&mut self) {
        let Rec::Training(rx) = &self.rec else { return };
        let Screen::Editor(editor) = &self.screen else { return };
        let name = clean_name(&editor.name);
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("el entrenamiento se interrumpió".into()),
        };
        self.rec = Rec::Idle;
        match result.and_then(|report| activate(&self.paths.data_dir, &name).map(|()| report)) {
            Ok(report) => {
                let mut text = format!("Listo: «{name}» está activa. La bandeja la recargará en unos segundos.");
                if report.positive_mean < 0.8 {
                    text.push_str(" Las tomas se parecen poco entre sí; puede fallar. Regraba las que suenen distinto.");
                }
                self.go_home();
                self.message = Some((text, report.positive_mean < 0.8));
            }
            Err(e) => self.message = Some((format!("No se pudo entrenar: {e}"), true)),
        }
    }

    fn poll_retrain(&mut self) {
        let Some(rx) = &self.retrain else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("el reentrenamiento se interrumpió".into()),
        };
        self.retrain = None;
        self.doubts = custom::list_doubts(&self.paths);
        self.message = Some(retrain_message(result));
    }

    fn apply(&mut self, act: Act) {
        match act {
            Act::PlayDoubt(i) => {
                if let Some(d) = self.doubts.get(i) {
                    play(&d.path);
                }
            }
            Act::LabelDoubt(i, said) => {
                if let Some(d) = self.doubts.get(i) {
                    if let Err(e) = custom::label_doubt(d, said) {
                        self.message = Some((e, true));
                    }
                }
                self.doubts = custom::list_doubts(&self.paths);
            }
            Act::DiscardDoubt(i) => {
                if let Some(d) = self.doubts.get(i) {
                    custom::discard_doubt(d);
                }
                self.doubts = custom::list_doubts(&self.paths);
            }
            Act::Practice(name) => {
                self.message = None;
                self.mic = Some(Mic::open(self.device.as_deref()));
                self.screen = Screen::Practice(name);
            }
            Act::RecordPractice => self.start_practice_take(),
            Act::PlayPractice(file) => play(&file),
            Act::DeletePractice(file) => {
                stop_playing();
                if let Err(e) = std::fs::remove_file(&file) {
                    self.message = Some((format!("No se pudo borrar: {e}"), true));
                }
                self.scores.remove(&file);
            }
            Act::Retrain => {
                stop_playing();
                self.message = None;
                self.retrain = start_retrain(&self.paths);
                if self.retrain.is_none() {
                    self.message = Some(("No hay una frase personalizada activa que reentrenar.".into(), true));
                }
            }
            Act::Activate(name) => {
                self.message = Some(match activate(&self.paths.data_dir, &name) {
                    Ok(()) => (format!("«{name}» activada. La bandeja la recargará en unos segundos."), false),
                    Err(e) => (e, true),
                });
            }
            Act::Edit(name) => self.open_editor(name, true),
            Act::AskDelete(name) => self.confirm_delete = Some(name),
            Act::Delete(name) => {
                self.confirm_delete = None;
                if active_phrase(&self.paths.data_dir).as_deref() == Some(name.as_str()) {
                    let _ = deactivate(&self.paths);
                }
                self.message = Some(match std::fs::remove_dir_all(self.dir(&name)) {
                    Ok(()) => (format!("«{name}» borrada."), false),
                    Err(e) => (format!("No se pudo borrar «{name}»: {e}"), true),
                });
                self.phrases = list_phrases(&self.paths.data_dir);
            }
            Act::New => {
                let mut n = 1;
                while self.phrases.contains(&format!("Frase {n}")) {
                    n += 1;
                }
                self.open_editor(format!("Frase {n}"), false);
            }
            Act::UseDefault => {
                self.message = Some(match deactivate(&self.paths) {
                    Ok(()) => ("Vuelves a «poro clipea eso».".into(), false),
                    Err(e) => (format!("No se pudo quitar la frase personalizada: {e}"), true),
                });
            }
            Act::Back => {
                self.message = None;
                self.go_home();
            }
            Act::Record(i) => self.start_take(i),
            Act::Play(i) => {
                if let Screen::Editor(e) = &self.screen {
                    play(&take_path(&self.dir(&clean_name(&e.name)), i));
                }
            }
            Act::Save => self.save(),
        }
    }

    fn home(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let mut act = None;
        let active = active_phrase(&self.paths.data_dir);
        let current = active.as_deref().map_or_else(|| "«poro clipea eso»".to_string(), |n| format!("tu frase «{n}»"));
        ui.label("Crea tus propias frases para guardar un clip: grabas 8 tomas, las escuchas y puedes cambiar las que no te gusten. Solo una frase está activa a la vez.");
        ui.add_space(4.0);
        ui.label(RichText::new(format!("Ahora mismo Poro escucha: {current}.")).color(MUTED).small());
        ui.add_space(10.0);
        if self.phrases.is_empty() {
            ui.label(RichText::new("Todavía no has creado ninguna frase.").color(MUTED));
        }
        for name in &self.phrases {
            let is_active = active.as_deref() == Some(name.as_str());
            let ready = self.dir(name).join("model.bin").exists();
            ui.horizontal(|ui| {
                let label = if is_active { format!("● {name}") } else { name.clone() };
                ui.label(RichText::new(label).strong().color(if is_active { GOOD } else { egui::Color32::WHITE }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.confirm_delete.as_deref() == Some(name.as_str()) {
                        if ui.button("Sí, borrar").clicked() {
                            act = Some(Act::Delete(name.clone()));
                        }
                    } else if ui.button("Borrar").clicked() {
                        act = Some(Act::AskDelete(name.clone()));
                    }
                    if is_active && ui.button("Practicar").on_hover_text("Graba más veces tu frase para que te reconozca mejor").clicked() {
                        act = Some(Act::Practice(name.clone()));
                    }
                    if ui.button("Editar").clicked() {
                        act = Some(Act::Edit(name.clone()));
                    }
                    if !is_active
                        && ui.add_enabled(ready, egui::Button::new("Activar")).on_disabled_hover_text("Faltan tomas: edítala y guárdala").clicked()
                    {
                        act = Some(Act::Activate(name.clone()));
                    }
                });
            });
        }
        if active.is_some() {
            self.doubts_ui(ui, &mut act);
        }
        ui.add_space(10.0);
        if action_button(ui, ic::MIC, "Nueva frase", 200.0, Kind::Primary).clicked() {
            act = Some(Act::New);
        }
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        if ui.add_enabled(active.is_some(), egui::Button::new("Volver a «poro clipea eso»")).clicked() {
            act = Some(Act::UseDefault);
        }
        act
    }

    /// Lista de dudas guardadas: se escuchan y se responde si dijiste la frase o no.
    fn doubts_ui(&self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        ui.label(RichText::new("Dudas del detector").strong());
        ui.label(
            RichText::new("Momentos en que Poro dudó sin guardar clip. Escúchalos y di si dijiste tu frase: así aprende de tu voz en partida.")
                .color(MUTED)
                .small(),
        );
        let busy = self.retrain.is_some() || !matches!(self.rec, Rec::Idle);
        let reviewed = self.doubts.iter().filter(|d| d.said.is_some()).count();
        if self.doubts.is_empty() {
            ui.label(RichText::new("No hay dudas guardadas.").color(MUTED));
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for (i, d) in self.doubts.iter().enumerate() {
            ui.horizontal(|ui| {
                let ago = now.saturating_sub(d.when);
                let when = if ago < 90 {
                    "hace unos segundos".to_string()
                } else if ago < 3600 {
                    format!("hace {} min", ago / 60)
                } else if ago < 86_400 {
                    format!("hace {} h", ago / 3600)
                } else {
                    format!("hace {} días", ago / 86_400)
                };
                ui.label(when);
                match d.said {
                    Some(true) => ui.label(RichText::new("→ sí la dije").color(GOOD)),
                    Some(false) => ui.label(RichText::new("→ no la dije").color(MUTED)),
                    None => ui.label(""),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!busy, egui::Button::new("Descartar")).clicked() {
                        *act = Some(Act::DiscardDoubt(i));
                    }
                    if ui.add_enabled(!busy, egui::Button::new("No la dije")).clicked() {
                        *act = Some(Act::LabelDoubt(i, false));
                    }
                    if ui.add_enabled(!busy, egui::Button::new("Sí la dije")).clicked() {
                        *act = Some(Act::LabelDoubt(i, true));
                    }
                    if ui.button("▶").clicked() {
                        *act = Some(Act::PlayDoubt(i));
                    }
                });
            });
        }
        ui.add_space(6.0);
        if self.retrain.is_some() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new());
                ui.label("Reentrenando…");
            });
        } else if ui
            .add_enabled(!busy, egui::Button::new("Reentrenar con lo aprendido"))
            .on_hover_text("Suma tus respuestas, los clips marcados y tus tomas, y solo cambia la frase si sigue reconociéndote")
            .clicked()
        {
            *act = Some(Act::Retrain);
        }
        if reviewed > 0 {
            ui.label(RichText::new(format!("{reviewed} respuestas listas para usar al reentrenar.")).color(MUTED).small());
        }
    }

    fn practice(&self, ui: &mut egui::Ui, name: &str) -> Option<Act> {
        let mut act = None;
        let files = custom::practice_files(&self.dir(name));
        let busy = !matches!(self.rec, Rec::Idle) || self.retrain.is_some() || self.scoring.is_some();
        ui.label(RichText::new(format!("Practicar «{name}»")).strong());
        ui.label(
            RichText::new("Di tu frase como la dirías jugando: con el juego sonando, rápido, flojo, alto o lejos del micro. Repetirla siempre igual apenas suma.")
                .color(MUTED)
                .small(),
        );
        ui.add_space(8.0);
        if let Some(Err(e)) = &self.mic {
            ui.colored_label(DANGER, format!("No se pudo abrir el micrófono: {e}"));
        }
        if matches!(self.rec, Rec::Practicing) {
            ui.label(RichText::new("● Grabando… di tu frase ahora").color(DANGER).strong());
            let got = self.mic.as_ref().and_then(|m| m.as_ref().ok()).and_then(|m| m.shared.pcm.lock().ok().map(|p| p.len())).unwrap_or(0);
            ui.add(egui::ProgressBar::new((got.saturating_sub(PREROLL) as f32 / SPEAK as f32).min(1.0)).desired_width(340.0));
        } else if self.scoring.is_some() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new());
                ui.label("Puntuando…");
            });
        } else if files.len() < custom::PRACTICE_MAX
            && ui.add_enabled(!busy, egui::Button::new(RichText::new("Pulsa y di tu frase").strong()).min_size(egui::vec2(320.0, 30.0))).clicked()
        {
            act = Some(Act::RecordPractice);
        }
        if let Some(Ok(mic)) = &self.mic {
            ui.add_space(4.0);
            ui.add(egui::ProgressBar::new((mic.level() / 6000.0).sqrt().min(1.0)).desired_width(340.0).text("nivel del micrófono"));
        }
        ui.add_space(8.0);
        ui.separator();
        ui.label(RichText::new(format!("{} de {} grabadas. La puntuación es la que te daba antes de aprenderla (1,00 es perfecto).", files.len(), custom::PRACTICE_MAX)).color(MUTED).small());
        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
            // La más reciente, arriba.
            for (i, file) in files.iter().enumerate().rev() {
                ui.horizontal(|ui| {
                    ui.label(format!("Práctica {}", i + 1));
                    if let Some(score) = self.scores.get(file) {
                        ui.label(RichText::new(format!("{score:.2}").replace('.', ",")).color(if *score >= 0.65 { GOOD } else { DANGER }));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(!busy, egui::Button::new("Borrar")).clicked() {
                            act = Some(Act::DeletePractice(file.clone()));
                        }
                        if ui.add_enabled(!busy, egui::Button::new("▶ Escuchar")).clicked() {
                            act = Some(Act::PlayPractice(file.clone()));
                        }
                    });
                });
            }
        });
        ui.separator();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new("Volver")).clicked() {
                act = Some(Act::Back);
            }
            if self.retrain.is_some() {
                ui.add(egui::Spinner::new());
                ui.label("Aprendiendo…");
            } else if ui
                .add_enabled(!busy, egui::Button::new("Aprender"))
                .on_hover_text("Reentrena tu frase con todo; solo la cambia si sigue reconociendo tus 8 tomas")
                .clicked()
            {
                act = Some(Act::Retrain);
            }
        });
        act
    }

    fn editor(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let mut act = None;
        let Screen::Editor(editor) = &mut self.screen else { return None };
        let dir = phrases_root(&self.paths.data_dir).join(clean_name(&editor.name));
        let busy = !matches!(self.rec, Rec::Idle);
        let have: Vec<bool> = (0..TAKES).map(|i| take_path(&dir, i).exists()).collect();
        let first_missing = have.iter().position(|h| !h);

        ui.horizontal(|ui| {
            ui.label("Nombre:");
            // El nombre es la carpeta de la frase: no se cambia cuando ya tiene tomas.
            ui.add_enabled(!editor.existed && !have.iter().any(|h| *h), egui::TextEdit::singleline(&mut editor.name).desired_width(240.0));
        });
        ui.label(RichText::new("Di siempre la misma frase, con tu tono normal. Cada toma dura 2 segundos.").color(MUTED).small());
        ui.add_space(8.0);

        if let Some(Err(e)) = &self.mic {
            ui.colored_label(DANGER, format!("No se pudo abrir el micrófono: {e}"));
        }
        match &self.rec {
            // Se graba en su propia pantalla (`Screen::Practice`).
            Rec::Practicing => {}
            Rec::Recording(i) => {
                ui.label(RichText::new(format!("● Grabando la toma {}… di tu frase ahora", i + 1)).color(DANGER).strong());
                let got = self.mic.as_ref().and_then(|m| m.as_ref().ok()).and_then(|m| m.shared.pcm.lock().ok().map(|p| p.len())).unwrap_or(0);
                let progress = got.saturating_sub(PREROLL) as f32 / SPEAK as f32;
                ui.add(egui::ProgressBar::new(progress.min(1.0)).desired_width(340.0));
            }
            Rec::Training(_) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label("Entrenando…");
                });
            }
            Rec::Idle => {
                if let Some(i) = first_missing {
                    let label = format!("Pulsa y di tu frase — {}/{TAKES}", i + 1);
                    if action_button(ui, ic::MIC, &label, 320.0, Kind::Primary).clicked() {
                        act = Some(Act::Record(i));
                    }
                }
            }
        }
        if let Some(Ok(mic)) = &self.mic {
            if !matches!(self.rec, Rec::Training(_)) {
                ui.add_space(4.0);
                ui.add(egui::ProgressBar::new((mic.level() / 6000.0).sqrt().min(1.0)).desired_width(340.0).text("nivel del micrófono"));
            }
        }

        ui.add_space(8.0);
        ui.separator();
        for (i, present) in have.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Toma {}", i + 1)).color(if *present { egui::Color32::WHITE } else { MUTED }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if *present { "Regrabar" } else { "Grabar" };
                    if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                        act = Some(Act::Record(i));
                    }
                    if *present && ui.add_enabled(!busy, egui::Button::new("▶ Escuchar")).clicked() {
                        act = Some(Act::Play(i));
                    }
                });
            });
        }
        ui.separator();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new("Volver")).clicked() {
                act = Some(Act::Back);
            }
            let complete = have.iter().all(|h| *h);
            if ui
                .add_enabled(complete && !busy, egui::Button::new("Guardar y activar"))
                .on_disabled_hover_text("Graba las 8 tomas")
                .clicked()
            {
                act = Some(Act::Save);
            }
        });
        act
    }

    /// Dibuja la ventana. Devuelve `false` cuando el usuario la cierra.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        // Mientras esta ventana está abierta (grabando, escuchando tomas o entrenando) la bandeja no
        // guarda clips por voz: se renueva en cada repintado.
        custom::mark_training(&self.paths);
        self.poll_take();
        self.poll_training();
        self.poll_retrain();
        self.poll_practice();
        self.poll_score();
        let mut open = true;
        let mut act = None;
        egui::Window::new("Entrenar frase de voz").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.set_width(440.0);
            act = match &self.screen {
                Screen::Home => self.home(ui),
                Screen::Editor(_) => self.editor(ui),
                Screen::Practice(name) => {
                    let name = name.clone();
                    self.practice(ui, &name)
                }
            };
            if let Some((text, is_error)) = &self.message {
                ui.add_space(6.0);
                ui.colored_label(if *is_error { DANGER } else { GOOD }, text);
            }
        });
        if let Some(act) = act {
            self.apply(act);
        }
        // La ventana pide repintados mientras graba, entrena o espera.
        ctx.request_repaint_after(Duration::from_millis(50));
        if !open {
            stop_playing();
            custom::clear_training(&self.paths);
        }
        open
    }
}
