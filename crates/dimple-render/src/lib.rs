//! Direct3D/Direct2D/DirectWrite rendering for Dimple.

#![cfg(windows)]

mod annotations;
pub mod error;
pub mod gpu;
pub mod image_blur;
pub mod image_io;
pub mod offscreen;
pub mod overlay;
mod text_pin;
mod text_raster;

pub use error::{RenderError, RenderResultExt};
pub use gpu::GpuContext;
pub use image_blur::gaussian_blur_downsampled;
pub use image_io::{decode_dib, decode_png_scaled, encode_png, scale_bitmap};
pub use offscreen::rasterize_annotations;
pub use overlay::{LoupeColorFormat, OverlayRenderer, OverlayScene, PointerAssist};
pub use text_pin::{MAX_TEXT_PIN_CHARS, MAX_TEXT_PIN_LINES, render_rich_text_pin, render_text_pin};
pub use text_raster::{clear_text_raster_cache, measure_text};
