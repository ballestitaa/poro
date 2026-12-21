//! Convierte el PCM del micro (estéreo i16, 48 kHz) a mono 16 kHz y solo deja pasar
//! los tramos con voz. Mientras nadie habla no llega nada al reconocedor: así su
//! coste en reposo es cero.

use std::collections::VecDeque;

/// 20 ms a 16 kHz.
pub const CHUNK: usize = 320;
/// Audio previo al inicio de la voz que se conserva para no cortar la primera palabra.
const PREROLL_CHUNKS: usize = 15;
/// Silencio que se sigue enviando tras la voz para que el reconocedor cierre la frase.
const HANGOVER_CHUNKS: usize = 40;
/// Suelo absoluto del umbral (RMS sobre 32768): ~ -46 dBFS.
const MIN_THRESHOLD: f32 = 100.0;
/// Nivel RMS al que se lleva la voz antes de dársela al reconocedor (~ -21 dBFS). Los
/// micrófonos flojos (portátiles, USB baratos) dan voz a -40 dBFS y Vosk falla con ella.
const TARGET_RMS: f32 = 3000.0;
/// Ganancia máxima (+26 dB).
const MAX_GAIN: f32 = 20.0;

#[derive(Default)]
pub struct Gate {
    /// Muestras mono de 16 kHz pendientes de completar un bloque.
    pending: Vec<i16>,
    /// Acumulador de la decimación 48 -> 16 kHz (suma de hasta 6 muestras).
    acc: i32,
    acc_n: u32,
    preroll: VecDeque<Vec<i16>>,
    speaking: bool,
    quiet_run: usize,
    noise: f32,
    /// Nivel RMS medio de la voz reciente (media móvil sobre los trozos con voz).
    speech: f32,
}

impl Gate {
    pub fn new() -> Self {
        Self { noise: 30.0, speech: TARGET_RMS, ..Self::default() }
    }

    /// Hay voz pasando al reconocedor ahora mismo.
    pub fn is_open(&self) -> bool {
        self.speaking
    }

    /// Procesa PCM estéreo intercalado a 48 kHz. Devuelve los bloques de 16 kHz mono
    /// que deben enviarse al reconocedor (vacío mientras no haya voz).
    pub fn push(&mut self, stereo_48k: &[i16], out: &mut Vec<Vec<i16>>) {
        for frame in stereo_48k.as_chunks::<2>().0 {
            self.acc += i32::from(frame[0]) + i32::from(frame[1]);
            self.acc_n += 1;
            if self.acc_n == 3 {
                self.pending.push((self.acc / 6) as i16);
                self.acc = 0;
                self.acc_n = 0;
                if self.pending.len() == CHUNK {
                    let chunk = std::mem::replace(&mut self.pending, Vec::with_capacity(CHUNK));
                    self.chunk(chunk, out);
                }
            }
        }
    }

    fn chunk(&mut self, chunk: Vec<i16>, out: &mut Vec<Vec<i16>>) {
        let rms = (chunk.iter().map(|&s| f32::from(s) * f32::from(s)).sum::<f32>() / CHUNK as f32).sqrt();
        let loud = rms > (self.noise * 4.0).max(MIN_THRESHOLD);
        if !loud {
            self.noise += (rms - self.noise) * 0.02;
        }
        if loud {
            self.speech += (rms - self.speech) * 0.1;
        }
        let gain = (TARGET_RMS / self.speech.max(1.0)).clamp(1.0, MAX_GAIN);
        let boost = |c: &mut Vec<i16>| {
            if gain > 1.01 {
                for s in c.iter_mut() {
                    *s = (f32::from(*s) * gain).clamp(-32768.0, 32767.0) as i16;
                }
            }
        };
        let mut chunk = chunk;
        if self.speaking {
            boost(&mut chunk);
            self.quiet_run = if loud { 0 } else { self.quiet_run + 1 };
            out.push(chunk);
            if self.quiet_run >= HANGOVER_CHUNKS {
                self.speaking = false;
            }
        } else if loud {
            self.speaking = true;
            self.quiet_run = 0;
            for mut p in self.preroll.drain(..) {
                boost(&mut p);
                out.push(p);
            }
            boost(&mut chunk);
            out.push(chunk);
        } else {
            if self.preroll.len() == PREROLL_CHUNKS {
                self.preroll.pop_front();
            }
            self.preroll.push_back(chunk);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(samples: usize, amp: i16) -> Vec<i16> {
        (0..samples * 3 * 2).map(|i| if (i / 2) % 6 < 3 { amp } else { -amp }).collect()
    }

    #[test]
    fn silence_is_not_forwarded() {
        let mut g = Gate::new();
        let mut out = Vec::new();
        for _ in 0..100 {
            g.push(&stereo(CHUNK, 5), &mut out);
        }
        assert!(out.is_empty());
    }

    #[test]
    fn speech_comes_with_preroll_and_hangover_then_stops() {
        let mut g = Gate::new();
        let mut out = Vec::new();
        for _ in 0..30 {
            g.push(&stereo(CHUNK, 5), &mut out);
        }
        for _ in 0..10 {
            g.push(&stereo(CHUNK, 8000), &mut out);
        }
        assert_eq!(out.len(), PREROLL_CHUNKS + 10, "preroll + voz");
        out.clear();
        for _ in 0..100 {
            g.push(&stereo(CHUNK, 5), &mut out);
        }
        assert_eq!(out.len(), HANGOVER_CHUNKS, "cola de silencio y luego nada");
    }

    #[test]
    fn quiet_voice_is_raised_before_recognition() {
        let mut g = Gate::new();
        let mut out = Vec::new();
        for _ in 0..30 {
            g.push(&stereo(CHUNK, 3), &mut out);
        }
        for _ in 0..60 {
            g.push(&stereo(CHUNK, 400), &mut out);
        }
        let last = out.last().unwrap();
        let rms = (last.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>() / last.len() as f32).sqrt();
        assert!(rms > 2000.0, "la voz flojita sube de nivel: {rms}");
    }

    #[test]
    fn output_is_mono_16k_blocks() {
        let mut g = Gate::new();
        let mut out = Vec::new();
        g.push(&stereo(CHUNK * 2 + 7, 9000), &mut out);
        assert!(out.iter().all(|c| c.len() == CHUNK));
        assert_eq!(out.len(), 2);
    }
}
