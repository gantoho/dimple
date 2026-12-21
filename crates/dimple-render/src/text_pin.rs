//! Renders clipboard text/code as an opaque monospace card for a pin window.

use dimple_core::Bitmap;
use windows::Win32::Foundation::{COLORREF, E_FAIL, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, FF_MODERN, FIXED_PITCH, FillRect, GetDC,
    GetTextExtentPoint32W, GetTextMetricsW, HBRUSH, HDC, HGDIOBJ, OUT_DEFAULT_PRECIS, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
};
use windows::core::{Error, PCWSTR};

use crate::error::{RenderError, RenderResultExt};

pub const MAX_TEXT_PIN_CHARS: usize = 20_000;
pub const MAX_TEXT_PIN_LINES: usize = 400;

const FONT_FAMILY: &str = "Consolas";
const FONT_SIZE_DIP: i32 = 15;
const PADDING_DIP: i32 = 14;
const MAX_CONTENT_WIDTH_DIP: i32 = 640;
const MIN_CARD_WIDTH_DIP: i32 = 220;
const MAX_BITMAP_DIMENSION: i64 = 16_384;
const MAX_BITMAP_PIXELS: i64 = 32_000_000;
// COLORREF is 0x00BBGGRR.
const BACKGROUND: u32 = 0x0026_2525;
const TEXT_COLOR: u32 = 0x00E6_E6E6;

struct ScreenDc(HDC);

