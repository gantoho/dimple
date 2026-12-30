//! Application composition for Dimple.

#![cfg(windows)]
#![forbid(unsafe_code)]

mod app;
mod cli;
pub mod config;
pub mod error;
mod jobs;
pub mod logging;
pub mod paths;

pub use config::{AppConfig, ConfigSource, LoadedConfig};
pub use error::StartupError;
pub use paths::AppPaths;

use dimple_win::os::{ComApartment, try_enable_per_monitor_v2};

/// Process-level state that must stay alive while the UI runs.
pub struct AppContext {
    pub paths: AppPaths,
    pub config: AppConfig,
    pub config_source: ConfigSource,
    /// Non-fatal logging setup failure. The UI can surface this once it exists;
    /// the rest of the application still runs without file logging.
    pub logging_error: Option<String>,
    /// Explanation of a previous self-update that did not complete; surfaced
    /// once at startup so a failed installer is visible without the console.
    pub update_failure: Option<String>,
    _com: ComApartment,
}

/// Initializes COM, logging, and local configuration.
pub fn initialize() -> Result<AppContext, StartupError> {
    let _ = try_enable_per_monitor_v2();
    let com = ComApartment::initialize()?;
    let paths = AppPaths::discover()?;

    // File logging is diagnostic, not a prerequisite for taking a screenshot.
    // Keep the process usable if the log location is unavailable (for example
    // under a restricted file-system sandbox or a locked-down profile).
    let logging_error = match logging::init(&paths.log_file) {
        Ok(()) => None,
        Err(error) => {
            eprintln!("Dimple file logging unavailable: {error}");
            Some(error.to_string())
        }
    };

    let mut loaded = match AppConfig::load(&paths.settings_file) {
        Ok(loaded) => loaded,
        Err(error) => {
            log::error!("failed to load configuration: {error}");
            return Err(error.into());
        }
    };
    let current_version = env!("CARGO_PKG_VERSION");
    let mut update_failure =
        take_update_failure_result().map(|detail| format_update_failure(&detail, current_version));
    match loaded
        .config
        .reconcile_pending_update_status(current_version)
    {
        config::PendingUpdateStatus::None => {}
        config::PendingUpdateStatus::Confirmed => {
            if let Err(error) = loaded.config.save(&paths.settings_file) {
                log::warn!("failed to persist confirmed update state: {error}");
            }
            log::info!("previous update confirmed as v{current_version}");
        }
        config::PendingUpdateStatus::Failed { version } => {
            log::warn!(
                "previous update to v{version} did not complete; still running v{current_version}"
            );
            if update_failure.is_none() {
                update_failure = Some(format!(
                    "上次更新到 v{version} 未完成，当前仍运行 v{current_version}；可重新检查更新并重试。"
                ));
            }
            if let Err(error) = loaded.config.save(&paths.settings_file) {
                log::warn!("failed to clear failed pending update state: {error}");
            }
        }
    }

    match &loaded.source {
        ConfigSource::Loaded => log::info!("configuration loaded"),
        ConfigSource::Defaults => log::info!("using default configuration"),
        ConfigSource::Recovered { backup: Some(path) } => {
            log::warn!("configuration was invalid; moved to {}", path.display())
        }
        ConfigSource::Recovered { backup: None } => {
            log::warn!("configuration was invalid; backup could not be created")
        }
        ConfigSource::Unsupported { found } => {
            log::warn!(
                "configuration schema {found} is newer than supported schema {}; using defaults without modifying the file",
                crate::config::CONFIG_SCHEMA_VERSION
            );
        }
        ConfigSource::Unavailable { kind } => {
            log::warn!("configuration could not be read ({kind:?}); using defaults in memory");
        }
    }

    log::info!(
        "Dimple {} foundation initialized",
        env!("CARGO_PKG_VERSION")
    );

    Ok(AppContext {
        paths,
        config: loaded.config,
        config_source: loaded.source,
        logging_error,
        update_failure,
        _com: com,
    })
}

/// Reads and removes the updater failure receipt left by a previous launch.
fn take_update_failure_result() -> Option<String> {
    let directory = crate::paths::update_cache_dir().ok()?;
    take_update_failure_result_from(&directory)
}

fn take_update_failure_result_from(directory: &std::path::Path) -> Option<String> {
    let path = dimple_win::update::update_result_path(directory);
    let content = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let content = content.trim_start_matches('\u{feff}').trim();
    if content.is_empty() {
        None
    } else {
        Some(content.chars().take(200).collect())
    }
}

fn format_update_failure(detail: &str, current_version: &str) -> String {
    let detail: String = detail.chars().take(200).collect();
    let reason = if detail == "sha256-mismatch" {
        "更新包 SHA256 校验失败".to_owned()
    } else if let Some(rest) = detail.strip_prefix("failed:") {
        format!("安装更新失败：{}", rest.trim())
    } else {
        detail
    };
    format!("上次更新未完成（{reason}）；当前仍运行 v{current_version}，可重新检查更新并重试。")
}

/// Starts the interactive M1/M2 shell and runs until the user exits.
pub fn run() -> Result<(), StartupError> {
    app::run()
}

/// Shows a fatal startup error in the same GPUI modal dialog style used by
/// the application. Used by the minimal binary entry point before the shell
/// exists (ADR-0083).
pub fn show_startup_error_dialog(title: &str, message: &str) {
    app::show_startup_error_dialog(title, message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_failure_notices_explain_reason_and_current_version() {
        let mismatch = format_update_failure("sha256-mismatch", "0.1.9");
        assert!(mismatch.contains("SHA256 校验失败"));
        assert!(mismatch.contains("当前仍运行 v0.1.9"));
        let script = format_update_failure("failed: 拒绝访问", "0.1.9");
        assert!(script.contains("安装更新失败：拒绝访问"));
        let long = format_update_failure(&"x".repeat(400), "0.1.9");
        assert!(long.chars().count() < 300);
    }

    #[test]
    fn update_failure_receipt_is_read_once_and_removed() {
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join("target")
                    .join("test-tmp")
            });
        let dir = base.join(format!("dimple-update-receipt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create receipt dir");
        let path = dimple_win::update::update_result_path(&dir);
        std::fs::write(&path, "\u{feff}sha256-mismatch\n").expect("write receipt");
        assert_eq!(
            take_update_failure_result_from(&dir).as_deref(),
            Some("sha256-mismatch")
        );
        assert!(!path.exists(), "receipt must be consumed");
        assert!(take_update_failure_result_from(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
