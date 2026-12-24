//! «Copiar para Discord»: deja el clip en el portapapeles como archivo (se pega con Ctrl+V). Si
//! pesa más de lo que admite Discord gratis (10 MB), antes lo recomprime con `ffmpeg` a unos
//! 8,5 MB. El resultado va a una carpeta de la carpeta temporal, no a la biblioteca de clips.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicU32;

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};

use crate::edit::Edit;

/// Por debajo de esto se copia el original tal cual (el límite de Discord son 10 MB).
const COPY_AS_IS_BYTES: u64 = 9_500_000;
/// Tamaño al que apunta la recompresión (con margen para el contenedor y el control de bitrate).
const TARGET_BYTES: f64 = 8_500_000.0;
/// Lo máximo que se acepta del resultado antes de reintentar con menos bitrate.
const MAX_RESULT_BYTES: u64 = 9_800_000;
const AUDIO_BPS: f64 = 128_000.0;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CF_HDROP: u32 = 15;

/// Busca `ffmpeg.exe`: junto a Poro, en el PATH o en los paquetes de WinGet.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let path_dirs = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    let direct = exe_dir.into_iter().chain(path_dirs).map(|d| d.join("ffmpeg.exe")).find(|p| p.is_file());
    if direct.is_some() {
        return direct;
    }
    let winget = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\WinGet\Packages");
    for package in std::fs::read_dir(winget).ok()?.flatten() {
        if !package.file_name().to_string_lossy().to_lowercase().contains("ffmpeg") {
            continue;
        }
        // `<paquete>\ffmpeg-X-full_build\bin\ffmpeg.exe`
        for build in std::fs::read_dir(package.path()).into_iter().flatten().flatten() {
            let candidate = build.path().join(r"bin\ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Plan de recompresión para que quepa en Discord: bitrate de vídeo y, si hace falta, altura.
#[derive(Debug, PartialEq)]
pub struct Plan {
    pub video_bps: u32,
    pub height: Option<u32>,
}

/// Calcula el bitrate de vídeo para llenar `TARGET_BYTES * scale` con el audio mezclado a 128 kbps.
/// `None` si el clip es tan largo que no saldría nada decente.
pub fn plan(duration_s: f64, has_audio: bool, scale: f64) -> Option<Plan> {
    if duration_s <= 0.0 {
        return None;
    }
    let audio = if has_audio { AUDIO_BPS } else { 0.0 };
    let video = TARGET_BYTES * scale * 8.0 / duration_s - audio;
    if video < 250_000.0 {
        return None;
    }
    let height = match video {
        v if v < 700_000.0 => Some(480),
        v if v < 1_500_000.0 => Some(720),
        _ => None,
    };
    Some(Plan { video_bps: video as u32, height })
}

fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("poro-discord")
}

fn encode(ffmpeg: &Path, input: &Path, output: &Path, plan: &Plan, audio_tracks: usize, nvenc: bool) -> Result<(), String> {
    let bps = plan.video_bps.to_string();
    let buf = (u64::from(plan.video_bps) * 2).to_string();
    let mut cmd = Command::new(ffmpeg);
    cmd.creation_flags(CREATE_NO_WINDOW).args(["-y", "-hide_banner", "-loglevel", "error", "-i"]).arg(input).args(["-map", "0:v:0"]);
    match audio_tracks {
        0 => {
            cmd.arg("-an");
        }
        1 => {
            cmd.args(["-map", "0:a:0", "-c:a", "aac", "-b:a", "128k", "-ac", "2"]);
        }
        n => {
            // Poro guarda cada fuente en su pista y Discord solo reproduce la primera: se mezclan todas.
            let inputs: String = (0..n).map(|i| format!("[0:a:{i}]")).collect();
            cmd.args(["-filter_complex", &format!("{inputs}amix=inputs={n}:normalize=0,alimiter=limit=0.95[a]")]);
            cmd.args(["-map", "[a]", "-c:a", "aac", "-b:a", "128k", "-ac", "2"]);
        }
    }
    if let Some(h) = plan.height {
        cmd.args(["-vf", &format!("scale=-2:{h}")]);
    }
    if nvenc {
        cmd.args(["-c:v", "h264_nvenc", "-preset", "p5", "-rc", "vbr", "-b:v", &bps, "-maxrate", &bps, "-bufsize", &buf]);
    } else {
        cmd.args(["-c:v", "libx264", "-preset", "veryfast", "-b:v", &bps, "-maxrate", &bps, "-bufsize", &buf]);
    }
    cmd.args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]).arg(output);
    let out = cmd.output().map_err(|e| format!("no se pudo ejecutar ffmpeg: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let text = String::from_utf8_lossy(&out.stderr);
        Err(text.lines().last().unwrap_or("ffmpeg falló").to_string())
    }
}

/// Devuelve el archivo que hay que copiar: el original si ya cabe, o una versión recomprimida.
pub fn prepare(input: &Path, duration_s: f64, audio_tracks: usize) -> Result<PathBuf, String> {
    let size = std::fs::metadata(input).map_err(|e| e.to_string())?.len();
    if size <= COPY_AS_IS_BYTES {
        return Ok(input.to_path_buf());
    }
    let ffmpeg = find_ffmpeg().ok_or("el clip pesa más de 9,5 MB y hace falta ffmpeg para reducirlo; no lo encuentro (instálalo con «winget install Gyan.FFmpeg»)")?;
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "clip".into());
    let output = dir.join(format!("{stem}-discord.mp4"));
    // Dos intentos: el segundo con menos bitrate por si el primero se pasó de tamaño.
    for scale in [1.0, 0.8] {
        let plan = plan(duration_s, audio_tracks > 0, scale).ok_or("el clip es demasiado largo para que quepa en 10 MB con una calidad aceptable")?;
        // NVENC primero; si falla (otra GPU, sin controlador) se usa la CPU.
        if encode(&ffmpeg, input, &output, &plan, audio_tracks, true).is_err() {
            encode(&ffmpeg, input, &output, &plan, audio_tracks, false)?;
        }
        if std::fs::metadata(&output).map_err(|e| e.to_string())?.len() <= MAX_RESULT_BYTES {
            // Se limpian las copias de otros clips.
            for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                if old.path() != output {
                    let _ = std::fs::remove_file(old.path());
                }
            }
            return Ok(output);
        }
    }
    Err("no se consiguió reducir el clip por debajo de 10 MB".into())
}

