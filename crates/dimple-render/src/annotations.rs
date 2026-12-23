//! Shared Direct2D drawing for previewed and final annotation primitives.

use std::cell::RefCell;
use std::collections::HashMap;

use dimple_core::{
    Annotation, AnnotationShape, DEFAULT_ANNOTATION_COLOR, PointI, RectI, mosaic_grid_dimensions,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1,
    D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_ELLIPSE,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_LINE_JOIN_ROUND, D2D1_STROKE_STYLE_PROPERTIES,
    ID2D1Bitmap, ID2D1DeviceContext, ID2D1Factory, ID2D1Factory1, ID2D1Geometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::Interface;
use windows_numerics::Vector2;

use crate::error::{RenderError, RenderResultExt};

pub(crate) fn create_annotation_brush(
    context: &ID2D1DeviceContext,
) -> Result<ID2D1SolidColorBrush, RenderError> {
    let color = color_from_argb(DEFAULT_ANNOTATION_COLOR);
    // SAFETY: The context and brush are owned by the same render session.
    unsafe { context.CreateSolidColorBrush(&color, None) }
        .context("CreateSolidColorBrush(annotation)")
}

pub(crate) fn create_annotation_stroke(
    factory: &ID2D1Factory1,
) -> Result<ID2D1StrokeStyle, RenderError> {
    let properties = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_FLAT,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    // ID2D1Factory1 shadows the base interface's method; use the base factory
    // explicitly so the result is the plain ID2D1StrokeStyle used by DrawLine.
    let factory: ID2D1Factory = factory
        .cast()
        .context("ID2D1Factory1::cast<ID2D1Factory>")?;
    // SAFETY: The properties are a plain value and no dash array is needed.
    unsafe { factory.CreateStrokeStyle(&properties, None) }.context("CreateStrokeStyle(annotation)")
}

pub(crate) struct AnnotationTarget<'a> {
    pub(crate) context: &'a ID2D1DeviceContext,
    pub(crate) factory: &'a ID2D1Factory1,
    pub(crate) origin: PointI,
    pub(crate) clip: RectI,
    /// Session-scoped text bitmaps. Overlay previews redraw the same committed
    /// text on every frame, so the uploaded glyph pixels are reused instead of
    /// being re-encoded and re-uploaded for each repaint. One-shot offscreen
    /// rasterization passes `None`.
    pub(crate) text_bitmaps: Option<&'a RefCell<TextBitmapCache>>,
}

/// Direct2D bitmaps for text primitives, owned by one renderer (one capture
/// session and graphics device) and dropped with it.
pub(crate) struct TextBitmapCache {
    entries: HashMap<(String, i32, u32), ID2D1Bitmap>,
    bytes: usize,
}

/// Caps keep pathological documents from retaining large GPU surfaces; the
/// cache is a repaint optimization, not a pixel store.
const MAX_TEXT_BITMAP_BYTES: usize = 16 * 1024 * 1024;
const MAX_TEXT_BITMAP_ENTRIES: usize = 64;
const MAX_SINGLE_TEXT_BITMAP_BYTES: usize = 4 * 1024 * 1024;

impl TextBitmapCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
        }
    }

    fn get_or_create(
        &mut self,
        context: &ID2D1DeviceContext,
        text: &str,
        font_px: i32,
        color_argb: u32,
    ) -> Result<ID2D1Bitmap, RenderError> {
        let key = (
            crate::text_raster::normalize_text(text),
            font_px.max(1),
            color_argb,
        );
        if let Some(bitmap) = self.entries.get(&key) {
            return Ok(bitmap.clone());
        }
        let raster = crate::text_raster::rasterize_text(&key.0, key.1, key.2)?;
        let bitmap = create_text_bitmap(context, &raster)?;
        let bytes = raster.pixels.len();
        match text_bitmap_admission(self.entries.len(), self.bytes, bytes) {
            TextBitmapAdmission::Skip => {}
            TextBitmapAdmission::ReplaceCache => {
                self.entries.clear();
                self.bytes = 0;
                self.bytes = bytes;
                self.entries.insert(key, bitmap.clone());
            }
            TextBitmapAdmission::Store => {
                self.bytes = self.bytes.saturating_add(bytes);
                self.entries.insert(key, bitmap.clone());
            }
        }
        Ok(bitmap)
    }
}

