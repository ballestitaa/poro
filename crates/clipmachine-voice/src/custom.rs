//! Calibración local de la frase de voz: con unas pocas tomas del usuario se entrena en Rust
//! puro un clasificador lineal (regresión logística) sobre los mismos embeddings que usa
//! `poro_clipea_eso.onnx`. Como negativos se usan los embeddings precalculados de
//! `wakeword\neg_embeddings.bin` (los genera `wakeword_trainer/export_neg_embeddings.py`).
//!
//! Formatos (todo little endian):
//! - `neg_embeddings.bin`: `u32` N, `u32` dim (1536), luego N × dim `f32`.
//! - `custom_wakeword.bin`: `b"PWK1"`, `u32` dim, dim `f32` de pesos y un `f32` de sesgo.

use std::path::Path;

use crate::{Features, Paths, CHUNK, DEFAULT_THRESHOLD as THRESHOLD, EMB_DIM, EMB_FRAMES};

/// Tamaño del vector de entrada: 16 embeddings de 96 valores.
pub const FEATURES: usize = EMB_FRAMES * EMB_DIM;
/// Embeddings iniciales que se descartan: el espectrograma tarda ~10 bloques en llenarse.
const WARMUP: usize = 10;
/// Cada toma aporta su mejor ventana y las desplazadas hasta ±2 embeddings (160 ms), porque
/// en directo la frase pasa por la ventana deslizante en posiciones distintas.
const SHIFTS: usize = 2;
/// Energía media mínima (RMS en escala i16) para dar una toma por buena.
const MIN_VOICE_RMS: f32 = 100.0;
/// Los falsos positivos pesan 5 veces más que los aciertos en la pérdida.
const FALSE_POSITIVE_WEIGHT: f32 = 5.0;
const EPOCHS: usize = 100;
const LEARNING_RATE: f32 = 0.05;
const L2: f32 = 0.01;

const MAGIC: &[u8; 4] = b"PWK1";
/// Veces que se repite cada falso positivo marcado por el usuario al entrenar.
const EXTRA_REPEAT: usize = 8;

/// `sigmoid(w · x + b)`.
pub struct LinearModel {
    pub w: Vec<f32>,
    pub b: f32,
}

impl LinearModel {
    pub fn predict(&self, x: &[f32]) -> f32 {
        1.0 / (1.0 + (-(dot(&self.w, x) + self.b)).exp())
    }

    /// Aprende al instante que `x` no es la frase: baja la salida (en logit) hasta `target`
    /// moviendo los pesos lo justo en la dirección de `x`. No hace falta reentrenar; las ventanas
    /// parecidas a `x` también bajan.
    pub fn unlearn(&mut self, x: &[f32], target_logit: f32) {
        let z = dot(&self.w, x) + self.b;
        if z <= target_logit {
            return;
        }
        let norm = dot(x, x) + 1.0;
        let delta = (z - target_logit) / norm;
        for (w, v) in self.w.iter_mut().zip(x) {
            *w -= delta * v;
        }
        self.b -= delta;
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut bytes = Vec::with_capacity(12 + self.w.len() * 4);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&(self.w.len() as u32).to_le_bytes());
        for v in self.w.iter().chain([&self.b]) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        // Se escribe aparte y se renombra: la bandeja nunca ve un archivo a medias.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let bad = || format!("{} no es un modelo válido", path.display());
        if bytes.len() < 8 || &bytes[..4] != MAGIC {
            return Err(bad());
        }
        let dim = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        if dim != FEATURES || bytes.len() != 8 + (dim + 1) * 4 {
            return Err(bad());
        }
        let mut values = bytes[8..].as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c));
        let w: Vec<f32> = values.by_ref().take(dim).collect();
        let b = values.next().ok_or_else(bad)?;
        Ok(Self { w, b })
    }
}

/// Las ventanas de [`FEATURES`] valores de una lista plana.
fn rows(flat: &[f32]) -> &[[f32; FEATURES]] {
    flat.as_chunks::<FEATURES>().0
}

