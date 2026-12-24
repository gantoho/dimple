//! Copy-history overlay: layout, drawing and frame rendering (ADR-0033, ADR-0035, ADR-0036).
//!
//! Split out of `app_ui` so the full-screen overlay and the main-window pages
//! can evolve independently; shared primitives come from the parent module.

use super::*;

/// Fixed width of the history list card in the full-screen overlay (ADR-0035).
pub const HISTORY_LIST_WIDTH_DIP: i32 = 340;
/// Matches the screenshot selection mask (`DIM_COLOR` alpha 0.45).
pub const HISTORY_OVERLAY_BACKDROP_ALPHA: u8 = 115;
/// Fixed square slot for per-row image thumbnails (ADR-0036).
pub const HISTORY_THUMBNAIL_SLOT_DIP: i32 = 64;
const HISTORY_OVERLAY_SUPERSAMPLE_MAX_PIXELS: u64 = 3_000_000;
const HISTORY_OVERLAY_MARGIN_DIP: i32 = 16;
const HISTORY_CARD_GAP_DIP: i32 = 12;
const HISTORY_LIST_PADDING_DIP: i32 = 12;
const HISTORY_HEADER_HEIGHT_DIP: i32 = 32;
const HISTORY_HEADER_GAP_DIP: i32 = 10;
const HISTORY_ROW_HEIGHT_DIP: i32 = 80;
const HISTORY_ROW_GAP_DIP: i32 = 4;
const HISTORY_MAX_VISIBLE_ROWS: usize = 16;
const HISTORY_PREVIEW_PADDING_DIP: i32 = 16;
const HISTORY_PREVIEW_HEADER_DIP: i32 = 24;
const HISTORY_PREVIEW_HEADER_GAP_DIP: i32 = 8;
const HISTORY_PREVIEW_STATUS_DIP: i32 = 20;
const HISTORY_PREVIEW_SECTION_GAP_DIP: i32 = 8;
const HISTORY_BUTTON_HEIGHT_DIP: i32 = 32;
const HISTORY_CLEAR_WIDTH_DIP: i32 = 92;
const HISTORY_CLOSE_WIDTH_DIP: i32 = 56;
const HISTORY_ACTION_GAP_DIP: i32 = 8;
const HISTORY_DELETE_WIDTH_DIP: i32 = 76;
const HISTORY_PIN_WIDTH_DIP: i32 = 88;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAction {
    Clear,
    Close,
    Select(usize),
    Delete,
    Pin,
}

#[derive(Clone, Debug)]
pub struct HistoryPanelLayout {
    pub list_rect: RectI,
    pub preview_rect: RectI,
    pub preview_image_rect: RectI,
    pub preview_status_rect: RectI,
    rows_rect: RectI,
    clear_button: RectI,
    close_button: RectI,
    delete_button: RectI,
    pin_button: RectI,
    row_start: usize,
    rows: Vec<RectI>,
}

impl HistoryPanelLayout {
    pub fn visible_rows(&self) -> usize {
        self.rows.len()
    }

    pub fn row_start(&self) -> usize {
        self.row_start
    }

    pub fn hit_test(&self, point: PointI) -> Option<HistoryAction> {
        let buttons = [
            (self.clear_button, HistoryAction::Clear),
            (self.close_button, HistoryAction::Close),
            (self.delete_button, HistoryAction::Delete),
            (self.pin_button, HistoryAction::Pin),
        ];
        if let Some((_, action)) = buttons
            .into_iter()
            .find(|(rect, _)| rect.contains_point(point))
        {
            return Some(action);
        }
        self.rows
            .iter()
            .position(|rect| rect.contains_point(point))
            .map(|offset| HistoryAction::Select(self.row_start + offset))
    }

    pub fn is_backdrop_point(&self, point: PointI) -> bool {
        !self.list_rect.contains_point(point) && !self.preview_rect.contains_point(point)
    }

