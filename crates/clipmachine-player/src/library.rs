//! Biblioteca de clips: búsqueda en disco, favoritos y miniaturas (con caché en disco).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, SystemTime};

use eframe::egui;

use crate::edit::Edit;
use crate::video;

/// Ancho máximo de las miniaturas guardadas.
const THUMB_WIDTH: usize = 480;
/// Nombre con el que se agrupan los clips que no están en una carpeta de juego.
pub const NO_GAME: &str = "Sin juego";

pub struct Clip {
    pub path: PathBuf,
    pub game: String,
    pub modified: SystemTime,
    pub size: u64,
    pub duration_us: Option<u64>,
    pub thumb: Option<egui::TextureHandle>,
    requested: bool,
}

struct Done {
    path: PathBuf,
    image: Option<egui::ColorImage>,
    duration_us: u64,
}

pub struct Library {
    root: PathBuf,
    pub clips: Vec<Clip>,
    favorites: HashSet<String>,
    favorites_file: PathBuf,
    /// Clips ya abiertos; los demás llevan la marca «Nuevo».
    seen: HashSet<String>,
    seen_file: PathBuf,
    /// Sin `vistos.txt` (primera vez), lo que ya había no cuenta como nuevo.
    seed_seen: bool,
    /// Recorte y volúmenes de cada clip.
    edits: HashMap<String, Edit>,
    edits_file: PathBuf,
    jobs: Sender<(PathBuf, u64)>,
    done: Receiver<Done>,
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// Identificador estable de un clip para la caché: ruta, tamaño y fecha de modificación.
fn cache_key(path: &Path, size: u64, modified: SystemTime) -> u64 {
    let secs = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{}|{size}|{secs}", path_key(path)).bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn read_png(path: &Path) -> Option<egui::ColorImage> {
    let file = fs::File::open(path).ok()?;
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgb => buf[..info.buffer_size()]
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        _ => return None,
    };
    Some(egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba))
}

pub fn write_png(path: &Path, w: usize, h: usize, rgba: &[u8]) -> Option<()> {
    let rgb: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let file = fs::File::create(path).ok()?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header().ok()?.write_image_data(&rgb).ok()
}

/// Hilo que prepara miniaturas: primero busca en la caché y, si no hay, decodifica un fotograma.
fn worker(
    cache_dir: Option<PathBuf>,
    jobs: &Receiver<(PathBuf, u64)>,
    done: &Sender<Done>,
    repaint: &(dyn Fn() + Send),
) {
    if video::init_thread().is_err() {
        return;
    }
    // Caché existente: clave -> duración en ms (va en el nombre del archivo).
    let mut cached: HashMap<u64, u64> = HashMap::new();
    if let Some(dir) = &cache_dir {
        let _ = fs::create_dir_all(dir);
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some((key, rest)) = name.split_once('_') {
                if let (Ok(k), Some(ms)) = (
                    u64::from_str_radix(key, 16),
                    rest.strip_suffix(".png")
                        .and_then(|m| m.parse::<u64>().ok()),
                ) {
                    cached.insert(k, ms);
                }
            }
        }
    }
    while let Ok((path, key)) = jobs.recv() {
        let from_cache = cache_dir.as_ref().and_then(|dir| {
            let ms = *cached.get(&key)?;
            Some((
                read_png(&dir.join(format!("{key:016x}_{ms}.png")))?,
                ms * 1000,
            ))
        });
        let (image, duration_us) = if let Some((img, d)) = from_cache {
            (Some(img), d)
        } else {
            match video::thumbnail(&path, THUMB_WIDTH) {
                Ok((frame, duration)) => {
                    if let Some(dir) = &cache_dir {
                        let ms = duration / 1000;
                        if write_png(
                            &dir.join(format!("{key:016x}_{ms}.png")),
                            frame.width,
                            frame.height,
                            &frame.rgba,
                        )
                        .is_some()
                        {
                            cached.insert(key, ms);
                        }
                    }
                    (
                        Some(egui::ColorImage::from_rgba_unmultiplied(
                            [frame.width, frame.height],
                            &frame.rgba,
                        )),
                        duration,
                    )
                }
                Err(e) => {
                    tracing::warn!("miniatura de {}: {e}", path.display());
                    (None, 0)
                }
            }
        };
        if done
            .send(Done {
                path,
                image,
                duration_us,
            })
            .is_err()
        {
            return;
        }
        repaint();
    }
}

