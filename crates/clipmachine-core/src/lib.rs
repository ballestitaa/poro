//! Tipos comunes: reloj QPC, paquetes codificados, snapshot y configuración.

pub mod retention;
pub mod update;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
    THREAD_PRIORITY,
};

/// Timestamp monotónico derivado de QueryPerformanceCounter (microsegundos).
pub type QpcUs = u64;

/// Lee el reloj maestro.
pub fn now_us() -> QpcUs {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0;
        // No puede fallar desde Windows XP.
        unsafe { QueryPerformanceFrequency(&mut f) }.expect("QueryPerformanceFrequency");
        f
    });
    let mut t = 0;
    unsafe { QueryPerformanceCounter(&mut t) }.expect("QueryPerformanceCounter");
    (t as u128 * 1_000_000 / freq as u128) as u64
}

/// Paquete de vídeo codificado (un Access Unit completo, Annex-B).
#[derive(Clone, Debug)]
pub struct EncodedVideoPacket {
    pub pts_us: QpcUs,
    pub duration_us: u32,
    pub sequence: u64,
    pub is_idr: bool,
    pub payload: Arc<[u8]>,
}

/// Paquete de audio codificado (un frame AAC-LC, 1024 muestras).
#[derive(Clone, Debug)]
pub struct EncodedAudioPacket {
    pub pts_us: QpcUs,
    pub sample_count: u32,
    pub sample_rate: u32,
    /// Todo el frame de entrada era silencio digital.
    pub silent: bool,
    pub payload: Arc<[u8]>,
}

/// Pista de audio de un clip.
#[derive(Clone, Debug)]
pub struct AudioClipTrack {
    pub name: String,
    pub packets: Vec<EncodedAudioPacket>,
}

/// Copia inmutable de una ventana del ring buffer (clones O(1) de los payloads).
#[derive(Clone, Debug, Default)]
pub struct ClipSnapshot {
    /// PTS del IDR inicial; base para normalizar timestamps.
    pub base_qpc: QpcUs,
    pub end_qpc: QpcUs,
    /// Geometría del vídeo codificado.
    pub width: u32,
    pub height: u32,
    pub video: Vec<EncodedVideoPacket>,
    /// En el orden de la lista de pistas.
    pub audio: Vec<AudioClipTrack>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StretchMode {
    /// Estira la fuente completa sobre el lienzo (juegos 4:3 stretched).
    #[default]
    ForceFill,
    /// Conserva la relación de aspecto con barras negras.
    Letterbox,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ColorConfig {
    /// LUT 3D `.cube` opcional.
    pub lut_path: Option<PathBuf>,
    /// 0 = sin cambio; rango útil -1..1.
    pub vibrance: f32,
    /// 1 = sin cambio.
    pub saturation: f32,
    pub gamma: f32,
    pub contrast: f32,
    pub brightness: f32,
    /// Blanco SDR en nits para tone-mapping cuando el escritorio está en HDR.
    pub hdr_sdr_white_nits: f32,
}

impl Default for ColorConfig {
    fn default() -> Self {
        Self {
            lut_path: None,
            vibrance: 0.0,
            saturation: 1.0,
            gamma: 1.0,
            contrast: 1.0,
            brightness: 0.0,
            hdr_sdr_white_nits: 200.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VideoEncoderConfig {
    /// Lienzo de salida; 0x0 = resolución nativa del monitor al arrancar.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

impl Default for VideoEncoderConfig {
    fn default() -> Self {
        Self { width: 0, height: 0, fps: 60, bitrate_bps: 24_000_000 }
    }
}

/// Disparo por voz. Usa la primera pista de micrófono ya capturada.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    /// Guardar un clip al decir «poro clipea eso». (Las claves antiguas `phrase` y
    /// `cooldown_seconds` de configuraciones anteriores se ignoran.)
    pub enabled: bool,
    /// Probabilidad mínima (0.45 a 0.85) para dar por buena la frase: más baja detecta más
    /// fácil y se equivoca más; más alta exige hablar claro.
    pub threshold: f32,
    /// Guardar unos segundos de audio del micro cuando el detector duda sin disparar, para que
    /// el usuario diga en el hub si dijo la frase y la voz aprenda de ello. Solo con una frase
    /// personalizada; se borran solos a los 3 días.
    pub save_doubts: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self { enabled: true, threshold: 0.65, save_doubts: true }
    }
}

/// `%USERPROFILE%\Videos\Poro`.
pub fn default_output_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Videos").join("Poro"))
        .unwrap_or_else(|| PathBuf::from("clips"))
}

/// Modificadores de `RegisterHotKey`.
pub const MOD_ALT: u32 = 0x1;
pub const MOD_CONTROL: u32 = 0x2;
pub const MOD_SHIFT: u32 = 0x4;
pub const MOD_WIN: u32 = 0x8;

/// Interpreta `F9`, `Ctrl+Shift+F9`, `Alt+C`... y devuelve (modificadores, tecla virtual).
pub fn parse_hotkey(text: &str) -> Option<(u32, u32)> {
    let mut mods = 0;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        let up = part.to_ascii_uppercase();
        let bit = match up.as_str() {
            "CTRL" | "CONTROL" => MOD_CONTROL,
            "ALT" => MOD_ALT,
            "SHIFT" => MOD_SHIFT,
            "WIN" => MOD_WIN,
            _ => 0,
        };
        if bit != 0 {
            mods |= bit;
            continue;
        }
        let vk = match up.as_bytes() {
            [b'F', rest @ ..] if !rest.is_empty() => {
                let n: u32 = std::str::from_utf8(rest).ok()?.parse().ok()?;
                (1..=24).contains(&n).then(|| 0x6F + n)
            }
            [c @ (b'A'..=b'Z' | b'0'..=b'9')] => Some(u32::from(*c)),
            _ => None,
        }?;
        if key.replace(vk).is_some() {
            return None;
        }
    }
    key.map(|k| (mods, k))
}

pub const MAX_TRACKS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    /// Loopback del dispositivo de render predeterminado (todo el sistema).
    System,
    /// Micrófono predeterminado.
    Microphone,
    /// Solo el audio de un proceso (y sus hijos), vía Application Loopback.
    Process,
    /// Audio del juego en primer plano (pantalla completa o de un lanzador), detectado solo.
    Game,
}

/// Una pista de audio del clip. `name` es único y se usa como id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackConfig {
    pub name: String,
    pub kind: TrackKind,
    /// Nombre del ejecutable (`Discord.exe`); solo para `kind = "process"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Ganancia en dB aplicada a la pista (0 = sin cambio). Útil si el volumen de Windows
    /// es bajo: la captura es posterior al volumen y el clip sale flojo.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gain_db: f32,
    /// Nombre del dispositivo de audio (micrófono o salida) para `system` y `microphone`.
    /// Sin él se usa el predeterminado de Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

impl TrackConfig {
    pub fn system(name: &str) -> Self {
        Self { name: name.into(), kind: TrackKind::System, process: None, gain_db: 0.0, device: None }
    }

