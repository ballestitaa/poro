//! Captura de audio por pistas: cada pista es un hilo que lee WASAPI, mantiene una
//! línea de tiempo de 48 kHz anclada a QPC y publica paquetes AAC-LC.

mod aac;
mod process;
mod timeline;
mod wasapi;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use clipmachine_core::{now_us, EncodedAudioPacket, MmcssBoost, TrackConfig, TrackKind};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST;

pub use aac::{AacEncoder, AacSink};
pub use wasapi::list_devices;
pub use process::{find_root, find_track_root, game_label, GameWatcher};
pub use timeline::{FrameSink, Timeline, FRAME, RATE};

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("Windows: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("{0}")]
    Other(String),
}

#[derive(Default)]
pub struct AudioStats {
    pub packets: AtomicU64,
    pub dropped_queue: AtomicU64,
    pub resyncs: AtomicU64,
    pub slips: AtomicU64,
}

/// Pista en ejecución; al soltarla se detiene y se espera al hilo.
pub struct TrackHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl TrackHandle {
    pub fn stop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for TrackHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn spawn_track(
    config: TrackConfig,
    producer: rtrb::Producer<EncodedAudioPacket>,
    stats: Arc<AudioStats>,
) -> TrackHandle {
    spawn_track_tapped(config, producer, stats, None)
}

/// Como `spawn_track`, y además copia el PCM de la pista (estéreo i16, 48 kHz,
/// ya alineado) a `tap`. Así el reconocedor de voz reutiliza la captura del micro.
pub fn spawn_track_tapped(
    config: TrackConfig,
    producer: rtrb::Producer<EncodedAudioPacket>,
    stats: Arc<AudioStats>,
    tap: Option<rtrb::Producer<i16>>,
) -> TrackHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let join = thread::Builder::new()
        .name(format!("audio-{}", config.name))
        .spawn(move || run(config, producer, stats, flag, tap))
        .expect("spawn");
    TrackHandle { stop, join: Some(join) }
}

/// Qué se abrió y cómo saber si dejó de ser válido.
struct Open {
    capture: wasapi::Capture,
    /// Id del dispositivo (System/Microphone) o PID (Process).
    id: Result<String, u32>,
    /// Juego en marcha al abrir: decide qué proceso de la aplicación se captura.
    game: Option<u32>,
}

fn open(cfg: &TrackConfig, game: &mut GameWatcher) -> Result<Open, AudioError> {
    match cfg.kind {
        TrackKind::System | TrackKind::Microphone => {
            let id = wasapi::device_id(cfg.kind, cfg.device.as_deref()).ok_or_else(|| AudioError::Other("sin dispositivo".into()))?;
            Ok(Open { capture: wasapi::Capture::endpoint(cfg.kind, cfg.device.as_deref())?, id: Ok(id), game: None })
        }
        TrackKind::Process => {
            let exe = cfg.process.as_deref().unwrap_or_default();
            let running = game.poll();
            let pid = find_track_root(exe, running, wasapi::session_pids).ok_or_else(|| AudioError::Other(format!("{exe} no está abierto")))?;
            Ok(Open { capture: wasapi::Capture::process(pid)?, id: Err(pid), game: running })
        }
        TrackKind::Game => {
            let pid = game.poll().ok_or_else(|| AudioError::Other("no hay ningún juego en marcha".into()))?;
            Ok(Open { capture: wasapi::Capture::process(pid)?, id: Err(pid), game: Some(pid) })
        }
    }
}

fn changed(cfg: &TrackConfig, open: &Open, game: &mut GameWatcher) -> bool {
    match &open.id {
        Ok(id) => wasapi::device_id(cfg.kind, cfg.device.as_deref()).as_ref() != Some(id),
        Err(pid) if cfg.kind == TrackKind::Game => game.poll() != Some(*pid),
        // Mientras el proceso siga vivo y el juego sea el mismo no hace falta recorrer la lista
        // de procesos, que es lo caro.
        Err(pid) => {
            let running = game.poll();
            (running != open.game || !process::alive(*pid))
                && find_track_root(cfg.process.as_deref().unwrap_or_default(), running, wasapi::session_pids) != Some(*pid)
        }
    }
}

fn run(
    cfg: TrackConfig,
    producer: rtrb::Producer<EncodedAudioPacket>,
    stats: Arc<AudioStats>,
    stop: Arc<AtomicBool>,
    tap: Option<rtrb::Producer<i16>>,
) {
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() || MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            tracing::error!("pista '{}': COM/MF no disponible", cfg.name);
            return;
        }
    }
    let _boost = MmcssBoost::new("Pro Audio", THREAD_PRIORITY_HIGHEST);
    pump(&cfg, producer, &stats, &stop, tap);
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}


/// Limitador suave: lineal hasta 0,6 de escala completa y curva tanh por encima,
/// para que subir la ganancia no recorte de golpe.
fn soft_limit(x: f32) -> i16 {
    const KNEE: f32 = 0.6;
    let a = x.abs();
    let y = if a <= KNEE { a } else { KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh() };
    (y.copysign(x) * 32767.0) as i16
}

/// Control automático de ganancia: lleva el nivel medio hacia -20 dBFS (RMS), solo sube
/// (hasta +30 dB), sube despacio y baja deprisa, y no amplifica el silencio.
struct Agc {
    gain: f32,
}

impl Default for Agc {
    fn default() -> Self {
        Self { gain: 1.0 }
    }
}