impl Library {
    pub fn new(root: PathBuf, state_dir: &Path, repaint: impl Fn() + Send + 'static) -> Self {
        let favorites_file = state_dir.join("favoritos.txt");
        let favorites = fs::read_to_string(&favorites_file)
            .map(|t| {
                t.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_lowercase)
                    .collect()
            })
            .unwrap_or_default();
        let seen_file = state_dir.join("vistos.txt");
        let seen_text = fs::read_to_string(&seen_file);
        let seed_seen = seen_text.is_err();
        let seen = seen_text.unwrap_or_default().lines().filter(|l| !l.is_empty()).map(str::to_string).collect();
        let edits_file = state_dir.join("ediciones.txt");
        let edits = fs::read_to_string(&edits_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t').and_then(|(key, rest)| Some((key.to_string(), Edit::parse(rest)?))))
            .collect();
        let (jobs_tx, jobs_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let cache_dir = Some(state_dir.join("miniaturas"));
        let _ = std::thread::Builder::new()
            .name("miniaturas".into())
            .spawn(move || worker(cache_dir, &jobs_rx, &done_tx, &repaint));
        Self {
            root,
            clips: Vec::new(),
            favorites,
            favorites_file,
            seen,
            seen_file,
            seed_seen,
            edits,
            edits_file,
            jobs: jobs_tx,
            done: done_rx,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// La carpeta de clips cambió en los ajustes: se vuelve a empezar desde la nueva.
    pub fn set_root(&mut self, root: PathBuf) {
        if root != self.root {
            self.root = root;
            self.clips.clear();
            self.rescan();
        }
    }

    pub fn is_favorite(&self, p: &Path) -> bool {
        self.favorites.contains(&path_key(p))
    }

    pub fn toggle_favorite(&mut self, p: &Path) {
        let k = path_key(p);
        if !self.favorites.remove(&k) {
            self.favorites.insert(k);
        }
        self.save_favorites();
    }

    fn save_favorites(&self) {
        let mut lines: Vec<&String> = self.favorites.iter().collect();
        lines.sort();
        let text = lines
            .iter()
            .map(|l| l.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = fs::write(&self.favorites_file, text);
    }

    /// Un clip cambió de nombre o de carpeta: el favorito, la marca de visto y los ajustes lo siguen.
    pub fn moved(&mut self, from: &Path, to: &Path) {
        let (from, to) = (path_key(from), path_key(to));
        if self.favorites.remove(&from) {
            self.favorites.insert(to.clone());
            self.save_favorites();
        }
        if self.seen.remove(&from) {
            self.seen.insert(to.clone());
            self.save_seen();
        }
        if let Some(e) = self.edits.remove(&from) {
            self.edits.insert(to, e);
            self.save_edits();
        }
    }

    pub fn is_new(&self, p: &Path) -> bool {
        !self.seen.contains(&path_key(p))
    }

    pub fn mark_seen(&mut self, p: &Path) {
        if self.seen.insert(path_key(p)) {
            self.save_seen();
        }
    }

    fn save_seen(&self) {
        let mut lines: Vec<&str> = self.seen.iter().map(String::as_str).collect();
        lines.sort_unstable();
        let _ = fs::write(&self.seen_file, lines.join("\n"));
    }

    pub fn edit(&self, p: &Path) -> Option<&Edit> {
        self.edits.get(&path_key(p))
    }

    /// Recuerda los ajustes de un clip (o los olvida si vuelve a estar como el original).
    pub fn set_edit(&mut self, p: &Path, edit: Edit) {
        let key = path_key(p);
        let changed = if edit.is_default() {
            self.edits.remove(&key).is_some()
        } else if self.edits.get(&key) == Some(&edit) {
            false
        } else {
            self.edits.insert(key, edit);
            true
        };
        if changed {
            self.save_edits();
        }
    }

    fn save_edits(&self) {
        let mut lines: Vec<String> = self.edits.iter().map(|(k, e)| format!("{k}\t{}", e.to_text())).collect();
        lines.sort();
        let _ = fs::write(&self.edits_file, lines.join("\n"));
    }

    /// Mueve un clip a la carpeta de otro juego (con la ventana del disparo por voz, si la tiene).
    pub fn move_to_game(&mut self, path: &Path, game: &str) -> Result<PathBuf, String> {
        let folder = game_folder(game).ok_or("ese nombre de juego no vale")?;
        let dir = if folder.is_empty() { self.root.clone() } else { self.root.join(folder) };
        let new = dir.join(path.file_name().ok_or("el clip no tiene nombre")?);
        if path_key(&new) == path_key(path) {
            return Ok(new);
        }
        if new.exists() {
            return Err("ya hay un clip con ese nombre en ese juego".into());
        }
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        fs::rename(path, &new).map_err(|e| e.to_string())?;
        let _ = fs::rename(path.with_extension("emb"), new.with_extension("emb"));
        self.moved(path, &new);
        Ok(new)
    }

    /// Vuelve a leer la carpeta: añade clips nuevos, quita los borrados y pide miniaturas.
    pub fn rescan(&mut self) {
        let mut found: Vec<(PathBuf, String, SystemTime, u64)> = Vec::new();
        let mut stack = vec![(self.root.clone(), 0u8, NO_GAME.to_string())];
        while let Some((dir, depth, game)) = stack.pop() {
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_dir() {
                    if depth < 1 {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let name = if name.eq_ignore_ascii_case("Desktop") {
                            "Escritorio".to_string()
                        } else {
                            name
                        };
                        stack.push((path, depth + 1, name));
                    }
                } else if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
                {
                    found.push((
                        path,
                        game.clone(),
                        meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        meta.len(),
                    ));
                }
            }
        }
        let mut old: HashMap<PathBuf, Clip> =
            self.clips.drain(..).map(|c| (c.path.clone(), c)).collect();
        for (path, game, modified, size) in found {
            let mut clip = match old.remove(&path) {
                Some(c) if c.size == size && c.modified == modified => c,
                _ => Clip {
                    path: path.clone(),
                    game: game.clone(),
                    modified,
                    size,
                    duration_us: None,
                    thumb: None,
                    requested: false,
                },
            };
            clip.game = game;
            if !clip.requested {
                clip.requested = true;
                let _ = self
                    .jobs
                    .send((path.clone(), cache_key(&path, size, modified)));
            }
            self.clips.push(clip);
        }
        self.clips.sort_by_key(|c| std::cmp::Reverse(c.modified));
        if std::mem::take(&mut self.seed_seen) {
            self.seen.extend(self.clips.iter().map(|c| path_key(&c.path)));
            self.save_seen();
        }
    }

    /// Recoge las miniaturas terminadas. Devuelve `true` si llegó alguna.
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut any = false;
        while let Ok(d) = self.done.try_recv() {
            any = true;
            if let Some(c) = self.clips.iter_mut().find(|c| c.path == d.path) {
                if d.duration_us > 0 {
                    c.duration_us = Some(d.duration_us);
                }
                if let Some(img) = d.image {
                    c.thumb = Some(ctx.load_texture(
                        format!("thumb:{}", d.path.display()),
                        img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }
        any
    }

    /// Juegos con clips, del que tiene el clip más reciente al más antiguo, con su recuento.
    pub fn games(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for c in &self.clips {
            match out.iter_mut().find(|(g, _)| *g == c.game) {
                Some((_, n)) => *n += 1,
                None => out.push((c.game.clone(), 1)),
            }
        }
        out
    }

    pub fn favorite_count(&self) -> usize {
        self.clips
            .iter()
            .filter(|c| self.is_favorite(&c.path))
            .count()
    }

    pub fn total_size(&self) -> u64 {
        self.clips.iter().map(|c| c.size).sum()
    }
}

/// Carpeta (dentro de la de clips) que corresponde a un juego; vacía es la raíz. `None` si el
/// nombre no sirve como carpeta.
pub fn game_folder(game: &str) -> Option<String> {
    let clean: String = game.chars().filter(|c| !"\\/:*?\"<>|".contains(*c) && !c.is_control()).collect();
    match clean.trim().trim_end_matches(['.', ' ']) {
        "" => None,
        NO_GAME => Some(String::new()),
        "Escritorio" => Some("Desktop".into()),
        other => Some(other.to_string()),
    }
}

pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.1} MB")
    }
}

pub fn duration_text(us: u64) -> String {
    let s = (us + 500_000) / 1_000_000;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn ago_text(t: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(t)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    match secs {
        0..=59 => "hace unos segundos".into(),
        60..=3599 => format!("hace {} min", secs / 60),
        3600..=86_399 => format!("hace {} h", secs / 3600),
        86_400..=2_591_999 => {
            let d = secs / 86_400;
            if d == 1 {
                "ayer".into()
            } else {
                format!("hace {d} días")
            }
        }
        _ => format!("hace {} meses", secs / 2_592_000),
    }
}

/// Fecha y hora local aproximada (UTC más el desfase de Windows) para el panel de detalles.
pub fn date_text(t: SystemTime) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() / 100)
        + 116_444_736_000_000_000;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return String::new();
        }
    }
    const MONTHS: [&str; 12] = [
        "enero",
        "febrero",
        "marzo",
        "abril",
        "mayo",
        "junio",
        "julio",
        "agosto",
        "septiembre",
        "octubre",
        "noviembre",
        "diciembre",
    ];
    format!(
        "{} de {} de {} · {:02}:{:02}",
        local.wDay,
        MONTHS[(local.wMonth as usize).clamp(1, 12) - 1],
        local.wYear,
        local.wHour,
        local.wMinute
    )
}

