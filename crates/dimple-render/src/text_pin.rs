//! Renders clipboard text/code as an opaque monospace card for a pin window.

use std::collections::HashMap;

use dimple_core::{Bitmap, RichTextDoc, RichTextStyle};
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
        // Empty logical lines still reserve a line of height, but must not be
        // passed to DrawTextW: an empty Vec's dangling pointer is not a valid
        // text buffer and GDI raises an access violation for it.
        if line.is_empty() {
            continue;
        }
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
    for pixel in pixels.as_chunks_mut::<4>().0 {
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

fn argb_to_colorref(argb: u32) -> COLORREF {
    let red = (argb >> 16) & 0xFF;
    let green = (argb >> 8) & 0xFF;
    let blue = argb & 0xFF;
    COLORREF((blue << 16) | (green << 8) | red)
}

fn style_font_bits(style: &RichTextStyle) -> usize {
    let mut bits = 0;
    if style.bold {
        bits |= 1;
    }
    if style.italic {
        bits |= 2;
    }
    if style.underline {
        bits |= 4;
    }
    bits
}

struct WrappedSegment {
    text: String,
    style: RichTextStyle,
    font_index: usize,
    utf16: Vec<u16>,
    width: i32,
}

fn flush_wrapped_segment(line: &mut Vec<WrappedSegment>, text: &mut String, style: &RichTextStyle) {
    if text.is_empty() {
        return;
    }
    let font_index = style_font_bits(style);
    let owned = std::mem::take(text);
    if let Some(last) = line.last_mut()
        && last.font_index == font_index
        && last.style.foreground == style.foreground
        && last.style.background == style.background
    {
        last.text.push_str(&owned);
        return;
    }
    line.push(WrappedSegment {
        text: owned,
        style: style.clone(),
        font_index,
        utf16: Vec::new(),
        width: 0,
    });
}

fn select_style_font(
    dc: HDC,
    fonts: &[OwnedObject],
    index: usize,
    current: &mut Option<usize>,
) -> Result<(), RenderError> {
    if *current == Some(index) {
        return Ok(());
    }
    // SAFETY: The font handle is live and owned by `fonts`; the previous
    // selected object is replaced and restored when the base guard drops.
    let previous = unsafe { SelectObject(dc, HGDIOBJ(fonts[index].0.0)) };
    if previous.0.is_null() || previous.0 == (-1isize as *mut core::ffi::c_void) {
        return Err(RenderError::api(
            "SelectObject(rich text pin)",
            Error::new(E_FAIL, "SelectObject returned an invalid previous object"),
        ));
    }
    *current = Some(index);
    Ok(())
}

fn measure_utf16_width(dc: HDC, units: &[u16]) -> Result<i32, RenderError> {
    measure_width(dc, units)
}

struct RichSegmentInput {
    text: String,
    style: RichTextStyle,
}

fn normalize_rich_lines(doc: &RichTextDoc) -> (Vec<Vec<RichSegmentInput>>, usize) {
    let mut lines: Vec<Vec<RichSegmentInput>> = vec![Vec::new()];
    let mut chars = 0usize;
    for span in &doc.spans {
        let normalized = normalized_text(&span.text);
        chars += normalized.chars().count();
        let mut parts = normalized.split('\n').peekable();
        while let Some(part) = parts.next() {
            if !part.is_empty() {
                lines
                    .last_mut()
                    .expect("line always exists")
                    .push(RichSegmentInput {
                        text: part.to_owned(),
                        style: span.style.clone(),
                    });
            }
            if parts.peek().is_some() {
                lines.push(Vec::new());
            }
        }
    }
    while lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
        lines.pop();
    }
    (lines, chars)
}

