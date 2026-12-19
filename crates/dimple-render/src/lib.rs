//! Direct3D/Direct2D/DirectWrite rendering for Dimple.

#![cfg(windows)]

mod annotations;
pub mod error;
pub mod gpu;
pub mod image_io;
pub mod offscreen;
pub mod overlay;
mod text_raster;

pub use error::{RenderError, RenderResultExt};
pub use gpu::GpuContext;
pub use image_io::{decode_dib, decode_png_scaled, encode_png, scale_bitmap};
pub use offscreen::rasterize_annotations;
pub use overlay::{OverlayRenderer, OverlayScene};
pub use text_raster::measure_text;
