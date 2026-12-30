//! Pin (sticker) window helpers: context menu and shadowed layered frames.

use dimple_core::Bitmap;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetForegroundWindow, HMENU, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, PostMessageW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_NULL,
};
use windows::core::w;

use crate::error::{WinError, WinResultExt};
use crate::theme;
use crate::window::WindowHandle;

/// Maximum soft drop-shadow alpha right next to the pinned image.
const SHADOW_MAX_ALPHA: f32 = 0.42;
/// Crisp dark edge outline drawn in the padding ring around the image so the
/// sticker keeps a clear boundary even on light or busy backgrounds.
const SHADOW_EDGE_ALPHA: f32 = 0.55;
/// Crisp light edge outline just outside the dark rim so the sticker boundary
/// stays visible on black or dark backgrounds (ADR-0060).
const SHADOW_LIGHT_EDGE_ALPHA: f32 = 0.55;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinMenuChoice {
    Edit,
    Copy,
    SaveAs,
    ResetZoom,
    Close,
}

const MENU_COPY: u32 = 201;
const MENU_SAVE_AS: u32 = 202;
const MENU_RESET_ZOOM: u32 = 203;
const MENU_CLOSE: u32 = 204;
const MENU_EDIT: u32 = 205;

/// Shows the pin context menu at the cursor and returns the chosen action.
pub fn show_pin_menu(
    owner: WindowHandle,
    allow_reset: bool,
    allow_edit: bool,
) -> Result<Option<PinMenuChoice>, WinError> {
    theme::prepare_menu_theme(owner);
    // SAFETY: CreatePopupMenu takes no arguments and returns an owned menu handle.
    let menu: HMENU = unsafe { CreatePopupMenu() }.context("CreatePopupMenu")?;
    let result = (|| -> Result<Option<PinMenuChoice>, WinError> {
        if allow_edit {
            // SAFETY: The label is a static UTF-16 literal and `menu` is valid.
            unsafe { AppendMenuW(menu, MF_STRING, MENU_EDIT as usize, w!("编辑")) }
                .context("AppendMenuW(edit)")?;
        }
        // SAFETY: The labels are static UTF-16 literals and `menu` is valid.
        unsafe { AppendMenuW(menu, MF_STRING, MENU_COPY as usize, w!("复制")) }
            .context("AppendMenuW(copy)")?;
        // SAFETY: Same contract as above.
        unsafe { AppendMenuW(menu, MF_STRING, MENU_SAVE_AS as usize, w!("另存为…")) }
            .context("AppendMenuW(save as)")?;
        let reset_flags = if allow_reset {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        // SAFETY: Same contract as above.
        unsafe {
            AppendMenuW(
                menu,
                reset_flags,
                MENU_RESET_ZOOM as usize,
                w!("重置为 100% 缩放"),
            )
        }
        .context("AppendMenuW(reset zoom)")?;
        // SAFETY: Separator ignores the label.
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, w!("")) }.context("AppendMenuW(separator)")?;
        // SAFETY: Same contract as above.
        unsafe { AppendMenuW(menu, MF_STRING, MENU_CLOSE as usize, w!("关闭")) }
            .context("AppendMenuW(close)")?;

        let mut point = POINT::default();
        // SAFETY: The out-pointer is valid; failure falls back to (0, 0).
        unsafe {
            let _ = GetCursorPos(&mut point);
        }
        // SAFETY: Reading the foreground window has no preconditions.
        let previous_foreground = unsafe { GetForegroundWindow() };
        let _ = owner.activate();
        // SAFETY: The menu, owner, and point are valid for the duration of the call.
        let selected = unsafe {
            TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD.0 | TPM_NONOTIFY.0 | TPM_RIGHTBUTTON.0,
                point.x,
                point.y,
                owner.hwnd(),
                None,
            )
        };
        // SAFETY: WM_NULL after the modal menu is the documented workaround.
        unsafe {
            let _ = PostMessageW(
                Some(owner.hwnd()),
                WM_NULL,
                Default::default(),
                Default::default(),
            );
        }
        if selected.0 == 0 {
            // SAFETY: Restore the previous foreground window only if it is alive.
            unsafe {
                if !previous_foreground.is_invalid()
                    && previous_foreground != owner.hwnd()
                    && windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(previous_foreground))
                        .as_bool()
                    && GetForegroundWindow() == owner.hwnd()
                {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(
                        previous_foreground,
                    );
                }
            }
        }
        Ok(match selected.0 as u32 {
            MENU_EDIT => Some(PinMenuChoice::Edit),
            MENU_COPY => Some(PinMenuChoice::Copy),
            MENU_SAVE_AS => Some(PinMenuChoice::SaveAs),
            MENU_RESET_ZOOM => Some(PinMenuChoice::ResetZoom),
            MENU_CLOSE => Some(PinMenuChoice::Close),
            _ => None,
        })
    })();
    // SAFETY: The menu is no longer displayed and owned by this call.
    unsafe {
        let _ = DestroyMenu(menu);
    }
    result
}

