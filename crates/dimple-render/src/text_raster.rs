//! GDI text rasterization for committed text annotations.
//!
//! The native EDIT control renders glyphs with GDI (`ANTIALIASED_QUALITY`)
//! while DirectWrite uses a different grayscale rasterizer that looks
//! noticeably heavier at small sizes. Rasterizing committed text with the same
//! GDI font and blend settings keeps its weight unchanged when focus enters or
//! leaves the editor.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{COLORREF, E_FAIL, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_EXPANDTABS, DT_EXTERNALLEADING, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FillRect,
    GetDC, GetDIBits, GetTextMetricsW, HBRUSH, HDC, HGDIOBJ, OUT_DEFAULT_PRECIS, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
};
use windows::core::{Error, PCWSTR};

use crate::error::RenderError;

const FONT_FAMILY: &str = "Microsoft YaHei UI";
const MAX_BITMAP_DIMENSION: i64 = 16_384;
const MAX_BITMAP_PIXELS: i64 = 32_000_000;
const MAX_CACHED_RASTER_PIXELS: usize = 512 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;
/// Total pixel-buffer budget for cached text rasters; least recently used
/// entries are evicted so idle memory stays bounded even with many distinct
/// strings.
const MAX_CACHE_BYTES: usize = 4 * 1024 * 1024;

pub(crate) struct TextRaster {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    text: String,
    font_px: i32,
    color: u32,
}

struct CachedRaster {
    raster: Arc<TextRaster>,
    bytes: usize,
    last_used: u64,
}

#[derive(Default)]
struct RasterCache {
    entries: HashMap<CacheKey, CachedRaster>,
    bytes: usize,
    tick: u64,
}

impl RasterCache {
    fn get(&mut self, key: &CacheKey) -> Option<Arc<TextRaster>> {
        let next = self.tick.wrapping_add(1);
        let entry = self.entries.get_mut(key)?;
        entry.last_used = next;
        self.tick = next;
        Some(Arc::clone(&entry.raster))
    }

