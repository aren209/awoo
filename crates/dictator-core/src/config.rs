use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use dictator_protocol::{HotkeyKind, HudAppearance, InsertionMode, LangMode, SoundPreset};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};

pub const ASR_MODEL_FILE: &str = "en-ru-uk.tzf";
pub const ASR_MODEL_GZ_FILE: &str = "en-ru-uk.tzf.gz";
pub const VAD_MODEL_FILE: &str = "silero_vad.onnx";
pub const VAD_MODEL_GZ_FILE: &str = "silero_vad.onnx.gz";

fn default_true() -> bool {
    true
}

fn default_sound_volume() -> u8 {
    70
}

/// Persisted application configuration stored in `%LOCALAPPDATA%\Dictator\config.toml`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub lang_mode: LangMode,
    pub microphone: Option<String>,
    #[serde(default)]
    pub hotkey: HotkeyKind,
    #[serde(default = "default_true")]
    pub sound_enabled: bool,
    #[serde(default)]
    pub sound_preset: SoundPreset,
    #[serde(default = "default_sound_volume")]
    pub sound_volume: u8,
    #[serde(default = "default_true")]
    pub show_live_text: bool,
    #[serde(default = "default_true")]
    pub strip_trailing_ellipsis: bool,
    #[serde(default = "default_true")]
    pub strip_trailing_period: bool,
    #[serde(default)]
    pub autostart: bool,
    /// Keeps the dictation history in `history.json` between restarts (off: memory only).
    #[serde(default)]
    pub persist_history: bool,
    pub beam_size: usize,
    pub threads: usize,
    pub min_duration_ms: u32,
    pub overlay_position: Option<(i32, i32)>,
    #[serde(default)]
    pub insertion_mode: InsertionMode,
    #[serde(default)]
    pub last_detected_lang: Option<String>,
    #[serde(default)]
    pub appearance: HudAppearance,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            lang_mode: LangMode::RuEn,
            microphone: None,
            hotkey: HotkeyKind::RightAlt,
            sound_enabled: true,
            sound_preset: SoundPreset::SoftPop,
            sound_volume: 70,
            show_live_text: true,
            strip_trailing_ellipsis: true,
            strip_trailing_period: true,
            autostart: false,
            persist_history: false,
            beam_size: 4,
            threads: 4,
            min_duration_ms: 180,
            overlay_position: None,
            insertion_mode: InsertionMode::LiveStable,
            last_detected_lang: None,
            appearance: HudAppearance::default(),
        }
    }
}

/// Returns `%LOCALAPPDATA%\Dictator`, falling back to `.` if `LOCALAPPDATA` is unset.
pub fn config_dir() -> PathBuf {
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        if !local_app_data.is_empty() {
            return PathBuf::from(local_app_data).join("Dictator");
        }
    }
    PathBuf::from(".")
}

/// Returns `%LOCALAPPDATA%\Dictator\config.toml`.
pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Returns `%LOCALAPPDATA%\Dictator\replacements.toml`.
pub fn replacements_path() -> PathBuf {
    config_dir().join("replacements.toml")
}

/// Returns `%LOCALAPPDATA%\Dictator\history.json`.
pub fn history_path() -> PathBuf {
    config_dir().join("history.json")
}

/// Returns `%LOCALAPPDATA%\Dictator\mascots`.
pub fn custom_mascots_dir() -> PathBuf {
    config_dir().join("mascots")
}

impl AppConfig {
    /// Loads configuration from [`config_path()`], returning defaults if missing or invalid.
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    /// Loads configuration from an explicit file path, returning defaults if missing or invalid.
    pub fn load_from(path: &Path) -> Self {
        let Ok(contents) = fs::read_to_string(path) else {
            return Self::default();
        };
        match toml::from_str::<Self>(&contents) {
            Ok(mut cfg) => {
                if cfg.beam_size == 0 {
                    cfg.beam_size = 1;
                }
                if cfg.threads == 0 {
                    cfg.threads = 1;
                }
                cfg.sound_volume = cfg.sound_volume.min(100);
                cfg.appearance.mascot_style = dictator_protocol::MascotStyle::Cartoon2d;
                cfg
            }
            Err(err) => {
                log::warn!("Invalid config at {}: {err}; using defaults", path.display());
                Self::default()
            }
        }
    }

