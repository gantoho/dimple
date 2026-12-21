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
use crate::window::WindowHandle;

/// Maximum shadow alpha (0-255) right next to the pinned image.
const SHADOW_MAX_ALPHA: f32 = 0.38;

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
/// `(shadow_px, shadow_px)` surrounded by a soft black drop shadow.
///
/// The image pixels are copied unchanged; only the padding pixels of the
/// returned bitmap carry shadow alpha.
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
    let data = frame.data_mut();
    for y in 0..frame_h {
        for x in 0..frame_w {
            let target = y as usize * stride + x as usize * 4;
            let ix = x - padding;
            let iy = y - padding;
            if ix >= 0 && iy >= 0 && ix < image_w && iy < image_h {
                let source = iy as usize * scaled.stride() + ix as usize * 4;
                let pixel = &scaled.data()[source..source + 4];
                data[target..target + 4].copy_from_slice(pixel);
                continue;
            }
            let dx = if ix < 0 {
                -ix
            } else if ix >= image_w {
                ix - image_w + 1
            } else {
                0
            };
            let dy = if iy < 0 {
                -iy
            } else if iy >= image_h {
                iy - image_h + 1
            } else {
                0
            };
            let distance = ((dx * dx + dy * dy) as f32).sqrt();
            let falloff = (1.0 - distance / (padding as f32 + 1.0)).clamp(0.0, 1.0);
            let alpha = (SHADOW_MAX_ALPHA * falloff * falloff * 255.0 + 0.5) as u8;
            data[target] = 0;
            data[target + 1] = 0;
            data[target + 2] = 0;
            data[target + 3] = alpha;
        }
    }
    Ok((frame, padding))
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
    fn zero_padding_returns_copy() {
        let image = Bitmap::from_bgra8(1, 1, vec![1, 2, 3, 255]).expect("image");
        let (frame, padding) = render_pin_frame(&image, 0).expect("frame");
        assert_eq!(padding, 0);
        assert_eq!(frame, image);
    }
}
