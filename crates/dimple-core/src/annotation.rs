//! Non-destructive annotation primitives.
//!
//! Coordinates are physical pixels relative to the committed screenshot
//! selection. Commit history operates on whole vector primitives (add, delete,
//! or replace geometry/style); the document intentionally stores vector
//! geometry rather than flattened image snapshots.

use crate::geometry::{PointI, RectI};
use crate::image::Bitmap;

/// ARGB color (0xAARRGGBB) used by the first annotation tools.
pub const DEFAULT_ANNOTATION_COLOR: u32 = 0xFFFF3B30;
/// Default stroke width in physical pixels.
pub const DEFAULT_ANNOTATION_STROKE_WIDTH: i32 = 3;

/// Visual style shared by the v1 annotation primitives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnnotationStyle {
    /// ARGB color in `0xAARRGGBB` layout.
    pub color: u32,
    /// Stroke width in physical pixels. Values below one are treated as one.
    pub stroke_width: i32,
}

impl Default for AnnotationStyle {
    fn default() -> Self {
        Self {
            color: DEFAULT_ANNOTATION_COLOR,
            stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
        }
    }
}

impl AnnotationStyle {
    pub const fn new(color: u32, stroke_width: i32) -> Self {
        Self {
            color,
            stroke_width,
        }
    }

    /// Stroke width actually used for rasterization.
    pub const fn effective_stroke_width(&self) -> i32 {
        if self.stroke_width > 0 {
            self.stroke_width
        } else {
            1
        }
    }
}

/// Measured rendered extent of a text primitive in physical pixels.
///
/// `dimple-core` cannot query GDI directly, so the UI layer measures the text
/// with the same layout used for rendering and stores the extent in the
/// primitive. Interactive bounds and hit-testing use this extent so the
/// selected outline, handles, and pointer hit area match the rendered glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextExtent {
    pub width: i32,
    pub height: i32,
}

impl TextExtent {
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }

    /// Rough fallback used only when GDI measurement is unavailable.
    pub fn estimate(text: &str, size: i32) -> Self {
        if text.is_empty() {
            return Self::new(0, 0);
        }
        let size = size.max(1);
        let line_height = size + size / 3;
        let mut width = 0i32;
        let mut lines = 0i32;
        for line in text.split('\n') {
            let estimate: i32 = line
                .chars()
                .map(|c| match c {
                    ' ' => size * 28 / 100,
                    c if c.is_ascii() => size * 55 / 100,
                    _ => size,
                })
                .fold(0i32, |acc, w| acc.saturating_add(w.max(1)));
            width = width.max(estimate.max(1));
            lines = lines.saturating_add(1);
        }
        Self::new(
            width.saturating_add(size / 8),
            lines.saturating_mul(line_height),
        )
    }
}

/// An immutable annotation primitive in selection-local coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnnotationShape {
    /// Outlined rectangle in half-open coordinates.
    Rectangle { bounds: RectI },
    /// Outlined ellipse in half-open coordinates.
    Ellipse { bounds: RectI },
    /// Straight line segment.
    Line { start: PointI, end: PointI },
    /// Straight arrow pointing from `start` to `end`.
    Arrow { start: PointI, end: PointI },
    /// Freehand stroke. Each consecutive pair of points is connected.
    Pen { points: Vec<PointI> },
    /// Semi-transparent freehand highlighter stroke.
    Highlight { points: Vec<PointI> },
    /// Privacy mosaic. `blocks` stores the opaque ARGB colors sampled from the
    /// composited image below at commit time, in row-major order over a grid
    /// anchored at `bounds.left/top` with `block_size` physical pixels.
    Mosaic {
        bounds: RectI,
        block_size: i32,
        blocks: Vec<u32>,
    },
    /// Multi-line text anchored at `position` (its top-left corner). `size`
    /// is the font size in physical pixels; the text itself is plain UTF-8;
    /// `extent` is the measured rendered bitmap size in physical pixels.
    Text {
        position: PointI,
        text: String,
        size: i32,
        extent: TextExtent,
    },
}

/// A committed annotation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotation {
    pub shape: AnnotationShape,
    pub style: AnnotationStyle,
}

