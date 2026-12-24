//! Decodificación AAC de las pistas, onda para dibujar y salida de audio con mezcla en vivo.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{CodecParameters, DecoderOptions, CODEC_TYPE_AAC};
use symphonia::core::formats::Packet;

pub const RATE: u32 = 48_000;
const FRAME: u64 = 1024;
/// Columnas de la onda precalculada.
pub const PEAK_BINS: usize = 1600;

/// Pista decodificada: PCM f32 estéreo intercalado a 48 kHz y su onda.
pub struct Track {
    pub name: String,
    pub pcm: Vec<f32>,
    pub peaks: Vec<f32>,
}

/// Decodifica paquetes AAC-LC crudos. Un paquete que no se pueda decodificar queda en silencio.
pub fn decode(packets: &[Vec<u8>]) -> Result<Vec<f32>, String> {
    let mut params = CodecParameters::new();
    params
        .for_codec(CODEC_TYPE_AAC)
        .with_sample_rate(RATE)
        .with_channels(Channels::FRONT_LEFT | Channels::FRONT_RIGHT)
        .with_extra_data(Box::new([0x11, 0x90]));
    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| format!("decodificador AAC: {e}"))?;
    let mut out = Vec::with_capacity(packets.len() * FRAME as usize * 2);
    for (i, data) in packets.iter().enumerate() {
        let packet = Packet::new_from_slice(0, i as u64 * FRAME, FRAME, data);
        let before = out.len();
        if let Ok(buf) = decoder.decode(&packet) {
            let spec = *buf.spec();
            let channels = spec.channels.count();
            let mut samples = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
            samples.copy_interleaved_ref(buf);
            match channels {
                2 => out.extend_from_slice(samples.samples()),
                1 => out.extend(samples.samples().iter().flat_map(|&s| [s, s])),
                n => out.extend(samples.samples().chunks(n).flat_map(|f| [f[0], f[1]])),
            }
        }
        if out.len() == before {
            out.resize(before + FRAME as usize * 2, 0.0);
        }
    }
    Ok(out)
}

pub fn peaks(pcm: &[f32]) -> Vec<f32> {
    let frames = pcm.len() / 2;
    let mut out = vec![0.0f32; PEAK_BINS];
    if frames == 0 {
        return out;
    }
    for (i, f) in pcm.as_chunks::<2>().0.iter().enumerate() {
        let bin = (i * PEAK_BINS / frames).min(PEAK_BINS - 1);
        out[bin] = out[bin].max(f[0].abs()).max(f[1].abs());
    }
    out
}

/// Limitador suave compartido por la reproducción y la exportación.
pub fn soft_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.6;
    let a = x.abs();
    let y = if a <= KNEE { a } else { KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh() };
    y.copysign(x)
}

/// Ganancia lineal a partir de dB; por debajo de -60 dB es silencio.
pub fn db_to_gain(db: f32) -> f32 {
    if db <= -60.0 { 0.0 } else { 10f32.powf(db / 20.0) }
}

/// Estado compartido entre la interfaz y la salida de audio.
pub struct Shared {
    pub tracks: Vec<Vec<f32>>,
    /// Ganancia efectiva (ya con mute/solo) de cada pista, bits de f32.
    gains: Vec<AtomicU32>,
    /// Volumen general de escucha (bits de f32); no afecta a lo que se exporta.
    master: AtomicU32,
    /// Posición en fotogramas de audio.
    pos: AtomicU64,
    seek: AtomicI64,
    pub playing: AtomicBool,
    pub frames: u64,
}

impl Shared {
    pub fn new(tracks: Vec<Vec<f32>>) -> Arc<Self> {
        let frames = tracks.iter().map(|t| t.len() as u64 / 2).max().unwrap_or(0);
        let gains = tracks.iter().map(|_| AtomicU32::new(1.0f32.to_bits())).collect();
        Arc::new(Self { tracks, gains, master: AtomicU32::new(1.0f32.to_bits()), pos: AtomicU64::new(0), seek: AtomicI64::new(-1), playing: AtomicBool::new(false), frames })
    }

    pub fn set_gain(&self, track: usize, gain: f32) {
        self.gains[track].store(gain.to_bits(), Relaxed);
    }

    pub fn set_master(&self, volume: f32) {
        self.master.store(volume.to_bits(), Relaxed);
    }

    pub fn position_us(&self) -> u64 {
        let req = self.seek.load(Relaxed);
        let frames = if req >= 0 { req as u64 } else { self.pos.load(Relaxed) };
        frames * 1_000_000 / u64::from(RATE)
    }

