//! Exporta una copia del clip con las ganancias del editor: el vídeo se copia tal cual (sin
//! recodificar) y el audio se mezcla/recodifica a AAC.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Arc;

use clipmachine_audio::AacEncoder;
use clipmachine_core::{AudioClipTrack, ClipSnapshot, EncodedAudioPacket, EncodedVideoPacket};
use clipmachine_muxer::{ClipMuxer, Mp4Muxer};

use crate::audio::{mix_i16, scale_i16, RATE};
use crate::mp4::{Mp4Clip, VideoSample};

const FRAME: usize = 1024;

fn encode(name: &str, pcm: &[i16]) -> Result<AudioClipTrack, String> {
    let mut encoder = AacEncoder::new().map_err(|e| format!("codificador AAC: {e}"))?;
    let mut packets = Vec::new();
    let mut frame = vec![0i16; FRAME * 2];
    for chunk in pcm.chunks(FRAME * 2) {
        frame[..chunk.len()].copy_from_slice(chunk);
        frame[chunk.len()..].fill(0);
        let silent = frame.iter().all(|&s| s == 0);
        for payload in encoder.encode(&frame).map_err(|e| format!("codificando '{name}': {e}"))? {
            packets.push(EncodedAudioPacket {
                pts_us: (packets.len() as u64) * FRAME as u64 * 1_000_000 / u64::from(RATE),
                sample_count: FRAME as u32,
                sample_rate: RATE,
                silent,
                payload: Arc::from(payload),
            });
        }
    }
    Ok(AudioClipTrack { name: name.to_string(), packets })
}

/// Fotogramas que entran en el recorte `[start_us, end_us)` y el instante en que empieza de
/// verdad: como el vídeo no se recodifica, el principio retrocede hasta el fotograma clave
/// anterior (hay uno cada segundo).
pub fn cut_range(video: &[VideoSample], start_us: u64, end_us: u64) -> (std::ops::Range<usize>, u64) {
    let first = video.iter().rposition(|s| s.key && s.pts_us <= start_us).unwrap_or(0);
    let end = video.iter().position(|s| s.pts_us >= end_us).unwrap_or(video.len());
    let origin = video.get(first).map_or(0, |s| s.pts_us);
    (first..end.max(first), origin)
}

/// El trozo de PCM estéreo entre dos instantes.
fn slice_pcm(track: &[f32], from_us: u64, to_us: u64) -> &[f32] {
    let at = |us: u64| (us.saturating_mul(u64::from(RATE)) / 1_000_000).saturating_mul(2).min(track.len() as u64) as usize;
    &track[at(from_us)..at(to_us).max(at(from_us))]
}