    pub fn rect(&self, action: HistoryAction) -> RectI {
        match action {
            HistoryAction::Clear => self.clear_button,
            HistoryAction::Close => self.close_button,
            HistoryAction::Delete => self.delete_button,
            HistoryAction::Pin => self.pin_button,
            HistoryAction::Select(index) => {
                if index < self.row_start {
                    return RectI::default();
                }
                self.rows
                    .get(index - self.row_start)
                    .copied()
                    .unwrap_or_default()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HistoryPanelRow<'a> {
    pub badge: &'a str,
    pub title: &'a str,
    pub meta: &'a str,
    pub thumbnail: Option<&'a Bitmap>,
}

#[derive(Clone, Copy, Debug)]
pub enum HistoryPreviewContent<'a> {
    Image {
        bitmap: Option<&'a Bitmap>,
        loading: bool,
    },
    Text {
        text: &'a str,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct HistoryPanelSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub rows: &'a [HistoryPanelRow<'a>],
    pub scroll: usize,
    pub selected: Option<usize>,
    pub hovered: Option<HistoryAction>,
    pub pressed: Option<HistoryAction>,
    pub clear_confirm: bool,
    pub clear_enabled: bool,
    pub delete_enabled: bool,
    pub pin_enabled: bool,
    pub status: &'a str,
    pub preview_title: &'a str,
    pub preview_meta: &'a str,
    pub preview: Option<HistoryPreviewContent<'a>>,
    pub backdrop: Option<&'a Bitmap>,
}

pub fn history_panel_layout(
    width: u32,
    height: u32,
    dpi: u32,
    entry_count: usize,
    scroll: usize,
) -> HistoryPanelLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    let margin = dip_px(HISTORY_OVERLAY_MARGIN_DIP, dpi);
    let card_gap = dip_px(HISTORY_CARD_GAP_DIP, dpi);
    let card_padding = dip_px(HISTORY_LIST_PADDING_DIP, dpi);
    let header_height = dip_px(HISTORY_HEADER_HEIGHT_DIP, dpi);
    let header_gap = dip_px(HISTORY_HEADER_GAP_DIP, dpi);
    let action_gap = dip_px(HISTORY_ACTION_GAP_DIP, dpi);
    let close_width = dip_px(HISTORY_CLOSE_WIDTH_DIP, dpi);
    let clear_width = dip_px(HISTORY_CLEAR_WIDTH_DIP, dpi);

    let left = margin.min(width_i);
    let right = (width_i - margin).max(left);
    let top = margin.min(height_i);
    let bottom = (height_i - margin).max(top);

    let list_width = dip_px(HISTORY_LIST_WIDTH_DIP, dpi).min(right - left);
    let list_right = right;
    let list_left = list_right - list_width;
    let list_rect = RectI::new(list_left, top, list_right, bottom);

    let list_inner_left = (list_rect.left + card_padding).min(list_rect.right);
    let list_inner_right = (list_rect.right - card_padding).max(list_rect.left);
    let header_top = (list_rect.top + card_padding).min(list_rect.bottom);
    let header_bottom = (header_top + header_height).min(list_rect.bottom);
    let close_right = list_inner_right;
    let close_left = (close_right - close_width).max(list_inner_left);
    let close_button = RectI::new(close_left, header_top, close_right, header_bottom);
    let clear_right = (close_left - action_gap).max(list_inner_left);
    let clear_left = (clear_right - clear_width).max(list_inner_left);
    let clear_button = RectI::new(clear_left, header_top, clear_right, header_bottom);

    let row_height = dip_px(HISTORY_ROW_HEIGHT_DIP, dpi).max(1);
    let row_gap = dip_px(HISTORY_ROW_GAP_DIP, dpi).max(0);
    let rows_top = (header_top + header_height + header_gap).min(list_rect.bottom);
    let rows_bottom = (list_rect.bottom - card_padding).max(rows_top);
    let rows_height = rows_bottom - rows_top;
    let max_rows = if rows_height >= row_height {
        ((rows_height + row_gap) / (row_height + row_gap)).max(1) as usize
    } else {
        1
    };
    let visible_rows = max_rows.clamp(1, HISTORY_MAX_VISIBLE_ROWS);
    let rows_rect = RectI::new(list_inner_left, rows_top, list_inner_right, rows_bottom);

    let row_start = scroll.min(entry_count.saturating_sub(visible_rows));
    let row_left = rows_rect.left;
    let row_width = rows_rect.width().max(0);
    let rows = (0..visible_rows)
        .map(|offset| {
            let row_top = rows_rect.top + offset as i32 * (row_height + row_gap);
            RectI::new(
                row_left,
                row_top,
                row_left + row_width,
                row_top + row_height,
            )
        })
        .collect();

    let preview_rect = RectI::new(left, top, (list_left - card_gap).max(left), bottom);
    let preview_padding = dip_px(HISTORY_PREVIEW_PADDING_DIP, dpi);
    let preview_header_height = dip_px(HISTORY_PREVIEW_HEADER_DIP, dpi);
    let header_gap = dip_px(HISTORY_PREVIEW_HEADER_GAP_DIP, dpi);
    let status_height = dip_px(HISTORY_PREVIEW_STATUS_DIP, dpi);
    let section_gap = dip_px(HISTORY_PREVIEW_SECTION_GAP_DIP, dpi);
    let button_height = dip_px(HISTORY_BUTTON_HEIGHT_DIP, dpi);
    let delete_width = dip_px(HISTORY_DELETE_WIDTH_DIP, dpi);
    let pin_width = dip_px(HISTORY_PIN_WIDTH_DIP, dpi);
    let preview_inner_left = (preview_rect.left + preview_padding).min(preview_rect.right);
    let inner_right = (preview_rect.right - preview_padding).max(preview_inner_left);
    let action_bottom = (preview_rect.bottom - preview_padding).max(preview_rect.top);
    let action_top = (action_bottom - button_height).max(preview_rect.top);
    let pin_left = (inner_right - pin_width).max(preview_inner_left);
    let pin_button = RectI::new(pin_left, action_top, inner_right, action_bottom);
    let delete_right = (pin_left - action_gap).max(preview_inner_left);
    let delete_left = (delete_right - delete_width).max(preview_inner_left);
    let delete_button = RectI::new(delete_left, action_top, delete_right, action_bottom);
    let status_bottom = (action_top - section_gap).max(preview_rect.top);
    let status_top = (status_bottom - status_height).max(preview_rect.top);
    let preview_status_rect =
        RectI::new(preview_inner_left, status_top, inner_right, status_bottom);
    let content_top = (preview_rect.top + preview_padding + preview_header_height + header_gap)
        .min(preview_rect.bottom);
    let content_bottom = (status_top - section_gap).max(content_top);
    let preview_image_rect =
        RectI::new(preview_inner_left, content_top, inner_right, content_bottom);

    HistoryPanelLayout {
        list_rect,
        preview_rect,
        preview_image_rect,
        preview_status_rect,
        rows_rect,
        clear_button,
        close_button,
        delete_button,
        pin_button,
        row_start,
        rows,
    }
}

fn downsample_overlay_canvas(
    canvas: &mut DibCanvas,
    white: &DibCanvas,
    width: u32,
    height: u32,
    backdrop_alpha: u8,
    backdrop: Option<&Bitmap>,
) -> Result<Bitmap, WinError> {
    let data = canvas.downsample_overlay(white, width, height, backdrop_alpha, backdrop);
    canvas.release_selection();
    Bitmap::from_bgra8(width, height, data).map_err(|_| WinError::invalid("history overlay bitmap"))
}

#[allow(clippy::too_many_arguments)]
fn draw_history_button(
    dc: HDC,
    rect: RectI,
    unit: f32,
    fonts: &Fonts,
    label: &str,
    primary: bool,
    danger: bool,
    enabled: bool,
    hovered: bool,
    pressed: bool,
) -> Result<(), WinError> {
    if rect.is_empty() {
        return Ok(());
    }
    let left = ss(rect.left);
    let top = ss(rect.top);
    let right = ss(rect.right);
    let bottom = ss(rect.bottom);
    let radius = 8.0 * unit;
    if primary {
        let (background, text_color) = if !enabled {
            (col!(button_pressed_bg), col!(text_disabled))
        } else if danger {
            (col!(danger), col!(white))
        } else if pressed {
            (col!(accent_pressed), col!(white))
        } else if hovered {
            (col!(accent_hover), col!(white))
        } else {
            (col!(accent), col!(white))
        };
        fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
        return draw_text_ss(
            dc,
            label,
            left,
            top,
            right,
            bottom,
            &fonts.label,
            text_color,
            single_center_vcenter(),
        );
    }
    let background = if !enabled {
        col!(button_bg)
    } else if pressed {
        col!(button_pressed_bg)
    } else if hovered {
        col!(button_hover_bg)
    } else {
        col!(button_bg)
    };
    let border = if enabled && (hovered || pressed) {
        col!(button_hover_border)
    } else {
        col!(button_border)
    };
    let text_color = if !enabled {
        col!(text_disabled)
    } else if danger {
        col!(danger)
    } else if hovered || pressed {
        col!(text_primary)
    } else {
        col!(text_secondary)
    };
    fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
    stroke_round_rect_ss(
        dc,
        left,
        top,
        right,
        bottom,
        radius,
        border,
        (1.0 * unit).round().max(1.0) as i32,
    )?;
    draw_text_ss(
        dc,
        label,
        left,
        top,
        right,
        bottom,
        &fonts.label,
        text_color,
        single_center_vcenter(),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_history_row(
    dc: HDC,
    rect: RectI,
    unit: f32,
    fonts: &Fonts,
    row: &HistoryPanelRow<'_>,
    selected: bool,
    hovered: bool,
    pressed: bool,
) -> Result<(), WinError> {
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    let left = ss(rect.left);
    let top = ss(rect.top);
    let right = ss(rect.right);
    let bottom = ss(rect.bottom);
    let radius = 8.0 * unit;
    if pressed || hovered || selected {
        let background = if pressed && hovered {
            col!(row_pressed_bg)
        } else if selected {
            col!(selection_bg)
        } else {
            col!(row_hover_bg)
        };
        fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
    }
    let padding = (8.0 * unit).round() as i32;
    let slot_side = ((HISTORY_THUMBNAIL_SLOT_DIP as f32 * unit).round() as i32).max(1);
    let slot_left = left + padding;
    let slot_top = top + ((bottom - top) - slot_side) / 2;
    if let Some(thumbnail) = row.thumbnail.filter(|bitmap| !bitmap.is_empty()) {
        let source_width = i64::from(thumbnail.width().max(1));
        let source_height = i64::from(thumbnail.height().max(1));
        let slot = i64::from(slot_side);
        let scale = (slot as f64 / source_width as f64).min(slot as f64 / source_height as f64);
        let dest_width = ((source_width as f64 * scale).round() as i32).clamp(1, slot_side);
        let dest_height = ((source_height as f64 * scale).round() as i32).clamp(1, slot_side);
        let dest_left = slot_left + (slot_side - dest_width) / 2;
        let dest_top = slot_top + (slot_side - dest_height) / 2;
        draw_scaled_bitmap_ss(
            dc,
            thumbnail,
            RectI::new(
                dest_left,
                dest_top,
                dest_left + dest_width,
                dest_top + dest_height,
            ),
        )?;
    } else {
        let badge_width = (32.0 * unit).round() as i32;
        let badge_height = (22.0 * unit).round() as i32;
        let badge_left = slot_left + (slot_side - badge_width) / 2;
        let badge_top = top + ((bottom - top) - badge_height) / 2;
        let badge_background = if selected {
            col!(accent)
        } else {
            col!(preview_bg)
        };
        let badge_text = if selected {
            col!(white)
        } else {
            col!(text_secondary)
        };
        fill_round_rect_ss(
            dc,
            badge_left,
            badge_top,
            badge_left + badge_width,
            badge_top + badge_height,
            6.0 * unit,
            badge_background,
        )?;
        draw_text_ss(
            dc,
            row.badge,
            badge_left,
            badge_top,
            badge_left + badge_width,
            badge_top + badge_height,
            &fonts.caption,
            badge_text,
            single_center_vcenter(),
        )?;
    }
    let text_left = slot_left + slot_side + (10.0 * unit).round() as i32;
    let text_right = right - (10.0 * unit).round() as i32;
    let text_inset = (6.0 * unit).round() as i32;
    let split = top + (bottom - top) * 54 / 100;
    draw_text_ss(
        dc,
        row.title,
        text_left,
        top + text_inset,
        text_right,
        split,
        &fonts.label,
        col!(text_primary),
        single_left_vcenter_ellipsis(),
    )?;
    draw_text_ss(
        dc,
        row.meta,
        text_left,
        split,
        text_right,
        bottom - text_inset,
        &fonts.status,
        col!(text_secondary),
        single_left_vcenter_ellipsis(),
    )
}

fn draw_history_scrollbar(
    dc: HDC,
    list_rect: RectI,
    rows_rect: RectI,
    unit: f32,
    total: usize,
    visible: usize,
    row_start: usize,
) -> Result<(), WinError> {
    if total <= visible || visible == 0 {
        return Ok(());
    }
    let track_width = (4.0 * unit).round().max(2.0) as i32;
    let track_right = ss(list_rect.right) - (5.0 * unit).round() as i32;
    let track_left = track_right - track_width;
    let track_inset = (2.0 * unit).round() as i32;
    let track_top = ss(rows_rect.top) + track_inset;
    let track_bottom = ss(rows_rect.bottom) - track_inset;
    let track_height = track_bottom - track_top;
    if track_height <= 0 {
        return Ok(());
    }
    let radius = track_width as f32 * 0.5;
    fill_round_rect_ss(
        dc,
        track_left,
        track_top,
        track_right,
        track_bottom,
        radius,
        col!(divider),
    )?;
    let min_thumb = ((24.0 * unit).round() as i32).min(track_height);
    let thumb_height = ((track_height as usize * visible / total) as i32)
        .max(min_thumb)
        .min(track_height);
    let max_scroll = total.saturating_sub(visible) as i64;
    let offset =
        (track_height - thumb_height) as i64 * row_start.min(total) as i64 / max_scroll.max(1);
    let thumb_top = track_top + offset as i32;
    fill_round_rect_ss(
        dc,
        track_left,
        thumb_top,
        track_right,
        thumb_top + thumb_height,
        radius,
        col!(checkbox_border),
    )
}

fn draw_scaled_bitmap_ss(dc: HDC, bitmap: &Bitmap, dest: RectI) -> Result<(), WinError> {
    if bitmap.is_empty() || dest.is_empty() || dest.width() <= 0 || dest.height() <= 0 {
        return Ok(());
    }
    let width =
        i32::try_from(bitmap.width()).map_err(|_| WinError::invalid("preview bitmap width"))?;
    let height =
        i32::try_from(bitmap.height()).map_err(|_| WinError::invalid("preview bitmap height"))?;
    let memory = MemoryDc::new(dc)?;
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
    // SAFETY: `info` describes the top-down BGRA DIB that receives the copy.
    let raw = unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
        .context("CreateDIBSection(history preview)")?;
    if bits.is_null() {
        return Err(WinError::invalid("history preview DIB bits"));
    }
    let dib = OwnedBitmap::from_raw(raw);
    let _selection = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;
    // SAFETY: `bits` owns width * height * 4 bytes and `bitmap.data()` has the
    // same tightly packed layout; both regions are live and disjoint.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bitmap.data().as_ptr(),
            bits.cast::<u8>(),
            bitmap.data().len(),
        );
    }
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    // SAFETY: Both DCs are live, the source bitmap is selected into `memory`,
    // and `dest` is expressed in supersampled destination coordinates.
    let blended = unsafe {
        GdiAlphaBlend(
            dc,
            dest.left,
            dest.top,
            dest.width(),
            dest.height(),
            memory.hdc,
            0,
            0,
            width,
            height,
            blend,
        )
    };
    if !blended.as_bool() {
        return Err(WinError::last_os_error("GdiAlphaBlend(history preview)"));
    }
    Ok(())
}

fn draw_history_preview_content(
    dc: HDC,
    layout: &HistoryPanelLayout,
    unit: f32,
    fonts: &Fonts,
    preview: Option<HistoryPreviewContent<'_>>,
) -> Result<(), WinError> {
    let rect = layout.preview_image_rect;
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    let center_x_left = ss(rect.left);
    let center_x_right = ss(rect.right);
    match preview {
        None => {
            let mid = (ss(rect.top) + ss(rect.bottom)) / 2;
            let line = (10.0 * unit).round() as i32;
            draw_text_ss(
                dc,
                "选择一条历史内容预览",
                center_x_left,
                mid - line * 2,
                center_x_right,
                mid,
                &fonts.label,
                col!(text_secondary),
                single_center_vcenter(),
            )?;
            draw_text_ss(
                dc,
                "点击列表中的条目查看图片或文字",
                center_x_left,
                mid,
                center_x_right,
                mid + line * 2,
                &fonts.status,
                col!(text_secondary),
                single_center_vcenter(),
            )
        }
        Some(HistoryPreviewContent::Image {
            bitmap: Some(bitmap),
            ..
        }) => {
            if bitmap.is_empty() {
                return Ok(());
            }
            let inset = (8.0 * unit).round() as i32;
            let available_width = ss(rect.width()) - 2 * inset;
            let available_height = ss(rect.height()) - 2 * inset;
            if available_width <= 0 || available_height <= 0 {
                return Ok(());
            }
            let source_width = bitmap.width() as i64;
            let source_height = bitmap.height() as i64;
            let (dest_width, dest_height) = if available_width as i64 * source_height
                <= available_height as i64 * source_width
            {
                let height = (source_height * available_width as i64 / source_width)
                    .max(1)
                    .min(available_height as i64) as i32;
                (available_width, height)
            } else {
                let width = (source_width * available_height as i64 / source_height)
                    .max(1)
                    .min(available_width as i64) as i32;
                (width, available_height)
            };
            let dest_left = ss(rect.left) + inset + (available_width - dest_width) / 2;
            let dest_top = ss(rect.top) + inset + (available_height - dest_height) / 2;
            draw_scaled_bitmap_ss(
                dc,
                bitmap,
                RectI::new(
                    dest_left,
                    dest_top,
                    dest_left + dest_width,
                    dest_top + dest_height,
                ),
            )
        }
        Some(HistoryPreviewContent::Image {
            bitmap: None,
            loading: true,
        }) => {
            let mid = (ss(rect.top) + ss(rect.bottom)) / 2;
            let line = (10.0 * unit).round() as i32;
            draw_text_ss(
                dc,
                "正在解码预览…",
                center_x_left,
                mid - line,
                center_x_right,
                mid + line,
                &fonts.status,
                col!(text_secondary),
                single_center_vcenter(),
            )
        }
        Some(HistoryPreviewContent::Image {
            bitmap: None,
            loading: false,
        }) => {
            let mid = (ss(rect.top) + ss(rect.bottom)) / 2;
            let line = (10.0 * unit).round() as i32;
            draw_text_ss(
                dc,
                "无法解码预览图片",
                center_x_left,
                mid - line,
                center_x_right,
                mid + line,
                &fonts.status,
                col!(warning_text),
                single_center_vcenter(),
            )
        }
        Some(HistoryPreviewContent::Text { text }) => {
            let inset = (10.0 * unit).round() as i32;
            let left = ss(rect.left) + inset;
            let top = ss(rect.top) + inset;
            let right = ss(rect.right) - inset;
            let bottom = ss(rect.bottom) - inset;
            if right <= left || bottom <= top {
                return Ok(());
            }
            if text.is_empty() {
                draw_text_ss(
                    dc,
                    "（空文字）",
                    left,
                    top,
                    right,
                    bottom,
                    &fonts.status,
                    col!(text_secondary),
                    single_center_vcenter(),
                )
            } else {
                draw_text_ss(
                    dc,
                    text,
                    left,
                    top,
                    right,
                    bottom,
                    &fonts.status,
                    col!(text_primary),
                    wrap_left_top(),
                )
            }
        }
    }
}

pub fn render_history_panel(surface: &HistoryPanelSurface<'_>) -> Result<Bitmap, WinError> {
    // Without card backgrounds, foreground content must stay legible on the dark mask.
    set_palette(Theme::Dark);
    if surface.width == 0 || surface.height == 0 {
        return Err(WinError::invalid("history panel bitmap dimensions"));
    }
    let dpi = surface.dpi.max(1);
    let width_i =
        i32::try_from(surface.width).map_err(|_| WinError::invalid("history panel width"))?;
    let height_i =
        i32::try_from(surface.height).map_err(|_| WinError::invalid("history panel height"))?;
    let scale = if u64::from(surface.width) * u64::from(surface.height)
        <= HISTORY_OVERLAY_SUPERSAMPLE_MAX_PIXELS
    {
        2
    } else {
        1
    };
    let _scale_guard = RenderScaleGuard::enter(scale);
    let mut canvas = DibCanvas::new(width_i, height_i)?;
    let mut white_canvas = DibCanvas::new(width_i, height_i)?;
    canvas.fill_solid_color(rgb(0x00, 0x00, 0x00));
    white_canvas.fill_solid_color(rgb(255, 255, 255));
    let unit = dpi as f32 / 96.0 * render_scale() as f32;
    let fonts = Fonts::new(unit)?;
    let layout = history_panel_layout(
        surface.width,
        surface.height,
        dpi,
        surface.rows.len(),
        surface.scroll,
    );

    let draw_contents = |dc: HDC| -> Result<(), WinError> {
        let list_padding = dip_px(HISTORY_LIST_PADDING_DIP, dpi);
        let header_top = layout.list_rect.top + list_padding;
        let header_height = dip_px(HISTORY_HEADER_HEIGHT_DIP, dpi);
        let title_left = layout.list_rect.left + list_padding;
        let title_right = (title_left + dip_px(72, dpi)).min(layout.clear_button.left);
        draw_text_px(
            dc,
            "复制历史",
            RectI::new(
                title_left,
                header_top,
                title_right,
                header_top + header_height,
            ),
            &fonts.heading,
            col!(text_primary),
            single_left_vcenter(),
        )?;
        let count_text = format!("{} 条", surface.rows.len());
        let count_left = (title_left + dip_px(76, dpi)).min(layout.clear_button.left);
        let count_right = (layout.clear_button.left - dip_px(8, dpi)).max(count_left);
        draw_text_px(
            dc,
            &count_text,
            RectI::new(
                count_left,
                header_top,
                count_right,
                header_top + header_height,
            ),
            &fonts.status,
            col!(text_secondary),
            single_left_vcenter(),
        )?;

        let clear_hovered = surface.hovered == Some(HistoryAction::Clear);
        let clear_pressed = surface.pressed == Some(HistoryAction::Clear) && clear_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::Clear),
            unit,
            &fonts,
            if surface.clear_confirm {
                "确认清空？"
            } else {
                "清空"
            },
            surface.clear_confirm,
            surface.clear_confirm,
            surface.clear_enabled,
            clear_hovered,
            clear_pressed,
        )?;
        let close_hovered = surface.hovered == Some(HistoryAction::Close);
        let close_pressed = surface.pressed == Some(HistoryAction::Close) && close_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::Close),
            unit,
            &fonts,
            "关闭",
            false,
            false,
            true,
            close_hovered,
            close_pressed,
        )?;