/// Copia el clip para Discord. Si tiene recorte o volúmenes cambiados, se copia esa versión
/// (sin tocar el original ni pedir dónde guardarla). Devuelve el aviso para el usuario.
pub fn share(path: &Path, edit: Option<&Edit>) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("no se pudo leer el clip: {e}"))?;
    let mut clip = crate::mp4::parse(&bytes)?;
    drop(bytes);
    let mut source = path.to_path_buf();
    // Un recuerdo con otro número de pistas no es de este clip.
    let edit = edit.filter(|e| e.tracks.len() == clip.audio.len() && e.changes_clip());
    if let Some(edit) = edit {
        source = render(path, &clip, edit)?;
        let bytes = std::fs::read(&source).map_err(|e| e.to_string())?;
        clip = crate::mp4::parse(&bytes)?;
    }
    let file = prepare(&source, clip.duration_us() as f64 / 1e6, clip.audio.len())?;
    copy_file_to_clipboard(&file)?;
    let mb = std::fs::metadata(&file).map_or(0.0, |m| m.len() as f64 / 1e6);
    let what = if edit.is_some() { "Copiada tu versión editada" } else { "Copiado" };
    Ok(format!("{what} ({mb:.1} MB): pégalo en Discord con Ctrl+V."))
}

/// Escribe en la carpeta temporal la versión editada, con una sola pista ya mezclada.
fn render(path: &Path, clip: &crate::mp4::Mp4Clip, edit: &Edit) -> Result<PathBuf, String> {
    let names: Vec<String> = clip.audio.iter().map(|t| t.name.clone()).collect();
    let tracks = clip.audio.iter().map(|t| crate::audio::decode(&t.packets)).collect::<Result<Vec<_>, _>>()?;
    let dir = std::env::temp_dir().join("poro-discord-edit");
    // Fuera las copias de veces anteriores.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "clip".into());
    let out = dir.join(format!("{stem}_editado.mp4"));
    let range = edit.trim.map_or((0, u64::MAX), |(a, b)| ((a * 1e6) as u64, (b * 1e6) as u64));
    crate::export::export(clip, &names, &tracks, &edit.gains(), false, range, &out, &AtomicU32::new(0))?;
    Ok(out)
}

