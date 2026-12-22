//! Pruebas con los modelos reales. Necesitan `vendor/runtime/onnxruntime.dll` (solo está en la
//! máquina de desarrollo); sin ella se saltan.

use std::path::PathBuf;
use std::time::Instant;

use clipmachine_voice::{Detector, Paths, Trigger};

fn paths() -> Option<Paths> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let p = Paths { runtime_dll: root.join("vendor/runtime/onnxruntime.dll"), model_dir: root.join("wakeword"), data_dir: root.join("target") };
    p.runtime_dll.exists().then_some(p)
}

/// PCM i16 de un WAV mono de 16 kHz con cabecera de 44 bytes (los que graba el entrenador).
fn read_wav(path: &std::path::Path) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap();
    bytes[44..].as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b))).collect()
}

/// ¿Dispara el detector con este audio (seguido de un poco de silencio)?
fn fires(detector: &mut Detector, samples: &[f32]) -> bool {
    detector.reset();
    let mut trigger = Trigger::default();
    let mut audio = samples.to_vec();
    audio.extend(std::iter::repeat_n(0.0, 1280 * 12));
    let mut fired = false;
    for block in audio.as_chunks::<1280>().0 {
        let prob = detector.feed(block).unwrap();
        fired |= trigger.update(prob, Instant::now(), clipmachine_voice::DEFAULT_THRESHOLD);
    }
    fired
}

#[test]
fn models_load_and_silence_does_not_fire() {
    let Some(p) = paths() else { return };
    let mut d = Detector::new(&p).expect("modelos cargan");
    assert!(!fires(&mut d, &vec![0.0; 16_000 * 3]));
}

/// `CLIPMACHINE_WAKE_POSITIVES` = carpeta con WAV positivos; `CLIPMACHINE_WAKE_NEGATIVES` = negativos.
#[test]
#[ignore]
fn real_recordings() {
    let (Some(p), Ok(pos), Ok(neg)) = (paths(), std::env::var("CLIPMACHINE_WAKE_POSITIVES"), std::env::var("CLIPMACHINE_WAKE_NEGATIVES")) else {
        return;
    };
    let wavs = |dir: &str| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "wav")).collect();
        v.sort();
        v.truncate(60);
        v
    };
    let mut d = Detector::new(&p).unwrap();
    let positives = wavs(&pos);
    let hit = positives.iter().filter(|w| fires(&mut d, &read_wav(w))).count();
    let negatives = wavs(&neg);
    let false_hits = negatives.iter().filter(|w| fires(&mut d, &read_wav(w))).count();
    println!("positivos: {hit}/{}  falsos positivos: {false_hits}/{}", positives.len(), negatives.len());
    // Referencia: `test_mic.py` con las mismas grabaciones acierta 18 de 25.
    assert!(hit * 10 >= positives.len() * 7, "se esperaba >= 70% de aciertos");
    assert!(false_hits * 10 <= negatives.len(), "demasiados falsos positivos");
}