fn rect_covering_points(a: PointI, b: PointI) -> RectI {
    let left = a.x.min(b.x);
    let top = a.y.min(b.y);
    let right = a.x.max(b.x).saturating_add(1);
    let bottom = a.y.max(b.y).saturating_add(1);
    RectI::new(left, top, right, bottom)
}

fn text_bounds(position: PointI, text: &str, extent: TextExtent) -> Option<RectI> {
    if text.is_empty() {
        return None;
    }
    Some(RectI::new(
        position.x,
        position.y,
        position.x.saturating_add(extent.width.max(1)),
        position.y.saturating_add(extent.height.max(1)),
    ))
}

fn stroke_hit_test(points: &[PointI], point: PointI, tolerance: i32) -> bool {
    if points.is_empty() {
        return false;
    }
    let tolerance_sq = i64::from(tolerance.max(0)).saturating_mul(i64::from(tolerance.max(0)));
    if points.len() == 1 {
        let dx = i64::from(points[0].x) - i64::from(point.x);
        let dy = i64::from(points[0].y) - i64::from(point.y);
        return dx * dx + dy * dy <= tolerance_sq;
    }
    // Exact integral comparison: `distance^2 <= tolerance^2` is equivalent to
    // `cross^2 <= tolerance^2 * length_sq` when the projection lies inside the
    // segment; endpoints are covered by the clamped projection cases.
    for pair in points.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let px = i64::from(point.x);
        let py = i64::from(point.y);
        let ax = i64::from(a.x);
        let ay = i64::from(a.y);
        let bx = i64::from(b.x);
        let by = i64::from(b.y);
        let abx = bx - ax;
        let aby = by - ay;
        let length_sq = abx * abx + aby * aby;
        if length_sq == 0 {
            let dx = px - ax;
            let dy = py - ay;
            if dx * dx + dy * dy <= tolerance_sq {
                return true;
            }
            continue;
        }
        let dot = (px - ax) * abx + (py - ay) * aby;
        if dot <= 0 {
            let dx = px - ax;
            let dy = py - ay;
            if dx * dx + dy * dy <= tolerance_sq {
                return true;
            }
        } else if dot >= length_sq {
            let dx = px - bx;
            let dy = py - by;
            if dx * dx + dy * dy <= tolerance_sq {
                return true;
            }
        } else {
            let cross = abx * (py - ay) - aby * (px - ax);
            if cross.saturating_mul(cross) <= tolerance_sq.saturating_mul(length_sq) {
                return true;
            }
        }
    }
    false
}

fn rectangle_stroke_hit_test(bounds: RectI, point: PointI, tolerance: i32) -> bool {
    if bounds.is_empty() {
        return false;
    }
    // Closed path matching the centered D2D stroke at the rectangle edges.
    let corners = [
        PointI::new(bounds.left, bounds.top),
        PointI::new(bounds.right, bounds.top),
        PointI::new(bounds.right, bounds.bottom),
        PointI::new(bounds.left, bounds.bottom),
        PointI::new(bounds.left, bounds.top),
    ];
    stroke_hit_test(&corners, point, tolerance)
}

fn ellipse_stroke_hit_test(bounds: RectI, point: PointI, tolerance: i32) -> bool {
    if bounds.is_empty() {
        return false;
    }
    let radius_x = f64::from(bounds.width()) / 2.0;
    let radius_y = f64::from(bounds.height()) / 2.0;
    let center_x = f64::from(bounds.left) + radius_x;
    let center_y = f64::from(bounds.top) + radius_y;
    let dx = f64::from(point.x) - center_x;
    let dy = f64::from(point.y) - center_y;
    let implicit = (dx / radius_x).powi(2) + (dy / radius_y).powi(2) - 1.0;
    // First-order distance estimate |f| / |grad f|. It is exact on the axes
    // and sufficiently accurate across the multi-pixel hit tolerance.
    let gradient_x = 2.0 * dx / (radius_x * radius_x);
    let gradient_y = 2.0 * dy / (radius_y * radius_y);
    let gradient = (gradient_x * gradient_x + gradient_y * gradient_y).sqrt();
    if !gradient.is_finite() || gradient <= f64::EPSILON {
        return false;
    }
    implicit.abs() / gradient <= f64::from(tolerance.max(0))
}

