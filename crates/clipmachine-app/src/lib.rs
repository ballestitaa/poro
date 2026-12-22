//! Orquestación: hilo de captura/encode, coordinador del ring buffer y muxer.

mod coordinator;
mod cursor;
mod pipeline;
mod stats;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use clipmachine_audio::{spawn_track, spawn_track_tapped, TrackHandle};
use clipmachine_core::{now_us, Config, ConfigError, TrackConfig, TrackKind, MAX_TRACKS};
use clipmachine_voice::VoiceHandle;
use clipmachine_muxer::{ClipMetadata, MuxError};

pub use stats::{Latency, Stats, StatsSnapshot};

#[derive(Debug, thiserror::Error)]
pub enum RecorderError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Graphics(#[from] clipmachine_capture::GraphicsError),
    #[error(transparent)]
    Capture(#[from] clipmachine_capture::CaptureError),
    #[error(transparent)]
    Encoder(#[from] clipmachine_nvenc::EncoderError),
    #[error(transparent)]
    Mux(#[from] MuxError),
    #[error("no existe la pista '{0}'")]
    NoSuchTrack(String),
    #[error("el buffer todavía no tiene vídeo")]
    Empty,
    #[error("el grabador está detenido")]
    Stopped,
}

/// Resultado pendiente de un `dump_clip`.
pub struct ClipHandle(Receiver<Result<ClipMetadata, RecorderError>>);

impl ClipHandle {
    pub fn wait(self) -> Result<ClipMetadata, RecorderError> {
        self.0.recv().unwrap_or(Err(RecorderError::Stopped))
    }

    /// `None` mientras el muxer sigue trabajando.
    pub fn try_wait(&self) -> Option<Result<ClipMetadata, RecorderError>> {
        match self.0.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(RecorderError::Stopped)),
        }
    }
}

/// Cola SPSC por pista: ~5 s de paquetes AAC.
const AUDIO_QUEUE: usize = 256;

struct TrackState {
    config: Config,
    path: Option<PathBuf>,
    running: Vec<(String, TrackHandle)>,
}

pub struct Recorder {
    commands: Sender<coordinator::Command>,
    tracks: Mutex<TrackState>,
    stop: Arc<AtomicBool>,
    inject_device_lost: Arc<AtomicBool>,
    stats: Arc<Stats>,
    canvas: (u32, u32),
    capture: Option<JoinHandle<()>>,
    coordinator: Option<JoinHandle<()>>,
    voice: Option<VoiceHandle>,
}

/// `true` si la pista graba la aplicación de Discord (también PTB y Canary).
fn is_discord(track: &TrackConfig) -> bool {
    track.kind == TrackKind::Process && track.process.as_deref().is_some_and(|p| p.to_ascii_lowercase().starts_with("discord"))
}

impl Recorder {
    /// Arranca los hilos; devuelve error si el pipeline GPU no puede construirse.
    pub fn start(config: Config) -> Result<Self, RecorderError> {
        Self::start_with_voice(config, None)
    }

    /// Como `start`; con `on_voice` y `config.voice.enabled` escucha la frase en el PCM
    /// de la primera pista de micrófono (sin abrir otro stream) y llama a `on_voice`.
    pub fn start_with_voice(
        config: Config,
        on_voice: Option<clipmachine_voice::OnTrigger>,
    ) -> Result<Self, RecorderError> {
        config.validate()?;
        clipmachine_capture::init_process_dpi_awareness();
        let stats = Arc::new(Stats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let inject = Arc::new(AtomicBool::new(false));
        // ~2 s de paquetes a 60 fps.
        let (producer, consumer) = rtrb::RingBuffer::new(128);
        let (commands, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        config.validate_tracks()?;

        let args = pipeline::Args {
            config: config.clone(),
            packets: producer,
            stats: stats.clone(),
            stop: stop.clone(),
            inject_device_lost: inject.clone(),
            ready: ready_tx,
        };
        let capture = thread::Builder::new()
            .name("video-capture-encode".into())
            .spawn(move || pipeline::run(args))
            .expect("spawn");
        let canvas = match ready_rx.recv() {
            Ok(Ok(canvas)) => canvas,
            failed => {
                let _ = capture.join();
                return Err(match failed {
                    Ok(Err(e)) => e,
                    _ => RecorderError::Stopped,
                });
            }
        };
        let window_us = u64::from(config.buffer_seconds) * 1_000_000;
        let coord_stats = stats.clone();
        let mut running = Vec::new();
        let mut queues = Vec::new();
        let mut voice = None;
        // La pista de Discord se copia también al detector para descartar su fuga por el micro.
        let listens = on_voice.is_some() && config.voice.enabled && config.tracks.iter().any(|t| t.kind == TrackKind::Microphone);
        let discord = config.tracks.iter().position(|t| listens && is_discord(t));
        let (mut discord_tx, mut discord_rx) = match discord {
            Some(_) => {
                let (tx, rx) = rtrb::RingBuffer::new(clipmachine_voice::TAP_SAMPLES);
                (Some(tx), Some(rx))
            }
            None => (None, None),
        };
        for (index, track) in config.tracks.iter().enumerate() {
            let (tx, rx) = rtrb::RingBuffer::new(AUDIO_QUEUE);
            let mut tap = None;
            if let Some(on_voice) = on_voice.as_ref().filter(|_| config.voice.enabled && voice.is_none()) {
                if track.kind == TrackKind::Microphone {
                    let (tap_tx, tap_rx) = rtrb::RingBuffer::new(clipmachine_voice::TAP_SAMPLES);
                    voice = Some(clipmachine_voice::spawn(clipmachine_voice::Paths::beside_exe(), tap_rx, discord_rx.take(), on_voice.clone(), config.voice.threshold, config.voice.save_doubts));
                    tap = Some(tap_tx);
                }
            }
            if Some(index) == discord {
                tap = discord_tx.take();
            }
            running.push((track.name.clone(), spawn_track_tapped(track.clone(), tx, stats.audio.clone(), tap)));
            queues.push((track.name.clone(), rx));
        }
        if on_voice.is_some() && config.voice.enabled && voice.is_none() {
            tracing::warn!("voz: no hay pista de micrófono en `tracks`; el trigger de voz queda desactivado");
        }
        let coordinator = thread::Builder::new()
            .name("buffer-coordinator".into())
            .spawn(move || coordinator::run(consumer, queues, command_rx, window_us, canvas, coord_stats))
            .expect("spawn");
        Ok(Self {
            commands,
            tracks: Mutex::new(TrackState { config, path: None, running }),
            stop,
            inject_device_lost: inject,
            stats,
            canvas,
            capture: Some(capture),
            coordinator: Some(coordinator),
            voice,
        })
    }

    /// Exporta los últimos `seconds_back` segundos. Retorna de inmediato: la captura
    /// no se bloquea y la escritura ocurre en un hilo de baja prioridad. El clip
    /// empieza en el IDR anterior, así que puede durar hasta ~1 s más.
    pub fn dump_clip(&self, seconds_back: f64, output_path: impl Into<PathBuf>) -> ClipHandle {
        let (reply, rx) = mpsc::channel();
        let dump = coordinator::Dump {
            end_us: now_us(),
            duration_us: (seconds_back.max(0.0) * 1e6) as u64,
            path: output_path.into(),
            reply,
        };
        if let Err(mpsc::SendError(coordinator::Command::Dump(d))) = self.commands.send(coordinator::Command::Dump(dump)) {
            let _ = d.reply.send(Err(RecorderError::Stopped));
        }
        ClipHandle(rx)
    }

    /// Pistas de audio actuales, en el orden en que se muxean.
    pub fn list_tracks(&self) -> Vec<TrackConfig> {
        self.tracks.lock().expect("tracks").config.tracks.clone()
    }

    /// Añade una pista en caliente. Si la app objetivo no está abierta, la pista
    /// espera en silencio y empieza a grabar cuando aparezca.
    pub fn add_track(&self, track: TrackConfig) -> Result<(), RecorderError> {
        let mut state = self.tracks.lock().expect("tracks");
        track.validate()?;
        if state.config.tracks.len() >= MAX_TRACKS {
            return Err(ConfigError(format!("máximo {MAX_TRACKS} pistas")).into());
        }
        if state.config.tracks.iter().any(|t| t.name.eq_ignore_ascii_case(&track.name)) {
            return Err(ConfigError(format!("pista duplicada: '{}'", track.name)).into());
        }
        let (tx, rx) = rtrb::RingBuffer::new(AUDIO_QUEUE);
        self.commands
            .send(coordinator::Command::AddTrack(track.name.clone(), rx))
            .map_err(|_| RecorderError::Stopped)?;
        state.running.push((track.name.clone(), spawn_track(track.clone(), tx, self.stats.audio.clone())));
        state.config.tracks.push(track);
        Self::persist(&state)
    }

    /// Quita una pista; su audio desaparece también de los clips siguientes.
    pub fn remove_track(&self, name: &str) -> Result<(), RecorderError> {
        let mut state = self.tracks.lock().expect("tracks");
        let i = state
            .config
            .tracks
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| RecorderError::NoSuchTrack(name.into()))?;
        let removed = state.config.tracks.remove(i);
        // Soltar el handle detiene y espera al hilo.
        state.running.retain(|(n, _)| *n != removed.name);
        let _ = self.commands.send(coordinator::Command::RemoveTrack(removed.name));
        Self::persist(&state)
    }

    /// Configuración actual (incluye las pistas vigentes).
    pub fn config(&self) -> Config {
        self.tracks.lock().expect("tracks").config.clone()
    }

    /// Guarda la configuración en `path` ahora y tras cada `add_track`/`remove_track`.
    pub fn save_config_to(&self, path: impl AsRef<Path>) -> Result<(), RecorderError> {
        let mut state = self.tracks.lock().expect("tracks");
        state.path = Some(path.as_ref().to_path_buf());
        Self::persist(&state)
    }

    fn persist(state: &TrackState) -> Result<(), RecorderError> {
        match &state.path {
            Some(path) => Ok(state.config.save(path)?),
            None => Ok(()),
        }
    }

    /// Ancho y alto del vídeo codificado.
    pub fn canvas(&self) -> (u32, u32) {
        self.canvas
    }

    pub fn stats(&self) -> StatsSnapshot {
        self.stats.snapshot()
    }

    /// `false` si el hilo de captura terminó (error irrecuperable).
    pub fn is_capturing(&self) -> bool {
        self.capture.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// Fuerza la reconstrucción completa del pipeline GPU, como ante un TDR.
    pub fn simulate_device_lost(&self) {
        self.inject_device_lost.store(true, Ordering::Relaxed);
    }

    /// Detiene la captura y espera a que terminen los clips en curso.
    pub fn stop(mut self) -> StatsSnapshot {
        self.shutdown();
        self.stats.snapshot()
    }

    /// Cambia el umbral de la voz sin reiniciar nada.
    pub fn set_voice_threshold(&self, threshold: f32) {
        if let Some(v) = &self.voice {
            v.set_threshold(threshold);
        }
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.capture.take() {
            let _ = h.join();
        }
        self.tracks.lock().expect("tracks").running.clear();
        self.voice = None;
        // Cerrar el canal de comandos termina el coordinador.
        let (dead, _) = mpsc::channel();
        self.commands = dead;
        if let Some(h) = self.coordinator.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shutdown();
    }
}