/// Renders a parsed rich-text document (for example code copied from VS Code)
/// into an opaque card that preserves colors, background, font family/size and
/// bold/italic/underline emphasis as far as GDI text rendering allows.
pub fn render_rich_text_pin(doc: &RichTextDoc, dpi: u32) -> Result<Bitmap, RenderError> {
    if doc.spans.is_empty() {
        return render_text_pin(&doc.plain, dpi);
    }
    let (logical_lines, chars) = normalize_rich_lines(doc);
    let has_content = logical_lines
        .iter()
        .any(|line| line.iter().any(|segment| !segment.text.trim().is_empty()));
    if !has_content {
        return Err(RenderError::EmptyTextPin);
    }
    let line_count = logical_lines.len();
    if chars > MAX_TEXT_PIN_CHARS || line_count > MAX_TEXT_PIN_LINES {
        return Err(RenderError::TextTooLong {
            chars,
            lines: line_count,
        });
    }

    let dpi = dpi.max(96);
    let size_dip = doc
        .font_size_px
        .map(|px| px as i32)
        .unwrap_or(FONT_SIZE_DIP);
    let font_px = scale_dip(size_dip.clamp(8, 32), dpi).max(10);
    let padding = scale_dip(PADDING_DIP, dpi).max(4);
    let max_content_width = scale_dip(MAX_CONTENT_WIDTH_DIP, dpi).max(80);
    let min_card_width = scale_dip(MIN_CARD_WIDTH_DIP, dpi).max(80);

    let family_name = doc
        .font_family
        .as_deref()
        .unwrap_or(FONT_FAMILY)
        .split('\0')
        .next()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(FONT_FAMILY);
    let family: Vec<u16> = family_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut fonts: Vec<OwnedObject> = Vec::with_capacity(8);
    for bits in 0..8usize {
        let weight = if bits & 1 != 0 { 700 } else { 400 };
        let italic = if bits & 2 != 0 { 1 } else { 0 };
        let underline = if bits & 4 != 0 { 1 } else { 0 };
        // SAFETY: The family string is NUL-terminated for the call; the
        // returned font is owned by the guard.
        let font = unsafe {
            CreateFontW(
                -font_px,
                0,
                0,
                0,
                weight,
                italic,
                underline,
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
                "CreateFontW(rich text pin)",
                Error::new(E_FAIL, "failed to create rich text pin font"),
            ));
        }
        fonts.push(OwnedObject(HGDIOBJ(font.0)));
    }
    let screen = ScreenDc::new()?;
    let memory = MemoryDc::new(screen.0)?;
    let _base_font = select_object(memory.0, HGDIOBJ(fonts[0].0.0))?;
    let mut current_font = Some(0usize);
    let mut metrics = TEXTMETRICW::default();
    // SAFETY: A valid font is selected in the live memory DC.
    if !unsafe { GetTextMetricsW(memory.0, &mut metrics) }.as_bool() {
        return Err(RenderError::api(
            "GetTextMetricsW(rich text pin)",
            Error::new(E_FAIL, "failed to read rich text pin metrics"),
        ));
    }
    let line_height = (metrics.tmHeight + metrics.tmExternalLeading).max(1);

    // Wrap by character using the per-style font metrics.
    let mut width_cache: HashMap<(char, usize), i32> = HashMap::new();
    let mut wrapped_lines: Vec<Vec<WrappedSegment>> = Vec::with_capacity(logical_lines.len());
    for logical in &logical_lines {
        let mut line: Vec<WrappedSegment> = Vec::new();
        let mut line_width = 0i32;
        for input in logical {
            let font_index = style_font_bits(&input.style);
            select_style_font(memory.0, &fonts, font_index, &mut current_font)?;
            let mut current_text = String::new();
            for ch in input.text.chars() {
                let char_width = if let Some(width) = width_cache.get(&(ch, font_index)) {
                    *width
                } else {
                    let mut buffer = [0u16; 2];
                    let encoded = ch.encode_utf16(&mut buffer);
                    let width = measure_utf16_width(memory.0, encoded)?;
                    width_cache.insert((ch, font_index), width);
                    width
                };
                if line_width.saturating_add(char_width) > max_content_width
                    && (line_width > 0 || !current_text.is_empty())
                {
                    flush_wrapped_segment(&mut line, &mut current_text, &input.style);
                    wrapped_lines.push(std::mem::take(&mut line));
                    line_width = 0;
                }
                current_text.push(ch);
                line_width = line_width.saturating_add(char_width);
            }
            flush_wrapped_segment(&mut line, &mut current_text, &input.style);
        }
        wrapped_lines.push(line);
    }

    // Encode and measure each run with its final font for exact placement.
    let mut widest = 0i32;
    for line in &mut wrapped_lines {
        let mut line_width = 0i32;
        for segment in line.iter_mut() {
            segment.utf16 = segment.text.encode_utf16().collect();
            select_style_font(memory.0, &fonts, segment.font_index, &mut current_font)?;
            segment.width = measure_utf16_width(memory.0, &segment.utf16)?;
            line_width = line_width.saturating_add(segment.width);
        }
        widest = widest.max(line_width);
    }

    let height = line_height
        .saturating_mul(i32::try_from(wrapped_lines.len()).unwrap_or(i32::MAX))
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
            .context("CreateDIBSection(rich text pin)")?;
    if bits.is_null() {
        // SAFETY: The bitmap handle was returned by CreateDIBSection.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
        return Err(RenderError::api(
            "CreateDIBSection(rich text pin)",
            Error::new(E_FAIL, "DIB section returned no pixel pointer"),
        ));
    }
    let _bitmap = OwnedObject(HGDIOBJ(bitmap.0));
    let _bitmap_selected = select_object(memory.0, HGDIOBJ(bitmap.0))?;
    let background = doc
        .background
        .map(argb_to_colorref)
        .unwrap_or(COLORREF(BACKGROUND));
    // SAFETY: The color is a plain COLORREF value; the returned brush is
    // owned by the RAII guard below.
    let brush = unsafe { CreateSolidBrush(background) };
    if brush.is_invalid() {
        return Err(RenderError::api(
            "CreateSolidBrush(rich text pin)",
            Error::new(E_FAIL, "failed to create rich text pin background"),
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
            "FillRect(rich text pin)",
            Error::new(E_FAIL, "failed to fill rich text pin background"),
        ));
    }
    // SAFETY: Sets drawing colors on our private memory DC.
    unsafe {
        let _ = SetBkMode(memory.0, TRANSPARENT);
    }
    let default_color = doc
        .foreground
        .map(argb_to_colorref)
        .unwrap_or(COLORREF(TEXT_COLOR));
    for (index, line) in wrapped_lines.iter().enumerate() {
        let top = padding.saturating_add(
            i32::try_from(index)
                .unwrap_or(i32::MAX)
                .saturating_mul(line_height),
        );
        let mut left = padding;
        for segment in line {
            if segment.utf16.is_empty() {
                continue;
            }
            select_style_font(memory.0, &fonts, segment.font_index, &mut current_font)?;
            let color = segment
                .style
                .foreground
                .map(argb_to_colorref)
                .unwrap_or(default_color);
            let mut utf16 = segment.utf16.clone();
            let mut rect = RECT {
                left,
                top,
                right: width.saturating_sub(padding).max(left),
                bottom: height,
            };
            // SAFETY: The font/bitmap/colors are selected in the live memory
            // DC; the buffer and rect stay valid for the call.
            unsafe {
                let _ = SetTextColor(memory.0, color);
                let _ = DrawTextW(
                    memory.0,
                    &mut utf16,
                    &mut rect,
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
                        windows::Win32::Graphics::Gdi::DT_LEFT.0
                            | windows::Win32::Graphics::Gdi::DT_TOP.0
                            | windows::Win32::Graphics::Gdi::DT_SINGLELINE.0
                            | windows::Win32::Graphics::Gdi::DT_NOPREFIX.0,
                    ),
                );
            }
            left = left.saturating_add(segment.width);
        }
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
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    drop(_bitmap_selected);
    drop(_base_font);
    drop(fonts);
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
    fn renders_rich_text_with_highlight_colors_and_background() {
        let html = concat!(
            "<div style=\"color:#ffffff;background-color:#1e1e1e;font-family:Consolas;",
            "white-space:pre;\"><span style=\"color:#ff0000;\">const</span> value</div>"
        );
        let doc = RichTextDoc::from_html(html, "const value").expect("rich doc");
        let card = render_rich_text_pin(&doc, 96).expect("render rich pin");
        assert!(
            card.data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
        // Background #1e1e1e appears as BGRA [0x1e, 0x1e, 0x1e, 255].
        assert!(
            card.data()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0..3] == [0x1e, 0x1e, 0x1e])
        );
        // The highlighted "const" run contains red-dominant pixels.
        assert!(
            card.data()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| { pixel[2] > 150 && pixel[1] < 100 && pixel[0] < 100 })
        );
    }

    #[test]
    fn renders_opaque_card_and_wraps_long_code_lines() {
        let text = "fn main() {\n\tprintln!(\"你好，Dimple\");\n}\n";
        let card = render_text_pin(text, 96).expect("render text pin");
        assert!(card.width() >= MIN_CARD_WIDTH_DIP as u32);
        assert!(card.height() > 44);
        assert!(
            card.data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
        assert!(
            card.data()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0..3] != [0x25, 0x25, 0x26])
        );

        let long_line = "x".repeat(2_000);
        let wrapped = render_text_pin(&long_line, 96).expect("wrapped card");
        assert!(wrapped.height() > 3 * 20);
        assert!(wrapped.width() <= (MAX_CONTENT_WIDTH_DIP + PADDING_DIP * 2) as u32);
    }

    #[test]
    fn renders_blank_lines_between_text_lines() {
        let card = render_text_pin("1\n\n2", 96).expect("render text pin with blank line");
        assert!(card.width() >= MIN_CARD_WIDTH_DIP as u32);
        assert!(card.height() > 44);
        assert!(
            card.data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );

        let html = concat!(
            "<div style=\"color:#ffffff;background-color:#1e1e1e;font-family:Consolas;",
            "white-space:pre;\"><div>1</div><div><br></div><div>2</div></div>"
        );
        let doc = RichTextDoc::from_html(html, "1\n\n2").expect("rich doc with blank line");
        assert_eq!(doc.styled_text(), "1\n\n2");
        let rich_card =
            render_rich_text_pin(&doc, 96).expect("render rich text pin with blank line");
        assert!(rich_card.width() >= MIN_CARD_WIDTH_DIP as u32);
        assert!(rich_card.height() > 44);
        assert!(
            rich_card
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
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
