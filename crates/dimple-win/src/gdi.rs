//! RAII helpers for GDI objects used by capture and layered windows.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC,
    HGDIOBJ, ReleaseDC, SelectObject,
};

use crate::error::WinError;

pub(crate) struct ScreenDc {
    pub(crate) hdc: HDC,
}

impl ScreenDc {
    pub(crate) fn new() -> Result<Self, WinError> {
        // SAFETY: A null HWND asks for the desktop DC, which our Drop guard
        // releases exactly once.
        let hdc = unsafe { GetDC(None) };
        if hdc.0.is_null() {
            return Err(WinError::last_os_error("GetDC"));
        }
        Ok(Self { hdc })
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: The DC came from GetDC(None).
        unsafe {
            let _ = ReleaseDC(None, self.hdc);
        }
    }
}

pub(crate) struct WindowDc {
    window: HWND,
    pub(crate) hdc: HDC,
}

impl WindowDc {
    pub(crate) fn new(window: HWND) -> Result<Self, WinError> {
        // SAFETY: `window` is a live top-level window owned by this UI thread.
        let hdc = unsafe { GetDC(Some(window)) };
        if hdc.0.is_null() {
            return Err(WinError::last_os_error("GetDC(window)"));
        }
        Ok(Self { window, hdc })
    }
}

impl Drop for WindowDc {
    fn drop(&mut self) {
        // SAFETY: The DC came from GetDC(Some(self.window)).
        unsafe {
            let _ = ReleaseDC(Some(self.window), self.hdc);
        }
    }
}

pub(crate) struct MemoryDc {
    pub(crate) hdc: HDC,
}

impl MemoryDc {
    pub(crate) fn new(source: HDC) -> Result<Self, WinError> {
        // SAFETY: `source` is a live screen DC.
        let hdc = unsafe { CreateCompatibleDC(Some(source)) };
        if hdc.0.is_null() {
            return Err(WinError::last_os_error("CreateCompatibleDC"));
        }
        Ok(Self { hdc })
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: The DC was created by CreateCompatibleDC.
        unsafe {
            let _ = DeleteDC(self.hdc);
        }
    }
}

/// An owned GDI bitmap that is not selected into a DC when dropped.
pub(crate) struct OwnedBitmap {
    pub(crate) raw: HBITMAP,
}

impl OwnedBitmap {
    pub(crate) fn new_compatible(source: HDC, width: i32, height: i32) -> Result<Self, WinError> {
        // SAFETY: Width and height are validated by the caller.
        let raw = unsafe { CreateCompatibleBitmap(source, width, height) };
        if raw.0.is_null() {
            return Err(WinError::last_os_error("CreateCompatibleBitmap"));
        }
        Ok(Self { raw })
    }

    pub(crate) fn from_raw(raw: HBITMAP) -> Self {
        Self { raw }
    }
}

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        // SAFETY: This bitmap is owned here. A SelectedBitmapGuard must be
        // dropped before it so the bitmap is no longer selected when deleted.
        unsafe {
            let _ = DeleteObject(self.raw.into());
        }
    }
}

/// Keeps a bitmap selected into a memory DC and restores the previous object
/// on drop.
pub(crate) struct SelectedBitmapGuard {
    dc: HDC,
    previous: HGDIOBJ,
}

impl SelectedBitmapGuard {
    pub(crate) fn select(dc: HDC, bitmap: HBITMAP) -> Result<Self, WinError> {
        // SAFETY: Both the DC and bitmap are live and compatible.
        let previous = unsafe { SelectObject(dc, bitmap.into()) };
        if previous.0.is_null() || previous.0 == (-1isize as *mut core::ffi::c_void) {
            return Err(WinError::last_os_error("SelectObject"));
        }
        Ok(Self { dc, previous })
    }
}

impl Drop for SelectedBitmapGuard {
    fn drop(&mut self) {
        // SAFETY: Restores the object selected before our bitmap. The handle
        // stays valid until this guard is dropped.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
        }
    }
}