    /// Saves configuration to [`config_path()`].
    pub fn save(&self) -> Result<(), String> {
        self.save_to(&config_path())
    }

    /// Saves configuration to an explicit file path, creating parent directories if needed.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create config directory {}: {e}", parent.display()))?;
            }
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize config: {e}"))?;
        fs::write(path, body)
            .map_err(|e| format!("failed to write config {}: {e}", path.display()))
    }
}

fn has_model_pair(dir: &Path) -> bool {
    let has_asr = dir.join(ASR_MODEL_FILE).is_file() || dir.join(ASR_MODEL_GZ_FILE).is_file();
    let has_vad = dir.join(VAD_MODEL_FILE).is_file() || dir.join(VAD_MODEL_GZ_FILE).is_file();
    has_asr && has_vad
}

/// Resolves the directory containing the ASR and VAD model files (uncompressed or `.gz`).
///
/// Search order:
/// 1. `override_dir`
/// 2. `DICTATOR_MODELS_DIR` env var
/// 3. `<exe_dir>/models`
/// 4. `./models`
/// 5. `%LOCALAPPDATA%\Dictator\models`
pub fn resolve_models_dir(override_dir: Option<&Path>) -> Result<PathBuf, String> {
    let mut candidates: Vec<(&str, PathBuf)> = Vec::new();

    if let Some(dir) = override_dir {
        candidates.push(("override_dir", dir.to_path_buf()));
    }
    if let Some(env_dir) = env::var_os("DICTATOR_MODELS_DIR") {
        if !env_dir.is_empty() {
            candidates.push(("DICTATOR_MODELS_DIR", PathBuf::from(env_dir)));
        }
    }
    if let Ok(exe_path) = env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(("<exe_dir>/models", exe_dir.join("models")));
        }
    }
    candidates.push(("./models", PathBuf::from("models")));
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        if !local_app_data.is_empty() {
            candidates.push((
                "%LOCALAPPDATA%\\Dictator\\models",
                PathBuf::from(local_app_data).join("Dictator").join("models"),
            ));
        }
    }

    for (source, dir) in &candidates {
        if has_model_pair(dir) {
            log::info!("Resolved models directory from {source}: {}", dir.display());
            return Ok(dir.clone());
        }
    }

    let searched: Vec<String> = candidates
        .iter()
        .map(|(src, p)| format!("  - {src}: {}", p.display()))
        .collect();
    Err(format!(
        "Could not find {ASR_MODEL_FILE}(.gz) and {VAD_MODEL_FILE}(.gz) in:\n{}",
        searched.join("\n")
    ))
}

fn read_plain_or_gz(dir: &Path, plain_name: &str, gz_name: &str) -> Result<Vec<u8>, String> {
    let plain_path = dir.join(plain_name);
    if plain_path.is_file() {
        return fs::read(&plain_path)
            .map_err(|e| format!("failed to read {}: {e}", plain_path.display()));
    }

    let gz_path = dir.join(gz_name);
    if gz_path.is_file() {
        let file = fs::File::open(&gz_path)
            .map_err(|e| format!("failed to open {}: {e}", gz_path.display()))?;
        let mut decoder = GzDecoder::new(file);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|e| format!("failed to decompress {}: {e}", gz_path.display()))?;
        return Ok(out);
    }

    Err(format!(
        "missing model file {} (or {}) in {}",
        plain_name,
        gz_name,
        dir.display()
    ))
}

