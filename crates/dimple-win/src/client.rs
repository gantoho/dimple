//! Opaque client-area presentation for ordinary self-drawn windows.

use std::mem::size_of;

use dimple_core::Bitmap;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateDIBSection, DIB_RGB_COLORS, SRCCOPY,
};

use crate::error::{WinError, WinResultExt};
use crate::gdi::{MemoryDc, OwnedBitmap, SelectedBitmapGuard, WindowDc};
use crate::window::WindowHandle;

/// Copies a complete opaque BGRA8 client-area bitmap to a window DC.
///
/// The bitmap dimensions must match the window's client area. This is meant
/// for the UI thread, normally from the queued `Paint` event.
pub fn present_window_frame(window: WindowHandle, frame: &Bitmap) -> Result<(), WinError> {
    let width =
        i32::try_from(frame.width()).map_err(|_| WinError::invalid("client frame width"))?;
    let height =
        i32::try_from(frame.height()).map_err(|_| WinError::invalid("client frame height"))?;
    if width <= 0 || height <= 0 {
        return Err(WinError::invalid("client frame dimensions"));
    }

    let window_dc = WindowDc::new(window.hwnd())?;
    let memory = MemoryDc::new(window_dc.hdc)?;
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
    // SAFETY: `info` is valid and the returned DIB section owns at least
    // `width * height * 4` writable bytes for its lifetime.
    let raw_bitmap = unsafe {
        CreateDIBSection(
            Some(window_dc.hdc),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
    }
    .context("CreateDIBSection(client frame)")?;
    if bits.is_null() {
        return Err(WinError::invalid("client frame DIB bits"));
    }
    let dib = OwnedBitmap::from_raw(raw_bitmap);
    let selection = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;

    // SAFETY: The DIB and `frame` both hold `width * height * 4` tightly packed
    // BGRA8 bytes and do not overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(frame.data().as_ptr(), bits.cast::<u8>(), frame.data().len());
    }
    // SAFETY: Both DCs are live and contain compatible 32-bit surfaces.
    unsafe {
        BitBlt(
            window_dc.hdc,
            0,
            0,
            width,
            height,
            Some(memory.hdc),
            0,
            0,
            SRCCOPY,
        )
    }
    .context("BitBlt(client frame)")?;

    drop(selection);
    Ok(())
}
