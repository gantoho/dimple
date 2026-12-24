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

use dimple_render::overlay::{LOUPE_DEFAULT_ZOOM, normalize_loupe_zoom};
use dimple_win::hotkey::DEFAULT_CAPTURE_HOTKEY;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
/// Default clipboard-pin hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_PIN_CLIPBOARD_HOTKEY: &str = "Alt+P";
/// Default copy-history panel hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_HISTORY_HOTKEY: &str = "Alt+H";
/// Default main-window show/hide hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_TOGGLE_MAIN_HOTKEY: &str = "Alt+W";
/// Default close-all-pins hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_CLOSE_PINS_HOTKEY: &str = "Alt+X";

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
    /// Release downloaded by the updater but not yet confirmed by a restarted
    /// process. Kept separate from `updated_to` so a failed replacement never
    /// suppresses the same release forever.
    pub pending_update: Option<String>,
    /// Suppress every tray notification (interaction spec 6). Failures are
    /// still logged and shown in the status line where one exists. Off by
    /// default.
    pub disable_notifications: bool,
    /// Default magnifier zoom for new capture/pin edit sessions (ADR-0032).
    /// Normalized to a supported level when loaded or used.
    pub loupe_zoom: i32,
    /// When true, the main window's "退出" button hides to the tray instead of
    /// exiting the process (ADR-0046). Off by default so the button keeps
    /// exiting the program; the tray menu "退出" always exits.
    pub exit_button_hides_to_tray: bool,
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
            pending_update: None,
            disable_notifications: false,
            loupe_zoom: LOUPE_DEFAULT_ZOOM,
            exit_button_hides_to_tray: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub capture: String,
    pub pin_clipboard: Option<String>,
    pub history: Option<String>,
    pub toggle_main: Option<String>,
    pub close_pins: Option<String>,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            capture: DEFAULT_CAPTURE_HOTKEY.to_owned(),
            pin_clipboard: Some(DEFAULT_PIN_CLIPBOARD_HOTKEY.to_owned()),
            history: Some(DEFAULT_HISTORY_HOTKEY.to_owned()),
            toggle_main: Some(DEFAULT_TOGGLE_MAIN_HOTKEY.to_owned()),
            close_pins: Some(DEFAULT_CLOSE_PINS_HOTKEY.to_owned()),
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
    /// The file belongs to a newer build. Defaults are used in memory without
    /// modifying or moving the file, so downgrading remains reversible.
    Unsupported { found: u32 },
    /// The file could not be read. The app still starts with defaults in memory
    /// and never overwrites the original before the user explicitly saves.
    Unavailable { kind: io::ErrorKind },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    pub config: AppConfig,
    pub source: ConfigSource,
}

