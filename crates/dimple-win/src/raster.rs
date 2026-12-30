//! Small CPU antialiasing rasterizer for self-drawn UI primitives.
//!
//! GDI's `RoundRect`/`Ellipse`/`Polyline` primitives are binary at the target
//! resolution. The UI modules used to rely on supersampling alone, which gives
//! only coarse edge levels on large overlays and leaves 4K history overlays
//! aliased. These helpers blend analytic coverage directly into the active DIB
//! target, so rounded cards, pills, borders, icons and dots stay smooth at any
//! supersampling factor (including the 1x history overlay fallback).
//!
//! GDI text and bitmap blits still run through the same DIB; `mark_gdi_dirty`
//! and `flush_before_direct` keep their batched writes ordered around direct
//! pixel writes.

use std::cell::Cell;

use dimple_core::RectI;
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::GdiFlush;

#[derive(Clone, Copy)]
struct Target {
    bits: *mut u8,
    width: i32,
    height: i32,
    clip: Option<RectI>,
}

thread_local! {
    static TARGET: Cell<Option<Target>> = const { Cell::new(None) };
    static GDI_DIRTY: Cell<bool> = const { Cell::new(false) };
}

/// Installs a DIB pixel target for the current UI thread and restores the
/// previous target on drop. The renderer must keep the DIB alive and selected
/// for the guard's lifetime.
pub(crate) struct RasterGuard {
    previous: Option<Target>,
}

impl RasterGuard {
    pub(crate) fn new(bits: *mut u8, width: i32, height: i32) -> Self {
        let previous = TARGET.with(|cell| {
            cell.replace(Some(Target {
                bits,
                width,
                height,
                clip: None,
            }))
        });
        GDI_DIRTY.with(|dirty| dirty.set(false));
        Self { previous }
    }
}

impl Drop for RasterGuard {
    fn drop(&mut self) {
        // A renderer's final downsample flushes GDI itself; avoid leaving a
        // dirty flag for the next unrelated target.
        GDI_DIRTY.with(|dirty| dirty.set(false));
        TARGET.with(|cell| cell.set(self.previous));
    }
}

/// Temporarily restricts direct raster writes to `clip` (in DIB pixels).
pub(crate) struct ClipGuard {
    previous: Option<Option<RectI>>,
}

pub(crate) fn clip_guard(clip: Option<RectI>) -> ClipGuard {
    let previous = TARGET.with(|cell| {
        let mut target = cell.get()?;
        let previous = target.clip;
        target.clip = clip;
        cell.set(Some(target));
        Some(previous)
    });
    ClipGuard { previous }
}

impl Drop for ClipGuard {
    fn drop(&mut self) {
        let Some(previous) = self.previous else {
            return;
        };
        TARGET.with(|cell| {
            if let Some(mut target) = cell.get() {
                target.clip = previous;
                cell.set(Some(target));
            }
        });
    }
}

pub(crate) fn is_active() -> bool {
    TARGET.with(|cell| cell.get().is_some())
}

/// Marks that a GDI draw may still be queued for the active target.
pub(crate) fn mark_gdi_dirty() {
    if is_active() {
        GDI_DIRTY.with(|dirty| dirty.set(true));
    }
}

/// Drains queued GDI drawing before direct pixel writes touch the same DIB.
pub(crate) fn flush_before_direct() {
    if GDI_DIRTY.with(|dirty| dirty.replace(false)) {
        // SAFETY: GdiFlush takes no pointers and only drains this thread's GDI
        // batch queue.
        unsafe {
            let _ = GdiFlush();
        }
    }
}

fn with_target<T>(f: impl FnOnce(&mut [u8], i32, i32, Option<RectI>) -> T) -> Option<T> {
    let target = TARGET.with(|cell| cell.get())?;
    flush_before_direct();
    let byte_len = usize::try_from(target.width)
        .ok()?
        .checked_mul(usize::try_from(target.height).ok()?)?
        .checked_mul(4)?;
    // SAFETY: The active RasterGuard's owner keeps the DIB allocated and
    // selected for the entire render; width/height are the DIB dimensions.
    let pixels = unsafe { std::slice::from_raw_parts_mut(target.bits, byte_len) };
    Some(f(pixels, target.width, target.height, target.clip))
}