        if surface.rows.is_empty() {
            let empty_rect = if layout.rows_rect.height() > 0 {
                layout.rows_rect
            } else {
                layout.list_rect
            };
            let mid = (ss(empty_rect.top) + ss(empty_rect.bottom)) / 2;
            let line = (10.0 * unit).round() as i32;
            draw_text_ss(
                dc,
                "暂无复制历史",
                ss(empty_rect.left),
                mid - line * 2,
                ss(empty_rect.right),
                mid,
                &fonts.label,
                col!(text_secondary),
                single_center_vcenter(),
            )?;
            draw_text_ss(
                dc,
                "复制图片或文字后会记录在这里",
                ss(empty_rect.left),
                mid,
                ss(empty_rect.right),
                mid + line * 2,
                &fonts.status,
                col!(text_secondary),
                single_center_vcenter(),
            )?;
        } else {
            for offset in 0..layout.visible_rows() {
                let index = layout.row_start + offset;
                let Some(row) = surface.rows.get(index) else {
                    continue;
                };
                let Some(rect) = layout.rows.get(offset).copied() else {
                    continue;
                };
                let selected = surface.selected == Some(index);
                let hovered = surface.hovered == Some(HistoryAction::Select(index));
                let pressed = surface.pressed == Some(HistoryAction::Select(index)) && hovered;
                draw_history_row(dc, rect, unit, &fonts, row, selected, hovered, pressed)?;
            }
            draw_history_scrollbar(
                dc,
                layout.list_rect,
                layout.rows_rect,
                unit,
                surface.rows.len(),
                layout.visible_rows(),
                layout.row_start,
            )?;
        }

