//! Trigger de voz: detecta «poro clipea eso» con el modelo openWakeWord entrenado para Poro.
//! Reutiliza el PCM del micro que ya captura la pista de audio y encadena tres modelos ONNX
//! (espectrograma mel -> embedding -> clasificador) con ONNX Runtime, cargado desde
//! `onnxruntime.dll`. Los parámetros son los validados en `wakeword_trainer/test_mic.py`.
//!
//! Si el usuario ha calibrado su propia frase (`custom_wakeword.bin`, ver [`custom`]), el
//! clasificador final es un modelo lineal entrenado en local en vez de `poro_clipea_eso.onnx`.

mod bleed;
pub mod custom;
pub mod reading;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ort::session::Session;
use ort::value::Tensor;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

/// Capacidad de la cola de PCM del micro (estéreo i16, 48 kHz): ~2 s.
pub const TAP_SAMPLES: usize = 48_000 * 2 * 2;

const CHUNK: usize = 1280; // 80 ms a 16 kHz
const MEL_OVERLAP: usize = 480; // 3 frames de contexto para obtener 8 frames mel por bloque
const MEL_BANDS: usize = 32;
const MEL_WINDOW: usize = 76;
const EMB_FRAMES: usize = 16;
const EMB_DIM: usize = 96;
/// Probabilidad mínima para contar un frame como acierto, si la configuración no dice otra cosa.
pub const DEFAULT_THRESHOLD: f32 = 0.65;
const CONSECUTIVE_FRAMES: u32 = 3;
/// Con una frase propia bastan 2 frames si la probabilidad llega a esto: dicha deprisa, el pico
/// puede no durar 3.
const SURE_PROB: f32 = 0.9;
const SURE_FRAMES: u32 = 2;
const COOLDOWN: Duration = Duration::from_secs(4);
const REJECT_COOLDOWN: Duration = Duration::from_millis(1500);
/// Sin audio de Discord durante este tiempo se olvida lo que había.
const REFERENCE_STALE: Duration = Duration::from_secs(1);
/// Cada cuánto se mira en disco si la ventana de ajustes está pidiendo el medidor.
const MONITOR_CHECK: Duration = Duration::from_millis(500);

/// Cuánto dormir hasta que pueda haber otro bloque de 80 ms, con `have` muestras ya recogidas.
/// El micro entrega cada 30 ms: nunca menos de 10 ms, para no girar en vacío si se retrasa.
fn wait_for_block(have: usize) -> Duration {
    Duration::from_millis((CHUNK.saturating_sub(have) as u64 / 16).max(10))
}

/// Dónde están `onnxruntime.dll`, los tres modelos y la frase personalizada.
#[derive(Clone)]
pub struct Paths {
    pub runtime_dll: PathBuf,
    pub model_dir: PathBuf,
    /// Carpeta de `config.toml`; ahí se guarda `custom_wakeword.bin`.
    pub data_dir: PathBuf,
}

impl Paths {
    /// Instalación normal: `onnxruntime.dll` y `config.toml` junto al ejecutable y modelos en `wakeword\`.
    pub fn beside_exe() -> Self {
        let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
        Self { runtime_dll: dir.join("onnxruntime.dll"), model_dir: dir.join("wakeword"), data_dir: dir }
    }

    /// Modelo de la frase personalizada del usuario (puede no existir).
    pub fn custom_model(&self) -> PathBuf {
        self.data_dir.join("custom_wakeword.bin")
    }
}

pub struct VoiceHandle {
    stop: Arc<AtomicBool>,
    threshold: Arc<AtomicU32>,
    join: Option<JoinHandle<()>>,
}

impl VoiceHandle {
    /// Cambia el umbral de detección sin reiniciar el hilo.
    pub fn set_threshold(&self, threshold: f32) {
        self.threshold.store(threshold.to_bits(), Relaxed);
    }
}