    pub fn seek_us(&self, us: u64) {
        let f = (us * u64::from(RATE) / 1_000_000).min(self.frames) as i64;
        self.seek.store(f, Relaxed);
    }

    /// Avanza el reloj a mano (solo cuando no hay dispositivo de audio).
    pub fn advance_us(&self, us: u64) {
        if self.playing.load(Relaxed) {
            let next = self.position_us() + us;
            if next * u64::from(RATE) / 1_000_000 >= self.frames {
                self.playing.store(false, Relaxed);
            }
            self.seek_us(next);
        }
    }

    pub fn finished(&self) -> bool {
        self.pos.load(Relaxed) >= self.frames && self.seek.load(Relaxed) < 0
    }

    /// Mezcla `n` fotogramas de salida a `out_rate`, empezando en `fpos`.
    fn fill(&self, out: &mut [f32], channels: usize, out_rate: u32, fpos: &mut f64) {
        let step = f64::from(RATE) / f64::from(out_rate);
        let gains: Vec<f32> = self.gains.iter().map(|g| f32::from_bits(g.load(Relaxed))).collect();
        let master = f32::from_bits(self.master.load(Relaxed));
        for frame in out.chunks_mut(channels) {
            let (mut l, mut r) = (0.0f32, 0.0f32);
            let i = *fpos as usize;
            if (i as u64) < self.frames {
                let frac = (*fpos - i as f64) as f32;
                for (t, g) in self.tracks.iter().zip(&gains) {
                    if *g == 0.0 || i * 2 + 1 >= t.len() {
                        continue;
                    }
                    let (l1, r1) = (t[i * 2], t[i * 2 + 1]);
                    let (l2, r2) = if i * 2 + 3 < t.len() { (t[i * 2 + 2], t[i * 2 + 3]) } else { (l1, r1) };
                    l += (l1 + (l2 - l1) * frac) * g;
                    r += (r1 + (r2 - r1) * frac) * g;
                }
                *fpos += step;
            } else {
                self.playing.store(false, Relaxed);
            }
            let (l, r) = (soft_limit(l) * master, soft_limit(r) * master);
            match channels {
                1 => frame[0] = (l + r) * 0.5,
                _ => {
                    frame[0] = l;
                    frame[1] = r;
                    frame[2..].iter_mut().for_each(|s| *s = 0.0);
                }
            }
        }
    }
}

/// Salida de audio. Si no hay dispositivo, el reloj lo lleva la interfaz.
pub struct Output {
    _stream: Option<cpal::Stream>,
    pub error: Option<String>,
}

impl Output {
    pub fn start(shared: Arc<Shared>) -> Self {
        match Self::open(shared) {
            Ok(stream) => Self { _stream: Some(stream), error: None },
            Err(e) => Self { _stream: None, error: Some(e) },
        }
    }

    fn open(shared: Arc<Shared>) -> Result<cpal::Stream, String> {
        let device = cpal::default_host().default_output_device().ok_or("no hay dispositivo de salida de audio")?;
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        if config.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!("formato de salida no soportado: {:?}", config.sample_format()));
        }
        let channels = config.channels() as usize;
        let rate = config.sample_rate().0;
        let mut fpos = 0.0f64;
        let stream = device
            .build_output_stream(
                &config.into(),
                move |out: &mut [f32], _| {
                    let req = shared.seek.swap(-1, Relaxed);
                    if req >= 0 {
                        fpos = req as f64;
                    }
                    if shared.playing.load(Relaxed) {
                        shared.fill(out, channels, rate, &mut fpos);
                    } else {
                        out.fill(0.0);
                    }
                    shared.pos.store(fpos as u64, Relaxed);
                },
                |e| tracing::warn!("audio: {e}"),
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(stream)
    }
}

/// Mezcla las pistas con sus ganancias a PCM i16 estéreo (para exportar).
pub fn mix_i16(tracks: &[Vec<f32>], gains: &[f32]) -> Vec<i16> {
    let frames = tracks.iter().map(|t| t.len() / 2).max().unwrap_or(0);
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames * 2 {
        let s: f32 = tracks.iter().zip(gains).map(|(t, g)| t.get(i).copied().unwrap_or(0.0) * g).sum();
        out.push((soft_limit(s) * 32767.0) as i16);
    }
    out
}

/// Una sola pista con su ganancia a PCM i16.
pub fn scale_i16(track: &[f32], gain: f32) -> Vec<i16> {
    track.iter().map(|&s| (soft_limit(s * gain) * 32767.0) as i16).collect()
}
