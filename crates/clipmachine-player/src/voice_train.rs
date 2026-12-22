//! Página «Tu voz»: practicar la frase activa, revisar las dudas del detector y una biblioteca
//! de frases, cada una con sus 8 tomas, que se pueden escuchar y regrabar una a una. Solo una frase está activa a la vez: al activarla se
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
use eframe::egui::{self, Color32, RichText, Stroke};

use clipmachine_core::TrackKind;
use clipmachine_voice::custom::{self, Report};
use clipmachine_voice::{reading, Paths};

use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT, SND_PURGE};

use crate::theme::{
    action_button, anim, bold, ic, icon_button, paint_icon, panel_card, pill, Kind, ACCENT, BG, DANGER, FIELD, GOOD, MUTED, ON_ACCENT, SELECTED, STAR, TEXT,
};

const TAKES: usize = 8;
const RATE: usize = 16_000;
/// Silencio previo que se conserva de cada toma: llena los búferes del espectrograma.
const PREROLL: usize = RATE;
/// Lo que dura lo que se dice después de pulsar.
const SPEAK: usize = 2 * RATE;
/// Lectura en voz alta: lo mínimo que sirve y donde se corta sola.
const READ_MIN: usize = 30 * RATE;
const READ_MAX: usize = 120 * RATE;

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
    /// Resultado y, si hubo lectura, cuántos clips se habrían guardado en la parte de prueba.
    Training(mpsc::Receiver<Result<(Report, Option<usize>), String>>),
    /// Grabando la lectura en voz alta.
    Reading,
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
    CancelDelete,
    Delete(String),
    New,
    UseDefault,
    Back,
    Record(usize),
    Read,
    StopReading,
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

pub struct VoicePage {
    paths: Paths,
    device: Option<String>,
    mic: Option<Result<Mic, String>>,
    screen: Screen,
    rec: Rec,
    phrases: Vec<String>,
    confirm_delete: Option<String>,
    /// La frase escrita de la frase en edición, para preparar la lectura.
    phrase_text: String,
    /// Sensibilidad configurada: con ella se prueba el modelo sobre la lectura.
    threshold: f32,
    /// Aviso o error para el usuario (toma sin voz, fallo al entrenar…).
    message: Option<(String, bool)>,
    /// Dudas guardadas por el detector (de la más reciente a la más antigua).
    doubts: Vec<custom::Doubt>,
    /// Reentrenamiento en marcha con lo aprendido en el uso real.
    retrain: Option<mpsc::Receiver<Result<custom::Retrained, String>>>,
    /// Puntuación que el modelo daba a cada práctica al grabarla (solo mientras dura la ventana).
    scores: HashMap<PathBuf, f32>,
    scoring: Option<mpsc::Receiver<(PathBuf, Result<f32, String>)>>,
    /// Hasta cuándo suena una grabación por los altavoces.
    quiet_until: std::time::Instant,
    was_quiet: bool,
}