/// Admitting a new text bitmap only ever grows the cache within fixed limits;
/// exceeding a limit drops the whole cache instead of tracking LRU order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextBitmapAdmission {
    Skip,
    ReplaceCache,
    Store,
}

fn text_bitmap_admission(
    entry_count: usize,
    used_bytes: usize,
    bytes: usize,
) -> TextBitmapAdmission {
    if bytes > MAX_SINGLE_TEXT_BITMAP_BYTES {
        return TextBitmapAdmission::Skip;
    }
    if entry_count >= MAX_TEXT_BITMAP_ENTRIES
        || used_bytes.saturating_add(bytes) > MAX_TEXT_BITMAP_BYTES
    {
        return TextBitmapAdmission::ReplaceCache;
    }
    TextBitmapAdmission::Store
}

/// Balances Direct2D's BeginDraw/EndDraw pair even when a drawing helper or a
/// future `?` returns early. Leaving a device context inside an open draw
/// segment can wedge all subsequent drawing for the session.
pub(crate) struct DrawScope<'a> {
    context: &'a ID2D1DeviceContext,
    finished: bool,
}

impl<'a> DrawScope<'a> {
    pub(crate) fn begin(context: &'a ID2D1DeviceContext) -> Self {
        // SAFETY: The context is owned by the calling renderer, which keeps it
        // alive for this scope and does not start a second draw segment.
        unsafe {
            context.BeginDraw();
        }
        Self {
            context,
            finished: false,
        }
    }

    pub(crate) fn finish(mut self) -> Result<(), RenderError> {
        self.finished = true;
        // SAFETY: `begin` was called on this same context and this is its one
        // balancing EndDraw call.
        unsafe { self.context.EndDraw(None, None) }.context("ID2D1RenderTarget::EndDraw")
    }
}

impl Drop for DrawScope<'_> {
    fn drop(&mut self) {
        if !self.finished {
            // SAFETY: The scope owns the open BeginDraw segment. Ignore the
            // secondary error here because the original early-return error is
            // the one the caller needs to report.
            unsafe {
                let _ = self.context.EndDraw(None, None);
            }
        }
    }
}

/// Draws committed annotations and one possible in-progress draft.
///
/// The target origin maps selection-local annotation coordinates into the
/// render target, and the clip rectangle bounds the allowed output. The caller
/// must have called `BeginDraw` and must call `EndDraw` after this function
/// returns.
pub(crate) fn draw_annotations(
    target: &AnnotationTarget<'_>,
    annotations: &[Annotation],
    draft: Option<&Annotation>,
    brush: &ID2D1SolidColorBrush,
    stroke_style: &ID2D1StrokeStyle,
) -> Result<(), RenderError> {
    if annotations.is_empty() && draft.is_none() {
        return Ok(());
    }

    let clip_rect = D2D_RECT_F {
        left: target.clip.left as f32,
        top: target.clip.top as f32,
        right: target.clip.right as f32,
        bottom: target.clip.bottom as f32,
    };
    // SAFETY: The clip rectangle is valid for the duration of the call; the
    // matching PopAxisAlignedClip below is always executed.
    unsafe {
        target
            .context
            .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_ALIASED)
    };
    let mut result = Ok(());
    for annotation in annotations {
        if let Err(error) = draw_annotation(target, annotation, brush, stroke_style) {
            result = Err(error);
            break;
        }
    }
    if result.is_ok() {
        if let Some(annotation) = draft {
            result = draw_annotation(target, annotation, brush, stroke_style);
        }
    }
    // SAFETY: This balances the PushAxisAlignedClip above.
    unsafe { target.context.PopAxisAlignedClip() };
    result
}

