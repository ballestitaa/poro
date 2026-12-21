//! Comprobación de actualizaciones contra las releases públicas de GitHub.
//!
//! Se usa `curl.exe` (viene con Windows 10/11) para no llevar una pila TLS propia. Solo se
//! piden la última release del repositorio de Poro y, si el usuario pulsa «Actualizar», el
//! instalador adjunto a esa release. No se envía ningún dato del usuario.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

const API: &str = "https://api.github.com/repos/ballestitaa/poro/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/ballestitaa/poro/releases/download/";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Release más reciente publicada.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// Número de versión sin la `v` inicial, p. ej. `2.0.1`.
    pub version: String,
    /// Dirección del instalador (`Poro-Setup-X.Y.Z.exe`).
    pub installer_url: String,
    /// Huella SHA-256 del instalador, si GitHub la informa.
    pub sha256: Option<String>,
}

fn curl() -> Command {
    let mut c = Command::new("curl.exe");
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Valor de la primera aparición de `"clave": "valor"` en un JSON, buscando desde `from`.
fn json_str(json: &str, key: &str, from: usize) -> Option<(String, usize)> {
    let needle = format!("\"{key}\"");
    let start = json[from..].find(&needle)? + from + needle.len();
    let rest = json[start..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some((rest[..end].to_string(), start))
}

/// Extrae la versión y el instalador del JSON de «última release».
pub fn parse_release(json: &str) -> Option<Release> {
    let (tag, _) = json_str(json, "tag_name", 0)?;
    let version = tag.trim_start_matches('v').to_string();
    let mut at = 0;
    while let Some((url, pos)) = json_str(json, "browser_download_url", at) {
        at = pos;
        let name = url.rsplit('/').next().unwrap_or("");
        if name.starts_with("Poro-Setup-") && name.ends_with(".exe") && url.starts_with(DOWNLOAD_PREFIX) {
            // La huella (`digest`) va en el mismo asset, antes de su dirección: se busca entre el
            // último `"name"` anterior y la dirección.
            let before = &json[..pos];
            let asset = &before[before.rfind("\"name\"").unwrap_or(0)..];
            let sha256 = json_str(asset, "digest", 0)
                .and_then(|(d, _)| d.strip_prefix("sha256:").map(str::to_string));
            return Some(Release { version, installer_url: url, sha256 });
        }
    }
    None
}

/// Compara dos versiones `X.Y.Z` (un sufijo como `-nombre` se ignora): `true` si `latest` es posterior a `current`.
pub fn is_newer(current: &str, latest: &str) -> bool {
    let key = |v: &str| -> Vec<u32> {
        v.trim_start_matches('v')
            .split('.')
            .map(|p| p.trim().chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0))
            .collect()
    };
    key(latest) > key(current)
}

/// Pregunta a GitHub cuál es la última release. `None` si no hay red o no se entiende.
pub fn latest() -> Option<Release> {
    let out = curl()
        .args(["-s", "-L", "--max-time", "15", "-H", "Accept: application/vnd.github+json", "-A", "Poro-updater", API])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_release(&String::from_utf8_lossy(&out.stdout))
}

/// Descarga el instalador a la carpeta temporal y lo ejecuta en modo silencioso: cierra Poro,
/// actualiza conservando los ajustes y lo vuelve a abrir. Espera a que el instalador termine:
/// si quien llama fue cerrado por él, esta función no llega a volver; si vuelve con `Ok`, la
/// actualización está instalada pero este proceso sigue abierto. Con `Err` el mensaje dice qué falló.
pub fn download_and_install(release: &Release) -> Result<(), String> {
    if !release.installer_url.starts_with(DOWNLOAD_PREFIX) {
        return Err("dirección de descarga no válida".into());
    }
    let file: PathBuf = std::env::temp_dir().join(format!("Poro-Setup-{}.exe", release.version));
    let status = curl()
        .args(["-s", "-L", "--fail", "--max-time", "600", "-o"])
        .arg(&file)
        .arg(&release.installer_url)
        .status()
        .map_err(|e| format!("no se pudo descargar: {e}"))?;
    if !status.success() {
        return Err("falló la descarga de la actualización".into());
    }
    if let Some(expected) = &release.sha256 {
        let out = Command::new("certutil.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-hashfile"])
            .arg(&file)
            .arg("SHA256")
            .output()
            .map_err(|e| format!("no se pudo comprobar la descarga: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        if !text.contains(&expected.to_lowercase()) {
            let _ = std::fs::remove_file(&file);
            return Err("la descarga no coincide con la huella publicada; se descarta".into());
        }
    }
    let error_file = std::env::temp_dir().join("poro-setup-error.txt");
    let _ = std::fs::remove_file(&error_file);
    let status = Command::new(&file)
        .arg("--silent")
        .status()
        .map_err(|e| format!("no se pudo lanzar el instalador: {e}"))?;
    if !status.success() {
        let why = std::fs::read_to_string(&error_file).unwrap_or_else(|_| format!("el instalador terminó con {status}"));
        return Err(why);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &str = r#"{"url":"x","tag_name":"v2.1.0","name":"Poro 2.1.0","assets":[{"name":"Poro-Setup-2.1.0.exe","size":1,"digest":"sha256:abc123","browser_download_url":"https://github.com/ballestitaa/poro/releases/download/v2.1.0/Poro-Setup-2.1.0.exe"}]}"#;

    #[test]
    fn parses_version_and_installer() {
        let r = parse_release(JSON).unwrap();
        assert_eq!(r.version, "2.1.0");
        assert!(r.installer_url.ends_with("Poro-Setup-2.1.0.exe"));
        assert_eq!(r.sha256.as_deref(), Some("abc123"));
    }

    #[test]
    fn ignores_installers_from_other_places() {
        let evil = JSON.replace("github.com/ballestitaa/poro", "example.com/x");
        assert!(parse_release(&evil).is_none());
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(is_newer("2.0.0", "2.0.1"));
        assert!(is_newer("1.9.9", "2.0.0"));
        assert!(is_newer("2.0.0", "2.10.0"));
        assert!(!is_newer("2.0.0", "2.0.0"));
        assert!(!is_newer("2.1.0", "2.0.9"));
    }

    /// Consulta real a GitHub: `cargo test -p clipmachine-core -- --ignored real_latest --nocapture`.
    #[test]
    #[ignore = "necesita red"]
    fn real_latest() {
        let r = latest().expect("GitHub responde");
        println!("{r:?}");
        assert!(r.installer_url.starts_with(DOWNLOAD_PREFIX));
    }
}
