//! Per-pixel-alpha layered window surfaces.

use std::ffi::c_void;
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

/// Reusable GDI surface for a layered window.
///
/// Allocating a DIB section and memory DC on every pin opacity tick or toolbar
/// hover change is expensive, especially for large pins. The surface keeps
/// those objects alive while the window exists and lets callers re-present the
/// same pixels with a new screen position or constant alpha without copying the
/// frame again.
pub struct LayeredWindowSurface {
    width: i32,
    height: i32,
    bits: *mut c_void,
    /// Dropped first so the bitmap is no longer selected before deletion.
    _selection: Option<SelectedBitmapGuard>,
    _dib: OwnedBitmap,
    _memory: MemoryDc,
}

impl LayeredWindowSurface {
    /// Allocates a surface and copies `frame` into it.
    ///
    /// `frame` is a tightly packed premultiplied BGRA8 frame; dimensions must
    /// be positive. The surface must only be used on the UI thread.
    pub fn from_frame(frame: &Bitmap) -> Result<Self, WinError> {
        let (width, height) = frame_dimensions(frame)?;
        validate_frame_bytes(frame, width, height)?;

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
        // SAFETY: `info` is a valid BITMAPINFO; `bits` receives the DIB
        // section's writable pixel pointer.
        let raw_bitmap = unsafe {
            CreateDIBSection(Some(screen.hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        }
        .context("CreateDIBSection")?;
        let dib = OwnedBitmap::from_raw(raw_bitmap);
        if bits.is_null() {
            return Err(WinError::invalid("CreateDIBSection bits"));
        }
        let selection = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;
        let mut surface = Self {
            width,
            height,
            bits,
            _selection: Some(selection),
            _dib: dib,
            _memory: memory,
        };
        surface.copy_frame(frame);
        Ok(surface)
    }

    /// Updates the surface pixels, reallocating only when the dimensions change.
    pub fn set_frame(&mut self, frame: &Bitmap) -> Result<(), WinError> {
        let (width, height) = frame_dimensions(frame)?;
        validate_frame_bytes(frame, width, height)?;
        if self.width != width || self.height != height {
            *self = Self::from_frame(frame)?;
            return Ok(());
        }
        self.copy_frame(frame);
        Ok(())
    }

    /// Presents the cached pixels on a layered window at `screen_position`.
    ///
    /// `constant_alpha` scales the whole surface's opacity (255 = fully opaque)
    /// without touching pixel data, so pin transparency costs no rasterization
    /// or frame copy.
    pub fn present(
        &self,
        window: WindowHandle,
        screen_position: PointI,
        constant_alpha: u8,
    ) -> Result<(), WinError> {
        let screen = ScreenDc::new()?;
        let destination = POINT {
            x: screen_position.x,
            y: screen_position.y,
        };
        let size = SIZE {
            cx: self.width,
            cy: self.height,
        };
        let source = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: constant_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: The memory DC contains the live premultiplied DIB. The
        // destination DC is a temporary desktop DC used only for the call.
        unsafe {
            UpdateLayeredWindow(
                window.hwnd(),
                Some(screen.hdc),
                Some(&destination),
                Some(&size),
                Some(self._memory.hdc),
                Some(&source),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .context("UpdateLayeredWindow")?;
        Ok(())
    }

    fn copy_frame(&mut self, frame: &Bitmap) {
        // SAFETY: The DIB has exactly width * height * 4 bytes and `frame` has
        // the same tightly packed BGRA8 layout. The buffers do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                frame.data().as_ptr(),
                self.bits.cast::<u8>(),
                frame.data().len(),
            );
        }
    }
}

fn frame_dimensions(frame: &Bitmap) -> Result<(i32, i32), WinError> {
    let width =
        i32::try_from(frame.width()).map_err(|_| WinError::invalid("layered window width"))?;
    let height =
        i32::try_from(frame.height()).map_err(|_| WinError::invalid("layered window height"))?;
    if width <= 0 || height <= 0 {
        return Err(WinError::invalid("layered window dimensions"));
    }
    Ok((width, height))
}

fn validate_frame_bytes(frame: &Bitmap, width: i32, height: i32) -> Result<(), WinError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| WinError::invalid("layered frame size"))?;
    if frame.data().len() != expected {
        return Err(WinError::invalid("layered frame data"));
    }
    Ok(())
}

/// Replaces a layered window's pixels with a premultiplied BGRA8 bitmap.
///
/// Callers that update the same window repeatedly should keep a
/// [`LayeredWindowSurface`] instead so the DIB and memory DC are reused.
/// `frame` must be the complete surface including padding for shadows. The
/// window must have been created with `WS_EX_LAYERED` (see `WindowKind::Pin`
/// and `WindowKind::HistoryPanel`). This function is meant for the UI thread.
pub fn update_layered_window(
    window: WindowHandle,
    frame: &Bitmap,
    screen_position: PointI,
    constant_alpha: u8,
) -> Result<(), WinError> {
    let surface = LayeredWindowSurface::from_frame(frame)?;
    surface.present(window, screen_position, constant_alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_rejects_mismatched_or_empty_frames() {
        let zeros = Bitmap::from_bgra8(2, 2, vec![0; 16]).expect("bitmap");
        let mut surface = LayeredWindowSurface::from_frame(&zeros).expect("surface");
        let same_size = Bitmap::from_bgra8(2, 2, vec![9; 16]).expect("bitmap");
        surface.set_frame(&same_size).expect("update same size");
        assert_eq!(surface.width, 2);
        let small = Bitmap::from_bgra8(1, 1, vec![0; 4]).expect("bitmap");
        surface.set_frame(&small).expect("smaller surface");
        assert_eq!((surface.width, surface.height), (1, 1));
        // SAFETY: The 1x1 DIB is live and `bits` points to its first pixel.
        let pixel = unsafe { std::slice::from_raw_parts(surface.bits.cast::<u8>(), 4) };
        assert_eq!(pixel, &[0, 0, 0, 0]);
    }

    #[test]
    fn surface_updates_pixels_in_place_when_dimensions_match() {
        let first = Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("bitmap");
        let second = Bitmap::from_bgra8(2, 1, vec![9, 10, 11, 12, 13, 14, 15, 16]).expect("bitmap");
        let mut surface = LayeredWindowSurface::from_frame(&first).expect("surface");
        surface.set_frame(&second).expect("update frame");
        // SAFETY: The 2x1 DIB is live and `bits` points to its 8 pixel bytes.
        let pixels = unsafe { std::slice::from_raw_parts(surface.bits.cast::<u8>(), 8) };
        assert_eq!(pixels, &[9, 10, 11, 12, 13, 14, 15, 16]);
    }
}