/// Producto escalar con 8 acumuladores para que el compilador lo vectorice.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    let tail = a.len() / 8 * 8;
    acc.iter().sum::<f32>() + a[tail..].iter().zip(&b[tail..]).map(|(x, y)| x * y).sum::<f32>()
}

/// Resultado del entrenamiento, sobre las propias muestras de entrenamiento.
pub struct Report {
    pub positives: usize,
    pub negatives: usize,
    /// Probabilidad media que el modelo da a las ventanas positivas.
    pub positive_mean: f32,
    /// Fracción de negativos que superan el umbral de detección.
    pub negative_false_rate: f32,
}

/// Regresión logística con BCE ponderada por clase, estandarización de las entradas, L2 y
/// Adam. `pos` y `neg` son ventanas de [`FEATURES`] valores seguidas. El resultado trabaja
/// sobre las entradas sin estandarizar (la media y la desviación se pliegan en los pesos).
pub fn train(pos: &[f32], neg: &[f32]) -> (LinearModel, Report) {
    let (n_pos, n_neg) = (pos.len() / FEATURES, neg.len() / FEATURES);
    let n = n_pos + n_neg;
    let all: Vec<f32> = pos.iter().chain(neg).copied().collect();

    let mut mean = vec![0.0f32; FEATURES];
    for row in rows(&all) {
        for (m, x) in mean.iter_mut().zip(row) {
            *m += x / n as f32;
        }
    }
    let mut std = vec![0.0f32; FEATURES];
    for row in rows(&all) {
        for ((s, x), m) in std.iter_mut().zip(row).zip(&mean) {
            *s += (x - m) * (x - m) / n as f32;
        }
    }
    for s in &mut std {
        *s = s.sqrt().max(1e-3);
    }
    let mut x = all;
    for row in x.as_chunks_mut::<FEATURES>().0.iter_mut() {
        for ((v, m), s) in row.iter_mut().zip(&mean).zip(&std) {
            *v = (*v - m) / s;
        }
    }

    // Peso de cada muestra: cada clase suma lo mismo y los negativos cuentan FALSE_POSITIVE_WEIGHT veces más.
    let w_pos = 1.0 / n_pos.max(1) as f32;
    let w_neg = FALSE_POSITIVE_WEIGHT / n_neg.max(1) as f32;
    let norm = 1.0 + FALSE_POSITIVE_WEIGHT;
    let weight = |i: usize| if i < n_pos { w_pos } else { w_neg } / norm;

    let (mut w, mut b) = (vec![0.0f32; FEATURES], 0.0f32);
    let (mut m1, mut v1) = (vec![0.0f32; FEATURES + 1], vec![0.0f32; FEATURES + 1]);
    let mut grad = vec![0.0f32; FEATURES + 1];
    for epoch in 1..=EPOCHS {
        grad.fill(0.0);
        for (i, row) in rows(&x).iter().enumerate() {
            let p = 1.0 / (1.0 + (-(dot(&w, row) + b)).exp());
            let y = if i < n_pos { 1.0 } else { 0.0 };
            let c = weight(i) * (p - y);
            for (g, v) in grad.iter_mut().zip(row) {
                *g += c * v;
            }
            grad[FEATURES] += c;
        }
        for (g, wj) in grad.iter_mut().zip(&w) {
            *g += L2 * wj;
        }
        // Adam.
        let (b1, b2) = (0.9f32, 0.999f32);
        let (c1, c2) = (1.0 - b1.powi(epoch as i32), 1.0 - b2.powi(epoch as i32));
        for j in 0..=FEATURES {
            m1[j] = b1 * m1[j] + (1.0 - b1) * grad[j];
            v1[j] = b2 * v1[j] + (1.0 - b2) * grad[j] * grad[j];
            let step = LEARNING_RATE * (m1[j] / c1) / ((v1[j] / c2).sqrt() + 1e-8);
            if j < FEATURES {
                w[j] -= step;
            } else {
                b -= step;
            }
        }
    }

    // Deshace la estandarización: w·((x-m)/s)+b = (w/s)·x + (b - Σ w·m/s).
    let raw_w: Vec<f32> = w.iter().zip(&std).map(|(w, s)| w / s).collect();
    let raw_b = b - raw_w.iter().zip(&mean).map(|(w, m)| w * m).sum::<f32>();
    let model = LinearModel { w: raw_w, b: raw_b };

    let positive_mean = rows(pos).iter().map(|r| model.predict(r)).sum::<f32>() / n_pos.max(1) as f32;
    let false_hits = rows(neg).iter().filter(|r| model.predict(*r) >= THRESHOLD).count();
    let report = Report {
        positives: n_pos,
        negatives: n_neg,
        positive_mean,
        negative_false_rate: false_hits as f32 / n_neg.max(1) as f32,
    };
    (model, report)
}