    pub fn microphone(name: &str) -> Self {
        Self { name: name.into(), kind: TrackKind::Microphone, process: None, gain_db: 0.0, device: None }
    }

    pub fn process(name: &str, exe: &str) -> Self {
        Self { name: name.into(), kind: TrackKind::Process, process: Some(exe.into()), gain_db: 0.0, device: None }
    }

    pub fn game(name: &str) -> Self {
        Self { name: name.into(), kind: TrackKind::Game, process: None, gain_db: 0.0, device: None }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError(m));
        if self.name.trim().is_empty() || self.name.len() > 64 {
            return bad("el nombre de pista debe tener 1..=64 caracteres".into());
        }
        if !(-24.0..=48.0).contains(&self.gain_db) {
            return bad(format!("pista '{}': la ganancia debe estar entre -24 y 48 dB", self.name));
        }
        if self.device.is_some() && !matches!(self.kind, TrackKind::System | TrackKind::Microphone) {
            return bad(format!("pista '{}': `device` solo aplica a system y microphone", self.name));
        }
        let exe = self.process.as_deref().map(str::trim).unwrap_or("");
        match self.kind {
            TrackKind::Process if exe.is_empty() => bad(format!("pista '{}': falta `process`", self.name)),
            TrackKind::System | TrackKind::Microphone | TrackKind::Game if self.process.is_some() => {
                bad(format!("pista '{}': `process` solo aplica a kind = \"process\"", self.name))
            }
            _ => Ok(()),
        }
    }
}

