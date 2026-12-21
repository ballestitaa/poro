//! Ventana «Entrenar frase de voz»: guía 8 tomas con el micrófono, entrena el clasificador
//! lineal de `clipmachine_voice::custom` y guarda `custom_wakeword.bin` junto a `config.toml`.
//! La bandeja vigila ese archivo y reinicia el hilo de voz sola cuando cambia.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, RichText};

use clipmachine_core::TrackKind;
use clipmachine_voice::custom::{self, Report};
use clipmachine_voice::Paths;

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

enum State {
    /// Esperando a que el usuario pulse para la siguiente toma.
    Idle,
    Recording,
    Training(mpsc::Receiver<Result<Report, String>>),
    Done(Report),
}

pub struct Modal {
    paths: Paths,
    device: Option<String>,
    mic: Result<Mic, String>,
    state: State,
    takes: Vec<Vec<f32>>,
    /// Aviso o error para el usuario (toma sin voz, fallo al entrenar…).
    message: Option<(String, bool)>,
}

impl Modal {
    pub fn new(config: Option<&clipmachine_core::Config>) -> Self {
        let device = config.and_then(|c| c.tracks.iter().find(|t| t.kind == TrackKind::Microphone)).and_then(|t| t.device.clone());
        Self {
            paths: Paths::beside_exe(),
            mic: Mic::open(device.as_deref()),
            device,
            state: State::Idle,
            takes: Vec::new(),
            message: None,
        }
    }

    fn restart(&mut self) {
        self.takes.clear();
        self.message = None;
        self.state = State::Idle;
        if self.mic.is_err() {
            self.mic = Mic::open(self.device.as_deref());
        }
    }

    fn start_take(&mut self) {
        let Ok(mic) = &self.mic else { return };
        if let Ok(mut pcm) = mic.shared.pcm.lock() {
            // Se queda el último segundo de silencio como arranque de la toma.
            let excess = pcm.len().saturating_sub(PREROLL);
            pcm.drain(..excess);
        }
        mic.shared.recording.store(true, Relaxed);
        self.message = None;
        self.state = State::Recording;
    }

    /// Cierra la toma si ya hay audio suficiente; con tomas completas lanza el entrenamiento.
    fn poll_take(&mut self) {
        let (State::Recording, Ok(mic)) = (&self.state, &self.mic) else { return };
        let mut take = {
            let Ok(pcm) = mic.shared.pcm.lock() else { return };
            if pcm.len() < PREROLL + SPEAK {
                return;
            }
            pcm.clone()
        };
        mic.shared.recording.store(false, Relaxed);
        take.truncate(PREROLL + SPEAK);
        if !custom::has_voice(&take) {
            self.message = Some(("No te he oído. Acércate al micrófono y repite la toma.".into(), true));
            self.state = State::Idle;
            return;
        }
        self.takes.push(take);
        self.state = State::Idle;
        if self.takes.len() == TAKES {
            let (paths, takes) = (self.paths.clone(), std::mem::take(&mut self.takes));
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new().name("voice-train".into()).spawn(move || {
                let _ = tx.send(custom::train_custom(&paths, &takes));
            });
            self.state = State::Training(rx);
        }
    }

    fn poll_training(&mut self) {
        let State::Training(rx) = &self.state else { return };
        match rx.try_recv() {
            Ok(Ok(report)) => self.state = State::Done(report),
            Ok(Err(e)) => {
                self.message = Some((format!("No se pudo entrenar: {e}"), true));
                self.takes.clear();
                self.state = State::Idle;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.message = Some(("El entrenamiento se interrumpió.".into(), true));
                self.state = State::Idle;
            }
        }
    }

    /// Dibuja la ventana. Devuelve `false` cuando el usuario la cierra.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        self.poll_take();
        self.poll_training();
        let mut open = true;
        let mut start = false;
        let mut again = false;
        let mut reset = false;
        let custom_active = self.paths.custom_model().exists();
        egui::Window::new("Entrenar frase de voz").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label("Di la frase que quieras usar para guardar un clip (por defecto, «poro clipea eso»). Se graban 8 tomas de 2 segundos; di siempre la misma frase y con tu tono normal.");
            ui.add_space(4.0);
            let current = if custom_active { "tu frase personalizada" } else { "«poro clipea eso»" };
            ui.label(RichText::new(format!("Ahora mismo Poro escucha: {current}.")).color(MUTED).small());
            ui.add_space(10.0);
            if let Err(e) = &self.mic {
                ui.colored_label(DANGER, format!("No se pudo abrir el micrófono: {e}"));
            } else {
                match &self.state {
                    State::Idle => {
                        let label = format!("Pulsa y di tu frase — {}/{TAKES}", self.takes.len() + 1);
                        start = action_button(ui, ic::MIC, &label, 320.0, Kind::Primary).clicked();
                    }
                    State::Recording => {
                        ui.label(RichText::new("● Grabando… di tu frase ahora").color(DANGER).strong());
                        let got = self.mic.as_ref().ok().and_then(|m| m.shared.pcm.lock().ok().map(|p| p.len())).unwrap_or(0);
                        let progress = got.saturating_sub(PREROLL) as f32 / SPEAK as f32;
                        ui.add(egui::ProgressBar::new(progress.min(1.0)).desired_width(320.0));
                    }
                    State::Training(_) => {
                        ui.add(egui::Spinner::new());
                        ui.label("Entrenando…");
                    }
                    State::Done(report) => {
                        ui.colored_label(GOOD, "Listo: tu frase está activa. La bandeja la recargará en unos segundos.");
                        if report.positive_mean < 0.8 {
                            ui.colored_label(DANGER, "Las tomas se parecen poco entre sí; puede fallar. Repite en un sitio más silencioso.");
                        }
                        again = action_button(ui, ic::MIC, "Entrenar de nuevo", 220.0, Kind::Normal).clicked();
                    }
                }
                if matches!(self.state, State::Idle | State::Recording) {
                    ui.add_space(6.0);
                    let level = self.mic.as_ref().map_or(0.0, |m| m.level());
                    ui.add(egui::ProgressBar::new((level / 6000.0).sqrt().min(1.0)).desired_width(320.0).text("nivel del micrófono"));
                }
            }
            if let Some((text, is_error)) = &self.message {
                ui.add_space(6.0);
                ui.colored_label(if *is_error { DANGER } else { GOOD }, text);
            }
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(6.0);
            ui.add_enabled_ui(custom_active && !matches!(self.state, State::Training(_) | State::Recording), |ui| {
                reset = ui.button("Volver a «poro clipea eso»").clicked();
            });
        });
        if start {
            self.start_take();
        }
        if again {
            self.restart();
        }
        if reset {
            match custom::remove_custom(&self.paths) {
                Ok(()) => self.message = Some(("Vuelves a «poro clipea eso».".into(), false)),
                Err(e) => self.message = Some((format!("No se pudo borrar la frase personalizada: {e}"), true)),
            }
            self.takes.clear();
            self.state = State::Idle;
        }
        // La ventana pide repintados mientras graba, entrena o espera.
        ctx.request_repaint_after(Duration::from_millis(50));
        // Al cerrar la ventana se suelta el micrófono, aunque haya una toma a medias.
        open
    }
}
