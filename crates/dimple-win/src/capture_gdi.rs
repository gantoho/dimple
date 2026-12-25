//! GDI screen capture.
//!
//! This is the v1 capture backend. It captures from the composited desktop,
//! excludes the mouse cursor, and returns an opaque BGRA8 bitmap. The backend
//! boundary is intentionally small so a future DXGI implementation can be
//! added without changing capture callers.

use std::mem::size_of;

use dimple_core::{Bitmap, RectI};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, DIB_RGB_COLORS, GetDIBits, SRCCOPY,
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

    let screen = ScreenDc::new()?;
    let memory = MemoryDc::new(screen.hdc)?;
    let gdi_bitmap = OwnedBitmap::new_compatible(screen.hdc, width, height)?;
    let selection = SelectedBitmapGuard::select(memory.hdc, gdi_bitmap.raw)?;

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

    // GetDIBits requires the bitmap not be selected into a device context.
    drop(selection);

    let width_u32 = u32::try_from(width).map_err(|_| WinError::invalid("capture width"))?;
    let height_u32 = u32::try_from(height).map_err(|_| WinError::invalid("capture height"))?;
    let mut image = Bitmap::new(width_u32, height_u32)?;

    let mut info = BITMAPINFO {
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

    // SAFETY: The memory DC is live, the bitmap is not selected, and the
    // buffer has exactly width * height * 4 writable bytes.
    let scanlines = unsafe {
        GetDIBits(
            memory.hdc,
            gdi_bitmap.raw,
            0,
            height_u32,
            Some(image.data_mut().as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if scanlines == 0 {
        return Err(WinError::last_os_error("GetDIBits"));
    }

    // GDI leaves the fourth byte undefined for 32bpp BI_RGB captures. Dimple
    // treats screenshots as opaque and premultiplied, so make alpha explicit.
    for pixel in image.data_mut().as_chunks_mut::<4>().0 {
        pixel[3] = 0xFF;
    }

    Ok(image)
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
        for monitor in monitors {
            let image = capture_monitor(&monitor).expect("capture monitor");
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
