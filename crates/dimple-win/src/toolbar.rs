//! Self-drawn toolbar bitmap for the screenshot editor.
//!
//! The toolbar and its optional style panel are rendered into one layered
//! surface. GDI draws icons, labels and cards into a supersampled DIB; this
//! module then box-filters the pixels and applies rounded-card coverage so the
//! published bitmap uses premultiplied alpha and smooth edges.

use std::ffi::c_void;
use std::mem::size_of;

use dimple_core::{Bitmap, RectI};
use windows::Win32::Foundation::{COLORREF, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BS_SOLID, CLIP_DEFAULT_PRECIS,
    CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, Ellipse, ExtCreatePen, FF_DONTCARE, FW_NORMAL,
    FillRect, GdiFlush, GetStockObject, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN, LOGBRUSH, NULL_BRUSH,
    NULL_PEN, OUT_DEFAULT_PRECIS, PS_ENDCAP_ROUND, PS_GEOMETRIC, PS_JOIN_ROUND, PS_SOLID, Polygon,
    Polyline, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::PCWSTR;

use crate::error::{WinError, WinResultExt};
use crate::gdi::{MemoryDc, OwnedBitmap, ScreenDc, SelectedBitmapGuard};
use crate::raster;
use crate::theme::Theme;
use crate::util::wide_string;

/// Supersampling factor used for GDI drawing before the box downsample.
const SS: i32 = 4;
const CARD_ALPHA: u8 = 246;
const CARD_RADIUS_DIP: f32 = 10.0;
const BUTTON_RADIUS_DIP: f32 = 7.0;
const ICON_SIZE_DIP: f32 = 20.0;
const ICON_STROKE_DIP: f32 = 1.8;

const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF((red as u32) | ((green as u32) << 8) | ((blue as u32) << 16))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ToolbarColors {
    card_background: COLORREF,
    card_border: COLORREF,
    separator: COLORREF,
    button_hover: COLORREF,
    button_pressed: COLORREF,
    accent: COLORREF,
    accent_hover: COLORREF,
    accent_pressed: COLORREF,
    cancel_hover: COLORREF,
    cancel_pressed: COLORREF,
    icon: COLORREF,
    icon_active: COLORREF,
    icon_emphasis: COLORREF,
    icon_disabled: COLORREF,
    text_muted: COLORREF,
    swatch_border: COLORREF,
    slider_track: COLORREF,
    panel_selected_background: COLORREF,
    picker_border: COLORREF,
    picker_marker_shadow: COLORREF,
}

impl ToolbarColors {
    const DARK: Self = Self {
        card_background: rgb(0x20, 0x20, 0x22),
        card_border: rgb(0x3C, 0x3D, 0x42),
        separator: rgb(0x3E, 0x40, 0x45),
        button_hover: rgb(0x34, 0x35, 0x39),
        button_pressed: rgb(0x40, 0x42, 0x47),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        cancel_hover: rgb(0xC4, 0x2B, 0x1C),
        cancel_pressed: rgb(0xA3, 0x22, 0x16),
        icon: rgb(0xDC, 0xDC, 0xE0),
        icon_active: rgb(0xFF, 0xFF, 0xFF),
        icon_emphasis: rgb(0xFF, 0xFF, 0xFF),
        icon_disabled: rgb(0x6C, 0x6D, 0x72),
        text_muted: rgb(0x9B, 0x9D, 0xA4),
        swatch_border: rgb(0x7A, 0x7C, 0x82),
        slider_track: rgb(0x4A, 0x4C, 0x52),
        panel_selected_background: rgb(0x2B, 0x45, 0x66),
        picker_border: rgb(0x5A, 0x5C, 0x63),
        picker_marker_shadow: rgb(0x15, 0x16, 0x18),
    };

    const LIGHT: Self = Self {
        card_background: rgb(0xFF, 0xFF, 0xFF),
        card_border: rgb(0xDC, 0xE0, 0xE7),
        separator: rgb(0xDD, 0xE1, 0xE8),
        button_hover: rgb(0xED, 0xF0, 0xF5),
        button_pressed: rgb(0xE1, 0xE5, 0xEC),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        cancel_hover: rgb(0xC4, 0x2B, 0x1C),
        cancel_pressed: rgb(0xA3, 0x22, 0x16),
        icon: rgb(0x2B, 0x30, 0x38),
        icon_active: rgb(0xFF, 0xFF, 0xFF),
        icon_emphasis: rgb(0x14, 0x16, 0x1A),
        icon_disabled: rgb(0xB4, 0xBA, 0xC4),
        text_muted: rgb(0x6A, 0x72, 0x7E),
        swatch_border: rgb(0xA7, 0xAE, 0xB9),
        slider_track: rgb(0xD6, 0xDB, 0xE3),
        panel_selected_background: rgb(0xE7, 0xF0, 0xFE),
        picker_border: rgb(0xC3, 0xC9, 0xD3),
        picker_marker_shadow: rgb(0x15, 0x16, 0x18),
    };

    const fn for_theme(theme: Theme) -> Self {
        match theme {
            Theme::Light => Self::LIGHT,
            Theme::Dark => Self::DARK,
        }
    }
}

/// One icon drawn by the toolbar renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarIcon {
    Selection,
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Pen,
    Text,
    Highlighter,
    Mosaic,
    Color,
    StrokeWidth,
    Undo,
    Redo,
    Delete,
    Copy,
    Pin,
    Save,
    Cancel,
}

/// One clickable main-row item in surface-local pixel coordinates.
#[derive(Clone, Copy, Debug)]
pub struct ToolbarItem<'a> {
    pub bounds: RectI,
    pub icon: ToolbarIcon,
    /// Primary actions may show a short label next to the icon.
    pub label: Option<&'a str>,
    pub active: bool,
    pub enabled: bool,
    pub hovered: bool,
    pub pressed: bool,
    /// The style panel owned by this trigger is open.
    pub open: bool,
    pub primary: bool,
    pub starts_group: bool,
    /// Current annotation color for the color trigger (`0xAARRGGBB`).
    pub color: Option<u32>,
}

/// One selectable entry inside a style panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarPanelEntry {
    Swatch { color: u32 },
    Stroke { width_dip: i32 },
}

/// A horizontal continuous slider inside a style panel.
#[derive(Clone, Copy, Debug)]
pub struct ToolbarSlider {
    /// Interactive strip; `left..right` is the thumb-center travel range.
    pub track: RectI,
    /// Current position in `0.0..=1.0`.
    pub fraction: f32,
    pub hovered: bool,
    pub pressed: bool,
}

/// Custom HSV color picker embedded in the color panel.
#[derive(Clone, Copy, Debug)]
pub struct ToolbarColorPicker {
    /// Saturation (left=0..right=1) and value (top=1..bottom=0) area.
    pub area: RectI,
    /// Horizontal hue strip; left is 0 degrees and right is 360 degrees.
    pub hue_track: RectI,
    pub hue: f32,
    pub saturation: f32,
    pub value: f32,
    pub area_hovered: bool,
    pub area_pressed: bool,
    pub hue_hovered: bool,
    pub hue_pressed: bool,
}

/// One clickable style-panel entry in surface-local pixel coordinates.
#[derive(Clone, Copy, Debug)]
pub struct ToolbarPanelItem {
    pub bounds: RectI,
    pub entry: ToolbarPanelEntry,
    pub selected: bool,
    pub hovered: bool,
    pub pressed: bool,
}

/// The optional style panel card rendered in the same surface as the main row.
#[derive(Clone, Copy, Debug)]
pub struct ToolbarPanel<'a> {
    pub bounds: RectI,
    pub title: &'a str,
    /// Optional current value shown right-aligned in the panel header.
    pub value: Option<&'a str>,
    pub items: &'a [ToolbarPanelItem],
    pub slider: Option<ToolbarSlider>,
    pub color_picker: Option<ToolbarColorPicker>,
}

/// Everything required to render one toolbar frame.
#[derive(Clone, Copy, Debug)]
pub struct ToolbarSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub row: RectI,
    pub items: &'a [ToolbarItem<'a>],
    pub panel: Option<ToolbarPanel<'a>>,
}

struct OwnedBrush(HBRUSH);

