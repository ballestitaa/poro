//! Fuga de los cascos al micro: si lo que ha disparado el detector sube y baja de volumen a la
//! vez que la pista de Discord, es la voz de un amigo colándose y no se guarda el clip. Tu
//! propia voz no suena en tu Discord, así que aunque hables encima de ellos la forma del micro
//! deja de parecerse a la de Discord.

/// Tramo de 10 ms a 16 kHz.
const HOP: usize = 160;
/// Tramos del micro que se comparan: el último segundo y medio, donde está la frase.
const WINDOW: usize = 150;
/// Desfase que se prueba entre las dos pistas, en tramos. Positivo: el micro va por detrás de
/// Discord (lo normal en una fuga); el margen negativo cubre lo que no coincidan las pistas.
const LAG_MIN: isize = -20;
const LAG_MAX: isize = 40;
/// Audio de referencia que hay que conservar.
const KEEP: usize = (WINDOW + LAG_MAX as usize + 10) * HOP;
/// Parecido mínimo (correlación de Pearson) para dar el disparo por fuga.
const MIN_CORRELATION: f32 = 0.75;
/// Por debajo de este volumen (RMS en escala i16) Discord está callado.
const MIN_REFERENCE_RMS: f32 = 100.0;

/// Últimos segundos del micro y de Discord, mono a 16 kHz.
#[derive(Default)]
pub struct Bleed {
    mic: Vec<f32>,
    reference: Vec<f32>,
}

fn keep_tail(buffer: &mut Vec<f32>, samples: &[f32]) {
    buffer.extend_from_slice(samples);
    let excess = buffer.len().saturating_sub(KEEP);
    buffer.drain(..excess);
}

/// Volumen de cada tramo de 10 ms, alineado con el final del audio (el último es el más nuevo).
fn envelope(pcm: &[f32]) -> Vec<f32> {
    pcm[pcm.len() % HOP..].as_chunks::<HOP>().0.iter().map(|b| crate::custom::rms(b)).collect()
}

fn pearson(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len() as f32;
    let (mean_a, mean_b) = (a.iter().sum::<f32>() / n, b.iter().sum::<f32>() / n);
    let (mut ab, mut aa, mut bb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x - mean_a, y - mean_b);
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    let norm = (aa * bb).sqrt();
    if norm > 0.0 {
        ab / norm
    } else {
        0.0
    }
}

impl Bleed {
    pub fn push_mic(&mut self, samples: &[f32]) {
        keep_tail(&mut self.mic, samples);
    }

    pub fn push_reference(&mut self, samples: &[f32]) {
        keep_tail(&mut self.reference, samples);
    }

    /// Olvida la referencia (la pista dejó de entregar audio).
    pub fn clear_reference(&mut self) {
        self.reference.clear();
    }

    /// Mayor parecido entre el volumen reciente del micro y el de Discord en los desfases
    /// probados; 0 si no hay audio suficiente o Discord estaba callado.
    pub fn similarity(&self) -> f32 {
        let (mic, reference) = (envelope(&self.mic), envelope(&self.reference));
        if mic.len() < WINDOW {
            return 0.0;
        }
        let mic = &mic[mic.len() - WINDOW..];
        (LAG_MIN..=LAG_MAX)
            .filter_map(|lag| {
                // La ventana de referencia termina `lag` tramos antes que la del micro. Con
                // desfase negativo se recorta la del micro por el final.
                let skip = (-lag).max(0) as usize;
                let end = reference.len().checked_sub(lag.max(0) as usize)?;
                let mic = &mic[..WINDOW - skip];
                let window = &reference[end.checked_sub(mic.len())?..end];
                let loud = (window.iter().map(|v| v * v).sum::<f32>() / window.len() as f32).sqrt();
                (loud >= MIN_REFERENCE_RMS).then(|| pearson(mic, window))
            })
            .fold(0.0, f32::max)
    }

    /// `true` si el disparo parece la voz de Discord colándose por el micro.
    pub fn is_bleed(&self) -> bool {
        self.similarity() >= MIN_CORRELATION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audio con sílabas: tramos de volumen pseudoaleatorio de 100 ms.
    fn speech(seed: u32, samples: usize) -> Vec<f32> {
        let mut s = seed;
        let mut level = 0.0;
        (0..samples)
            .map(|i| {
                if i % 1600 == 0 {
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    level = (s % 5000) as f32;
                }
                if i % 2 == 0 { level } else { -level }
            })
            .collect()
    }

    fn filled(mic: &[f32], reference: &[f32]) -> Bleed {
        let mut b = Bleed::default();
        b.push_mic(mic);
        b.push_reference(reference);
        b
    }

    #[test]
    fn a_quieter_delayed_copy_of_discord_is_bleed() {
        let friend = speech(7, 48_000);
        for delay in [0usize, 800, 4000] {
            let mut mic = vec![20.0; delay];
            mic.extend(friend[..friend.len() - delay].iter().map(|v| v * 0.1 + 20.0));
            let b = filled(&mic, &friend);
            assert!(b.is_bleed(), "desfase {delay}: {}", b.similarity());
        }
    }

    #[test]
    fn your_own_voice_over_discord_is_not_bleed() {
        let friend = speech(7, 48_000);
        let me = speech(991, 48_000);
        let mic: Vec<f32> = me.iter().zip(&friend).map(|(m, f)| m + f * 0.1).collect();
        let b = filled(&mic, &friend);
        assert!(!b.is_bleed(), "{}", b.similarity());
    }

    #[test]
    fn silent_or_missing_discord_never_blocks() {
        let me = speech(991, 48_000);
        assert!(!filled(&me, &vec![0.0; 48_000]).is_bleed());
        assert!(!filled(&me, &[]).is_bleed());
    }
}