/// Loads `(asr_bytes, vad_bytes)` from `models_dir`, gunzipping `.gz` variants if needed.
pub fn load_model_bytes(models_dir: &Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    let asr = read_plain_or_gz(models_dir, ASR_MODEL_FILE, ASR_MODEL_GZ_FILE)?;
    let vad = read_plain_or_gz(models_dir, VAD_MODEL_FILE, VAD_MODEL_GZ_FILE)?;
    Ok((asr, vad))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "dictator-core-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn config_roundtrip_and_corrupt_fallback() {
        let dir = unique_temp_dir("cfg");
        let path = dir.join("config.toml");

        // Missing file -> defaults
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded, AppConfig::default());

        // Custom save & reload
        let custom_appearance = HudAppearance {
            mascot: dictator_protocol::MascotKind::Capybara,
            flight_animation: false,
            ..Default::default()
        };
        let custom = AppConfig {
            lang_mode: LangMode::RuOnly,
            microphone: Some("USB Mic".to_string()),
            hotkey: HotkeyKind::MouseX1,
            sound_enabled: false,
            sound_preset: SoundPreset::Crystal,
            sound_volume: 45,
            show_live_text: true,
            strip_trailing_ellipsis: false,
            strip_trailing_period: false,
            autostart: true,
            persist_history: true,
            beam_size: 2,
            threads: 2,
            min_duration_ms: 250,
            overlay_position: Some((100, 200)),
            insertion_mode: InsertionMode::ClipboardPaste,
            last_detected_lang: Some("ru".to_string()),
            appearance: custom_appearance,
        };
        custom.save_to(&path).expect("save config");
        assert_eq!(AppConfig::load_from(&path), custom);

        // Partial config fills missing fields with defaults (backwards compatibility)
        fs::write(
            &path,
            "lang_mode = \"en_only\"\nsound_enabled = false\nsound_volume = 150\n[appearance]\nmascot = \"cat\"\n",
        )
        .expect("write partial");
        let partial = AppConfig::load_from(&path);
        assert_eq!(partial.lang_mode, LangMode::EnOnly);
        assert!(!partial.sound_enabled);
        assert_eq!(partial.hotkey, HotkeyKind::RightAlt);
        assert_eq!(partial.sound_preset, SoundPreset::SoftPop);
        assert_eq!(partial.sound_volume, 100);
        assert!(partial.strip_trailing_ellipsis);
        assert!(partial.strip_trailing_period);
        assert!(!partial.autostart);
        assert!(!partial.persist_history);
        assert!(partial.show_live_text);
        assert_eq!(partial.beam_size, 4);
        assert_eq!(partial.insertion_mode, InsertionMode::LiveStable);
        assert_eq!(partial.last_detected_lang, None);
        assert_eq!(partial.appearance.mascot, dictator_protocol::MascotKind::Cat);
        assert!(partial.appearance.always_visible_idle);
        assert!(partial.appearance.flight_animation);

        assert_eq!(custom_mascots_dir(), config_dir().join("mascots"));
        assert_eq!(replacements_path(), config_dir().join("replacements.toml"));

        // Corrupt config -> defaults
        fs::write(&path, "not = [valid toml").expect("write corrupt");
        assert_eq!(AppConfig::load_from(&path), AppConfig::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_and_load_plain_and_gz_models() {
        let dir = unique_temp_dir("models");
        let plain_dir = dir.join("plain");
        let gz_dir = dir.join("gz");
        fs::create_dir_all(&plain_dir).unwrap();
        fs::create_dir_all(&gz_dir).unwrap();

        fs::write(plain_dir.join(ASR_MODEL_FILE), b"asr-plain").unwrap();
        fs::write(plain_dir.join(VAD_MODEL_FILE), b"vad-plain").unwrap();

        let resolved = resolve_models_dir(Some(&plain_dir)).expect("resolve plain");
        assert_eq!(resolved, plain_dir);
        let (asr, vad) = load_model_bytes(&plain_dir).expect("load plain");
        assert_eq!(asr, b"asr-plain");
        assert_eq!(vad, b"vad-plain");

        // Write .gz only in gz_dir
        {
            let f = fs::File::create(gz_dir.join(ASR_MODEL_GZ_FILE)).unwrap();
            let mut enc = GzEncoder::new(f, Compression::fast());
            enc.write_all(b"asr-gz-payload").unwrap();
            enc.finish().unwrap();
        }
        {
            let f = fs::File::create(gz_dir.join(VAD_MODEL_GZ_FILE)).unwrap();
            let mut enc = GzEncoder::new(f, Compression::fast());
            enc.write_all(b"vad-gz-payload").unwrap();
            enc.finish().unwrap();
        }

        let resolved_gz = resolve_models_dir(Some(&gz_dir)).expect("resolve gz");
        assert_eq!(resolved_gz, gz_dir);
        let (asr_gz, vad_gz) = load_model_bytes(&gz_dir).expect("load gz");
        assert_eq!(asr_gz, b"asr-gz-payload");
        assert_eq!(vad_gz, b"vad-gz-payload");

        let _ = fs::remove_dir_all(&dir);
    }
}