/// Renders a premultiplied BGRA frame containing the scaled image at
/// `(shadow_px, shadow_px)` surrounded by a soft black drop shadow shifted
/// slightly downward and a dual-contrast outline: a 1-pixel dark rim next to
/// the image plus a 1-pixel light rim just outside it (ADR-0052、ADR-0060).
///
/// The image pixels are copied unchanged; only the padding pixels of the
/// returned bitmap carry shadow alpha or outline colors.
pub fn render_pin_frame(scaled: &Bitmap, shadow_px: i32) -> Result<(Bitmap, i32), WinError> {
    if scaled.is_empty() {
        return Err(WinError::invalid("pin frame image"));
    }
    let padding = shadow_px.max(0);
    let padding_u32 = padding as u32;
    let width = scaled
        .width()
        .checked_add(padding_u32.saturating_mul(2))
        .ok_or_else(|| WinError::invalid("pin frame dimensions"))?;
    let height = scaled
        .height()
        .checked_add(padding_u32.saturating_mul(2))
        .ok_or_else(|| WinError::invalid("pin frame dimensions"))?;
    let mut frame =
        Bitmap::new(width, height).map_err(|_| WinError::invalid("pin frame dimensions"))?;
    let stride = frame.stride();

    if padding == 0 {
        frame.data_mut().copy_from_slice(scaled.data());
        return Ok((frame, padding));
    }

    let image_w = scaled.width() as i32;
    let image_h = scaled.height() as i32;
    let frame_w = width as i32;
    let frame_h = height as i32;
    let shadow_offset_y = (padding / 6).max(0);
    let shadow_radius = (padding - shadow_offset_y) as f32 + 1.0;
    let data = frame.data_mut();
    let row_bytes = image_w as usize * 4;
    let source_stride = scaled.stride();
    let source_data = scaled.data();
    // Copy the image rows with bulk memory moves instead of testing bounds for
    // every pixel; only the shadow/outline ring needs per-pixel work.
    for iy in 0..image_h {
        let dest_start = (iy as usize + padding as usize) * stride + padding as usize * 4;
        let source_start = iy as usize * source_stride;
        data[dest_start..dest_start + row_bytes]
            .copy_from_slice(&source_data[source_start..source_start + row_bytes]);
    }
    for y in 0..padding {
        for x in 0..frame_w {
            write_pin_shadow_pixel(
                data,
                stride,
                x,
                y,
                padding,
                image_w,
                image_h,
                shadow_offset_y,
                shadow_radius,
            );
        }
    }
    for y in (padding + image_h)..frame_h {
        for x in 0..frame_w {
            write_pin_shadow_pixel(
                data,
                stride,
                x,
                y,
                padding,
                image_w,
                image_h,
                shadow_offset_y,
                shadow_radius,
            );
        }
    }
    for y in padding..(padding + image_h) {
        for x in 0..padding {
            write_pin_shadow_pixel(
                data,
                stride,
                x,
                y,
                padding,
                image_w,
                image_h,
                shadow_offset_y,
                shadow_radius,
            );
        }
        for x in (padding + image_w)..frame_w {
            write_pin_shadow_pixel(
                data,
                stride,
                x,
                y,
                padding,
                image_w,
                image_h,
                shadow_offset_y,
                shadow_radius,
            );
        }
    }
    Ok((frame, padding))
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_pin_shadow_pixel(
    data: &mut [u8],
    stride: usize,
    x: i32,
    y: i32,
    padding: i32,
    image_w: i32,
    image_h: i32,
    shadow_offset_y: i32,
    shadow_radius: f32,
) {
    let target = y as usize * stride + x as usize * 4;
    let ix = x - padding;
    let iy = y - padding;
    // Distance to the original image edge controls the crisp 1px rim; the soft
    // shadow falls off from the downward-shifted silhouette.
    let edge_dx = if ix < 0 {
        -ix
    } else if ix >= image_w {
        ix - image_w + 1
    } else {
        0
    };
    let edge_dy = if iy < 0 {
        -iy
    } else if iy >= image_h {
        iy - image_h + 1
    } else {
        0
    };
    let shadow_y = iy - shadow_offset_y;
    let dx = if ix < 0 {
        -ix
    } else if ix >= image_w {
        ix - image_w + 1
    } else {
        0
    };
    let dy = if shadow_y < 0 {
        -shadow_y
    } else if shadow_y >= image_h {
        shadow_y - image_h + 1
    } else {
        0
    };
    let distance = ((dx * dx + dy * dy) as f32).sqrt();
    let falloff = (1.0 - distance / shadow_radius).clamp(0.0, 1.0);
    let shadow_alpha = SHADOW_MAX_ALPHA * falloff * falloff * 255.0;
    let edge_distance = edge_dx.max(edge_dy);
    if edge_distance == 1 {
        let alpha = shadow_alpha.max(SHADOW_EDGE_ALPHA * 255.0);
        let alpha = (alpha + 0.5).clamp(0.0, 255.0) as u8;
        data[target..target + 4].copy_from_slice(&[0, 0, 0, alpha]);
    } else if edge_distance == 2 {
        // Premultiplied white keyline outside the dark rim: on dark
        // backgrounds where the black edge and shadow disappear this light
        // outline keeps the pin boundary visible (ADR-0060).
        let alpha = (SHADOW_LIGHT_EDGE_ALPHA * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        data[target..target + 4].copy_from_slice(&[alpha, alpha, alpha, alpha]);
    } else {
        let alpha = (shadow_alpha + 0.5).clamp(0.0, 255.0) as u8;
        data[target..target + 4].copy_from_slice(&[0, 0, 0, alpha]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_frame_preserves_image_pixels_and_adds_shadow() {
        let image = Bitmap::from_bgra8(
            2,
            2,
            vec![20, 40, 60, 255, 10, 30, 50, 255, 0, 0, 0, 0, 1, 2, 3, 4],
        )
        .expect("image");
        let (frame, padding) = render_pin_frame(&image, 6).expect("frame");
        assert_eq!(padding, 6);
        assert_eq!((frame.width(), frame.height()), (14, 14));
        let inner = frame
            .crop(dimple_core::RectI::new(6, 6, 8, 8))
            .expect("inner crop");
        assert_eq!(inner.data(), image.data());
        let corner = &frame.data()[0..4];
        assert_eq!(corner[3], 0);
        let adjacent = 7 * frame.stride() + 5 * 4;
        assert!(frame.data()[adjacent + 3] > 0);
    }

    #[test]
    fn pin_frame_edge_outline_and_drop_shadow_stay_subtle_on_all_sides() {
        let image = Bitmap::from_bgra8(4, 4, vec![255; 4 * 4 * 4]).expect("image");
        let (frame, padding) = render_pin_frame(&image, 12).expect("frame");
        assert_eq!(padding, 12);
        let alpha_at =
            |x: i32, y: i32| frame.data()[(y as usize * frame.stride() + x as usize * 4) + 3];
        // 1px crisp dark rim directly outside every side of the image.
        assert_eq!(alpha_at(11, 12), 140);
        assert_eq!(alpha_at(16, 11), 140);
        assert_eq!(alpha_at(16, 16), 140);
        let pixel_at = |x: i32, y: i32| {
            let start = y as usize * frame.stride() + x as usize * 4;
            [
                frame.data()[start],
                frame.data()[start + 1],
                frame.data()[start + 2],
                frame.data()[start + 3],
            ]
        };
        assert_eq!(pixel_at(11, 12), [0, 0, 0, 140]);
        // 1px premultiplied white rim right outside the dark rim.
        assert_eq!(pixel_at(10, 12), [140, 140, 140, 140]);
        assert_eq!(pixel_at(17, 16), [140, 140, 140, 140]);
        assert_eq!(pixel_at(16, 10), [140, 140, 140, 140]);
        assert_eq!(pixel_at(16, 17), [140, 140, 140, 140]);
        assert_eq!(pixel_at(10, 10), [140, 140, 140, 140]);
        // Shadow falls downward: below the image is stronger than above it.
        assert!(alpha_at(16, 16 + 4) > alpha_at(16, 12 - 4));
        // Outer frame corners remain fully transparent.
        assert_eq!(alpha_at(0, 0), 0);
        assert_eq!(alpha_at(27, 27), 0);
        // Image pixels are untouched.
        let inner = frame
            .crop(dimple_core::RectI::new(12, 12, 16, 16))
            .expect("inner crop");
        assert_eq!(inner.data(), image.data());
    }

    #[test]
    fn pin_frame_light_rim_survives_black_background() {
        let image = Bitmap::from_bgra8(4, 4, vec![0; 4 * 4 * 4]).expect("image");
        let (frame, padding) = render_pin_frame(&image, 12).expect("frame");
        assert_eq!(padding, 12);
        let pixel_at = |x: i32, y: i32| {
            let start = y as usize * frame.stride() + x as usize * 4;
            [
                frame.data()[start],
                frame.data()[start + 1],
                frame.data()[start + 2],
                frame.data()[start + 3],
            ]
        };
        // The dark rim blends into black, but the adjacent light rim remains
        // a visible premultiplied white outline on every side.
        assert_eq!(pixel_at(11, 12), [0, 0, 0, 140]);
        for (x, y) in [(10, 12), (17, 12), (16, 10), (16, 17)] {
            assert_eq!(pixel_at(x, y), [140, 140, 140, 140]);
        }
    }

    #[test]
    fn pin_frame_padding_of_two_still_carries_dual_rims() {
        let image = Bitmap::from_bgra8(1, 1, vec![0, 0, 0, 255]).expect("image");
        let (frame, padding) = render_pin_frame(&image, 2).expect("frame");
        assert_eq!(padding, 2);
        assert_eq!((frame.width(), frame.height()), (5, 5));
        let pixel_at = |x: i32, y: i32| {
            let start = y as usize * frame.stride() + x as usize * 4;
            [
                frame.data()[start],
                frame.data()[start + 1],
                frame.data()[start + 2],
                frame.data()[start + 3],
            ]
        };
        assert_eq!(pixel_at(1, 2), [0, 0, 0, 140]);
        assert_eq!(pixel_at(0, 2), [140, 140, 140, 140]);
        assert_eq!(pixel_at(4, 2), [140, 140, 140, 140]);
    }

    #[test]
    fn zero_padding_returns_copy() {
        let image = Bitmap::from_bgra8(1, 1, vec![1, 2, 3, 255]).expect("image");
        let (frame, padding) = render_pin_frame(&image, 0).expect("frame");
        assert_eq!(padding, 0);
        assert_eq!(frame, image);
    }
}
