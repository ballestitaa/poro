//! Codificador AAC real (Media Foundation) y captura WASAPI del sistema.

use std::sync::Arc;

use clipmachine_audio::{spawn_track, AacEncoder, AudioStats, FRAME};
use clipmachine_core::{now_us, TrackConfig};
use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

fn init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
    }
}

fn tone(frame: usize) -> Vec<i16> {
    (0..FRAME)
        .flat_map(|i| {
            let t = (frame * FRAME + i) as f32 / 48_000.0;
            let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            [s, s]
        })
        .collect()
}

#[test]
fn encodes_one_access_unit_per_frame_after_priming() {
    init();
    let mut enc = AacEncoder::new().unwrap();
    let total: usize = (0..100).map(|f| enc.encode(&tone(f)).unwrap().len()).sum();
    assert!((98..=100).contains(&total), "{total} paquetes");
    let au = enc.encode(&tone(100)).unwrap();
    assert!(au.iter().all(|a| (50..2000).contains(&a.len())));
}

/// Mide el retardo del codificador: escribe ADTS en `CLIPMACHINE_AAC_OUT`.
#[test]
#[ignore]
fn dump_impulse_as_adts() {
    init();
    let mut enc = AacEncoder::new().unwrap();
    let mut out = Vec::new();
    for f in 0..40 {
        let mut pcm = vec![0i16; FRAME * 2];
        if f == 20 {
            pcm[0] = 20000; // impulso en la muestra 20*1024
            pcm[1] = 20000;
        }
        for au in enc.encode(&pcm).unwrap() {
            let len = au.len() + 7;
            out.extend_from_slice(&[0xFF, 0xF1, 0x4C, 0x80 | (len >> 11) as u8 & 3, (len >> 3) as u8, ((len & 7) << 5) as u8 | 0x1F, 0xFC]);
            out.extend_from_slice(&au);
        }
    }
    std::fs::write(std::env::var("CLIPMACHINE_AAC_OUT").unwrap(), out).unwrap();
}

#[test]
fn system_track_produces_packets_or_waits_cleanly() {
    let (tx, mut rx) = rtrb::RingBuffer::new(256);
    let stats = Arc::new(AudioStats::default());
    let start = now_us();
    let track = spawn_track(TrackConfig::system("t"), tx, stats.clone());
    std::thread::sleep(std::time::Duration::from_millis(1500));
    drop(track);
    let mut n = 0;
    let mut last = start;
    while let Ok(p) = rx.pop() {
        assert!(p.pts_us >= last, "pts no decreciente");
        last = p.pts_us;
        n += 1;
    }
    // Con o sin sonido la pista mantiene su línea de tiempo (~70 paquetes en 1.5 s).
    assert!((55..=75).contains(&n), "{n} paquetes");
}

#[test]
fn missing_process_waits_in_silence_without_failing() {
    let (tx, mut rx) = rtrb::RingBuffer::new(256);
    let stats = Arc::new(AudioStats::default());
    let track = spawn_track(TrackConfig::process("x", "no-such-app-xyz.exe"), tx, stats);
    std::thread::sleep(std::time::Duration::from_millis(1200));
    drop(track);
    let mut n = 0;
    while let Ok(p) = rx.pop() {
        assert!(p.silent);
        n += 1;
    }
    assert!((35..=60).contains(&n), "{n} paquetes");
}
