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
pub const DEFAULT_PIN_CLIPBOARD_HOTKEY: &str = "Alt+E";
/// Default copy-history panel hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_HISTORY_HOTKEY: &str = "Alt+V";
/// Default main-window show/hide hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_TOGGLE_MAIN_HOTKEY: &str = "Alt+W";
/// Default close-all-pins hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_CLOSE_PINS_HOTKEY: &str = "Alt+D";
/// Default open-settings hotkey; an empty (`null`) configuration disables it.
pub const DEFAULT_OPEN_SETTINGS_HOTKEY: &str = "Alt+S";

/// Preset annotation colors shared by the toolbar palette and settings page.
pub const ANNOTATION_COLOR_PRESETS: [u32; 5] =
    [0xFFFF3B30, 0xFFFFCC00, 0xFF34C759, 0xFF0A84FF, 0xFF111111];
/// Default annotation color used by new sessions (ADR-0053).
pub const DEFAULT_ANNOTATION_COLOR: u32 = 0xFFFF3B30;
/// Annotation stroke width bounds in DIP (ADR-0053).
pub const ANNOTATION_WIDTH_MIN_DIP: i32 = 1;
pub const ANNOTATION_WIDTH_MAX_DIP: i32 = 24;
pub const DEFAULT_ANNOTATION_WIDTH_DIP: i32 = 3;
/// Pin opacity bounds in percent (interaction spec 5, ADR-0053).
pub const PIN_OPACITY_MIN: i32 = 20;
pub const PIN_OPACITY_MAX: i32 = 100;
pub const PIN_OPACITY_STEP: i32 = 10;
/// Default opacity for newly created pins (ADR-0053).
pub const DEFAULT_PIN_OPACITY: i32 = 100;
/// Maximum number of recent loupe-picked colors retained in the color panel
/// (ADR-0062).
pub const RECENT_PICKED_COLORS_MAX: usize = 5;

/// Selectable total copy-history storage caps and default (ADR-0070).
pub const HISTORY_STORAGE_OPTIONS_MB: [u16; 4] = [50, 100, 200, 500];
pub const DEFAULT_HISTORY_STORAGE_MB: u16 = 200;
/// Selectable age-retention windows and default for automatic history.
pub const HISTORY_RETENTION_OPTIONS_DAYS: [u16; 3] = [7, 30, 90];
pub const DEFAULT_HISTORY_RETENTION_DAYS: u16 = 30;

pub fn normalize_history_storage_mb(value: u16) -> u16 {
    if HISTORY_STORAGE_OPTIONS_MB.contains(&value) {
        value
    } else {
        DEFAULT_HISTORY_STORAGE_MB
    }
}

pub fn normalize_history_retention_days(value: u16) -> u16 {
    if HISTORY_RETENTION_OPTIONS_DAYS.contains(&value) {
        value
    } else {
        DEFAULT_HISTORY_RETENTION_DAYS
    }
}

fn stepped_history_option(options: &[u16], current: u16, steps: i32) -> u16 {
    let index = options
        .iter()
        .position(|option| *option == current)
        .unwrap_or(0) as i32;
    let next = (index + steps).clamp(0, options.len() as i32 - 1) as usize;
    options[next]
}

pub fn stepped_history_storage_mb(current: u16, steps: i32) -> u16 {
    stepped_history_option(
        &HISTORY_STORAGE_OPTIONS_MB,
        normalize_history_storage_mb(current),
        steps,
    )
}

pub fn stepped_history_retention_days(current: u16, steps: i32) -> u16 {
    stepped_history_option(
        &HISTORY_RETENTION_OPTIONS_DAYS,
        normalize_history_retention_days(current),
        steps,
    )
}

/// Normalizes a configured annotation color to one of the presets.
pub fn normalize_annotation_color(value: u32) -> u32 {
    if ANNOTATION_COLOR_PRESETS.contains(&value) {
        value
    } else {
        DEFAULT_ANNOTATION_COLOR
    }
}

/// Normalizes a configured annotation width into the supported range.
pub fn normalize_annotation_width(value: i32) -> i32 {
    value.clamp(ANNOTATION_WIDTH_MIN_DIP, ANNOTATION_WIDTH_MAX_DIP)
}

