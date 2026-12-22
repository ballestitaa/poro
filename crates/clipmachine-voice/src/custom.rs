//! Calibración local de la frase de voz: con unas pocas tomas del usuario se entrena en Rust
//! puro un clasificador lineal (regresión logística) sobre los mismos embeddings que usa
//! `poro_clipea_eso.onnx`. Como negativos se usan los embeddings precalculados de
//! `wakeword\neg_embeddings.bin` (los genera `wakeword_trainer/export_neg_embeddings.py`).
//!
//! Formatos (todo little endian):
//! - `neg_embeddings.bin`: `u32` N, `u32` dim (1536), luego N × dim `f32`.
//! - `custom_wakeword.bin`: `b"PWK1"`, `u32` dim, dim `f32` de pesos y un `f32` de sesgo.

use std::path::{Path, PathBuf};

use crate::{Features, Paths, CHUNK, DEFAULT_THRESHOLD as THRESHOLD, EMB_DIM, EMB_FRAMES};

/// Tamaño del vector de entrada: 16 embeddings de 96 valores.
pub const FEATURES: usize = EMB_FRAMES * EMB_DIM;
/// Embeddings iniciales que se descartan: el espectrograma tarda ~10 bloques en llenarse.
const WARMUP: usize = 10;
/// Cada toma aporta su mejor ventana y las desplazadas hasta ±2 embeddings (160 ms), porque
/// en directo la frase pasa por la ventana deslizante en posiciones distintas.
const SHIFTS: usize = 2;
/// Energía media mínima (RMS en escala i16) para dar una toma por buena.
pub(crate) const MIN_VOICE_RMS: f32 = 100.0;
/// Los falsos positivos pesan 5 veces más que los aciertos en la pérdida.
const FALSE_POSITIVE_WEIGHT: f32 = 5.0;
const EPOCHS: usize = 100;
const LEARNING_RATE: f32 = 0.05;
const L2: f32 = 0.01;

const MAGIC: &[u8; 4] = b"PWK1";
/// Veces que se repite cada falso positivo marcado por el usuario al entrenar.
const EXTRA_REPEAT: usize = 8;
/// Veces que cuenta cada ventana de la lectura: tu voz tiene que pesar frente a las de fábrica.
const READING_REPEAT: usize = 3;

/// `sigmoid(w · x + b)`.
pub struct LinearModel {
    pub w: Vec<f32>,
    pub b: f32,
}

