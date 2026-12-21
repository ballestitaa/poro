//! Carátulas de los juegos. Se buscan por nombre en la tienda de Steam y, si no está, en la App
//! Store y en Wikipedia: son públicas y no piden clave ni cuenta. Lo único que se envía es el
//! nombre del juego. Cada carátula se descarga una vez y se guarda en `caratulas\`; el usuario
//! puede poner la imagen que quiera en su lugar.

use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use eframe::egui;

use crate::library::NO_GAME;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Ancho máximo con el que se carga una carátula en memoria.
const WIDTH: u32 = 300;
/// Cuánto se recuerda que un juego no tiene carátula antes de volver a buscarla.
const RETRY: Duration = Duration::from_secs(7 * 24 * 3600);

/// Ejecutables cuyo nombre no es el del juego: (carpeta de los clips, nombre real).
const NAMES: [(&str, &str); 14] = [
    ("RobloxPlayerBeta", "Roblox"),
    ("FortniteClient", "Fortnite"),
    ("FortniteClient Win64 Shipping", "Fortnite"),
    ("javaw", "Minecraft"),
    ("Minecraft.Windows", "Minecraft"),
    ("LeagueClientUx", "League of Legends"),
    ("VALORANT", "Valorant"),
    ("Counter-Strike Global Offensive", "Counter-Strike 2"),
    ("cs2", "Counter-Strike 2"),
    ("r5apex", "Apex Legends"),
    ("r5apex dx12", "Apex Legends"),
    ("GTA5", "Grand Theft Auto V"),
    ("RocketLeague", "Rocket League"),
    ("brave", "Brave"),
];
/// Programas que se graban a pantalla completa pero no son juegos: no se buscan.
const NOT_GAMES: [&str; 8] = ["brave", "chrome", "firefox", "msedge", "opera", "discord", "vlc", "explorer"];

/// Nombre para mostrar de un juego. La carpeta de los clips no cambia.
pub fn display_name(game: &str) -> &str {
    NAMES.iter().find(|(exe, _)| exe.eq_ignore_ascii_case(game)).map_or(game, |(_, name)| name)
}

fn searchable(game: &str) -> bool {
    game != "Escritorio" && game != NO_GAME && !NOT_GAMES.iter().any(|n| n.eq_ignore_ascii_case(game))
}

enum Job {
    Load(String),
    /// Olvidar lo guardado y volver a buscar.
    Again(String),
    /// Usar una imagen del usuario.
    Custom(String, PathBuf),
}

pub struct Covers {
    covers: HashMap<String, Option<egui::TextureHandle>>,
    jobs: Sender<Job>,
    done: Receiver<(String, Option<egui::ColorImage>)>,
}

impl Covers {
    pub fn new(state_dir: &Path, repaint: impl Fn() + Send + 'static) -> Self {
        let (jobs, jobs_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let dir = state_dir.join("caratulas");
        let _ = std::thread::Builder::new().name("caratulas".into()).spawn(move || {
            if crate::video::init_thread().is_err() {
                return;
            }
            while let Ok(job) = jobs_rx.recv() {
                if done_tx.send(run(&dir, job)).is_err() {
                    return;
                }
                repaint();
            }
        });
        Self { covers: HashMap::new(), jobs, done }
    }

    /// Carátula de un juego, si ya está. La primera vez la pide.
    pub fn get(&mut self, game: &str) -> Option<egui::TextureHandle> {
        if let Some(c) = self.covers.get(game) {
            return c.clone();
        }
        self.covers.insert(game.to_string(), None);
        let _ = self.jobs.send(Job::Load(game.to_string()));
        None
    }

    pub fn search_again(&mut self, game: &str) {
        let _ = self.jobs.send(Job::Again(game.to_string()));
    }

    pub fn use_image(&mut self, game: &str, image: PathBuf) {
        let _ = self.jobs.send(Job::Custom(game.to_string(), image));
    }

    /// Recoge las carátulas terminadas.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((game, image)) = self.done.try_recv() {
            let options = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
            let texture = image.map(|i| ctx.load_texture(format!("caratula:{game}"), i, options));
            self.covers.insert(game, texture);
        }
    }
}

