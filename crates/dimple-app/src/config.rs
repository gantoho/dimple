//! Versioned local configuration.
//!
//! The file is `%LOCALAPPDATA%\Dimple\settings.json`. Reads are intentionally
//! tolerant of missing fields (`serde(default)`), while corrupt JSON is moved
//! aside and replaced with defaults for this run. Saves use a temporary file in
//! the same directory followed by a rename.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use dimple_win::hotkey::DEFAULT_CAPTURE_HOTKEY;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
/// Default clipboard-pin hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_PIN_CLIPBOARD_HOTKEY: &str = "Alt+P";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to {action} {path}: {source}")]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to encode configuration: {0}")]
    Encode(#[from] serde_json::Error),

    #[error("configuration schema {found} is newer than this build supports ({supported})")]
    UnsupportedSchema { found: u32, supported: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub hotkeys: HotkeyConfig,
    pub autostart: bool,
    /// Hide the control window before capturing and wait for desktop
    /// composition so the frozen frame never contains Dimple itself (ADR-0003).
    /// When false the window stays visible and may appear in the screenshot.
    pub hide_ui_on_capture: bool,
    /// Silently check GitHub Releases at startup and report only in the
    /// settings page when a newer version exists (ADR-0024). Off by default.
    pub check_updates_on_start: bool,
    /// Tag last installed through self-update; its release is not offered
    /// again even when the binary's embedded version lags behind (guards
    /// against update loops across mismatched version metadata).
    pub updated_to: Option<String>,
    /// Suppress every tray notification (interaction spec 6). Failures are
    /// still logged and shown in the status line where one exists. Off by
    /// default.
    pub disable_notifications: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            hotkeys: HotkeyConfig::default(),
            autostart: false,
            hide_ui_on_capture: true,
            check_updates_on_start: false,
            updated_to: None,
            disable_notifications: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub capture: String,
    pub pin_clipboard: Option<String>,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            capture: DEFAULT_CAPTURE_HOTKEY.to_owned(),
            pin_clipboard: Some(DEFAULT_PIN_CLIPBOARD_HOTKEY.to_owned()),
        }
    }
}

/// How a configuration value was obtained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    /// Loaded from a valid existing file.
    Loaded,
    /// No settings file existed yet.
    Defaults,
    /// Existing JSON was invalid and moved to `backup` when possible.
    Recovered { backup: Option<PathBuf> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    pub config: AppConfig,
    pub source: ConfigSource,
}

impl AppConfig {
    pub fn load(path: &Path) -> Result<LoadedConfig, ConfigError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                return Ok(LoadedConfig {
                    config: Self::default(),
                    source: ConfigSource::Defaults,
                });
            }
            Err(source) => {
                return Err(ConfigError::Io {
                    action: "read",
                    path: path.to_owned(),
                    source,
                });
            }
        };

        match serde_json::from_slice::<Self>(&bytes) {
            Ok(config) => {
                if config.schema_version > CONFIG_SCHEMA_VERSION {
                    return Err(ConfigError::UnsupportedSchema {
                        found: config.schema_version,
                        supported: CONFIG_SCHEMA_VERSION,
                    });
                }
                Ok(LoadedConfig {
                    config,
                    source: ConfigSource::Loaded,
                })
            }
            Err(_) => {
                let backup = backup_corrupt_file(path).ok();
                Ok(LoadedConfig {
                    config: Self::default(),
                    source: ConfigSource::Recovered { backup },
                })
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
                action: "create directory",
                path: parent.to_owned(),
                source,
            })?;
        }

        let mut json = serde_json::to_vec_pretty(self)?;
        json.push(b'\n');

        let temp = temp_path(path);
        fs::write(&temp, json).map_err(|source| ConfigError::Io {
            action: "write temporary file",
            path: temp.clone(),
            source,
        })?;

        if let Err(source) = fs::rename(&temp, path) {
            let _ = fs::remove_file(&temp);
            return Err(ConfigError::Io {
                action: "replace",
                path: path.to_owned(),
                source,
            });
        }
        Ok(())
    }
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

fn backup_corrupt_file(path: &Path) -> io::Result<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{seconds}.corrupt"));
    let backup = PathBuf::from(name);
    fs::rename(path, &backup)?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_dir(name: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        // Keep test writes inside the workspace target directory. Some
        // development sandboxes deny writes to the user's Temp/AppData and
        // cannot be used to exercise file persistence.
        let root = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join("target")
                    .join("test-tmp")
            });
        let path = root.join(format!(
            "dimple-config-test-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test directory");
        path
    }

    #[test]
    fn defaults_match_the_interaction_contract() {
        let config = AppConfig::default();
        assert_eq!(config.schema_version, CONFIG_SCHEMA_VERSION);
        assert_eq!(config.hotkeys.capture, "Alt+D");
        assert_eq!(config.hotkeys.pin_clipboard.as_deref(), Some("Alt+P"));
        assert!(!config.autostart);
        assert!(config.hide_ui_on_capture);
    }

    #[test]
    fn round_trip_creates_and_reads_json() {
        let dir = test_dir("round-trip");
        let path = dir.join("settings.json");

        let mut config = AppConfig::default();
        config.hotkeys.capture = "Ctrl+Alt+A".to_owned();
        config.hotkeys.pin_clipboard = None;
        config.autostart = true;
        config.hide_ui_on_capture = false;
        config.save(&path).expect("save config");

        let loaded = AppConfig::load(&path).expect("load config");
        assert_eq!(loaded.config, config);
        assert_eq!(loaded.source, ConfigSource::Loaded);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_hide_ui_field_defaults_to_enabled() {
        let dir = test_dir("hide-default");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            br#"{
                "schema_version": 1,
                "hotkeys": { "capture": "Alt+D", "pin_clipboard": "Alt+P" },
                "autostart": true
            }"#,
        )
        .expect("write config without hide field");

        let loaded = AppConfig::load(&path).expect("load config");
        assert_eq!(loaded.source, ConfigSource::Loaded);
        assert!(loaded.config.hide_ui_on_capture);
        assert!(loaded.config.autostart);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_file_uses_defaults_without_creating_it() {
        let dir = test_dir("missing");
        let path = dir.join("settings.json");
        let loaded = AppConfig::load(&path).expect("load missing config");
        assert_eq!(loaded.source, ConfigSource::Defaults);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_json_is_backed_up_and_defaults_are_returned() {
        let dir = test_dir("corrupt");
        let path = dir.join("settings.json");
        fs::write(&path, b"{ this is not json").expect("write invalid config");

        let loaded = AppConfig::load(&path).expect("load corrupt config");
        assert!(matches!(
            loaded.source,
            ConfigSource::Recovered { backup: Some(_) }
        ));
        assert_eq!(loaded.config, AppConfig::default());
        assert!(!path.exists());

        let _ = fs::remove_dir_all(dir);
    }
}