/// `range` es el recorte (inicio y fin en µs; `(0, u64::MAX)` es el clip entero).
/// `gains[i]` es la ganancia efectiva de la pista `i` (0 si está silenciada).
#[allow(clippy::too_many_arguments)]
pub fn export(
    clip: &Mp4Clip,
    names: &[String],
    tracks: &[Vec<f32>],
    gains: &[f32],
    separate: bool,
    range: (u64, u64),
    out: &Path,
    progress: &AtomicU32,
) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_FULL, MF_VERSION};
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| e.to_string())?;
    }
    let (frames, origin) = cut_range(&clip.video, range.0, range.1);
    let samples = &clip.video[frames];
    let Some(last) = samples.last() else { return Err("el recorte está vacío".into()) };
    let end = last.pts_us + u64::from(last.duration_us);
    let whole = samples.len() == clip.video.len();
    let tracks: Vec<Vec<f32>> = tracks.iter().map(|t| if whole { t.clone() } else { slice_pcm(t, origin, end).to_vec() }).collect();
    let tracks = tracks.as_slice();
    let total = 1 + if separate { tracks.len() } else { 0 };
    let mut audio = vec![encode("Mezcla", &mix_i16(tracks, gains))?];
    progress.store(100 / (total as u32 + 1), Relaxed);
    if separate {
        for (i, t) in tracks.iter().enumerate() {
            if gains[i] > 0.0 {
                audio.push(encode(&names[i], &scale_i16(t, gains[i]))?);
            }
            progress.store(100 * (i as u32 + 2) / (total as u32 + 1), Relaxed);
        }
    }
    let video = samples
        .iter()
        .enumerate()
        .map(|(i, s)| EncodedVideoPacket {
            pts_us: s.pts_us - origin,
            duration_us: s.duration_us,
            sequence: i as u64,
            is_idr: s.key,
            payload: Arc::from(s.data.as_slice()),
        })
        .collect();
    let snapshot = ClipSnapshot { base_qpc: 0, end_qpc: end - origin, width: clip.width, height: clip.height, video, audio };
    Mp4Muxer.write_clip(snapshot, out).map_err(|e| format!("escribiendo el MP4: {e}"))?;
    progress.store(100, Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_cut_starts_on_the_previous_keyframe() {
        use crate::mp4::VideoSample;
        let video: Vec<VideoSample> = (0..90).map(|i| VideoSample { pts_us: i * 100_000, duration_us: 100_000, key: i % 10 == 0, data: Vec::new() }).collect();
        let (r, origin) = super::cut_range(&video, 2_500_000, 4_000_000);
        assert_eq!((r.start, r.end, origin), (20, 40, 2_000_000));
        let (all, origin) = super::cut_range(&video, 0, u64::MAX);
        assert_eq!((all.start, all.end, origin), (0, 90, 0));
        let pcm = vec![0.0f32; 48_000 * 2];
        assert_eq!(super::slice_pcm(&pcm, 250_000, 750_000).len(), 48_000);
        assert_eq!(super::slice_pcm(&pcm, 900_000, u64::MAX).len(), 9_600);
    }

    /// Con un clip real (CLIPMACHINE_TEST_CLIP): exporta con una pista a +6 dB y otra silenciada
    /// y comprueba que el resultado se vuelve a leer con la mezcla primero.
    #[test]
    #[ignore]
    fn real_clip_export_roundtrip() {
        let path = std::env::var("CLIPMACHINE_TEST_CLIP").unwrap();
        let clip = crate::mp4::parse(&std::fs::read(path).unwrap()).unwrap();
        let names: Vec<String> = clip.audio.iter().map(|t| t.name.clone()).collect();
        let tracks: Vec<Vec<f32>> = clip.audio.iter().map(|t| crate::audio::decode(&t.packets).unwrap()).collect();
        let mut gains = vec![1.0f32; tracks.len()];
        gains[0] = 2.0;
        *gains.last_mut().unwrap() = 0.0;
        let keep = std::env::var_os("CLIPMACHINE_EXPORT_OUT");
        let out = keep.clone().map_or_else(|| std::env::temp_dir().join("clipmachine_export_test.mp4"), Into::into);
        let progress = std::sync::atomic::AtomicU32::new(0);
        super::export(&clip, &names, &tracks, &gains, true, (0, u64::MAX), &out, &progress).unwrap();
        let back = crate::mp4::parse(&std::fs::read(&out).unwrap()).unwrap();
        println!("exportado: {} fotogramas, pistas {:?}", back.video.len(), back.audio.iter().map(|t| t.name.as_str()).collect::<Vec<_>>());
        assert_eq!(back.video.len(), clip.video.len());
        assert_eq!(back.audio[0].name, "Mezcla");
        assert!(back.audio.len() >= 2);
        if keep.is_none() {
            let _ = std::fs::remove_file(&out);
        }
        // Recorte de 3 s a 8 s: empieza en el fotograma clave anterior y el audio le acompaña.
        let cut = std::env::temp_dir().join("clipmachine_export_cut_test.mp4");
        super::export(&clip, &names, &tracks, &gains, false, (3_000_000, 8_000_000), &cut, &progress).unwrap();
        let back = crate::mp4::parse(&std::fs::read(&cut).unwrap()).unwrap();
        let seconds = back.duration_us() as f64 / 1e6;
        let audio = crate::audio::decode(&back.audio[0].packets).unwrap().len() as f64 / 2.0 / 48_000.0;
        println!("recorte: vídeo {seconds:.2} s, audio {audio:.2} s");
        assert!(back.video[0].key && back.video[0].pts_us == 0);
        assert!((4.9..6.2).contains(&seconds) && (audio - seconds).abs() < 0.2);
        let _ = std::fs::remove_file(&cut);
    }
}
