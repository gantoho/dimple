//! Per-user storage locations for Dimple.

use std::path::PathBuf;

use dimple_win::paths::dimple_data_dir;

use crate::StartupError;

/// All file-system locations used by the application.
#[derive(Clone, Debug)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub settings_file: PathBuf,
    pub logs_dir: PathBuf,
    pub log_file: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self, StartupError> {
        let data_dir = dimple_data_dir()?;
        let logs_dir = data_dir.join("logs");
        Ok(Self {
            settings_file: data_dir.join("settings.json"),
            log_file: logs_dir.join("dimple.log"),
            data_dir,
            logs_dir,
        })
    }
}

/// Cache directory for downloaded update packages (ADR-0024).
pub fn update_cache_dir() -> Result<PathBuf, StartupError> {
    Ok(dimple_data_dir()?.join("update"))
}
