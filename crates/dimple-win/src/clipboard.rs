//! Clipboard image publication and DIBV5 conversion.
//!
//! Only the UI thread should call [`publish_image`]. Preparing the DIB and PNG
//! byte buffers is pure CPU work and can happen on a worker thread.

use std::mem::size_of;
use std::slice;
use std::thread;
use std::time::Duration;

use dimple_core::{Bitmap, MAX_RICH_HTML_BYTES, RichTextDoc};
use thiserror::Error;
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
/// Clipboard format value for `CF_UNICODETEXT` (wingdi.h).
const CF_UNICODETEXT: u32 = 13;
const CLIPBOARD_OPEN_ATTEMPTS: usize = 5;
/// Upper bound for one clipboard representation copied into UI-thread memory.
/// The copy happens before worker decoding, so leaving this unbounded lets a
/// very large clipboard payload bypass every downstream image-size check.
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 256 * 1024 * 1024;

/// Image bytes obtained from the clipboard on the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardImageData {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

/// Plain text plus the optional raw `HTML Format` payload offered alongside it
/// (rich text copied from editors or browsers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardText {
    pub plain: String,
    pub html: Option<String>,
}

impl ClipboardText {
    pub fn plain(text: String) -> Self {
        Self {
            plain: text,
            html: None,
        }
    }
}

/// Clipboard payload Dimple can turn into a pin or copy-history entry. Images
/// take priority over text, preserving the pre-text-pin behavior when an app
/// offers both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardContent {
    Image(ClipboardImageData),
    Text(ClipboardText),
}

/// Failure to publish a prepared image atomically with respect to concurrent
/// clipboard writers.
#[derive(Debug, Error)]
pub enum PublishError {
    #[error("剪贴板已被其他程序修改，未覆盖")]
    Changed,
    #[error(transparent)]
    Platform(#[from] WinError),
}

/// Reads either image data or plain Unicode text from the clipboard without
/// decoding the image on the UI thread.
///
/// Only the UI thread should call this. `Ok(None)` means the clipboard has no
/// supported image or non-empty text representation; `Err` reports a failure
/// to access it.
pub fn read_content(window: WindowHandle) -> Result<Option<ClipboardContent>, WinError> {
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
            return Ok(Some(ClipboardContent::Image(ClipboardImageData::Png(
                bytes,
            ))));
        }
    }
    if let Some(bytes) = read_format_bytes(CF_DIBV5)? {
        return Ok(Some(ClipboardContent::Image(ClipboardImageData::Dib(
            bytes,
        ))));
    }
    if let Some(bytes) = read_format_bytes(CF_DIB)? {
        return Ok(Some(ClipboardContent::Image(ClipboardImageData::Dib(
            bytes,
        ))));
    }
    let html = read_html_text()?;
    if let Some(plain) = read_unicode_text()? {
        return Ok(Some(ClipboardContent::Text(ClipboardText { plain, html })));
    }
    if let Some(html) = html {
        if let Some(doc) = RichTextDoc::from_html(&html, "") {
            return Ok(Some(ClipboardContent::Text(ClipboardText {
                plain: doc.plain.clone(),
                html: Some(html),
            })));
        }
    }
    Ok(None)
}

