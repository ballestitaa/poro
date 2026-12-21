//! Exporta una copia del clip con las ganancias del editor: el vídeo se copia tal cual (sin
//! recodificar) y el audio se mezcla/recodifica a AAC.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Arc;

use clipmachine_audio::AacEncoder;
use clipmachine_core::{AudioClipTrack, ClipSnapshot, EncodedAudioPacket, EncodedVideoPacket};
use clipmachine_muxer::{ClipMuxer, Mp4Muxer};

use crate::audio::{mix_i16, scale_i16, RATE};
use crate::mp4::Mp4Clip;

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

/// `gains[i]` es la ganancia efectiva de la pista `i` (0 si está silenciada).
pub fn export(
    clip: &Mp4Clip,
    names: &[String],
    tracks: &[Vec<f32>],
    gains: &[f32],
    separate: bool,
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
    let video = clip
        .video
        .iter()
        .enumerate()
        .map(|(i, s)| EncodedVideoPacket {
            pts_us: s.pts_us,
            duration_us: s.duration_us,
            sequence: i as u64,
            is_idr: s.key,
            payload: Arc::from(s.data.as_slice()),
        })
        .collect();
    let snapshot = ClipSnapshot { base_qpc: 0, end_qpc: clip.duration_us(), width: clip.width, height: clip.height, video, audio };
    Mp4Muxer.write_clip(snapshot, out).map_err(|e| format!("escribiendo el MP4: {e}"))?;
    progress.store(100, Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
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
        super::export(&clip, &names, &tracks, &gains, true, &out, &progress).unwrap();
        let back = crate::mp4::parse(&std::fs::read(&out).unwrap()).unwrap();
        println!("exportado: {} fotogramas, pistas {:?}", back.video.len(), back.audio.iter().map(|t| t.name.as_str()).collect::<Vec<_>>());
        assert_eq!(back.video.len(), clip.video.len());
        assert_eq!(back.audio[0].name, "Mezcla");
        assert!(back.audio.len() >= 2);
        if keep.is_none() {
            let _ = std::fs::remove_file(&out);
        }
    }
}