fn draw_annotation(
    target: &AnnotationTarget<'_>,
    annotation: &Annotation,
    brush: &ID2D1SolidColorBrush,
    stroke_style: &ID2D1StrokeStyle,
) -> Result<(), RenderError> {
    let context = target.context;
    let factory = target.factory;
    let origin = target.origin;
    if let AnnotationShape::Mosaic {
        bounds,
        block_size,
        blocks,
    } = &annotation.shape
    {
        draw_mosaic(context, origin, *bounds, *block_size, blocks, brush);
        return Ok(());
    }

    let style = annotation.style;
    let color = color_from_argb(style.color);
    let stroke_width = style.effective_stroke_width() as f32;
    // SAFETY: The brush belongs to the active context and is only used inside
    // this renderer's BeginDraw/EndDraw block.
    unsafe {
        brush.SetColor(&color);
    }

    match &annotation.shape {
        AnnotationShape::Rectangle { bounds } => {
            let rect = offset_rect(*bounds, origin);
            if rect.is_empty() {
                return Ok(());
            }
            let rect = D2D_RECT_F {
                left: rect.left as f32,
                top: rect.top as f32,
                right: rect.right as f32,
                bottom: rect.bottom as f32,
            };
            // SAFETY: The rectangle and brush are valid values for this context.
            unsafe { context.DrawRectangle(&rect, brush, stroke_width, Some(stroke_style)) };
        }
        AnnotationShape::Ellipse { bounds } => {
            let rect = offset_rect(*bounds, origin);
            if rect.is_empty() {
                return Ok(());
            }
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 {
                    X: (rect.left as f32 + rect.right as f32) / 2.0,
                    Y: (rect.top as f32 + rect.bottom as f32) / 2.0,
                },
                radiusX: rect.width() as f32 / 2.0,
                radiusY: rect.height() as f32 / 2.0,
            };
            // SAFETY: The ellipse and brush are valid values for this context.
            unsafe { context.DrawEllipse(&ellipse, brush, stroke_width, Some(stroke_style)) };
        }
        AnnotationShape::Line { start, end } => {
            if start == end {
                return Ok(());
            }
            let a = vector(*start, origin);
            let b = vector(*end, origin);
            // SAFETY: Both endpoints and the brush are valid for this context.
            unsafe { context.DrawLine(a, b, brush, stroke_width, Some(stroke_style)) };
        }
        AnnotationShape::Arrow { start, end } => {
            draw_arrow(
                context,
                *start,
                *end,
                origin,
                stroke_width,
                brush,
                stroke_style,
            );
        }
        AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
            draw_polyline(
                context,
                factory,
                points,
                origin,
                stroke_width,
                brush,
                stroke_style,
            )?;
        }
        AnnotationShape::Text {
            position,
            text,
            size,
            ..
        } => {
            draw_text(target, *position, text, *size, annotation.style.color)?;
        }
        AnnotationShape::Mosaic { .. } => unreachable!("mosaic handled before styling"),
    }
    Ok(())
}

/// Renders a text primitive at its anchor point using the same GDI font and
/// anti-aliasing settings as the native text editor, so the text weight does
/// not change when editing ends.
fn draw_text(
    target: &AnnotationTarget<'_>,
    position: PointI,
    text: &str,
    font_px: i32,
    color_argb: u32,
) -> Result<(), RenderError> {
    if text.is_empty() {
        return Ok(());
    }
    let bitmap = match target.text_bitmaps {
        Some(cache) => {
            cache
                .borrow_mut()
                .get_or_create(target.context, text, font_px, color_argb)?
        }
        None => {
            let raster = crate::text_raster::rasterize_text(text, font_px, color_argb)?;
            create_text_bitmap(target.context, &raster)?
        }
    };
    // SAFETY: The bitmap is owned by this call or the renderer's cache and the
    // query only reads its stored dimensions.
    let size = unsafe { bitmap.GetPixelSize() };
    let left = target.origin.x.saturating_add(position.x) as f32;
    let top = target.origin.y.saturating_add(position.y) as f32;
    let destination = D2D_RECT_F {
        left,
        top,
        right: left + size.width as f32,
        bottom: top + size.height as f32,
    };
    let source = D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: size.width as f32,
        bottom: size.height as f32,
    };
    // SAFETY: Inside BeginDraw/EndDraw; the bitmap is the size of the source
    // rect and is drawn into the clipped target.
    unsafe {
        target.context.DrawBitmap(
            &bitmap,
            Some(&destination),
            1.0,
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            Some(&source),
            None,
        );
    }
    Ok(())
}