impl Agc {
    const TARGET_RMS: f32 = 0.1;
    const MAX_GAIN: f32 = 31.6;
    /// Por debajo de ~-48 dBFS se considera silencio: la ganancia baja a 1.
    const FLOOR_RMS: f32 = 0.004;

    fn gain_for(&mut self, pcm: &[i16]) -> f32 {
        if pcm.is_empty() {
            return self.gain;
        }
        let sum: f32 = pcm.iter().map(|&s| (f32::from(s) / 32768.0).powi(2)).sum();
        let rms = (sum / pcm.len() as f32).sqrt();
        if rms >= Self::FLOOR_RMS {
            let wanted = (Self::TARGET_RMS / rms).clamp(1.0, Self::MAX_GAIN);
            let rate = if wanted < self.gain { 0.3 } else { 0.01 };
            self.gain += (wanted - self.gain) * rate;
        } else {
            // En silencio la ganancia vuelve a 1 para no amplificar el ruido de fondo.
            self.gain += (1.0 - self.gain) * 0.2;
            // Justo 1: así el silencio no pasa muestra a muestra por el limitador.
            if self.gain < 1.0001 {
                self.gain = 1.0;
            }
        }
        self.gain
    }
}

/// Cada cuánto avanza una pista sin fuente. También es lo que puede tardar en detenerse.
const IDLE_WAIT: Duration = Duration::from_millis(100);

fn pump(
    cfg: &TrackConfig,
    producer: rtrb::Producer<EncodedAudioPacket>,
    stats: &Arc<AudioStats>,
    stop: &AtomicBool,
    tap: Option<rtrb::Producer<i16>>,
) {
    let sink = match AacSink::new(producer, stats.clone(), tap) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("pista '{}': codificador AAC: {e}", cfg.name);
            return;
        }
    };
    let mut timeline = Timeline::new(now_us(), sink);
    let mut source: Option<Open> = None;
    let mut game = GameWatcher::default();
    let gain = 10f32.powf(cfg.gain_db / 20.0);
    // Las pistas de aplicaciones y del sistema se nivelan solas: su volumen depende de
    // cuánto hayas bajado cada app en el mezclador de Windows.
    let mut agc = (cfg.kind != TrackKind::Microphone).then(Agc::default);
    let mut scaled: Vec<i16> = Vec::new();
    let mut next_open = 0;
    let mut next_check = 0;
    let mut reported = timeline::TimelineCounters::default();
    let mut warned = false;

    while !stop.load(Relaxed) {
        let now = now_us();
        if source.is_none() && now >= next_open {
            match open(cfg, &mut game) {
                Ok(o) => {
                    tracing::info!("pista '{}': capturando", cfg.name);
                    warned = false;
                    timeline.mark_discontinuity();
                    source = Some(o);
                    next_check = now + 2_000_000;
                }
                Err(e) => {
                    // Aplicación cerrada o sin dispositivo: normal, se reintenta en silencio.
                    if !std::mem::replace(&mut warned, true) {
                        tracing::info!("pista '{}': esperando fuente ({e})", cfg.name);
                    }
                    next_open = now + 2_000_000;
                }
            }
        }
        match &mut source {
            Some(o) => {
                o.capture.wait();
                let drained = o.capture.drain(|ts, pcm| {
                    let auto = agc.as_mut().map_or(1.0, |a| a.gain_for(pcm));
                    let total = gain * auto;
                    if total == 1.0 {
                        timeline.push(ts, pcm);
                    } else {
                        scaled.clear();
                        scaled.extend(pcm.iter().map(|&s| soft_limit(f32::from(s) / 32768.0 * total)));
                        timeline.push(ts, &scaled);
                    }
                });
                if drained.is_err() || (now >= next_check && changed(cfg, o, &mut game)) {
                    tracing::info!("pista '{}': fuente perdida o cambiada", cfg.name);
                    source = None;
                    next_open = now + 500_000;
                }
                next_check = if now >= next_check { now + 2_000_000 } else { next_check };
            }
            // Aplicación cerrada: solo hay que ir rellenando de silencio.
            None => thread::sleep(IDLE_WAIT),
        }
        timeline.fill_silence_until(now_us());

        let c = timeline.counters;
        stats.resyncs.fetch_add(c.resyncs - reported.resyncs, Relaxed);
        stats.slips.fetch_add(c.slips - reported.slips, Relaxed);
        reported = c;
    }
}

#[cfg(test)]
mod agc_tests {
    use super::Agc;

    fn tone(amp: f32) -> Vec<i16> {
        (0..960).map(|i| ((i as f32 * 0.3).sin() * amp * 32767.0) as i16).collect()
    }

    #[test]
    fn quiet_audio_is_raised_and_silence_is_not() {
        let mut a = Agc::default();
        let mut g = 1.0;
        for _ in 0..2000 {
            g = a.gain_for(&tone(0.01));
        }
        assert!(g > 5.0, "sube un audio flojo: {g}");
        let mut s = Agc::default();
        for _ in 0..2000 {
            g = s.gain_for(&vec![0i16; 960]);
        }
        assert!((g - 1.0).abs() < 1e-6, "no amplifica el silencio");
    }

    #[test]
    fn loud_audio_is_not_boosted() {
        let mut a = Agc::default();
        let mut g = 0.0;
        for _ in 0..500 {
            g = a.gain_for(&tone(0.9));
        }
        assert!(g <= 1.0 + 1e-6, "no sube un audio fuerte: {g}");
    }
}
