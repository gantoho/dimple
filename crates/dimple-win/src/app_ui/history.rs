//! Copy-history overlay: layout, drawing and frame rendering (ADR-0033, ADR-0035, ADR-0036).
//!
//! Split out of `app_ui` so the full-screen overlay and the main-window pages
//! can evolve independently; shared primitives come from the parent module.

use super::*;

/// Fixed width of the history list card in the full-screen overlay (ADR-0035,
/// ADR-0049 thumbnail-first rows).
pub const HISTORY_LIST_WIDTH_DIP: i32 = 380;
/// Matches the screenshot selection mask (`DIM_COLOR` alpha 0.45).
pub const HISTORY_OVERLAY_BACKDROP_ALPHA: u8 = 115;
/// Height of the thumbnail/summary area inside a history list card.
pub const HISTORY_THUMBNAIL_AREA_HEIGHT_DIP: i32 = 104;
/// Preview zoom range relative to the fit-to-viewport baseline (ADR-0049).
pub const HISTORY_PREVIEW_ZOOM_MIN: f32 = 1.0;
pub const HISTORY_PREVIEW_ZOOM_MAX: f32 = 8.0;
pub const HISTORY_PREVIEW_ZOOM_STEP: f32 = 1.25;
const HISTORY_PREVIEW_INSET_DIP: i32 = 8;
/// Full-screen overlays up to 3 MP (including 1920×1080) keep 2× supersampling
/// so small text and rounded controls remain antialiased; larger displays fall
/// back to 1× to keep the temporary canvas memory bounded (ADR-0035, ADR-0078).
const HISTORY_OVERLAY_SUPERSAMPLE_MAX_PIXELS: u64 = 3_000_000;

fn history_overlay_supersample_scale(width: u32, height: u32) -> i32 {
    if u64::from(width) * u64::from(height) <= HISTORY_OVERLAY_SUPERSAMPLE_MAX_PIXELS {
        2
    } else {
        1
    }
}
/// Compact Windows-style clipboard panel geometry (ADR-0057).
pub const COMPACT_CLIPBOARD_WIDTH_DIP: i32 = 360;
pub const COMPACT_CLIPBOARD_MARGIN_DIP: i32 = 12;
/// Gap between the focused input anchor and the compact clipboard panel.
pub const COMPACT_CLIPBOARD_ANCHOR_GAP_DIP: i32 = 8;
const COMPACT_CLIPBOARD_PADDING_DIP: i32 = 10;
const COMPACT_CLIPBOARD_HEADER_HEIGHT_DIP: i32 = 32;
const COMPACT_CLIPBOARD_HEADER_GAP_DIP: i32 = 8;
const COMPACT_CLIPBOARD_ROW_HEIGHT_DIP: i32 = 68;
const COMPACT_CLIPBOARD_ROW_GAP_DIP: i32 = 6;
const COMPACT_CLIPBOARD_FOOTER_HEIGHT_DIP: i32 = 18;
const COMPACT_CLIPBOARD_FOOTER_GAP_DIP: i32 = 6;
const COMPACT_CLIPBOARD_MAX_VISIBLE_ROWS: usize = 5;
const COMPACT_CLIPBOARD_EMPTY_ROWS: usize = 2;
const HISTORY_OVERLAY_MARGIN_DIP: i32 = 16;
const HISTORY_CARD_GAP_DIP: i32 = 12;
const HISTORY_LIST_PADDING_DIP: i32 = 12;
const HISTORY_HEADER_HEIGHT_DIP: i32 = 32;
const HISTORY_HEADER_GAP_DIP: i32 = 10;
const HISTORY_ROW_HEIGHT_DIP: i32 = 148;
const HISTORY_ROW_GAP_DIP: i32 = 8;
const HISTORY_ROW_PADDING_DIP: i32 = 8;
const HISTORY_ROW_CAPTION_GAP_DIP: i32 = 4;
const HISTORY_ROW_BOTTOM_PADDING_DIP: i32 = 4;
const HISTORY_ROW_CONTENT_RADIUS_DIP: f32 = 10.0;
const HISTORY_MAX_VISIBLE_ROWS: usize = 16;
const HISTORY_PREVIEW_PADDING_DIP: i32 = 16;
const HISTORY_PREVIEW_HEADER_DIP: i32 = 24;
const HISTORY_PREVIEW_HEADER_GAP_DIP: i32 = 8;
const HISTORY_PREVIEW_STATUS_DIP: i32 = 20;
const HISTORY_PREVIEW_SECTION_GAP_DIP: i32 = 8;
const HISTORY_BUTTON_HEIGHT_DIP: i32 = 32;
const HISTORY_ACTION_GAP_DIP: i32 = 8;
const HISTORY_ZOOM_GAP_DIP: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAction {
    Clear,
    Close,
    Select(usize),
    Copy,
    Edit,
    ZoomOut,
    ZoomReset,
    ZoomIn,
    Delete,
    Pin,
}

#[derive(Clone, Debug)]
pub struct HistoryPanelLayout {
    pub list_rect: RectI,
    pub preview_rect: RectI,
    pub preview_image_rect: RectI,
    pub preview_status_rect: RectI,
    pub rows_rect: RectI,
    /// Header search-field chrome; the native EDIT popup sits inside
    /// [`history_search_input_rect`] and paints its own text and caret.
    pub search_rect: RectI,
    clear_button: RectI,
    close_button: RectI,
    copy_button: RectI,
    edit_button: RectI,
    zoom_out_button: RectI,
    zoom_reset_button: RectI,
    zoom_in_button: RectI,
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
            (self.copy_button, HistoryAction::Copy),
            (self.edit_button, HistoryAction::Edit),
            (self.zoom_out_button, HistoryAction::ZoomOut),
            (self.zoom_reset_button, HistoryAction::ZoomReset),
            (self.zoom_in_button, HistoryAction::ZoomIn),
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
            HistoryAction::Copy => self.copy_button,
            HistoryAction::Edit => self.edit_button,
            HistoryAction::ZoomOut => self.zoom_out_button,
            HistoryAction::ZoomReset => self.zoom_reset_button,
            HistoryAction::ZoomIn => self.zoom_in_button,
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

#[derive(Clone, Copy, Debug)]
pub struct CompactClipboardSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub rows: &'a [HistoryPanelRow<'a>],
    /// Total history entry count; `rows` contains only entries starting at
    /// `row_start` (ADR-0070 virtualized list).
    pub row_count: usize,
    pub row_start: usize,
    pub scroll: usize,
    pub selected: Option<usize>,
    pub hovered: Option<HistoryAction>,
    pub pressed: Option<HistoryAction>,
    pub clear_confirm: bool,
    pub clear_enabled: bool,
    pub editing: bool,
    /// True when a non-empty search query filters `row_count`; controls the
    /// empty-state wording (no matches vs no history yet).
    pub searching: bool,
    pub status: &'a str,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HistoryPanelRow<'a> {
    pub badge: &'a str,
    /// Caption title: image dimensions or the entry type name.
    pub title: &'a str,
    /// Caption metadata: compressed size or character/line counts.
    pub meta: &'a str,
    /// Wrapped summary shown inside the content area for text entries.
    pub preview_text: &'a str,
    pub thumbnail: Option<&'a Bitmap>,
    pub is_image: bool,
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
    /// Rich-text entries reuse the same card renderer as text pins so the
    /// preview matches the pinned image exactly (ADR-0056).
    RichText {
        text: &'a str,
        bitmap: Option<&'a Bitmap>,
        loading: bool,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct HistoryPanelSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub rows: &'a [HistoryPanelRow<'a>],
    /// Total history entry count; `rows` contains only entries starting at
    /// `row_start` (ADR-0070 virtualized list).
    pub row_count: usize,
    pub row_start: usize,
    pub scroll: usize,
    pub selected: Option<usize>,
    pub hovered: Option<HistoryAction>,
    pub pressed: Option<HistoryAction>,
    pub clear_confirm: bool,
    pub clear_enabled: bool,
    pub copy_enabled: bool,
    pub edit_enabled: bool,
    pub editing: bool,
    pub delete_enabled: bool,
    pub pin_enabled: bool,
    pub zoom_enabled: bool,
    pub preview_zoom: f32,
    pub preview_pan: PointI,
    pub searching: bool,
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
    clear_confirm: bool,
    preview_zoom: f32,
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
    let close_width = dip_px(fit_content_button_width_dip("关闭", dpi), dpi);
    let clear_label = if clear_confirm {
        "确认清空？"
    } else {
        "清空"
    };
    let clear_width = dip_px(fit_content_button_width_dip(clear_label, dpi), dpi);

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
    let search_right = (clear_left - action_gap).max(list_inner_left);
    let search_rect = RectI::new(list_inner_left, header_top, search_right, header_bottom);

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
    let delete_width = dip_px(fit_content_button_width_dip("删除", dpi), dpi);
    let pin_width = dip_px(fit_content_button_width_dip("贴图", dpi), dpi);
    let zoom_out_width = dip_px(symbol_button_width_dip("-", dpi), dpi);
    let zoom_in_width = dip_px(symbol_button_width_dip("+", dpi), dpi);
    let zoom_label = format!("{}%", history_preview_zoom_percent(preview_zoom));
    let zoom_value_width = dip_px(fit_content_button_width_dip(&zoom_label, dpi), dpi);
    let zoom_gap = dip_px(HISTORY_ZOOM_GAP_DIP, dpi);
    let copy_width = dip_px(fit_content_button_width_dip("复制", dpi), dpi);
    let edit_width = dip_px(fit_content_button_width_dip("编辑", dpi), dpi);
    let preview_inner_left = (preview_rect.left + preview_padding).min(preview_rect.right);
    let inner_right = (preview_rect.right - preview_padding).max(preview_inner_left);
    let action_bottom = (preview_rect.bottom - preview_padding).max(preview_rect.top);
    let action_top = (action_bottom - button_height).max(preview_rect.top);
    let pin_left = (inner_right - pin_width).max(preview_inner_left);
    let pin_button = RectI::new(pin_left, action_top, inner_right, action_bottom);
    let delete_right = (pin_left - action_gap).max(preview_inner_left);
    let delete_left = (delete_right - delete_width).max(preview_inner_left);
    let delete_button = RectI::new(delete_left, action_top, delete_right, action_bottom);
    let left_limit = (delete_left - action_gap).max(preview_inner_left);
    let clamp_left_button = |left: i32, right: i32| {
        RectI::new(
            left,
            action_top,
            right.min(left_limit).max(left),
            action_bottom,
        )
    };
    let zoom_out_left = preview_inner_left;
    let zoom_out_button = clamp_left_button(zoom_out_left, zoom_out_left + zoom_out_width);
    let zoom_reset_left = zoom_out_button.right + zoom_gap;
    let zoom_reset_button = clamp_left_button(zoom_reset_left, zoom_reset_left + zoom_value_width);
    let zoom_in_left = zoom_reset_button.right + zoom_gap;
    let zoom_in_button = clamp_left_button(zoom_in_left, zoom_in_left + zoom_in_width);
    let copy_left = zoom_in_button.right + action_gap;
    let copy_button = clamp_left_button(copy_left, copy_left + copy_width);
    let edit_left = copy_button.right + action_gap;
    let edit_button = clamp_left_button(edit_left, edit_left + edit_width);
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
        search_rect,
        clear_button,
        close_button,
        copy_button,
        edit_button,
        zoom_out_button,
        zoom_reset_button,
        zoom_in_button,
        delete_button,
        pin_button,
        row_start,
        rows,
    }
}

