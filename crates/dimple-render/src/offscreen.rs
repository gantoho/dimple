//! Final (annotated) image rasterization shared by copy and save.

use dimple_core::{Annotation, Bitmap, RectI};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_MAP_OPTIONS_READ, D2D1_UNIT_MODE_PIXELS,
    ID2D1Bitmap, ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{Error, Interface};

use crate::annotations::{
    AnnotationTarget, DrawScope, create_annotation_brush, create_annotation_stroke,
    draw_annotations,
};
use crate::error::{RenderError, RenderResultExt};
use crate::gpu::GpuContext;

/// Renders a cropped base image plus committed annotations into a CPU bitmap
/// with the same Direct2D drawing path used by the overlay preview.
///
/// The long-lived UI-thread GPU device is used to create a temporary offscreen
/// target, and the result is copied into a CPU-readable D2D bitmap immediately.
/// The returned bitmap is fully owned and can be moved to encoding workers.
pub fn rasterize_annotations(
    gpu: &GpuContext,
    base: &Bitmap,
    annotations: &[Annotation],
) -> Result<Bitmap, RenderError> {
    if base.is_empty() {
        return Err(RenderError::InvalidDimensions {
            width: base.width(),
            height: base.height(),
        });
    }

    // SAFETY: The GPU device is UI-thread-owned and the context is used only
    // within this function. Every D2D object is released before returning.
    let context = unsafe {
        gpu.d2d_device()
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
    }
    .context("ID2D1Device::CreateDeviceContext(final)")?;
    // SAFETY: This context is fresh and configured exactly once.
    unsafe {
        context.SetDpi(96.0, 96.0);
        context.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
    }

    let size = D2D_SIZE_U {
        width: base.width(),
        height: base.height(),
    };
    let format = D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    let target = create_gpu_bitmap(
        &context,
        size,
        D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        format,
    )?;
    // SAFETY: The target belongs to this context.
    unsafe { context.SetTarget(&target) };

    let base_bitmap = create_bitmap_from_image(&context, base)?;
    let brush = create_annotation_brush(&context)?;
    let stroke = create_annotation_stroke(gpu.d2d_factory())?;

    let full = RectI::new(0, 0, base.width() as i32, base.height() as i32);
    let rect = D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: base.width() as f32,
        bottom: base.height() as f32,
    };
    let draw_scope = DrawScope::begin(&context);
    let draw_result = (|| -> Result<(), RenderError> {
        // SAFETY: DrawScope balances BeginDraw/EndDraw even on an early error.
        unsafe {
            context.Clear(None);
            context.DrawBitmap(
                &base_bitmap,
                Some(&rect),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&rect),
                None,
            );
        }
        draw_annotations(
            &AnnotationTarget {
                context: &context,
                factory: gpu.d2d_factory(),
                origin: dimple_core::PointI::new(0, 0),
                clip: full,
                // One-shot rasterization: each text is drawn once, so a
                // renderer-scoped cache would only retain pixels for nothing.
                text_bitmaps: None,
            },
            annotations,
            None,
            &brush,
            &stroke,
        )?;
        Ok(())
    })();
    let end_result = draw_scope.finish();

    // SAFETY: The target is owned by this context and must be detached before
    // the context is dropped; this is safe even if drawing failed.
    unsafe { context.SetTarget(None) };

    draw_result?;
    end_result?;

    let cpu = create_gpu_bitmap(
        &context,
        size,
        D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        format,
    )?;
    let source: ID2D1Bitmap = target
        .cast::<ID2D1Bitmap>()
        .context("ID2D1Bitmap1::cast(source)")?;
    let destination: ID2D1Bitmap = cpu
        .cast::<ID2D1Bitmap>()
        .context("ID2D1Bitmap1::cast(destination)")?;
    // SAFETY: The source target has completed drawing and the CPU bitmap has
    // exactly the same dimensions and pixel format.
    unsafe { destination.CopyFromBitmap(None, &source, None) }
        .context("ID2D1Bitmap::CopyFromBitmap(final)")?;

    read_pixels(&cpu, base.width(), base.height())
        .map_err(|error| RenderError::api("ID2D1Bitmap1::Map(final)", error))
}

