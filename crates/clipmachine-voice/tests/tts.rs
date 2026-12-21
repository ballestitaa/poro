//! Cadena completa (PCM 48 kHz estéreo -> puerta de voz -> SAPI) con voz sintetizada
//! por el propio Windows. El sistema solo trae voces en inglés, así que la frase en español se sintetiza con
//! pronunciación aproximada; sirve para comprobar la cadena y que otras frases no disparen.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use clipmachine_voice::{spawn, TAP_SAMPLES};

/// Sintetiza `text` a un WAV PCM 16 kHz mono y devuelve las muestras.
fn synth(text: &str, name: &str) -> Option<Vec<i16>> {
    let path: PathBuf = std::env::temp_dir().join(format!("clipmachine_tts_{name}.wav"));
    let script = format!(
        "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
         $f = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000, 16, 1); \
         $s.SetOutputToWaveFile('{}', $f); $s.Speak('{text}'); $s.Dispose()",
        path.display()
    );
    let ok = Command::new("powershell").args(["-NoProfile", "-Command", &script]).status().ok()?.success();
    let bytes = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    if !ok || bytes.len() < 1000 {
        return None;
    }
    Some(bytes[44..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect())
}

/// Sube a 48 kHz estéreo (como lo entrega la pista de micro).
fn to_tap(mono_16k: &[i16], gain: f32) -> Vec<i16> {
    mono_16k
        .iter()
        .flat_map(|&s| {
            let v = (f32::from(s) * gain).clamp(-32768.0, 32767.0) as i16;
            [v; 6]
        })
        .collect()
}

fn run(utterances: &[&[i16]], cooldown: Duration, gain: f32) -> u32 {
    std::env::set_var("CLIPMACHINE_VOSK_DIR", concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/runtime"));
    let (mut tx, rx) = rtrb::RingBuffer::new(TAP_SAMPLES);
    let hits = Arc::new(AtomicU32::new(0));
    let h = hits.clone();
    let handle = spawn("graba eso".into(), cooldown, rx, Arc::new(move || {
        h.fetch_add(1, SeqCst);
    }));
    std::thread::sleep(Duration::from_millis(500));
    let silence = vec![0i16; 48_000 * 2 * 2];
    for u in utterances {
        for part in to_tap(u, gain).chunks(2048).chain(silence.chunks(2048)) {
            while tx.slots() < part.len() {
                std::thread::sleep(Duration::from_millis(2));
            }
            let mut chunk = tx.write_chunk_uninit(part.len()).unwrap();
            let (a, b) = chunk.as_mut_slices();
            let (head, tail) = part.split_at(a.len());
            a.iter_mut().zip(head).for_each(|(s, v)| {
                s.write(*v);
            });
            b.iter_mut().zip(tail).for_each(|(s, v)| {
                s.write(*v);
            });
            unsafe { chunk.commit_all() };
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    std::thread::sleep(Duration::from_millis(1500));
    drop(handle);
    hits.load(SeqCst)
}

#[test]
fn other_speech_does_not_trigger() {
    std::env::set_var("CLIPMACHINE_VOSK_DIR", concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/runtime"));
    clipmachine_voice::check("graba eso").expect("vosk carga");
    let (Some(other), Some(hello), Some(clip), Some(hola)) = (
        synth("Hello there, how is the weather today", "other"),
        synth("hello", "hello"),
        synth("clip that", "clip"),
        synth("Hola, que tal, buenos dias", "hola"),
    ) else {
        eprintln!("sin voz de síntesis: prueba omitida");
        return;
    };
    assert_eq!(run(&[&other, &hello, &clip, &hola], Duration::from_secs(10), 1.0), 0, "otras frases no disparan");
}

/// Sin voces en español en el sistema no se puede sintetizar la frase, así que aquí
/// solo se comprueba que el motor y el modelo cargan; la frase real se prueba a mano.
#[test]
fn engine_and_model_load() {
    std::env::set_var("CLIPMACHINE_VOSK_DIR", concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/runtime"));
    clipmachine_voice::check("graba eso").expect("vosk carga");
}

#[test]
fn long_phrase_loads_with_verifier() {
    std::env::set_var("CLIPMACHINE_VOSK_DIR", concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/runtime"));
    clipmachine_voice::check("vaya mierda de juego").expect("vosk carga con reconocedor de verificación");
}