/// Screen-relative input rectangle inside the rendered search-field chrome.
/// The native single-line EDIT is inset so the custom rounded border stays
/// visible around it.
pub fn history_search_input_rect(layout: &HistoryPanelLayout, dpi: u32) -> RectI {
    let dpi = dpi.max(96);
    let rect = layout.search_rect;
    let horizontal = dip_px(8, dpi);
    let vertical = dip_px(4, dpi);
    let left = rect.left.saturating_add(horizontal).min(rect.right);
    let right = rect.right.saturating_sub(horizontal).max(left);
    let top = rect.top.saturating_add(vertical).min(rect.bottom);
    let bottom = rect.bottom.saturating_sub(vertical).max(top);
    RectI::new(left, top, right, bottom)
}

/// Geometry of the text re-edit card shown over either history panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEditLayout {
    pub card: RectI,
    pub title: RectI,
    pub input: RectI,
    pub hint: RectI,
}

/// Computes the centered edit card and its inner text area for the current
/// panel geometry. The native EDIT popup is positioned over `input`; the
/// renderer draws the surrounding card, title and hint.
pub fn history_edit_layout(width: u32, height: u32, dpi: u32, compact: bool) -> HistoryEditLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    let (margin, padding, title_height, hint_height, gap, max_width, max_height) = if compact {
        (6, 10, 22, 16, 4, 0, 0)
    } else {
        (24, 16, 26, 18, 8, 560, 320)
    };
    let margin = dip_px(margin, dpi);
    let padding = dip_px(padding, dpi);
    let title_height = dip_px(title_height, dpi);
    let hint_height = dip_px(hint_height, dpi);
    let gap = dip_px(gap, dpi);
    let available_width = (width_i - margin * 2).max(1);
    let available_height = (height_i - margin * 2).max(1);
    let card_width = if compact {
        available_width
    } else {
        dip_px(max_width, dpi).min(available_width).max(1)
    };
    let card_height = if compact {
        available_height
    } else {
        dip_px(max_height, dpi).min(available_height).max(1)
    };
    let card_left = ((width_i - card_width) / 2).max(0);
    let card_top = ((height_i - card_height) / 2).max(0);
    let card = RectI::new(
        card_left,
        card_top,
        card_left + card_width,
        card_top + card_height,
    );
    let inner_left = (card.left + padding).min(card.right);
    let inner_right = (card.right - padding).max(inner_left);
    let title_top = (card.top + padding).min(card.bottom);
    let title_bottom = (title_top + title_height).min(card.bottom);
    let hint_bottom = (card.bottom - padding).max(title_bottom);
    let hint_top = (hint_bottom - hint_height).max(title_bottom);
    let input_top = (title_bottom + gap).min(hint_top);
    let input_bottom = (hint_top - gap).max(input_top);
    HistoryEditLayout {
        card,
        title: RectI::new(inner_left, title_top, inner_right, title_bottom),
        input: RectI::new(inner_left, input_top, inner_right, input_bottom),
        hint: RectI::new(inner_left, hint_top, inner_right, hint_bottom),
    }
}

/// Background ARGB of the native EDIT popup used for history text editing;
/// matches `preview_bg` in the rendered edit card for each theme.
pub const fn history_edit_background(theme: Theme) -> u32 {
    match theme {
        Theme::Light => 0xFFF1_F3F6,
        Theme::Dark => 0xFF1E_2126,
    }
}

/// Text ARGB of the native EDIT popup used for history text editing; matches
/// `text_primary` in the rendered edit card for each theme.
pub const fn history_edit_text_color(theme: Theme) -> u32 {
    match theme {
        Theme::Light => 0xFF14_161A,
        Theme::Dark => 0xFFF6_F7F9,
    }
}

/// Scrollbar track ARGB for the native history-edit box; matches `divider`.
pub const fn history_edit_scrollbar_track(theme: Theme) -> u32 {
    match theme {
        Theme::Light => 0xFFEC_EEF2,
        Theme::Dark => 0xFF2A_2C32,
    }
}

/// Scrollbar thumb ARGB for the native history-edit box; matches
/// `checkbox_border` used by the history list's slim scrollbar.
pub const fn history_edit_scrollbar_thumb(theme: Theme) -> u32 {
    match theme {
        Theme::Light => 0xFFC2_C9D3,
        Theme::Dark => 0xFF3F_444D,
    }
}

/// Height of the compact clipboard panel in DIPs for `entry_count` entries.
pub fn compact_clipboard_height_dip(entry_count: usize) -> i32 {
    let content_rows = if entry_count == 0 {
        COMPACT_CLIPBOARD_EMPTY_ROWS
    } else {
        entry_count.min(COMPACT_CLIPBOARD_MAX_VISIBLE_ROWS)
    };
    let rows = content_rows as i32;
    let gaps = content_rows.saturating_sub(1) as i32;
    2 * COMPACT_CLIPBOARD_PADDING_DIP
        + COMPACT_CLIPBOARD_HEADER_HEIGHT_DIP
        + COMPACT_CLIPBOARD_HEADER_GAP_DIP
        + rows * COMPACT_CLIPBOARD_ROW_HEIGHT_DIP
        + gaps * COMPACT_CLIPBOARD_ROW_GAP_DIP
        + COMPACT_CLIPBOARD_FOOTER_GAP_DIP
        + COMPACT_CLIPBOARD_FOOTER_HEIGHT_DIP
}

/// Bottom-right anchored bounds of the compact clipboard within `work_area`.
pub fn compact_clipboard_bounds_for(work_area: RectI, dpi: u32, entry_count: usize) -> RectI {
    let dpi = dpi.max(96);
    let margin = dip_px(COMPACT_CLIPBOARD_MARGIN_DIP, dpi);
    let available_width = (work_area.width() - 2 * margin).max(1);
    let available_height = (work_area.height() - 2 * margin).max(1);
    let width = dip_px(COMPACT_CLIPBOARD_WIDTH_DIP, dpi)
        .min(available_width)
        .max(1);
    let height = dip_px(compact_clipboard_height_dip(entry_count), dpi)
        .min(available_height)
        .max(1);
    let right = work_area.right - margin;
    let bottom = work_area.bottom - margin;
    RectI::new(right - width, bottom - height, right, bottom)
}

/// Bounds of the compact clipboard placed next to a focused input anchor
/// (ADR-0061). The panel prefers below the anchor, falls back above it, and
/// stays within `work_area` margins so the taskbar is never covered.
pub fn compact_clipboard_bounds_near(
    work_area: RectI,
    dpi: u32,
    entry_count: usize,
    anchor: RectI,
) -> RectI {
    let dpi = dpi.max(96);
    let margin = dip_px(COMPACT_CLIPBOARD_MARGIN_DIP, dpi);
    let gap = dip_px(COMPACT_CLIPBOARD_ANCHOR_GAP_DIP, dpi);
    let min_left = work_area.left.saturating_add(margin);
    let max_right = work_area.right.saturating_sub(margin);
    let min_top = work_area.top.saturating_add(margin);
    let max_bottom = work_area.bottom.saturating_sub(margin);
    let available_width = max_right.saturating_sub(min_left).max(1);
    let available_height = max_bottom.saturating_sub(min_top).max(1);
    let width = dip_px(COMPACT_CLIPBOARD_WIDTH_DIP, dpi)
        .min(available_width)
        .max(1);
    let height = dip_px(compact_clipboard_height_dip(entry_count), dpi)
        .min(available_height)
        .max(1);
    let max_left = max_right.saturating_sub(width).max(min_left);
    let left = anchor.left.clamp(min_left, max_left);
    let max_top = max_bottom.saturating_sub(height).max(min_top);
    let below = anchor.bottom.saturating_add(gap);
    let above = anchor.top.saturating_sub(gap).saturating_sub(height);
    let top = if below <= max_top {
        below.max(min_top)
    } else if above >= min_top {
        above
    } else {
        let below_space = max_bottom.saturating_sub(below);
        let above_space = anchor.top.saturating_sub(gap).saturating_sub(min_top);
        if below_space >= above_space {
            below.clamp(min_top, max_top)
        } else {
            above.clamp(min_top, max_top)
        }
    };
    RectI::new(
        left,
        top,
        left.saturating_add(width),
        top.saturating_add(height),
    )
}