fn run(dir: &Path, job: Job) -> (String, Option<egui::ColorImage>) {
    let _ = std::fs::create_dir_all(dir);
    let game = match &job {
        Job::Load(g) | Job::Again(g) | Job::Custom(g, _) => g.clone(),
    };
    let (file, missing) = (dir.join(format!("{game}.img")), dir.join(format!("{game}.no")));
    match job {
        Job::Load(_) => {}
        Job::Again(_) => {
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(&missing);
        }
        Job::Custom(_, source) => {
            // Una imagen que no se puede leer no pisa la que hubiera.
            if decode(&source).is_some() {
                let _ = std::fs::copy(&source, &file);
            }
        }
    }
    if let Some(image) = decode(&file) {
        return (game, Some(image));
    }
    let recent = std::fs::metadata(&missing).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e < RETRY));
    if !searchable(&game) || recent {
        return (game, None);
    }
    match find(display_name(&game), &file) {
        Ok(true) => {}
        // Sin red no se apunta nada: se reintenta la próxima vez que se abra el hub.
        Err(()) => return (game, None),
        Ok(false) => {
            let _ = std::fs::write(&missing, b"");
        }
    }
    let image = decode(&file);
    (game, image)
}

/// Pide una dirección con sus parámetros. `None` si falla la conexión o la respuesta es un error.
fn get(url: &str, params: &[(&str, &str)], out: Option<&Path>) -> Option<Vec<u8>> {
    let mut c = std::process::Command::new("curl.exe");
    c.creation_flags(CREATE_NO_WINDOW).args(["-s", "-L", "--fail", "--proto", "=https", "--proto-redir", "=https", "--max-time", "12", "--max-filesize", "8000000", "-A", "Poro", "-G"]);
    for (k, v) in params {
        c.arg("--data-urlencode").arg(format!("{k}={v}"));
    }
    if let Some(out) = out {
        c.arg("-o").arg(out);
    }
    let r = c.arg(url).output().ok()?;
    r.status.success().then_some(r.stdout)
}

fn get_json(url: &str, params: &[(&str, &str)]) -> Option<serde_json::Value> {
    serde_json::from_slice(&get(url, params, None)?).ok()
}

/// Solo letras y números en minúscula: «Counter-Strike™ 2» y «counter strike 2» son el mismo juego.
fn plain(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Identificador e imagen pequeña del juego de Steam que se llama exactamente así.
fn steam_match(json: &serde_json::Value, name: &str) -> Option<(u64, String)> {
    let item = json["items"].as_array()?.iter().find(|i| i["name"].as_str().is_some_and(|n| plain(n) == plain(name)))?;
    Some((item["id"].as_u64()?, item["tiny_image"].as_str().unwrap_or_default().to_string()))
}

/// Icono del juego en la App Store: mismo nombre, o ese nombre seguido de un subtítulo.
fn apple_match(json: &serde_json::Value, name: &str) -> Option<String> {
    let item = json["results"].as_array()?.iter().find(|i| {
        let track = i["trackName"].as_str().unwrap_or_default();
        let title = track.split([':', '–']).next().unwrap_or_default();
        i["primaryGenreName"] == "Games" && (plain(track) == plain(name) || plain(title) == plain(name))
    })?;
    item["artworkUrl512"].as_str().map(str::to_string)
}

/// Busca y descarga la carátula en `file`. `Err` si no se pudo preguntar.
fn find(name: &str, file: &Path) -> Result<bool, ()> {
    let part = file.with_extension("tmp");
    let fetch = |url: &str| {
        let ok = url.starts_with("https://") && get(url, &[], Some(&part)).is_some() && decode(&part).is_some() && std::fs::rename(&part, file).is_ok();
        let _ = std::fs::remove_file(&part);
        ok
    };
    let steam = get_json("https://store.steampowered.com/api/storesearch/", &[("term", name), ("l", "english"), ("cc", "US")]).ok_or(())?;
    if let Some((id, small)) = steam_match(&steam, name) {
        let base = format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{id}");
        if fetch(&format!("{base}/library_600x900.jpg")) || fetch(&format!("{base}/header.jpg")) || fetch(&small) {
            return Ok(true);
        }
    }
    let apple = get_json("https://itunes.apple.com/search", &[("term", name), ("entity", "software"), ("limit", "10"), ("country", "US")]).ok_or(())?;
    if apple_match(&apple, name).is_some_and(|url| fetch(&url)) {
        return Ok(true);
    }
    // Aquí un nombre que no existe responde 404, así que el fallo no significa que no haya red.
    let page = name.replace(' ', "_");
    if !page.chars().all(|c| c.is_alphanumeric() || "_-'.".contains(c)) {
        return Ok(false);
    }
    let wiki = get_json(&format!("https://en.wikipedia.org/api/rest_v1/page/summary/{page}"), &[]);
    let url = wiki.filter(|w| w["description"].as_str().is_some_and(|d| d.contains("video game"))).and_then(|w| w["thumbnail"]["source"].as_str().map(str::to_string));
    Ok(url.is_some_and(|u| fetch(&u)))
}

/// Lee una imagen (JPG, PNG, WebP…) con el decodificador de Windows, reducida a `WIDTH`.
fn decode(path: &Path) -> Option<egui::ColorImage> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    if !path.exists() {
        return None;
    }
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &decoder.GetFrame(0).ok()?).ok()?;
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 12_000 || h > 12_000 {
            return None;
        }
        let (dw, dh) = if w > WIDTH { (WIDTH, (h * WIDTH / w).max(1)) } else { (w, h) };
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(&source, dw, dh, WICBitmapInterpolationModeFant).ok()?;
        let mut rgba = vec![0u8; (dw * dh * 4) as usize];
        scaler.CopyPixels(std::ptr::null(), dw * 4, &mut rgba).ok()?;
        Some(egui::ColorImage::from_rgba_unmultiplied([dw as usize, dh as usize], &rgba))
    }
}