/// Normalizes recent loupe-picked colors: opaque RGB, deduplicated, skipping
/// the built-in presets and capped to the newest `RECENT_PICKED_COLORS_MAX`.
pub fn normalize_recent_picked_colors(colors: Vec<u32>) -> Vec<u32> {
    let mut normalized = Vec::new();
    for value in colors {
        let color = 0xFF00_0000 | (value & 0x00FF_FFFF);
        if ANNOTATION_COLOR_PRESETS.contains(&color) || normalized.contains(&color) {
            continue;
        }
        normalized.push(color);
        if normalized.len() == RECENT_PICKED_COLORS_MAX {
            break;
        }
    }
    normalized
}

/// Normalizes a configured pin opacity into the supported range and snaps it
/// to the 10% step used by Ctrl+wheel and the settings stepper.
pub fn normalize_pin_opacity(value: i32) -> i32 {
    let clamped = value.clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
    let stepped = ((clamped + PIN_OPACITY_STEP / 2) / PIN_OPACITY_STEP) * PIN_OPACITY_STEP;
    stepped.clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX)
}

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
    /// Default annotation color and stroke width for capture/edit sessions
    /// (ADR-0053). Changes apply immediately to the current style and persist.
    pub annotation_color: u32,
    pub annotation_width: i32,
    /// Opacity applied to newly created pins (ADR-0053).
    pub pin_opacity: i32,
    /// When false, new copies are not appended to the in-memory copy history
    /// (existing entries remain available; ADR-0053).
    pub record_copy_history: bool,
    /// Total payload budget for persisted copy history in MiB (ADR-0070).
    pub history_storage_mb: u16,
    /// Age window for unpinned copy-history entries in days (ADR-0070).
    pub history_retention_days: u16,
    /// When true, the history hotkey opens a compact Windows-style clipboard
    /// panel instead of the full-screen history overlay (ADR-0057).
    pub clipboard_only_mode: bool,
    /// Recently picked loupe colors shown under the preset swatches; opaque
    /// RGB, newest first, excluding presets (ADR-0062).
    pub recent_picked_colors: Vec<u32>,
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
            annotation_color: DEFAULT_ANNOTATION_COLOR,
            annotation_width: DEFAULT_ANNOTATION_WIDTH_DIP,
            pin_opacity: DEFAULT_PIN_OPACITY,
            record_copy_history: true,
            history_storage_mb: DEFAULT_HISTORY_STORAGE_MB,
            history_retention_days: DEFAULT_HISTORY_RETENTION_DAYS,
            clipboard_only_mode: false,
            recent_picked_colors: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Resets every settings-page value to its default while preserving
    /// hotkeys, updater state and recent picked colors (ADR-0063).
    pub fn reset_settings_defaults(&mut self) {
        let defaults = Self::default();
        self.autostart = defaults.autostart;
        self.hide_ui_on_capture = defaults.hide_ui_on_capture;
        self.check_updates_on_start = defaults.check_updates_on_start;
        self.disable_notifications = defaults.disable_notifications;
        self.loupe_zoom = defaults.loupe_zoom;
        self.exit_button_hides_to_tray = defaults.exit_button_hides_to_tray;
        self.annotation_color = defaults.annotation_color;
        self.annotation_width = defaults.annotation_width;
        self.pin_opacity = defaults.pin_opacity;
        self.record_copy_history = defaults.record_copy_history;
        self.history_storage_mb = defaults.history_storage_mb;
        self.history_retention_days = defaults.history_retention_days;
        self.clipboard_only_mode = defaults.clipboard_only_mode;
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
    pub open_settings: Option<String>,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            capture: DEFAULT_CAPTURE_HOTKEY.to_owned(),
            pin_clipboard: Some(DEFAULT_PIN_CLIPBOARD_HOTKEY.to_owned()),
            history: Some(DEFAULT_HISTORY_HOTKEY.to_owned()),
            toggle_main: Some(DEFAULT_TOGGLE_MAIN_HOTKEY.to_owned()),
            close_pins: Some(DEFAULT_CLOSE_PINS_HOTKEY.to_owned()),
            open_settings: Some(DEFAULT_OPEN_SETTINGS_HOTKEY.to_owned()),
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

impl ConfigSource {
    /// User-facing startup notice for degraded configuration loading. `None`
    /// for normal loads and first-run defaults; unsupported schemas and read
    /// failures explain that defaults are used without touching the file.
    pub fn startup_notice(&self) -> Option<String> {
        match self {
            Self::Unsupported { found } => Some(format!(
                "配置文件来自更高版本（schema_version {found}），本次以默认设置启动，未修改原配置。"
            )),
            Self::Unavailable { kind } => Some(format!(
                "无法读取配置文件（{kind:?}），本次以默认设置启动。"
            )),
            Self::Loaded | Self::Defaults | Self::Recovered { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    pub config: AppConfig,
    pub source: ConfigSource,
}

/// Outcome of checking a pending self-update tag against the running binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingUpdateStatus {
    /// No update was waiting to be confirmed.
    None,
    /// The restarted binary matches the pending version.
    Confirmed,
    /// The old binary is still running after a failed replacement attempt.
    Failed { version: String },
}

impl AppConfig {
    /// Confirms a self-update only when the running binary reports the pending
    /// version. A failed replacement leaves the old binary running, so its
    /// pending tag is discarded and the release remains available on the next
    /// check.
    pub fn reconcile_pending_update(&mut self, running_version: &str) -> bool {
        !matches!(
            self.reconcile_pending_update_status(running_version),
            PendingUpdateStatus::None
        )
    }

    /// Same as [`Self::reconcile_pending_update`] while distinguishing a
    /// completed update from one whose installer left the old binary running.
    pub fn reconcile_pending_update_status(
        &mut self,
        running_version: &str,
    ) -> PendingUpdateStatus {
        let Some(pending) = self.pending_update.take() else {
            return PendingUpdateStatus::None;
        };
        let pending = pending.trim_start_matches('v');
        if pending == running_version.trim_start_matches('v') {
            self.updated_to = Some(pending.to_owned());
            PendingUpdateStatus::Confirmed
        } else {
            PendingUpdateStatus::Failed {
                version: pending.to_owned(),
            }
        }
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
                config.annotation_color = normalize_annotation_color(config.annotation_color);
                config.annotation_width = normalize_annotation_width(config.annotation_width);
                config.pin_opacity = normalize_pin_opacity(config.pin_opacity);
                config.recent_picked_colors =
                    normalize_recent_picked_colors(config.recent_picked_colors);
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
        assert_eq!(config.hotkeys.capture, "Alt+Q");
        assert_eq!(config.hotkeys.pin_clipboard.as_deref(), Some("Alt+E"));
        assert_eq!(config.hotkeys.history.as_deref(), Some("Alt+V"));
        assert_eq!(config.hotkeys.toggle_main.as_deref(), Some("Alt+W"));
        assert_eq!(config.hotkeys.close_pins.as_deref(), Some("Alt+D"));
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
    fn missing_history_hotkey_defaults_to_alt_v() {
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
        assert_eq!(
            config.reconcile_pending_update_status("0.1.3"),
            PendingUpdateStatus::None
        );

        config.pending_update = Some("v0.1.4".to_owned());
        assert_eq!(
            config.reconcile_pending_update_status("0.1.3"),
            PendingUpdateStatus::Failed {
                version: "0.1.4".to_owned()
            }
        );
        assert_eq!(config.pending_update, None);
        assert_eq!(config.updated_to.as_deref(), Some("0.1.2"));

        // The replacement succeeded: the new process confirms the pending tag.
        config.updated_to = Some("0.1.2".to_owned());
        config.pending_update = Some("v0.1.3".to_owned());
        assert!(config.reconcile_pending_update("0.1.3"));
        assert_eq!(config.pending_update, None);
        assert_eq!(config.updated_to.as_deref(), Some("0.1.3"));
        assert!(!config.reconcile_pending_update("0.1.3"));

        config.pending_update = Some("v0.1.5".to_owned());
        assert_eq!(
            config.reconcile_pending_update_status("0.1.5"),
            PendingUpdateStatus::Confirmed
        );
        assert_eq!(config.updated_to.as_deref(), Some("0.1.5"));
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

        let mut loaded = AppConfig::load(&path).expect("newer config degrades");
        assert_eq!(loaded.config, AppConfig::default());
        assert_eq!(loaded.source, ConfigSource::Unsupported { found: 99 });
        assert!(
            loaded
                .source
                .startup_notice()
                .is_some_and(|notice| notice.contains("schema_version 99"))
        );
        // Startup confirmation must not rewrite a file owned by a newer build.
        assert!(!loaded.config.reconcile_pending_update("0.1.9"));
        assert_eq!(fs::read(&path).expect("original still exists"), original);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reset_settings_defaults_preserves_hotkeys_and_runtime_state() {
        let custom_hotkeys = HotkeyConfig {
            capture: "Ctrl+Alt+S".to_owned(),
            pin_clipboard: None,
            history: Some("Ctrl+Alt+H".to_owned()),
            toggle_main: Some("Ctrl+Alt+W".to_owned()),
            close_pins: Some("Ctrl+Alt+X".to_owned()),
            open_settings: Some("Ctrl+Alt+O".to_owned()),
        };
        let mut config = AppConfig {
            hotkeys: custom_hotkeys.clone(),
            autostart: true,
            hide_ui_on_capture: false,
            check_updates_on_start: true,
            updated_to: Some("0.2.0".to_owned()),
            pending_update: Some("v0.2.1".to_owned()),
            disable_notifications: true,
            loupe_zoom: 16,
            exit_button_hides_to_tray: true,
            annotation_color: ANNOTATION_COLOR_PRESETS[1],
            annotation_width: 12,
            pin_opacity: 40,
            record_copy_history: false,
            clipboard_only_mode: true,
            recent_picked_colors: vec![0xFF12_3456],
            ..AppConfig::default()
        };
        config.reset_settings_defaults();

        let defaults = AppConfig::default();
        assert_eq!(config.hotkeys, custom_hotkeys);
        assert_eq!(config.autostart, defaults.autostart);
        assert_eq!(config.hide_ui_on_capture, defaults.hide_ui_on_capture);
        assert_eq!(
            config.check_updates_on_start,
            defaults.check_updates_on_start
        );
        assert_eq!(config.disable_notifications, defaults.disable_notifications);
        assert_eq!(config.loupe_zoom, defaults.loupe_zoom);
        assert_eq!(
            config.exit_button_hides_to_tray,
            defaults.exit_button_hides_to_tray
        );
        assert_eq!(config.annotation_color, defaults.annotation_color);
        assert_eq!(config.annotation_width, defaults.annotation_width);
        assert_eq!(config.pin_opacity, defaults.pin_opacity);
        assert_eq!(config.record_copy_history, defaults.record_copy_history);
        assert_eq!(config.clipboard_only_mode, defaults.clipboard_only_mode);
        assert_eq!(config.updated_to.as_deref(), Some("0.2.0"));
        assert_eq!(config.pending_update.as_deref(), Some("v0.2.1"));
        assert_eq!(config.recent_picked_colors, vec![0xFF12_3456]);
    }

    #[test]
    fn new_defaults_and_normalization_follow_adr_0053() {
        let config = AppConfig::default();
        assert_eq!(
            config.hotkeys.open_settings.as_deref(),
            Some(DEFAULT_OPEN_SETTINGS_HOTKEY)
        );
        assert_eq!(config.annotation_color, DEFAULT_ANNOTATION_COLOR);
        assert_eq!(config.annotation_width, DEFAULT_ANNOTATION_WIDTH_DIP);
        assert_eq!(config.pin_opacity, DEFAULT_PIN_OPACITY);
        assert!(config.record_copy_history);
        assert!(!config.clipboard_only_mode);
        assert!(config.recent_picked_colors.is_empty());

        assert_eq!(normalize_annotation_color(0xFFFFCC00), 0xFFFFCC00);
        assert_eq!(
            normalize_annotation_color(0xFF123456),
            DEFAULT_ANNOTATION_COLOR
        );
        assert_eq!(normalize_annotation_width(0), ANNOTATION_WIDTH_MIN_DIP);
        assert_eq!(normalize_annotation_width(99), ANNOTATION_WIDTH_MAX_DIP);
        assert_eq!(normalize_annotation_width(7), 7);
        assert_eq!(normalize_pin_opacity(5), PIN_OPACITY_MIN);
        assert_eq!(normalize_pin_opacity(24), 20);
        assert_eq!(normalize_pin_opacity(26), 30);
        assert_eq!(normalize_pin_opacity(150), PIN_OPACITY_MAX);

        let dir = test_dir("adr-0053-normalize");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            br#"{
                "schema_version": 1,
                "hotkeys": { "capture": "Alt+D", "pin_clipboard": "Alt+P" },
                "annotation_color": 305419896,
                "annotation_width": 99,
                "pin_opacity": 26,
                "record_copy_history": false,
                "clipboard_only_mode": true
            }"#,
        )
        .expect("write config with new fields");
        let loaded = AppConfig::load(&path).expect("load config");
        assert_eq!(loaded.source, ConfigSource::Loaded);
        assert_eq!(
            loaded.config.hotkeys.open_settings.as_deref(),
            Some("Alt+S")
        );
        assert_eq!(loaded.config.annotation_color, DEFAULT_ANNOTATION_COLOR);
        assert_eq!(loaded.config.annotation_width, ANNOTATION_WIDTH_MAX_DIP);
        assert_eq!(loaded.config.pin_opacity, 30);
        assert!(!loaded.config.record_copy_history);
        assert!(loaded.config.clipboard_only_mode);

        // Missing new fields fall back to their defaults.
        fs::write(
            &path,
            br#"{
                "schema_version": 1,
                "hotkeys": { "capture": "Alt+D", "pin_clipboard": "Alt+P" }
            }"#,
        )
        .expect("write legacy config");
        let loaded = AppConfig::load(&path).expect("load legacy config");
        assert_eq!(loaded.config.annotation_color, DEFAULT_ANNOTATION_COLOR);
        assert_eq!(loaded.config.annotation_width, DEFAULT_ANNOTATION_WIDTH_DIP);
        assert_eq!(loaded.config.pin_opacity, DEFAULT_PIN_OPACITY);
        assert!(loaded.config.record_copy_history);
        assert!(!loaded.config.clipboard_only_mode);

        // Round-trip preserves every new field.
        let config = AppConfig {
            annotation_color: ANNOTATION_COLOR_PRESETS[2],
            annotation_width: 9,
            pin_opacity: 60,
            record_copy_history: false,
            clipboard_only_mode: true,
            ..AppConfig::default()
        };
        config.save(&path).expect("save config");
        let loaded = AppConfig::load(&path).expect("reload config");
        assert_eq!(loaded.config, config);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn recent_picked_colors_are_bounded_opaque_and_skip_presets() {
        assert_eq!(
            normalize_recent_picked_colors(vec![
                ANNOTATION_COLOR_PRESETS[0],
                0x00123456,
                0xFF123456,
                0x80ABCDEF,
                0xFF000001,
                0xFF000002,
                0xFF000003,
                0xFF000004,
                0xFF000005,
            ]),
            vec![0xFF123456, 0xFFABCDEF, 0xFF000001, 0xFF000002, 0xFF000003,]
        );
        assert!(normalize_recent_picked_colors(Vec::new()).is_empty());

        let dir = test_dir("recent-picked-colors");
        let path = dir.join("settings.json");
        fs::write(&path, br#"{ "schema_version": 1 }"#).expect("write legacy config");
        let loaded = AppConfig::load(&path).expect("load legacy config");
        assert!(loaded.config.recent_picked_colors.is_empty());

        fs::write(
            &path,
            br#"{
                "schema_version": 1,
                "recent_picked_colors": [4279383126, 4278190080, 4279383126, 255]
            }"#,
        )
        .expect("write recent colors");
        let loaded = AppConfig::load(&path).expect("load recent colors");
        assert_eq!(
            loaded.config.recent_picked_colors,
            vec![0xFF123456, 0xFF000000, 0xFF0000FF]
        );

        let config = AppConfig {
            recent_picked_colors: vec![0xFF123456, 0xFF654321],
            ..AppConfig::default()
        };
        config.save(&path).expect("save recent colors");
        let loaded = AppConfig::load(&path).expect("reload recent colors");
        assert_eq!(loaded.config, config);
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
        assert!(
            loaded
                .source
                .startup_notice()
                .is_some_and(|notice| notice.contains("无法读取配置文件"))
        );
        assert!(ConfigSource::Loaded.startup_notice().is_none());
        assert!(ConfigSource::Defaults.startup_notice().is_none());

        let _ = fs::remove_dir_all(dir);
    }
}