/// Layout of the compact clipboard panel. It reuses the full-history layout
/// type so hit testing and row selection share the same actions (ADR-0057).
pub fn compact_clipboard_layout(
    width: u32,
    height: u32,
    dpi: u32,
    entry_count: usize,
    scroll: usize,
    clear_confirm: bool,
) -> HistoryPanelLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    let list_rect = RectI::new(0, 0, width_i, height_i);
    let padding = dip_px(COMPACT_CLIPBOARD_PADDING_DIP, dpi);
    let header_height = dip_px(COMPACT_CLIPBOARD_HEADER_HEIGHT_DIP, dpi);
    let header_gap = dip_px(COMPACT_CLIPBOARD_HEADER_GAP_DIP, dpi);
    let footer_gap = dip_px(COMPACT_CLIPBOARD_FOOTER_GAP_DIP, dpi);
    let footer_height = dip_px(COMPACT_CLIPBOARD_FOOTER_HEIGHT_DIP, dpi);
    let action_gap = dip_px(6, dpi);
    let close_width = dip_px(fit_content_button_width_dip("关闭", dpi), dpi);
    let clear_label = if clear_confirm {
        "确认清空？"
    } else {
        "清空"
    };
    let clear_width = dip_px(fit_content_button_width_dip(clear_label, dpi), dpi);

    let inner_left = (list_rect.left + padding).min(list_rect.right);
    let inner_right = (list_rect.right - padding).max(list_rect.left);
    let header_top = (list_rect.top + padding).min(list_rect.bottom);
    let header_bottom = (header_top + header_height).min(list_rect.bottom);
    let close_right = inner_right;
    let close_left = (close_right - close_width).max(inner_left);
    let close_button = RectI::new(close_left, header_top, close_right, header_bottom);
    let clear_right = (close_left - action_gap).max(inner_left);
    let clear_left = (clear_right - clear_width).max(inner_left);
    let clear_button = RectI::new(clear_left, header_top, clear_right, header_bottom);
    let search_right = (clear_left - action_gap).max(inner_left);
    let search_rect = RectI::new(inner_left, header_top, search_right, header_bottom);

    let footer_bottom = (list_rect.bottom - padding).max(list_rect.top);
    let footer_top = (footer_bottom - footer_height).max(list_rect.top);
    let rows_top = (header_bottom + header_gap).min(list_rect.bottom);
    let rows_bottom = (footer_top - footer_gap).max(rows_top);
    let rows_height = rows_bottom - rows_top;
    let row_height = dip_px(COMPACT_CLIPBOARD_ROW_HEIGHT_DIP, dpi).max(1);
    let row_gap = dip_px(COMPACT_CLIPBOARD_ROW_GAP_DIP, dpi).max(0);
    let available_rows = if rows_height >= row_height {
        ((rows_height + row_gap) / (row_height + row_gap)).max(1) as usize
    } else {
        0
    };
    let visible_rows = available_rows
        .min(COMPACT_CLIPBOARD_MAX_VISIBLE_ROWS)
        .min(entry_count);
    let rows_rect = RectI::new(inner_left, rows_top, inner_right, rows_bottom);
    let row_start = scroll.min(entry_count.saturating_sub(visible_rows));
    let row_width = rows_rect.width().max(0);
    let rows = (0..visible_rows)
        .map(|offset| {
            let row_top = rows_rect.top + offset as i32 * (row_height + row_gap);
            RectI::new(
                rows_rect.left,
                row_top,
                rows_rect.left + row_width,
                row_top + row_height,
            )
        })
        .collect();
    let empty = RectI::new(0, 0, 0, 0);
    HistoryPanelLayout {
        list_rect,
        preview_rect: empty,
        preview_image_rect: empty,
        preview_status_rect: empty,
        rows_rect,
        search_rect,
        clear_button,
        close_button,
        copy_button: empty,
        edit_button: empty,
        zoom_out_button: empty,
        zoom_reset_button: empty,
        zoom_in_button: empty,
        delete_button: empty,
        pin_button: empty,
        row_start,
        rows,
    }
}

/// Inner preview viewport after the 8 DIP inset, in physical client pixels.
pub fn history_preview_viewport(layout: &HistoryPanelLayout, dpi: u32) -> RectI {
    let rect = layout.preview_image_rect;
    let inset = dip_px(HISTORY_PREVIEW_INSET_DIP, dpi);
    let left = rect.left.saturating_add(inset);
    let top = rect.top.saturating_add(inset);
    let right = (rect.right - inset).max(left);
    let bottom = (rect.bottom - inset).max(top);
    RectI::new(left, top, right, bottom)
}

/// Fits an image into `viewport` while preserving aspect ratio (zoom 1.0).
pub fn history_preview_fit_rect(viewport: RectI, source_width: u32, source_height: u32) -> RectI {
    let empty = RectI::new(viewport.left, viewport.top, viewport.left, viewport.top);
    if viewport.is_empty() || viewport.width() <= 0 || viewport.height() <= 0 {
        return empty;
    }
    if source_width == 0 || source_height == 0 {
        return empty;
    }
    let available_width = i64::from(viewport.width());
    let available_height = i64::from(viewport.height());
    let source_width = i64::from(source_width);
    let source_height = i64::from(source_height);
    let (dest_width, dest_height) =
        if available_width * source_height <= available_height * source_width {
            let height = (source_height * available_width / source_width)
                .max(1)
                .min(available_height) as i32;
            (available_width as i32, height)
        } else {
            let width = (source_width * available_height / source_height)
                .max(1)
                .min(available_width) as i32;
            (width, available_height as i32)
        };
    let left = viewport.left + (viewport.width() - dest_width) / 2;
    let top = viewport.top + (viewport.height() - dest_height) / 2;
    RectI::new(left, top, left + dest_width, top + dest_height)
}

pub fn clamp_history_preview_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return HISTORY_PREVIEW_ZOOM_MIN;
    }
    zoom.clamp(HISTORY_PREVIEW_ZOOM_MIN, HISTORY_PREVIEW_ZOOM_MAX)
}

pub fn history_preview_zoom_percent(zoom: f32) -> u32 {
    (clamp_history_preview_zoom(zoom) * 100.0)
        .round()
        .max(100.0) as u32
}