impl VoicePage {
    pub fn new(config: Option<&clipmachine_core::Config>) -> Self {
        let device = config.and_then(|c| c.tracks.iter().find(|t| t.kind == TrackKind::Microphone)).and_then(|t| t.device.clone());
        let paths = Paths::beside_exe();
        let phrases = list_phrases(&paths.data_dir);
        let doubts = custom::list_doubts(&paths);
        Self { paths, device, mic: None, screen: Screen::Home, rec: Rec::Idle, phrases, confirm_delete: None, phrase_text: String::new(), threshold: config.map_or(clipmachine_voice::DEFAULT_THRESHOLD, |c| c.voice.threshold), message: None, doubts, retrain: None, scores: HashMap::new(), scoring: None, quiet_until: std::time::Instant::now(), was_quiet: false }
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
        self.phrase_text = std::fs::read_to_string(self.dir(&name).join(reading::PHRASE_FILE)).unwrap_or_default();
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

    /// Carpeta de la frase en edición; la crea. `None` (con aviso) si no se puede.
    fn editor_dir(&mut self) -> Option<PathBuf> {
        let Screen::Editor(editor) = &self.screen else { return None };
        let dir = self.dir(&clean_name(&editor.name));
        match std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(reading::PHRASE_FILE), self.phrase_text.trim())) {
            Ok(()) => Some(dir),
            Err(e) => {
                self.message = Some((format!("No se pudo guardar la frase: {e}"), true));
                None
            }
        }
    }

    fn start_reading(&mut self) {
        stop_playing();
        if self.editor_dir().is_none() {
            return;
        }
        let Some(Ok(mic)) = &self.mic else { return };
        if let Ok(mut pcm) = mic.shared.pcm.lock() {
            let excess = pcm.len().saturating_sub(PREROLL);
            pcm.drain(..excess);
        }
        mic.shared.recording.store(true, Relaxed);
        self.message = None;
        self.rec = Rec::Reading;
    }

    /// Cierra la lectura y la guarda, si dura lo suficiente.
    fn stop_reading(&mut self) {
        let Some(Ok(mic)) = &self.mic else { return };
        mic.shared.recording.store(false, Relaxed);
        let pcm = mic.shared.pcm.lock().map(|p| p.clone()).unwrap_or_default();
        self.rec = Rec::Idle;
        let Some(dir) = self.editor_dir() else { return };
        self.message = Some(if pcm.len() < READ_MIN {
            (format!("La lectura es muy corta: lee al menos {} segundos.", READ_MIN / RATE), true)
        } else if !custom::has_voice(&pcm) {
            ("No te he oído. Acércate al micrófono y vuelve a leer.".into(), true)
        } else {
            match custom::write_wav(&dir.join(reading::FILE), &pcm) {
                Ok(()) => ("Lectura guardada. Pulsa «Guardar y activar».".into(), false),
                Err(e) => (e, true),
            }
        });
    }

    fn poll_reading(&mut self) {
        if !matches!(self.rec, Rec::Reading) {
            return;
        }
        custom::mark_training(&self.paths);
        let got = self.mic.as_ref().and_then(|m| m.as_ref().ok()).and_then(|m| m.shared.pcm.lock().ok().map(|p| p.len())).unwrap_or(0);
        if got >= READ_MAX {
            self.stop_reading();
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
        if self.editor_dir().is_none() {
            return;
        }
        let (paths, out, threshold) = (self.paths.clone(), dir.join("model.bin"), self.threshold);
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("voice-train".into()).spawn(move || {
            let result = custom::check_reading(&paths, &takes, &dir, threshold)
                .and_then(|fired| custom::train_with_extra(&paths, &takes, Some(&dir), &out).map(|report| (report, fired)));
            let _ = tx.send(result);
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
            Ok((report, fired)) => {
                let mut text = format!("Listo: «{name}» está activa. La bandeja la recargará en unos segundos.");
                let weak = report.positive_mean < 0.8 || report.takes_detected * 4 < report.takes * 3;
                if weak {
                    text.push_str(" Puede que te cueste que te oiga: regraba las tomas que suenen distinto o baja la exigencia en Ajustes.");
                }
                match fired {
                    Some(0) => text.push_str(" En la prueba con tu lectura no se disparó ninguna vez."),
                    Some(n) => text.push_str(&format!(" Ojo: en la prueba con tu lectura se disparó {n} veces; prueba una frase más larga.")),
                    None => {}
                }
                self.go_home();
                self.message = Some((text, weak));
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
                    self.quiet_until = std::time::Instant::now() + Duration::from_secs(4);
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
            Act::CancelDelete => self.confirm_delete = None,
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
            Act::Read => self.start_reading(),
            Act::StopReading => self.stop_reading(),
            Act::Play(i) => {
                if let Screen::Editor(e) = &self.screen {
                    play(&take_path(&self.dir(&clean_name(&e.name)), i));
                }
            }
            Act::Save => self.save(),
        }
    }

    /// Va directo a practicar la frase activa; sin frase propia, explica qué hace falta.
    pub fn start_practice(&mut self) {
        match active_phrase(&self.paths.data_dir) {
            Some(name) => self.apply(Act::Practice(name)),
            None => self.message = Some(("Para practicar necesitas tu propia frase: créala aquí abajo con 8 tomas.".into(), false)),
        }
    }

    /// Prácticas grabadas después del último entrenamiento: todavía no cuentan.
    fn unlearned(&self, name: &str) -> usize {
        let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let trained = modified(&self.dir(name).join("model.bin"));
        custom::practice_files(&self.dir(name)).iter().filter(|f| modified(f) > trained).count()
    }

    fn home(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let mut act = None;
        let active = active_phrase(&self.paths.data_dir);
        ui.horizontal(|ui| {
            ui.label(bold("Tu voz", 24.0).color(Color32::WHITE));
            let current = active.as_deref().map_or_else(|| "Escuchando «poro clipea eso»".to_string(), |n| format!("Escuchando «{n}»"));
            pill(ui, &current, ACCENT, FIELD);
        });
        ui.label(RichText::new("Di tu frase y Poro guarda el clip. Todo se entrena y se queda en tu PC.").color(MUTED));
        ui.add_space(12.0);

        panel_card(ui, |ui| match &active {
            Some(name) => {
                let count = custom::practice_files(&self.dir(name)).len();
                let pending = self.unlearned(name);
                let busy = self.retrain.is_some();
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 32.0, SELECTED);
                    paint_icon(ui.painter(), dot.center(), ic::MIC, 28.0, ACCENT);
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.add_space(6.0);
                        ui.label(bold("Enséñale más veces tu frase", 18.0).color(Color32::WHITE));
                        ui.label(RichText::new("Graba tantas voces correctas como quieras, cuando quieras. Cuanto más variadas, mejor te entiende.").color(MUTED));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if action_button(ui, ic::MIC, "Practicar", 140.0, Kind::Primary).clicked() {
                            act = Some(Act::Practice(name.clone()));
                        }
                    });
                });
                ui.add_space(8.0);
                bar(ui, count as f32 / custom::PRACTICE_MAX as f32, ACCENT);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{count} de {} prácticas guardadas", custom::PRACTICE_MAX)).size(12.5).color(MUTED));
                    if busy {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(RichText::new("Aprendiendo…").size(12.5).color(ACCENT));
                    } else if pending > 0 {
                        ui.label(RichText::new(format!("· {pending} sin aprender todavía")).size(12.5).color(STAR));
                        if ui.button("Aprender ahora").clicked() {
                            act = Some(Act::Retrain);
                        }
                    }
                });
            }
            None => {
                ui.label(bold("Haz que te reconozca a ti", 18.0).color(Color32::WHITE));
                ui.label(RichText::new("Ahora usa la frase de fábrica, que no aprende de tu voz. Crea la tuya con 8 tomas y podrás practicarla cuando quieras.").color(MUTED));
                ui.add_space(8.0);
                if action_button(ui, ic::MIC, "Crear mi frase", 180.0, Kind::Primary).clicked() {
                    act = Some(Act::New);
                }
            }
        });
        ui.add_space(14.0);

        panel_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(bold("Tus frases", 17.0).color(Color32::WHITE));
                    ui.label(RichText::new("Solo una está activa a la vez y cada una aprende por separado.").color(MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if action_button(ui, ic::ADD, "Nueva frase", 140.0, Kind::Normal).clicked() {
                        act = Some(Act::New);
                    }
                });
            });
            ui.add_space(8.0);
            for name in &self.phrases {
                let is_active = active.as_deref() == Some(name.as_str());
                let ready = self.dir(name).join("model.bin").exists();
                list_row(ui, |ui| {
                    ui.label(bold(name, 14.5));
                    if is_active {
                        pill(ui, "Activa", ON_ACCENT, GOOD);
                    } else if !ready {
                        pill(ui, "Sin terminar", STAR, SELECTED);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.confirm_delete.as_deref() == Some(name.as_str()) {
                            if action_button(ui, "", "No", 50.0, Kind::Normal).clicked() {
                                act = Some(Act::CancelDelete);
                            }
                            if action_button(ui, ic::DELETE, "Sí, borrar", 120.0, Kind::Danger).clicked() {
                                act = Some(Act::Delete(name.clone()));
                            }
                            return;
                        }
                        if icon_button(ui, ic::DELETE, DANGER, "Borrar la frase y todo lo que ha aprendido").clicked() {
                            act = Some(Act::AskDelete(name.clone()));
                        }
                        if icon_button(ui, ic::EDIT, TEXT, "Cambiar sus 8 tomas").clicked() {
                            act = Some(Act::Edit(name.clone()));
                        }
                        if is_active {
                            if icon_button(ui, ic::MIC, ACCENT, "Practicar").clicked() {
                                act = Some(Act::Practice(name.clone()));
                            }
                        } else if ready && action_button(ui, "", "Activar", 90.0, Kind::Normal).clicked() {
                            act = Some(Act::Activate(name.clone()));
                        }
                    });
                });
            }
            list_row(ui, |ui| {
                ui.label(bold("poro clipea eso", 14.5));
                ui.label(RichText::new("de fábrica").color(MUTED));
                if active.is_none() {
                    pill(ui, "Activa", ON_ACCENT, GOOD);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if active.is_some() && action_button(ui, "", "Activar", 90.0, Kind::Normal).clicked() {
                        act = Some(Act::UseDefault);
                    }
                });
            });
        });
        if active.is_some() {
            ui.add_space(14.0);
            panel_card(ui, |ui| self.doubts_ui(ui, &mut act));
        }
        act
    }

    /// Lista de dudas guardadas: se escuchan y se responde si dijiste la frase o no.
    fn doubts_ui(&self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        let busy = self.retrain.is_some() || !matches!(self.rec, Rec::Idle);
        let reviewed = self.doubts.iter().filter(|d| d.said.is_some()).count();
        ui.horizontal(|ui| {
            ui.label(bold("¿La dijiste?", 17.0).color(Color32::WHITE));
            if !self.doubts.is_empty() {
                pill(ui, &self.doubts.len().to_string(), ON_ACCENT, ACCENT);
            }
        });
        ui.label(RichText::new("Momentos en que Poro dudó y no guardó clip. Escúchalos y responde: así aprende de tu voz en partida.").color(MUTED));
        ui.add_space(8.0);
        if self.doubts.is_empty() {
            ui.label(RichText::new("No hay dudas pendientes. Aparecerán aquí cuando casi te oiga.").color(MUTED));
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for (i, d) in self.doubts.iter().enumerate() {
            list_row(ui, |ui| {
                if icon_button(ui, ic::PLAY, ACCENT, "Escuchar").clicked() {
                    *act = Some(Act::PlayDoubt(i));
                }
                ui.label(crate::library::ago_text(std::time::SystemTime::now() - Duration::from_secs(now.saturating_sub(d.when))));
                match d.said {
                    Some(true) => {
                        pill(ui, "Sí la dije", ON_ACCENT, GOOD);
                    }
                    Some(false) => {
                        pill(ui, "No la dije", TEXT, SELECTED);
                    }
                    None => {}
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if busy {
                        ui.disable();
                    }
                    if icon_button(ui, ic::CLOSE, MUTED, "Descartar sin aprender").clicked() {
                        *act = Some(Act::DiscardDoubt(i));
                    }
                    if d.said != Some(false) && action_button(ui, "", "No la dije", 100.0, Kind::Normal).clicked() {
                        *act = Some(Act::LabelDoubt(i, false));
                    }
                    if d.said != Some(true) && action_button(ui, "", "Sí la dije", 100.0, Kind::Normal).clicked() {
                        *act = Some(Act::LabelDoubt(i, true));
                    }
                });
            });
        }
        if reviewed > 0 && !busy {
            ui.add_space(6.0);
            let text = if reviewed == 1 { "Aprender de 1 respuesta".to_string() } else { format!("Aprender de {reviewed} respuestas") };
            if action_button(ui, ic::CHECK, &text, 230.0, Kind::Primary).clicked() {
                *act = Some(Act::Retrain);
            }
        }
    }

    /// Cuánto va de la grabación en curso (0..1).
    fn progress(&self) -> f32 {
        let got = self.mic.as_ref().and_then(|m| m.as_ref().ok()).and_then(|m| m.shared.pcm.lock().ok().map(|p| p.len())).unwrap_or(0);
        (got.saturating_sub(PREROLL) as f32 / SPEAK as f32).min(1.0)
    }

    /// Botón redondo grande de grabar: el halo sigue el nivel del micrófono y el anillo, el tiempo.
    fn mic_button(&self, ui: &mut egui::Ui, enabled: bool) -> bool {
        let recording = matches!(self.rec, Rec::Recording(_) | Rec::Practicing);
        let level = self.mic.as_ref().and_then(|m| m.as_ref().ok()).map_or(0.0, |m| (m.level() / 6000.0).sqrt().min(1.0));
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(190.0, 176.0), egui::Sense::click());
        let hover = anim(ui.ctx(), (resp.id, "hover"), resp.hovered() && enabled, 0.15);
        let halo = ui.ctx().animate_value_with_time(resp.id.with("nivel"), level, 0.08);
        let (c, p) = (rect.center(), ui.painter());
        let base = if recording { DANGER } else { ACCENT };
        p.circle_filled(c, 54.0 + 32.0 * halo, base.gamma_multiply(0.12));
        p.circle_filled(c, 54.0 + 16.0 * halo, base.gamma_multiply(0.18));
        p.circle_filled(c, 50.0 + 3.0 * hover, if enabled || recording { base } else { FIELD });
        paint_icon(p, c, ic::MIC, 40.0, if enabled || recording { ON_ACCENT } else { MUTED });
        if recording {
            let n = (self.progress() * 72.0) as usize;
            let points = (0..=n)
                .map(|i| {
                    let a = i as f32 / 72.0 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                    c + egui::vec2(a.cos(), a.sin()) * 60.0
                })
                .collect();
            p.add(egui::Shape::line(points, Stroke::new(4.0_f32, Color32::WHITE)));
        }
        let space = ui.input(|i| i.key_pressed(egui::Key::Space)) && ui.memory(|m| m.focused().is_none());
        enabled && (resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || space)
    }

    fn back_title(ui: &mut egui::Ui, title: &str, busy: bool) -> bool {
        let mut back = false;
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!busy, |ui| back = icon_button(ui, ic::BACK, TEXT, "Volver").clicked());
            ui.label(bold(title, 24.0).color(Color32::WHITE));
        });
        back
    }

    fn practice(&self, ui: &mut egui::Ui, name: &str) -> Option<Act> {
        let mut act = None;
        let files = custom::practice_files(&self.dir(name));
        let recording = matches!(self.rec, Rec::Practicing);
        let busy = !matches!(self.rec, Rec::Idle) || self.retrain.is_some() || self.scoring.is_some();
        if Self::back_title(ui, &format!("Practicar «{name}»"), busy) {
            act = Some(Act::Back);
        }
        ui.label(RichText::new("Dila como la dirías jugando: con el juego sonando, rápido, flojo, alto o lejos del micro. Repetirla siempre igual apenas suma.").color(MUTED));
        ui.add_space(12.0);
        panel_card(ui, |ui| {
            ui.vertical_centered(|ui| {
                if let Some(Err(e)) = &self.mic {
                    ui.colored_label(DANGER, format!("No se pudo abrir el micrófono: {e}"));
                }
                let room = files.len() < custom::PRACTICE_MAX;
                if self.mic_button(ui, !busy && room && matches!(self.mic, Some(Ok(_)))) {
                    act = Some(Act::RecordPractice);
                }
                let last = files.last().and_then(|f| self.scores.get(f));
                let (title, color) = if recording {
                    ("Di tu frase ahora".to_string(), DANGER)
                } else if self.scoring.is_some() {
                    ("Escuchando lo que has dicho…".to_string(), ACCENT)
                } else if !room {
                    ("Has llegado al máximo: borra alguna para grabar más".to_string(), STAR)
                } else if let Some(score) = last {
                    if *score >= 0.65 {
                        (format!("Te ha reconocido ({:.0} %)", score * 100.0), GOOD)
                    } else {
                        (format!("Esta le costaba ({:.0} %): justo las que más enseñan", score * 100.0), STAR)
                    }
                } else {
                    ("Pulsa y di tu frase".to_string(), TEXT)
                };
                ui.label(bold(title, 18.0).color(color));
                ui.label(RichText::new("También con la barra espaciadora. Cada una dura 2 segundos.").size(12.5).color(MUTED));
                ui.add_space(6.0);
            });
        });
        ui.add_space(14.0);
        let pending = self.unlearned(name);
        panel_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(bold(format!("{} de {} grabadas", files.len(), custom::PRACTICE_MAX), 17.0).color(Color32::WHITE));
                    let text = if pending > 0 { format!("{pending} sin aprender todavía: pulsa «Aprender» cuando acabes.") } else { "Todo lo grabado ya está aprendido.".to_string() };
                    ui.label(RichText::new(if files.is_empty() { "Aún no has grabado ninguna.".to_string() } else { text }).color(MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.retrain.is_some() {
                        ui.label(RichText::new("Aprendiendo…").color(ACCENT));
                        ui.add(egui::Spinner::new());
                    } else if !files.is_empty() {
                        if busy {
                            ui.disable();
                        }
                        let kind = if pending > 0 { Kind::Primary } else { Kind::Normal };
                        if action_button(ui, ic::CHECK, "Aprender", 130.0, kind).on_hover_text("Solo cambia tu frase si sigue reconociendo tus 8 tomas").clicked() {
                            act = Some(Act::Retrain);
                        }
                    }
                });
            });
            ui.add_space(8.0);
            // La más reciente, arriba.
            for (i, file) in files.iter().enumerate().rev() {
                list_row(ui, |ui| {
                    if busy {
                        ui.disable();
                    }
                    if icon_button(ui, ic::PLAY, ACCENT, "Escuchar").clicked() {
                        act = Some(Act::PlayPractice(file.clone()));
                    }
                    ui.label(format!("Práctica {}", i + 1));
                    if let Some(score) = self.scores.get(file) {
                        pill(ui, &format!("{:.0} %", score * 100.0), if *score >= 0.65 { GOOD } else { STAR }, SELECTED).on_hover_text("Lo que te reconocía antes de aprenderla");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, ic::DELETE, MUTED, "Borrar").clicked() {
                            act = Some(Act::DeletePractice(file.clone()));
                        }
                    });
                });
            }
        });
        act
    }

    fn editor(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let mut act = None;
        let Screen::Editor(editor) = &self.screen else { return None };
        let (existed, mut name) = (editor.existed, editor.name.clone());
        let dir = self.dir(&clean_name(&name));
        let busy = !matches!(self.rec, Rec::Idle);
        let have: Vec<bool> = (0..TAKES).map(|i| take_path(&dir, i).exists()).collect();
        let done = have.iter().filter(|h| **h).count();
        let first_missing = have.iter().position(|h| !h);
        let mut phrase = self.phrase_text.clone();
        let has_reading = dir.join(reading::FILE).exists();
        let reading_now = matches!(self.rec, Rec::Reading);
        let seconds = if reading_now { self.mic.as_ref().and_then(|m| m.as_ref().ok()).and_then(|m| m.shared.pcm.lock().ok().map(|p| p.len() / RATE)).unwrap_or(0) } else { 0 };
        if Self::back_title(ui, if existed { "Editar frase" } else { "Nueva frase" }, busy) {
            act = Some(Act::Back);
        }
        ui.label(RichText::new("Di siempre la misma frase, con tu tono normal. Mejor si tiene 3 palabras o más y no la dirías por casualidad.").color(MUTED));
        ui.add_space(12.0);
        panel_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Nombre").color(MUTED));
                // El nombre es la carpeta de la frase: no se cambia cuando ya tiene tomas.
                ui.add_enabled(!existed && done == 0, egui::TextEdit::singleline(&mut name).desired_width(280.0).margin(egui::vec2(12.0, 8.0)));
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("Frase").color(MUTED));
                ui.add_enabled(!busy, egui::TextEdit::singleline(&mut phrase).hint_text("Escribe lo que vas a decir").desired_width(280.0).margin(egui::vec2(12.0, 8.0)));
            });
            let words = phrase.split_whitespace().count();
            if words > 0 && words < 3 {
                ui.label(RichText::new("Una frase de menos de 3 palabras se dispara sola mucho más.").size(12.5).color(STAR));
            }
            ui.vertical_centered(|ui| {
                if let Some(Err(e)) = &self.mic {
                    ui.colored_label(DANGER, format!("No se pudo abrir el micrófono: {e}"));
                }
                if self.mic_button(ui, !busy && first_missing.is_some() && matches!(self.mic, Some(Ok(_)))) {
                    act = first_missing.map(Act::Record);
                }
                let (title, color) = match (&self.rec, first_missing) {
                    (Rec::Recording(i), _) => (format!("Toma {}: di tu frase ahora", i + 1), DANGER),
                    (Rec::Training(_), _) => ("Entrenando…".to_string(), ACCENT),
                    (Rec::Reading, _) => ("Leyendo…".to_string(), DANGER),
                    (_, Some(i)) => (format!("Pulsa y di tu frase ({} de {TAKES})", i + 1), TEXT),
                    (_, None) => ("Las 8 tomas están listas".to_string(), GOOD),
                };
                ui.label(bold(title, 18.0).color(color));
                ui.add_space(4.0);
            });
            bar(ui, done as f32 / TAKES as f32, if done == TAKES { GOOD } else { ACCENT });
        });
        ui.add_space(14.0);
        panel_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(bold("Lee en voz alta", 17.0).color(Color32::WHITE));
                if has_reading {
                    pill(ui, "Hecho", ON_ACCENT, GOOD);
                } else {
                    pill(ui, "Recomendado", STAR, SELECTED);
                }
            });
            ui.label(RichText::new("Un minuto leyendo con tu voz normal y Poro se disparará mucho menos sin querer. No digas tu frase entera mientras lees.").color(MUTED));
            ui.add_space(8.0);
            if reading_now {
                for line in reading::script(&phrase) {
                    ui.label(RichText::new(line).size(16.0).color(TEXT));
                }
                ui.add_space(8.0);
                let enough = seconds >= READ_MIN / RATE;
                let text = if enough { "He terminado".to_string() } else { format!("Sigue leyendo ({seconds} de {} s)", READ_MIN / RATE) };
                ui.add_enabled_ui(enough, |ui| {
                    if action_button(ui, ic::CHECK, &text, 240.0, Kind::Primary).clicked() {
                        act = Some(Act::StopReading);
                    }
                });
            } else {
                ui.add_enabled_ui(!busy && matches!(self.mic, Some(Ok(_))), |ui| {
                    let label = if has_reading { "Volver a leer" } else { "Empezar a leer" };
                    if action_button(ui, ic::MIC, label, 180.0, Kind::Normal).clicked() {
                        act = Some(Act::Read);
                    }
                });
            }
        });
        ui.add_space(14.0);
        panel_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(bold("Tomas", 17.0).color(Color32::WHITE));
                    ui.label(RichText::new("Escúchalas y regraba las que no suenen bien.").color(MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if done < TAKES || busy {
                        ui.disable();
                    }
                    if action_button(ui, ic::CHECK, "Guardar y activar", 180.0, Kind::Primary).clicked() {
                        act = Some(Act::Save);
                    }
                });
            });
            ui.add_space(8.0);
            for (i, present) in have.iter().enumerate() {
                list_row(ui, |ui| {
                    if busy {
                        ui.disable();
                    }
                    ui.add_enabled_ui(*present, |ui| {
                        if icon_button(ui, ic::PLAY, ACCENT, "Escuchar").clicked() {
                            act = Some(Act::Play(i));
                        }
                    });
                    ui.label(RichText::new(format!("Toma {}", i + 1)).color(if *present { TEXT } else { MUTED }));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if action_button(ui, ic::MIC, if *present { "Regrabar" } else { "Grabar" }, 120.0, Kind::Normal).clicked() {
                            act = Some(Act::Record(i));
                        }
                    });
                });
            }
        });
        if let Screen::Editor(editor) = &mut self.screen {
            editor.name = name;
        }
        self.phrase_text = phrase;
        act
    }

    /// Dibuja la página dentro del panel central.
    pub fn show(&mut self, ctx: &egui::Context, fade: f32) {
        self.poll_take();
        self.poll_reading();
        self.poll_training();
        self.poll_retrain();
        self.poll_practice();
        self.poll_score();
        // Al grabar tomas, o si suena una por los altavoces, la bandeja no debe guardar clips por
        // voz. En la portada de la página sí: puede quedarse abierta mientras juegas.
        let quiet = !matches!(self.screen, Screen::Home) || self.quiet_until > std::time::Instant::now();
        if quiet {
            custom::mark_training(&self.paths);
        } else if self.was_quiet {
            custom::clear_training(&self.paths);
        }
        self.was_quiet = quiet;
        let mut act = None;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 26, right: 12, top: 0, bottom: 0 })).show(ctx, |ui| {
            ui.set_opacity(fade);
            egui::ScrollArea::vertical().id_salt(std::mem::discriminant(&self.screen)).auto_shrink([false, false]).show(ui, |ui| {
                ui.set_max_width((ui.available_width() - 14.0).min(980.0));
                ui.add_space(20.0 + (1.0 - fade) * 10.0);
                if let Some((text, is_error)) = &self.message {
                    let color = if *is_error { DANGER } else { GOOD };
                    egui::Frame::new().fill(color.gamma_multiply(0.12)).stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.45))).corner_radius(12.0).inner_margin(egui::Margin::symmetric(16, 10)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(text).color(TEXT));
                    });
                    ui.add_space(10.0);
                }
                act = match &self.screen {
                    Screen::Home => self.home(ui),
                    Screen::Editor(_) => self.editor(ui),
                    Screen::Practice(name) => {
                        let name = name.clone();
                        self.practice(ui, &name)
                    }
                };
                ui.add_space(24.0);
            });
        });
        if let Some(act) = act {
            self.apply(act);
        }
        if !matches!(self.screen, Screen::Home) {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.retrain.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

impl Drop for VoicePage {
    fn drop(&mut self) {
        stop_playing();
        if self.was_quiet {
            custom::clear_training(&self.paths);
        }
    }
}

/// Barra de progreso fina.
fn bar(ui: &mut egui::Ui, value: f32, color: Color32) {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
    let v = ui.ctx().animate_value_with_time(resp.id, value.clamp(0.0, 1.0), 0.3);
    ui.painter().rect_filled(rect, 3.0, FIELD);
    if v > 0.0 {
        ui.painter().rect_filled(rect.with_max_x(rect.min.x + (rect.width() * v).max(6.0)), 3.0, color);
    }
}

/// Fila de una lista dentro de una tarjeta.
fn list_row(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(FIELD.gamma_multiply(0.45)).corner_radius(10.0).inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.set_min_height(36.0);
            body(ui);
        });
    });
}