    fn insert(&mut self, key: CacheKey, raster: Arc<TextRaster>) {
        let bytes = raster.pixels.len();
        if bytes > MAX_CACHED_RASTER_PIXELS {
            return;
        }
        let next = self.tick.wrapping_add(1);
        self.tick = next;
        if let Some(previous) = self.entries.insert(
            key,
            CachedRaster {
                raster,
                bytes,
                last_used: next,
            },
        ) {
            self.bytes = self.bytes.saturating_sub(previous.bytes);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.evict();
    }

    fn evict(&mut self) {
        while self.entries.len() > MAX_CACHE_ENTRIES || self.bytes > MAX_CACHE_BYTES {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

static RASTER_CACHE: OnceLock<Mutex<RasterCache>> = OnceLock::new();
static LINE_HEIGHT_CACHE: OnceLock<Mutex<HashMap<i32, i32>>> = OnceLock::new();

pub(crate) fn rasterize_text(
    text: &str,
    font_px: i32,
    color_argb: u32,
) -> Result<Arc<TextRaster>, RenderError> {
    let normalized = normalize_text(text);
    let font_px = font_px.max(1);
    let key = CacheKey {
        text: normalized.clone(),
        font_px,
        color: color_argb,
    };
    let cache = RASTER_CACHE.get_or_init(|| Mutex::new(RasterCache::default()));
    {
        let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(raster) = guard.get(&key) {
            return Ok(raster);
        }
    }
    let raster = Arc::new(rasterize_text_uncached(&normalized, font_px, color_argb)?);
    let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
    guard.insert(key, Arc::clone(&raster));
    Ok(raster)
}

/// Drops all rasterized text and font metrics caches. Called when a capture
/// session ends so image-independent pixel buffers and user text do not remain
/// resident in the idle tray process.
pub fn clear_text_raster_cache() {
    if let Some(cache) = RASTER_CACHE.get() {
        cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }
    if let Some(cache) = LINE_HEIGHT_CACHE.get() {
        cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }
}

pub(crate) fn text_line_height(font_px: i32) -> Result<i32, RenderError> {
    let font_px = font_px.max(1);
    let cache = LINE_HEIGHT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(height) = guard.get(&font_px) {
            return Ok(*height);
        }
    }
    let height = query_text_line_height(font_px)?;
    cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(font_px, height);
    Ok(height)
}

/// Measures the rendered text bitmap extent in physical pixels using the same
/// GDI font, line layout, and padding as `rasterize_text`.
pub fn measure_text(text: &str, font_px: i32) -> Result<(i32, i32), RenderError> {
    let normalized = normalize_text(text);
    let font_px = font_px.max(1);
    let line_height = text_line_height(font_px)?;
    let lines: Vec<&str> = normalized.split('\n').collect();
    let font = create_text_font(font_px)?;
    // SAFETY: The screen DC is owned by the guard released before returning.
    let screen = unsafe { GetDC(None) };
    if screen.is_invalid() {
        return Err(RenderError::api(
            "GetDC(text measure)",
            Error::new(E_FAIL, "failed to acquire text measure screen DC"),
        ));
    }
    let _screen = ScreenDc(screen);
    // SAFETY: The screen DC is valid and the compatible memory DC is owned by
    // a guard released before returning.
    let mem = unsafe { CreateCompatibleDC(Some(screen)) };
    if mem.is_invalid() {
        return Err(RenderError::api(
            "CreateCompatibleDC(text measure)",
            Error::new(E_FAIL, "failed to create text measure DC"),
        ));
    }
    let _mem = MemoryDc(mem);
    let _selected = select_object(mem, font.0)?;
    let max_width = measure_line_widths(mem, &lines)?;
    text_bitmap_dimensions(lines.len(), max_width, line_height)
}

fn create_text_font(font_px: i32) -> Result<OwnedObject, RenderError> {
    let family: Vec<u16> = FONT_FAMILY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: The family string is NUL-terminated; the returned font handle is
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
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(family.as_ptr()),
        )
    };
    if font.is_invalid() {
        return Err(RenderError::api(
            "CreateFontW(text)",
            Error::new(E_FAIL, "failed to create text font"),
        ));
    }
    Ok(OwnedObject(HGDIOBJ(font.0)))
}

fn measure_line_widths(dc: HDC, lines: &[&str]) -> Result<i32, RenderError> {
    let measure_format =
        DRAW_TEXT_FORMAT(DT_CALCRECT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_EXPANDTABS.0);
    let mut max_width = 0i32;
    for line in lines {
        let mut buffer: Vec<u16> = line.encode_utf16().collect();
        if buffer.is_empty() {
            continue;
        }
        let mut rect = RECT::default();
        // SAFETY: The font is selected into the DC and `buffer`/`rect` are
        // live for the call.
        let _ = unsafe { DrawTextW(dc, &mut buffer, &mut rect, measure_format) };
        max_width = max_width.max((rect.right - rect.left).max(0));
    }
    Ok(max_width)
}

fn text_bitmap_dimensions(
    line_count: usize,
    max_width: i32,
    line_height: i32,
) -> Result<(i32, i32), RenderError> {
    let line_count = i32::try_from(line_count.max(1)).unwrap_or(i32::MAX);
    let width = max_width.saturating_add(2).max(1);
    let height = line_height
        .saturating_mul(line_count)
        .saturating_add(2)
        .max(1);
    let width_i64 = i64::from(width);
    let height_i64 = i64::from(height);
    if width_i64 <= 0
        || height_i64 <= 0
        || width_i64 > MAX_BITMAP_DIMENSION
        || height_i64 > MAX_BITMAP_DIMENSION
        || width_i64.saturating_mul(height_i64) > MAX_BITMAP_PIXELS
    {
        return Err(RenderError::InvalidDimensions {
            width: width.max(0) as u32,
            height: height.max(0) as u32,
        });
    }
    Ok((width, height))
}

pub(crate) fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn query_text_line_height(font_px: i32) -> Result<i32, RenderError> {
    let family: Vec<u16> = FONT_FAMILY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: The family string is NUL-terminated; the created font and DC are
    // owned by guards released before returning.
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
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(family.as_ptr()),
        )
    };
    if font.is_invalid() {
        return Err(RenderError::api(
            "CreateFontW(text metrics)",
            Error::new(E_FAIL, "failed to create text metrics font"),
        ));
    }
    let _font = OwnedObject(HGDIOBJ(font.0));
    // SAFETY: The screen DC is owned by the guard released before returning.
    let dc = unsafe { GetDC(None) };
    if dc.is_invalid() {
        return Err(RenderError::api(
            "GetDC(text metrics)",
            Error::new(E_FAIL, "failed to acquire text metrics DC"),
        ));
    }
    let _dc = ScreenDc(dc);
    let _selected = select_object(dc, HGDIOBJ(font.0))?;
    let mut metrics = TEXTMETRICW::default();
    // SAFETY: The font is selected into the DC and `metrics` is valid.
    if !unsafe { GetTextMetricsW(dc, &mut metrics) }.as_bool() {
        return Err(RenderError::api(
            "GetTextMetricsW(text metrics)",
            Error::new(E_FAIL, "failed to query text metrics"),
        ));
    }
    Ok((metrics.tmHeight + metrics.tmExternalLeading).max(1))
}

