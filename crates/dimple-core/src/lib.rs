//! Platform-independent models and image primitives for Dimple.

#![forbid(unsafe_code)]

pub mod annotation;
pub mod document;
pub mod error;
pub mod geometry;
pub mod image;
pub mod rich_text;

pub use annotation::{
    Annotation, AnnotationShape, AnnotationStyle, DEFAULT_ANNOTATION_COLOR,
    DEFAULT_ANNOTATION_STROKE_WIDTH, TextExtent, mosaic_grid_dimensions, sample_mosaic_blocks,
};
pub use error::ImageError;
pub use geometry::{PointI, RectI, SizeU};
pub use image::{BYTES_PER_PIXEL, Bitmap};
pub use rich_text::{
    MAX_RICH_HTML_BYTES, MAX_RICH_HTML_FRAGMENT_BYTES, MAX_RICH_TEXT_CHARS, RichTextDoc,
    RichTextSpan, RichTextStyle, parse_css_color,
};
