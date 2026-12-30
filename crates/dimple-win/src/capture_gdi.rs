//! GDI screen capture.
//!
//! This is the v1 capture backend. It captures from the composited desktop,
//! excludes the mouse cursor, and returns an opaque BGRA8 bitmap. The backend
//! boundary is intentionally small so a future DXGI implementation can be
//! added without changing capture callers.

use std::ffi::c_void;
use std::mem::size_of;

use dimple_core::{Bitmap, RectI};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateDIBSection, DIB_RGB_COLORS,
    GdiFlush, SRCCOPY,
};

use crate::error::{WinError, WinResultExt};
use crate::gdi::{MemoryDc, OwnedBitmap, ScreenDc, SelectedBitmapGuard};
use crate::monitor::MonitorInfo;

/// Captures a rectangle of the current desktop in physical pixels.
///
/// The rectangle must have positive width and height. The source coordinates
/// may be negative on a multi-monitor desktop. This function can run on a
/// worker thread; it does not touch UI state or GPU resources.
pub fn capture_rect(rect: RectI) -> Result<Bitmap, WinError> {
    let width = rect.width();
    let height = rect.height();
    if width <= 0 || height <= 0 {
        return Err(WinError::invalid("capture rectangle"));
    }
    let width_u32 = u32::try_from(width).map_err(|_| WinError::invalid("capture width"))?;
    let height_u32 = u32::try_from(height).map_err(|_| WinError::invalid("capture height"))?;
    let byte_len = (width_u32 as usize)
        .checked_mul(height_u32 as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| WinError::invalid("capture bitmap size"))?;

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
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: `info` is a valid BITMAPINFO; `bits` receives the DIB section's
    // writable pixel pointer.
    let raw =
        unsafe { CreateDIBSection(Some(screen.hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .context("CreateDIBSection(capture)")?;
    let dib = OwnedBitmap::from_raw(raw);
    if bits.is_null() {
        return Err(WinError::invalid("capture DIB bits"));
    }
    let selection = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;

    // CAPTUREBLT includes layered windows in the composed screen image; it is
    // what makes visible pinned images appear in subsequent captures.
    // SAFETY: Both DCs are live; the destination bitmap has width x height
    // pixels selected. The source rectangle is in desktop coordinates.
    unsafe {
        BitBlt(
            memory.hdc,
            0,
            0,
            width,
            height,
            Some(screen.hdc),
            rect.left,
            rect.top,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .context("BitBlt")?;

    // Flush batched GDI drawing before reading the DIB pixel pointer directly.
    // SAFETY: GdiFlush has no pointer preconditions.
    unsafe {
        let _ = GdiFlush();
    }
    // SAFETY: The selected DIB owns exactly width * height * 4 bytes and stays
    // alive until after the copy below.
    let mut data = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), byte_len) }.to_vec();
    drop(selection);

    // GDI leaves the fourth byte undefined for 32bpp BI_RGB captures. Dimple
    // treats screenshots as opaque and premultiplied, so make alpha explicit.
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel[3] = 0xFF;
    }

    Bitmap::from_bgra8(width_u32, height_u32, data).map_err(WinError::from)
}

/// Captures the full physical area of one monitor.
pub fn capture_monitor(monitor: &MonitorInfo) -> Result<Bitmap, WinError> {
    capture_rect(monitor.bounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::enumerate_monitors;

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn captures_each_monitor_with_matching_dimensions() {
        let monitors = enumerate_monitors().expect("monitor enumeration");
        for monitor in &monitors {
            let image = capture_monitor(monitor).expect("capture monitor");
            assert_eq!(image.width() as i32, monitor.bounds.width());
            assert_eq!(image.height() as i32, monitor.bounds.height());
            assert_eq!(image.stride(), monitor.bounds.width() as usize * 4);
            assert!(
                image
                    .data()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| pixel[3] == 0xFF)
            );
        }
    }
}