impl AppConfig {
    /// Confirms a self-update only when the running binary reports the pending
    /// version. A failed replacement leaves the old binary running, so its
    /// pending tag is discarded and the release remains available on the next
    /// check.
    pub fn reconcile_pending_update(&mut self, running_version: &str) -> bool {
        let Some(pending) = self.pending_update.take() else {
            return false;
        };
        let pending = pending.trim_start_matches('v');
        if pending == running_version.trim_start_matches('v') {
            self.updated_to = Some(pending.to_owned());
        }
        true
    }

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
                return Ok(LoadedConfig {
                    config: Self::default(),
                    source: ConfigSource::Unavailable {
                        kind: source.kind(),
                    },
                });
            }
        };

        match serde_json::from_slice::<Self>(&bytes) {
            Ok(mut config) => {
                if config.schema_version > CONFIG_SCHEMA_VERSION {
                    return Ok(LoadedConfig {
                        config: Self::default(),
                        source: ConfigSource::Unsupported {
                            found: config.schema_version,
                        },
                    });
                }
                config.loupe_zoom = normalize_loupe_zoom(config.loupe_zoom);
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
        assert_eq!(config.hotkeys.history.as_deref(), Some("Alt+H"));
        assert_eq!(config.hotkeys.toggle_main.as_deref(), Some("Alt+W"));
        assert_eq!(config.hotkeys.close_pins.as_deref(), Some("Alt+X"));
        assert!(!config.autostart);
        assert!(config.hide_ui_on_capture);
        assert!(!config.exit_button_hides_to_tray);
    }

    #[test]
    fn round_trip_creates_and_reads_json() {
        let dir = test_dir("round-trip");
        let path = dir.join("settings.json");

        let mut config = AppConfig::default();
        config.hotkeys.capture = "Ctrl+Alt+A".to_owned();
        config.hotkeys.pin_clipboard = None;
        config.hotkeys.history = Some("Ctrl+Alt+H".to_owned());
        config.hotkeys.toggle_main = None;
        config.hotkeys.close_pins = Some("Ctrl+Alt+X".to_owned());
        config.autostart = true;
        config.hide_ui_on_capture = false;
        config.exit_button_hides_to_tray = true;
        config.save(&path).expect("save config");

        let loaded = AppConfig::load(&path).expect("load config");
        assert_eq!(loaded.config, config);
        assert_eq!(loaded.source, ConfigSource::Loaded);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_loupe_zoom_defaults_and_invalid_values_are_normalized() {
        assert_eq!(AppConfig::default().loupe_zoom, 8);

        let dir = test_dir("loupe-zoom");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            br#"{
                "schema_version": 1,
                "hotkeys": { "capture": "Alt+D", "pin_clipboard": "Alt+P" }
            }"#,
        )
        .expect("write config without loupe field");
        let loaded = AppConfig::load(&path).expect("load config");
        assert_eq!(loaded.source, ConfigSource::Loaded);
        assert_eq!(loaded.config.loupe_zoom, 8);

        fs::write(&path, br#"{ "schema_version": 1, "loupe_zoom": 15 }"#)
            .expect("write invalid loupe zoom");
        let loaded = AppConfig::load(&path).expect("load config");
        assert_eq!(loaded.config.loupe_zoom, 16);

        let config = AppConfig {
            loupe_zoom: 12,
            ..AppConfig::default()
        };
        config.save(&path).expect("save config");
        let loaded = AppConfig::load(&path).expect("load saved config");
        assert_eq!(loaded.config, config);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_history_hotkey_defaults_to_alt_h() {
        let dir = test_dir("history-default");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            br#"{
                "schema_version": 1,
                "hotkeys": { "capture": "Alt+D", "pin_clipboard": "Alt+P" }
            }"#,
        )
        .expect("write config without history hotkey");

        let loaded = AppConfig::load(&path).expect("load config");
        assert_eq!(loaded.source, ConfigSource::Loaded);
        assert_eq!(
            loaded.config.hotkeys.history.as_deref(),
            Some(DEFAULT_HISTORY_HOTKEY)
        );
        assert_eq!(
            loaded.config.hotkeys.toggle_main.as_deref(),
            Some(DEFAULT_TOGGLE_MAIN_HOTKEY)
        );
        assert_eq!(
            loaded.config.hotkeys.close_pins.as_deref(),
            Some(DEFAULT_CLOSE_PINS_HOTKEY)
        );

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

    #[test]
    fn pending_update_is_confirmed_only_by_a_new_binary() {
        let mut config = AppConfig {
            updated_to: Some("0.1.2".to_owned()),
            pending_update: Some("v0.1.3".to_owned()),
            ..AppConfig::default()
        };

        // The old process restarted after a failed replacement: the pending
        // marker must be cleared and the previous installed tag preserved.
        assert!(config.reconcile_pending_update("0.1.2"));
        assert_eq!(config.pending_update, None);
        assert_eq!(config.updated_to.as_deref(), Some("0.1.2"));

        // The replacement succeeded: the new process confirms the pending tag.
        config.updated_to = Some("0.1.2".to_owned());
        config.pending_update = Some("v0.1.3".to_owned());
        assert!(config.reconcile_pending_update("0.1.3"));
        assert_eq!(config.pending_update, None);
        assert_eq!(config.updated_to.as_deref(), Some("0.1.3"));
        assert!(!config.reconcile_pending_update("0.1.3"));
    }

    #[test]
    fn newer_schema_falls_back_without_touching_the_file() {
        let dir = test_dir("newer-schema");
        let path = dir.join("settings.json");
        let original = br#"{
            "schema_version": 99,
            "hotkeys": { "capture": "Ctrl+Alt+S", "pin_clipboard": null }
        }"#;
        fs::write(&path, original).expect("write newer config");

        let loaded = AppConfig::load(&path).expect("newer config degrades");
        assert_eq!(loaded.config, AppConfig::default());
        assert_eq!(loaded.source, ConfigSource::Unsupported { found: 99 });
        assert_eq!(fs::read(&path).expect("original still exists"), original);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unreadable_config_falls_back_in_memory() {
        let dir = test_dir("unreadable");
        let path = dir.join("settings.json");
        // A directory at the file path reliably makes fs::read fail on Windows
        // without depending on ACL changes.
        fs::create_dir(&path).expect("create directory at config path");

        let loaded = AppConfig::load(&path).expect("read failure degrades");
        assert_eq!(loaded.config, AppConfig::default());
        assert!(matches!(loaded.source, ConfigSource::Unavailable { .. }));

        let _ = fs::remove_dir_all(dir);
    }
}