/// Carga `neg_embeddings.bin` como una lista plana de ventanas de [`FEATURES`] valores.
pub fn load_negatives(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let bad = || format!("{} no es válido", path.display());
    if bytes.len() < 8 {
        return Err(bad());
    }
    let n = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let dim = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    if dim != FEATURES || bytes.len() != 8 + n * dim * 4 {
        return Err(bad());
    }
    Ok(bytes[8..].as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
}

fn rms(block: &[f32]) -> f32 {
    (block.iter().map(|v| v * v).sum::<f32>() / block.len().max(1) as f32).sqrt()
}

/// Energía de cada ventana de 16 bloques que puede usarse (desde `WARMUP`).
fn window_energies(pcm: &[f32]) -> Vec<f32> {
    let blocks: Vec<f32> = pcm.as_chunks::<CHUNK>().0.iter().map(|b| rms(b)).collect();
    if blocks.len() < WARMUP + EMB_FRAMES {
        return Vec::new();
    }
    (WARMUP..=blocks.len() - EMB_FRAMES).map(|s| blocks[s..s + EMB_FRAMES].iter().sum::<f32>() / EMB_FRAMES as f32).collect()
}

/// Índice (dentro de `window_energies`) de la ventana con más voz, si la toma tiene voz.
fn best_window(pcm: &[f32]) -> Option<usize> {
    let energies = window_energies(pcm);
    let (best, e) = energies.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1))?;
    (e >= MIN_VOICE_RMS).then_some(best)
}

/// `true` si la toma (PCM mono a 16 kHz en escala i16) es lo bastante larga y tiene voz.
pub fn has_voice(pcm: &[f32]) -> bool {
    best_window(pcm).is_some()
}

/// Pasa una toma por mel y embedding y devuelve sus ventanas positivas: la de más energía de
/// voz y las vecinas. Las primeras muestras solo sirven para llenar los búferes del
/// espectrograma, así que conviene grabar algo de silencio antes de la frase.
pub fn take_windows(features: &mut Features, pcm: &[f32]) -> Result<Vec<f32>, String> {
    let best = best_window(pcm).ok_or("no se oye voz en la toma")?;
    features.reset();
    let mut embeddings = Vec::new();
    for block in pcm.as_chunks::<CHUNK>().0 {
        features.push(block)?;
        embeddings.extend_from_slice(features.latest());
    }
    let last = embeddings.len() / EMB_DIM - EMB_FRAMES;
    let center = WARMUP + best;
    let mut out = Vec::new();
    for start in center.saturating_sub(SHIFTS).max(WARMUP)..=(center + SHIFTS).min(last) {
        out.extend_from_slice(&embeddings[start * EMB_DIM..(start + EMB_FRAMES) * EMB_DIM]);
    }
    Ok(out)
}