/// Pistas por defecto: sistema, juego, Discord, Spotify y micrófono.
pub fn default_tracks() -> Vec<TrackConfig> {
    vec![
        TrackConfig::system("Sistema"),
        TrackConfig::game("Juego"),
        TrackConfig::process("Discord", "Discord.exe"),
        TrackConfig::process("Musica", "Spotify.exe"),
        TrackConfig::microphone("Microfono"),
    ]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Índice de monitor entre los conectados a la GPU NVIDIA (sin NVIDIA, entre todos).
    pub monitor: u32,
    /// Segundos que conserva el replay buffer.
    pub buffer_seconds: u32,
    pub stretch: StretchMode,
    /// Carpeta donde se guardan los clips (se crea si no existe).
    pub output_dir: PathBuf,
    /// Segundos hacia atrás que incluye cada clip (<= `buffer_seconds`).
    pub clip_seconds: u32,
    /// Atajo global para guardar un clip, p. ej. `F9` o `Ctrl+Shift+F9`.
    pub hotkey: String,
    /// Tarjeta de aviso al guardar un clip.
    pub popup: bool,
    /// Broma: un poro gigante ocupa la pantalla un momento al guardar un clip.
    pub giant_poro: bool,
    /// Sonido al guardar un clip.
    pub sound: bool,
    pub video: VideoEncoderConfig,
    pub color: ColorConfig,
    pub voice: VoiceConfig,
    /// Borrado automático de clips antiguos (desactivado por defecto).
    pub retention: retention::RetentionConfig,
    /// Pistas de audio, en el orden en que se muxean. Vacío = clips sin audio.
    pub tracks: Vec<TrackConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            monitor: 0,
            buffer_seconds: 35,
            stretch: StretchMode::default(),
            output_dir: default_output_dir(),
            clip_seconds: 30,
            hotkey: "F9".into(),
            popup: true,
            giant_poro: true,
            sound: true,
            video: VideoEncoderConfig::default(),
            color: ColorConfig::default(),
            voice: VoiceConfig::default(),
            retention: retention::RetentionConfig::default(),
            tracks: default_tracks(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("configuración inválida: {0}")]
pub struct ConfigError(pub String);

impl Config {
    pub fn validate(&self) -> Result<(), ConfigError> {
        let v = &self.video;
        let fail = |m: &str| Err(ConfigError(m.into()));
        if !(0.45..=0.85).contains(&self.voice.threshold) {
            return fail("voice.threshold debe estar entre 0.45 y 0.85");
        }
        if !(1..=240).contains(&v.fps) {
            return fail("video.fps debe estar en 1..=240");
        }
        if (v.width == 0) != (v.height == 0) {
            return fail("video.width y video.height: ambos 0 o ambos > 0");
        }
        if !v.width.is_multiple_of(2) || !v.height.is_multiple_of(2) || v.width > 4096 || v.height > 4096 {
            return fail("lienzo H.264: dimensiones pares y <= 4096");
        }
        if !(500_000..=200_000_000).contains(&v.bitrate_bps) {
            return fail("video.bitrate_bps fuera de 0.5..200 Mbps");
        }
        if !(1..=600).contains(&self.buffer_seconds) {
            return fail("buffer_seconds debe estar en 1..=600");
        }
        if !(self.color.gamma > 0.0 && self.color.hdr_sdr_white_nits > 0.0) {
            return fail("color.gamma y color.hdr_sdr_white_nits deben ser > 0");
        }
        if !(1..=self.buffer_seconds).contains(&self.clip_seconds) {
            return fail("clip_seconds debe estar en 1..=buffer_seconds");
        }
        if parse_hotkey(&self.hotkey).is_none() {
            return fail("hotkey inválido: usa p. ej. F9 o Ctrl+Shift+F9");
        }
        if self.output_dir.as_os_str().is_empty() {
            return fail("output_dir no puede estar vacío");
        }
        self.validate_tracks()
    }

    /// Comprueba pistas válidas, nombres únicos (sin distinguir mayúsculas) y el máximo.
    pub fn validate_tracks(&self) -> Result<(), ConfigError> {
        if self.tracks.len() > MAX_TRACKS {
            return Err(ConfigError(format!("máximo {MAX_TRACKS} pistas")));
        }
        for (i, t) in self.tracks.iter().enumerate() {
            t.validate()?;
            if self.tracks[..i].iter().any(|o| o.name.eq_ignore_ascii_case(&t.name)) {
                return Err(ConfigError(format!("pista duplicada: '{}'", t.name)));
            }
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|e| ConfigError(format!("{}: {e}", path.display())))?;
        let config: Self = toml::from_str(&text).map_err(|e| ConfigError(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    /// Escritura atómica (`.tmp` -> rename).
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let err = |e: &dyn std::fmt::Display| ConfigError(format!("{}: {e}", path.display()));
        let text = toml::to_string_pretty(self).map_err(|e| err(&e))?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        std::fs::write(&tmp, text).map_err(|e| err(&e))?;
        std::fs::rename(&tmp, path).map_err(|e| err(&e))
    }
}

/// Prioridad de hilo + característica MMCSS; se revierte al soltarse.
pub struct MmcssBoost(Option<HANDLE>);

impl MmcssBoost {
    pub fn new(task: &str, priority: THREAD_PRIORITY) -> Self {
        let mut index = 0;
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), priority);
            Self(AvSetMmThreadCharacteristicsW(&HSTRING::from(task), &mut index).ok())
        }
    }
}