impl LinearModel {
    pub fn predict(&self, x: &[f32]) -> f32 {
        1.0 / (1.0 + (-(dot(&self.w, x) + self.b)).exp())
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
    /// Tomas del usuario usadas y cuántas de ellas supera el umbral con alguna de sus ventanas.
    /// Es la prueba de que el modelo sigue reconociendo la frase.
    pub takes: usize,
    pub takes_detected: usize,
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
        takes: 0,
        takes_detected: 0,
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

pub(crate) fn rms(block: &[f32]) -> f32 {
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

/// Veces que se repite cada ventana positiva real (clip correcto o duda confirmada): son pocas
/// frente a las ventanas de las tomas y hay que evitar que se pierdan.
const EXTRA_POSITIVE_REPEAT: usize = 4;

/// Entrena con las tomas del usuario y guarda el modelo en `out`. Tarda menos de un segundo
/// sin contar la carga de los modelos. Para usarlo hay que copiarlo a `Paths::custom_model`.
pub fn train_to(paths: &Paths, takes: &[Vec<f32>], out: &Path) -> Result<Report, String> {
    train_with_extra(paths, takes, None, out)
}

/// Como [`train_to`], y además suma lo que hay en `phrase_dir`: los positivos reales (clips
/// marcados como correctos y dudas confirmadas, ver [`phrase_positives`]) y las grabaciones de
/// práctica (ver [`practice_files`]). `takes_detected` solo cuenta `takes`.
pub fn train_with_extra(paths: &Paths, takes: &[Vec<f32>], phrase_dir: Option<&Path>, out: &Path) -> Result<Report, String> {
    let mut features = Features::new(paths)?;
    let mut pos = Vec::new();
    let mut take_ranges = Vec::new();
    for (i, take) in takes.iter().enumerate() {
        let start = pos.len();
        pos.extend(take_windows(&mut features, take).map_err(|e| format!("toma {}: {e}", i + 1))?);
        take_ranges.push(start..pos.len());
    }
    if let Some(dir) = phrase_dir {
        let file = dir.join(POSITIVES_FILE);
        if file.exists() {
            if let Ok(extra) = load_negatives(&file) {
                for _ in 0..EXTRA_POSITIVE_REPEAT {
                    pos.extend_from_slice(&extra);
                }
            }
        }
        for file in practice_files(dir) {
            // Una grabación de práctica dañada no debe impedir entrenar con las demás.
            match read_wav(&file).and_then(|pcm| take_windows(&mut features, &pcm)) {
                Ok(windows) => pos.extend(windows),
                Err(e) => tracing::warn!("voz: práctica {}: {e}", file.display()),
            }
        }
    }
    let mut neg = load_negatives(&paths.model_dir.join("neg_embeddings.bin"))?;
    // Lo que el usuario leyó en voz alta: su voz y su micro diciendo cosas que no son la frase.
    if let Some(file) = phrase_dir.map(|d| d.join(crate::reading::FILE)).filter(|f| f.exists()) {
        match read_wav(&file).and_then(|pcm| all_windows(&mut features, &pcm)) {
            Ok(windows) => {
                for _ in 0..READING_REPEAT {
                    neg.extend_from_slice(&windows);
                }
            }
            Err(e) => tracing::warn!("voz: lectura {}: {e}", file.display()),
        }
    }
    // Los falsos positivos que el usuario ha marcado pesan más que un negativo normal: cada uno
    // se repite para que no se pierda entre las 2000 ventanas de base.
    migrate_negatives(paths);
    if let Some(Ok(extra)) = phrase_dir.map(|d| load_negatives(&d.join(NEGATIVES_FILE))) {
        for _ in 0..EXTRA_REPEAT {
            neg.extend_from_slice(&extra);
        }
    }
    let (model, mut report) = train(&pos, &neg);
    report.takes = takes.len();
    report.takes_detected = take_ranges
        .iter()
        .filter(|r| rows(&pos[r.start..r.end]).iter().any(|w| model.predict(w) >= THRESHOLD))
        .count();
    model.save(out)?;
    Ok(report)
}

/// Todas las ventanas de una grabación larga, una cada 80 ms.
fn all_windows(features: &mut Features, pcm: &[f32]) -> Result<Vec<f32>, String> {
    features.reset();
    let mut out = Vec::new();
    for (i, block) in pcm.as_chunks::<CHUNK>().0.iter().enumerate() {
        features.push(block)?;
        if i + 1 >= WARMUP + EMB_FRAMES {
            out.extend_from_slice(&features.emb_buf);
        }
    }
    if out.is_empty() {
        return Err("la grabación es demasiado corta".into());
    }
    Ok(out)
}

/// Comprueba la lectura: entrena sin su último quinto y cuenta cuántas veces se habría guardado
/// un clip en esa parte, que el modelo no ha visto. `None` si no hay lectura.
pub fn check_reading(paths: &Paths, takes: &[Vec<f32>], phrase_dir: &Path, threshold: f32) -> Result<Option<usize>, String> {
    let file = phrase_dir.join(crate::reading::FILE);
    if !file.exists() {
        return Ok(None);
    }
    let pcm = read_wav(&file)?;
    let (seen, unseen) = pcm.split_at(pcm.len() * 4 / 5);
    // Carpeta aparte con solo la parte que sí se entrena y los positivos y negativos reales.
    let tmp = phrase_dir.join("check.tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let result = (|| {
        for name in [POSITIVES_FILE, NEGATIVES_FILE] {
            if phrase_dir.join(name).exists() {
                std::fs::copy(phrase_dir.join(name), tmp.join(name)).map_err(|e| e.to_string())?;
            }
        }
        write_wav(&tmp.join(crate::reading::FILE), seen)?;
        let model_file = tmp.join("model.bin");
        train_with_extra(paths, takes, Some(&tmp), &model_file)?;
        let model = LinearModel::load(&model_file)?;
        let mut features = Features::new(paths)?;
        let mut trigger = crate::Trigger { quick: true, ..Default::default() };
        let start = std::time::Instant::now();
        let mut fired = 0;
        for (i, window) in all_windows(&mut features, unseen)?.as_chunks::<FEATURES>().0.iter().enumerate() {
            let now = start + std::time::Duration::from_millis(80 * i as u64);
            fired += usize::from(trigger.update(model.predict(window), now, threshold));
        }
        Ok(Some(fired))
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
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

/// Añade una ventana (16×96 valores) al final de un archivo de ventanas, con el mismo formato
/// que `neg_embeddings.bin`.
fn append_window(file: &Path, window: &[f32]) -> Result<(), String> {
    if window.len() != FEATURES {
        return Err("ventana de tamaño inesperado".into());
    }
    let mut all = if file.exists() { load_negatives(file)? } else { Vec::new() };
    all.extend_from_slice(window);
    let mut bytes = Vec::with_capacity(8 + all.len() * 4);
    bytes.extend_from_slice(&((all.len() / FEATURES) as u32).to_le_bytes());
    bytes.extend_from_slice(&(FEATURES as u32).to_le_bytes());
    bytes.extend(all.iter().flat_map(|v| v.to_le_bytes()));
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, file)).map_err(|e| format!("{}: {e}", file.display()))
}

const NEGATIVES_FILE: &str = "extra_neg_embeddings.bin";

/// Archivo con los falsos positivos de una frase. Cada frase tiene los suyos: lo que no debe
/// activar una puede ser justo lo que se dice en otra.
pub fn phrase_negatives(paths: &Paths, phrase: &str) -> PathBuf {
    paths.data_dir.join("voice_phrases").join(phrase).join(NEGATIVES_FILE)
}

/// Hasta la 2.4.1 los falsos positivos eran comunes a todas las frases, en un archivo junto a
/// `config.toml`. Pasan a la frase activa, si todavía no tiene los suyos.
pub fn migrate_negatives(paths: &Paths) {
    let old = paths.data_dir.join(NEGATIVES_FILE);
    if !old.exists() {
        return;
    }
    let Ok(name) = std::fs::read_to_string(paths.data_dir.join("voice_phrases").join("active.txt")) else { return };
    let new = phrase_negatives(paths, name.trim());
    if !name.trim().is_empty() && new.parent().is_some_and(Path::is_dir) && !new.exists() {
        if let Err(e) = std::fs::rename(&old, &new) {
            tracing::warn!("voz: no se pudieron mover los falsos positivos: {e}");
        }
    }
}

/// Añade una ventana a los falsos positivos de la frase `phrase`: el usuario la marcó y las
/// próximas calibraciones de esa frase la tendrán en cuenta.
pub fn add_extra_negative(paths: &Paths, phrase: &str, window: &[f32]) -> Result<(), String> {
    migrate_negatives(paths);
    append_window(&phrase_negatives(paths, phrase), window)
}

const POSITIVES_FILE: &str = "extra_pos_embeddings.bin";

/// Máximo de grabaciones de práctica por frase.
pub const PRACTICE_MAX: usize = 50;

/// Las grabaciones de práctica (`practice_<n>.wav`) de la carpeta de una frase, en orden.
pub fn practice_files(phrase_dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<(u64, PathBuf)> = std::fs::read_dir(phrase_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let n = path.file_name()?.to_str()?.strip_prefix("practice_")?.strip_suffix(".wav")?.parse().ok()?;
            Some((n, path))
        })
        .collect();
    all.sort();
    all.into_iter().map(|(_, p)| p).collect()
}

/// Guarda una grabación de práctica y devuelve su archivo.
pub fn save_practice(phrase_dir: &Path, pcm: &[f32]) -> Result<PathBuf, String> {
    if practice_files(phrase_dir).len() >= PRACTICE_MAX {
        return Err(format!("ya hay {PRACTICE_MAX} prácticas: borra alguna"));
    }
    let mut n = unix_now();
    while phrase_dir.join(format!("practice_{n}.wav")).exists() {
        n += 1;
    }
    let file = phrase_dir.join(format!("practice_{n}.wav"));
    write_wav(&file, pcm)?;
    Ok(file)
}

/// Probabilidad máxima que el modelo de `model_file` da a lo largo de una grabación.
pub fn score(paths: &Paths, model_file: &Path, pcm: &[f32]) -> Result<f32, String> {
    let model = LinearModel::load(model_file)?;
    let mut features = Features::new(paths)?;
    let mut audio = pcm.to_vec();
    audio.extend(std::iter::repeat_n(0.0, CHUNK * 12));
    let mut embeddings = Vec::new();
    for block in audio.as_chunks::<CHUNK>().0 {
        features.push(block)?;
        embeddings.extend_from_slice(features.latest());
    }
    let windows = (embeddings.len() / EMB_DIM).saturating_sub(EMB_FRAMES);
    Ok((WARMUP..=windows).map(|s| model.predict(&embeddings[s * EMB_DIM..(s + EMB_FRAMES) * EMB_DIM])).fold(0.0, f32::max))
}

/// Archivo con las ventanas positivas reales de una frase (clips marcados como correctos y
/// dudas confirmadas). Es de cada frase porque lo que es positivo para una no lo es para otra.
pub fn phrase_positives(paths: &Paths, phrase: &str) -> PathBuf {
    paths.data_dir.join("voice_phrases").join(phrase).join(POSITIVES_FILE)
}

/// Añade una ventana positiva real a la frase `phrase`.
pub fn add_extra_positive(paths: &Paths, phrase: &str, window: &[f32]) -> Result<(), String> {
    append_window(&phrase_positives(paths, phrase), window)
}

/// Escribe PCM mono a 16 kHz (escala i16) como WAV de 16 bits con cabecera de 44 bytes.
pub fn write_wav(path: &Path, pcm: &[f32]) -> Result<(), String> {
    let rate = 16_000u32;
    let data_len = (pcm.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + pcm.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for v in pcm {
        bytes.extend_from_slice(&(v.clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Lee un WAV escrito por [`write_wav`] (cabecera de 44 bytes).
pub fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let data = bytes.get(44..).ok_or_else(|| format!("{} está vacío", path.display()))?;
    Ok(data.as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b))).collect())
}

// --- Dudas: momentos en que el detector dudó sin llegar a disparar ----------------------------
//
// El hilo de voz guarda unos segundos de audio del micro cuando la probabilidad sube a la zona
// de duda y vuelve a bajar sin disparar. El usuario los escucha en el hub y dice si dijo la
// frase («sí») o no («no»). Al reentrenar, los «sí» pasan a ser positivos reales de la frase
// activa y los «no», negativos.

/// Audio guardado por duda: el detector ve la frase en los últimos 1,3 s y necesita ~1 s antes
/// para llenar el espectrograma.
pub const DOUBT_SAMPLES: usize = 16_000 * 3;
/// Probabilidad mínima para que un momento cuente como duda.
pub const DOUBT_MIN_PROB: f32 = 0.3;
/// Máximo de dudas sin revisar que se conservan (se borran las más antiguas).
const DOUBT_MAX: usize = 30;
/// Cuánto vive una duda sin revisar.
const DOUBT_LIFE: std::time::Duration = std::time::Duration::from_secs(3 * 24 * 3600);
/// Segundos mínimos entre dos dudas guardadas, para no llenar la carpeta con una charla larga.
pub const DOUBT_GAP: std::time::Duration = std::time::Duration::from_secs(20);

/// Carpeta de las dudas, junto a `config.toml`.
pub fn doubts_dir(paths: &Paths) -> PathBuf {
    paths.data_dir.join("voice_doubts")
}

/// Una duda guardada: su archivo, cuándo ocurrió y, si el usuario ya la revisó, su respuesta.
#[derive(Clone, Debug, PartialEq)]
pub struct Doubt {
    pub path: PathBuf,
    /// Segundos desde 1970.
    pub when: u64,
    /// `Some(true)`: dijo la frase; `Some(false)`: no la dijo; `None`: sin revisar.
    pub said: Option<bool>,
}

fn parse_doubt(path: PathBuf) -> Option<Doubt> {
    let name = path.file_name()?.to_str()?.strip_suffix(".wav")?.to_string();
    let rest = name.strip_prefix("duda_")?;
    let (secs, label) = match rest.split_once('.') {
        Some((secs, label)) => (secs, Some(label)),
        None => (rest, None),
    };
    let said = match label {
        None => None,
        Some("si") => Some(true),
        Some("no") => Some(false),
        Some(_) => return None,
    };
    Some(Doubt { when: secs.parse().ok()?, said, path })
}

/// Las dudas guardadas, de la más reciente a la más antigua.
pub fn list_doubts(paths: &Paths) -> Vec<Doubt> {
    let mut all: Vec<Doubt> = std::fs::read_dir(doubts_dir(paths)).into_iter().flatten().flatten().filter_map(|e| parse_doubt(e.path())).collect();
    all.sort_by_key(|d| std::cmp::Reverse(d.when));
    all
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Borra las dudas sin revisar que caducaron y las que sobran de [`DOUBT_MAX`]. Las revisadas
/// se conservan hasta que el reentrenamiento las absorbe.
pub fn prune_doubts(paths: &Paths) {
    let now = unix_now();
    let mut pending: Vec<Doubt> = list_doubts(paths).into_iter().filter(|d| d.said.is_none()).collect();
    for (i, d) in pending.drain(..).enumerate() {
        if i >= DOUBT_MAX || now.saturating_sub(d.when) > DOUBT_LIFE.as_secs() {
            let _ = std::fs::remove_file(d.path);
        }
    }
}

/// Guarda el audio de una duda y limpia las antiguas. Devuelve su archivo.
pub fn save_doubt(paths: &Paths, pcm: &[f32]) -> Result<PathBuf, String> {
    let dir = doubts_dir(paths);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut when = unix_now();
    // Dos dudas en el mismo segundo no se pisan.
    while dir.join(format!("duda_{when}.wav")).exists() {
        when += 1;
    }
    let file = dir.join(format!("duda_{when}.wav"));
    write_wav(&file, pcm)?;
    prune_doubts(paths);
    Ok(file)
}

/// Anota la respuesta del usuario a una duda (renombra el archivo).
pub fn label_doubt(doubt: &Doubt, said: bool) -> Result<(), String> {
    let target = doubt.path.with_file_name(format!("duda_{}.{}.wav", doubt.when, if said { "si" } else { "no" }));
    std::fs::rename(&doubt.path, &target).map_err(|e| format!("{}: {e}", doubt.path.display()))
}

/// Borra una duda sin aprender de ella.
pub fn discard_doubt(doubt: &Doubt) {
    let _ = std::fs::remove_file(&doubt.path);
}

/// Ventanas de 16×96 que terminan en el final del audio y en los 2 embeddings anteriores
/// (la duda se guarda justo en el momento de máxima probabilidad, con la frase al final).
fn tail_windows(features: &mut Features, pcm: &[f32]) -> Result<Vec<f32>, String> {
    features.reset();
    let mut embeddings = Vec::new();
    for block in pcm.as_chunks::<CHUNK>().0 {
        features.push(block)?;
        embeddings.extend_from_slice(features.latest());
    }
    let total = embeddings.len() / EMB_DIM;
    if total < WARMUP + EMB_FRAMES {
        return Err("el audio de la duda es demasiado corto".into());
    }
    let last = total - EMB_FRAMES;
    let mut out = Vec::new();
    for start in last.saturating_sub(SHIFTS).max(WARMUP)..=last {
        out.extend_from_slice(&embeddings[start * EMB_DIM..(start + EMB_FRAMES) * EMB_DIM]);
    }
    Ok(out)
}

/// Convierte las dudas ya revisadas en ventanas de entrenamiento y borra su audio: las de «sí»
/// van a los positivos de `phrase` y las de «no» a los falsos positivos. Devuelve cuántas de
/// cada tipo se absorbieron.
pub fn absorb_doubts(paths: &Paths, features: &mut Features, phrase: &str) -> (usize, usize) {
    let (mut yes, mut no) = (0, 0);
    for doubt in list_doubts(paths) {
        let Some(said) = doubt.said else { continue };
        let result = read_wav(&doubt.path).and_then(|pcm| tail_windows(features, &pcm)).and_then(|windows| {
            for w in windows.as_chunks::<FEATURES>().0 {
                if said {
                    add_extra_positive(paths, phrase, w)?;
                } else {
                    add_extra_negative(paths, phrase, w)?;
                }
            }
            Ok(())
        });
        match result {
            Ok(()) => {
                let _ = std::fs::remove_file(&doubt.path);
                if said { yes += 1 } else { no += 1 }
            }
            Err(e) => tracing::warn!("voz: no se pudo aprender de la duda {}: {e}", doubt.path.display()),
        }
    }
    (yes, no)
}

/// Qué pasó al reentrenar una frase con lo aprendido en el uso real.
pub struct Retrained {
    pub report: Report,
    /// Dudas confirmadas como frase y como no frase que se sumaron.
    pub doubts_yes: usize,
    pub doubts_no: usize,
    /// `false` si el modelo nuevo no reconoce bien tus tomas y se ha conservado el anterior.
    pub applied: bool,
}

/// Mínimo de tomas que el modelo nuevo debe seguir reconociendo (3 de cada 4) para sustituir
/// al anterior.
fn takes_ok(report: &Report) -> bool {
    report.takes_detected * 4 >= report.takes * 3
}

/// Reentrena la frase activa con sus tomas, los positivos y negativos reales y las dudas ya
/// revisadas. Solo sustituye el modelo (en `voice_phrases\<frase>\model.bin` y en
/// `custom_wakeword.bin`) si sigue reconociendo tus tomas; si no, deja el anterior.
pub fn retrain_phrase(paths: &Paths, phrase: &str, takes: &[Vec<f32>]) -> Result<Retrained, String> {
    let dir = paths.data_dir.join("voice_phrases").join(phrase);
    let (mut yes, mut no) = (0, 0);
    // Las dudas se convierten en ventanas con los mismos modelos que usa el entrenamiento.
    if list_doubts(paths).iter().any(|d| d.said.is_some()) {
        let mut features = Features::new(paths)?;
        (yes, no) = absorb_doubts(paths, &mut features, phrase);
    }
    let tmp = dir.join("model.tmp");
    let report = train_with_extra(paths, takes, Some(&dir), &tmp)?;
    if !takes_ok(&report) {
        let _ = std::fs::remove_file(&tmp);
        return Ok(Retrained { report, doubts_yes: yes, doubts_no: no, applied: false });
    }
    let model = LinearModel::load(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    model.save(&dir.join("model.bin"))?;
    model.save(&paths.custom_model())?;
    Ok(Retrained { report, doubts_yes: yes, doubts_no: no, applied: true })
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
    fn false_positives_are_kept_per_phrase_and_old_ones_move_to_the_active_one() {
        let dir = std::env::temp_dir().join("poro_test_extra_neg");
        let _ = std::fs::remove_dir_all(&dir);
        let phrases = dir.join("voice_phrases");
        std::fs::create_dir_all(phrases.join("a")).unwrap();
        std::fs::create_dir_all(phrases.join("b")).unwrap();
        let paths = Paths { runtime_dll: dir.clone(), model_dir: dir.clone(), data_dir: dir.clone() };
        // Archivo común de versiones anteriores, con la frase «a» activa.
        append_window(&dir.join(NEGATIVES_FILE), &vec![2.0; FEATURES]).unwrap();
        std::fs::write(phrases.join("active.txt"), "a").unwrap();
        assert!(add_extra_negative(&paths, "a", &[0.0; 10]).is_err());
        add_extra_negative(&paths, "a", &vec![0.5; FEATURES]).unwrap();
        add_extra_negative(&paths, "a", &vec![-1.0; FEATURES]).unwrap();
        assert!(!dir.join(NEGATIVES_FILE).exists());
        let back = load_negatives(&phrase_negatives(&paths, "a")).unwrap();
        assert_eq!(back.len(), 3 * FEATURES);
        assert_eq!((back[0], back[FEATURES], back[2 * FEATURES]), (2.0, 0.5, -1.0));
        assert!(!phrase_negatives(&paths, "b").exists(), "cada frase tiene los suyos");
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
    fn doubts_are_listed_labeled_and_discarded() {
        let dir = std::env::temp_dir().join("poro_test_doubts");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths { runtime_dll: dir.clone(), model_dir: dir.clone(), data_dir: dir.clone() };
        assert!(list_doubts(&paths).is_empty());
        let pcm: Vec<f32> = (0..DOUBT_SAMPLES).map(|i| (i % 100) as f32).collect();
        let a = save_doubt(&paths, &pcm).unwrap();
        let b = save_doubt(&paths, &pcm).unwrap();
        assert_ne!(a, b, "dos dudas seguidas no se pisan");
        assert_eq!(read_wav(&a).unwrap(), pcm);
        let doubts = list_doubts(&paths);
        assert_eq!(doubts.len(), 2);
        assert!(doubts.iter().all(|d| d.said.is_none()));
        label_doubt(&doubts[0], true).unwrap();
        discard_doubt(&doubts[1]);
        let after = list_doubts(&paths);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].said, Some(true));
        assert!(after[0].path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_and_surplus_doubts_are_pruned_but_reviewed_ones_stay() {
        let dir = std::env::temp_dir().join("poro_test_doubts_prune");
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths { runtime_dll: dir.clone(), model_dir: dir.clone(), data_dir: dir.clone() };
        let folder = doubts_dir(&paths);
        std::fs::create_dir_all(&folder).unwrap();
        let now = unix_now();
        let old = now - DOUBT_LIFE.as_secs() - 100;
        std::fs::write(folder.join(format!("duda_{old}.wav")), b"x").unwrap();
        std::fs::write(folder.join(format!("duda_{old}.si.wav")), b"x").unwrap();
        for i in 0..(DOUBT_MAX as u64 + 5) {
            std::fs::write(folder.join(format!("duda_{}.wav", now - 10 - i)), b"x").unwrap();
        }
        prune_doubts(&paths);
        let left = list_doubts(&paths);
        assert_eq!(left.iter().filter(|d| d.said.is_none()).count(), DOUBT_MAX);
        assert!(left.iter().any(|d| d.said == Some(true) && d.when == old), "las revisadas no caducan");
        assert!(left.iter().all(|d| d.said.is_some() || d.when != old));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn positives_are_kept_per_phrase() {
        let dir = std::env::temp_dir().join("poro_test_positives");
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths { runtime_dll: dir.clone(), model_dir: dir.clone(), data_dir: dir.clone() };
        std::fs::create_dir_all(dir.join("voice_phrases").join("a")).unwrap();
        std::fs::create_dir_all(dir.join("voice_phrases").join("b")).unwrap();
        add_extra_positive(&paths, "a", &vec![0.5; FEATURES]).unwrap();
        add_extra_positive(&paths, "a", &vec![0.7; FEATURES]).unwrap();
        assert_eq!(load_negatives(&phrase_positives(&paths, "a")).unwrap().len(), 2 * FEATURES);
        assert!(!phrase_positives(&paths, "b").exists());
        assert!(add_extra_positive(&paths, "a", &[1.0; 3]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_model_must_still_recognize_most_takes() {
        let r = |takes, takes_detected| Report { positives: 0, negatives: 0, positive_mean: 0.0, negative_false_rate: 0.0, takes, takes_detected };
        assert!(takes_ok(&r(8, 8)));
        assert!(takes_ok(&r(8, 6)));
        assert!(!takes_ok(&r(8, 5)));
        assert!(!takes_ok(&r(8, 0)));
    }

    #[test]
    fn practice_recordings_are_listed_in_order_and_capped() {
        let dir = std::env::temp_dir().join("poro_test_practice");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("take1.wav"), b"x").unwrap();
        let a = save_practice(&dir, &[1.0; 100]).unwrap();
        let b = save_practice(&dir, &[2.0; 100]).unwrap();
        assert_eq!(practice_files(&dir), vec![a, b], "las tomas no cuentan como práctica");
        for _ in 2..PRACTICE_MAX {
            save_practice(&dir, &[0.0; 10]).unwrap();
        }
        assert!(save_practice(&dir, &[0.0; 10]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