/// Reads the raw `HTML Format` payload without interpreting it. Payloads larger
/// than the rich-text parser bound are ignored so huge HTML copies cannot slow
/// down or bloat clipboard handling.
fn read_html_text() -> Result<Option<String>, WinError> {
    let name: Vec<u16> = "HTML Format"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: The format name is NUL-terminated and alive for the call.
    let format = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
    if format == 0 {
        return Ok(None);
    }
    let limit = MAX_RICH_HTML_BYTES + 4096;
    let Some(bytes) = read_format_bytes_limited(format, limit)? else {
        return Ok(None);
    };
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn read_unicode_text() -> Result<Option<String>, WinError> {
    // SAFETY: The caller holds the clipboard open on this thread.
    let handle = match unsafe { GetClipboardData(CF_UNICODETEXT) } {
        Ok(handle) => handle,
        Err(_) => return Ok(None),
    };
    let global = HGLOBAL(handle.0);
    // SAFETY: The clipboard owns the block until the clipboard is closed.
    let size = unsafe { GlobalSize(global) };
    if size < 2 {
        return Ok(None);
    }
    if size > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(WinError::limit("剪贴板文字数据过大（上限 256 MiB）"));
    }
    // SAFETY: GlobalLock returns a pointer valid until GlobalUnlock below.
    let pointer = unsafe { GlobalLock(global) };
    if pointer.is_null() {
        return Err(WinError::last_os_error("GlobalLock(CF_UNICODETEXT)"));
    }
    // SAFETY: Unicode text blocks are WCHAR arrays; GlobalSize is in bytes and
    // the block stays owned by the clipboard while we copy the text.
    let text = unsafe {
        let units = slice::from_raw_parts(pointer.cast::<u16>(), size / 2);
        let end = units
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(units.len());
        let text = String::from_utf16_lossy(&units[..end]);
        let _ = GlobalUnlock(global);
        text
    };
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

fn read_format_bytes(format: u32) -> Result<Option<Vec<u8>>, WinError> {
    read_format_bytes_limited(format, MAX_CLIPBOARD_IMAGE_BYTES)
}

fn read_format_bytes_limited(format: u32, limit: usize) -> Result<Option<Vec<u8>>, WinError> {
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
    if size > limit {
        if limit == MAX_CLIPBOARD_IMAGE_BYTES {
            return Err(WinError::limit("剪贴板数据过大（上限 256 MiB）"));
        }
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
/// `expected_sequence` is captured when preparation starts. It is checked
/// again while this thread owns the clipboard, immediately before
/// `EmptyClipboard`, so a concurrent writer cannot slip in between the caller's
/// check and the destructive publish step. The clipboard is opened with a
/// short retry for transient ownership by another process.
pub fn publish_image(
    window: WindowHandle,
    expected_sequence: u32,
    dib: &[u8],
    png: &[u8],
) -> Result<(), PublishError> {
    if dib.is_empty() || png.is_empty() {
        return Err(WinError::invalid("publish clipboard image").into());
    }

    let mut dib_buffer = GlobalBuffer::new(dib)?;
    let mut png_buffer = GlobalBuffer::new(png)?;
    // Registering a format does not require ownership of the clipboard and
    // cannot fail after we have already erased the previous contents.
    let png_format = register_png_format()?;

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
            Err(source) => return Err(WinError::api("OpenClipboard", source).into()),
        }
    }
    if !opened {
        return Err(WinError::invalid("OpenClipboard retry").into());
    }
    let guard = ClipboardGuard;

    // Authoritative race check: no other process can modify the clipboard while
    // this thread owns it.
    if sequence_number() != expected_sequence {
        return Err(PublishError::Changed);
    }

    // SAFETY: This thread owns the clipboard here, and the window owner was
    // supplied to OpenClipboard. EmptyClipboard releases the previous owner.
    unsafe { EmptyClipboard() }.context("EmptyClipboard")?;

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
        return Err(WinError::api("SetClipboardData(PNG)", error).into());
    }
    png_buffer.transferred = true;

    drop(guard);
    Ok(())
}

/// Publishes plain Unicode text in one clipboard transaction, with the same
/// expected-sequence check inside the clipboard lock as [`publish_image`].
/// Used when a text-pin's Copy action returns its original content.
pub fn publish_text(
    window: WindowHandle,
    expected_sequence: u32,
    text: &str,
) -> Result<(), PublishError> {
    publish_text_with_html(window, expected_sequence, text, None)
}