fn create_text_bitmap(
    context: &ID2D1DeviceContext,
    raster: &crate::text_raster::TextRaster,
) -> Result<ID2D1Bitmap, RenderError> {
    let size = D2D_SIZE_U {
        width: raster.width,
        height: raster.height,
    };
    let format = D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    let properties = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: format,
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    let pitch = raster.width * dimple_core::BYTES_PER_PIXEL as u32;
    // SAFETY: The pixel buffer is premultiplied BGRA with exactly the declared
    // dimensions and pitch; Direct2D copies it during creation.
    let bitmap = unsafe {
        context.CreateBitmap(
            size,
            Some(raster.pixels.as_ptr().cast()),
            pitch,
            &properties,
        )
    }
    .context("ID2D1DeviceContext::CreateBitmap(text)")?;
    let bitmap: ID2D1Bitmap = bitmap.cast().context("ID2D1Bitmap1::cast(text)")?;
    Ok(bitmap)
}

fn draw_mosaic(
    context: &ID2D1DeviceContext,
    origin: PointI,
    bounds: RectI,
    block_size: i32,
    blocks: &[u32],
    brush: &ID2D1SolidColorBrush,
) {
    let (columns, rows) = mosaic_grid_dimensions(bounds, block_size);
    if columns <= 0 || rows <= 0 || block_size <= 0 {
        return;
    }
    if blocks.len() < (columns as usize).saturating_mul(rows as usize) {
        return;
    }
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
            if block.is_empty() {
                continue;
            }
            let color = blocks[row as usize * columns as usize + column as usize];
            let color = color_from_argb(color);
            let rect = offset_rect(block, origin);
            let rect = D2D_RECT_F {
                left: rect.left as f32,
                top: rect.top as f32,
                right: rect.right as f32,
                bottom: rect.bottom as f32,
            };
            // SAFETY: The brush and integer-aligned rectangle are valid for the
            // active context and are used inside BeginDraw/EndDraw.
            unsafe {
                brush.SetColor(&color);
                context.FillRectangle(&rect, brush);
            }
        }
    }
}

fn draw_polyline(
    context: &ID2D1DeviceContext,
    factory: &ID2D1Factory1,
    points: &[PointI],
    origin: PointI,
    stroke_width: f32,
    brush: &ID2D1SolidColorBrush,
    stroke_style: &ID2D1StrokeStyle,
) -> Result<(), RenderError> {
    if points.len() < 2 {
        return Ok(());
    }
    let base_factory: ID2D1Factory = factory
        .cast()
        .context("ID2D1Factory1::cast<ID2D1Factory>")?;
    // SAFETY: The factory and returned geometry are owned by the same render
    // session and used only on this thread.
    let path = unsafe { base_factory.CreatePathGeometry() }.context("CreatePathGeometry")?;
    // SAFETY: The geometry is freshly created and opened exactly once.
    let sink = unsafe { path.Open() }.context("ID2D1PathGeometry::Open")?;
    // SAFETY: The sink is live and receives the polyline in order.
    unsafe {
        sink.BeginFigure(vector(points[0], origin), D2D1_FIGURE_BEGIN_FILLED);
        for point in &points[1..] {
            sink.AddLine(vector(*point, origin));
        }
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        let _ = sink.Close();
    }
    let geometry: ID2D1Geometry = path.cast().context("ID2D1PathGeometry::cast")?;
    // SAFETY: The geometry is complete and the brush/stroke are owned by this
    // render session.
    unsafe {
        context.DrawGeometry(&geometry, brush, stroke_width, Some(stroke_style));
    }
    Ok(())
}