/// Pone el archivo en el portapapeles como una lista de archivos (`CF_HDROP`), igual que al copiarlo en el Explorador.
pub fn copy_file_to_clipboard(path: &Path) -> Result<(), String> {
    let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0, 0]).collect();
    // DROPFILES: desplazamiento de la lista (20), punto (8 bytes), fNC y fWide (UTF-16).
    let mut bytes = Vec::with_capacity(20 + wide.len() * 2);
    for v in [20u32, 0, 0, 0, 1] {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    for c in &wide {
        bytes.extend_from_slice(&c.to_le_bytes());
    }
    unsafe {
        OpenClipboard(Some(HWND::default())).map_err(|e| format!("no se pudo abrir el portapapeles: {e}"))?;
        let result = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| e.to_string())?;
            let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()).map_err(|e| e.to_string())?;
            let ptr = GlobalLock(mem).cast::<u8>();
            if ptr.is_null() {
                return Err("no se pudo reservar memoria".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            let _ = GlobalUnlock(mem);
            // Tras `SetClipboardData` la memoria pasa a ser del portapapeles.
            SetClipboardData(CF_HDROP, Some(HANDLE(mem.0))).map_err(|e| e.to_string())?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_fits_the_target_and_shrinks_long_clips() {
        // 30 s con audio: (8.5 MB * 8 / 30) - 128 kbps ≈ 2.1 Mbps, sin reducir resolución.
        let p = plan(30.0, true, 1.0).unwrap();
        assert!((2_100_000..2_200_000).contains(&p.video_bps), "{}", p.video_bps);
        assert_eq!(p.height, None);
        // 60 s: poco bitrate (~1 Mbps), se baja a 720p; 90 s, a 480p.
        assert_eq!(plan(60.0, true, 1.0).unwrap().height, Some(720));
        assert_eq!(plan(90.0, true, 1.0).unwrap().height, Some(480));
        // 5 min no cabe con una calidad decente.
        assert!(plan(300.0, true, 1.0).is_none());
        // El segundo intento deja menos bitrate que el primero.
        assert!(plan(30.0, true, 0.8).unwrap().video_bps < p.video_bps);
        assert!(plan(0.0, true, 1.0).is_none());
    }

    #[test]
    fn small_clips_are_copied_as_they_are() {
        let file = std::env::temp_dir().join("poro_discord_test.mp4");
        std::fs::write(&file, vec![0u8; 1000]).unwrap();
        assert_eq!(prepare(&file, 10.0, 2).unwrap(), file);
        let _ = std::fs::remove_file(&file);
    }

    /// Con `ffmpeg` real: `cargo test -p clipmachine-player -- --ignored recompresses --nocapture`.
    /// Genera un clip sintético de 30 s a 1080p con dos pistas de audio, lo reduce y lo copia al
    /// portapapeles (sustituye lo que hubiera en él).
    #[test]
    #[ignore = "necesita ffmpeg y toca el portapapeles"]
    fn recompresses_a_big_clip_and_copies_it() {
        let ffmpeg = find_ffmpeg().expect("ffmpeg");
        let dir = std::env::temp_dir().join("poro_discord_big");
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("grande.mp4");
        let status = Command::new(&ffmpeg)
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=60:duration=30"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=30", "-f", "lavfi", "-i", "sine=frequency=880:duration=30"])
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:a", "-c:v", "libx264", "-b:v", "24M", "-c:a", "aac"])
            .arg(&big)
            .status()
            .unwrap();
        assert!(status.success());
        let before = std::fs::metadata(&big).unwrap().len();
        assert!(before > COPY_AS_IS_BYTES, "{before}");
        let started = std::time::Instant::now();
        let out = prepare(&big, 30.0, 2).unwrap();
        let after = std::fs::metadata(&out).unwrap().len();
        println!("{} MB -> {} MB en {:?}", before / 1_000_000, after as f64 / 1e6, started.elapsed());
        assert!(after < 10_000_000 && after > 5_000_000, "{after}");
        let check = Command::new(&ffmpeg).args(["-v", "error", "-i"]).arg(&out).args(["-f", "null", "-"]).status().unwrap();
        assert!(check.success(), "el resultado no se decodifica");
        copy_file_to_clipboard(&out).unwrap();
    }
}