/// Publishes plain Unicode text plus optional rich HTML in one clipboard
/// transaction. Apps such as VS Code or browsers keep syntax highlighting when
/// pasting because the `HTML Format` representation is included.
pub fn publish_text_with_html(
    window: WindowHandle,
    expected_sequence: u32,
    text: &str,
    rich: Option<&RichTextDoc>,
) -> Result<(), PublishError> {
    if text.is_empty() {
        return Err(WinError::invalid("publish clipboard text").into());
    }
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `units` is a live, initialized UTF-16 buffer; the byte slice is
    // only used immediately to copy into the movable global buffer.
    let bytes = unsafe { slice::from_raw_parts(units.as_ptr().cast::<u8>(), units.len() * 2) };
    let mut buffer = GlobalBuffer::new(bytes)?;
    let html_payload = rich.map(|doc| build_cf_html(&doc.to_html_fragment()));
    let mut html_buffer = match html_payload.as_deref() {
        Some(payload) => Some(GlobalBuffer::new(payload)?),
        None => None,
    };
    let html_format = if html_buffer.is_some() {
        Some(register_html_format()?)
    } else {
        None
    };

    let mut opened = false;
    for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
        // SAFETY: UI thread owns the window and the lock is released by guard.
        match unsafe { OpenClipboard(Some(window.hwnd())) } {
            Ok(()) => {
                opened = true;
                break;
            }
            Err(_) if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(source) => return Err(WinError::api("OpenClipboard", source).into()),
        }
    }
    if !opened {
        return Err(WinError::invalid("OpenClipboard retry").into());
    }
    let guard = ClipboardGuard;
    if sequence_number() != expected_sequence {
        return Err(PublishError::Changed);
    }
    // SAFETY: This thread owns the clipboard and will release it via `guard`.
    unsafe { EmptyClipboard() }.context("EmptyClipboard")?;
    // SAFETY: The global buffer is movable memory and ownership transfers on
    // success, tracked by `transferred`.
    unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(buffer.handle.0))) }
        .context("SetClipboardData(CF_UNICODETEXT)")?;
    buffer.transferred = true;
    if let (Some(format), Some(html_buffer)) = (html_format, html_buffer.as_mut()) {
        // SAFETY: Same ownership contract as above; on failure remove the
        // half-published text so paste targets never see partial content.
        if let Err(error) = unsafe { SetClipboardData(format, Some(HANDLE(html_buffer.handle.0))) }
        {
            // SAFETY: This thread still owns the clipboard.
            unsafe {
                let _ = EmptyClipboard();
            }
            return Err(WinError::api("SetClipboardData(HTML Format)", error).into());
        }
        html_buffer.transferred = true;
    }
    drop(guard);
    Ok(())
}

/// Builds a CF_HTML payload with byte-accurate Start/End offsets.
fn build_cf_html(fragment: &str) -> Vec<u8> {
    let placeholder = format!(
        "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n",
        0, 0, 0, 0
    );
    let header_len = placeholder.len();
    let prefix = "<html><body>\r\n<!--StartFragment-->";
    let suffix = "<!--EndFragment-->\r\n</body></html>";
    let start_html = header_len;
    let start_fragment = start_html + prefix.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + suffix.len();
    let header = format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n"
    );
    let mut payload = Vec::with_capacity(end_html);
    payload.extend_from_slice(header.as_bytes());
    payload.extend_from_slice(prefix.as_bytes());
    payload.extend_from_slice(fragment.as_bytes());
    payload.extend_from_slice(suffix.as_bytes());
    payload
}

