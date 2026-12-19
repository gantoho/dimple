//! Clipboard image publication and DIBV5 conversion.
//!
//! Only the UI thread should call [`publish_image`]. Preparing the DIB and PNG
//! byte buffers is pure CPU work and can happen on a worker thread.

use std::mem::size_of;
use std::slice;
use std::thread;
use std::time::Duration;

use dimple_core::Bitmap;
use windows::Win32::Foundation::{E_FAIL, GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::Graphics::Gdi::{BI_BITFIELDS, BITMAPV5HEADER};
use windows::Win32::System::DataExchange::{
    EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::core::{Error, PCWSTR};

use crate::error::{WinError, WinResultExt};
use crate::window::WindowHandle;

/// Clipboard format value for `CF_DIB` (wingdi.h).
const CF_DIB: u32 = 8;
/// Clipboard format value for `CF_DIBV5` (wingdi.h).
const CF_DIBV5: u32 = 17;
const CLIPBOARD_OPEN_ATTEMPTS: usize = 5;

/// Image bytes obtained from the clipboard on the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardImageData {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

/// Reads image data from the clipboard without decoding it.
///
/// Only the UI thread should call this. `Ok(None)` means the clipboard has no
/// supported image representation; `Err` reports a failure to access it.
pub fn read_image(window: WindowHandle) -> Result<Option<ClipboardImageData>, WinError> {
    let mut opened = false;
    for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
        // SAFETY: The owner window belongs to the UI thread. The clipboard lock
        // is released by ClipboardGuard.
        match unsafe { OpenClipboard(Some(window.hwnd())) } {
            Ok(()) => {
                opened = true;
                break;
            }
            Err(source) if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS => {
                let _ = source;
                thread::sleep(Duration::from_millis(10));
            }
            Err(source) => return Err(WinError::api("OpenClipboard", source)),
        }
    }
    if !opened {
        return Err(WinError::invalid("OpenClipboard retry"));
    }
    let _guard = ClipboardGuard;

    if let Ok(format) = register_png_format() {
        if let Some(bytes) = read_format_bytes(format)? {
            return Ok(Some(ClipboardImageData::Png(bytes)));
        }
    }
    if let Some(bytes) = read_format_bytes(CF_DIBV5)? {
        return Ok(Some(ClipboardImageData::Dib(bytes)));
    }
    if let Some(bytes) = read_format_bytes(CF_DIB)? {
        return Ok(Some(ClipboardImageData::Dib(bytes)));
    }
    Ok(None)
}

fn read_format_bytes(format: u32) -> Result<Option<Vec<u8>>, WinError> {
    // SAFETY: The caller owns the open clipboard on this thread and the format
    // value is either a standard CF_ value or one returned by registration.
    let handle = match unsafe { GetClipboardData(format) } {
        Ok(handle) => handle,
        Err(_) => return Ok(None),
    };
    let global = HGLOBAL(handle.0);
    // SAFETY: The clipboard owns the handle and keeps the block alive until
    // the clipboard is closed or emptied.
    let size = unsafe { GlobalSize(global) };
    if size == 0 {
        return Ok(None);
    }
    // SAFETY: The block is a live clipboard allocation; GlobalLock returns a
    // pointer valid until the matching unlock below.
    let pointer = unsafe { GlobalLock(global) };
    if pointer.is_null() {
        return Err(WinError::last_os_error("GlobalLock(clipboard)"));
    }
    // SAFETY: `pointer` is valid for `size` bytes from GlobalSize and the
    // source does not overlap the new Vec allocation.
    let bytes = unsafe {
        let slice = slice::from_raw_parts(pointer.cast::<u8>(), size);
        let copy = slice.to_vec();
        let _ = GlobalUnlock(global);
        copy
    };
    Ok(Some(bytes))
}

/// Returns the system clipboard sequence number used to detect concurrent
/// modification by another application.
pub fn sequence_number() -> u32 {
    // SAFETY: This query has no preconditions.
    unsafe { GetClipboardSequenceNumber() }
}

/// Converts the canonical BGRA8 image into a CF_DIBV5 payload.
pub fn dibv5_bytes(image: &Bitmap) -> Result<Vec<u8>, WinError> {
    let width = i32::try_from(image.width()).map_err(|_| WinError::invalid("DIBV5 width"))?;
    let height = i32::try_from(image.height()).map_err(|_| WinError::invalid("DIBV5 height"))?;
    let pixel_bytes = image.data().len();
    let pixel_bytes_u32 =
        u32::try_from(pixel_bytes).map_err(|_| WinError::invalid("DIBV5 pixel data"))?;

    let header = BITMAPV5HEADER {
        bV5Size: u32::try_from(size_of::<BITMAPV5HEADER>())
            .map_err(|_| WinError::invalid("DIBV5 header"))?,
        bV5Width: width,
        bV5Height: height,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: pixel_bytes_u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: 0x7352_4742, // LCS_sRGB
        bV5Intent: 4,           // LCS_GM_IMAGES
        ..BITMAPV5HEADER::default()
    };

    let mut bytes = Vec::with_capacity(size_of::<BITMAPV5HEADER>() + pixel_bytes);
    // SAFETY: The header is plain data and fully initialized for the header
    // size; the byte slice borrows it only for the copy below.
    let header_bytes = unsafe {
        slice::from_raw_parts(
            (&header as *const BITMAPV5HEADER).cast::<u8>(),
            size_of::<BITMAPV5HEADER>(),
        )
    };
    bytes.extend_from_slice(header_bytes);

    // DIB rows are bottom-up by default. The canonical image is top-down and
    // premultiplied; DIBV5 expects straight alpha for color pixels.
    for y in (0..image.height()).rev() {
        let row_start = y as usize * image.stride();
        for pixel in image.data()[row_start..row_start + image.stride()].chunks_exact(4) {
            let alpha = pixel[3] as u32;
            let (blue, green, red) = if alpha == 255 {
                (pixel[0], pixel[1], pixel[2])
            } else if alpha == 0 {
                (0, 0, 0)
            } else {
                let unpremultiply = |channel: u8| -> u8 {
                    ((channel as u32 * 255 + alpha / 2) / alpha).min(255) as u8
                };
                (
                    unpremultiply(pixel[0]),
                    unpremultiply(pixel[1]),
                    unpremultiply(pixel[2]),
                )
            };
            bytes.extend_from_slice(&[blue, green, red, pixel[3]]);
        }
    }

    Ok(bytes)
}

/// Publishes the DIBV5 and PNG representations in one clipboard transaction.
///
/// The caller must verify that [`sequence_number`] has not changed since the
/// image was prepared immediately before calling this function. The clipboard
/// is opened with a short retry for transient ownership by another process.
pub fn publish_image(window: WindowHandle, dib: &[u8], png: &[u8]) -> Result<(), WinError> {
    if dib.is_empty() || png.is_empty() {
        return Err(WinError::invalid("publish clipboard image"));
    }

    let mut dib_buffer = GlobalBuffer::new(dib)?;
    let mut png_buffer = GlobalBuffer::new(png)?;

    let mut opened = false;
    for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
        // SAFETY: The owner window belongs to the UI thread. The clipboard
        // lock is released by ClipboardGuard or the explicit close below.
        match unsafe { OpenClipboard(Some(window.hwnd())) } {
            Ok(()) => {
                opened = true;
                break;
            }
            Err(source) if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS => {
                let _ = source;
                thread::sleep(Duration::from_millis(10));
            }
            Err(source) => return Err(WinError::api("OpenClipboard", source)),
        }
    }
    if !opened {
        return Err(WinError::invalid("OpenClipboard retry"));
    }
    let guard = ClipboardGuard;

    // SAFETY: This thread owns the clipboard here, and the window owner was
    // supplied to OpenClipboard. EmptyClipboard releases the previous owner.
    unsafe { EmptyClipboard() }.context("EmptyClipboard")?;

    let png_format = register_png_format()?;

    // SAFETY: Both blocks are moveable global memory. SetClipboardData takes
    // ownership only on success, which is reflected immediately in the
    // `transferred` flags.
    unsafe { SetClipboardData(CF_DIBV5, Some(HANDLE(dib_buffer.handle.0))) }
        .context("SetClipboardData(CF_DIBV5)")?;
    dib_buffer.transferred = true;

    // SAFETY: Same ownership contract as above, using the registered "PNG"
    // format for the second representation.
    if let Err(error) = unsafe { SetClipboardData(png_format, Some(HANDLE(png_buffer.handle.0))) } {
        // Do not leave a half-published image for paste targets. The first
        // block is already clipboard-owned, so EmptyClipboard releases it.
        // SAFETY: This thread still owns the clipboard.
        unsafe {
            let _ = EmptyClipboard();
        }
        return Err(WinError::api("SetClipboardData(PNG)", error));
    }
    png_buffer.transferred = true;

    drop(guard);
    Ok(())
}