/// Keeps the zoomed image covering the viewport when panned.
pub fn clamp_history_preview_pan(pan: PointI, viewport: RectI, fit: RectI, zoom: f32) -> PointI {
    let zoom = clamp_history_preview_zoom(zoom);
    let scaled_width = (fit.width() as f32 * zoom).round() as i64;
    let scaled_height = (fit.height() as f32 * zoom).round() as i64;
    let max_x = ((scaled_width - i64::from(viewport.width())) / 2).max(0);
    let max_y = ((scaled_height - i64::from(viewport.height())) / 2).max(0);
    let max_x = i32::try_from(max_x).unwrap_or(i32::MAX);
    let max_y = i32::try_from(max_y).unwrap_or(i32::MAX);
    PointI::new(pan.x.clamp(-max_x, max_x), pan.y.clamp(-max_y, max_y))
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

fn draw_history_search_chrome(dc: HDC, rect: RectI, unit: f32) -> Result<(), WinError> {
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    let left = ss(rect.left);
    let top = ss(rect.top);
    let right = ss(rect.right);
    let bottom = ss(rect.bottom);
    let radius = 8.0 * unit;
    fill_round_rect_ss(dc, left, top, right, bottom, radius, col!(preview_bg))?;
    stroke_round_rect_ss(
        dc,
        left,
        top,
        right,
        bottom,
        radius,
        col!(divider),
        (1.0 * unit).round().max(1.0) as i32,
    )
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
    let (label_left, label_right) = button_label_horizontal_bounds(left, right, unit);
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
            label_left,
            top,
            label_right,
            bottom,
            &fonts.label,
            text_color,
            single_center_vcenter_ellipsis(),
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
        label_left,
        top,
        label_right,
        bottom,
        &fonts.label,
        text_color,
        single_center_vcenter_ellipsis(),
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
    let radius = 12.0 * unit;
    let background = if pressed && hovered {
        col!(row_pressed_bg)
    } else if selected {
        col!(selection_bg)
    } else if hovered {
        col!(row_hover_bg)
    } else {
        col!(preview_bg)
    };
    fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;

    let padding = (HISTORY_ROW_PADDING_DIP as f32 * unit).round() as i32;
    let content_left = left + padding;
    let content_right = right - padding;
    let content_top = top + padding;
    let content_height = (HISTORY_THUMBNAIL_AREA_HEIGHT_DIP as f32 * unit).round() as i32;
    let content_bottom = (content_top + content_height).min(bottom);
    fill_round_rect_ss(
        dc,
        content_left,
        content_top,
        content_right,
        content_bottom,
        HISTORY_ROW_CONTENT_RADIUS_DIP * unit,
        col!(bg),
    )?;
    if row.is_image {
        if let Some(thumbnail) = row.thumbnail.filter(|bitmap| !bitmap.is_empty()) {
            let inset = (4.0 * unit).round() as i32;
            let stage_left = content_left + inset;
            let stage_top = content_top + inset;
            let stage_right = content_right - inset;
            let stage_bottom = content_bottom - inset;
            let stage_width = i64::from((stage_right - stage_left).max(0));
            let stage_height = i64::from((stage_bottom - stage_top).max(0));
            if stage_width > 0 && stage_height > 0 {
                let source_width = i64::from(thumbnail.width().max(1));
                let source_height = i64::from(thumbnail.height().max(1));
                let (dest_width, dest_height) =
                    if stage_width * source_height <= stage_height * source_width {
                        let height = (source_height * stage_width / source_width)
                            .max(1)
                            .min(stage_height) as i32;
                        (stage_width as i32, height)
                    } else {
                        let width = (source_width * stage_height / source_height)
                            .max(1)
                            .min(stage_width) as i32;
                        (width, stage_height as i32)
                    };
                let dest_left = stage_left + ((stage_right - stage_left) - dest_width) / 2;
                let dest_top = stage_top + ((stage_bottom - stage_top) - dest_height) / 2;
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
            }
        } else {
            let badge_width = (44.0 * unit).round() as i32;
            let badge_height = (30.0 * unit).round() as i32;
            let badge_left = content_left + ((content_right - content_left) - badge_width) / 2;
            let badge_top = content_top + ((content_bottom - content_top) - badge_height) / 2;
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
                8.0 * unit,
                badge_background,
            )?;
            draw_text_ss(
                dc,
                row.badge,
                badge_left,
                badge_top,
                badge_left + badge_width,
                badge_top + badge_height,
                &fonts.label,
                badge_text,
                single_center_vcenter(),
            )?;
        }
    } else {
        let inset = (10.0 * unit).round() as i32;
        let text_left = content_left + inset;
        let text_top = content_top + inset;
        let text_right = content_right - inset;
        let text_bottom = content_bottom - inset;
        if text_right > text_left && text_bottom > text_top {
            draw_text_ss(
                dc,
                row.preview_text,
                text_left,
                text_top,
                text_right,
                text_bottom,
                &fonts.label,
                col!(text_primary),
                wrap_left_top(),
            )?;
        }
    }

    let caption_gap = (HISTORY_ROW_CAPTION_GAP_DIP as f32 * unit).round() as i32;
    let caption_bottom = (bottom - (HISTORY_ROW_BOTTOM_PADDING_DIP as f32 * unit).round() as i32)
        .max(content_bottom + caption_gap);
    let caption_top = (content_bottom + caption_gap).min(caption_bottom);
    let caption_inset = (2.0 * unit).round() as i32;
    let badge_width = (20.0 * unit).round() as i32;
    let badge_left = content_left + caption_inset;
    draw_text_ss(
        dc,
        row.badge,
        badge_left,
        caption_top,
        badge_left + badge_width,
        caption_bottom,
        &fonts.caption,
        col!(accent_text),
        single_left_vcenter(),
    )?;
    let caption_left = badge_left + badge_width;
    let caption_right = content_right - caption_inset;
    let caption_width = (caption_right - caption_left).max(0);
    let meta_width = if row.meta.is_empty() {
        0
    } else {
        (caption_width * 38 / 100).max(0)
    };
    let meta_gap = if meta_width > 0 {
        (6.0 * unit).round() as i32
    } else {
        0
    };
    let title_right = (caption_right - meta_width - meta_gap).max(caption_left);
    draw_text_ss(
        dc,
        row.title,
        caption_left,
        caption_top,
        title_right,
        caption_bottom,
        &fonts.status,
        if selected {
            col!(text_primary)
        } else {
            col!(text_secondary)
        },
        single_left_vcenter_ellipsis(),
    )?;
    if meta_width > 0 {
        draw_text_ss(
            dc,
            row.meta,
            caption_right - meta_width,
            caption_top,
            caption_right,
            caption_bottom,
            &fonts.status,
            col!(text_secondary),
            single_right_vcenter_ellipsis(),
        )?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryScrollbarGeometry {
    pub track: RectI,
    pub thumb: RectI,
}

fn history_scrollbar_geometry_px(
    list_rect: RectI,
    rows_rect: RectI,
    unit: f32,
    total: usize,
    visible: usize,
    row_start: usize,
) -> Option<HistoryScrollbarGeometry> {
    if total <= visible || visible == 0 {
        return None;
    }
    let track_width = (4.0 * unit).round().max(2.0) as i32;
    let track_right = list_rect.right - (5.0 * unit).round() as i32;
    let track_left = track_right - track_width;
    let track_inset = (2.0 * unit).round() as i32;
    let track_top = rows_rect.top + track_inset;
    let track_bottom = rows_rect.bottom - track_inset;
    let track_height = track_bottom - track_top;
    if track_height <= 0 || track_right <= track_left {
        return None;
    }
    let min_thumb = ((24.0 * unit).round() as i32).min(track_height);
    let thumb_height = ((track_height as usize * visible / total) as i32)
        .max(min_thumb)
        .min(track_height);
    let max_scroll = total.saturating_sub(visible) as i64;
    let offset =
        (track_height - thumb_height) as i64 * row_start.min(total) as i64 / max_scroll.max(1);
    let thumb_top = track_top + offset as i32;
    Some(HistoryScrollbarGeometry {
        track: RectI::new(track_left, track_top, track_right, track_bottom),
        thumb: RectI::new(track_left, thumb_top, track_right, thumb_top + thumb_height),
    })
}

/// Physical client-space geometry of the history list scrollbar; used both
/// for drawing and pointer drag hit testing.
pub fn history_scrollbar_geometry(
    layout: &HistoryPanelLayout,
    dpi: u32,
    total: usize,
    visible: usize,
    row_start: usize,
) -> Option<HistoryScrollbarGeometry> {
    let unit = dpi.max(96) as f32 / 96.0;
    history_scrollbar_geometry_px(
        layout.list_rect,
        layout.rows_rect,
        unit,
        total,
        visible,
        row_start,
    )
}

fn draw_history_scrollbar(
    dc: HDC,
    list_rect: RectI,
    rows_rect: RectI,
    dpi: u32,
    total: usize,
    visible: usize,
    row_start: usize,
) -> Result<(), WinError> {
    let unit = dpi.max(96) as f32 / 96.0;
    let Some(geometry) =
        history_scrollbar_geometry_px(list_rect, rows_rect, unit, total, visible, row_start)
    else {
        return Ok(());
    };
    let left = ss(geometry.track.left);
    let right = ss(geometry.track.right);
    let radius = (right - left) as f32 * 0.5;
    fill_round_rect_ss(
        dc,
        left,
        ss(geometry.track.top),
        right,
        ss(geometry.track.bottom),
        radius,
        col!(divider),
    )?;
    fill_round_rect_ss(
        dc,
        left,
        ss(geometry.thumb.top),
        right,
        ss(geometry.thumb.bottom),
        radius,
        col!(checkbox_border),
    )
}

pub(super) fn draw_scaled_bitmap_ss(dc: HDC, bitmap: &Bitmap, dest: RectI) -> Result<(), WinError> {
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
    let dib = OwnedBitmap::from_raw(raw);
    if bits.is_null() {
        return Err(WinError::invalid("history preview DIB bits"));
    }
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
    crate::raster::mark_gdi_dirty();
    if !blended.as_bool() {
        return Err(WinError::last_os_error("GdiAlphaBlend(history preview)"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_history_preview_content(
    dc: HDC,
    layout: &HistoryPanelLayout,
    dpi: u32,
    unit: f32,
    fonts: &Fonts,
    preview: Option<HistoryPreviewContent<'_>>,
    zoom: f32,
    pan: PointI,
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
        }) => draw_preview_bitmap_ss(dc, layout, dpi, bitmap, zoom, pan, true),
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
        Some(HistoryPreviewContent::RichText {
            bitmap: Some(bitmap),
            ..
        }) => draw_preview_bitmap_ss(dc, layout, dpi, bitmap, 1.0, PointI::default(), false),
        Some(HistoryPreviewContent::RichText {
            bitmap: None,
            loading: true,
            ..
        }) => {
            let mid = (ss(rect.top) + ss(rect.bottom)) / 2;
            let line = (10.0 * unit).round() as i32;
            draw_text_ss(
                dc,
                "正在生成文字预览…",
                center_x_left,
                mid - line,
                center_x_right,
                mid + line,
                &fonts.status,
                col!(text_secondary),
                single_center_vcenter(),
            )
        }
        Some(HistoryPreviewContent::RichText {
            text,
            bitmap: None,
            loading: false,
        }) => {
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

/// Fits a rich-text preview card without enlarging it past its rendered 1:1
/// pixel size. Large cards still shrink to the viewport; small cards stay
/// centered at native size so 14 px body text is not stretched into blur.
fn history_preview_fit_rect_no_upscale(
    viewport: RectI,
    bitmap_width: u32,
    bitmap_height: u32,
) -> RectI {
    if viewport.is_empty() || viewport.width() <= 0 || viewport.height() <= 0 {
        return RectI::new(viewport.left, viewport.top, viewport.left, viewport.top);
    }
    let width = i32::try_from(bitmap_width).unwrap_or(i32::MAX).max(1);
    let height = i32::try_from(bitmap_height).unwrap_or(i32::MAX).max(1);
    if width <= viewport.width() && height <= viewport.height() {
        let left = viewport.left + (viewport.width() - width) / 2;
        let top = viewport.top + (viewport.height() - height) / 2;
        RectI::new(left, top, left + width, top + height)
    } else {
        history_preview_fit_rect(viewport, bitmap_width, bitmap_height)
    }
}

fn draw_preview_bitmap_ss(
    dc: HDC,
    layout: &HistoryPanelLayout,
    dpi: u32,
    bitmap: &Bitmap,
    zoom: f32,
    pan: PointI,
    allow_upscale: bool,
) -> Result<(), WinError> {
    if bitmap.is_empty() {
        return Ok(());
    }
    let viewport = history_preview_viewport(layout, dpi);
    if viewport.is_empty() {
        return Ok(());
    }
    let fit = if allow_upscale {
        history_preview_fit_rect(viewport, bitmap.width(), bitmap.height())
    } else {
        history_preview_fit_rect_no_upscale(viewport, bitmap.width(), bitmap.height())
    };
    if fit.is_empty() {
        return Ok(());
    }
    let zoom = clamp_history_preview_zoom(zoom);
    let pan = clamp_history_preview_pan(pan, viewport, fit, zoom);
    let dest_width = ((fit.width() as f32 * zoom).round() as i32).max(1);
    let dest_height = ((fit.height() as f32 * zoom).round() as i32).max(1);
    let center_x = fit.left + fit.width() / 2;
    let center_y = fit.top + fit.height() / 2;
    let dest_left = ss(center_x - dest_width / 2 + pan.x);
    let dest_top = ss(center_y - dest_height / 2 + pan.y);
    let dest = RectI::new(
        dest_left,
        dest_top,
        dest_left + ss(dest_width),
        dest_top + ss(dest_height),
    );
    let clip = RectI::new(
        ss(viewport.left),
        ss(viewport.top),
        ss(viewport.right),
        ss(viewport.bottom),
    );
    // SAFETY: `dc` is the live canvas DC for this frame; the state is restored
    // below before returning.
    let saved = unsafe { SaveDC(dc) };
    if saved == 0 {
        return Err(WinError::last_os_error("SaveDC(history preview clip)"));
    }
    // SAFETY: `dc` is live and `clip` is in the same supersampled coordinates
    // as `dest`.
    let clip_result =
        unsafe { IntersectClipRect(dc, clip.left, clip.top, clip.right, clip.bottom) };
    let result = if clip_result.0 != 0 {
        draw_scaled_bitmap_ss(dc, bitmap, dest)
    } else {
        Ok(())
    };
    // SAFETY: Restores the state saved above on the same DC.
    unsafe {
        let _ = RestoreDC(dc, saved);
    }
    result
}

/// Renders the compact clipboard panel with transparent rounded corners
/// (ADR-0057). Content follows the current light/dark theme.
fn draw_history_edit_card(
    dc: HDC,
    width: u32,
    height: u32,
    dpi: u32,
    unit: f32,
    fonts: &Fonts,
    compact: bool,
) -> Result<(), WinError> {
    let edit = history_edit_layout(width, height, dpi, compact);
    let border_px = (1.0 * unit).round().max(1.0) as i32;
    fill_round_rect_ss(
        dc,
        ss(edit.card.left),
        ss(edit.card.top),
        ss(edit.card.right),
        ss(edit.card.bottom),
        12.0 * unit,
        col!(card_bg),
    )?;
    stroke_round_rect_ss(
        dc,
        ss(edit.card.left),
        ss(edit.card.top),
        ss(edit.card.right),
        ss(edit.card.bottom),
        12.0 * unit,
        col!(accent),
        border_px,
    )?;
    fill_round_rect_ss(
        dc,
        ss(edit.input.left),
        ss(edit.input.top),
        ss(edit.input.right),
        ss(edit.input.bottom),
        6.0 * unit,
        col!(preview_bg),
    )?;
    let outline = dip_px(1, dpi);
    stroke_round_rect_ss(
        dc,
        ss(edit.input.left - outline),
        ss(edit.input.top - outline),
        ss(edit.input.right + outline),
        ss(edit.input.bottom + outline),
        6.0 * unit,
        col!(divider),
        border_px,
    )?;
    draw_text_ss(
        dc,
        "编辑文字",
        ss(edit.title.left),
        ss(edit.title.top),
        ss(edit.title.right),
        ss(edit.title.bottom),
        &fonts.heading,
        col!(text_primary),
        single_left_vcenter(),
    )?;
    draw_text_ss(
        dc,
        "Ctrl+Enter 确定 · Esc 取消",
        ss(edit.hint.left),
        ss(edit.hint.top),
        ss(edit.hint.right),
        ss(edit.hint.bottom),
        &fonts.status,
        col!(text_secondary),
        single_left_vcenter(),
    )?;
    Ok(())
}

pub fn render_compact_clipboard(surface: &CompactClipboardSurface<'_>) -> Result<Bitmap, WinError> {
    set_palette(surface.theme);
    if surface.width == 0 || surface.height == 0 {
        return Err(WinError::invalid("compact clipboard bitmap dimensions"));
    }
    let dpi = surface.dpi.max(1);
    let width_i =
        i32::try_from(surface.width).map_err(|_| WinError::invalid("compact clipboard width"))?;
    let height_i =
        i32::try_from(surface.height).map_err(|_| WinError::invalid("compact clipboard height"))?;
    let scale = history_overlay_supersample_scale(surface.width, surface.height);
    let _scale_guard = RenderScaleGuard::enter(scale);
    let mut canvas = DibCanvas::new(width_i, height_i)?;
    let mut white_canvas = DibCanvas::new(width_i, height_i)?;
    canvas.fill_solid_color(rgb(0x00, 0x00, 0x00));
    white_canvas.fill_solid_color(rgb(255, 255, 255));
    let unit = dpi as f32 / 96.0 * render_scale() as f32;
    let fonts = Fonts::new(unit)?;
    let layout = compact_clipboard_layout(
        surface.width,
        surface.height,
        dpi,
        surface.row_count,
        surface.scroll,
        surface.clear_confirm,
    );

    let draw_contents = |dc: HDC| -> Result<(), WinError> {
        let padding = dip_px(COMPACT_CLIPBOARD_PADDING_DIP, dpi);
        let panel_left = ss(layout.list_rect.left);
        let panel_top = ss(layout.list_rect.top);
        let panel_right = ss(layout.list_rect.right);
        let panel_bottom = ss(layout.list_rect.bottom);
        let radius = 12.0 * unit;
        fill_round_rect_ss(
            dc,
            panel_left,
            panel_top,
            panel_right,
            panel_bottom,
            radius,
            col!(bg),
        )?;
        stroke_round_rect_ss(
            dc,
            panel_left,
            panel_top,
            panel_right,
            panel_bottom,
            radius,
            col!(divider),
            (1.0 * unit).round().max(1.0) as i32,
        )?;

        draw_history_search_chrome(dc, layout.search_rect, unit)?;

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

        if surface.row_count == 0 {
            let mid = (ss(layout.rows_rect.top) + ss(layout.rows_rect.bottom)) / 2;
            let line = (10.0 * unit).round() as i32;
            draw_text_ss(
                dc,
                if surface.searching {
                    "没有匹配的剪贴板内容"
                } else {
                    "暂无复制历史"
                },
                ss(layout.rows_rect.left),
                mid - line,
                ss(layout.rows_rect.right),
                mid + line,
                &fonts.label,
                col!(text_secondary),
                single_center_vcenter(),
            )?;
        } else {
            for offset in 0..layout.visible_rows() {
                let index = layout.row_start + offset;
                let Some(row) = index
                    .checked_sub(surface.row_start)
                    .and_then(|relative| surface.rows.get(relative))
                else {
                    continue;
                };
                let Some(rect) = layout.rows.get(offset).copied() else {
                    continue;
                };
                let selected = surface.selected == Some(index);
                let hovered = surface.hovered == Some(HistoryAction::Select(index));
                let pressed = surface.pressed == Some(HistoryAction::Select(index)) && hovered;
                draw_compact_history_row(dc, rect, unit, &fonts, row, selected, hovered, pressed)?;
            }
            draw_history_scrollbar(
                dc,
                layout.list_rect,
                layout.rows_rect,
                dpi,
                surface.row_count,
                layout.visible_rows(),
                layout.row_start,
            )?;
        }

        let footer_height = dip_px(COMPACT_CLIPBOARD_FOOTER_HEIGHT_DIP, dpi);
        let footer_bottom = layout.list_rect.bottom - padding;
        let footer_top = (footer_bottom - footer_height).max(layout.list_rect.top);
        let footer_text = if !surface.status.is_empty() {
            surface.status
        } else if surface.row_count == 0 {
            if surface.searching {
                "按 Esc 清除搜索"
            } else {
                "复制文字或图片后会记录在这里"
            }
        } else {
            "点击粘贴 · F2/右键编辑，右键贴图/删除"
        };
        let footer_color = if !surface.status.is_empty() && warning_status(surface.status) {
            col!(warning_text)
        } else {
            col!(text_secondary)
        };
        let footer_left = ss(layout.list_rect.left + padding);
        let footer_right = ss(layout.list_rect.right - padding);
        draw_text_ss(
            dc,
            footer_text,
            footer_left,
            ss(footer_top),
            footer_right,
            ss(footer_bottom),
            &fonts.status,
            footer_color,
            single_left_vcenter_ellipsis(),
        )?;
        if surface.editing {
            draw_history_edit_card(dc, surface.width, surface.height, dpi, unit, &fonts, true)?;
        }
        Ok(())
    };

    {
        let _raster = canvas.raster_guard();
        draw_contents(canvas.memory.hdc)?;
    }
    {
        let _raster = white_canvas.raster_guard();
        draw_contents(white_canvas.memory.hdc)?;
    }
    let output = canvas.downsample_overlay(&white_canvas, surface.width, surface.height, 0, None);
    Bitmap::from_bgra8(surface.width, surface.height, output)
        .map_err(|_| WinError::invalid("compact clipboard bitmap pixels"))
}

#[allow(clippy::too_many_arguments)]
fn draw_compact_history_row(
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
    let radius = 10.0 * unit;
    let background = if pressed && hovered {
        col!(row_pressed_bg)
    } else if selected {
        col!(selection_bg)
    } else if hovered {
        col!(row_hover_bg)
    } else {
        col!(card_bg)
    };
    fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
    stroke_round_rect_ss(
        dc,
        left,
        top,
        right,
        bottom,
        radius,
        if selected {
            col!(accent)
        } else {
            col!(card_border)
        },
        (1.0 * unit).round().max(1.0) as i32,
    )?;
    let inset = (8.0 * unit).round() as i32;
    let content_left = left + inset;
    let content_top = top + inset;
    let content_right = right - inset;
    let content_bottom = bottom - inset;
    if row.is_image {
        if let Some(thumbnail) = row.thumbnail.filter(|bitmap| !bitmap.is_empty()) {
            let stage_width = i64::from((content_right - content_left).max(0));
            let stage_height = i64::from((content_bottom - content_top).max(0));
            if stage_width > 0 && stage_height > 0 {
                let source_width = i64::from(thumbnail.width().max(1));
                let source_height = i64::from(thumbnail.height().max(1));
                let (dest_width, dest_height) =
                    if stage_width * source_height <= stage_height * source_width {
                        let height = (source_height * stage_width / source_width)
                            .max(1)
                            .min(stage_height) as i32;
                        (stage_width as i32, height)
                    } else {
                        let width = (source_width * stage_height / source_height)
                            .max(1)
                            .min(stage_width) as i32;
                        (width, stage_height as i32)
                    };
                let dest_left = content_left + ((content_right - content_left) - dest_width) / 2;
                let dest_top = content_top + ((content_bottom - content_top) - dest_height) / 2;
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
            }
        } else {
            let badge = RectI::new(
                content_left + (content_right - content_left) / 2 - (20.0 * unit) as i32,
                content_top + (content_bottom - content_top) / 2 - (14.0 * unit) as i32,
                content_left + (content_right - content_left) / 2 + (20.0 * unit) as i32,
                content_top + (content_bottom - content_top) / 2 + (14.0 * unit) as i32,
            );
            fill_round_rect_ss(
                dc,
                badge.left,
                badge.top,
                badge.right,
                badge.bottom,
                7.0 * unit,
                if selected {
                    col!(accent)
                } else {
                    col!(preview_bg)
                },
            )?;
            draw_text_ss(
                dc,
                row.badge,
                badge.left,
                badge.top,
                badge.right,
                badge.bottom,
                &fonts.label,
                if selected {
                    col!(white)
                } else {
                    col!(text_secondary)
                },
                single_center_vcenter(),
            )?;
        }
    } else {
        let text = if row.preview_text.is_empty() {
            row.title
        } else {
            row.preview_text
        };
        draw_text_ss(
            dc,
            text,
            content_left,
            content_top,
            content_right,
            content_bottom,
            &fonts.label,
            col!(text_primary),
            wrap_left_top(),
        )?;
    }
    Ok(())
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
    let scale = history_overlay_supersample_scale(surface.width, surface.height);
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
        surface.row_count,
        surface.scroll,
        surface.clear_confirm,
        surface.preview_zoom,
    );

    let draw_contents = |dc: HDC| -> Result<(), WinError> {
        draw_history_search_chrome(dc, layout.search_rect, unit)?;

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

        if surface.row_count == 0 {
            let empty_rect = if layout.rows_rect.height() > 0 {
                layout.rows_rect
            } else {
                layout.list_rect
            };
            let mid = (ss(empty_rect.top) + ss(empty_rect.bottom)) / 2;
            let line = (10.0 * unit).round() as i32;
            draw_text_ss(
                dc,
                if surface.searching {
                    "没有匹配的剪贴板内容"
                } else {
                    "暂无复制历史"
                },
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
                if surface.searching {
                    "试试其他关键词，或按 Esc 清除搜索"
                } else {
                    "复制图片或文字后会记录在这里"
                },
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
                let Some(row) = index
                    .checked_sub(surface.row_start)
                    .and_then(|relative| surface.rows.get(relative))
                else {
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
                dpi,
                surface.row_count,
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
            draw_history_preview_content(
                dc,
                &layout,
                dpi,
                unit,
                &fonts,
                surface.preview,
                surface.preview_zoom,
                surface.preview_pan,
            )?;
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
            draw_history_preview_content(
                dc,
                &layout,
                dpi,
                unit,
                &fonts,
                None,
                surface.preview_zoom,
                surface.preview_pan,
            )?;
        }

        let zoom_out_hovered = surface.hovered == Some(HistoryAction::ZoomOut);
        let zoom_out_pressed = surface.pressed == Some(HistoryAction::ZoomOut) && zoom_out_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::ZoomOut),
            unit,
            &fonts,
            "-",
            false,
            false,
            surface.zoom_enabled,
            zoom_out_hovered,
            zoom_out_pressed,
        )?;
        let zoom_reset_hovered = surface.hovered == Some(HistoryAction::ZoomReset);
        let zoom_reset_pressed =
            surface.pressed == Some(HistoryAction::ZoomReset) && zoom_reset_hovered;
        let zoom_label = format!("{}%", history_preview_zoom_percent(surface.preview_zoom));
        draw_history_button(
            dc,
            layout.rect(HistoryAction::ZoomReset),
            unit,
            &fonts,
            &zoom_label,
            false,
            false,
            surface.zoom_enabled,
            zoom_reset_hovered,
            zoom_reset_pressed,
        )?;
        let zoom_in_hovered = surface.hovered == Some(HistoryAction::ZoomIn);
        let zoom_in_pressed = surface.pressed == Some(HistoryAction::ZoomIn) && zoom_in_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::ZoomIn),
            unit,
            &fonts,
            "+",
            false,
            false,
            surface.zoom_enabled,
            zoom_in_hovered,
            zoom_in_pressed,
        )?;
        let copy_hovered = surface.hovered == Some(HistoryAction::Copy);
        let copy_pressed = surface.pressed == Some(HistoryAction::Copy) && copy_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::Copy),
            unit,
            &fonts,
            "复制",
            true,
            false,
            surface.copy_enabled,
            copy_hovered,
            copy_pressed,
        )?;
        let edit_hovered = surface.hovered == Some(HistoryAction::Edit);
        let edit_pressed = surface.pressed == Some(HistoryAction::Edit) && edit_hovered;
        draw_history_button(
            dc,
            layout.rect(HistoryAction::Edit),
            unit,
            &fonts,
            "编辑",
            false,
            false,
            surface.edit_enabled,
            edit_hovered,
            edit_pressed,
        )?;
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
            false,
            false,
            surface.pin_enabled,
            pin_hovered,
            pin_pressed,
        )?;
        if surface.editing {
            draw_history_edit_card(dc, surface.width, surface.height, dpi, unit, &fonts, false)?;
        }

        Ok(())
    };
    {
        let _raster = canvas.raster_guard();
        draw_contents(canvas.memory.hdc)?;
    }
    {
        let _raster = white_canvas.raster_guard();
        draw_contents(white_canvas.memory.hdc)?;
    }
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

    fn pixel(frame: &Bitmap, x: i32, y: i32) -> [u8; 4] {
        let index = (y as usize * frame.width() as usize + x as usize) * 4;
        [
            frame.data()[index],
            frame.data()[index + 1],
            frame.data()[index + 2],
            frame.data()[index + 3],
        ]
    }

    fn sample_history_rows<'a>() -> [HistoryPanelRow<'a>; 2] {
        [
            HistoryPanelRow {
                badge: "图",
                title: "图片 1920 × 1080",
                meta: "PNG · 2.0 MB",
                preview_text: "",
                thumbnail: None,
                is_image: true,
            },
            HistoryPanelRow {
                badge: "文",
                title: "文字",
                meta: "12 字 · 1 行",
                preview_text: "一段复制的文字摘要",
                thumbnail: None,
                is_image: false,
            },
        ]
    }

    fn sample_history_surface<'a>(
        rows: &'a [HistoryPanelRow<'a>],
        preview: Option<HistoryPreviewContent<'a>>,
    ) -> HistoryPanelSurface<'a> {
        let zoom_enabled = matches!(preview, Some(HistoryPreviewContent::Image { .. }));
        HistoryPanelSurface {
            width: 1280,
            height: 720,
            dpi: 96,
            theme: Theme::Light,
            rows,
            row_count: rows.len(),
            row_start: 0,
            scroll: 0,
            selected: Some(0),
            hovered: None,
            pressed: None,
            clear_confirm: false,
            clear_enabled: !rows.is_empty(),
            copy_enabled: !rows.is_empty(),
            edit_enabled: !rows.is_empty(),
            editing: false,
            searching: false,
            delete_enabled: !rows.is_empty(),
            pin_enabled: !rows.is_empty(),
            zoom_enabled,
            preview_zoom: 1.0,
            preview_pan: PointI::default(),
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
        let layout = history_panel_layout(1280, 720, 96, 16, 5, false, 1.0);
        assert_eq!(layout.visible_rows(), 4);
        assert_eq!(layout.row_start(), 5);
        let close_width = dip_px(fit_content_button_width_dip("关闭", 96), 96);
        let clear_width = dip_px(fit_content_button_width_dip("清空", 96), 96);
        assert_eq!(layout.close_button.width(), close_width);
        assert_eq!(layout.close_button.right, 1252);
        assert_eq!(layout.close_button.left, 1252 - close_width);
        assert_eq!(layout.clear_button.width(), clear_width);
        assert_eq!(layout.clear_button.right, layout.close_button.left - 8);
        assert_eq!(
            layout.clear_button.left,
            layout.clear_button.right - clear_width
        );
        assert_eq!(layout.clear_button.width(), close_width);
        assert_eq!(layout.clear_button.top, 28);
        assert_eq!(layout.clear_button.height(), 32);
        assert_eq!(layout.search_rect.left, layout.list_rect.left + 12);
        assert_eq!(layout.search_rect.right, layout.clear_button.left - 8);
        assert_eq!(layout.search_rect.top, layout.clear_button.top);
        assert_eq!(layout.search_rect.height(), 32);
        let search_input = history_search_input_rect(&layout, 96);
        assert_eq!(search_input.left, layout.search_rect.left + 8);
        assert_eq!(search_input.right, layout.search_rect.right - 8);
        assert_eq!(search_input.top, layout.search_rect.top + 4);
        assert_eq!(search_input.bottom, layout.search_rect.bottom - 4);
        assert!(search_input.width() > 150);
        assert_eq!(layout.list_rect.left, 884);
        assert_eq!(layout.list_rect.right, 1264);
        assert_eq!(layout.list_rect.top, 16);
        assert_eq!(layout.list_rect.bottom, 704);
        assert_eq!(layout.preview_rect.left, 16);
        assert_eq!(layout.preview_rect.right, 872);
        assert_eq!(layout.preview_rect.top, 16);
        assert_eq!(layout.preview_rect.bottom, 704);
        assert!(layout.list_rect.left > layout.preview_rect.right);
        assert_eq!(layout.preview_image_rect.left, 32);
        assert_eq!(layout.preview_image_rect.right, 856);
        assert_eq!(layout.preview_image_rect.top, 64);
        assert_eq!(layout.preview_image_rect.bottom, 620);
        assert_eq!(layout.preview_status_rect.top, 628);
        assert_eq!(layout.preview_status_rect.bottom, 648);
        let zoom_out_width = dip_px(symbol_button_width_dip("-", 96), 96);
        let zoom_in_width = dip_px(symbol_button_width_dip("+", 96), 96);
        let zoom_label = format!("{}%", history_preview_zoom_percent(1.0));
        let zoom_reset_width = dip_px(fit_content_button_width_dip(&zoom_label, 96), 96);
        let copy_width = dip_px(fit_content_button_width_dip("复制", 96), 96);
        let edit_width = dip_px(fit_content_button_width_dip("编辑", 96), 96);
        let delete_width = dip_px(fit_content_button_width_dip("删除", 96), 96);
        let pin_width = dip_px(fit_content_button_width_dip("贴图", 96), 96);
        assert_eq!(layout.zoom_out_button.left, 32);
        assert_eq!(layout.zoom_out_button.width(), zoom_out_width);
        assert_eq!(
            layout.zoom_reset_button.left,
            layout.zoom_out_button.right + 4
        );
        assert_eq!(layout.zoom_reset_button.width(), zoom_reset_width);
        assert_eq!(
            layout.zoom_in_button.left,
            layout.zoom_reset_button.right + 4
        );
        assert_eq!(layout.zoom_in_button.width(), zoom_in_width);
        assert_eq!(layout.copy_button.left, layout.zoom_in_button.right + 8);
        assert_eq!(layout.copy_button.width(), copy_width);
        assert_eq!(layout.edit_button.left, layout.copy_button.right + 8);
        assert_eq!(layout.edit_button.width(), edit_width);
        assert_eq!(layout.pin_button.right, 856);
        assert_eq!(layout.pin_button.width(), pin_width);
        assert_eq!(layout.delete_button.right, layout.pin_button.left - 8);
        assert_eq!(layout.delete_button.width(), delete_width);
        assert_eq!(layout.delete_button.top, 656);
        assert_eq!(layout.delete_button.height(), 32);
        let viewport = history_preview_viewport(&layout, 96);
        assert_eq!(viewport.left, 40);
        assert_eq!(viewport.top, 72);
        assert_eq!(viewport.right, 848);
        assert_eq!(viewport.bottom, 612);

        let center =
            |rect: RectI| PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        for (rect, action) in [
            (layout.clear_button, HistoryAction::Clear),
            (layout.close_button, HistoryAction::Close),
            (layout.zoom_out_button, HistoryAction::ZoomOut),
            (layout.zoom_reset_button, HistoryAction::ZoomReset),
            (layout.zoom_in_button, HistoryAction::ZoomIn),
            (layout.copy_button, HistoryAction::Copy),
            (layout.edit_button, HistoryAction::Edit),
            (layout.delete_button, HistoryAction::Delete),
            (layout.pin_button, HistoryAction::Pin),
        ] {
            assert_eq!(layout.hit_test(center(rect)), Some(action));
        }
        let first_row = layout.rows[0];
        assert_eq!(
            layout.hit_test(center(first_row)),
            Some(HistoryAction::Select(5))
        );
        let last_row = *layout.rows.last().expect("visible rows");
        assert_eq!(
            layout.hit_test(center(last_row)),
            Some(HistoryAction::Select(8))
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
        assert_eq!(layout.rect(HistoryAction::Copy), layout.copy_button);
    }

    #[test]
    fn history_panel_layout_clamps_scroll_and_scales_with_dpi() {
        let three = history_panel_layout(1280, 720, 96, 3, 9, false, 1.0);
        assert_eq!(three.row_start(), 0);
        assert_eq!(three.visible_rows(), 4);
        let row = three.rows[0];
        assert_eq!(
            three.hit_test(PointI::new(
                row.left + row.width() / 2,
                row.top + row.height() / 2
            )),
            Some(HistoryAction::Select(0))
        );

        let scaled = history_panel_layout(1920, 1080, 144, 16, 2, false, 1.0);
        assert_eq!(scaled.visible_rows(), 4);
        assert_eq!(scaled.row_start(), 2);
        assert_eq!(scaled.list_rect.left, 1326);
        assert_eq!(scaled.list_rect.right, 1896);
        assert_eq!(scaled.list_rect.top, 24);
        assert_eq!(scaled.clear_button.height(), 48);
        let scaled_close_width = dip_px(fit_content_button_width_dip("关闭", 144), 144);
        let scaled_clear_width = dip_px(fit_content_button_width_dip("清空", 144), 144);
        assert_eq!(scaled.close_button.width(), scaled_close_width);
        assert_eq!(scaled.close_button.right, 1878);
        assert_eq!(scaled.close_button.left, 1878 - scaled_close_width);
        assert_eq!(scaled.clear_button.width(), scaled_clear_width);
        assert_eq!(scaled.clear_button.width(), scaled_close_width);
        assert_eq!(scaled.clear_button.right, scaled.close_button.left - 12);
        assert_eq!(
            scaled.clear_button.left,
            scaled.clear_button.right - scaled_clear_width
        );
        assert_eq!(scaled.preview_rect.left, 24);
        assert_eq!(scaled.preview_rect.right, 1308);
        let row = scaled.rows[0];
        assert_eq!(
            scaled.hit_test(PointI::new(
                row.left + row.width() / 2,
                row.top + row.height() / 2
            )),
            Some(HistoryAction::Select(2))
        );

        let short = history_panel_layout(800, 300, 96, 4, 0, false, 1.0);
        assert_eq!(short.visible_rows(), 1);
        assert_eq!(short.row_start(), 0);
        assert!(short.preview_image_rect.height() > 0);
        assert_eq!(short.list_rect.left, 404);

        let tiny = history_panel_layout(800, 160, 96, 4, 0, false, 1.0);
        assert_eq!(tiny.visible_rows(), 1);
        assert_eq!(tiny.row_start(), 0);
        assert!(tiny.preview_image_rect.height() >= 0);
    }

    #[test]
    fn history_preview_zoom_geometry_clamps_and_fits() {
        let layout = history_panel_layout(1280, 720, 96, 2, 0, false, 1.0);
        let viewport = history_preview_viewport(&layout, 96);
        let fit = history_preview_fit_rect(viewport, 1920, 1080);
        assert_eq!(fit.width(), 808);
        assert_eq!(fit.height(), 454);
        assert_eq!(fit.left, viewport.left);
        assert_eq!(fit.top, viewport.top + (540 - 454) / 2);

        assert_eq!(clamp_history_preview_zoom(0.2), 1.0);
        assert_eq!(clamp_history_preview_zoom(20.0), 8.0);
        assert_eq!(clamp_history_preview_zoom(f32::NAN), 1.0);
        assert_eq!(history_preview_zoom_percent(1.0), 100);
        assert_eq!(history_preview_zoom_percent(1.25), 125);
        assert_eq!(history_preview_zoom_percent(8.0), 800);

        let at_fit = clamp_history_preview_pan(PointI::new(50, -50), viewport, fit, 1.0);
        assert_eq!(at_fit, PointI::new(0, 0));
        let zoomed = clamp_history_preview_pan(PointI::new(1000, -1000), viewport, fit, 2.0);
        assert_eq!(zoomed, PointI::new(404, -184));
        let nudged = clamp_history_preview_pan(PointI::new(100, 100), viewport, fit, 2.0);
        assert_eq!(nudged, PointI::new(100, 100));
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
        let layout = history_panel_layout(1280, 720, 96, rows.len(), 0, true, 1.0);
        let image = layout.preview_image_rect;
        let x = image.left + image.width() / 2;
        let y = image.top + image.height() / 2;
        let center = pixel(&frame, x, y);
        assert_eq!(center[3], 255);
        assert!(
            center[2] > 180 && center[0] < 80,
            "expected red preview pixels, got {center:?}"
        );
        // Preview inset and empty list space stay as the translucent mask.
        let blank = pixel(&frame, image.left + 4, image.top + 4);
        assert_eq!(blank[3], HISTORY_OVERLAY_BACKDROP_ALPHA);
        assert_eq!(&blank[0..3], &[0, 0, 0]);
        let list_blank = pixel(
            &frame,
            layout.rows_rect.left + 10,
            layout.rows_rect.bottom - 10,
        );
        assert_eq!(list_blank[3], HISTORY_OVERLAY_BACKDROP_ALPHA);
        assert_eq!(&list_blank[0..3], &[0, 0, 0]);
        // Selected text row uses the selection background on its card frame.
        let text_row = layout.rows[1];
        let card = pixel(&frame, text_row.left + 4, text_row.top + 130);
        assert_eq!(card[3], 255);
        assert_eq!(&card[0..3], &[0x4D, 0x33, 0x22]);
        assert!(text_row.height() > 0);

        // Zoomed preview still draws inside the clipped viewport.
        let mut zoomed = surface;
        zoomed.selected = Some(0);
        zoomed.preview_zoom = 2.0;
        zoomed.preview_pan = PointI::new(20, 10);
        let zoomed_frame = render_history_panel(&zoomed).expect("render zoomed preview");
        let center = pixel(&zoomed_frame, x, y);
        assert!(
            center[2] > 180 && center[0] < 80,
            "expected zoomed red preview pixels, got {center:?}"
        );
        let outside = pixel(&zoomed_frame, image.left + 4, image.top + 4);
        assert_eq!(outside[3], HISTORY_OVERLAY_BACKDROP_ALPHA);

        let empty = sample_history_surface(&[], None);
        let empty_frame = render_history_panel(&empty).expect("render empty history panel");
        assert_eq!(empty_frame.data()[3], HISTORY_OVERLAY_BACKDROP_ALPHA);
        assert_eq!(&empty_frame.data()[0..3], &[0, 0, 0]);
        let empty_blank = pixel(&empty_frame, image.left + 4, image.top + 4);
        assert_eq!(empty_blank[3], HISTORY_OVERLAY_BACKDROP_ALPHA);
        let mut dark = empty;
        dark.theme = Theme::Dark;
        let dark_frame = render_history_panel(&dark).expect("render dark empty panel");
        assert_eq!(empty_frame.data(), dark_frame.data());
        let mut searching_empty = empty;
        searching_empty.searching = true;
        let searching_frame = render_history_panel(&searching_empty)
            .expect("render history panel with no search matches");
        assert_ne!(searching_frame.data(), empty_frame.data());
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
        let layout = history_panel_layout(1280, 720, 96, rows.len(), 0, false, 1.0);
        let clear = layout.rect(HistoryAction::Clear);
        // Sample the bottom-center fill below the centered white label glyphs;
        // the label may start close to either horizontal edge now that the
        // button width is exactly fit-content.
        let probe = pixel(&frame, clear.left + clear.width() / 2, clear.bottom - 3);
        assert_eq!(probe[3], 255);
        assert!(
            probe[2] > probe[0] + 60,
            "expected danger confirm button, got {probe:?}"
        );
    }

    #[test]
    fn scrollbar_geometry_covers_track_and_scroll_range() {
        let layout = history_panel_layout(1280, 720, 96, 16, 5, false, 1.0);
        let geometry = history_scrollbar_geometry(&layout, 96, 16, 4, 5)
            .expect("overflowing list has scrollbar");
        assert!(geometry.track.left >= layout.list_rect.left);
        assert!(geometry.track.right <= layout.list_rect.right);
        assert!(geometry.track.top >= layout.rows_rect.top);
        assert!(geometry.track.bottom <= layout.rows_rect.bottom);
        assert!(geometry.track.height() > geometry.thumb.height());
        assert_eq!(geometry.thumb.left, geometry.track.left);
        assert_eq!(geometry.thumb.right, geometry.track.right);
        assert!(geometry.thumb.top >= geometry.track.top);
        assert!(geometry.thumb.bottom <= geometry.track.bottom);

        let top = history_scrollbar_geometry(&layout, 96, 16, 4, 0).expect("top geometry");
        assert_eq!(top.thumb.top, top.track.top);
        let bottom = history_scrollbar_geometry(&layout, 96, 16, 4, 12).expect("bottom geometry");
        assert_eq!(bottom.thumb.bottom, bottom.track.bottom);
        assert!(history_scrollbar_geometry(&layout, 96, 4, 4, 0).is_none());

        let compact =
            compact_clipboard_layout(360, compact_clipboard_height_dip(6) as u32, 96, 6, 0, false);
        let compact_geometry = history_scrollbar_geometry(&compact, 96, 6, 5, 0)
            .expect("overflowing compact list has scrollbar");
        assert!(compact_geometry.track.height() > compact_geometry.thumb.height());
    }

    #[test]
    fn compact_clipboard_layout_and_render_stay_small_and_anchored() {
        let work_area = RectI::new(0, 0, 1920, 1040);
        let bounds = compact_clipboard_bounds_for(work_area, 96, 4);
        assert_eq!(bounds.right, 1920 - COMPACT_CLIPBOARD_MARGIN_DIP);
        assert_eq!(bounds.bottom, 1040 - COMPACT_CLIPBOARD_MARGIN_DIP);
        assert_eq!(bounds.width(), COMPACT_CLIPBOARD_WIDTH_DIP);
        assert_eq!(
            bounds.height(),
            compact_clipboard_height_dip(4),
            "four rows should size the compact panel"
        );
        assert!(compact_clipboard_height_dip(5) > compact_clipboard_height_dip(4));
        assert_eq!(
            compact_clipboard_height_dip(16),
            compact_clipboard_height_dip(5),
            "height is capped at five rows"
        );

        let layout = compact_clipboard_layout(
            bounds.width() as u32,
            bounds.height() as u32,
            96,
            4,
            0,
            false,
        );
        assert_eq!(layout.visible_rows(), 4);
        assert_eq!(layout.row_start, 0);
        assert!(layout.preview_rect.is_empty());
        assert_eq!(layout.rows.len(), 4);
        assert!(!layout.search_rect.is_empty());
        assert!(history_search_input_rect(&layout, 96).width() > 150);
        let first_center = PointI::new(
            layout.rows[0].left + 12,
            layout.rows[0].top + layout.rows[0].height() / 2,
        );
        assert_eq!(
            layout.hit_test(first_center),
            Some(HistoryAction::Select(0))
        );
        let clear_center = PointI::new(
            layout.clear_button.left + layout.clear_button.width() / 2,
            layout.clear_button.top + layout.clear_button.height() / 2,
        );
        assert_eq!(layout.hit_test(clear_center), Some(HistoryAction::Clear));
        let close_center = PointI::new(
            layout.close_button.left + layout.close_button.width() / 2,
            layout.close_button.top + layout.close_button.height() / 2,
        );
        assert_eq!(layout.hit_test(close_center), Some(HistoryAction::Close));

        let rows = sample_history_rows();
        let surface = CompactClipboardSurface {
            width: bounds.width() as u32,
            height: bounds.height() as u32,
            dpi: 96,
            theme: Theme::Light,
            rows: &rows,
            row_count: rows.len(),
            row_start: 0,
            scroll: 0,
            selected: Some(1),
            hovered: Some(HistoryAction::Select(0)),
            pressed: None,
            clear_confirm: false,
            clear_enabled: true,
            editing: false,
            searching: false,
            status: "",
        };
        let frame = render_compact_clipboard(&surface).expect("render compact clipboard");
        assert_eq!((frame.width(), frame.height()), (360, 374));
        let corner = pixel(&frame, 0, 0);
        assert_eq!(
            corner[3], 0,
            "rounded compact panel should have transparent corners"
        );
        let center = pixel(&frame, 180, 200);
        assert_eq!(center[3], 255);
        let mut dark = surface;
        dark.theme = Theme::Dark;
        let dark_frame = render_compact_clipboard(&dark).expect("render dark compact clipboard");
        assert_ne!(frame.data(), dark_frame.data());

        let empty_rows: Vec<HistoryPanelRow<'_>> = Vec::new();
        let empty = CompactClipboardSurface {
            height: compact_clipboard_height_dip(0) as u32,
            rows: &empty_rows,
            row_count: empty_rows.len(),
            row_start: 0,
            ..surface
        };
        let empty_frame = render_compact_clipboard(&empty).expect("render empty compact clipboard");
        assert_eq!(empty_frame.height() as i32, compact_clipboard_height_dip(0));
        let searching_empty = CompactClipboardSurface {
            searching: true,
            ..empty
        };
        let searching_frame = render_compact_clipboard(&searching_empty)
            .expect("render compact clipboard with no search matches");
        assert_ne!(searching_frame.data(), empty_frame.data());
    }

    #[test]
    fn compact_clipboard_bounds_follow_input_anchor_and_clamp_to_work_area() {
        let work_area = RectI::new(0, 0, 1920, 1040);
        let panel_height = compact_clipboard_height_dip(4);
        let width = COMPACT_CLIPBOARD_WIDTH_DIP;
        let gap = COMPACT_CLIPBOARD_ANCHOR_GAP_DIP;
        let margin = COMPACT_CLIPBOARD_MARGIN_DIP;

        // Caret in the middle: panel opens below it with aligned left edge.
        let anchor = RectI::new(400, 300, 402, 320);
        let bounds = compact_clipboard_bounds_near(work_area, 96, 4, anchor);
        assert_eq!(bounds.left, 400);
        assert_eq!(bounds.top, 320 + gap);
        assert_eq!(bounds.width(), width);
        assert_eq!(bounds.height(), panel_height);

        // Near the bottom: flips above the caret, clamped to the work area.
        let anchor = RectI::new(600, 950, 602, 970);
        let bounds = compact_clipboard_bounds_near(work_area, 96, 4, anchor);
        assert_eq!(bounds.left, 600);
        assert_eq!(bounds.top, 950 - gap - panel_height);
        assert!(bounds.bottom < 970);

        // Near the right edge: left edge shifts left to keep the panel on screen.
        let anchor = RectI::new(1850, 300, 1852, 320);
        let bounds = compact_clipboard_bounds_near(work_area, 96, 4, anchor);
        assert_eq!(bounds.right, 1920 - margin);

        // Negative-origin work area (secondary monitor to the left).
        let work_area = RectI::new(-1920, 0, 0, 1040);
        let anchor = RectI::new(-1500, 200, -1498, 220);
        let bounds = compact_clipboard_bounds_near(work_area, 96, 4, anchor);
        assert_eq!(bounds.left, -1500);
        assert_eq!(bounds.top, 220 + gap);
        assert!(bounds.left >= -1920 + margin);

        // High DPI scales the gap, margin and panel size together.
        let work_area = RectI::new(0, 0, 2560, 1440);
        let anchor = RectI::new(100, 100, 102, 130);
        let bounds = compact_clipboard_bounds_near(work_area, 144, 4, anchor);
        assert_eq!(bounds.width(), (width as f32 * 1.5).round() as i32);
        assert_eq!(bounds.top, 130 + (gap as f32 * 1.5).round() as i32);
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

        let layout = history_panel_layout(1280, 720, 96, rows.len(), 0, false, 1.0);
        let image_row = layout.rows[0];
        let content_left = image_row.left + 8;
        let content_right = image_row.right - 8;
        let content_top = image_row.top + 8;
        let content_height = HISTORY_THUMBNAIL_AREA_HEIGHT_DIP;
        let stage_width = (content_right - content_left - 8) as i64;
        let stage_height = (content_height - 8) as i64;
        let dest_width = ((stage_height * 2).min(stage_width)) as i32;
        let dest_left = content_left + 4 + (stage_width as i32 - dest_width) / 2 + dest_width / 2;
        let dest_top = content_top + 4 + (stage_height as i32) / 2;
        let thumb = pixel(&frame, dest_left, dest_top);
        assert_eq!(thumb[3], 255);
        assert!(thumb[1] > 200, "expected green thumbnail, got {thumb:?}");
        assert!(thumb[0] < 60 && thumb[2] < 60);

        // Text rows render the summary in the large content area and highlight
        // the selected card with the selection background.
        let text_row = layout.rows[1];
        let card = pixel(&frame, text_row.left + 4, text_row.top + 130);
        assert_eq!(&card[0..3], &[0x4D, 0x33, 0x22]);
        let stage = pixel(&frame, text_row.left + 8 + 4, text_row.top + 8 + 4);
        assert_eq!(&stage[0..3], &[0x0F, 0x0D, 0x0C]);

        let empty_rows = sample_history_rows();
        let mut placeholder = sample_history_surface(&empty_rows, None);
        placeholder.selected = Some(0);
        let placeholder_frame =
            render_history_panel(&placeholder).expect("render selected image placeholder");
        let content_center_x = (layout.rows[0].left + layout.rows[0].right) / 2;
        let content_center_y = layout.rows[0].top + 8 + content_height / 2;
        assert_accent_pixel(
            &placeholder_frame,
            (content_center_x + 18) as usize,
            content_center_y as usize,
        );

        let mut empty = sample_history_surface(&[], None);
        empty.backdrop = Some(&backdrop);
        let empty_frame = render_history_panel(&empty).expect("render empty history panel");
        assert_eq!(empty_frame.data()[3], 255);
        assert!((i32::from(empty_frame.data()[2]) - 110).abs() <= 1);
    }

    #[test]
    fn edit_card_layout_and_rendering_cover_both_panels() {
        let full = history_edit_layout(1280, 720, 96, false);
        assert_eq!(full.card.width(), 560);
        assert_eq!(full.card.height(), 320);
        assert!(full.input.width() > 0 && full.input.height() > 0);
        assert!(full.card.left <= full.title.left);
        assert!(full.title.bottom <= full.input.top);
        assert!(full.input.bottom <= full.hint.top);
        assert!(full.hint.bottom <= full.card.bottom);

        let compact = history_edit_layout(360, 226, 96, true);
        assert_eq!(compact.card.left, 6);
        assert_eq!(compact.card.top, 6);
        assert_eq!(compact.card.right, 354);
        assert_eq!(compact.card.bottom, 220);
        assert!(compact.input.height() >= 100);

        let rows = sample_history_rows();
        let mut surface = sample_history_surface(
            &rows,
            Some(HistoryPreviewContent::Text {
                text: "一段复制的文字摘要",
            }),
        );
        surface.editing = true;
        let frame = render_history_panel(&surface).expect("render history edit card");
        assert_eq!(frame.width(), 1280);
        assert_eq!(frame.height(), 720);
    }

    #[test]
    fn clear_confirmation_widens_button_and_shrinks_search_field() {
        for dpi in [96, 120, 144, 192] {
            let full_gap = dip_px(8, dpi);
            let normal = history_panel_layout(
                dip_px(1280, dpi) as u32,
                dip_px(720, dpi) as u32,
                dpi,
                4,
                0,
                false,
                1.0,
            );
            let confirm = history_panel_layout(
                dip_px(1280, dpi) as u32,
                dip_px(720, dpi) as u32,
                dpi,
                4,
                0,
                true,
                1.0,
            );
            assert!(confirm.clear_button.width() > normal.clear_button.width());
            assert!(confirm.search_rect.right < normal.search_rect.right);
            assert_eq!(
                confirm.search_rect.right,
                confirm.clear_button.left - full_gap
            );
            let input = history_search_input_rect(&confirm, dpi);
            assert!(input.left >= confirm.search_rect.left);
            assert!(input.right <= confirm.search_rect.right);
            assert!(input.top >= confirm.search_rect.top);
            assert!(input.bottom <= confirm.search_rect.bottom);
            assert!(input.right <= confirm.clear_button.left - full_gap);
            assert!(confirm.clear_button.right <= confirm.close_button.left);

            let compact_y = dip_px(compact_clipboard_height_dip(4), dpi) as u32;
            let compact = compact_clipboard_layout(
                dip_px(COMPACT_CLIPBOARD_WIDTH_DIP, dpi) as u32,
                compact_y,
                dpi,
                4,
                0,
                false,
            );
            let compact_confirm = compact_clipboard_layout(
                dip_px(COMPACT_CLIPBOARD_WIDTH_DIP, dpi) as u32,
                compact_y,
                dpi,
                4,
                0,
                true,
            );
            let compact_gap = dip_px(6, dpi);
            assert!(compact_confirm.clear_button.width() > compact.clear_button.width());
            assert_eq!(
                compact_confirm.search_rect.right,
                compact_confirm.clear_button.left - compact_gap
            );
            let compact_input = history_search_input_rect(&compact_confirm, dpi);
            assert!(compact_input.left >= compact_confirm.search_rect.left);
            assert!(compact_input.right <= compact_confirm.search_rect.right);
            assert!(compact_input.right <= compact_confirm.clear_button.left - compact_gap);
            assert!(compact_confirm.clear_button.right <= compact_confirm.close_button.left);
        }
    }

    #[test]
    fn full_hd_overlay_keeps_two_times_supersampling() {
        assert_eq!(history_overlay_supersample_scale(1280, 720), 2);
        assert_eq!(history_overlay_supersample_scale(1920, 1080), 2);
        assert_eq!(history_overlay_supersample_scale(3840, 2160), 1);
    }

    #[test]
    fn rich_text_preview_never_upscales_a_small_card() {
        let viewport = RectI::new(16, 100, 1480, 500);
        let small = history_preview_fit_rect_no_upscale(viewport, 220, 50);
        assert_eq!(small.width(), 220);
        assert_eq!(small.height(), 50);
        assert_eq!(small.left, viewport.left + (viewport.width() - 220) / 2);
        assert_eq!(small.top, viewport.top + (viewport.height() - 50) / 2);

        let large = history_preview_fit_rect_no_upscale(viewport, 3000, 900);
        let fit = history_preview_fit_rect(viewport, 3000, 900);
        assert_eq!(large, fit);
        assert!(large.width() <= viewport.width());
        assert!(large.height() <= viewport.height());
    }
}