impl AnnotationShape {
    /// Interaction bounds in selection-local physical pixels, or `None` for an
    /// empty shape. Rectangles are half-open; open strokes use an inclusive
    /// one-pixel extent around their anchor points.
    pub fn bounds(&self) -> Option<RectI> {
        match self {
            AnnotationShape::Rectangle { bounds }
            | AnnotationShape::Ellipse { bounds }
            | AnnotationShape::Mosaic { bounds, .. } => {
                if bounds.is_empty() {
                    None
                } else {
                    Some(*bounds)
                }
            }
            AnnotationShape::Line { start, end } | AnnotationShape::Arrow { start, end } => {
                Some(rect_covering_points(*start, *end))
            }
            AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                let first = *points.first()?;
                let (mut left, mut top, mut right, mut bottom) =
                    (first.x, first.y, first.x, first.y);
                for point in points.iter().skip(1) {
                    left = left.min(point.x);
                    top = top.min(point.y);
                    right = right.max(point.x);
                    bottom = bottom.max(point.y);
                }
                Some(RectI::new(
                    left,
                    top,
                    right.saturating_add(1),
                    bottom.saturating_add(1),
                ))
            }
            AnnotationShape::Text {
                position,
                text,
                extent,
                ..
            } => text_bounds(*position, text, *extent),
        }
    }

    /// Returns whether `point` is within `tolerance` physical pixels of the
    /// shape's interactive body. Hollow rectangles and ellipses only hit along
    /// their outline so their interior does not block the shapes or background
    /// behind them; mosaics and text use their filled bounds; lines, arrows,
    /// and freehand strokes test their geometry.
    pub fn hit_test(&self, point: PointI, tolerance: i32) -> bool {
        match self {
            AnnotationShape::Rectangle { bounds } => {
                rectangle_stroke_hit_test(*bounds, point, tolerance)
            }
            AnnotationShape::Ellipse { bounds } => {
                ellipse_stroke_hit_test(*bounds, point, tolerance)
            }
            AnnotationShape::Mosaic { bounds, .. } => bounds.contains_point(point),
            AnnotationShape::Line { start, end } | AnnotationShape::Arrow { start, end } => {
                stroke_hit_test(&[*start, *end], point, tolerance)
            }
            AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                stroke_hit_test(points, point, tolerance)
            }
            AnnotationShape::Text {
                position,
                text,
                extent,
                ..
            } => text_bounds(*position, text, *extent).is_some_and(|b| b.contains_point(point)),
        }
    }

    /// Translates every geometry point by `(dx, dy)`, saturating at the `i32`
    /// bounds. Used to keep annotations anchored to the frozen screenshot when
    /// the selection origin changes; it does not scale or edit geometry.
    pub fn translate(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        match self {
            AnnotationShape::Rectangle { bounds } | AnnotationShape::Ellipse { bounds } => {
                *bounds = bounds.offset(dx, dy);
            }
            AnnotationShape::Line { start, end } | AnnotationShape::Arrow { start, end } => {
                *start = start.offset(dx, dy);
                *end = end.offset(dx, dy);
            }
            AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                for point in points.iter_mut() {
                    *point = point.offset(dx, dy);
                }
            }
            AnnotationShape::Mosaic { bounds, .. } => {
                *bounds = bounds.offset(dx, dy);
            }
            AnnotationShape::Text { position, .. } => {
                *position = position.offset(dx, dy);
            }
        }
    }
}

impl Annotation {
    pub fn new(shape: AnnotationShape, style: AnnotationStyle) -> Self {
        Self { shape, style }
    }

    pub fn rectangle(bounds: RectI, style: AnnotationStyle) -> Self {
        Self::new(AnnotationShape::Rectangle { bounds }, style)
    }

    pub fn ellipse(bounds: RectI, style: AnnotationStyle) -> Self {
        Self::new(AnnotationShape::Ellipse { bounds }, style)
    }

    pub fn line(start: PointI, end: PointI, style: AnnotationStyle) -> Self {
        Self::new(AnnotationShape::Line { start, end }, style)
    }

    pub fn arrow(start: PointI, end: PointI, style: AnnotationStyle) -> Self {
        Self::new(AnnotationShape::Arrow { start, end }, style)
    }

    pub fn pen(points: Vec<PointI>, style: AnnotationStyle) -> Self {
        Self::new(AnnotationShape::Pen { points }, style)
    }