        if surface.preview.is_some() {
            let padding = dip_px(HISTORY_PREVIEW_PADDING_DIP, dpi);
            let header_gap = dip_px(HISTORY_PREVIEW_HEADER_GAP_DIP, dpi);
            let header_height = dip_px(HISTORY_PREVIEW_HEADER_DIP, dpi);
            let header_top = layout.preview_rect.top + padding;
            let header = RectI::new(
                layout.preview_rect.left + padding,
                header_top,
                layout.preview_rect.right - padding,
                header_top + header_height,
            );
            let meta_width = if surface.preview_meta.is_empty() {
                0
            } else {
                (header.width() * 2 / 5).max(0)
            };
            let title_rect = RectI::new(
                header.left,
                header.top,
                header.right - meta_width - if meta_width > 0 { header_gap } else { 0 },
                header.bottom,
            );
            draw_text_px(
                dc,
                surface.preview_title,
                title_rect,
                &fonts.label,
                col!(text_primary),
                single_left_vcenter(),
            )?;
            if meta_width > 0 {
                let meta_rect = RectI::new(
                    header.right - meta_width,
                    header.top,
                    header.right,
                    header.bottom,
                );
                draw_text_px(
                    dc,
                    surface.preview_meta,
                    meta_rect,
                    &fonts.status,
                    col!(text_secondary),
                    single_right_vcenter_ellipsis(),
                )?;
            }
            draw_history_preview_content(dc, &layout, unit, &fonts, surface.preview)?;
            if !surface.status.is_empty() {
                let warning = status_tone_for_text(surface.status) == SettingsStatusTone::Warning;
                let rect = layout.preview_status_rect;
                if !rect.is_empty() && rect.width() > 0 && rect.height() > 0 {
                    let left = ss(rect.left);
                    let top = ss(rect.top);
                    let right = ss(rect.right);
                    let bottom = ss(rect.bottom);
                    let dot_radius = 3.0 * unit;
                    let dot_cx = left as f32 + dot_radius + (2.0 * unit);
                    let dot_cy = (top + bottom) as f32 * 0.5;
                    fill_ellipse_ss(
                        dc,
                        dot_cx,
                        dot_cy,
                        dot_radius,
                        dot_radius,
                        if warning {
                            col!(warning_icon)
                        } else {
                            col!(status_dot)
                        },
                    )?;
                    draw_text_ss(
                        dc,
                        surface.status,
                        left + (14.0 * unit).round() as i32,
                        top,
                        right,
                        bottom,
                        &fonts.status,
                        if warning {
                            col!(warning_text)
                        } else {
                            col!(text_secondary)
                        },
                        single_left_vcenter_ellipsis(),
                    )?;
                }
            }
        } else {
            draw_history_preview_content(dc, &layout, unit, &fonts, None)?;
        }

