use thiserror::Error;

use crate::config::ConfigError;

/// Errors that can stop application startup.
#[derive(Debug, Error)]
pub enum StartupError {
    #[error(transparent)]
    Platform(#[from] dimple_win::WinError),

    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error("failed to decode brand logo: {0}")]
    BrandLogo(#[from] dimple_render::RenderError),

    #[error("invalid command line: {0}")]
    Arguments(String),
}