impl Drop for MmcssBoost {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_have_the_four_tracks() {
        let c = Config::default();
        let names: Vec<_> = c.tracks.iter().map(|t| (t.name.as_str(), t.kind, t.process.as_deref())).collect();
        assert_eq!(
            names,
            [
                ("Sistema", TrackKind::System, None),
                ("Juego", TrackKind::Game, None),
                ("Discord", TrackKind::Process, Some("Discord.exe")),
                ("Musica", TrackKind::Process, Some("Spotify.exe")),
                ("Microfono", TrackKind::Microphone, None),
            ]
        );
        assert!(c.validate().is_ok());
    }

    #[test]
    fn tracks_roundtrip_through_toml_and_missing_key_means_defaults() {
        let dir = std::env::temp_dir().join("clipmachine_cfg_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.toml");
        let mut c = Config::default();
        c.tracks.push(TrackConfig::process("Otro", "game.exe"));
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap().tracks, c.tracks);

        std::fs::write(&path, "buffer_seconds = 30\n").unwrap();
        assert_eq!(Config::load(&path).unwrap().tracks, default_tracks());
        std::fs::write(&path, "tracks = []\n").unwrap();
        assert!(Config::load(&path).unwrap().tracks.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hotkeys_parse() {
        assert_eq!(parse_hotkey("F9"), Some((0, 0x78)));
        assert_eq!(parse_hotkey("ctrl + Shift+f12"), Some((MOD_CONTROL | MOD_SHIFT, 0x7B)));
        assert_eq!(parse_hotkey("Alt+C"), Some((MOD_ALT, u32::from(b'C'))));
        for bad in ["", "Ctrl", "F25", "F9+F10", "Enter", "Ctrl+"] {
            assert_eq!(parse_hotkey(bad), None, "{bad}");
        }
    }

    #[test]
    fn new_settings_are_validated() {
        let ok = Config::default();
        assert!(ok.validate().is_ok());
        for bad in [
            Config { clip_seconds: 0, ..ok.clone() },
            Config { clip_seconds: ok.buffer_seconds + 1, ..ok.clone() },
            Config { hotkey: "nope".into(), ..ok.clone() },
            Config { output_dir: "".into(), ..ok.clone() },
        ] {
            assert!(bad.validate().is_err());
        }
    }

    #[test]
    fn track_validation() {
        let mut c = Config::default();
        c.tracks.push(TrackConfig::microphone("sistema"));
        assert!(c.validate().is_err(), "duplicado sin distinguir mayúsculas");
        assert!(TrackConfig { name: "x".into(), kind: TrackKind::Process, process: None, gain_db: 0.0, device: None }.validate().is_err());
        assert!(TrackConfig { name: "x".into(), kind: TrackKind::System, process: Some("a.exe".into()), gain_db: 0.0, device: None }.validate().is_err());
        assert!(TrackConfig::system(" ").validate().is_err());
        let many = Config { tracks: (0..9).map(|i| TrackConfig::system(&format!("t{i}"))).collect(), ..Default::default() };
        assert!(many.validate().is_err());
    }
}

#[cfg(test)]
mod voice_threshold_tests {
    use super::*;

    #[test]
    fn threshold_defaults_and_stays_in_range() {
        let mut config = Config::default();
        assert_eq!(config.voice.threshold, 0.65);
        assert!(config.validate().is_ok());
        config.voice.threshold = 0.9;
        assert!(config.validate().is_err());
        config.voice.threshold = 0.3;
        assert!(config.validate().is_err());
        // Un config.toml antiguo, sin la clave, sigue valiendo.
        let old: Config = toml::from_str("[voice]\nenabled = true\n").unwrap();
        assert_eq!(old.voice.threshold, 0.65);
    }
}

/// Identificador común de todas las ventanas de Poro (hub, ajustes, instalador): con el mismo,
/// Windows las agrupa bajo un solo icono en la barra de tareas. Hay que llamarlo al arrancar,
/// antes de crear ninguna ventana.
pub fn set_app_id() {
    use windows::core::w;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(w!("Poro.Clips"));
    }
}