/// Manda el archivo a la papelera de reciclaje.
pub fn recycle(path: &Path) -> bool {
    clipmachine_core::retention::recycle(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_duration_and_size() {
        assert_eq!(duration_text(30_000_000), "0:30");
        assert_eq!(duration_text(95_400_000), "1:35");
        assert_eq!(size_text(55 * 1_048_576), "55.0 MB");
        assert_eq!(size_text(3 * 1_073_741_824), "3.0 GB");
    }

    #[test]
    fn cache_key_changes_with_file_but_not_with_slashes() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let a = cache_key(Path::new("C:/Clips/a.mp4"), 10, t);
        assert_eq!(a, cache_key(Path::new(r"C:\clips\A.mp4"), 10, t));
        assert_ne!(a, cache_key(Path::new("C:/Clips/a.mp4"), 11, t));
        assert_ne!(
            a,
            cache_key(Path::new("C:/Clips/a.mp4"), 10, t + Duration::from_secs(1))
        );
    }

    #[test]
    fn moving_a_clip_keeps_its_marks_and_old_clips_are_not_new() {
        let dir = std::env::temp_dir().join(format!("poro_move_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Desktop")).unwrap();
        let old = dir.join("Desktop").join("a.mp4");
        fs::write(&old, b"x").unwrap();
        fs::write(old.with_extension("emb"), b"x").unwrap();
        let mut lib = Library::new(dir.clone(), &dir, || {});
        lib.rescan();
        assert!(!lib.is_new(&old));
        fs::write(dir.join("b.mp4"), b"x").unwrap();
        lib.rescan();
        assert!(lib.is_new(&dir.join("b.mp4")));
        lib.toggle_favorite(&old);
        lib.set_edit(&old, Edit { trim: Some((1.0, 2.0)), tracks: Vec::new() });
        let new = lib.move_to_game(&old, "Roblox").unwrap();
        assert_eq!(new, dir.join("Roblox").join("a.mp4"));
        assert!(new.exists() && new.with_extension("emb").exists() && !old.exists());
        // Todo sigue al clip, también al reabrir la biblioteca.
        let again = Library::new(dir.clone(), &dir, || {});
        assert!(again.is_favorite(&new) && !again.is_new(&new) && again.edit(&new).is_some());
        assert_eq!(game_folder("Escritorio").as_deref(), Some("Desktop"));
        assert_eq!(game_folder(" ../ "), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rescan_groups_by_game_folder_and_tracks_favorites() {
        let dir = std::env::temp_dir().join(format!("poro_lib_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Roblox")).unwrap();
        fs::create_dir_all(dir.join("Desktop")).unwrap();
        fs::write(dir.join("Roblox").join("a.mp4"), b"x").unwrap();
        fs::write(dir.join("Desktop").join("b.mp4"), b"x").unwrap();
        fs::write(dir.join("c.mp4"), b"x").unwrap();
        fs::write(dir.join("notas.txt"), b"x").unwrap();
        let mut lib = Library::new(dir.clone(), &dir, || {});
        lib.rescan();
        let mut games: Vec<String> = lib.games().into_iter().map(|(g, _)| g).collect();
        games.sort();
        assert_eq!(games, ["Escritorio", "Roblox", NO_GAME]);
        let a = dir.join("Roblox").join("a.mp4");
        assert!(!lib.is_favorite(&a));
        lib.toggle_favorite(&a);
        assert!(lib.is_favorite(&a));
        assert_eq!(lib.favorite_count(), 1);
        // Los favoritos sobreviven a reabrir la biblioteca.
        let mut again = Library::new(dir.clone(), &dir, || {});
        again.rescan();
        assert!(again.is_favorite(&a));
        let _ = fs::remove_dir_all(&dir);
    }
}