impl Drop for OwnedBrush {
    fn drop(&mut self) {
        // SAFETY: The brush is owned here and is not selected into a DC.
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

struct OwnedPen(HPEN);

impl Drop for OwnedPen {
    fn drop(&mut self) {
        // SAFETY: The pen is owned here and is not selected into a DC.
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

struct SelectedObject {
    dc: HDC,
    previous: HGDIOBJ,
}

impl SelectedObject {
    fn select(dc: HDC, object: HGDIOBJ, context: &'static str) -> Result<Self, WinError> {
        // SAFETY: Both the DC and GDI object are live.
        let previous = unsafe { SelectObject(dc, object) };
        if is_invalid_gdi_handle(previous) {
            return Err(WinError::last_os_error(context));
        }
        Ok(Self { dc, previous })
    }
}

impl Drop for SelectedObject {
    fn drop(&mut self) {
        // SAFETY: Restores the object selected before our guard.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
        }
    }
}

struct SelectedFont {
    dc: HDC,
    previous: HGDIOBJ,
    font: HFONT,
}

impl Drop for SelectedFont {
    fn drop(&mut self) {
        // SAFETY: The font was created by CreateFontW and selected into this
        // DC. Restore the old font before deleting it.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.font.into());
        }
    }
}

/// Renders the complete toolbar surface into a premultiplied BGRA8 bitmap.
pub fn render_toolbar(surface: &ToolbarSurface<'_>) -> Result<Bitmap, WinError> {
    if surface.width == 0 || surface.height == 0 {
        return Err(WinError::invalid("toolbar bitmap dimensions"));
    }
    if surface.dpi == 0 {
        return Err(WinError::invalid("toolbar dpi"));
    }
    let width_i32 = i32::try_from(surface.width).map_err(|_| WinError::invalid("toolbar width"))?;
    let height_i32 =
        i32::try_from(surface.height).map_err(|_| WinError::invalid("toolbar height"))?;
    let ss_width = width_i32
        .checked_mul(SS)
        .ok_or_else(|| WinError::invalid("toolbar supersampled width"))?;
    let ss_height = height_i32
        .checked_mul(SS)
        .ok_or_else(|| WinError::invalid("toolbar supersampled height"))?;

    let screen = ScreenDc::new()?;
    let memory = MemoryDc::new(screen.hdc)?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: ss_width,
            biHeight: -ss_height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: `info` is valid and the DIB stays selected into the memory DC
    // while drawing; the returned pointer is valid for the bitmap's lifetime.
    let raw_bitmap =
        unsafe { CreateDIBSection(Some(screen.hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .context("CreateDIBSection(toolbar)")?;
    let dib = OwnedBitmap::from_raw(raw_bitmap);
    if bits.is_null() {
        return Err(WinError::invalid("toolbar DIB bits"));
    }
    let selected = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;
    let _raster = raster::RasterGuard::new(bits.cast::<u8>(), ss_width, ss_height);
    let dc = memory.hdc;
    let unit = surface.dpi as f32 / 96.0 * SS as f32;

    let colors = ToolbarColors::for_theme(surface.theme);
    raster::fill_rect(0, 0, ss_width, ss_height, colors.card_background);

    let font_height = (12.5 * unit).round().max(8.0) as i32;
    let face = wide_string("Microsoft YaHei UI");
    // SAFETY: The face name is NUL-terminated and outlives the call.
    let font = unsafe {
        CreateFontW(
            -font_height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    };
    if font.0.is_null() {
        return Err(WinError::last_os_error("CreateFontW(toolbar)"));
    }
    // SAFETY: The font is live and belongs to this thread.
    let previous_font = unsafe { SelectObject(dc, font.into()) };
    if is_invalid_gdi_handle(previous_font) {
        // SAFETY: No font was selected; delete the unused object.
        unsafe {
            let _ = DeleteObject(font.into());
        }
        return Err(WinError::last_os_error("SelectObject(toolbar font)"));
    }
    let _selected_font = SelectedFont {
        dc,
        previous: previous_font,
        font,
    };
    // SAFETY: Text color and background mode are per-DC state.
    unsafe {
        let _ = SetBkMode(dc, TRANSPARENT);
    }

    let card_radius_px = CARD_RADIUS_DIP * surface.dpi as f32 / 96.0;
    let mut mask_cards = Vec::with_capacity(2);
    if !surface.row.is_empty() {
        draw_card(dc, surface.row, card_radius_px, unit, colors)?;
        mask_cards.push(CardMask::from_rect(surface.row, card_radius_px));
    }
    if let Some(panel) = surface.panel.as_ref()
        && !panel.bounds.is_empty()
    {
        draw_card(dc, panel.bounds, card_radius_px, unit, colors)?;
        mask_cards.push(CardMask::from_rect(panel.bounds, card_radius_px));
    }

    draw_separators(dc, surface, unit, colors)?;

    for item in surface.items {
        draw_item(dc, item, unit, colors)?;
    }

    if let Some(panel) = surface.panel.as_ref() {
        draw_panel(
            dc,
            panel,
            unit,
            GradientCanvas {
                bits: bits.cast::<u8>(),
                ss_width: ss_width as usize,
                ss_height: ss_height as usize,
            },
            colors,
        )?;
    }

    let byte_count = (ss_width as usize)
        .checked_mul(ss_height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| WinError::invalid("toolbar bitmap size"))?;
    // Flush batched GDI drawing before reading the DIB directly.
    // SAFETY: GdiFlush has no pointer preconditions.
    unsafe {
        let _ = GdiFlush();
    }
    // SAFETY: The DIB has exactly ss_width * ss_height * 4 valid bytes.
    let source = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), byte_count) };
    let data = downsample(
        source,
        surface.width,
        surface.height,
        ss_width as usize,
        &mask_cards,
    );
    drop(selected);
    Bitmap::from_bgra8(surface.width, surface.height, data)
        .map_err(|_| WinError::invalid("toolbar bitmap"))
}

#[derive(Clone, Copy)]
struct CardMask {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
}

impl CardMask {
    fn from_rect(rect: RectI, radius: f32) -> Self {
        Self {
            left: rect.left as f32,
            top: rect.top as f32,
            right: rect.right as f32,
            bottom: rect.bottom as f32,
            radius,
        }
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        if x < self.left || x >= self.right || y < self.top || y >= self.bottom {
            return false;
        }
        let radius = self
            .radius
            .min((self.right - self.left) * 0.5)
            .min((self.bottom - self.top) * 0.5)
            .max(0.0);
        if radius <= 0.0 {
            return true;
        }
        let cx = if x < self.left + radius {
            self.left + radius
        } else if x > self.right - radius {
            self.right - radius
        } else {
            return true;
        };
        let cy = if y < self.top + radius {
            self.top + radius
        } else if y > self.bottom - radius {
            self.bottom - radius
        } else {
            return true;
        };
        let dx = x - cx;
        let dy = y - cy;
        dx * dx + dy * dy <= radius * radius
    }
}

fn downsample(
    source: &[u8],
    width: u32,
    height: u32,
    ss_width: usize,
    cards: &[CardMask],
) -> Vec<u8> {
    let mut output = Vec::with_capacity(width as usize * height as usize * 4);
    let ss = SS as usize;
    let total_samples = (ss * ss) as u32;
    let inv_ss = 1.0 / ss as f32;
    for y in 0..height as usize {
        for x in 0..width as usize {
            let mut sum_b = 0u32;
            let mut sum_g = 0u32;
            let mut sum_r = 0u32;
            let mut count = 0u32;
            for sy in 0..ss {
                let py = y as f32 + (sy as f32 + 0.5) * inv_ss;
                for sx in 0..ss {
                    let px = x as f32 + (sx as f32 + 0.5) * inv_ss;
                    if !cards.iter().any(|card| card.contains(px, py)) {
                        continue;
                    }
                    let index = ((y * ss + sy) * ss_width + (x * ss + sx)) * 4;
                    sum_b += u32::from(source[index]);
                    sum_g += u32::from(source[index + 1]);
                    sum_r += u32::from(source[index + 2]);
                    count += 1;
                }
            }
            if count == 0 {
                output.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let alpha = count * u32::from(CARD_ALPHA) / total_samples;
            let premultiply = |sum: u32| -> u8 {
                let average = sum / count;
                ((average * alpha + 127) / 255) as u8
            };
            output.push(premultiply(sum_b));
            output.push(premultiply(sum_g));
            output.push(premultiply(sum_r));
            output.push(alpha as u8);
        }
    }
    output
}

fn draw_card(
    dc: HDC,
    rect: RectI,
    radius_px: f32,
    unit: f32,
    colors: ToolbarColors,
) -> Result<(), WinError> {
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    let left = physical_ss(rect.left);
    let top = physical_ss(rect.top);
    let right = physical_ss(rect.right);
    let bottom = physical_ss(rect.bottom);
    let radius = (radius_px * SS as f32)
        .min((right - left) as f32 * 0.5)
        .min((bottom - top) as f32 * 0.5)
        .round()
        .max(0.0) as i32;
    if raster::is_active() {
        raster::fill_round_rect(
            left,
            top,
            right,
            bottom,
            radius as f32,
            colors.card_background,
        );
        raster::stroke_round_rect(
            left,
            top,
            right,
            bottom,
            radius as f32,
            (1.0 * unit).round().max(1.0) as i32,
            colors.card_border,
        );
        return Ok(());
    }
    let brush = OwnedBrush(create_brush(colors.card_background)?);
    let pen = OwnedPen(create_pen(
        colors.card_border,
        (1.0 * unit).round().max(1.0) as i32,
    )?);
    let _brush_guard = SelectedObject::select(dc, brush.0.into(), "SelectObject(card brush)")?;
    let _pen_guard = SelectedObject::select(dc, pen.0.into(), "SelectObject(card pen)")?;
    // SAFETY: The DC, brush and pen are live.
    unsafe {
        let _ = RoundRect(dc, left, top, right, bottom, radius * 2, radius * 2);
    }
    Ok(())
}

fn draw_separators(
    dc: HDC,
    surface: &ToolbarSurface<'_>,
    unit: f32,
    colors: ToolbarColors,
) -> Result<(), WinError> {
    let center_y = ((surface.row.top + surface.row.bottom) as f32 * 0.5 * SS as f32).round() as i32;
    let half_height = (9.0 * unit).round() as i32;
    let width = (1.0 * unit).round().max(1.0) as i32;
    for pair in surface.items.windows(2) {
        let previous = &pair[0];
        let current = &pair[1];
        if !current.starts_group {
            continue;
        }
        let x =
            ((previous.bounds.right + current.bounds.left) as f32 * 0.5 * SS as f32).round() as i32;
        let left = x - width / 2;
        if raster::is_active() {
            raster::fill_rect(
                left,
                center_y - half_height,
                left + width,
                center_y + half_height,
                colors.separator,
            );
        } else {
            let brush = OwnedBrush(create_brush(colors.separator)?);
            let rect = RECT {
                left,
                top: center_y - half_height,
                right: left + width,
                bottom: center_y + half_height,
            };
            // SAFETY: The brush and DC are live.
            unsafe {
                let _ = FillRect(dc, &rect, brush.0);
            }
        }
    }
    Ok(())
}

fn draw_item(
    dc: HDC,
    item: &ToolbarItem<'_>,
    unit: f32,
    colors: ToolbarColors,
) -> Result<(), WinError> {
    if item.bounds.is_empty() || item.bounds.width() <= 0 || item.bounds.height() <= 0 {
        return Ok(());
    }
    let left = physical_ss(item.bounds.left);
    let top = physical_ss(item.bounds.top);
    let right = physical_ss(item.bounds.right);
    let bottom = physical_ss(item.bounds.bottom);
    let hovered = item.hovered && item.enabled;
    let pressed = item.pressed && hovered;

    let cancel_hover = item.icon == ToolbarIcon::Cancel && hovered;
    let background = if item.enabled {
        if item.primary || item.active {
            Some(if pressed {
                colors.accent_pressed
            } else if hovered {
                colors.accent_hover
            } else {
                colors.accent
            })
        } else if cancel_hover {
            Some(if pressed {
                colors.cancel_pressed
            } else {
                colors.cancel_hover
            })
        } else if pressed {
            Some(colors.button_pressed)
        } else if hovered || item.open {
            Some(colors.button_hover)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(color) = background {
        fill_round_rect_ss(
            dc,
            left,
            top,
            right,
            bottom,
            BUTTON_RADIUS_DIP * unit,
            color,
        )?;
    }

    let icon_color = if !item.enabled {
        colors.icon_disabled
    } else if item.primary || item.active || cancel_hover {
        colors.icon_active
    } else if hovered || pressed || item.open {
        colors.icon_emphasis
    } else {
        colors.icon
    };

    let icon_center = if let Some(label) = item.label {
        draw_labeled_item(dc, label, left, top, right, bottom, unit, icon_color)?
    } else {
        (
            (left as f32 + right as f32) * 0.5,
            (top as f32 + bottom as f32) * 0.5,
        )
    };

    draw_icon(
        dc,
        item.icon,
        icon_center.0,
        icon_center.1,
        ICON_SIZE_DIP * unit,
        unit,
        icon_color,
        item.color,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_labeled_item(
    dc: HDC,
    label: &str,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    unit: f32,
    icon_color: COLORREF,
) -> Result<(f32, f32), WinError> {
    let mut buffer: Vec<u16> = label.encode_utf16().collect();
    if buffer.is_empty() {
        return Ok((
            (left as f32 + right as f32) * 0.5,
            (top as f32 + bottom as f32) * 0.5,
        ));
    }
    let mut measure = RECT::default();
    let format = DRAW_TEXT_FORMAT(DT_CALCRECT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    // SAFETY: The DC has the toolbar font selected and the buffer is valid.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut buffer, &mut measure, format);
    }
    let icon_size = ICON_SIZE_DIP * unit;
    let gap = 3.0 * unit;
    let text_width = (measure.right - measure.left).max(0) as f32;
    let total = icon_size + gap + text_width;
    let available = (right - left) as f32;
    let start = left as f32 + ((available - total) * 0.5).max(0.0);
    let center_y = (top as f32 + bottom as f32) * 0.5;
    let icon_center = (start + icon_size * 0.5, center_y);

    // SAFETY: The DC has the toolbar font selected and colors are per-DC.
    unsafe {
        let _ = SetTextColor(dc, icon_color);
    }
    let mut text_rect = RECT {
        left: (start + icon_size + gap).round() as i32,
        top,
        right,
        bottom,
    };
    let format = DRAW_TEXT_FORMAT(
        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
    );
    // SAFETY: The DC, buffer and rectangle are valid for the call.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut buffer, &mut text_rect, format);
    }
    raster::mark_gdi_dirty();
    Ok(icon_center)
}

fn draw_panel(
    dc: HDC,
    panel: &ToolbarPanel<'_>,
    unit: f32,
    canvas: GradientCanvas,
    colors: ToolbarColors,
) -> Result<(), WinError> {
    if panel.bounds.is_empty() || panel.bounds.width() <= 0 || panel.bounds.height() <= 0 {
        return Ok(());
    }
    let padding = 10.0 * unit;
    let top_padding = 8.0 * unit;
    let title_height = 16.0 * unit;
    let header_left = physical_ss(panel.bounds.left) + padding.round() as i32;
    let header_right = (physical_ss(panel.bounds.right) - padding.round() as i32).max(header_left);
    let header_top = physical_ss(panel.bounds.top) + top_padding.round() as i32;
    let header_bottom = physical_ss(panel.bounds.top) + (top_padding + title_height).round() as i32;
    let mut title: Vec<u16> = panel.title.encode_utf16().collect();
    if !title.is_empty() {
        // SAFETY: The DC has the toolbar font selected.
        unsafe {
            let _ = SetTextColor(dc, colors.text_muted);
        }
        let mut rect = RECT {
            left: header_left,
            top: header_top,
            right: header_right,
            bottom: header_bottom,
        };
        let format = DRAW_TEXT_FORMAT(
            DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
        );
        // SAFETY: The DC, buffer and rectangle are valid for the call.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut title, &mut rect, format);
        }
        raster::mark_gdi_dirty();
    }
    if let Some(value) = panel.value {
        let mut text: Vec<u16> = value.encode_utf16().collect();
        if !text.is_empty() {
            // SAFETY: The DC has the toolbar font selected.
            unsafe {
                let _ = SetTextColor(dc, colors.icon);
            }
            let mut rect = RECT {
                left: header_left,
                top: header_top,
                right: header_right,
                bottom: header_bottom,
            };
            let format = DRAW_TEXT_FORMAT(
                DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
            );
            // SAFETY: The DC, buffer and rectangle are valid for the call.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut text, &mut rect, format);
            }
            raster::mark_gdi_dirty();
        }
    }

    for item in panel.items {
        if item.bounds.is_empty() || item.bounds.width() <= 0 || item.bounds.height() <= 0 {
            continue;
        }
        let left = physical_ss(item.bounds.left);
        let top = physical_ss(item.bounds.top);
        let right = physical_ss(item.bounds.right);
        let bottom = physical_ss(item.bounds.bottom);
        let hovered = item.hovered;
        let pressed = item.pressed && hovered;
        match item.entry {
            ToolbarPanelEntry::Swatch { color } => {
                let cx = (left as f32 + right as f32) * 0.5;
                let cy = (top as f32 + bottom as f32) * 0.5;
                let cell_radius = ((right - left).min(bottom - top) as f32 * 0.5).max(0.0);
                if hovered {
                    let background = if pressed {
                        colors.button_pressed
                    } else {
                        colors.button_hover
                    };
                    fill_ellipse_ss(dc, cx, cy, cell_radius, cell_radius, background)?;
                }
                if item.selected {
                    stroke_ellipse_ss(
                        dc,
                        cx,
                        cy,
                        10.5 * unit,
                        10.5 * unit,
                        colors.accent_hover,
                        (2.0 * unit).round().max(1.0) as i32,
                    )?;
                }
                let swatch = colorref_from_argb(color);
                fill_ellipse_ss(dc, cx, cy, 7.0 * unit, 7.0 * unit, swatch)?;
                stroke_ellipse_ss(
                    dc,
                    cx,
                    cy,
                    7.0 * unit,
                    7.0 * unit,
                    colors.swatch_border,
                    (1.0 * unit).round().max(1.0) as i32,
                )?;
            }
            ToolbarPanelEntry::Stroke { width_dip } => {
                let background = if item.selected {
                    Some(colors.panel_selected_background)
                } else if pressed {
                    Some(colors.button_pressed)
                } else if hovered {
                    Some(colors.button_hover)
                } else {
                    None
                };
                if let Some(background) = background {
                    fill_round_rect_ss(
                        dc,
                        left,
                        top,
                        right,
                        bottom,
                        BUTTON_RADIUS_DIP * unit,
                        background,
                    )?;
                }
                let line_color = if item.selected || hovered || pressed {
                    colors.icon_emphasis
                } else {
                    colors.icon
                };
                let margin = (10.0 * unit).round() as i32;
                let thickness = ((width_dip.max(1) as f32) * unit).round().max(1.0) as i32;
                let center_y = (top + bottom) / 2;
                fill_round_rect_ss(
                    dc,
                    left + margin,
                    center_y - thickness / 2,
                    (right - margin).max(left + margin + 1),
                    center_y - thickness / 2 + thickness,
                    thickness as f32 * 0.5,
                    line_color,
                )?;
            }
        }
    }

    if let Some(picker) = panel.color_picker {
        draw_color_picker(dc, &picker, unit, canvas, colors)?;
    }
    if let Some(slider) = panel.slider {
        draw_slider(dc, &slider, unit, colors)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct GradientCanvas {
    bits: *mut u8,
    ss_width: usize,
    ss_height: usize,
}

fn draw_color_picker(
    dc: HDC,
    picker: &ToolbarColorPicker,
    unit: f32,
    canvas: GradientCanvas,
    colors: ToolbarColors,
) -> Result<(), WinError> {
    let area = picker.area;
    let hue_track = picker.hue_track;
    if area.width() <= 0 || area.height() <= 0 || hue_track.width() <= 0 || hue_track.height() <= 0
    {
        return Ok(());
    }
    let hue = if picker.hue.is_finite() {
        picker.hue.rem_euclid(360.0)
    } else {
        0.0
    };
    let area_left = physical_ss(area.left);
    let area_top = physical_ss(area.top);
    let area_right = physical_ss(area.right);
    let area_bottom = physical_ss(area.bottom);
    let area_radius = 6.0 * unit;
    fill_gradient_rect(
        canvas,
        area_left,
        area_top,
        area_right,
        area_bottom,
        area_radius,
        |saturation, value_down| hsv_to_argb(hue, saturation, 1.0 - value_down),
    );
    let hue_left = physical_ss(hue_track.left);
    let hue_top = physical_ss(hue_track.top);
    let hue_right = physical_ss(hue_track.right);
    let hue_bottom = physical_ss(hue_track.bottom);
    let hue_radius = ((hue_bottom - hue_top) as f32 * 0.5).max(0.0);
    fill_gradient_rect(
        canvas,
        hue_left,
        hue_top,
        hue_right,
        hue_bottom,
        hue_radius,
        |hue_fraction, _| hsv_to_argb(hue_fraction * 360.0, 1.0, 1.0),
    );

    let border_width = unit.round().max(1.0) as i32;
    stroke_round_rect_ss(
        dc,
        area_left,
        area_top,
        area_right,
        area_bottom,
        area_radius,
        colors.picker_border,
        border_width,
    )?;
    stroke_round_rect_ss(
        dc,
        hue_left,
        hue_top,
        hue_right,
        hue_bottom,
        hue_radius,
        colors.picker_border,
        border_width,
    )?;

    let saturation = if picker.saturation.is_finite() {
        picker.saturation.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let value = if picker.value.is_finite() {
        picker.value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let area_width = (area_right - area_left).max(1) as f32;
    let area_height = (area_bottom - area_top).max(1) as f32;
    let marker_x = area_left as f32 + area_width * saturation;
    let marker_y = area_top as f32 + area_height * (1.0 - value);
    let marker_radius = if picker.area_pressed {
        6.5
    } else if picker.area_hovered {
        6.25
    } else {
        6.0
    };
    let shadow_width_dip = if picker.area_pressed { 3.0 } else { 2.5 };
    let ring_width_dip = if picker.area_pressed { 1.75 } else { 1.5 };
    stroke_ellipse_ss(
        dc,
        marker_x,
        marker_y,
        marker_radius * unit,
        marker_radius * unit,
        colors.picker_marker_shadow,
        (shadow_width_dip * unit).round().max(1.0) as i32,
    )?;
    stroke_ellipse_ss(
        dc,
        marker_x,
        marker_y,
        marker_radius * unit,
        marker_radius * unit,
        colors.icon_active,
        (ring_width_dip * unit).round().max(1.0) as i32,
    )?;

    let hue_fraction = (hue / 360.0).clamp(0.0, 1.0);
    let hue_x = hue_left as f32 + (hue_right - hue_left) as f32 * hue_fraction;
    let hue_center_y = (hue_top + hue_bottom) as f32 * 0.5;
    let outer_half_width = if picker.hue_pressed {
        4.0 * unit
    } else if picker.hue_hovered {
        3.75 * unit
    } else {
        3.5 * unit
    };
    let outer_half_height = (hue_bottom - hue_top) as f32 * 0.5 + 3.0 * unit;
    fill_round_rect_ss(
        dc,
        (hue_x - outer_half_width).round() as i32,
        (hue_center_y - outer_half_height).round() as i32,
        (hue_x + outer_half_width).round() as i32,
        (hue_center_y + outer_half_height).round() as i32,
        outer_half_width,
        colors.picker_marker_shadow,
    )?;
    let inner_half_width = if picker.hue_pressed {
        2.0 * unit
    } else {
        1.5 * unit
    };
    let inner_half_height = (outer_half_height - 1.5 * unit).max(1.0);
    fill_round_rect_ss(
        dc,
        (hue_x - inner_half_width).round() as i32,
        (hue_center_y - inner_half_height).round() as i32,
        (hue_x + inner_half_width).round() as i32,
        (hue_center_y + inner_half_height).round() as i32,
        inner_half_width,
        colors.icon_active,
    )?;
    Ok(())
}

fn fill_gradient_rect(
    canvas: GradientCanvas,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius_px: f32,
    mut color_at: impl FnMut(f32, f32) -> u32,
) {
    let left = left.clamp(0, canvas.ss_width as i32);
    let top = top.clamp(0, canvas.ss_height as i32);
    let right = right.clamp(left, canvas.ss_width as i32);
    let bottom = bottom.clamp(top, canvas.ss_height as i32);
    if right <= left || bottom <= top {
        return;
    }
    let width = (right - left) as f32;
    let height = (bottom - top) as f32;
    let byte_count = canvas
        .ss_width
        .saturating_mul(canvas.ss_height)
        .saturating_mul(4);
    // Flush batched GDI drawing before writing the DIB directly.
    raster::flush_before_direct();
    // SAFETY: The DIB owns `ss_width * ss_height` 32-bit top-down pixels and stays
    // alive for the duration of this call; painting is synchronous on the render thread.
    let pixels = unsafe { std::slice::from_raw_parts_mut(canvas.bits, byte_count) };
    for y in top..bottom {
        let value_down = (y as f32 + 0.5 - top as f32) / height;
        let row = y as usize * canvas.ss_width;
        for x in left..right {
            if !inside_round_rect(
                x as f32 + 0.5,
                y as f32 + 0.5,
                left as f32,
                top as f32,
                right as f32,
                bottom as f32,
                radius_px,
            ) {
                continue;
            }
            let fraction = (x as f32 + 0.5 - left as f32) / width;
            let color = color_at(fraction, value_down);
            let red = ((color >> 16) & 0xFF) as u8;
            let green = ((color >> 8) & 0xFF) as u8;
            let blue = (color & 0xFF) as u8;
            let offset = (row + x as usize) * 4;
            pixels[offset] = blue;
            pixels[offset + 1] = green;
            pixels[offset + 2] = red;
            pixels[offset + 3] = 255;
        }
    }
}

fn inside_round_rect(
    x: f32,
    y: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> bool {
    if x < left || x >= right || y < top || y >= bottom {
        return false;
    }
    let radius = radius
        .min((right - left) * 0.5)
        .min((bottom - top) * 0.5)
        .max(0.0);
    let center_x = x.clamp(left + radius, right - radius);
    let center_y = y.clamp(top + radius, bottom - radius);
    let dx = x - center_x;
    let dy = y - center_y;
    dx * dx + dy * dy <= radius * radius
}

/// Converts HSV components (hue in degrees, saturation/value in `0.0..=1.0`)
/// into opaque `0xAARRGGBB`.
pub fn hsv_to_argb(hue: f32, saturation: f32, value: f32) -> u32 {
    let hue = if hue.is_finite() {
        hue.rem_euclid(360.0)
    } else {
        0.0
    };
    let saturation = if saturation.is_finite() {
        saturation.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let value = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let chroma = value * saturation;
    let sector = (hue / 60.0) as i32 % 6;
    let x = chroma * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let (red, green, blue) = match sector {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let match_component = value - chroma;
    let channel =
        |component: f32| (((component + match_component) * 255.0).round()).clamp(0.0, 255.0) as u32;
    0xFF00_0000 | (channel(red) << 16) | (channel(green) << 8) | channel(blue)
}

fn draw_slider(
    dc: HDC,
    slider: &ToolbarSlider,
    unit: f32,
    colors: ToolbarColors,
) -> Result<(), WinError> {
    let track = slider.track;
    if track.width() <= 0 || track.height() <= 0 {
        return Ok(());
    }
    let left = physical_ss(track.left) as f32;
    let right = physical_ss(track.right) as f32;
    let center_y = (physical_ss(track.top) + physical_ss(track.bottom)) as f32 * 0.5;
    let fraction = if slider.fraction.is_finite() {
        slider.fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let thumb_x = left + (right - left) * fraction;
    let track_half_height = (2.5 * unit).max(1.0);
    let track_top = (center_y - track_half_height).round() as i32;
    let track_bottom = (center_y + track_half_height).round() as i32;
    let left_px = left.round() as i32;
    let right_px = right.round() as i32;
    fill_round_rect_ss(
        dc,
        left_px,
        track_top,
        right_px,
        track_bottom,
        track_half_height,
        colors.slider_track,
    )?;
    let fill_right = thumb_x.round() as i32;
    if fill_right > left_px {
        fill_round_rect_ss(
            dc,
            left_px,
            track_top,
            fill_right,
            track_bottom,
            track_half_height,
            colors.accent,
        )?;
    }
    let thumb_radius = 6.5 * unit;
    let border_color = if slider.pressed {
        colors.accent_pressed
    } else if slider.hovered {
        colors.accent_hover
    } else {
        colors.accent
    };
    fill_ellipse_ss(
        dc,
        thumb_x,
        center_y,
        thumb_radius,
        thumb_radius,
        colors.icon_active,
    )?;
    stroke_ellipse_ss(
        dc,
        thumb_x,
        center_y,
        thumb_radius,
        thumb_radius,
        border_color,
        (2.0 * unit).round().max(1.0) as i32,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_icon(
    dc: HDC,
    icon: ToolbarIcon,
    cx: f32,
    cy: f32,
    icon_size: f32,
    unit: f32,
    color: COLORREF,
    swatch: Option<u32>,
) -> Result<(), WinError> {
    let painter = IconPainter {
        dc,
        cx,
        cy,
        scale: icon_size / 24.0,
        color,
        stroke_px: (ICON_STROKE_DIP * unit).round().max(1.5) as i32,
    };
    match icon {
        ToolbarIcon::Selection => painter.fill_polygon(&[
            (7.0, 3.5),
            (7.0, 19.5),
            (11.2, 15.4),
            (13.9, 20.5),
            (16.4, 19.3),
            (13.7, 14.4),
            (18.7, 14.4),
        ])?,
        ToolbarIcon::Rectangle => painter.polyline(
            &[(4.5, 6.0), (19.5, 6.0), (19.5, 18.0), (4.5, 18.0)],
            true,
            1.0,
        )?,
        ToolbarIcon::Ellipse => painter.ellipse_outline(12.0, 12.0, 8.0, 6.6, 1.0)?,
        ToolbarIcon::Line => painter.polyline(&[(5.0, 18.0), (19.0, 6.0)], false, 1.0)?,
        ToolbarIcon::Arrow => {
            painter.polyline(&[(4.5, 19.0), (18.5, 5.5)], false, 1.0)?;
            painter.polyline(&[(10.5, 5.5), (18.5, 5.5), (18.5, 13.5)], false, 1.0)?;
        }
        ToolbarIcon::Pen => {
            let mut points = Vec::with_capacity(33);
            for step in 0..=32 {
                let t = step as f32 / 32.0;
                let x = 4.0 + 16.0 * t;
                let y = 12.0 + (std::f32::consts::TAU * 2.0 * t).sin() * 4.2;
                points.push((x, y));
            }
            painter.polyline(&points, false, 1.0)?;
        }
        ToolbarIcon::Text => {
            // A simple "T": top bar and stem.
            painter.polyline(&[(5.0, 6.0), (19.0, 6.0)], false, 1.0)?;
            painter.polyline(&[(12.0, 6.0), (12.0, 19.0)], false, 1.0)?;
        }
        ToolbarIcon::Highlighter => {
            painter.fill_polygon(&[
                (8.5, 11.5),
                (5.6, 14.4),
                (4.8, 19.6),
                (10.0, 18.8),
                (12.5, 15.5),
            ])?;
            painter.polyline(
                &[(15.5, 4.5), (19.5, 8.5), (12.5, 15.5), (8.5, 11.5)],
                true,
                1.0,
            )?;
        }
        ToolbarIcon::Mosaic => {
            let origin = 4.0f32;
            let span = 16.0f32;
            let gap = 1.5f32;
            let cell = (span - gap * 2.0) / 3.0;
            for row in 0..3 {
                for column in 0..3 {
                    let x = origin + column as f32 * (cell + gap);
                    let y = origin + row as f32 * (cell + gap);
                    if (row + column) % 2 == 0 {
                        painter.fill_rect(x, y, cell, cell)?;
                    } else {
                        painter.polyline(
                            &[(x, y), (x + cell, y), (x + cell, y + cell), (x, y + cell)],
                            true,
                            0.55,
                        )?;
                    }
                }
            }
        }
        ToolbarIcon::Color => {
            let swatch = colorref_from_argb(swatch.unwrap_or(0xFF111111));
            painter.ellipse_filled_color(12.0, 11.5, 6.2, 6.2, swatch)?;
            painter.ellipse_outline_colored(
                12.0,
                11.5,
                6.2,
                6.2,
                color,
                (1.5 * unit).round().max(1.0) as i32,
            )?;
        }
        ToolbarIcon::StrokeWidth => {
            let widths = [1.4f32, 2.4, 3.5];
            let ys = [6.5f32, 12.0, 17.5];
            for (index, y) in ys.into_iter().enumerate() {
                let width_px = (widths[index] * unit).round().max(1.0) as i32;
                painter.fixed_line(5.0, y, 19.0, y, width_px)?;
            }
        }
        ToolbarIcon::Undo => {
            painter.bezier(&[(4.5, 9.0), (12.0, 9.0), (17.5, 10.5), (17.5, 17.5)], 1.0)?;
            painter.polyline(&[(8.5, 5.0), (4.5, 9.0), (8.5, 13.0)], false, 1.0)?;
        }
        ToolbarIcon::Redo => {
            painter.bezier(&[(19.5, 9.0), (12.0, 9.0), (6.5, 10.5), (6.5, 17.5)], 1.0)?;
            painter.polyline(&[(15.5, 5.0), (19.5, 9.0), (15.5, 13.0)], false, 1.0)?;
        }
        ToolbarIcon::Delete => {
            painter.polyline(&[(5.0, 7.0), (19.0, 7.0)], false, 1.0)?;
            painter.polyline(
                &[(9.0, 7.0), (9.0, 4.5), (15.0, 4.5), (15.0, 7.0)],
                false,
                1.0,
            )?;
            painter.polyline(
                &[(6.5, 7.0), (7.5, 20.0), (16.5, 20.0), (17.5, 7.0)],
                false,
                1.0,
            )?;
            painter.polyline(&[(10.0, 10.5), (10.5, 16.5)], false, 0.8)?;
            painter.polyline(&[(14.0, 10.5), (13.5, 16.5)], false, 0.8)?;
        }
        ToolbarIcon::Copy => {
            painter.polyline(&[(8.5, 4.5), (19.0, 4.5), (19.0, 15.0)], false, 1.0)?;
            painter.polyline(
                &[
                    (15.5, 8.5),
                    (5.0, 8.5),
                    (5.0, 19.5),
                    (15.5, 19.5),
                    (15.5, 8.5),
                ],
                false,
                1.0,
            )?;
        }
        ToolbarIcon::Pin => {
            painter.polyline(
                &[
                    (8.0, 4.5),
                    (16.0, 4.5),
                    (14.5, 9.5),
                    (17.5, 13.0),
                    (6.5, 13.0),
                    (9.5, 9.5),
                    (8.0, 4.5),
                ],
                true,
                0.9,
            )?;
            painter.polyline(&[(12.0, 13.0), (12.0, 20.0)], false, 1.0)?;
        }
        ToolbarIcon::Save => {
            painter.polyline(
                &[
                    (4.5, 5.0),
                    (15.5, 5.0),
                    (19.5, 9.0),
                    (19.5, 19.5),
                    (4.5, 19.5),
                ],
                true,
                1.0,
            )?;
            painter.polyline(
                &[(8.0, 5.0), (8.0, 10.5), (13.5, 10.5), (13.5, 5.0)],
                false,
                0.8,
            )?;
            painter.polyline(
                &[(7.5, 19.5), (7.5, 14.0), (16.5, 14.0), (16.5, 19.5)],
                false,
                0.8,
            )?;
        }
        ToolbarIcon::Cancel => {
            painter.polyline(&[(6.0, 6.0), (18.0, 18.0)], false, 1.0)?;
            painter.polyline(&[(18.0, 6.0), (6.0, 18.0)], false, 1.0)?;
        }
    }
    Ok(())
}

struct IconPainter {
    dc: HDC,
    cx: f32,
    cy: f32,
    scale: f32,
    color: COLORREF,
    stroke_px: i32,
}

impl IconPainter {
    fn map(&self, x: f32, y: f32) -> POINT {
        POINT {
            x: (self.cx + (x - 12.0) * self.scale).round() as i32,
            y: (self.cy + (y - 12.0) * self.scale).round() as i32,
        }
    }

    fn map_points(&self, points: &[(f32, f32)]) -> Vec<POINT> {
        points.iter().map(|(x, y)| self.map(*x, *y)).collect()
    }

    fn polyline(
        &self,
        points: &[(f32, f32)],
        closed: bool,
        width_scale: f32,
    ) -> Result<(), WinError> {
        if points.len() < 2 {
            return Ok(());
        }
        let mapped = self.map_points(points);
        let width = ((self.stroke_px as f32) * width_scale).round().max(1.0) as i32;
        if raster::is_active() {
            let mut raster_points: Vec<(i32, i32)> =
                mapped.iter().map(|point| (point.x, point.y)).collect();
            if closed && let Some(first) = raster_points.first().copied() {
                raster_points.push(first);
            }
            raster::stroke_polyline(&raster_points, width, self.color);
            return Ok(());
        }
        let pen = OwnedPen(create_pen(self.color, width)?);
        let _pen_guard = SelectedObject::select(self.dc, pen.0.into(), "SelectObject(icon pen)")?;
        if closed {
            let null_brush = get_stock_object(NULL_BRUSH);
            let _brush_guard =
                SelectedObject::select(self.dc, null_brush, "SelectObject(NULL_BRUSH)")?;
            // SAFETY: The DC and mapped points are valid.
            unsafe {
                let _ = Polygon(self.dc, &mapped);
            }
        } else {
            // SAFETY: The DC and mapped points are valid.
            unsafe {
                let _ = Polyline(self.dc, &mapped);
            }
        }
        Ok(())
    }

    fn fill_polygon(&self, points: &[(f32, f32)]) -> Result<(), WinError> {
        if points.len() < 3 {
            return Ok(());
        }
        let mapped = self.map_points(points);
        if raster::is_active() {
            let raster_points: Vec<(i32, i32)> =
                mapped.iter().map(|point| (point.x, point.y)).collect();
            raster::fill_polygon(&raster_points, self.color);
            return Ok(());
        }
        let brush = OwnedBrush(create_brush(self.color)?);
        let _brush_guard =
            SelectedObject::select(self.dc, brush.0.into(), "SelectObject(icon brush)")?;
        let null_pen = get_stock_object(NULL_PEN);
        let _pen_guard = SelectedObject::select(self.dc, null_pen, "SelectObject(NULL_PEN)")?;
        // SAFETY: The DC, brush and mapped points are valid.
        unsafe {
            let _ = Polygon(self.dc, &mapped);
        }
        Ok(())
    }

    fn fill_rect(&self, x: f32, y: f32, width: f32, height: f32) -> Result<(), WinError> {
        let top_left = self.map(x, y);
        let bottom_right = self.map(x + width, y + height);
        if raster::is_active() {
            raster::fill_rect(
                top_left.x,
                top_left.y,
                bottom_right.x,
                bottom_right.y,
                self.color,
            );
            return Ok(());
        }
        let rect = RECT {
            left: top_left.x,
            top: top_left.y,
            right: bottom_right.x,
            bottom: bottom_right.y,
        };
        let brush = OwnedBrush(create_brush(self.color)?);
        // SAFETY: The DC and brush are live.
        unsafe {
            let _ = FillRect(self.dc, &rect, brush.0);
        }
        Ok(())
    }

    fn ellipse_outline(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        width_scale: f32,
    ) -> Result<(), WinError> {
        let width = ((self.stroke_px as f32) * width_scale).round().max(1.0) as i32;
        self.ellipse_outline_colored(cx, cy, rx, ry, self.color, width)
    }

    fn ellipse_outline_colored(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        color: COLORREF,
        width_px: i32,
    ) -> Result<(), WinError> {
        let center = self.map(cx, cy);
        let rx_px = rx * self.scale;
        let ry_px = ry * self.scale;
        if raster::is_active() {
            raster::stroke_ellipse(
                center.x as f32,
                center.y as f32,
                rx_px,
                ry_px,
                width_px,
                color,
            );
            return Ok(());
        }
        let pen = OwnedPen(create_pen(color, width_px)?);
        let _pen_guard = SelectedObject::select(self.dc, pen.0.into(), "SelectObject(icon pen)")?;
        let null_brush = get_stock_object(NULL_BRUSH);
        let _brush_guard = SelectedObject::select(self.dc, null_brush, "SelectObject(NULL_BRUSH)")?;
        // SAFETY: The DC and pen are live.
        unsafe {
            let _ = Ellipse(
                self.dc,
                (center.x as f32 - rx_px).round() as i32,
                (center.y as f32 - ry_px).round() as i32,
                (center.x as f32 + rx_px).round() as i32,
                (center.y as f32 + ry_px).round() as i32,
            );
        }
        Ok(())
    }

    fn ellipse_filled_color(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        color: COLORREF,
    ) -> Result<(), WinError> {
        let center = self.map(cx, cy);
        let rx_px = rx * self.scale;
        let ry_px = ry * self.scale;
        if raster::is_active() {
            raster::fill_ellipse(center.x as f32, center.y as f32, rx_px, ry_px, color);
            return Ok(());
        }
        let brush = OwnedBrush(create_brush(color)?);
        let _brush_guard =
            SelectedObject::select(self.dc, brush.0.into(), "SelectObject(icon brush)")?;
        let null_pen = get_stock_object(NULL_PEN);
        let _pen_guard = SelectedObject::select(self.dc, null_pen, "SelectObject(NULL_PEN)")?;
        // SAFETY: The DC and brush are live.
        unsafe {
            let _ = Ellipse(
                self.dc,
                (center.x as f32 - rx_px).round() as i32,
                (center.y as f32 - ry_px).round() as i32,
                (center.x as f32 + rx_px).round() as i32,
                (center.y as f32 + ry_px).round() as i32,
            );
        }
        Ok(())
    }

    fn fixed_line(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width_px: i32,
    ) -> Result<(), WinError> {
        let points = [self.map(x1, y1), self.map(x2, y2)];
        if raster::is_active() {
            raster::stroke_polyline(
                &[(points[0].x, points[0].y), (points[1].x, points[1].y)],
                width_px,
                self.color,
            );
            return Ok(());
        }
        let pen = OwnedPen(create_pen(self.color, width_px)?);
        let _pen_guard = SelectedObject::select(self.dc, pen.0.into(), "SelectObject(icon pen)")?;
        // SAFETY: The DC and pen are live.
        unsafe {
            let _ = Polyline(self.dc, &points);
        }
        Ok(())
    }

    fn bezier(&self, points: &[(f32, f32); 4], width_scale: f32) -> Result<(), WinError> {
        let mapped = [
            self.map(points[0].0, points[0].1),
            self.map(points[1].0, points[1].1),
            self.map(points[2].0, points[2].1),
            self.map(points[3].0, points[3].1),
        ];
        let width = ((self.stroke_px as f32) * width_scale).round().max(1.0) as i32;
        if raster::is_active() {
            let mut points = Vec::with_capacity(33);
            for step in 0..=32 {
                let t = step as f32 / 32.0;
                let inv = 1.0 - t;
                let x = inv.powi(3) * mapped[0].x as f32
                    + 3.0 * inv.powi(2) * t * mapped[1].x as f32
                    + 3.0 * inv * t.powi(2) * mapped[2].x as f32
                    + t.powi(3) * mapped[3].x as f32;
                let y = inv.powi(3) * mapped[0].y as f32
                    + 3.0 * inv.powi(2) * t * mapped[1].y as f32
                    + 3.0 * inv * t.powi(2) * mapped[2].y as f32
                    + t.powi(3) * mapped[3].y as f32;
                points.push((x.round() as i32, y.round() as i32));
            }
            raster::stroke_polyline(&points, width, self.color);
            return Ok(());
        }
        let pen = OwnedPen(create_pen(self.color, width)?);
        let _pen_guard = SelectedObject::select(self.dc, pen.0.into(), "SelectObject(icon pen)")?;
        // SAFETY: The DC and pen are live.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::PolyBezier(self.dc, &mapped);
        }
        Ok(())
    }
}

fn fill_round_rect_ss(
    dc: HDC,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: f32,
    color: COLORREF,
) -> Result<(), WinError> {
    if right <= left || bottom <= top {
        return Ok(());
    }
    if raster::is_active() {
        raster::fill_round_rect(left, top, right, bottom, radius, color);
        return Ok(());
    }
    let brush = OwnedBrush(create_brush(color)?);
    let _brush_guard = SelectedObject::select(dc, brush.0.into(), "SelectObject(fill brush)")?;
    let null_pen = get_stock_object(NULL_PEN);
    let _pen_guard = SelectedObject::select(dc, null_pen, "SelectObject(NULL_PEN)")?;
    let radius = radius
        .min((right - left) as f32 * 0.5)
        .min((bottom - top) as f32 * 0.5)
        .round()
        .max(0.0) as i32;
    // SAFETY: The DC and brush are live.
    unsafe {
        let _ = RoundRect(dc, left, top, right, bottom, radius * 2, radius * 2);
    }
    Ok(())
}

fn fill_ellipse_ss(
    dc: HDC,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    color: COLORREF,
) -> Result<(), WinError> {
    if raster::is_active() {
        raster::fill_ellipse(cx, cy, rx, ry, color);
        return Ok(());
    }
    let brush = OwnedBrush(create_brush(color)?);
    let _brush_guard = SelectedObject::select(dc, brush.0.into(), "SelectObject(fill brush)")?;
    let null_pen = get_stock_object(NULL_PEN);
    let _pen_guard = SelectedObject::select(dc, null_pen, "SelectObject(NULL_PEN)")?;
    // SAFETY: The DC and brush are live.
    unsafe {
        let _ = Ellipse(
            dc,
            (cx - rx).round() as i32,
            (cy - ry).round() as i32,
            (cx + rx).round() as i32,
            (cy + ry).round() as i32,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stroke_round_rect_ss(
    dc: HDC,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: f32,
    color: COLORREF,
    width_px: i32,
) -> Result<(), WinError> {
    if right <= left || bottom <= top {
        return Ok(());
    }
    if raster::is_active() {
        raster::stroke_round_rect(left, top, right, bottom, radius, width_px, color);
        return Ok(());
    }
    let pen = OwnedPen(create_pen(color, width_px)?);
    let _pen_guard = SelectedObject::select(dc, pen.0.into(), "SelectObject(outline pen)")?;
    let null_brush = get_stock_object(NULL_BRUSH);
    let _brush_guard = SelectedObject::select(dc, null_brush, "SelectObject(NULL_BRUSH)")?;
    let radius = radius
        .min((right - left) as f32 * 0.5)
        .min((bottom - top) as f32 * 0.5)
        .round()
        .max(0.0) as i32;
    // SAFETY: The DC and pen are live.
    unsafe {
        let _ = RoundRect(dc, left, top, right, bottom, radius * 2, radius * 2);
    }
    Ok(())
}

fn stroke_ellipse_ss(
    dc: HDC,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    color: COLORREF,
    width_px: i32,
) -> Result<(), WinError> {
    if raster::is_active() {
        raster::stroke_ellipse(cx, cy, rx, ry, width_px, color);
        return Ok(());
    }
    let pen = OwnedPen(create_pen(color, width_px)?);
    let _pen_guard = SelectedObject::select(dc, pen.0.into(), "SelectObject(ring pen)")?;
    let null_brush = get_stock_object(NULL_BRUSH);
    let _brush_guard = SelectedObject::select(dc, null_brush, "SelectObject(NULL_BRUSH)")?;
    // SAFETY: The DC and pen are live.
    unsafe {
        let _ = Ellipse(
            dc,
            (cx - rx).round() as i32,
            (cy - ry).round() as i32,
            (cx + rx).round() as i32,
            (cy + ry).round() as i32,
        );
    }
    Ok(())
}

fn create_brush(color: COLORREF) -> Result<HBRUSH, WinError> {
    // SAFETY: CreateSolidBrush has no preconditions beyond process state.
    let brush = unsafe { CreateSolidBrush(color) };
    if is_invalid_gdi_handle(HGDIOBJ(brush.0)) {
        return Err(WinError::last_os_error("CreateSolidBrush(toolbar)"));
    }
    Ok(brush)
}

fn create_pen(color: COLORREF, width_px: i32) -> Result<HPEN, WinError> {
    let log_brush = LOGBRUSH {
        lbStyle: BS_SOLID,
        lbColor: color,
        lbHatch: 0,
    };
    let style = PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_ROUND;
    // SAFETY: The log brush is valid for the lifetime of the call.
    let pen = unsafe { ExtCreatePen(style, width_px.max(1) as u32, &log_brush, None) };
    if is_invalid_gdi_handle(HGDIOBJ(pen.0)) {
        return Err(WinError::last_os_error("ExtCreatePen(toolbar)"));
    }
    Ok(pen)
}

fn get_stock_object(flag: windows::Win32::Graphics::Gdi::GET_STOCK_OBJECT_FLAGS) -> HGDIOBJ {
    // SAFETY: Stock objects are process-wide and never deleted by the caller.
    unsafe { GetStockObject(flag) }
}

fn is_invalid_gdi_handle(handle: HGDIOBJ) -> bool {
    handle.0.is_null() || handle.0 == (-1isize as *mut c_void)
}

fn physical_ss(value: i32) -> i32 {
    value.saturating_mul(SS)
}

fn colorref_from_argb(color: u32) -> COLORREF {
    let red = (color >> 16) & 0xFF;
    let green = (color >> 8) & 0xFF;
    let blue = color & 0xFF;
    COLORREF(red | (green << 8) | (blue << 16))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(width: u32, height: u32) -> ToolbarSurface<'static> {
        ToolbarSurface {
            width,
            height,
            dpi: 96,
            theme: Theme::Dark,
            row: RectI::new(0, 0, width as i32, height as i32),
            items: &[],
            panel: None,
        }
    }

    #[test]
    fn renders_premultiplied_alpha_with_transparent_rounded_corners() {
        let items = [ToolbarItem {
            bounds: RectI::new(6, 6, 38, 38),
            icon: ToolbarIcon::Rectangle,
            label: None,
            active: true,
            enabled: true,
            hovered: false,
            pressed: false,
            open: false,
            primary: false,
            starts_group: false,
            color: None,
        }];
        let mut surface = sample(64, 44);
        surface.row = RectI::new(0, 0, 64, 44);
        surface.items = &items;
        let image = render_toolbar(&surface).expect("render toolbar");
        assert_eq!(image.width(), 64);
        assert_eq!(image.height(), 44);
        let pixel = |x: usize, y: usize| {
            let offset = (y * 64 + x) * 4;
            &image.data()[offset..offset + 4]
        };
        assert_eq!(pixel(0, 0)[3], 0, "rounded corner must be transparent");
        let center = pixel(32, 22);
        assert!(center[3] > 200, "card interior alpha = {}", center[3]);
        assert!(
            image
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]),
            "premultiplied channels must not exceed alpha"
        );
        assert!(
            image
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] != px[1] || px[1] != px[2]),
            "the colored active button must be visible"
        );
    }

    #[test]
    fn renders_a_style_panel_in_the_same_surface() {
        let items = [ToolbarItem {
            bounds: RectI::new(6, 6, 38, 38),
            icon: ToolbarIcon::Color,
            label: None,
            active: false,
            enabled: true,
            hovered: true,
            pressed: false,
            open: true,
            primary: false,
            starts_group: false,
            color: Some(0xFFFF3B30),
        }];
        let panel_items = [
            ToolbarPanelItem {
                bounds: RectI::new(10, 48, 38, 76),
                entry: ToolbarPanelEntry::Swatch { color: 0xFFFF3B30 },
                selected: true,
                hovered: false,
                pressed: false,
            },
            ToolbarPanelItem {
                bounds: RectI::new(40, 48, 68, 76),
                entry: ToolbarPanelEntry::Swatch { color: 0xFF0A84FF },
                selected: false,
                hovered: true,
                pressed: false,
            },
        ];
        let panel = ToolbarPanel {
            bounds: RectI::new(0, 48, 84, 112),
            title: "颜色",
            value: None,
            items: &panel_items,
            slider: None,
            color_picker: None,
        };
        let surface = ToolbarSurface {
            width: 84,
            height: 112,
            dpi: 96,
            theme: Theme::Dark,
            row: RectI::new(0, 0, 84, 44),
            items: &items,
            panel: Some(panel),
        };
        let image = render_toolbar(&surface).expect("render panel");
        let pixel = |x: usize, y: usize| {
            let offset = (y * 84 + x) * 4;
            &image.data()[offset..offset + 4]
        };
        assert_eq!(pixel(0, 0)[3], 0);
        assert!(pixel(42, 22)[3] > 200);
        assert!(pixel(24, 62)[3] > 200, "panel swatch area must be visible");
        assert_eq!(pixel(42, 46)[3], 0, "gap between cards must stay clear");
    }

    #[test]
    fn renders_stroke_presets_above_the_slider_in_the_same_surface() {
        let items = [ToolbarItem {
            bounds: RectI::new(6, 6, 44, 38),
            icon: ToolbarIcon::StrokeWidth,
            label: None,
            active: false,
            enabled: true,
            hovered: false,
            pressed: false,
            open: true,
            primary: false,
            starts_group: false,
            color: None,
        }];
        let widths = [2, 3, 5, 8];
        let panel_items: Vec<ToolbarPanelItem> = widths
            .iter()
            .enumerate()
            .map(|(index, width_dip)| {
                let left = 10 + 72 * index as i32;
                ToolbarPanelItem {
                    bounds: RectI::new(left, 76, left + 64, 104),
                    entry: ToolbarPanelEntry::Stroke {
                        width_dip: *width_dip,
                    },
                    selected: *width_dip == 8,
                    hovered: false,
                    pressed: false,
                }
            })
            .collect();
        let panel = ToolbarPanel {
            bounds: RectI::new(0, 48, 300, 152),
            title: "线条粗细",
            value: Some("8 px"),
            items: &panel_items,
            slider: Some(ToolbarSlider {
                track: RectI::new(19, 116, 281, 144),
                fraction: 0.5,
                hovered: true,
                pressed: false,
            }),
            color_picker: None,
        };
        let surface = ToolbarSurface {
            width: 300,
            height: 152,
            dpi: 96,
            theme: Theme::Dark,
            row: RectI::new(0, 0, 300, 44),
            items: &items,
            panel: Some(panel),
        };
        let image = render_toolbar(&surface).expect("render stroke panel");
        let pixel = |x: usize, y: usize| {
            let offset = (y * 300 + x) * 4;
            &image.data()[offset..offset + 4]
        };
        assert_eq!(pixel(0, 0)[3], 0);
        assert!(pixel(150, 22)[3] > 200);
        let stroke = pixel(258, 90);
        assert!(
            stroke[0] > 200 && stroke[1] > 200 && stroke[2] > 200,
            "selected stroke preview should be bright, got {stroke:?}"
        );
        let filled = pixel(50, 130);
        assert!(filled[3] > 200, "slider track must be visible");
        assert!(
            filled[0] > filled[2],
            "filled slider track should use the accent color, got {filled:?}"
        );
        let thumb = pixel(150, 130);
        assert!(
            thumb[0] > 200 && thumb[1] > 200 && thumb[2] > 200,
            "thumb center should be a bright disc, got {thumb:?}"
        );
    }

    #[test]
    fn renders_the_color_picker_gradients_in_the_same_surface() {
        let items = [ToolbarItem {
            bounds: RectI::new(6, 6, 38, 38),
            icon: ToolbarIcon::Color,
            label: None,
            active: false,
            enabled: true,
            hovered: false,
            pressed: false,
            open: true,
            primary: false,
            starts_group: false,
            color: Some(0xFFFF3B30),
        }];
        let presets = [0xFFFF3B30, 0xFFFFCC00, 0xFF34C759, 0xFF0A84FF, 0xFF111111];
        let panel_items: Vec<ToolbarPanelItem> = presets
            .iter()
            .enumerate()
            .map(|(index, color)| {
                let left = 10 + 32 * index as i32;
                ToolbarPanelItem {
                    bounds: RectI::new(left, 76, left + 26, 102),
                    entry: ToolbarPanelEntry::Swatch { color: *color },
                    selected: index == 0,
                    hovered: false,
                    pressed: false,
                }
            })
            .collect();
        let panel = ToolbarPanel {
            bounds: RectI::new(0, 48, 300, 262),
            title: "颜色",
            value: Some("#FF3B30"),
            items: &panel_items,
            slider: None,
            color_picker: Some(ToolbarColorPicker {
                area: RectI::new(10, 112, 290, 232),
                hue_track: RectI::new(10, 240, 290, 254),
                hue: 0.0,
                saturation: 0.5,
                value: 0.5,
                area_hovered: false,
                area_pressed: false,
                hue_hovered: false,
                hue_pressed: false,
            }),
        };
        let surface = ToolbarSurface {
            width: 300,
            height: 262,
            dpi: 96,
            theme: Theme::Dark,
            row: RectI::new(0, 0, 300, 44),
            items: &items,
            panel: Some(panel),
        };
        let image = render_toolbar(&surface).expect("render color panel");
        let pixel = |x: usize, y: usize| {
            let offset = (y * 300 + x) * 4;
            &image.data()[offset..offset + 4]
        };
        assert_eq!(pixel(0, 0)[3], 0);
        assert!(pixel(150, 22)[3] > 200);
        let top_left = pixel(16, 118);
        assert!(
            top_left[0] > 150 && top_left[1] > 150 && top_left[2] > 150,
            "saturation/value top-left should be near white, got {top_left:?}"
        );
        let top_right = pixel(284, 116);
        assert!(
            top_right[2] > 180 && top_right[0] < 90 && top_right[1] < 90,
            "pure red hue should dominate the top-right corner, got {top_right:?}"
        );
        let bottom_right = pixel(284, 228);
        assert!(
            bottom_right[3] > 200
                && bottom_right[0] < 90
                && bottom_right[1] < 90
                && bottom_right[2] < 90,
            "bottom edge should fade to near black, got {bottom_right:?}"
        );
        let hue_mid = pixel(150, 247);
        assert!(
            hue_mid[0] > 150 && hue_mid[1] > 150 && hue_mid[2] < 110,
            "hue midpoint should be cyan, got {hue_mid:?}"
        );
        let hue_left = pixel(18, 247);
        assert!(
            hue_left[2] > 180 && hue_left[0] < 110,
            "left edge of the hue strip should be red, got {hue_left:?}"
        );
    }

    #[test]
    fn light_theme_renders_light_card_and_dark_icons() {
        let items = [
            ToolbarItem {
                bounds: RectI::new(6, 6, 38, 38),
                icon: ToolbarIcon::Rectangle,
                label: None,
                active: false,
                enabled: true,
                hovered: false,
                pressed: false,
                open: false,
                primary: false,
                starts_group: false,
                color: None,
            },
            ToolbarItem {
                bounds: RectI::new(42, 6, 74, 38),
                icon: ToolbarIcon::Save,
                label: None,
                active: false,
                enabled: true,
                hovered: false,
                pressed: false,
                open: false,
                primary: false,
                starts_group: true,
                color: None,
            },
        ];
        let mut surface = sample(80, 44);
        surface.theme = Theme::Light;
        surface.items = &items;
        let image = render_toolbar(&surface).expect("render light toolbar");
        let pixel = |x: usize, y: usize| {
            let offset = (y * 80 + x) * 4;
            &image.data()[offset..offset + 4]
        };
        let card = pixel(40, 4);
        assert!(
            card[0] > 200 && card[1] > 200 && card[2] > 200 && card[3] > 200,
            "light card background should be near white, got {card:?}"
        );
        assert!(
            image
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 200)
                .any(|px| px[0] < 100 && px[1] < 100 && px[2] < 100),
            "light toolbar should draw dark icons on the light card"
        );
    }

    #[test]
    fn hsv_to_argb_covers_primaries_and_round_trips_components() {
        assert_eq!(hsv_to_argb(0.0, 1.0, 1.0), 0xFFFF0000);
        assert_eq!(hsv_to_argb(120.0, 1.0, 1.0), 0xFF00FF00);
        assert_eq!(hsv_to_argb(240.0, 1.0, 1.0), 0xFF0000FF);
        assert_eq!(hsv_to_argb(360.0, 1.0, 1.0), 0xFFFF0000);
        assert_eq!(hsv_to_argb(200.0, 0.0, 0.5), 0xFF808080);
        assert_eq!(hsv_to_argb(200.0, 1.0, 0.0), 0xFF000000);
        assert_eq!(hsv_to_argb(f32::NAN, f32::NAN, f32::NAN), 0xFF000000);
    }

    #[test]
    fn rejects_invalid_surface_dimensions() {
        let empty = sample(0, 32);
        assert!(render_toolbar(&empty).is_err());
        let empty = sample(64, 0);
        assert!(render_toolbar(&empty).is_err());
        let mut zero_dpi = sample(64, 32);
        zero_dpi.dpi = 0;
        assert!(render_toolbar(&zero_dpi).is_err());
    }
}