fn register_html_format() -> Result<u32, WinError> {
    let name: Vec<u16> = "HTML Format"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: The format name is NUL-terminated and alive for the call.
    let format = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
    if format == 0 {
        return Err(WinError::api(
            "RegisterClipboardFormatW(HTML Format)",
            Error::new(
                E_FAIL,
                "could not register the HTML Format clipboard format",
            ),
        ));
    }
    Ok(format)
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

    #[test]
    fn rich_text_clipboard_payload_has_valid_offsets() {
        let html = "<div><span style=\"color: #569cd6;\">const</span></div>";
        let doc = RichTextDoc::from_html(html, "const").expect("rich doc");
        let payload = build_cf_html(&doc.to_html_fragment());
        let text = String::from_utf8(payload).expect("utf8 payload");
        let doc_again = RichTextDoc::from_html(&text, "const").expect("round trip");
        assert_eq!(doc_again.styled_text(), "const");
        assert_eq!(doc_again.spans[0].style.foreground, Some(0xFF56_9CD6));
    }

    /// Holds the system clipboard, lets the caller start a publish with a stale
    /// sequence, then writes new text and releases the lock.
    #[cfg(test)]
    fn spawn_competing_clipboard_writer(
        text: &'static str,
        hold: Duration,
    ) -> (
        std::sync::mpsc::Receiver<bool>,
        thread::JoinHandle<()>,
        std::sync::mpsc::Receiver<()>,
    ) {
        use crate::window::{Window, WindowConfig, WindowKind};
        use dimple_core::RectI;
        use windows::Win32::System::DataExchange::CloseClipboard;
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let joined = thread::spawn(move || {
            // Each writer owns its own hidden window on its thread so the
            // clipboard owner association matches the calling thread.
            let Ok(window) = Window::create(
                &WindowConfig {
                    title: "Dimple clipboard competitor",
                    bounds: RectI::from_xywh(0, 0, 32, 32),
                    kind: WindowKind::Standard,
                    visible: false,
                },
                |_| {},
            ) else {
                let _ = locked_tx.send(false);
                return;
            };
            let mut opened = false;
            let mut last_error = None;
            for attempt in 0..5 {
                // SAFETY: The owner window belongs to this thread; the lock is
                // released below.
                match unsafe { OpenClipboard(Some(window.handle().hwnd())) } {
                    Ok(()) => {
                        opened = true;
                        break;
                    }
                    Err(error) => {
                        last_error = Some(error);
                        if attempt + 1 < 5 {
                            thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            }
            if !opened {
                eprintln!("holder OpenClipboard failed: {last_error:?}");
                let _ = locked_tx.send(false);
                return;
            }
            let _ = locked_tx.send(true);
            thread::sleep(hold);
            let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: The UTF-16 buffer is live and copied into a fresh movable
            // global block owned by the clipboard after SetClipboardData.
            unsafe {
                let bytes = slice::from_raw_parts(units.as_ptr().cast::<u8>(), units.len() * 2);
                if let Ok(global) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) {
                    let pointer = GlobalLock(global);
                    if !pointer.is_null() {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr(),
                            pointer.cast::<u8>(),
                            bytes.len(),
                        );
                        let _ = GlobalUnlock(global);
                        let _ = EmptyClipboard();
                        let _ = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(global.0)));
                    }
                }
                let _ = CloseClipboard();
            }
            let _ = done_tx.send(());
        });
        (locked_rx, joined, done_rx)
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn publish_image_rejects_sequence_changed_while_waiting_for_clipboard_lock() {
        use crate::window::{Window, WindowConfig, WindowKind};
        use dimple_core::RectI;

        let window = Window::create(
            &WindowConfig {
                title: "Dimple clipboard race check",
                bounds: RectI::from_xywh(0, 0, 64, 64),
                kind: WindowKind::Standard,
                visible: false,
            },
            |_| {},
        )
        .expect("test window");
        let handle = window.handle();
        let stale_sequence = sequence_number();
        let (locked, holder, done) =
            spawn_competing_clipboard_writer("other", Duration::from_millis(5));
        assert!(
            locked.recv_timeout(Duration::from_secs(2)).unwrap_or(false),
            "competing writer could not open the clipboard"
        );
        let result = publish_image(handle, stale_sequence, &[1, 2, 3], &[4, 5, 6]);
        let _ = done.recv_timeout(Duration::from_secs(2));
        holder.join().expect("competing writer thread");
        assert!(
            matches!(result, Err(PublishError::Changed)),
            "publish must reject a sequence change that landed while waiting for the lock: {result:?}"
        );
        let content = read_content(handle)
            .expect("read clipboard after race")
            .expect("clipboard keeps newer content");
        match content {
            ClipboardContent::Text(text) => assert_eq!(text.plain, "other"),
            other => panic!("expected newer text content, got {other:?}"),
        }
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn clipboard_race_stress_never_overwrites_newer_content() {
        use crate::window::{Window, WindowConfig, WindowKind};
        use dimple_core::RectI;

        let window = Window::create(
            &WindowConfig {
                title: "Dimple clipboard stress check",
                bounds: RectI::from_xywh(0, 0, 64, 64),
                kind: WindowKind::Standard,
                visible: false,
            },
            |_| {},
        )
        .expect("test window");
        let handle = window.handle();

        for iteration in 0..1000 {
            let stale_sequence = sequence_number();
            let (locked, holder, done) =
                spawn_competing_clipboard_writer("other", Duration::from_millis(2));
            assert!(
                locked.recv_timeout(Duration::from_secs(2)).unwrap_or(false),
                "iteration {iteration}: competing writer could not open the clipboard"
            );
            let result = publish_image(handle, stale_sequence, &[1, 2, 3], &[4, 5, 6]);
            let _ = done.recv_timeout(Duration::from_secs(2));
            holder.join().expect("competing writer thread");
            assert!(
                matches!(result, Err(PublishError::Changed)),
                "iteration {iteration}: publish overwrote a newer clipboard write: {result:?}"
            );
            let content = read_content(handle)
                .expect("read clipboard after race")
                .expect("clipboard keeps newer content");
            match content {
                ClipboardContent::Text(text) => {
                    assert_eq!(text.plain, "other", "iteration {iteration}");
                }
                other => panic!("iteration {iteration}: expected text, got {other:?}"),
            }
        }
    }
}
