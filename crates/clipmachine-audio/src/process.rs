//! Localiza el proceso raíz de un ejecutable (el Application Loopback incluye su árbol).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

fn normalize(exe: &str) -> String {
    let e = exe.trim().to_ascii_lowercase();
    if e.ends_with(".exe") { e } else { format!("{e}.exe") }
}

/// (PID, PID del padre, ejecutable en minúsculas)
type Process = (u32, u32, String);

/// La lista de procesos, compartida durante medio segundo: las pistas que esperan a su aplicación
/// la piden todas a la vez, cada 2 s, y recorrerla es lo más caro que hacen.
fn processes() -> Arc<Vec<Process>> {
    static CACHE: Mutex<Option<(Instant, Arc<Vec<Process>>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match &*cache {
        Some((at, list)) if at.elapsed() < Duration::from_millis(500) => list.clone(),
        _ => {
            let list = Arc::new(list_processes());
            *cache = Some((Instant::now(), list.clone()));
            list
        }
    }
}

fn list_processes() -> Vec<Process> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            out.push((
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase(),
            ));
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    out
}

/// PID del proceso más antiguo cuyo padre no es del mismo ejecutable.
pub fn find_root(exe: &str) -> Option<u32> {
    let wanted = normalize(exe);
    let all = processes();
    let matching: Vec<_> = all.iter().filter(|p| p.2 == wanted).collect();
    matching
        .iter()
        .filter(|p| !matching.iter().any(|q| q.0 == p.1))
        .map(|p| p.0)
        .min()
}

/// Raíz de captura para una pista de aplicación. Si el juego en marcha cuelga del mismo
/// árbol (p. ej. Roblox lanzado desde el navegador), capturar la raíz metería el audio del
/// juego en esta pista; en ese caso se usa el proceso de la misma app que tiene una sesión
/// de audio y no es el juego ni uno de sus ancestros (en Chromium, el servicio de audio).
pub fn find_track_root(exe: &str, game: Option<u32>, sessions: impl Fn() -> Vec<u32>) -> Option<u32> {
    let root = find_root(exe)?;
    let Some(game) = game else { return Some(root) };
    let all = processes();
    let parent = |pid: u32| all.iter().find(|p| p.0 == pid).map(|p| p.1);
    let mut chain = vec![game];
    let mut cur = game;
    while let Some(par) = parent(cur) {
        if par == 0 || chain.contains(&par) {
            break;
        }
        chain.push(par);
        cur = par;
    }
    if !chain.contains(&root) || root == game {
        return Some(root);
    }
    let wanted = normalize(exe);
    sessions().into_iter().filter(|pid| !chain.contains(pid)).find(|pid| all.iter().any(|p| p.0 == *pid && p.2 == wanted))
}

/// Ejecutables que nunca son "el juego" aunque estén en primer plano a pantalla completa.
const NOT_GAMES: [&str; 15] = [
    "explorer.exe", "dwm.exe", "searchhost.exe", "startmenuexperiencehost.exe", "shellexperiencehost.exe",
    "applicationframehost.exe", "textinputhost.exe", "lockapp.exe", "discord.exe", "spotify.exe", "chrome.exe",
    "msedge.exe", "firefox.exe", "vlc.exe", "brave.exe",
];

/// Carpetas típicas de lanzadores: un juego allí cuenta aunque esté en ventana.
const GAME_DIRS: [&str; 6] =
    ["\\steamapps\\common\\", "\\epic games\\", "\\riot games\\", "\\gog galaxy\\games\\", "\\ubisoft game launcher\\games\\", "\\xboxgames\\"];

fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

pub(crate) fn alive(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok() && code == 259; // STILL_ACTIVE
        let _ = CloseHandle(h);
        ok
    }
}

/// Proceso en primer plano si parece un juego: ocupa todo el monitor (pantalla completa o
/// sin bordes) o vive en una carpeta de lanzador de juegos.
fn foreground_game() -> Option<u32> {
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }
        let path = image_path(pid)?.to_ascii_lowercase();
        let exe = path.rsplit('\\').next().unwrap_or_default();
        if NOT_GAMES.contains(&exe) || exe.starts_with("clipmachine") || exe.starts_with("poro") {
            return None;
        }
        if GAME_DIRS.iter().any(|d| path.contains(d)) {
            return Some(pid);
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
            return None;
        }
        let m = info.rcMonitor;
        (rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom).then_some(pid)
    }
}

/// Nombre legible del juego: la carpeta del juego dentro de Steam/Epic/etc. si vive en una,
/// y si no el nombre del ejecutable sin sufijos técnicos. Seguro como nombre de carpeta.
pub fn game_label(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    let from_dir = GAME_DIRS.iter().find_map(|d| {
        let i = lower.find(d)? + d.len();
        let rest = &path[i..];
        let first = rest.split('\\').next()?;
        (rest.contains('\\') && !first.is_empty()).then(|| first.to_string())
    });
    let raw = from_dir.unwrap_or_else(|| {
        let file = path.rsplit('\\').next().unwrap_or_default();
        let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
        let mut s = stem.to_string();
        for suffix in ["-win64-shipping", "-win64", "_x64", "_win64", "-shipping", "_dx12", "_dx11"] {
            if s.to_ascii_lowercase().ends_with(suffix) {
                s.truncate(s.len() - suffix.len());
            }
        }
        s.replace(['_', '-'], " ")
    });
    let clean: String = raw.chars().filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')).collect();
    let clean = clean.trim().trim_end_matches('.').trim().to_string();
    if clean.is_empty() { "Juego".into() } else { clean }
}

/// Detecta el juego en curso. Se queda con el último hasta que se cierra o aparece otro
/// en primer plano, para que no se pierda al hacer alt-tab.
#[derive(Default)]
pub struct GameWatcher {
    current: Option<u32>,
}

impl GameWatcher {
    pub fn poll(&mut self) -> Option<u32> {
        if let Some(pid) = foreground_game() {
            self.current = Some(pid);
        } else if self.current.is_some_and(|p| !alive(p)) {
            self.current = None;
        }
        self.current
    }

    /// Nombre de carpeta del juego en curso, o `None` si no hay ninguno.
    pub fn name(&mut self) -> Option<String> {
        let pid = self.poll()?;
        image_path(pid).map(|p| game_label(&p))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn game_labels() {
        use super::game_label;
        assert_eq!(game_label(r"C:\Program Files (x86)\Steam\steamapps\common\Counter-Strike Global Offensive\game\bin\win64\cs2.exe"), "Counter-Strike Global Offensive");
        assert_eq!(game_label(r"D:\Juegos\Valorant-Win64-Shipping.exe"), "Valorant");
        assert_eq!(game_label(r"D:\x\my_game.exe"), "my game");
    }

    use super::*;

    #[test]
    fn finds_own_process_and_ignores_missing() {
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().into_owned();
        assert!(find_root(&name).is_some());
        assert!(find_root(&name.to_ascii_uppercase()).is_some());
        assert!(find_root("definitely-not-running-xyz.exe").is_none());
    }
}