/// Entrena con las tomas del usuario y guarda el modelo en `out`. Tarda menos de un segundo
/// sin contar la carga de los modelos. Para usarlo hay que copiarlo a `Paths::custom_model`.
pub fn train_to(paths: &Paths, takes: &[Vec<f32>], out: &Path) -> Result<Report, String> {
    let mut features = Features::new(paths)?;
    let mut pos = Vec::new();
    for (i, take) in takes.iter().enumerate() {
        pos.extend(take_windows(&mut features, take).map_err(|e| format!("toma {}: {e}", i + 1))?);
    }
    let mut neg = load_negatives(&paths.model_dir.join("neg_embeddings.bin"))?;
    // Los falsos positivos que el usuario ha marcado pesan más que un negativo normal: cada uno
    // se repite para que no se pierda entre las 2000 ventanas de base.
    if let Ok(extra) = load_negatives(&paths.extra_negatives()) {
        for _ in 0..EXTRA_REPEAT {
            neg.extend_from_slice(&extra);
        }
    }
    let (model, report) = train(&pos, &neg);
    model.save(out)?;
    Ok(report)
}

const TRAINING_FLAG: &str = "voice_training.lock";
/// Cuánto tiempo vale el aviso de «entrenando» desde la última vez que se renovó.
const TRAINING_FLAG_LIFE: std::time::Duration = std::time::Duration::from_secs(6);

/// Avisa a la bandeja de que se están grabando tomas: mientras el aviso esté vigente no guarda
/// clips por voz (si no, la frase que dices para entrenar guardaría un clip). Hay que renovarlo
/// mientras se graba; caduca solo si el hub se cierra.
pub fn mark_training(paths: &Paths) {
    let _ = std::fs::write(paths.data_dir.join(TRAINING_FLAG), stamp());
}

/// Contenido distinto en cada llamada: reescribir un archivo vacío con otro vacío no cambia su
/// fecha de modificación en NTFS, y estos avisos se miran por esa fecha.
fn stamp() -> Vec<u8> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
        .to_string()
        .into_bytes()
}

/// Quita el aviso de [`mark_training`].
pub fn clear_training(paths: &Paths) {
    let _ = std::fs::remove_file(paths.data_dir.join(TRAINING_FLAG));
}

/// `true` si hay un aviso de entrenamiento reciente.
pub fn is_training(paths: &Paths) -> bool {
    std::fs::metadata(paths.data_dir.join(TRAINING_FLAG))
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age < TRAINING_FLAG_LIFE))
}

/// Archivo con la ventana de disparo de un clip guardado por voz, junto al clip.
pub fn trigger_sidecar(clip: &Path) -> std::path::PathBuf {
    clip.with_extension("emb")
}

/// Guarda la ventana (16×96 valores) que provocó el disparo del clip.
pub fn write_trigger_window(clip: &Path, window: &[f32]) -> Result<(), String> {
    if window.len() != FEATURES {
        return Err("ventana de tamaño inesperado".into());
    }
    let bytes: Vec<u8> = window.iter().flat_map(|v| v.to_le_bytes()).collect();
    std::fs::write(trigger_sidecar(clip), bytes).map_err(|e| e.to_string())
}

/// Lee la ventana guardada con [`write_trigger_window`], si el clip la tiene.
pub fn read_trigger_window(clip: &Path) -> Option<Vec<f32>> {
    let bytes = std::fs::read(trigger_sidecar(clip)).ok()?;
    (bytes.len() == FEATURES * 4).then(|| bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
}

/// Añade una ventana a `extra_neg_embeddings.bin` (mismo formato que `neg_embeddings.bin`):
/// el usuario la marcó como falso positivo y las próximas calibraciones la tendrán en cuenta.
pub fn add_extra_negative(paths: &Paths, window: &[f32]) -> Result<(), String> {
    if window.len() != FEATURES {
        return Err("ventana de tamaño inesperado".into());
    }
    let file = paths.extra_negatives();
    let mut all = if file.exists() { load_negatives(&file)? } else { Vec::new() };
    all.extend_from_slice(window);
    let mut bytes = Vec::with_capacity(8 + all.len() * 4);
    bytes.extend_from_slice(&((all.len() / FEATURES) as u32).to_le_bytes());
    bytes.extend_from_slice(&(FEATURES as u32).to_le_bytes());
    bytes.extend(all.iter().flat_map(|v| v.to_le_bytes()));
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &file)).map_err(|e| format!("{}: {e}", file.display()))
}