impl ScreenDc {
    fn new() -> Result<Self, RenderError> {
        // SAFETY: A null HWND requests the desktop DC, released in Drop.
        let dc = unsafe { GetDC(None) };
        if dc.is_invalid() {
            return Err(RenderError::api(
                "GetDC(text pin)",
                Error::new(E_FAIL, "failed to acquire screen DC"),
            ));
        }
        Ok(Self(dc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: The DC came from GetDC(None).
        unsafe {
            let _ = ReleaseDC(None, self.0);
        }
    }
}

struct MemoryDc(HDC);

impl MemoryDc {
    fn new(source: HDC) -> Result<Self, RenderError> {
        // SAFETY: `source` is a live screen DC.
        let dc = unsafe { CreateCompatibleDC(Some(source)) };
        if dc.is_invalid() {
            return Err(RenderError::api(
                "CreateCompatibleDC(text pin)",
                Error::new(E_FAIL, "failed to create memory DC"),
            ));
        }
        Ok(Self(dc))
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: The DC was created by CreateCompatibleDC.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

struct OwnedObject(HGDIOBJ);

impl Drop for OwnedObject {
    fn drop(&mut self) {
        // SAFETY: The handle is owned by this guard and no longer selected at
        // drop time because selection guards are declared after it.
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

struct SelectedObject {
    dc: HDC,
    previous: HGDIOBJ,
}

impl Drop for SelectedObject {
    fn drop(&mut self) {
        // SAFETY: Restores the object that was selected before this guard.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
        }
    }
}

fn select_object(dc: HDC, object: HGDIOBJ) -> Result<SelectedObject, RenderError> {
    // SAFETY: Both handles are live GDI objects owned by the caller.
    let previous = unsafe { SelectObject(dc, object) };
    if previous.0.is_null() || previous.0 == (-1isize as *mut core::ffi::c_void) {
        return Err(RenderError::api(
            "SelectObject(text pin)",
            Error::new(E_FAIL, "SelectObject returned an invalid previous object"),
        ));
    }
    Ok(SelectedObject { dc, previous })
}

fn scale_dip(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi.max(96)) + 48) / 96) as i32
}

fn normalized_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
}

fn measure_width(dc: HDC, line: &[u16]) -> Result<i32, RenderError> {
    if line.is_empty() {
        return Ok(0);
    }
    let mut size = SIZE::default();
    // SAFETY: `line` is a live UTF-16 slice and `size` is a valid out-pointer.
    if !unsafe { GetTextExtentPoint32W(dc, line, &mut size) }.as_bool() {
        return Err(RenderError::api(
            "GetTextExtentPoint32W(text pin)",
            Error::new(E_FAIL, "failed to measure text"),
        ));
    }
    Ok(size.cx.max(0))
}

fn wrap_lines(dc: HDC, text: &str, max_width: i32) -> Result<(Vec<Vec<u16>>, i32), RenderError> {
    let mut lines: Vec<Vec<u16>> = Vec::new();
    let mut widest = 0;
    for logical in text.split('\n') {
        let mut current: Vec<u16> = Vec::new();
        let mut current_width = 0;
        if logical.is_empty() {
            lines.push(Vec::new());
        } else {
            for character in logical.chars() {
                let mut encoded = [0u16; 2];
                let encoded = character.encode_utf16(&mut encoded);
                let before = current.len();
                current.extend_from_slice(encoded);
                let width = measure_width(dc, &current)?;
                if width > max_width && current.len() > before {
                    current.truncate(before);
                    let final_width = if current.is_empty() {
                        0
                    } else {
                        measure_width(dc, &current)?
                    };
                    widest = widest.max(final_width);
                    lines.push(std::mem::take(&mut current));
                    current.extend_from_slice(encoded);
                    current_width = measure_width(dc, &current)?;
                } else {
                    current_width = width;
                }
            }
            widest = widest.max(current_width);
            lines.push(current);
        }
        if lines.len() > MAX_TEXT_PIN_LINES {
            return Err(RenderError::TextTooLong {
                chars: text.chars().count(),
                lines: lines.len(),
            });
        }
    }
    Ok((lines, widest))
}

/// Renders `text` into a compact dark card with an opaque, tightly packed
/// premultiplied BGRA surface. Font size, padding and wrapping width are
/// resolved once from the monitor DPI that receives the pin.
pub fn render_text_pin(text: &str, dpi: u32) -> Result<Bitmap, RenderError> {
    let normalized = normalized_text(text);
    let display = normalized.trim_end_matches('\n').to_owned();
    let chars = normalized.chars().count();
    let line_count = if display.is_empty() {
        1
    } else {
        display.split('\n').count()
    };
    if display.trim().is_empty() {
        return Err(RenderError::EmptyTextPin);
    }
    if chars > MAX_TEXT_PIN_CHARS || line_count > MAX_TEXT_PIN_LINES {
        return Err(RenderError::TextTooLong {
            chars,
            lines: line_count,
        });
    }

    let dpi = dpi.max(96);
    let font_px = scale_dip(FONT_SIZE_DIP, dpi).max(10);
    let padding = scale_dip(PADDING_DIP, dpi).max(4);
    let max_content_width = scale_dip(MAX_CONTENT_WIDTH_DIP, dpi).max(80);
    let min_card_width = scale_dip(MIN_CARD_WIDTH_DIP, dpi).max(80);

    let family: Vec<u16> = FONT_FAMILY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: The family string is NUL-terminated and the returned font is
    // owned by the RAII guard.
    let font = unsafe {
        CreateFontW(
            -font_px,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (FIXED_PITCH.0 | FF_MODERN.0) as u32,
            PCWSTR(family.as_ptr()),
        )
    };
    if font.is_invalid() {
        return Err(RenderError::api(
            "CreateFontW(text pin)",
            Error::new(E_FAIL, "failed to create text pin font"),
        ));
    }
    let _font = OwnedObject(HGDIOBJ(font.0));
    let screen = ScreenDc::new()?;
    let memory = MemoryDc::new(screen.0)?;
    let _font_selected = select_object(memory.0, HGDIOBJ(font.0))?;
    let mut metrics = TEXTMETRICW::default();
    // SAFETY: The font is selected in the live memory DC.
    if !unsafe { GetTextMetricsW(memory.0, &mut metrics) }.as_bool() {
        return Err(RenderError::api(
            "GetTextMetricsW(text pin)",
            Error::new(E_FAIL, "failed to read text pin metrics"),
        ));
    }
    let line_height = (metrics.tmHeight + metrics.tmExternalLeading).max(1);
    let (lines, widest) = wrap_lines(memory.0, &display, max_content_width)?;
    let height = line_height
        .saturating_mul(i32::try_from(lines.len()).unwrap_or(i32::MAX))
        .saturating_add(padding.saturating_mul(2))
        .max(1);
    let width = widest
        .saturating_add(padding.saturating_mul(2))
        .max(min_card_width)
        .min(max_content_width.saturating_add(padding.saturating_mul(2)))
        .max(1);
    let width_i64 = i64::from(width);
    let height_i64 = i64::from(height);
    if width_i64 > MAX_BITMAP_DIMENSION
        || height_i64 > MAX_BITMAP_DIMENSION
        || width_i64.saturating_mul(height_i64) > MAX_BITMAP_PIXELS
    {
        return Err(RenderError::InvalidDimensions {
            width: width.max(0) as u32,
            height: height.max(0) as u32,
        });
    }

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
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
    // SAFETY: The BITMAPINFO is fully initialized for a 32-bit top-down DIB;
    // CreateDIBSection writes the pixel pointer into `bits`.
    let bitmap =
        unsafe { CreateDIBSection(Some(memory.0), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .context("CreateDIBSection(text pin)")?;
    if bits.is_null() {
        // SAFETY: The bitmap handle was returned by CreateDIBSection.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
        return Err(RenderError::api(
            "CreateDIBSection(text pin)",
            Error::new(E_FAIL, "DIB section returned no pixel pointer"),
        ));
    }
    let _bitmap = OwnedObject(HGDIOBJ(bitmap.0));
    let _bitmap_selected = select_object(memory.0, HGDIOBJ(bitmap.0))?;
    // SAFETY: The color is a plain COLORREF value; the returned brush is
    // owned by the RAII guard below.
    let brush = unsafe { CreateSolidBrush(COLORREF(BACKGROUND)) };
    if brush.is_invalid() {
        return Err(RenderError::api(
            "CreateSolidBrush(text pin)",
            Error::new(E_FAIL, "failed to create text pin background"),
        ));
    }
    let _brush = OwnedObject(HGDIOBJ(brush.0));
    let full = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    // SAFETY: The DC, brush and destination rectangle are valid.
    if unsafe { FillRect(memory.0, &full, HBRUSH(brush.0)) } == 0 {
        return Err(RenderError::api(
            "FillRect(text pin)",
            Error::new(E_FAIL, "failed to fill text pin background"),
        ));
    }
    // SAFETY: Sets drawing colors on our private memory DC.
    unsafe {
        let _ = SetBkMode(memory.0, TRANSPARENT);
        let _ = SetTextColor(memory.0, COLORREF(TEXT_COLOR));
    }
    for (index, line) in lines.iter().enumerate() {
        let mut line = line.clone();
        let mut rect = RECT {
            left: padding,
            top: padding.saturating_add(
                i32::try_from(index)
                    .unwrap_or(i32::MAX)
                    .saturating_mul(line_height),
            ),
            right: width.saturating_sub(padding),
            bottom: height,
        };
        // SAFETY: The font/bitmap are selected into the live memory DC; the
        // buffer and rect stay valid for the call.
        let _ = unsafe {
            DrawTextW(
                memory.0,
                &mut line,
                &mut rect,
                windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
                    windows::Win32::Graphics::Gdi::DT_LEFT.0
                        | windows::Win32::Graphics::Gdi::DT_TOP.0
                        | windows::Win32::Graphics::Gdi::DT_SINGLELINE.0
                        | windows::Win32::Graphics::Gdi::DT_NOPREFIX.0,
                ),
            )
        };
    }
    let byte_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(RenderError::InvalidDimensions {
            width: width as u32,
            height: height as u32,
        })?;
    // SAFETY: CreateDIBSection allocated `width * height * 4` bytes and the
    // bitmap remains alive until after this copy.
    let mut pixels = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), byte_len) }.to_vec();
    // GDI leaves the alpha byte undefined; the card is an opaque image.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    drop(_bitmap_selected);
    drop(_font_selected);
    Bitmap::from_bgra8(width as u32, height as u32, pixels).map_err(|_| {
        RenderError::InvalidDimensions {
            width: width as u32,
            height: height as u32,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_opaque_card_and_wraps_long_code_lines() {
        let text = "fn main() {\n\tprintln!(\"你好，Dimple\");\n}\n";
        let card = render_text_pin(text, 96).expect("render text pin");
        assert!(card.width() >= MIN_CARD_WIDTH_DIP as u32);
        assert!(card.height() > 44);
        assert!(card.data().chunks_exact(4).all(|pixel| pixel[3] == 255));
        assert!(
            card.data()
                .chunks_exact(4)
                .any(|pixel| pixel[0..3] != [0x25, 0x25, 0x26])
        );

        let long_line = "x".repeat(2_000);
        let wrapped = render_text_pin(&long_line, 96).expect("wrapped card");
        assert!(wrapped.height() > 3 * 20);
        assert!(wrapped.width() <= (MAX_CONTENT_WIDTH_DIP + PADDING_DIP * 2) as u32);
    }

    #[test]
    fn rejects_empty_and_overlong_text() {
        assert!(matches!(
            render_text_pin(" \n\t", 96),
            Err(RenderError::EmptyTextPin)
        ));
        assert!(matches!(
            render_text_pin(&"x".repeat(MAX_TEXT_PIN_CHARS + 1), 96),
            Err(RenderError::TextTooLong { .. })
        ));
        assert!(matches!(
            render_text_pin(&"x\n".repeat(MAX_TEXT_PIN_LINES + 1), 96),
            Err(RenderError::TextTooLong { .. })
        ));
    }

    #[test]
    fn expands_tabs_and_normalizes_line_endings_for_display() {
        assert_eq!(normalized_text("a\tb\r\nc\rd"), "a    b\nc\nd");
    }
}
