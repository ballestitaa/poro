//! Auto-borrado de clips antiguos con un tope de espacio y/o de días. Los clips marcados como
//! favoritos (`favoritos.txt`) y el clip que se acaba de guardar nunca se borran. Los demás van
//! a la papelera de reciclaje, de más antiguo a más nuevo, hasta cumplir los límites.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// Límites de almacenamiento. Cada uno es opcional: sin valor, no se aplica.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionConfig {
    /// Espacio máximo que pueden ocupar los clips, en GB.
    pub max_gb: Option<f32>,
    /// Antigüedad máxima de un clip, en días.
    pub max_days: Option<u32>,
}

impl RetentionConfig {
    pub fn is_active(&self) -> bool {
        self.max_gb.is_some() || self.max_days.is_some()
    }
}

/// Un clip de la carpeta de clips.
#[derive(Clone, Debug)]
pub struct ClipFile {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub size: u64,
}

/// Clave con la que `favoritos.txt` identifica un clip (la misma que usa el hub).
fn path_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// Los `.mp4` de la carpeta de clips y de sus subcarpetas de juego (un nivel), como la biblioteca.
pub fn scan(root: &Path) -> Vec<ClipFile> {
    let mut clips = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0u8)];
    while let Some((dir, depth)) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                if depth < 1 {
                    stack.push((path, depth + 1));
                }
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
                clips.push(ClipFile { path, modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), size: meta.len() });
            }
        }
    }
    clips
}

/// Favoritos guardados en `favoritos.txt` dentro de `state_dir`.
pub fn favorites(state_dir: &Path) -> HashSet<String> {
    std::fs::read_to_string(state_dir.join("favoritos.txt"))
        .map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_lowercase).collect())
        .unwrap_or_default()
}

/// Qué clips hay que borrar. El tope de espacio cuenta todos los clips (también los que no se
/// pueden borrar); se borra por antigüedad hasta que el total baja del tope.
pub fn select(
    mut clips: Vec<ClipFile>,
    favorites: &HashSet<String>,
    protect: Option<&Path>,
    config: &RetentionConfig,
    now: SystemTime,
) -> Vec<PathBuf> {
    let max_bytes = config.max_gb.map(|gb| (f64::from(gb.max(0.0)) * 1_073_741_824.0) as u64);
    let max_age = config.max_days.map(|d| Duration::from_secs(u64::from(d) * 86_400));
    let mut total: u64 = clips.iter().map(|c| c.size).sum();
    clips.sort_by_key(|c| c.modified);
    let mut doomed = Vec::new();
    for clip in clips {
        let kept = favorites.contains(&path_key(&clip.path)) || protect.is_some_and(|p| path_key(p) == path_key(&clip.path));
        if kept {
            continue;
        }
        let too_old = max_age.is_some_and(|max| now.duration_since(clip.modified).is_ok_and(|age| age > max));
        let too_big = max_bytes.is_some_and(|max| total > max);
        if too_old || too_big {
            total = total.saturating_sub(clip.size);
            doomed.push(clip.path);
        }
    }
    doomed
}

/// Manda el archivo a la papelera de reciclaje.
pub fn recycle(path: &Path) -> bool {
    use windows::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW};
    let mut from: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0) as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() }
}

/// Aplica los límites a la carpeta de clips y devuelve cuántos clips mandó a la papelera.
/// `state_dir` es donde está `favoritos.txt`; `protect` es el clip que se acaba de guardar.
pub fn enforce(root: &Path, state_dir: &Path, config: &RetentionConfig, protect: Option<&Path>) -> usize {
    if !config.is_active() {
        return 0;
    }
    let doomed = select(scan(root), &favorites(state_dir), protect, config, SystemTime::now());
    let mut removed = 0;
    for path in doomed {
        if recycle(&path) {
            // La ventana del disparo por voz (si la hay) va con su clip.
            let _ = std::fs::remove_file(path.with_extension("emb"));
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_073_741_824;

    fn clip(name: &str, age_days: u64, size: u64) -> ClipFile {
        ClipFile {
            path: PathBuf::from(format!(r"C:\Clips\Juego\{name}.mp4")),
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 - age_days * 86_400),
            size,
        }
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    fn names(paths: Vec<PathBuf>) -> Vec<String> {
        paths.iter().map(|p| p.file_stem().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn nothing_is_deleted_without_limits() {
        let clips = vec![clip("a", 400, GB)];
        assert!(select(clips, &HashSet::new(), None, &RetentionConfig::default(), now()).is_empty());
    }

    #[test]
    fn deletes_the_oldest_until_under_the_size_limit() {
        let clips = vec![clip("nuevo", 1, GB), clip("viejo", 30, GB), clip("medio", 10, GB)];
        let config = RetentionConfig { max_gb: Some(2.0), max_days: None };
        assert_eq!(names(select(clips, &HashSet::new(), None, &config, now())), ["viejo"]);
        let clips = vec![clip("nuevo", 1, GB), clip("viejo", 30, GB), clip("medio", 10, GB)];
        let config = RetentionConfig { max_gb: Some(1.0), max_days: None };
        assert_eq!(names(select(clips, &HashSet::new(), None, &config, now())), ["viejo", "medio"]);
    }

    #[test]
    fn deletes_clips_older_than_the_day_limit() {
        let clips = vec![clip("nuevo", 2, GB), clip("viejo", 40, GB)];
        let config = RetentionConfig { max_gb: None, max_days: Some(30) };
        assert_eq!(names(select(clips, &HashSet::new(), None, &config, now())), ["viejo"]);
    }

    #[test]
    fn favorites_and_the_protected_clip_are_never_deleted() {
        let clips = vec![clip("fav", 100, GB), clip("recien", 90, GB), clip("otro", 80, GB)];
        let favorites: HashSet<String> = [r"c:\clips\juego\fav.mp4".to_string()].into();
        let protect = PathBuf::from(r"C:\CLIPS\Juego\recien.mp4");
        let config = RetentionConfig { max_gb: Some(0.1), max_days: Some(1) };
        assert_eq!(names(select(clips, &favorites, Some(&protect), &config, now())), ["otro"]);
    }

    #[test]
    fn scan_finds_clips_in_game_folders_and_enforce_skips_favorites() {
        let dir = std::env::temp_dir().join("poro_test_retention");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Juego")).unwrap();
        for name in ["a.mp4", "b.mp4"] {
            std::fs::write(dir.join("Juego").join(name), vec![0u8; 10]).unwrap();
        }
        std::fs::write(dir.join("Juego").join("notas.txt"), "x").unwrap();
        assert_eq!(scan(&dir).len(), 2);
        let fav = dir.join("Juego").join("a.mp4");
        std::fs::write(dir.join("favoritos.txt"), format!("{}\n", path_key(&fav))).unwrap();
        let config = RetentionConfig { max_gb: Some(0.0), max_days: None };
        let removed = enforce(&dir, &dir, &config, None);
        assert_eq!(removed, 1);
        assert!(fav.exists());
        assert!(!dir.join("Juego").join("b.mp4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
