use thiserror::Error;

use crate::geometry::RectI;

/// Errors produced by the platform-independent image layer.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImageError {
    #[error("image dimensions {width}x{height} overflow the byte length")]
    TooLarge { width: u32, height: u32 },

    #[error("expected a BGRA8 buffer of {expected} bytes, got {actual}")]
    BufferLength { expected: usize, actual: usize },

    #[error("crop rectangle {rect:?} is outside the {width}x{height} image")]
    CropOutOfBounds {
        rect: RectI,
        width: u32,
        height: u32,
    },
}