impl Drop for VoiceHandle {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Espectrograma mel y embedding encadenados, con los búferes deslizantes entre ellos.
/// Es la parte común a la detección y al entrenamiento de la frase personalizada.
pub struct Features {
    mel: Session,
    emb: Session,
    audio: Vec<f32>,
    mel_buf: Vec<f32>,
    emb_buf: Vec<f32>,
}

/// Último paso: de los 16 embeddings a la probabilidad de la frase.
enum Classifier {
    Onnx(Session),
    Linear(custom::LinearModel),
}

pub struct Detector {
    features: Features,
    classifier: Classifier,
}

fn load(dir: &Path, name: &str) -> Result<Session, String> {
    let path = dir.join(name);
    Session::builder()
        .and_then(|b| b.with_intra_threads(1))
        .and_then(|b| b.commit_from_file(&path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Ejecuta un modelo con una entrada f32 y devuelve su primera salida aplanada.
fn run(session: &mut Session, shape: [usize; 4], data: &[f32]) -> Result<Vec<f32>, String> {
    let rank = if shape[3] == 0 { if shape[2] == 0 { 2 } else { 3 } } else { 4 };
    let dims: Vec<usize> = shape[..rank].to_vec();
    let input = Tensor::from_array((dims, data.to_vec())).map_err(|e| e.to_string())?;
    let name = session.inputs[0].name.clone();
    let outputs = session.run(ort::inputs![name => input]).map_err(|e| e.to_string())?;
    let (_, out) = outputs[0].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok(out.to_vec())
}

impl Features {
    pub fn new(paths: &Paths) -> Result<Self, String> {
        if !paths.runtime_dll.exists() {
            return Err(format!("falta {}", paths.runtime_dll.display()));
        }
        let _ = ort::init_from(paths.runtime_dll.to_string_lossy().into_owned()).commit();
        Ok(Self {
            mel: load(&paths.model_dir, "melspectrogram.onnx")?,
            emb: load(&paths.model_dir, "embedding_model.onnx")?,
            audio: vec![0.0; CHUNK + MEL_OVERLAP],
            mel_buf: vec![0.0; MEL_WINDOW * MEL_BANDS],
            emb_buf: vec![0.0; EMB_FRAMES * EMB_DIM],
        })
    }

    /// Vuelve al estado inicial (búferes a cero), como al arrancar.
    pub fn reset(&mut self) {
        for b in [&mut self.audio, &mut self.mel_buf, &mut self.emb_buf] {
            b.fill(0.0);
        }
    }

    /// Procesa 80 ms de PCM mono a 16 kHz (valores de i16 sin normalizar) y añade un
    /// embedding a la ventana deslizante.
    pub fn push(&mut self, chunk: &[f32]) -> Result<(), String> {
        debug_assert_eq!(chunk.len(), CHUNK);
        // 1) Espectrograma mel: 1760 muestras -> 8 frames de 32 bandas.
        self.audio.copy_within(CHUNK.., 0);
        self.audio[MEL_OVERLAP..].copy_from_slice(chunk);
        let mel = run(&mut self.mel, [1, self.audio.len(), 0, 0], &self.audio)?;
        self.mel_buf.copy_within(mel.len().., 0);
        let keep = self.mel_buf.len() - mel.len();
        for (dst, src) in self.mel_buf[keep..].iter_mut().zip(&mel) {
            *dst = src / 10.0 + 2.0;
        }
        // 2) Embedding: ventana de 76x32 -> vector de 96.
        let emb = run(&mut self.emb, [1, MEL_WINDOW, MEL_BANDS, 1], &self.mel_buf)?;
        self.emb_buf.copy_within(EMB_DIM.., 0);
        let keep = self.emb_buf.len() - EMB_DIM;
        self.emb_buf[keep..].copy_from_slice(&emb[..EMB_DIM]);
        Ok(())
    }

    /// El embedding que acaba de calcular `push`.
    pub fn latest(&self) -> &[f32] {
        &self.emb_buf[self.emb_buf.len() - EMB_DIM..]
    }
}

impl Detector {
    /// Usa `custom_wakeword.bin` si existe y es válido; si no, `poro_clipea_eso.onnx`.
    pub fn new(paths: &Paths) -> Result<Self, String> {
        let features = Features::new(paths)?;
        let custom = paths.custom_model();
        if custom.exists() {
            match custom::LinearModel::load(&custom) {
                Ok(model) => return Ok(Self { features, classifier: Classifier::Linear(model) }),
                Err(e) => tracing::warn!("voz: {e}; se usa la frase por defecto"),
            }
        }
        let wake = load(&paths.model_dir, "poro_clipea_eso.onnx")?;
        Ok(Self { features, classifier: Classifier::Onnx(wake) })
    }

    /// Avanza el espectrograma y los embeddings sin clasificar (audio que se saltó en silencio).
    fn catch_up(&mut self, chunk: &[f32]) -> Result<(), String> {
        self.features.push(chunk)
    }

    /// Vuelve al estado inicial, como al arrancar.
    pub fn reset(&mut self) {
        self.features.reset();
    }

    /// Los últimos 16 embeddings (16×96 valores): lo que ve el clasificador.
    pub fn window(&self) -> &[f32] {
        &self.features.emb_buf
    }

    /// `true` si detecta la frase personalizada del usuario.
    pub fn is_custom(&self) -> bool {
        matches!(self.classifier, Classifier::Linear(_))
    }

    /// Procesa 80 ms de PCM mono a 16 kHz (valores de i16 sin normalizar) y devuelve la
    /// probabilidad de la frase.
    pub fn feed(&mut self, chunk: &[f32]) -> Result<f32, String> {
        self.features.push(chunk)?;
        // 3) Clasificador: 16 embeddings -> probabilidad.
        match &mut self.classifier {
            Classifier::Onnx(wake) => Ok(run(wake, [1, EMB_FRAMES, EMB_DIM, 0], &self.features.emb_buf)?[0]),
            Classifier::Linear(model) => Ok(model.predict(&self.features.emb_buf)),
        }
    }
}

/// Nivel (RMS, escala i16) por debajo del cual un bloque es silencio; la mitad del mínimo que
/// ya se exige a una toma o a una duda.
const GATE_RMS: f32 = custom::MIN_VOICE_RMS / 2.0;
/// Bloques que se siguen procesando tras el último con sonido (2 s).
const GATE_HANGOVER: u32 = 25;
/// Bloques que se guardan sin procesar mientras hay silencio: bastan para rellenar de cero el
/// espectrograma y los 16 embeddings (2,4 s).
const GATE_BACKLOG: usize = 30;

/// Los modelos ONNX son lo que más CPU gasta: con el micro en silencio no se ejecutan. Al volver
/// el sonido primero se procesa lo saltado, así el detector ve lo mismo que si no hubiera parado.
#[derive(Default)]
struct Gate {
    quiet: u32,
    skipped: VecDeque<Vec<f32>>,
}

impl Gate {
    /// `true` si hay que ejecutar el detector con este bloque; si no, queda guardado.
    fn open(&mut self, block: &[f32], force: bool) -> bool {
        self.quiet = if force || custom::rms(block) >= GATE_RMS { 0 } else { self.quiet.saturating_add(1) };
        if self.quiet <= GATE_HANGOVER {
            return true;
        }
        if self.skipped.len() == GATE_BACKLOG {
            self.skipped.pop_front();
        }
        self.skipped.push_back(block.to_vec());
        false
    }
}

/// Umbral, frames seguidos y espera entre disparos (la misma lógica que `test_mic.py`).
#[derive(Default)]
pub struct Trigger {
    /// Frase propia: admite el disparo rápido con [`SURE_PROB`].
    pub quick: bool,
    hits: u32,
    sure: u32,
    /// Frames de la última racha que superó el umbral sin llegar a disparar.
    missed: Option<u32>,
    last: Option<Instant>,
}

impl Trigger {
    /// Anula un disparo que no vale (fuga de Discord): solo espera un momento, para que tú puedas
    /// decir la frase justo después.
    pub fn reject(&mut self, now: Instant) {
        self.last = now.checked_sub(COOLDOWN - REJECT_COOLDOWN);
    }

    /// La racha que se quedó corta, si la hubo desde la última consulta (para el log).
    pub fn take_missed(&mut self) -> Option<u32> {
        self.missed.take()
    }

    /// `true` cuando hay que guardar un clip.
    pub fn update(&mut self, prob: f32, now: Instant, threshold: f32) -> bool {
        let in_cooldown = self.last.is_some_and(|t| now.duration_since(t) < COOLDOWN);
        if prob >= threshold && !in_cooldown {
            self.hits += 1;
            self.sure = if prob >= SURE_PROB { self.sure + 1 } else { 0 };
        } else {
            if self.hits > 0 {
                self.missed = Some(self.hits);
            }
            (self.hits, self.sure) = (0, 0);
        }
        if self.hits >= CONSECUTIVE_FRAMES || (self.quick && self.sure >= SURE_FRAMES) {
            self.last = Some(now);
            (self.hits, self.sure) = (0, 0);
            return true;
        }
        false
    }
}

/// Comprueba que `onnxruntime.dll` y los tres modelos se pueden cargar.
pub fn check(paths: &Paths) -> Result<(), String> {
    Detector::new(paths).map(drop)
}

/// Vigila los momentos en que la probabilidad sube a la zona de duda y vuelve a bajar sin
/// disparar. Guarda el audio del instante de máxima probabilidad para que el usuario diga, en el
/// hub, si dijo la frase o no (ver `custom::list_doubts`).
#[derive(Default)]
struct DoubtWatcher {
    peak: f32,
    snapshot: Vec<f32>,
    /// La racha actual llegó al umbral (disparó o estaba en espera): no es una duda.
    dismissed: bool,
    last_saved: Option<Instant>,
}

impl DoubtWatcher {
    /// `recent` son los últimos [`custom::DOUBT_SAMPLES`] del micro, incluido el bloque actual.
    /// Devuelve el audio que hay que guardar cuando acaba una racha dudosa.
    fn update(&mut self, prob: f32, threshold: f32, ignore: bool, recent: &[f32], now: Instant) -> Option<Vec<f32>> {
        if prob >= custom::DOUBT_MIN_PROB {
            if ignore || prob >= threshold {
                self.dismissed = true;
                self.peak = 0.0;
                self.snapshot.clear();
            } else if !self.dismissed && prob > self.peak && recent.len() == custom::DOUBT_SAMPLES {
                self.peak = prob;
                self.snapshot.clear();
                self.snapshot.extend_from_slice(recent);
            }
            return None;
        }
        let snapshot = std::mem::take(&mut self.snapshot);
        let (peak, dismissed) = (self.peak, self.dismissed);
        (self.peak, self.dismissed) = (0.0, false);
        if dismissed || peak <= 0.0 || snapshot.is_empty() {
            return None;
        }
        // Una duda sin voz (ruido, un golpe en la mesa) no sirve para aprender.
        let tail = &snapshot[snapshot.len() - EMB_FRAMES * CHUNK..];
        if custom::rms(tail) < custom::MIN_VOICE_RMS || self.last_saved.is_some_and(|t| now.duration_since(t) < custom::DOUBT_GAP) {
            return None;
        }
        self.last_saved = Some(now);
        Some(snapshot)
    }
}

/// Quien recibe el aviso de disparo: la ventana de 16×96 embeddings que lo provocó.
pub type OnTrigger = Arc<dyn Fn(&[f32]) + Send + Sync>;

/// Convierte PCM estéreo a 48 kHz en mono a 16 kHz (media de 3 muestras de cada canal).
#[derive(Default)]
struct Downmix {
    acc: i32,
    n: u8,
}

impl Downmix {
    /// Consume todo lo que haya en `tap` y lo añade a `out`. `false` si no había nada.
    fn drain(&mut self, tap: &mut rtrb::Consumer<i16>, out: &mut Vec<f32>) -> bool {
        let n = tap.slots() & !1;
        if n == 0 {
            return false;
        }
        let Ok(chunk) = tap.read_chunk(n) else { return false };
        let (a, b) = chunk.as_slices();
        for frame in a.iter().chain(b).copied().collect::<Vec<_>>().as_chunks::<2>().0 {
            self.acc += i32::from(frame[0]) + i32::from(frame[1]);
            self.n += 1;
            if self.n == 3 {
                out.push((self.acc / 6) as f32);
                (self.acc, self.n) = (0, 0);
            }
        }
        chunk.commit_all();
        true
    }
}

/// Arranca el hilo. `on_trigger` guarda el clip. `discord` es el audio de la pista de Discord,
/// si la hay: con él se descartan los disparos que son su voz colándose por el micro.
pub fn spawn(paths: Paths, tap: rtrb::Consumer<i16>, discord: Option<rtrb::Consumer<i16>>, on_trigger: OnTrigger, threshold: f32, save_doubts: bool) -> VoiceHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let threshold = Arc::new(AtomicU32::new(threshold.to_bits()));
    let live = threshold.clone();
    let join = thread::Builder::new()
        .name("voice-trigger".into())
        .spawn(move || listen(&paths, tap, discord, &on_trigger, &flag, &live, save_doubts))
        .expect("spawn");
    VoiceHandle { stop, threshold, join: Some(join) }
}

fn listen(paths: &Paths, mut tap: rtrb::Consumer<i16>, mut discord: Option<rtrb::Consumer<i16>>, on_trigger: &OnTrigger, stop: &AtomicBool, threshold: &AtomicU32, save_doubts: bool) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut detector = match Detector::new(paths) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("voz: {e}; el trigger de voz queda desactivado");
            return;
        }
    };
    if detector.is_custom() {
        tracing::info!("voz: escuchando tu frase personalizada");
    } else {
        tracing::info!("voz: escuchando «poro clipea eso»");
    }
    // Las dudas solo sirven para la frase personalizada: son lo que se reentrena.
    let save_doubts = save_doubts && detector.is_custom();
    if save_doubts {
        custom::prune_doubts(paths);
    }
    let mut doubts = DoubtWatcher::default();
    let mut recent: Vec<f32> = Vec::with_capacity(custom::DOUBT_SAMPLES + CHUNK);
    let mut trigger = Trigger { quick: detector.is_custom(), ..Trigger::default() };
    let mut pending: Vec<f32> = Vec::with_capacity(CHUNK * 2);
    let (mut mic_mix, mut discord_mix) = (Downmix::default(), Downmix::default());
    let mut bleed = bleed::Bleed::default();
    let mut gate = Gate::default();
    let mut reference: Vec<f32> = Vec::new();
    let mut reference_at = Instant::now();
    let (mut monitoring, mut monitor_at) = (false, None::<Instant>);
    while !stop.load(Relaxed) {
        // Discord se lee antes que el micro: la fuga llega al micro después.
        if let Some(discord) = &mut discord {
            reference.clear();
            if discord_mix.drain(discord, &mut reference) {
                bleed.push_reference(&reference);
                reference_at = Instant::now();
            } else if reference_at.elapsed() > REFERENCE_STALE {
                bleed.clear_reference();
            }
        }
        mic_mix.drain(&mut tap, &mut pending);
        if pending.len() < CHUNK {
            thread::sleep(wait_for_block(pending.len()));
            continue;
        }
        while pending.len() >= CHUNK {
            let block: Vec<f32> = pending.drain(..CHUNK).collect();
            bleed.push_mic(&block);
            // El medidor de los ajustes quiere ver la probabilidad también en silencio.
            if monitor_at.is_none_or(|t| t.elapsed() >= MONITOR_CHECK) {
                (monitoring, monitor_at) = (custom::monitor_active(paths), Some(Instant::now()));
            }
            if !gate.open(&block, monitoring) {
                if save_doubts {
                    recent.extend_from_slice(&block);
                    let excess = recent.len().saturating_sub(custom::DOUBT_SAMPLES);
                    recent.drain(..excess);
                }
                continue;
            }
            let result = gate.skipped.drain(..).try_for_each(|old| detector.catch_up(&old)).and_then(|()| detector.feed(&block));
            match result {
                Ok(prob) => {
                    // Con la ventana de ajustes abierta se publica la probabilidad, para el medidor.
                    if monitoring {
                        custom::publish_level(paths, prob);
                    }
                    let limit = f32::from_bits(threshold.load(Relaxed));
                    let now = Instant::now();
                    let fired = trigger.update(prob, now, limit);
                    // Mira un archivo: solo hace falta si va a cambiar algo (disparo o duda).
                    let training = (fired || prob >= custom::DOUBT_MIN_PROB) && custom::is_training(paths);
                    if let Some(frames) = trigger.take_missed() {
                        tracing::info!("voz: la frase superó el umbral pero duró poco ({frames} lecturas)");
                    }
                    // Solo se compara cuando importa: al disparar o al dudar.
                    let leaked = prob >= custom::DOUBT_MIN_PROB.min(limit) && bleed.is_bleed();
                    if fired {
                        if leaked {
                            tracing::info!("voz: frase oída por Discord (parecido {:.2}); se ignora", bleed.similarity());
                            trigger.reject(now);
                        } else if training {
                            tracing::info!("voz: frase detectada mientras se entrena; se ignora");
                        } else {
                            tracing::info!("voz: frase detectada ({prob:.2})");
                            on_trigger(detector.window());
                        }
                    }
                    if save_doubts {
                        recent.extend_from_slice(&block);
                        let excess = recent.len().saturating_sub(custom::DOUBT_SAMPLES);
                        recent.drain(..excess);
                        if let Some(audio) = doubts.update(prob, limit, fired || training || leaked, &recent, now) {
                            match custom::save_doubt(paths, &audio) {
                                Ok(file) => tracing::info!("voz: duda guardada: {}", file.display()),
                                Err(e) => tracing::warn!("voz: no se pudo guardar la duda: {e}"),
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("voz: {e}; el trigger de voz queda desactivado");
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_needs_consecutive_frames_and_respects_cooldown() {
        let mut t = Trigger::default();
        let t0 = Instant::now();
        assert!(!t.update(0.9, t0, 0.65));
        assert!(!t.update(0.9, t0, 0.65));
        assert!(!t.update(0.2, t0, 0.65), "un frame bajo reinicia la cuenta");
        assert!(!t.update(0.9, t0, 0.65));
        assert!(!t.update(0.9, t0, 0.65));
        assert!(t.update(0.9, t0, 0.65));
        // Dentro de los 4 s no cuenta nada.
        for _ in 0..10 {
            assert!(!t.update(0.99, t0 + Duration::from_secs(2), 0.65));
        }
        let later = t0 + Duration::from_secs(5);
        assert!(!t.update(0.9, later, 0.65));
        assert!(!t.update(0.9, later, 0.65));
        assert!(t.update(0.9, later, 0.65));
    }

    #[test]
    fn a_custom_phrase_said_fast_fires_with_two_sure_frames() {
        let t0 = Instant::now();
        let mut custom = Trigger { quick: true, ..Trigger::default() };
        assert!(!custom.update(0.99, t0, 0.65));
        assert!(custom.update(0.95, t0, 0.65));
        let mut unsure = Trigger { quick: true, ..Trigger::default() };
        assert!(!unsure.update(0.8, t0, 0.65));
        assert!(!unsure.update(0.95, t0, 0.65));
        assert!(!unsure.update(0.1, t0, 0.65));
        assert_eq!(unsure.take_missed(), Some(2));
        let mut factory = Trigger::default();
        assert!(!factory.update(0.99, t0, 0.65));
        assert!(!factory.update(0.99, t0, 0.65), "la frase de fábrica sigue pidiendo 3");
    }

    #[test]
    fn gate_stops_on_silence_and_keeps_the_latest_blocks() {
        let mut gate = Gate::default();
        let (loud, quiet) = (vec![1000.0f32; CHUNK], vec![0.0f32; CHUNK]);
        assert!(gate.open(&loud, false));
        for _ in 0..GATE_HANGOVER {
            assert!(gate.open(&quiet, false), "cola tras el sonido");
        }
        for _ in 0..100 {
            assert!(!gate.open(&quiet, false));
        }
        assert_eq!(gate.skipped.len(), GATE_BACKLOG);
        assert!(gate.open(&quiet, true), "con el medidor abierto no se para");
    }

    #[test]
    fn sleeps_until_the_next_block_can_be_ready() {
        assert_eq!(wait_for_block(0), Duration::from_millis(80));
        assert_eq!(wait_for_block(CHUNK - 480), Duration::from_millis(30));
        assert_eq!(wait_for_block(CHUNK - 1), Duration::from_millis(10));
    }

    /// Con los modelos reales: saltarse el silencio no cambia ninguna probabilidad.
    #[test]
    #[ignore]
    fn gated_detector_matches_the_continuous_one() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let paths = Paths { runtime_dll: root.join("vendor/runtime/onnxruntime.dll"), model_dir: root.join("wakeword"), data_dir: std::env::temp_dir().join("poro-gate") };
        let (mut full, mut gated) = (Detector::new(&paths).unwrap(), Detector::new(&paths).unwrap());
        let mut gate = Gate::default();
        let mut compared = 0;
        // Ráfagas de ruido con huecos más cortos y más largos que la reserva.
        for i in 0..600usize {
            let loud = if i < 300 { i % 50 < 12 } else { i % 150 < 12 };
            let amp = if loud { 3000.0 } else { 5.0 };
            let block: Vec<f32> = (0..CHUNK).map(|n| ((((n + i * CHUNK) * 7919) % 2001) as f32 / 1000.0 - 1.0) * amp).collect();
            let reference = full.feed(&block).unwrap();
            if gate.open(&block, false) {
                gate.skipped.drain(..).for_each(|old| gated.catch_up(&old).unwrap());
                let prob = gated.feed(&block).unwrap();
                assert!((prob - reference).abs() < 1e-6, "bloque {i}: {prob} != {reference}");
                assert_eq!(gated.window(), full.window(), "bloque {i}");
                compared += 1;
            }
        }
        assert!(compared > 100 && compared < 600, "{compared}");
    }

    #[test]
    fn threshold_decides_what_counts_as_a_hit() {
        let mut t = Trigger::default();
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(!t.update(0.7, t0, 0.8), "por debajo del umbral no cuenta");
        }
        let fired = (0..3).map(|_| t.update(0.7, t0, 0.5)).last().unwrap();
        assert!(fired, "con un umbral más bajo la misma probabilidad dispara");
    }

    /// Audio con voz (cuadrada fuerte) de la longitud de una duda.
    fn voiced() -> Vec<f32> {
        (0..custom::DOUBT_SAMPLES).map(|i| if i % 2 == 0 { 3000.0 } else { -3000.0 }).collect()
    }

    #[test]
    fn doubt_is_saved_when_the_probability_rises_and_falls_without_firing() {
        let (mut w, t0, audio) = (DoubtWatcher::default(), Instant::now(), voiced());
        assert!(w.update(0.1, 0.65, false, &audio, t0).is_none());
        assert!(w.update(0.4, 0.65, false, &audio, t0).is_none());
        assert!(w.update(0.55, 0.65, false, &audio, t0).is_none());
        let saved = w.update(0.1, 0.65, false, &audio, t0).expect("duda");
        assert_eq!(saved.len(), custom::DOUBT_SAMPLES);
        assert!(w.update(0.1, 0.65, false, &audio, t0).is_none(), "una duda se guarda una sola vez");
    }

    #[test]
    fn a_streak_that_reached_the_threshold_is_not_a_doubt() {
        let (mut w, t0, audio) = (DoubtWatcher::default(), Instant::now(), voiced());
        w.update(0.5, 0.65, false, &audio, t0);
        w.update(0.9, 0.65, true, &audio, t0);
        w.update(0.5, 0.65, false, &audio, t0);
        assert!(w.update(0.1, 0.65, false, &audio, t0).is_none());
    }

    #[test]
    fn doubts_without_voice_or_too_close_together_are_dropped() {
        let (mut w, t0, audio) = (DoubtWatcher::default(), Instant::now(), voiced());
        let silence = vec![1.0f32; custom::DOUBT_SAMPLES];
        w.update(0.5, 0.65, false, &silence, t0);
        assert!(w.update(0.1, 0.65, false, &silence, t0).is_none(), "sin voz no sirve");
        w.update(0.5, 0.65, false, &audio, t0);
        assert!(w.update(0.1, 0.65, false, &audio, t0).is_some());
        w.update(0.5, 0.65, false, &audio, t0 + Duration::from_secs(5));
        assert!(w.update(0.1, 0.65, false, &audio, t0 + Duration::from_secs(5)).is_none(), "demasiado seguida");
        w.update(0.5, 0.65, false, &audio, t0 + Duration::from_secs(40));
        assert!(w.update(0.1, 0.65, false, &audio, t0 + Duration::from_secs(40)).is_some());
    }
}