fn create_gpu_bitmap(
    context: &ID2D1DeviceContext,
    size: D2D_SIZE_U,
    options: windows::Win32::Graphics::Direct2D::D2D1_BITMAP_OPTIONS,
    pixel_format: D2D1_PIXEL_FORMAT,
) -> Result<ID2D1Bitmap1, RenderError> {
    let properties = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: pixel_format,
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        ..Default::default()
    };
    // SAFETY: The size and properties are valid for this D2D context.
    unsafe { context.CreateBitmap(size, None, 0, &properties) }.context("CreateBitmap(final)")
}

fn create_bitmap_from_image(
    context: &ID2D1DeviceContext,
    image: &Bitmap,
) -> Result<ID2D1Bitmap, RenderError> {
    let size = D2D_SIZE_U {
        width: image.width(),
        height: image.height(),
    };
    let pitch = u32::try_from(image.stride()).map_err(|_| RenderError::InvalidDimensions {
        width: image.width(),
        height: image.height(),
    })?;
    let properties = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    // SAFETY: The image buffer lives for the call and Direct2D copies it.
    let bitmap = unsafe {
        context.CreateBitmap(size, Some(image.data().as_ptr().cast()), pitch, &properties)
    }
    .context("CreateBitmap(final base)")?;
    bitmap
        .cast::<ID2D1Bitmap>()
        .context("ID2D1Bitmap1::cast(base)")
}