    pub fn highlight(points: Vec<PointI>, style: AnnotationStyle) -> Self {
        Self::new(AnnotationShape::Highlight { points }, style)
    }

    pub fn mosaic(bounds: RectI, block_size: i32, blocks: Vec<u32>) -> Self {
        Self::new(
            AnnotationShape::Mosaic {
                bounds,
                block_size,
                blocks,
            },
            AnnotationStyle::default(),
        )
    }

    pub fn text(
        position: PointI,
        text: String,
        size: i32,
        extent: TextExtent,
        style: AnnotationStyle,
    ) -> Self {
        Self::new(
            AnnotationShape::Text {
                position,
                text,
                size,
                extent,
            },
            style,
        )
    }

    /// Translates the primitive's geometry without touching its style.
    pub fn translate(&mut self, dx: i32, dy: i32) {
        self.shape.translate(dx, dy);
    }

    /// Interactive selection bounds in selection-local physical pixels.
    pub fn bounds(&self) -> Option<RectI> {
        self.shape.bounds()
    }

    /// Estimated heap + inline storage for one primitive. Used by the undo
    /// history budget so strokes and long text cannot grow memory without
    /// bound.
    pub fn storage_bytes(&self) -> usize {
        let inline = std::mem::size_of::<Self>();
        let extra = match &self.shape {
            AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                points.len().saturating_mul(std::mem::size_of::<PointI>())
            }
            AnnotationShape::Mosaic { blocks, .. } => {
                blocks.len().saturating_mul(std::mem::size_of::<u32>())
            }
            AnnotationShape::Text { text, .. } => text.len(),
            AnnotationShape::Rectangle { .. }
            | AnnotationShape::Ellipse { .. }
            | AnnotationShape::Line { .. }
            | AnnotationShape::Arrow { .. } => 0,
        };
        inline.saturating_add(extra)
    }

    /// Returns whether `point` hits this annotation's interactive body.
    pub fn hit_test(&self, point: PointI, tolerance: i32) -> bool {
        self.shape.hit_test(point, tolerance)
    }
}

/// Number of mosaic columns and rows for a rectangle and block size.
pub fn mosaic_grid_dimensions(bounds: RectI, block_size: i32) -> (i32, i32) {
    if block_size <= 0 || bounds.is_empty() {
        return (0, 0);
    }
    let columns = bounds.width().saturating_add(block_size - 1) / block_size;
    let rows = bounds.height().saturating_add(block_size - 1) / block_size;
    (columns, rows)
}

