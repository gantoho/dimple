//! Application composition for Dimple.

#![cfg(windows)]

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
    if loaded
        .config
        .reconcile_pending_update(env!("CARGO_PKG_VERSION"))
    {
        if let Err(error) = loaded.config.save(&paths.settings_file) {
            log::warn!("failed to persist confirmed update state: {error}");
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
        _com: com,
    })
}

/// Starts the interactive M1/M2 shell and runs until the user exits.
pub fn run() -> Result<(), StartupError> {
    app::run()
}
