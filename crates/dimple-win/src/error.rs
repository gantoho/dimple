use dimple_core::ImageError;
use thiserror::Error;

/// Error returned by a Windows platform service.
#[derive(Debug, Error)]
pub enum WinError {
    #[error("{context}: {source}")]
    Api {
        context: &'static str,
        #[source]
        source: windows::core::Error,
    },

    #[error("{context}: invalid input")]
    InvalidInput { context: &'static str },

    #[error(transparent)]
    Image(#[from] ImageError),

    #[error("更新失败：{0}")]
    Update(String),

    #[error("{0}")]
    Limit(&'static str),
}

impl WinError {
    pub(crate) fn api(context: &'static str, source: windows::core::Error) -> Self {
        Self::Api { context, source }
    }

    pub(crate) fn invalid(context: &'static str) -> Self {
        Self::InvalidInput { context }
    }

    pub(crate) fn last_os_error(context: &'static str) -> Self {
        Self::api(context, windows::core::Error::from_thread())
    }

    pub fn update(message: impl Into<String>) -> Self {
        Self::Update(message.into())
    }

    pub(crate) fn limit(message: &'static str) -> Self {
        Self::Limit(message)
    }
}

/// Adds a human-readable context label to a Windows API error.
pub trait WinResultExt<T> {
    fn context(self, context: &'static str) -> Result<T, WinError>;
}

impl<T> WinResultExt<T> for windows::core::Result<T> {
    fn context(self, context: &'static str) -> Result<T, WinError> {
        self.map_err(|source| WinError::api(context, source))
    }
}