fn rasterize_text_uncached(
    text: &str,
    font_px: i32,
    color_argb: u32,
) -> Result<TextRaster, RenderError> {
    let line_height = text_line_height(font_px)?;
    let lines: Vec<&str> = text.split('\n').collect();
    let mut wide: Vec<u16> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            wide.push(b'\r' as u16);
            wide.push(b'\n' as u16);
        }
        wide.extend(line.encode_utf16());
    }

    let _font = create_text_font(font_px)?;

    // SAFETY: The screen DC and compatible memory DC are released by guards.
    let screen = unsafe { GetDC(None) };
    if screen.is_invalid() {
        return Err(RenderError::api(
            "GetDC(text raster)",
            Error::new(E_FAIL, "failed to acquire text raster screen DC"),
        ));
    }
    let _screen = ScreenDc(screen);
    // SAFETY: The screen DC is valid and the compatible memory DC is owned by
    // a guard released before returning.
    let mem = unsafe { CreateCompatibleDC(Some(screen)) };
    if mem.is_invalid() {
        return Err(RenderError::api(
            "CreateCompatibleDC(text raster)",
            Error::new(E_FAIL, "failed to create text raster DC"),
        ));
    }
    let _mem = MemoryDc(mem);
    let font_selected = select_object(mem, _font.0)?;
    let max_width = measure_line_widths(mem, &lines)?;
    let (width, height) = text_bitmap_dimensions(lines.len(), max_width, line_height)?;

    // SAFETY: The bitmap dimensions were validated above and the handle is
    // owned by a guard released before returning.
    let bitmap = unsafe { CreateCompatibleBitmap(screen, width, height) };
    if bitmap.is_invalid() {
        return Err(RenderError::api(
            "CreateCompatibleBitmap(text raster)",
            Error::new(E_FAIL, "failed to create text raster bitmap"),
        ));
    }
    let _bitmap = OwnedObject(HGDIOBJ(bitmap.0));
    let bitmap_selected = select_object(mem, HGDIOBJ(bitmap.0))?;

    let text_color = colorref_from_argb(color_argb);
    let key_color = key_color_for(text_color);
    // SAFETY: The brush is owned by a guard released before returning.
    let brush = unsafe { CreateSolidBrush(key_color) };
    if brush.is_invalid() {
        return Err(RenderError::api(
            "CreateSolidBrush(text raster)",
            Error::new(E_FAIL, "failed to create text raster key brush"),
        ));
    }
    let _brush = OwnedObject(HGDIOBJ(brush.0));
    let full = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    // SAFETY: The memory DC and brush are valid for the call.
    if unsafe { FillRect(mem, &full, HBRUSH(brush.0)) } == 0 {
        return Err(RenderError::api(
            "FillRect(text raster)",
            Error::new(E_FAIL, "failed to fill text raster background"),
        ));
    }
    // SAFETY: The memory DC is valid for the call.
    if unsafe { SetBkMode(mem, TRANSPARENT) } == 0 {
        return Err(RenderError::api(
            "SetBkMode(text raster)",
            Error::new(E_FAIL, "failed to set text raster background mode"),
        ));
    }
    // SAFETY: The memory DC is valid for the call.
    let _ = unsafe { SetTextColor(mem, text_color) };

    let draw_format = DRAW_TEXT_FORMAT(
        DT_LEFT.0 | DT_TOP.0 | DT_NOPREFIX.0 | DT_EXPANDTABS.0 | DT_EXTERNALLEADING.0,
    );
    let mut draw_rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    // SAFETY: The font is selected into the memory DC and the text buffer and
    // rectangle are valid for the call.
    let drawn = unsafe { DrawTextW(mem, &mut wide, &mut draw_rect, draw_format) };
    if drawn <= 0 {
        return Err(RenderError::api(
            "DrawTextW(text raster)",
            Error::new(E_FAIL, "failed to draw text raster"),
        ));
    }

    // The bitmap must be deselected before GetDIBits reads it.
    drop(bitmap_selected);
    drop(font_selected);

    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let pixel_count = (width as usize).saturating_mul(height as usize);
    let mut bgra = vec![0u8; pixel_count.saturating_mul(4)];
    // SAFETY: `bgra` is sized for the full top-down bitmap and `info` is a
    // valid DIB header.
    let copied = unsafe {
        GetDIBits(
            mem,
            bitmap,
            0,
            height as u32,
            Some(bgra.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if copied == 0 {
        return Err(RenderError::api(
            "GetDIBits(text raster)",
            Error::new(E_FAIL, "failed to read text raster pixels"),
        ));
    }

    let fg_r = ((color_argb >> 16) & 0xFF) as i32;
    let fg_g = ((color_argb >> 8) & 0xFF) as i32;
    let fg_b = (color_argb & 0xFF) as i32;
    let key_r = (key_color.0 & 0xFF) as i32;
    let key_g = ((key_color.0 >> 8) & 0xFF) as i32;
    let key_b = ((key_color.0 >> 16) & 0xFF) as i32;
    let (channel_index, fg_channel, key_channel) =
        [(0usize, fg_b, key_b), (1, fg_g, key_g), (2, fg_r, key_r)]
            .into_iter()
            .max_by_key(|(_, fg, key)| (fg - key).abs())
            .unwrap_or((2, fg_r, key_r));
    let diff = fg_channel - key_channel;
    let style_alpha = ((color_argb >> 24) & 0xFF) as f32 / 255.0;
    let mut pixels = vec![0u8; bgra.len()];
    for (source, destination) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pixels.as_chunks_mut::<4>().0.iter_mut())
    {
        let coverage = if diff == 0 {
            0.0
        } else {
            ((i32::from(source[channel_index]) - key_channel) as f32 / diff as f32).clamp(0.0, 1.0)
        };
        let alpha = coverage * style_alpha;
        destination[0] = (fg_b as f32 * alpha).round().clamp(0.0, 255.0) as u8;
        destination[1] = (fg_g as f32 * alpha).round().clamp(0.0, 255.0) as u8;
        destination[2] = (fg_r as f32 * alpha).round().clamp(0.0, 255.0) as u8;
        destination[3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    Ok(TextRaster {
        width: width as u32,
        height: height as u32,
        pixels,
    })
}

fn colorref_from_argb(argb: u32) -> COLORREF {
    let red = (argb >> 16) & 0xFF;
    let green = (argb >> 8) & 0xFF;
    let blue = argb & 0xFF;
    COLORREF(red | (green << 8) | (blue << 16))
}

// Must stay in sync with `key_color_for` in `dimple-win`'s text input: the
// committed text is composited using the same color key as the live editor.
fn key_color_for(colorref: COLORREF) -> COLORREF {
    let red = colorref.0 & 0xFF;
    let green = (colorref.0 >> 8) & 0xFF;
    let blue = (colorref.0 >> 16) & 0xFF;
    let (red, green, blue) = if red.max(green).max(blue) > 80 {
        (
            red.saturating_sub(48),
            green.saturating_sub(48),
            blue.saturating_sub(48),
        )
    } else {
        (
            (red + 96).min(255),
            (green + 96).min(255),
            (blue + 96).min(255),
        )
    };
    COLORREF(red | (green << 8) | (blue << 16))
}

fn select_object(dc: HDC, object: HGDIOBJ) -> Result<SelectedObject, RenderError> {
    // SAFETY: Both handles are valid and the previous object is restored by
    // the returned guard.
    let previous = unsafe { SelectObject(dc, object) };
    if previous.is_invalid() {
        return Err(RenderError::api(
            "SelectObject(text raster)",
            Error::new(E_FAIL, "failed to select text raster GDI object"),
        ));
    }
    Ok(SelectedObject { dc, previous })
}

struct SelectedObject {
    dc: HDC,
    previous: HGDIOBJ,
}

impl Drop for SelectedObject {
    fn drop(&mut self) {
        // SAFETY: Restores the object that was selected before.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
        }
    }
}

struct OwnedObject(HGDIOBJ);

impl Drop for OwnedObject {
    fn drop(&mut self) {
        // SAFETY: The object is no longer selected into any DC.
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

struct ScreenDc(HDC);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: The DC was acquired by GetDC(None).
        unsafe {
            let _ = ReleaseDC(None, self.0);
        }
    }
}

struct MemoryDc(HDC);

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: The DC was created by CreateCompatibleDC and all selected
        // objects are restored before this guard runs.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_raster_matches_gdi_antialiased_ink_weight() {
        let raster = rasterize_text("测试Abc123", 18, 0xFF00_0000).expect("raster");
        let mut mass = 0.0f64;
        for pixel in raster.pixels.as_chunks::<4>().0 {
            mass += f64::from(pixel[3]) / 255.0;
        }
        // GDI ANTIALIASED_QUALITY black-on-key text measures about 385 at
        // 18 px; DirectWrite NATURAL measured about 442.
        assert!(
            (360.0..=410.0).contains(&mass),
            "text alpha mass {mass:.2} should match native GDI editing"
        );
    }

    #[test]
    fn text_raster_matches_native_edit_glyph_box() {
        let raster = rasterize_text("测试Abc123", 18, 0xFF00_0000).expect("raster");
        let mut min_x = raster.width;
        let mut max_x = 0;
        let mut min_y = raster.height;
        let mut max_y = 0;
        for y in 0..raster.height {
            for x in 0..raster.width {
                let offset = ((y * raster.width + x) * 4) as usize;
                if raster.pixels[offset + 3] > 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        // The native EDIT at 18 px placed at its text-area anchor has the
        // same ink bounds relative to that anchor.
        assert_eq!((min_x, max_x, min_y, max_y), (0, 101, 4, 21));
    }

    #[test]
    fn measure_text_matches_raster_extent_for_mixed_text() {
        for (text, size) in [
            ("测试Abc123", 18),
            ("16456冯盘格奥顾客奥克1231231321321321111111111123", 18),
            ("Ág\nsecond line", 24),
            ("wide\t tab", 12),
        ] {
            let raster = rasterize_text(text, size, 0xFFFF_0000).expect("raster");
            let measured = measure_text(text, size).expect("measure");
            assert_eq!(
                (measured.0 as u32, measured.1 as u32),
                (raster.width, raster.height),
                "measured extent for {text:?}"
            );
        }
    }

    #[test]
    fn measure_text_handles_line_break_normalization() {
        let expected = measure_text("ab\ncd", 18).expect("measure");
        assert_eq!(measure_text("ab\r\ncd", 18).expect("measure"), expected);
        assert_eq!(measure_text("ab\rcd", 18).expect("measure"), expected);
    }

    #[test]
    fn text_raster_preserves_color_and_bounds() {
        let raster = rasterize_text("A", 18, 0xFFFF_0000).expect("raster");
        let opaque = raster
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .find(|pixel| pixel[3] == 255)
            .expect("opaque red pixel");
        assert_eq!(&opaque[..3], &[0, 0, 255]);
        assert!(raster.width >= 12 && raster.height >= 18);
    }

    #[test]
    fn text_raster_handles_arbitrary_colors_and_translucency() {
        for (color, expected) in [
            (0xFFFF_FFFFu32, [255u8, 255, 255]),
            (0xFFFF_0000, [0, 0, 255]),
            (0xFF00_FF00, [0, 255, 0]),
            (0xFF00_00FF, [255, 0, 0]),
        ] {
            let raster = rasterize_text("A", 18, color).expect("raster");
            let opaque = raster
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .find(|pixel| pixel[3] == 255)
                .unwrap_or_else(|| panic!("opaque pixel for {color:08X}"));
            assert_eq!(&opaque[..3], &expected, "color {color:08X}");
        }

        let translucent = rasterize_text("A", 18, 0x80FF_0000).expect("raster");
        let max_alpha = translucent
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[3])
            .max()
            .unwrap_or(0);
        assert!(
            (126..=129).contains(&max_alpha),
            "translucent alpha {max_alpha}"
        );
        for pixel in translucent.pixels.as_chunks::<4>().0 {
            assert!(pixel[2] <= pixel[3], "red channel must stay premultiplied");
        }
    }

    #[test]
    fn oversized_text_is_rejected_before_allocation_and_not_cached() {
        let color = 0xFF00_0000;
        let wide = "W".repeat(2000);
        assert!(matches!(
            measure_text(&wide, 18),
            Err(RenderError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            rasterize_text(&wide, 18, color),
            Err(RenderError::InvalidDimensions { .. })
        ));

        let tall = "A\n".repeat(2000);
        assert!(matches!(
            measure_text(&tall, 18),
            Err(RenderError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            rasterize_text(&tall, 18, color),
            Err(RenderError::InvalidDimensions { .. })
        ));

        // Each side stays under 16384 but the total pixel count exceeds 32M.
        let line = "W".repeat(280);
        let grid = vec![line.as_str(); 350].join("\n");
        assert!(matches!(
            measure_text(&grid, 18),
            Err(RenderError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            rasterize_text(&grid, 18, color),
            Err(RenderError::InvalidDimensions { .. })
        ));

        let cache = RASTER_CACHE.get().expect("raster cache initialized");
        let key = CacheKey {
            text: normalize_text(&wide),
            font_px: 18,
            color,
        };
        assert!(!cache.lock().expect("cache lock").entries.contains_key(&key));
    }

    #[test]
    fn raster_cache_evicts_least_recently_used_by_total_bytes() {
        let key = |text: &str| CacheKey {
            text: text.to_owned(),
            font_px: 18,
            color: 0xFF00_0000,
        };
        let raster = |bytes: usize| {
            Arc::new(TextRaster {
                width: 1,
                height: 1,
                pixels: vec![0; bytes],
            })
        };
        let unit = MAX_CACHED_RASTER_PIXELS / 2;
        let mut cache = RasterCache::default();
        for index in 0..8 {
            cache.insert(key(&format!("first-{index}")), raster(unit));
        }
        assert!(cache.get(&key("first-0")).is_some());
        for index in 0..8 {
            cache.insert(key(&format!("second-{index}")), raster(unit));
        }
        assert_eq!(cache.bytes, MAX_CACHE_BYTES);
        cache.insert(key("overflow"), raster(unit));
        assert!(cache.bytes <= MAX_CACHE_BYTES);
        assert!(cache.get(&key("first-0")).is_some(), "recent entry kept");
        assert!(
            cache.get(&key("first-1")).is_none(),
            "least recently used entry evicted by bytes"
        );
        assert!(cache.get(&key("overflow")).is_some());

        cache.insert(key("oversized"), raster(MAX_CACHED_RASTER_PIXELS + 1));
        assert!(cache.get(&key("oversized")).is_none());
        cache.clear();
        assert_eq!(cache.bytes, 0);
        assert!(cache.entries.is_empty());
    }
}