/// Recorte de la textura que llena `rect` sin deformarla (centrado, y hacia arriba si sobra alto).
pub fn fill_uv(tex: &egui::TextureHandle, rect: egui::Rect) -> egui::Rect {
    let size = tex.size_vec2();
    let (have, want) = (size.x / size.y, rect.width() / rect.height());
    if have > want {
        let w = want / have;
        egui::Rect::from_min_max(egui::pos2((1.0 - w) / 2.0, 0.0), egui::pos2((1.0 + w) / 2.0, 1.0))
    } else {
        let h = have / want;
        let top = (1.0 - h) * 0.3;
        egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(1.0, top + h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_executables_get_their_real_name() {
        assert_eq!(display_name("RobloxPlayerBeta"), "Roblox");
        assert_eq!(display_name("Hollow Knight"), "Hollow Knight");
        assert!(searchable("RobloxPlayerBeta"));
        assert!(!searchable("brave") && !searchable("Escritorio") && !searchable(NO_GAME));
    }

    #[test]
    fn only_the_same_game_matches() {
        let steam = serde_json::json!({"items": [
            {"name": "Rust - Voice Props Pack", "id": 1, "tiny_image": "a"},
            {"name": "Rust™", "id": 252490, "tiny_image": "b"}]});
        assert_eq!(steam_match(&steam, "Rust"), Some((252_490, "b".into())));
        assert_eq!(steam_match(&steam, "Roblox"), None);
        let apple = serde_json::json!({"results": [
            {"trackName": "Minecraft Education", "primaryGenreName": "Education", "artworkUrl512": "x"},
            {"trackName": "Minecraft: Play with Friends!", "primaryGenreName": "Games", "artworkUrl512": "y"}]});
        assert_eq!(apple_match(&apple, "Minecraft"), Some("y".into()));
        assert_eq!(apple_match(&apple, "Valorant"), None);
    }

    /// Descarga carátulas de verdad: necesita red.
    #[test]
    #[ignore]
    fn downloads_real_covers() {
        crate::video::init_thread().unwrap();
        let dir = std::env::temp_dir().join(format!("poro_caratulas_{}", std::process::id()));
        for game in ["Rust", "RobloxPlayerBeta", "VALORANT", "Minecraft", "League of Legends", "cs2"] {
            let (_, image) = run(&dir, Job::Load(game.into()));
            println!("{game}: {:?}", image.as_ref().map(|i| i.size));
            assert!(image.is_some(), "{game} sin carátula");
        }
        assert!(run(&dir, Job::Load("juego que no existe xyzzy".into())).1.is_none());
        assert!(dir.join("juego que no existe xyzzy.no").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
