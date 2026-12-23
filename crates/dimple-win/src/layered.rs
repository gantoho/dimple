//! Per-pixel-alpha layered window surfaces.

use std::mem::size_of;

use dimple_core::{Bitmap, PointI};
use windows::Win32::Foundation::{COLORREF, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateDIBSection, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};

use crate::error::{WinError, WinResultExt};
use crate::gdi::{MemoryDc, OwnedBitmap, ScreenDc, SelectedBitmapGuard};
use crate::window::WindowHandle;

/// Replaces a layered window's pixels with a premultiplied BGRA8 bitmap.
/// Presents `frame` on a layered, per-pixel-alpha window at `screen_position`.
///
/// `frame` must be the complete surface including padding for shadows. The
/// `constant_alpha` scales the whole surface's opacity (255 = fully opaque)
/// without touching pixel data, so pin transparency costs no re-rasterization.
/// The window must have been created with `WS_EX_LAYERED` (see
/// `WindowKind::Pin` and `WindowKind::HistoryPanel`). This function is meant
/// for the UI thread.
pub fn update_layered_window(
    window: WindowHandle,
    frame: &Bitmap,
    screen_position: PointI,
    constant_alpha: u8,
) -> Result<(), WinError> {
    let width =
        i32::try_from(frame.width()).map_err(|_| WinError::invalid("layered window width"))?;
    let height =
        i32::try_from(frame.height()).map_err(|_| WinError::invalid("layered window height"))?;
    if width <= 0 || height <= 0 {
        return Err(WinError::invalid("layered window dimensions"));
    }

    let screen = ScreenDc::new()?;
    let memory = MemoryDc::new(screen.hdc)?;

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    };

    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `info` is a valid BITMAPINFO; `bits` receives the DIB section's
    // writable pixel pointer.
    let raw_bitmap =
        unsafe { CreateDIBSection(Some(screen.hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .context("CreateDIBSection")?;

    if bits.is_null() {
        return Err(WinError::invalid("CreateDIBSection bits"));
    }

    let dib = OwnedBitmap::from_raw(raw_bitmap);
    let selection = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;

    let byte_count = frame.data().len();
    // SAFETY: The DIB has width * height * 4 bytes and `frame` has the same
    // tightly-packed BGRA8 layout. The buffers do not overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(frame.data().as_ptr(), bits.cast::<u8>(), byte_count);
    }

    let destination = POINT {
        x: screen_position.x,
        y: screen_position.y,
    };
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let source = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: constant_alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    // SAFETY: The memory DC contains the freshly written premultiplied DIB.
    // UpdateLayeredWindow copies the content and applies per-pixel alpha.
    unsafe {
        UpdateLayeredWindow(
            window.hwnd(),
            Some(screen.hdc),
            Some(&destination),
            Some(&size),
            Some(memory.hdc),
            Some(&source),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
    .context("UpdateLayeredWindow")?;

    drop(selection);
    Ok(())
}