fn draw_arrow(
    context: &ID2D1DeviceContext,
    start: PointI,
    end: PointI,
    origin: PointI,
    stroke_width: f32,
    brush: &ID2D1SolidColorBrush,
    stroke_style: &ID2D1StrokeStyle,
) {
    if start == end {
        return;
    }
    let a = vector(start, origin);
    let b = vector(end, origin);
    // SAFETY: Both endpoints and the brush are valid for this context.
    unsafe { context.DrawLine(a, b, brush, stroke_width, Some(stroke_style)) };

    let dx = b.X - a.X;
    let dy = b.Y - a.Y;
    let length = (dx * dx + dy * dy).sqrt();
    if length <= f32::EPSILON {
        return;
    }
    let head_length = (stroke_width * 4.0).max(10.0).min(length);
    let half_width = head_length * 0.5;
    let ux = dx / length;
    let uy = dy / length;
    let base_x = b.X - ux * head_length;
    let base_y = b.Y - uy * head_length;
    let px = -uy * half_width;
    let py = ux * half_width;
    let left = Vector2 {
        X: base_x + px,
        Y: base_y + py,
    };
    let right = Vector2 {
        X: base_x - px,
        Y: base_y - py,
    };
    // SAFETY: The arrowhead endpoints are derived from finite, bounded inputs.
    unsafe { context.DrawLine(left, b, brush, stroke_width, Some(stroke_style)) };
    // SAFETY: Same as above.
    unsafe { context.DrawLine(right, b, brush, stroke_width, Some(stroke_style)) };
}

fn offset_rect(bounds: RectI, origin: PointI) -> RectI {
    bounds.offset(origin.x, origin.y)
}

fn vector(point: PointI, origin: PointI) -> Vector2 {
    Vector2 {
        X: point.x.saturating_add(origin.x) as f32,
        Y: point.y.saturating_add(origin.y) as f32,
    }
}

fn color_from_argb(color: u32) -> D2D1_COLOR_F {
    let alpha = ((color >> 24) & 0xFF) as f32 / 255.0;
    let red = ((color >> 16) & 0xFF) as f32 / 255.0;
    let green = ((color >> 8) & 0xFF) as f32 / 255.0;
    let blue = (color & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F {
        r: red,
        g: green,
        b: blue,
        a: alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argb_conversion_keeps_component_order() {
        let color = color_from_argb(0x80FF3B30);
        assert!((color.a - 128.0 / 255.0).abs() < f32::EPSILON);
        assert!((color.r - 1.0).abs() < f32::EPSILON);
        assert!((color.g - 59.0 / 255.0).abs() < f32::EPSILON);
        assert!((color.b - 48.0 / 255.0).abs() < f32::EPSILON);
    }

    #[test]
    fn coordinates_are_translated_to_the_output_origin() {
        let translated = offset_rect(RectI::new(1, 2, 3, 4), PointI::new(10, 20));
        assert_eq!(translated, RectI::new(11, 22, 13, 24));
        let point = vector(PointI::new(1, 2), PointI::new(10, 20));
        assert_eq!(point.X, 11.0);
        assert_eq!(point.Y, 22.0);
    }

    #[test]
    fn text_bitmap_cache_admits_within_budgets_and_resets_when_full() {
        assert_eq!(
            text_bitmap_admission(0, 0, 1024),
            TextBitmapAdmission::Store
        );
        // A raster larger than the per-entry cap is never retained.
        assert_eq!(
            text_bitmap_admission(0, 0, MAX_SINGLE_TEXT_BITMAP_BYTES + 1),
            TextBitmapAdmission::Skip
        );
        // Exactly at the entry cap or byte budget forces a fresh cache.
        assert_eq!(
            text_bitmap_admission(MAX_TEXT_BITMAP_ENTRIES, 0, MAX_SINGLE_TEXT_BITMAP_BYTES),
            TextBitmapAdmission::ReplaceCache
        );
        assert_eq!(
            text_bitmap_admission(1, MAX_TEXT_BITMAP_BYTES - 512, 1024),
            TextBitmapAdmission::ReplaceCache
        );
        assert_eq!(
            text_bitmap_admission(1, MAX_TEXT_BITMAP_BYTES - 1024, 1024),
            TextBitmapAdmission::Store
        );
    }
}
