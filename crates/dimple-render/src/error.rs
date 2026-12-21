use thiserror::Error;
use windows::Win32::Foundation::D2DERR_RECREATE_TARGET;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};

/// Error returned by the rendering layer.
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("{context}: {source}")]
    Api {
        context: &'static str,
        #[source]
        source: windows::core::Error,
    },

    #[error("no usable Direct3D 11 device. Hardware: {hardware}. WARP: {warp}")]
    DeviceUnavailable { hardware: String, warp: String },

    #[error("invalid render surface dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },

    #[error(
        "frame dimensions {frame_width}x{frame_height} do not match target {target_width}x{target_height}"
    )]
    FrameSizeMismatch {
        frame_width: u32,
        frame_height: u32,
        target_width: u32,
        target_height: u32,
    },

    #[error("text pin is empty or contains only whitespace")]
    EmptyTextPin,

    #[error("text pin is too long ({chars} characters, {lines} lines)")]
    TextTooLong { chars: usize, lines: usize },
}

impl RenderError {
    pub(crate) fn api(context: &'static str, source: windows::core::Error) -> Self {
        Self::Api { context, source }
    }

    /// Returns true when the device should be recreated before drawing again.
    pub fn is_device_lost(&self) -> bool {
        let Self::Api { source, .. } = self else {
            return false;
        };
        let code = source.code();
        code == DXGI_ERROR_DEVICE_REMOVED
            || code == DXGI_ERROR_DEVICE_RESET
            || code == DXGI_ERROR_DEVICE_HUNG
            || code == D2DERR_RECREATE_TARGET
    }
}

/// Adds a context label to a Windows API error.
pub trait RenderResultExt<T> {
    fn context(self, context: &'static str) -> Result<T, RenderError>;
}

impl<T> RenderResultExt<T> for windows::core::Result<T> {
    fn context(self, context: &'static str) -> Result<T, RenderError> {
        self.map_err(|source| RenderError::api(context, source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;

    #[test]
    fn classifies_device_lost_results() {
        for code in [
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DEVICE_HUNG,
            D2DERR_RECREATE_TARGET,
        ] {
            let error = RenderError::api("synthetic", windows::core::Error::from_hresult(code));
            assert!(error.is_device_lost(), "{code:?} should be device-lost");
        }

        let unrelated = RenderError::api("synthetic", windows::core::Error::from_hresult(E_FAIL));
        assert!(!unrelated.is_device_lost());
    }
}
