//! Trigger de voz: reutiliza el PCM del micro que ya captura la pista de audio y
//! busca una frase en español con Vosk (offline). Hilo de baja prioridad.

mod gate;
mod vosk;

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

pub use gate::Gate;

/// Capacidad de la cola de PCM del micro (estéreo i16, 48 kHz): ~2 s.
pub const TAP_SAMPLES: usize = 48_000 * 2 * 2;

pub struct VoiceHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Drop for VoiceHandle {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Comprueba que `libvosk.dll` y el modelo se pueden cargar.
pub fn check(phrase: &str) -> Result<(), String> {
    vosk::Recognizer::new(phrase).map(drop)
}

/// Arranca el hilo. `on_trigger` se llama como mucho una vez por `cooldown`.
pub fn spawn(
    phrase: String,
    cooldown: Duration,
    tap: rtrb::Consumer<i16>,
    on_trigger: Arc<dyn Fn() + Send + Sync>,
) -> VoiceHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let join = thread::Builder::new()
        .name("voice-trigger".into())
        .spawn(move || run(&phrase, cooldown, tap, on_trigger, &flag))
        .expect("spawn");
    VoiceHandle { stop, join: Some(join) }
}

fn run(
    phrase: &str,
    cooldown: Duration,
    mut tap: rtrb::Consumer<i16>,
    on_trigger: Arc<dyn Fn() + Send + Sync>,
    stop: &AtomicBool,
) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut recognizer = match vosk::Recognizer::new(phrase) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("voz: {e}; el trigger de voz queda desactivado");
            return;
        }
    };
    tracing::info!("voz: escuchando '{phrase}'");
    let mut gate = Gate::new();
    let mut blocks = Vec::new();
    // Instante del último clip disparado por voz. Una frase que no llega a disparar (el
    // reconocimiento falló o se descartó) no cuenta: se puede repetir sin esperar.
    let mut last: Option<Instant> = None;
    let mut scratch = Vec::new();
    let mut was_open = false;
    while !stop.load(Relaxed) {
        let n = tap.slots();
        if n == 0 {
            thread::sleep(Duration::from_millis(25));
            continue;
        }
        scratch.clear();
        if let Ok(chunk) = tap.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            scratch.extend_from_slice(a);
            scratch.extend_from_slice(b);
            chunk.commit_all();
        }
        blocks.clear();
        gate.push(&scratch, &mut blocks);
        if gate.is_open() != was_open {
            was_open = gate.is_open();
            if was_open {
                tracing::info!("voz: sonido detectado en el micro");
            }
        }
        for block in blocks.drain(..) {
            if recognizer.feed(&block) {
                if last.is_none_or(|t| t.elapsed() >= cooldown) {
                    last = Some(Instant::now());
                    tracing::info!("voz: '{phrase}' detectado");
                    on_trigger();
                } else {
                    tracing::info!("voz: '{phrase}' dentro del tiempo de espera, no hace nada");
                }
            }
        }
    }
}
