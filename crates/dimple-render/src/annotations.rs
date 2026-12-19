//! Shared Direct2D drawing for previewed and final annotation primitives.

use dimple_core::{
    Annotation, AnnotationShape, DEFAULT_ANNOTATION_COLOR, PointI, RectI, mosaic_grid_dimensions,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_OPEN,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_LINE_JOIN_ROUND, D2D1_STROKE_STYLE_PROPERTIES,
    ID2D1DeviceContext, ID2D1Factory, ID2D1Factory1, ID2D1Geometry, ID2D1SolidColorBrush,
    ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory,
};
use windows::core::{Interface, PCWSTR};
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
    pub(crate) dwrite: &'a IDWriteFactory,
    pub(crate) origin: PointI,
    pub(crate) clip: RectI,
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
        } => {
            draw_text(
                context,
                target.dwrite,
                origin,
                *position,
                text,
                *size as f32,
                brush,
            )?;
        }
        AnnotationShape::Mosaic { .. } => unreachable!("mosaic handled before styling"),
    }
    Ok(())
}

/// Renders a text primitive with DirectWrite at its anchor point. Word
/// wrapping stays off so the text behaves like a single anchored block; the
/// draw is clipped by the caller's axis-aligned clip.
#[allow(clippy::too_many_arguments)]
fn draw_text(
    context: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    origin: PointI,
    position: PointI,
    text: &str,
    size: f32,
    brush: &ID2D1SolidColorBrush,
) -> Result<(), RenderError> {
    let text_utf16: Vec<u16> = text.encode_utf16().collect();
    let family: Vec<u16> = "Microsoft YaHei UI"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let locale: Vec<u16> = "zh-CN".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: The family and locale strings are NUL-terminated and live for
    // the duration of the call; the factory is owned by the render session.
    let format = unsafe {
        dwrite.CreateTextFormat(
            PCWSTR(family.as_ptr()),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            PCWSTR(locale.as_ptr()),
        )
    }
    .context("IDWriteFactory::CreateTextFormat(text)")?;
    // SAFETY: The format is a fresh object owned by this call.
    unsafe { format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING) }
        .context("IDWriteTextFormat::SetTextAlignment")?;
    // SAFETY: Same fresh object.
    unsafe { format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR) }
        .context("IDWriteTextFormat::SetParagraphAlignment")?;
    // SAFETY: Same fresh object.
    unsafe { format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) }
        .context("IDWriteTextFormat::SetWordWrapping")?;

    let left = (origin.x + position.x) as f32;
    let top = (origin.y + position.y) as f32;
    // The layout box is deliberately generous: wrapping is off and the
    // caller's clip confines the visible output to the selection.
    let layout = D2D_RECT_F {
        left,
        top,
        right: left + 4096.0,
        bottom: top + 4096.0,
    };
    // SAFETY: Inside BeginDraw/EndDraw; all references are valid for the call.
    unsafe {
        context.DrawText(
            &text_utf16,
            &format,
            &layout,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    Ok(())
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
}