/// El hilo completo: PCM de 48 kHz estéreo entra por la cola del micro y se llama al callback.
#[test]
#[ignore]
fn spawned_thread_fires_on_a_real_recording() {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use std::sync::Arc;
    let (Some(p), Ok(pos)) = (paths(), std::env::var("CLIPMACHINE_WAKE_POSITIVES")) else { return };
    let wav = std::fs::read_dir(pos).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "wav")).min().unwrap();
    // 16 kHz mono -> 48 kHz estéreo (cada muestra x3 muestras x2 canales) + 1 s de silencio.
    let mut pcm: Vec<i16> = read_wav(&wav).iter().flat_map(|&s| [s as i16; 6]).collect();
    pcm.extend(std::iter::repeat_n(0, 48_000 * 2));
    let (mut tx, rx) = rtrb::RingBuffer::new(clipmachine_voice::TAP_SAMPLES);
    let fired = Arc::new(AtomicU32::new(0));
    let counter = fired.clone();
    let _handle = clipmachine_voice::spawn(p, rx, None, Arc::new(move |_: &[f32]| {
        counter.fetch_add(1, SeqCst);
    }), clipmachine_voice::DEFAULT_THRESHOLD, false);
    for block in pcm.chunks(4800) {
        while tx.slots() < block.len() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for &s in block {
            let _ = tx.push(s);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(fired.load(SeqCst), 1, "debe disparar una sola vez");
}

/// Entrena la frase personalizada con 8 tomas de una misma voz sintética y comprueba, con
/// `Detector` y `Trigger` como en directo, que dispara con otras tomas de esa voz y no con habla
/// ajena. Mismas variables de entorno que `real_recordings`.
#[test]
#[ignore]
fn custom_phrase_trains_from_eight_takes() {
    let (Some(mut p), Ok(pos), Ok(neg)) = (paths(), std::env::var("CLIPMACHINE_WAKE_POSITIVES"), std::env::var("CLIPMACHINE_WAKE_NEGATIVES")) else {
        return;
    };
    p.data_dir = std::env::temp_dir().join("poro_custom_test");
    std::fs::create_dir_all(&p.data_dir).unwrap();
    let wavs = |dir: &str, pat: &str| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "wav") && p.to_string_lossy().contains(pat)).collect();
        v.sort();
        v
    };
    // Una toma real lleva silencio antes y después de la frase.
    let take = |w: &PathBuf| -> Vec<f32> {
        let mut t = vec![0.0; 16_000];
        t.extend(read_wav(w));
        t.extend(std::iter::repeat_n(0.0, 16_000));
        t
    };
    let positives = wavs(&pos, "davefx");
    let takes: Vec<Vec<f32>> = positives[..8].iter().map(take).collect();
    let started = Instant::now();
    let report = clipmachine_voice::custom::train_to(&p, &takes, &p.custom_model()).expect("entrena");
    println!(
        "entrenado en {:?}: {} positivos, {} negativos, media positivos {:.2}, falsos {:.3}",
        started.elapsed(), report.positives, report.negatives, report.positive_mean, report.negative_false_rate
    );
    let mut d = Detector::new(&p).unwrap();
    assert!(d.is_custom());
    let held_out = &positives[8..48];
    let hit = held_out.iter().filter(|w| fires(&mut d, &take(w))).count();
    let mut false_hits = |pat: &str| wavs(&neg, pat).iter().take(100).filter(|w| fires(&mut d, &take(w))).count();
    let (fp_real, fp_hard) = (false_hits("jordi"), false_hits("hardneg"));
    println!("aciertos con otras tomas: {hit}/{}  falsos positivos: habla real {fp_real}/100, parecidos {fp_hard}/100", held_out.len());
    clipmachine_voice::custom::remove_custom(&p).unwrap();
    assert!(!Detector::new(&p).unwrap().is_custom(), "sin archivo vuelve al modelo por defecto");
    assert!(hit * 10 >= held_out.len() * 7);
    assert!(fp_real <= 3 && fp_hard <= 10);
}

/// Reentrena una frase ya guardada (copia de `voice_phrases\<nombre>` en una carpeta de datos de
/// prueba) con sus falsos positivos y comprueba que el modelo nuevo se aplica y sigue
/// reconociendo las tomas. `CLIPMACHINE_PHRASE_DATA` es esa carpeta y `CLIPMACHINE_PHRASE_NAME`
/// el nombre de la frase.
#[test]
#[ignore]
fn retrain_keeps_recognizing_the_takes() {
    let (Some(mut p), Ok(data), Ok(name)) = (paths(), std::env::var("CLIPMACHINE_PHRASE_DATA"), std::env::var("CLIPMACHINE_PHRASE_NAME")) else {
        return;
    };
    p.data_dir = PathBuf::from(data);
    let dir = p.data_dir.join("voice_phrases").join(&name);
    let takes: Vec<Vec<f32>> = (1..=8).map(|i| read_wav(&dir.join(format!("take{i}.wav")))).collect();
    let r = clipmachine_voice::custom::retrain_phrase(&p, &name, &takes).expect("reentrena");
    println!("tomas reconocidas: {}/{}  positivo medio {:.2}  falsos {:.3}  aplicado: {}", r.report.takes_detected, r.report.takes, r.report.positive_mean, r.report.negative_false_rate, r.applied);
    assert!(r.applied, "el modelo nuevo debe aplicarse");
    let mut d = Detector::new(&p).expect("modelos cargan");
    let fired = takes.iter().filter(|t| fires(&mut d, t)).count();
    println!("el detector en directo dispara con {fired}/8 tomas");
    assert!(fired >= 6);
}