fn read_pixels(bitmap: &ID2D1Bitmap1, width: u32, height: u32) -> Result<Bitmap, Error> {
    // SAFETY: The bitmap was created as CPU-readable and is not bound as a
    // render target at this point.
    let mapped = unsafe { bitmap.Map(D2D1_MAP_OPTIONS_READ) }
        .map_err(|error| Error::new(E_FAIL, format!("failed to map final bitmap: {error}")))?;
    let pitch = mapped.pitch as usize;
    let row_bytes = width as usize * dimple_core::BYTES_PER_PIXEL;
    if row_bytes > pitch {
        // SAFETY: The mapping was acquired and must be released here even when
        // the unexpected pitch check fails.
        let _ = unsafe { bitmap.Unmap() };
        return Err(Error::new(
            E_FAIL,
            "final bitmap pitch is smaller than its row",
        ));
    }
    let mut data = vec![0u8; row_bytes * height as usize];
    for y in 0..height as usize {
        // SAFETY: The mapped bitmap has at least height rows and pitch bytes
        // per row; the destination slice has exactly row_bytes.
        let source = unsafe { mapped.bits.add(y * pitch) };
        let destination = &mut data[y * row_bytes..(y + 1) * row_bytes];
        // SAFETY: The source range is within the mapping's pitch.
        unsafe {
            std::ptr::copy_nonoverlapping(source, destination.as_mut_ptr(), row_bytes);
        }
    }
    // SAFETY: The mapping was acquired above and is released exactly once.
    let _ = unsafe { bitmap.Unmap() };
    Bitmap::from_bgra8(width, height, data)
        .map_err(|error| Error::new(E_FAIL, format!("invalid final bitmap: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dimple_core::{AnnotationStyle, PointI};

    #[test]
    fn final_rasterization_includes_annotations() {
        let gpu = GpuContext::new().expect("GPU context");
        let pixels = (0..100 * 100)
            .flat_map(|_| [100u8, 100, 100, 255])
            .collect();
        let base = Bitmap::from_bgra8(100, 100, pixels).expect("base");
        let annotation = Annotation::rectangle(
            RectI::new(10, 10, 90, 90),
            AnnotationStyle::new(0xFFFF0000, 6),
        );
        let result =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&annotation)).expect("final");
        assert_eq!(result.width(), 100);
        assert_eq!(result.height(), 100);
        // A pixel on the rectangle's top edge should be the pure red stroke.
        let pixel = &result.data()[(10 * 100 + 50) * 4..(10 * 100 + 50) * 4 + 4];
        assert_eq!(pixel, [0, 0, 255, 255]);
        // A pixel far from the rectangle remains the base color.
        let corner = &result.data()[0..4];
        assert_eq!(corner, [100, 100, 100, 255]);
    }

    #[test]
    fn final_rasterization_mosaic_covers_the_base_pixels() {
        let gpu = GpuContext::new().expect("GPU context");
        let base = Bitmap::from_bgra8(16, 16, [100u8, 100, 100, 255].repeat(256)).expect("base");
        let mosaic = Annotation::mosaic(
            RectI::new(0, 0, 16, 16),
            8,
            vec![0xFFFF0000, 0xFF00FF00, 0xFF0000FF, 0xFFFFFFFF],
        );
        let result =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&mosaic)).expect("final");
        let pixel = |x: usize, y: usize| {
            let offset = (y * 16 + x) * 4;
            &result.data()[offset..offset + 4]
        };
        assert_eq!(pixel(4, 4), [0, 0, 255, 255]);
        assert_eq!(pixel(12, 4), [0, 255, 0, 255]);
        assert_eq!(pixel(4, 12), [255, 0, 0, 255]);
        assert_eq!(pixel(12, 12), [255, 255, 255, 255]);
    }

    #[test]
    fn final_rasterization_matches_native_edit_line_metrics() {
        let gpu = GpuContext::new().expect("GPU context");
        let base = Bitmap::from_bgra8(160, 120, [255u8; 4].repeat(160 * 120)).expect("base");
        let extent = crate::text_raster::measure_text("H\nH", 18).expect("text measurement");
        let text = Annotation::text(
            PointI::new(16, 16),
            "H\nH".to_owned(),
            18,
            dimple_core::TextExtent::new(extent.0, extent.1),
            AnnotationStyle::new(0xFF000000, 1),
        );
        let result =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&text)).expect("final");
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        for y in 0..result.height() {
            let has_ink = (0..result.width()).any(|x| {
                let offset = ((y * result.width() + x) * 4) as usize;
                let pixel = &result.data()[offset..offset + 4];
                pixel[0] < 64 && pixel[1] < 64 && pixel[2] < 64
            });
            if has_ink {
                match ranges.last_mut() {
                    Some(last) if y == last.1 + 1 => last.1 = y,
                    _ => ranges.push((y, y)),
                }
            }
        }
        assert_eq!(ranges.len(), 2, "two lines of ink: {ranges:?}");
        let line_height = crate::text_raster::text_line_height(18).expect("text metrics");
        assert_eq!(
            i64::from(ranges[1].0) - i64::from(ranges[0].0),
            i64::from(line_height),
            "line pitch should match the native EDIT line height"
        );
    }

    #[test]
    fn final_rasterization_blends_translucent_highlights() {
        let gpu = GpuContext::new().expect("GPU context");
        let base = Bitmap::from_bgra8(100, 100, [0u8, 0, 0, 255].repeat(10_000)).expect("base");
        let highlight = Annotation::highlight(
            vec![PointI::new(10, 50), PointI::new(90, 50)],
            AnnotationStyle::new(0x80FF0000, 12),
        );
        let result =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&highlight)).expect("final");
        let offset = (50 * 100 + 50) * 4;
        let pixel = &result.data()[offset..offset + 4];
        assert_eq!(pixel[3], 255);
        assert!(pixel[2] >= 110 && pixel[2] <= 150, "red = {}", pixel[2]);
        assert!(pixel[0] <= 4, "blue = {}", pixel[0]);
        assert!(pixel[1] <= 4, "green = {}", pixel[1]);
    }

    #[test]
    fn failed_annotation_draw_keeps_the_gpu_context_usable() {
        let gpu = GpuContext::new().expect("GPU context");
        let base = Bitmap::from_bgra8(32, 32, [200u8, 200, 200, 255].repeat(1024)).expect("base");
        let broken = Annotation::text(
            PointI::new(0, 0),
            "W".repeat(2000),
            18,
            dimple_core::TextExtent::new(10, 10),
            AnnotationStyle::new(0xFF00_0000, 1),
        );
        let failure = rasterize_annotations(&gpu, &base, std::slice::from_ref(&broken))
            .expect_err("oversized text must fail inside the draw scope");
        assert!(matches!(failure, RenderError::InvalidDimensions { .. }));

        let rectangle = Annotation::rectangle(
            RectI::new(4, 4, 28, 28),
            AnnotationStyle::new(0xFFFF_0000, 4),
        );
        let result = rasterize_annotations(&gpu, &base, &[rectangle])
            .expect("a failed draw must still close its DrawScope cleanly");
        assert_eq!(result.rgb(16, 4), Some([255, 0, 0]));
    }

    #[test]
    fn mosaic_sampled_from_lower_layers_does_not_bake_upper_highlight() {
        use dimple_core::sample_mosaic_blocks;

        let gpu = GpuContext::new().expect("GPU context");
        let base = Bitmap::from_bgra8(16, 16, [255u8; 4].repeat(256)).expect("base");
        let bounds = RectI::new(0, 0, 16, 16);
        let blocks = sample_mosaic_blocks(&base, bounds, 8);
        assert_eq!(blocks, vec![0xFFFF_FFFF; 4]);
        let mosaic = Annotation::mosaic(bounds, 8, blocks);
        let highlight = Annotation::highlight(
            vec![PointI::new(0, 4), PointI::new(16, 4)],
            AnnotationStyle::new(0x8000_FF00, 8),
        );
        let reference =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&highlight)).expect("ref");
        let composed =
            rasterize_annotations(&gpu, &base, &[mosaic.clone(), highlight]).expect("composed");
        assert_eq!(
            composed.rgb(8, 4),
            reference.rgb(8, 4),
            "mosaic must not bake the upper highlight before it is drawn once"
        );

        // Deleting/undoing the upper highlight must leave no ghost color behind.
        let without_upper =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&mosaic)).expect("mosaic only");
        assert_eq!(without_upper.rgb(8, 4), Some([255, 255, 255]));
    }

    #[test]
    fn mosaic_blocks_refresh_when_lower_layer_colors_change() {
        use dimple_core::sample_mosaic_blocks;

        let gpu = GpuContext::new().expect("GPU context");
        let base = Bitmap::from_bgra8(16, 16, [255u8; 4].repeat(256)).expect("base");
        let bounds = RectI::new(0, 0, 16, 16);
        let red = Annotation::highlight(
            vec![PointI::new(0, 4), PointI::new(16, 4)],
            AnnotationStyle::new(0x80FF_0000, 8),
        );
        let red_blocks = sample_mosaic_blocks(
            &rasterize_annotations(&gpu, &base, std::slice::from_ref(&red)).expect("lower red"),
            bounds,
            8,
        );
        let red_mosaic = Annotation::mosaic(bounds, 8, red_blocks);
        let red_final =
            rasterize_annotations(&gpu, &base, &[red.clone(), red_mosaic]).expect("red final");
        let red_reference =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&red)).expect("red ref");
        assert_eq!(red_final.rgb(8, 4), red_reference.rgb(8, 4));

        let green = Annotation::highlight(
            vec![PointI::new(0, 4), PointI::new(16, 4)],
            AnnotationStyle::new(0x8000_FF00, 8),
        );
        let green_blocks = sample_mosaic_blocks(
            &rasterize_annotations(&gpu, &base, std::slice::from_ref(&green)).expect("lower green"),
            bounds,
            8,
        );
        let green_mosaic = Annotation::mosaic(bounds, 8, green_blocks);
        let green_final = rasterize_annotations(&gpu, &base, &[green.clone(), green_mosaic])
            .expect("green final");
        let green_reference =
            rasterize_annotations(&gpu, &base, std::slice::from_ref(&green)).expect("green ref");
        assert_eq!(green_final.rgb(8, 4), green_reference.rgb(8, 4));
        assert_ne!(
            red_final.rgb(8, 4),
            green_final.rgb(8, 4),
            "changing the lower layer must produce a different resampled mosaic"
        );
    }
}