/// Logit al que se baja una ventana marcada como falso positivo (probabilidad ≈ 0,02).
const FALSE_POSITIVE_LOGIT: f32 = -4.0;

/// Aprende de un falso positivo sin reentrenar: guarda la ventana como negativo para futuros
/// entrenamientos y corrige al momento el modelo de la frase personalizada activa (y su copia
/// en la biblioteca de frases, para que no se pierda al volver a activarla). Devuelve `false`
/// si no hay frase personalizada (el modelo por defecto no se puede corregir).
pub fn learn_false_positive(paths: &Paths, window: &[f32]) -> Result<bool, String> {
    add_extra_negative(paths, window)?;
    let active = paths.custom_model();
    if !active.exists() {
        return Ok(false);
    }
    let fix = |file: &Path| -> Result<(), String> {
        let mut model = LinearModel::load(file)?;
        model.unlearn(window, FALSE_POSITIVE_LOGIT);
        let tmp = file.with_extension("tmp");
        model.save(&tmp)?;
        std::fs::rename(&tmp, file).map_err(|e| format!("{}: {e}", file.display()))
    };
    // La copia de la biblioteca primero: si falla, el modelo activo no cambia.
    let root = paths.data_dir.join("voice_phrases");
    if let Ok(name) = std::fs::read_to_string(root.join("active.txt")) {
        let copy = root.join(name.trim()).join("model.bin");
        if copy.exists() {
            fix(&copy)?;
        }
    }
    fix(&active)?;
    Ok(true)
}

const MONITOR_FLAG: &str = "voice_monitor.flag";
const LEVEL_FILE: &str = "voice_level.txt";
const MONITOR_LIFE: std::time::Duration = std::time::Duration::from_secs(5);

/// La ventana de ajustes lo renueva mientras muestra el medidor: el hilo de voz solo publica
/// la probabilidad actual mientras el aviso es reciente (así no escribe a disco para nada).
pub fn mark_monitor(paths: &Paths) {
    let _ = std::fs::write(paths.data_dir.join(MONITOR_FLAG), stamp());
}

pub fn monitor_active(paths: &Paths) -> bool {
    fresh(&paths.data_dir.join(MONITOR_FLAG), MONITOR_LIFE)
}

/// Guarda la probabilidad que acaba de dar el detector (la lee [`read_level`]).
pub fn publish_level(paths: &Paths, prob: f32) {
    let _ = std::fs::write(paths.data_dir.join(LEVEL_FILE), format!("{prob:.3}"));
}

/// Última probabilidad publicada, si es reciente.
pub fn read_level(paths: &Paths) -> Option<f32> {
    let file = paths.data_dir.join(LEVEL_FILE);
    if !fresh(&file, MONITOR_LIFE) {
        return None;
    }
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

fn fresh(path: &Path, life: std::time::Duration) -> bool {
    std::fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age < life))
}