/// Converts a GDI `COLORREF` (`0x00BBGGRR`) into the DIB's BGRA byte order.
fn color_components(color: COLORREF) -> (u8, u8, u8) {
    (
        ((color.0 >> 16) & 0xFF) as u8,
        ((color.0 >> 8) & 0xFF) as u8,
        (color.0 & 0xFF) as u8,
    )
}

fn blend(pixels: &mut [u8], width: i32, x: i32, y: i32, color: (u8, u8, u8), coverage: f32) {
    if x < 0 || y < 0 || x >= width {
        return;
    }
    let offset = (y as usize * width as usize + x as usize) * 4;
    if offset + 4 > pixels.len() {
        return;
    }
    let coverage = (coverage.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    if coverage == 0 {
        return;
    }
    let target = &mut pixels[offset..offset + 3];
    if coverage >= 255 {
        target[0] = color.0;
        target[1] = color.1;
        target[2] = color.2;
        return;
    }
    let inverse = 255 - coverage;
    for (channel, source) in target.iter_mut().zip([color.0, color.1, color.2]) {
        *channel =
            ((u32::from(source) * coverage + u32::from(*channel) * inverse + 127) / 255) as u8;
    }
}

fn clamped_bounds(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    width: i32,
    height: i32,
    clip: Option<RectI>,
) -> (i32, i32, i32, i32) {
    let mut bounds = (
        left.max(0),
        top.max(0),
        right.min(width),
        bottom.min(height),
    );
    if let Some(clip) = clip {
        bounds.0 = bounds.0.max(clip.left);
        bounds.1 = bounds.1.max(clip.top);
        bounds.2 = bounds.2.min(clip.right);
        bounds.3 = bounds.3.min(clip.bottom);
    }
    bounds
}

fn fill_span(pixels: &mut [u8], width: i32, left: i32, right: i32, y: i32, color: (u8, u8, u8)) {
    if right <= left || y < 0 {
        return;
    }
    let row_start = y as usize * width as usize;
    for x in left.max(0)..right {
        let offset = (row_start + x as usize) * 4;
        if offset + 4 > pixels.len() {
            break;
        }
        pixels[offset] = color.0;
        pixels[offset + 1] = color.1;
        pixels[offset + 2] = color.2;
    }
}

pub(crate) fn fill_rect(left: i32, top: i32, right: i32, bottom: i32, color: COLORREF) -> bool {
    if right <= left || bottom <= top {
        return is_active();
    }
    let rgb = color_components(color);
    with_target(|pixels, width, height, clip| {
        let (left, top, right, bottom) =
            clamped_bounds(left, top, right, bottom, width, height, clip);
        for y in top..bottom {
            fill_span(pixels, width, left, right, y, rgb);
        }
    })
    .is_some()
}

fn round_rect_sdf(
    px: f32,
    py: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> f32 {
    let half_w = (right - left) * 0.5;
    let half_h = (bottom - top) * 0.5;
    let cx = left + half_w;
    let cy = top + half_h;
    let radius = radius.clamp(0.0, half_w.min(half_h));
    let qx = (px - cx).abs() - (half_w - radius);
    let qy = (py - cy).abs() - (half_h - radius);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - radius
}

fn sdf_coverage(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

pub(crate) fn fill_round_rect(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: f32,
    color: COLORREF,
) -> bool {
    if right <= left || bottom <= top {
        return is_active();
    }
    let max_radius = ((right - left) as f32 * 0.5).min((bottom - top) as f32 * 0.5);
    let radius = radius.clamp(0.0, max_radius);
    if radius < 0.5 {
        return fill_rect(left, top, right, bottom, color);
    }
    let rgb = color_components(color);
    with_target(|pixels, width, height, clip| {
        let (clip_left, clip_top, clip_right, clip_bottom) =
            clamped_bounds(left, top, right, bottom, width, height, clip);
        let edge = radius.ceil() as i32 + 1;
        let middle_left = left + edge;
        let middle_right = right - edge;
        for y in clip_top..clip_bottom {
            let py = y as f32 + 0.5;
            let in_corner_rows = py < top as f32 + radius || py >= bottom as f32 - radius;
            if !in_corner_rows {
                fill_span(pixels, width, clip_left, clip_right, y, rgb);
                continue;
            }
            if middle_right > middle_left {
                fill_span(
                    pixels,
                    width,
                    clip_left.max(middle_left),
                    clip_right.min(middle_right),
                    y,
                    rgb,
                );
            }
            let left_end = clip_right.min(middle_left).max(clip_left);
            for x in clip_left..left_end {
                let px = x as f32 + 0.5;
                let coverage = sdf_coverage(round_rect_sdf(
                    px,
                    py,
                    left as f32,
                    top as f32,
                    right as f32,
                    bottom as f32,
                    radius,
                ));
                if coverage > 0.0 {
                    blend(pixels, width, x, y, rgb, coverage);
                }
            }
            let right_start = clip_left.max(middle_right).min(clip_right);
            for x in right_start..clip_right {
                let px = x as f32 + 0.5;
                let coverage = sdf_coverage(round_rect_sdf(
                    px,
                    py,
                    left as f32,
                    top as f32,
                    right as f32,
                    bottom as f32,
                    radius,
                ));
                if coverage > 0.0 {
                    blend(pixels, width, x, y, rgb, coverage);
                }
            }
        }
    })
    .is_some()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_round_rect(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: f32,
    width: i32,
    color: COLORREF,
) -> bool {
    if right <= left || bottom <= top || width <= 0 {
        return is_active();
    }
    let stroke_width = width as f32;
    let half = stroke_width * 0.5;
    let radius = radius.clamp(
        0.0,
        ((right - left) as f32 * 0.5).min((bottom - top) as f32 * 0.5),
    );
    let rgb = color_components(color);
    let outer_left = left as f32 - half;
    let outer_top = top as f32 - half;
    let outer_right = right as f32 + half;
    let outer_bottom = bottom as f32 + half;
    let outer_radius = radius + half;
    let inner_left = left as f32 + half;
    let inner_top = top as f32 + half;
    let inner_right = right as f32 - half;
    let inner_bottom = bottom as f32 - half;
    let inner_radius = (radius - half).max(0.0);
    let inner_valid = inner_right > inner_left && inner_bottom > inner_top;

    let outer_left_i = outer_left.floor() as i32 - 1;
    let outer_top_i = outer_top.floor() as i32 - 1;
    let outer_right_i = outer_right.ceil() as i32 + 1;
    let outer_bottom_i = outer_bottom.ceil() as i32 + 1;
    with_target(|pixels, target_width, target_height, clip| {
        let (clip_left, clip_top, clip_right, clip_bottom) = clamped_bounds(
            outer_left_i,
            outer_top_i,
            outer_right_i,
            outer_bottom_i,
            target_width,
            target_height,
            clip,
        );
        let band = (half + 1.5).ceil() as i32;
        let corner_depth = (radius + half + 1.5).ceil() as i32;
        for y in clip_top..clip_bottom {
            let clear_top = y - outer_top_i;
            let clear_bottom = outer_bottom_i - 1 - y;
            let corner_band = clear_top < corner_depth || clear_bottom < corner_depth;
            let full_band = clear_top < band || clear_bottom < band;
            let mut draw_range = |x0: i32, x1: i32| {
                let start = x0.max(clip_left);
                let end = x1.min(clip_right);
                let py = y as f32 + 0.5;
                for x in start..end {
                    let px = x as f32 + 0.5;
                    let outer = sdf_coverage(round_rect_sdf(
                        px,
                        py,
                        outer_left,
                        outer_top,
                        outer_right,
                        outer_bottom,
                        outer_radius,
                    ));
                    if outer <= 0.0 {
                        continue;
                    }
                    let inner = if inner_valid {
                        sdf_coverage(round_rect_sdf(
                            px,
                            py,
                            inner_left,
                            inner_top,
                            inner_right,
                            inner_bottom,
                            inner_radius,
                        ))
                    } else {
                        0.0
                    };
                    let coverage = (outer - inner).max(0.0);
                    if coverage > 0.0 {
                        blend(pixels, target_width, x, y, rgb, coverage);
                    }
                }
            };
            if full_band {
                draw_range(clip_left, clip_right);
            } else if corner_band {
                let left_end = outer_left_i + corner_depth;
                let right_start = outer_right_i - corner_depth;
                if right_start <= left_end {
                    draw_range(clip_left, clip_right);
                } else {
                    draw_range(outer_left_i, left_end);
                    draw_range(right_start, outer_right_i);
                }
            } else {
                let left_end = outer_left_i + band;
                let right_start = outer_right_i - band;
                if right_start <= left_end {
                    draw_range(clip_left, clip_right);
                } else {
                    draw_range(outer_left_i, left_end);
                    draw_range(right_start, outer_right_i);
                }
            }
        }
    })
    .is_some()
}

fn ellipse_distance(px: f32, py: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> f32 {
    if rx <= 0.0 || ry <= 0.0 {
        return f32::INFINITY;
    }
    let nx = (px - cx) / rx;
    let ny = (py - cy) / ry;
    let radius_sq = nx * nx + ny * ny;
    if radius_sq <= 1.0e-8 {
        return -rx.min(ry);
    }
    let gradient = ((nx / rx).powi(2) + (ny / ry).powi(2)).sqrt();
    (radius_sq - 1.0) / (2.0 * gradient.max(1.0e-6))
}

pub(crate) fn fill_ellipse(cx: f32, cy: f32, rx: f32, ry: f32, color: COLORREF) -> bool {
    if rx <= 0.0 || ry <= 0.0 {
        return is_active();
    }
    let rgb = color_components(color);
    with_target(|pixels, width, height, clip| {
        let (clip_left, clip_top, clip_right, clip_bottom) = clamped_bounds(
            (cx - rx).floor() as i32 - 1,
            (cy - ry).floor() as i32 - 1,
            (cx + rx).ceil() as i32 + 1,
            (cy + ry).ceil() as i32 + 1,
            width,
            height,
            clip,
        );
        for y in clip_top..clip_bottom {
            let py = y as f32 + 0.5;
            for x in clip_left..clip_right {
                let px = x as f32 + 0.5;
                let coverage = sdf_coverage(ellipse_distance(px, py, cx, cy, rx, ry));
                if coverage > 0.0 {
                    blend(pixels, width, x, y, rgb, coverage);
                }
            }
        }
    })
    .is_some()
}

pub(crate) fn stroke_ellipse(
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    width: i32,
    color: COLORREF,
) -> bool {
    if rx <= 0.0 || ry <= 0.0 || width <= 0 {
        return is_active();
    }
    let half = width as f32 * 0.5;
    let rgb = color_components(color);
    let inner_rx = rx - half;
    let inner_ry = ry - half;
    with_target(|pixels, target_width, target_height, clip| {
        let (clip_left, clip_top, clip_right, clip_bottom) = clamped_bounds(
            (cx - rx - half).floor() as i32 - 1,
            (cy - ry - half).floor() as i32 - 1,
            (cx + rx + half).ceil() as i32 + 1,
            (cy + ry + half).ceil() as i32 + 1,
            target_width,
            target_height,
            clip,
        );
        for y in clip_top..clip_bottom {
            let py = y as f32 + 0.5;
            for x in clip_left..clip_right {
                let px = x as f32 + 0.5;
                let outer = sdf_coverage(ellipse_distance(px, py, cx, cy, rx + half, ry + half));
                if outer <= 0.0 {
                    continue;
                }
                let inner = if inner_rx > 0.0 && inner_ry > 0.0 {
                    sdf_coverage(ellipse_distance(px, py, cx, cy, inner_rx, inner_ry))
                } else {
                    0.0
                };
                let coverage = (outer - inner).max(0.0);
                if coverage > 0.0 {
                    blend(pixels, target_width, x, y, rgb, coverage);
                }
            }
        }
    })
    .is_some()
}

fn segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq <= 1.0e-8 {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0)
    };
    let qx = ax + dx * t;
    let qy = ay + dy * t;
    ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
}

pub(crate) fn stroke_polyline(points: &[(i32, i32)], width: i32, color: COLORREF) -> bool {
    if points.len() < 2 || width <= 0 {
        return is_active();
    }
    let rgb = color_components(color);
    let half = width as f32 * 0.5;
    let min_x = points.iter().map(|p| p.0).min().unwrap_or(0);
    let max_x = points.iter().map(|p| p.0).max().unwrap_or(0);
    let min_y = points.iter().map(|p| p.1).min().unwrap_or(0);
    let max_y = points.iter().map(|p| p.1).max().unwrap_or(0);
    let pad = width + 2;
    with_target(|pixels, target_width, target_height, clip| {
        let (clip_left, clip_top, clip_right, clip_bottom) = clamped_bounds(
            min_x - pad,
            min_y - pad,
            max_x + pad + 1,
            max_y + pad + 1,
            target_width,
            target_height,
            clip,
        );
        for y in clip_top..clip_bottom {
            let py = y as f32 + 0.5;
            for x in clip_left..clip_right {
                let px = x as f32 + 0.5;
                let mut nearest = f32::INFINITY;
                for pair in points.windows(2) {
                    let distance = segment_distance(
                        px,
                        py,
                        pair[0].0 as f32,
                        pair[0].1 as f32,
                        pair[1].0 as f32,
                        pair[1].1 as f32,
                    );
                    if distance < nearest {
                        nearest = distance;
                    }
                }
                let coverage = (half + 0.5 - nearest).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    blend(pixels, target_width, x, y, rgb, coverage);
                }
            }
        }
    })
    .is_some()
}

fn point_in_polygon(px: f32, py: f32, points: &[(i32, i32)]) -> bool {
    let mut inside = false;
    let mut previous = points.len().saturating_sub(1);
    for (index, current) in points.iter().enumerate() {
        let (xi, yi) = (current.0 as f32, current.1 as f32);
        let (xj, yj) = (points[previous].0 as f32, points[previous].1 as f32);
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        previous = index;
    }
    inside
}

pub(crate) fn fill_polygon(points: &[(i32, i32)], color: COLORREF) -> bool {
    if points.len() < 3 {
        return is_active();
    }
    let rgb = color_components(color);
    let min_x = points.iter().map(|p| p.0).min().unwrap_or(0);
    let max_x = points.iter().map(|p| p.0).max().unwrap_or(0);
    let min_y = points.iter().map(|p| p.1).min().unwrap_or(0);
    let max_y = points.iter().map(|p| p.1).max().unwrap_or(0);
    with_target(|pixels, target_width, target_height, clip| {
        let (clip_left, clip_top, clip_right, clip_bottom) = clamped_bounds(
            min_x - 1,
            min_y - 1,
            max_x + 2,
            max_y + 2,
            target_width,
            target_height,
            clip,
        );
        const SUB: i32 = 4;
        for y in clip_top..clip_bottom {
            for x in clip_left..clip_right {
                let mut covered = 0u32;
                for sy in 0..SUB {
                    let py = y as f32 + (sy as f32 + 0.5) / SUB as f32;
                    for sx in 0..SUB {
                        let px = x as f32 + (sx as f32 + 0.5) / SUB as f32;
                        if point_in_polygon(px, py, points) {
                            covered += 1;
                        }
                    }
                }
                if covered > 0 {
                    blend(
                        pixels,
                        target_width,
                        x,
                        y,
                        rgb,
                        covered as f32 / (SUB * SUB) as f32,
                    );
                }
            }
        }
    })
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(pixels: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let offset = (y * width + x) * 4;
        [
            pixels[offset],
            pixels[offset + 1],
            pixels[offset + 2],
            pixels[offset + 3],
        ]
    }

    #[test]
    fn rounded_rect_antialiases_corners_and_fills_interior() {
        let width = 16usize;
        let mut pixels = vec![0u8; width * 16 * 4];
        let guard = RasterGuard::new(pixels.as_mut_ptr(), width as i32, 16);
        assert!(fill_round_rect(0, 0, 16, 16, 4.0, COLORREF(0x0000_00FF)));
        drop(guard);
        assert_eq!(pixel(&pixels, width, 8, 8)[2], 255);
        let corner = pixel(&pixels, width, 1, 1)[2];
        assert!(corner > 1 && corner < 255, "corner={corner}");
        assert_eq!(pixel(&pixels, width, 0, 0)[2], 0);
    }

    #[test]
    fn stroke_round_rect_leaves_interior_untouched() {
        let width = 16usize;
        let mut pixels = vec![0u8; width * 16 * 4];
        let guard = RasterGuard::new(pixels.as_mut_ptr(), width as i32, 16);
        assert!(stroke_round_rect(
            4,
            4,
            12,
            12,
            2.0,
            2,
            COLORREF(0x0000_00FF)
        ));
        drop(guard);
        assert_eq!(pixel(&pixels, width, 8, 8)[2], 0);
        let edge = pixel(&pixels, width, 8, 4)[2];
        assert!(edge > 0, "edge={edge}");
    }
}