fn register_png_format() -> Result<u32, WinError> {
    let name: Vec<u16> = "PNG".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: The format name is NUL-terminated and alive for the call.
    let format = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
    if format == 0 {
        return Err(WinError::api(
            "RegisterClipboardFormatW(PNG)",
            Error::new(E_FAIL, "could not register the PNG clipboard format"),
        ));
    }
    Ok(format)
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: The guard is only constructed after OpenClipboard succeeds on
        // this thread. CloseClipboard is idempotent per owner in normal use.
        unsafe {
            let _ = windows::Win32::System::DataExchange::CloseClipboard();
        }
    }
}

struct GlobalBuffer {
    handle: HGLOBAL,
    transferred: bool,
}

impl GlobalBuffer {
    fn new(bytes: &[u8]) -> Result<Self, WinError> {
        // SAFETY: A moveable global block of the exact size is requested.
        let handle =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.context("GlobalAlloc(clipboard)")?;
        // SAFETY: The handle is a live global allocation and is unlocked before
        // returning. Copying uses a non-overlapping source and destination.
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            // SAFETY: The allocation has not been transferred; free it now.
            unsafe {
                let _ = GlobalFree(Some(handle));
            }
            return Err(WinError::last_os_error("GlobalLock(clipboard)"));
        }
        // SAFETY: The destination is at least `bytes.len()` bytes as allocated
        // above, and the source is a valid Rust slice.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(handle);
        }
        Ok(Self {
            handle,
            transferred: false,
        })
    }
}