/// Borra la frase personalizada: vuelve a «poro clipea eso».
pub fn remove_custom(paths: &Paths) -> Result<(), String> {
    match std::fs::remove_file(paths.custom_model()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generador pseudoaleatorio mínimo y determinista (xorshift) para los datos de prueba.
    fn noise(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        (*seed as f32 / u32::MAX as f32) - 0.5
    }

    fn samples(n: usize, shift: f32, seed: &mut u32) -> Vec<f32> {
        (0..n * FEATURES).map(|i| noise(seed) + if i % 7 == 0 { shift } else { 0.0 }).collect()
    }

    #[test]
    fn trains_a_separable_problem() {
        let mut seed = 12345;
        let pos = samples(40, 0.6, &mut seed);
        let neg = samples(500, 0.0, &mut seed);
        let (model, report) = train(&pos, &neg);
        assert!(report.positive_mean > 0.8, "{}", report.positive_mean);
        assert!(report.negative_false_rate < 0.02, "{}", report.negative_false_rate);
        let unseen = samples(10, 0.6, &mut seed);
        let hits = rows(&unseen).iter().filter(|r| model.predict(*r) >= THRESHOLD).count();
        assert!(hits >= 9, "{hits}/10");
    }

    #[test]
    fn model_survives_save_and_load() {
        let model = LinearModel { w: (0..FEATURES).map(|i| i as f32 * 0.001 - 0.5).collect(), b: 0.25 };
        let path = std::env::temp_dir().join("poro_test_custom_wakeword.bin");
        model.save(&path).unwrap();
        let back = LinearModel::load(&path).unwrap();
        assert_eq!(back.w, model.w);
        assert_eq!(back.b, model.b);
        std::fs::write(&path, b"basura").unwrap();
        assert!(LinearModel::load(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn false_positives_accumulate_in_the_extra_file() {
        let dir = std::env::temp_dir().join("poro_test_extra_neg");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths { runtime_dll: dir.clone(), model_dir: dir.clone(), data_dir: dir.clone() };
        assert!(add_extra_negative(&paths, &[0.0; 10]).is_err());
        add_extra_negative(&paths, &vec![0.5; FEATURES]).unwrap();
        add_extra_negative(&paths, &vec![-1.0; FEATURES]).unwrap();
        let back = load_negatives(&paths.extra_negatives()).unwrap();
        assert_eq!(back.len(), 2 * FEATURES);
        assert_eq!((back[0], back[FEATURES]), (0.5, -1.0));
        let clip = dir.join("clip.mp4");
        write_trigger_window(&clip, &vec![0.25; FEATURES]).unwrap();
        assert_eq!(read_trigger_window(&clip).unwrap()[7], 0.25);
        assert!(read_trigger_window(&dir.join("otro.mp4")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn training_flag_silences_the_trigger_only_while_it_is_fresh() {
        let dir = std::env::temp_dir().join("poro_test_training_flag");
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths { runtime_dll: dir.clone(), model_dir: dir.clone(), data_dir: dir.clone() };
        clear_training(&paths);
        assert!(!is_training(&paths));
        mark_training(&paths);
        assert!(is_training(&paths));
        clear_training(&paths);
        assert!(!is_training(&paths));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picks_the_window_with_the_most_voice() {
        // 3 s: silencio, voz entre 1.2 s y 2.2 s, silencio.
        let mut pcm = vec![0.0f32; 16_000 * 3];
        for (i, v) in pcm.iter_mut().enumerate().take(35_200).skip(19_200) {
            *v = if i % 2 == 0 { 3000.0 } else { -3000.0 };
        }
        assert!(has_voice(&pcm));
        let best = best_window(&pcm).unwrap();
        // La ventana elegida (16 bloques de 80 ms desde WARMUP + best) cubre la voz.
        let start = (WARMUP + best) * CHUNK;
        assert!(start <= 19_200 + 8 * CHUNK && start + FEATURES / EMB_DIM * CHUNK >= 35_200 - 8 * CHUNK, "{start}");
        assert!(!has_voice(&vec![5.0f32; 16_000 * 3]), "el silencio no es una toma");
        assert!(!has_voice(&pcm[..16_000]), "una toma demasiado corta no vale");
    }

    #[test]
    fn unlearn_lowers_the_window_without_breaking_the_others() {
        let mut model = LinearModel { w: vec![0.01; FEATURES], b: 0.0 };
        let bad: Vec<f32> = (0..FEATURES).map(|i| ((i % 7) as f32) * 0.3).collect();
        let other: Vec<f32> = (0..FEATURES).map(|i| if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let before_other = model.predict(&other);
        assert!(model.predict(&bad) > 0.9);
        model.unlearn(&bad, FALSE_POSITIVE_LOGIT);
        assert!(model.predict(&bad) < 0.03);
        assert!((model.predict(&other) - before_other).abs() < 0.2);
    }
}