        let delete_hovered = surface.hovered == Some(HistoryAction::Delete);
        let delete_pressed = surface.pressed == Some(HistoryAction::Delete) && delete_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::Delete),
            unit,
            &fonts,
            "删除",
            false,
            true,
            surface.delete_enabled,
            delete_hovered,
            delete_pressed,
        )?;
        let pin_hovered = surface.hovered == Some(HistoryAction::Pin);
        let pin_pressed = surface.pressed == Some(HistoryAction::Pin) && pin_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::Pin),
            unit,
            &fonts,
            "贴图",
            true,
            false,
            surface.pin_enabled,
            pin_hovered,
            pin_pressed,
        )?;

        Ok(())
    };
    draw_contents(canvas.memory.hdc)?;
    draw_contents(white_canvas.memory.hdc)?;
    downsample_overlay_canvas(
        &mut canvas,
        &white_canvas,
        surface.width,
        surface.height,
        HISTORY_OVERLAY_BACKDROP_ALPHA,
        surface.backdrop,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_ui::tests::assert_accent_pixel;

    fn sample_history_rows<'a>() -> [HistoryPanelRow<'a>; 2] {
        [
            HistoryPanelRow {
                badge: "图",
                title: "图片 1920 × 1080",
                meta: "PNG · 2.0 MB",
                thumbnail: None,
            },
            HistoryPanelRow {
                badge: "文",
                title: "一段复制的文字摘要",
                meta: "12 字 · 1 行",
                thumbnail: None,
            },
        ]
    }

    fn sample_history_surface<'a>(
        rows: &'a [HistoryPanelRow<'a>],
        preview: Option<HistoryPreviewContent<'a>>,
    ) -> HistoryPanelSurface<'a> {
        HistoryPanelSurface {
            width: 1280,
            height: 720,
            dpi: 96,
            theme: Theme::Light,
            rows,
            scroll: 0,
            selected: Some(0),
            hovered: None,
            pressed: None,
            clear_confirm: false,
            clear_enabled: !rows.is_empty(),
            delete_enabled: !rows.is_empty(),
            pin_enabled: !rows.is_empty(),
            status: "",
            preview_title: if preview.is_some() { "图片" } else { "" },
            preview_meta: if preview.is_some() {
                "1920 × 1080 · 2.0 MB"
            } else {
                ""
            },
            preview,
            backdrop: None,
        }
    }

    #[test]
    fn history_panel_layout_hit_tests_controls_rows_and_scroll() {
        let layout = history_panel_layout(1280, 720, 96, 16, 5);
        assert_eq!(layout.visible_rows(), 7);
        assert_eq!(layout.row_start(), 5);
        assert_eq!(layout.clear_button.left, 1096);
        assert_eq!(layout.clear_button.right, 1188);
        assert_eq!(layout.close_button.left, 1196);
        assert_eq!(layout.close_button.right, 1252);
        assert_eq!(layout.clear_button.top, 28);
        assert_eq!(layout.clear_button.height(), 32);
        assert_eq!(layout.list_rect.left, 924);
        assert_eq!(layout.list_rect.right, 1264);
        assert_eq!(layout.list_rect.top, 16);
        assert_eq!(layout.list_rect.bottom, 704);
        assert_eq!(layout.preview_rect.left, 16);
        assert_eq!(layout.preview_rect.right, 912);
        assert_eq!(layout.preview_rect.top, 16);
        assert_eq!(layout.preview_rect.bottom, 704);
        assert!(layout.list_rect.left > layout.preview_rect.right);
        assert_eq!(layout.preview_image_rect.left, 32);
        assert_eq!(layout.preview_image_rect.right, 896);
        assert_eq!(layout.preview_image_rect.top, 64);
        assert_eq!(layout.preview_image_rect.bottom, 620);
        assert_eq!(layout.preview_status_rect.top, 628);
        assert_eq!(layout.preview_status_rect.bottom, 648);
        assert_eq!(layout.delete_button.left, 724);
        assert_eq!(layout.delete_button.right, 800);
        assert_eq!(layout.pin_button.left, 808);
        assert_eq!(layout.pin_button.right, 896);
        assert_eq!(layout.delete_button.top, 656);
        assert_eq!(layout.delete_button.height(), 32);

        let center =
            |rect: RectI| PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(
            layout.hit_test(center(layout.clear_button)),
            Some(HistoryAction::Clear)
        );
        assert_eq!(
            layout.hit_test(center(layout.close_button)),
            Some(HistoryAction::Close)
        );
        assert_eq!(
            layout.hit_test(center(layout.delete_button)),
            Some(HistoryAction::Delete)
        );
        assert_eq!(
            layout.hit_test(center(layout.pin_button)),
            Some(HistoryAction::Pin)
        );
        let first_row = layout.rows[0];
        assert_eq!(
            layout.hit_test(center(first_row)),
            Some(HistoryAction::Select(5))
        );
        let last_row = *layout.rows.last().expect("visible rows");
        assert_eq!(
            layout.hit_test(center(last_row)),
            Some(HistoryAction::Select(11))
        );
        assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
        assert_eq!(layout.hit_test(center(layout.preview_image_rect)), None);
        let preview_center = PointI::new(
            layout.preview_rect.left + layout.preview_rect.width() / 2,
            layout.preview_rect.top + layout.preview_rect.height() / 2,
        );
        assert!(layout.is_backdrop_point(PointI::new(4, 4)));
        assert!(!layout.is_backdrop_point(preview_center));
        assert!(
            !layout.is_backdrop_point(PointI::new(layout.list_rect.left, layout.list_rect.top))
        );
        assert_eq!(layout.rect(HistoryAction::Select(4)), RectI::default());
        assert_eq!(layout.rect(HistoryAction::Select(5)), first_row);
        assert_eq!(layout.rect(HistoryAction::Select(16)), RectI::default());
        assert_eq!(layout.rect(HistoryAction::Pin), layout.pin_button);
    }

    #[test]
    fn history_panel_layout_clamps_scroll_and_scales_with_dpi() {
        let three = history_panel_layout(1280, 720, 96, 3, 9);
        assert_eq!(three.row_start(), 0);
        assert_eq!(three.visible_rows(), 7);
        let row = three.rows[0];
        assert_eq!(
            three.hit_test(PointI::new(
                row.left + row.width() / 2,
                row.top + row.height() / 2
            )),
            Some(HistoryAction::Select(0))
        );

        let scaled = history_panel_layout(1920, 1080, 144, 16, 2);
        assert_eq!(scaled.visible_rows(), 7);
        assert_eq!(scaled.row_start(), 2);
        assert_eq!(scaled.list_rect.left, 1386);
        assert_eq!(scaled.list_rect.right, 1896);
        assert_eq!(scaled.list_rect.top, 24);
        assert_eq!(scaled.clear_button.left, 1644);
        assert_eq!(scaled.clear_button.right, 1782);
        assert_eq!(scaled.clear_button.height(), 48);
        assert_eq!(scaled.close_button.left, 1794);
        assert_eq!(scaled.close_button.width(), 84);
        assert_eq!(scaled.clear_button.width(), 138);
        assert_eq!(scaled.preview_rect.left, 24);
        assert_eq!(scaled.preview_rect.right, 1368);
        let row = scaled.rows[0];
        assert_eq!(
            scaled.hit_test(PointI::new(
                row.left + row.width() / 2,
                row.top + row.height() / 2
            )),
            Some(HistoryAction::Select(2))
        );

        let short = history_panel_layout(800, 300, 96, 4, 0);
        assert_eq!(short.visible_rows(), 2);
        assert_eq!(short.row_start(), 0);
        assert!(short.preview_image_rect.height() > 0);
        assert_eq!(short.list_rect.left, 444);

        let tiny = history_panel_layout(800, 160, 96, 4, 0);
        assert_eq!(tiny.visible_rows(), 1);
        assert_eq!(tiny.row_start(), 0);
        assert!(tiny.preview_image_rect.height() >= 0);
    }

    #[test]
    fn renders_translucent_history_overlay_with_image_preview_and_empty_state() {
        let rows = sample_history_rows();
        let bitmap =
            Bitmap::from_bgra8(2, 2, [0u8, 0, 255, 255].repeat(4)).expect("preview bitmap");
        let preview = HistoryPreviewContent::Image {
            bitmap: Some(&bitmap),
            loading: false,
        };
        let mut surface = sample_history_surface(&rows, Some(preview));
        surface.selected = Some(1);
        let frame = render_history_panel(&surface).expect("render history panel");
        assert_eq!((frame.width(), frame.height()), (1280, 720));
        assert_eq!(frame.data()[3], HISTORY_OVERLAY_BACKDROP_ALPHA);
        assert_eq!(&frame.data()[0..3], &[0, 0, 0]);
        let layout = history_panel_layout(1280, 720, 96, rows.len(), 0);
        let image = layout.preview_image_rect;
        let x = image.left as usize + image.width() as usize / 2;
        let y = image.top as usize + image.height() as usize / 2;
        let index = (y * frame.width() as usize + x) * 4;
        assert_eq!(frame.data()[index + 3], 255);
        let red = frame.data()[index + 2];
        let blue = frame.data()[index];
        assert!(
            red > 180 && blue < 80,
            "expected red preview pixels, got red={red} blue={blue}"
        );
        // Preview and list areas have no card background; empty pixels stay as the mask.
        let blank_x = (image.left + 4) as usize;
        let blank_y = (image.top + 4) as usize;
        let blank_index = (blank_y * frame.width() as usize + blank_x) * 4;
        assert_eq!(
            frame.data()[blank_index + 3],
            HISTORY_OVERLAY_BACKDROP_ALPHA
        );
        assert_eq!(&frame.data()[blank_index..blank_index + 3], &[0, 0, 0]);
        let list_blank_x = (layout.rows_rect.left + 10) as usize;
        let list_blank_y = (layout.rows_rect.bottom - 10) as usize;
        let list_blank_index = (list_blank_y * frame.width() as usize + list_blank_x) * 4;
        assert_eq!(
            frame.data()[list_blank_index + 3],
            HISTORY_OVERLAY_BACKDROP_ALPHA
        );
        assert_eq!(
            &frame.data()[list_blank_index..list_blank_index + 3],
            &[0, 0, 0]
        );
        // Selected row badge uses the accent fill on the transparent list area.
        let row = layout.rows[1];
        let badge_x = (row.left + 8 + HISTORY_THUMBNAIL_SLOT_DIP / 2) as usize;
        let badge_y = (row.top + row.height() / 2) as usize;
        assert_accent_pixel(&frame, badge_x, badge_y);
        assert_eq!(
            frame.data()[(badge_y * frame.width() as usize + badge_x) * 4 + 3],
            255
        );

        let empty = sample_history_surface(&[], None);
        let empty_frame = render_history_panel(&empty).expect("render empty history panel");
        assert_eq!(empty_frame.data()[3], HISTORY_OVERLAY_BACKDROP_ALPHA);
        assert_eq!(&empty_frame.data()[0..3], &[0, 0, 0]);
        let empty_blank_index =
            ((image.top + 4) as usize * frame.width() as usize + (image.left + 4) as usize) * 4;
        assert_eq!(
            empty_frame.data()[empty_blank_index + 3],
            HISTORY_OVERLAY_BACKDROP_ALPHA
        );
        let mut dark = empty;
        dark.theme = Theme::Dark;
        let dark_frame = render_history_panel(&dark).expect("render dark empty panel");
        assert_eq!(empty_frame.data(), dark_frame.data());
    }

    #[test]
    fn renders_history_panel_confirmation_text_preview_and_disabled_actions() {
        let rows = sample_history_rows();
        let mut surface = sample_history_surface(
            &rows,
            Some(HistoryPreviewContent::Text {
                text: "复制文字预览",
            }),
        );
        surface.selected = Some(1);
        surface.hovered = Some(HistoryAction::Clear);
        surface.pressed = Some(HistoryAction::Clear);
        surface.clear_confirm = true;
        surface.delete_enabled = false;
        surface.pin_enabled = false;
        surface.status = "该文字已在贴图中。";
        let frame = render_history_panel(&surface).expect("render confirmed history panel");
        assert_eq!(frame.data()[3], HISTORY_OVERLAY_BACKDROP_ALPHA);
        let layout = history_panel_layout(1280, 720, 96, rows.len(), 0);
        let clear = layout.rect(HistoryAction::Clear);
        let probe_x = (clear.left + 10) as usize;
        let probe_y = (clear.top + clear.height() / 2) as usize;
        let index = (probe_y * frame.width() as usize + probe_x) * 4;
        assert_eq!(frame.data()[index + 3], 255);
        let red = frame.data()[index + 2];
        let blue = frame.data()[index];
        assert!(
            red > blue + 60,
            "expected danger confirm button, got red={red} blue={blue}"
        );
    }

    #[test]
    fn renders_history_panel_with_blurred_backdrop_and_row_thumbnails() {
        let backdrop =
            Bitmap::from_bgra8(4, 4, [100u8, 150, 200, 255].repeat(16)).expect("backdrop bitmap");
        let thumbnail =
            Bitmap::from_bgra8(2, 1, [0u8, 255, 0, 255].repeat(2)).expect("thumbnail bitmap");
        let mut rows = sample_history_rows();
        rows[0].thumbnail = Some(&thumbnail);
        let mut surface = sample_history_surface(&rows, None);
        surface.selected = Some(1);
        surface.backdrop = Some(&backdrop);
        let frame = render_history_panel(&surface).expect("render history panel with backdrop");
        assert_eq!((frame.width(), frame.height()), (1280, 720));
        // Blurred snapshot is dimmed by the 45% black mask and composited opaquely.
        assert_eq!(frame.data()[3], 255);
        assert!((i32::from(frame.data()[0]) - 55).abs() <= 1);
        assert!((i32::from(frame.data()[1]) - 82).abs() <= 1);
        assert!((i32::from(frame.data()[2]) - 110).abs() <= 1);

        let layout = history_panel_layout(1280, 720, 96, rows.len(), 0);
        let row = layout.rows[0];
        let slot_x = (row.left + 8 + HISTORY_THUMBNAIL_SLOT_DIP / 2) as usize;
        let slot_y = (row.top + row.height() / 2) as usize;
        let index = (slot_y * frame.width() as usize + slot_x) * 4;
        assert_eq!(frame.data()[index + 3], 255);
        assert!(frame.data()[index + 1] > 200);
        assert!(frame.data()[index] < 60 && frame.data()[index + 2] < 60);

        // Text row without a thumbnail keeps the centered accent badge.
        let text_row = layout.rows[1];
        let badge_x = (text_row.left + 8 + HISTORY_THUMBNAIL_SLOT_DIP / 2) as usize;
        let badge_y = (text_row.top + text_row.height() / 2) as usize;
        assert_accent_pixel(&frame, badge_x, badge_y);
        assert_eq!(
            frame.data()[(badge_y * frame.width() as usize + badge_x) * 4 + 3],
            255
        );

        let mut empty = sample_history_surface(&[], None);
        empty.backdrop = Some(&backdrop);
        let empty_frame = render_history_panel(&empty).expect("render empty history panel");
        assert_eq!(empty_frame.data()[3], 255);
        assert!((i32::from(empty_frame.data()[2]) - 110).abs() <= 1);
    }
}