impl Drop for GlobalBuffer {
    fn drop(&mut self) {
        if !self.transferred {
            // SAFETY: The block is still owned by this process and was not
            // handed to the clipboard.
            unsafe {
                let _ = GlobalFree(Some(self.handle));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dibv5_has_a_v5_header_with_bottom_up_size() {
        let image = Bitmap::from_bgra8(
            2,
            1,
            vec![
                10, 20, 30, 255, // top row: two opaque pixels
                40, 50, 60, 255,
            ],
        )
        .expect("image");
        let dib = dibv5_bytes(&image).expect("DIBV5 bytes");
        assert_eq!(
            u32::from_le_bytes(dib[0..4].try_into().expect("header size")),
            size_of::<BITMAPV5HEADER>() as u32
        );
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().expect("width")), 2);
        assert_eq!(
            i32::from_le_bytes(dib[8..12].try_into().expect("height")),
            1
        );
        assert_eq!(dib.len(), size_of::<BITMAPV5HEADER>() + 2 * 4);
    }

    #[test]
    fn clipboard_image_data_variants_are_distinct() {
        assert_ne!(
            ClipboardImageData::Png(vec![1]),
            ClipboardImageData::Dib(vec![1])
        );
    }

    #[test]
    fn sequence_number_is_readable() {
        let _ = sequence_number();
    }
}