/// Samples average block colors for a mosaic from an already composited image.
///
/// `image` uses selection-local physical pixels and `bounds` shares that
/// coordinate space. Edge blocks average only the pixels inside both the block
/// and `bounds`; pixels outside `image` are ignored. Colors are returned as
/// opaque `0xAARRGGBB` values in row-major order.
pub fn sample_mosaic_blocks(image: &Bitmap, bounds: RectI, block_size: i32) -> Vec<u32> {
    let (columns, rows) = mosaic_grid_dimensions(bounds, block_size);
    if columns <= 0 || rows <= 0 {
        return Vec::new();
    }
    let image_bounds = RectI::new(
        0,
        0,
        i32::try_from(image.width()).unwrap_or(i32::MAX),
        i32::try_from(image.height()).unwrap_or(i32::MAX),
    );
    let mut blocks = vec![0u32; (columns as usize).saturating_mul(rows as usize)];
    let stride = image.stride();
    let data = image.data();

    for row in 0..rows {
        for column in 0..columns {
            let block_left = bounds
                .left
                .saturating_add(column.saturating_mul(block_size));
            let block_top = bounds.top.saturating_add(row.saturating_mul(block_size));
            let block = RectI::new(
                block_left,
                block_top,
                block_left.saturating_add(block_size).min(bounds.right),
                block_top.saturating_add(block_size).min(bounds.bottom),
            );
            let Some(sample) = block.intersect(&image_bounds) else {
                continue;
            };
            let mut sums = [0u64; 4];
            let mut count = 0u64;
            for y in sample.top..sample.bottom {
                let row_start = y as usize * stride;
                for x in sample.left..sample.right {
                    let offset = row_start + x as usize * 4;
                    sums[0] += u64::from(data[offset]);
                    sums[1] += u64::from(data[offset + 1]);
                    sums[2] += u64::from(data[offset + 2]);
                    sums[3] += u64::from(data[offset + 3]);
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let average = |sum: u64| ((sum + count / 2) / count).min(255) as u32;
            let blue = average(sums[0]);
            let green = average(sums[1]);
            let red = average(sums[2]);
            let alpha = average(sums[3]);
            blocks[(row as usize) * (columns as usize) + column as usize] =
                (alpha << 24) | (red << 16) | (green << 8) | blue;
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_style_has_a_valid_stroke() {
        let style = AnnotationStyle::default();
        assert_eq!(style.color, DEFAULT_ANNOTATION_COLOR);
        assert_eq!(
            style.effective_stroke_width(),
            DEFAULT_ANNOTATION_STROKE_WIDTH
        );
        assert_eq!(AnnotationStyle::new(0, 0).effective_stroke_width(), 1);
    }

    #[test]
    fn primitives_keep_their_geometry() {
        let style = AnnotationStyle::default();
        let bounds = RectI::new(1, 2, 11, 22);
        assert_eq!(
            Annotation::rectangle(bounds, style).shape,
            AnnotationShape::Rectangle { bounds }
        );
        let points = vec![PointI::new(1, 1), PointI::new(4, 5)];
        assert_eq!(
            Annotation::pen(points.clone(), style).shape,
            AnnotationShape::Pen { points }
        );
    }

    #[test]
    fn translate_moves_geometry_but_keeps_the_style() {
        let style = AnnotationStyle::new(0xFF00FF00, 5);
        let mut rectangle = Annotation::rectangle(RectI::new(1, 2, 11, 22), style);
        rectangle.translate(7, -5);
        assert_eq!(
            rectangle.shape,
            AnnotationShape::Rectangle {
                bounds: RectI::new(8, -3, 18, 17)
            }
        );
        assert_eq!(rectangle.style, style);

        let mut pen = Annotation::pen(
            vec![PointI::new(0, 0), PointI::new(4, 5), PointI::new(-2, 3)],
            style,
        );
        pen.translate(-3, 4);
        assert_eq!(
            pen.shape,
            AnnotationShape::Pen {
                points: vec![PointI::new(-3, 4), PointI::new(1, 9), PointI::new(-5, 7)]
            }
        );

        let mut line = Annotation::line(PointI::new(1, 1), PointI::new(2, 2), style);
        line.translate(0, 0);
        assert_eq!(
            line.shape,
            AnnotationShape::Line {
                start: PointI::new(1, 1),
                end: PointI::new(2, 2)
            }
        );

        let mut highlight = Annotation::highlight(vec![PointI::new(1, 2)], style);
        highlight.translate(3, -1);
        assert_eq!(
            highlight.shape,
            AnnotationShape::Highlight {
                points: vec![PointI::new(4, 1)]
            }
        );

        let mut mosaic = Annotation::mosaic(RectI::new(1, 2, 5, 6), 4, vec![0xFF112233]);
        mosaic.translate(-2, 3);
        assert_eq!(
            mosaic.shape,
            AnnotationShape::Mosaic {
                bounds: RectI::new(-1, 5, 3, 9),
                block_size: 4,
                blocks: vec![0xFF112233]
            }
        );
    }

    #[test]
    fn bounds_cover_each_shape_and_hit_tests_geometry() {
        let style = AnnotationStyle::default();
        let rect = Annotation::rectangle(RectI::new(2, 3, 12, 9), style);
        assert_eq!(rect.bounds(), Some(RectI::new(2, 3, 12, 9)));
        assert!(rect.hit_test(PointI::new(2, 3), 0));
        assert!(rect.hit_test(PointI::new(12, 3), 0));
        assert!(!rect.hit_test(PointI::new(7, 6), 0));
        assert!(rect.hit_test(PointI::new(7, 7), 2));
        assert!(!rect.hit_test(PointI::new(7, 6), 1));

        let ellipse = Annotation::ellipse(RectI::new(0, 0, 20, 20), style);
        assert_eq!(ellipse.bounds(), Some(RectI::new(0, 0, 20, 20)));
        assert!(ellipse.hit_test(PointI::new(0, 10), 0));
        assert!(ellipse.hit_test(PointI::new(20, 10), 0));
        assert!(ellipse.hit_test(PointI::new(10, 0), 0));
        assert!(!ellipse.hit_test(PointI::new(10, 10), 2));
        assert!(!ellipse.hit_test(PointI::new(4, 4), 1));
        assert!(ellipse.hit_test(PointI::new(3, 3), 1));
        assert!(ellipse.hit_test(PointI::new(17, 3), 1));

        let line = Annotation::line(PointI::new(0, 0), PointI::new(10, 10), style);
        assert_eq!(line.bounds(), Some(RectI::new(0, 0, 11, 11)));
        assert!(line.hit_test(PointI::new(5, 5), 1));
        assert!(line.hit_test(PointI::new(5, 7), 2));
        assert!(!line.hit_test(PointI::new(5, 9), 1));

        let pen = Annotation::pen(
            vec![PointI::new(1, 1), PointI::new(5, 1), PointI::new(5, 4)],
            style,
        );
        assert_eq!(pen.bounds(), Some(RectI::new(1, 1, 6, 5)));
        assert!(pen.hit_test(PointI::new(5, 3), 0));
        assert!(!pen.hit_test(PointI::new(4, 3), 0));

        let empty = Annotation::pen(Vec::new(), style);
        assert_eq!(empty.bounds(), None);
        assert!(!empty.hit_test(PointI::new(0, 0), 4));
    }

    #[test]
    fn text_bounds_use_the_measured_extent() {
        let style = AnnotationStyle::default();
        let extent = TextExtent::new(137, 46);
        let text = Annotation::text(
            PointI::new(10, 20),
            "123 中文".to_owned(),
            18,
            extent,
            style,
        );
        assert_eq!(text.bounds(), Some(RectI::new(10, 20, 147, 66)));
        assert!(text.hit_test(PointI::new(146, 65), 0));
        assert!(!text.hit_test(PointI::new(147, 65), 0));
        assert!(!text.hit_test(PointI::new(10, 66), 0));

        let mut moved = text.clone();
        moved.translate(-4, 7);
        assert_eq!(moved.bounds(), Some(RectI::new(6, 27, 143, 73)));
        assert_eq!(
            moved.shape,
            AnnotationShape::Text {
                position: PointI::new(6, 27),
                text: "123 中文".to_owned(),
                size: 18,
                extent,
            }
        );
    }

    #[test]
    fn empty_text_has_no_bounds() {
        let text = Annotation::text(
            PointI::new(0, 0),
            String::new(),
            18,
            TextExtent::new(10, 20),
            AnnotationStyle::default(),
        );
        assert_eq!(text.bounds(), None);
        assert!(!text.hit_test(PointI::new(1, 1), 0));
    }

    #[test]
    fn mosaic_sampling_averages_blocks_and_clips_edges() {
        let mut image = Bitmap::new(4, 4).expect("image");
        for (index, pixel) in image
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let x = index % 4;
            let y = index / 4;
            // BGRA: left half red-ish, right half blue-ish.
            if x < 2 {
                pixel.copy_from_slice(&[0, 0, 200, 255]);
            } else {
                pixel.copy_from_slice(&[200, 0, 0, 255]);
            }
            if y == 3 {
                pixel[0] = pixel[0].saturating_add(20);
            }
        }
        assert_eq!(mosaic_grid_dimensions(RectI::new(0, 0, 4, 4), 3), (2, 2));
        let blocks = sample_mosaic_blocks(&image, RectI::new(0, 0, 4, 4), 2);
        assert_eq!(blocks, vec![0xFFC80000, 0xFF0000C8, 0xFFC8000A, 0xFF0000D2]);

        // A partial edge block averages only pixels inside its bounds.
        let edge = sample_mosaic_blocks(&image, RectI::new(1, 1, 4, 4), 2);
        assert_eq!(edge.len(), 4);
        assert_eq!(edge[0], 0xFF640064);
        assert_eq!(edge[1], 0xFF0000C8);
        assert_eq!(edge[2], 0xFF640078);
        assert_eq!(edge[3], 0xFF0000DC);
        assert_eq!(
            sample_mosaic_blocks(&image, RectI::new(0, 0, 4, 4), 0),
            Vec::<u32>::new()
        );
    }
}
