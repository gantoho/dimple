//! List-row widgets: grouped cards, vivid icon tiles, toggle switches, pills
//! and keycaps (ADR-0047).
//!
//! Every page renders its content as phone-style grouped cards; the row
//! helpers here are shared by the home, hotkey and settings pages.

use super::history::draw_scaled_bitmap_ss;
use super::*;

/// Rounded section card that groups one or more rows.
pub(super) fn draw_group_card(dc: HDC, rect: RectI, unit: f32) -> Result<(), WinError> {
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    fill_round_rect_ss(
        dc,
        ss(rect.left),
        ss(rect.top),
        ss(rect.right),
        ss(rect.bottom),
        ROW_RADIUS_DIP * unit,
        col!(card_bg),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_step_button(
    dc: HDC,
    rect: RectI,
    unit: f32,
    label: &str,
    enabled: bool,
    hovered: bool,
    pressed: bool,
    focused: bool,
    font: &OwnedFont,
) -> Result<(), WinError> {
    if rect.is_empty() {
        return Ok(());
    }
    let left = ss(rect.left);
    let top = ss(rect.top);
    let right = ss(rect.right);
    let bottom = ss(rect.bottom);
    let radius = (bottom - top) as f32 * 0.5;
    let (label_left, label_right) = button_label_horizontal_bounds(left, right, unit);
    if focused {
        draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
    }
    let hovered = enabled && hovered;
    let pressed = enabled && pressed;
    let background = if !enabled {
        col!(card_bg)
    } else if pressed {
        col!(button_pressed_bg)
    } else if hovered {
        col!(button_hover_bg)
    } else {
        col!(button_bg)
    };
    let border = if !enabled {
        col!(divider)
    } else if hovered || pressed {
        col!(button_hover_border)
    } else {
        col!(button_border)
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
    let text_color = if !enabled {
        col!(text_disabled)
    } else if hovered || pressed {
        col!(text_primary)
    } else {
        col!(text_secondary)
    };
    draw_text_ss(
        dc,
        label,
        label_left,
        top,
        label_right,
        bottom,
        font,
        text_color,
        single_center_vcenter_ellipsis(),
    )
}

/// Shared `- / value / +` stepper used by the settings page (ADR-0053).
/// `swatch` draws a color chip in the value box instead of text.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_stepper_row(
    dc: HDC,
    value_rect: RectI,
    decrease_rect: RectI,
    increase_rect: RectI,
    unit: f32,
    value: &str,
    swatch: Option<u32>,
    decrease_enabled: bool,
    increase_enabled: bool,
    decrease_control: SettingsControl,
    increase_control: SettingsControl,
    hovered: Option<SettingsControl>,
    pressed: Option<SettingsControl>,
    focused: Option<SettingsControl>,
    fonts: &Fonts,
) -> Result<(), WinError> {
    if value_rect.is_empty() && decrease_rect.is_empty() && increase_rect.is_empty() {
        return Ok(());
    }

    let value_left = ss(value_rect.left);
    let value_top = ss(value_rect.top);
    let value_right = ss(value_rect.right);
    let value_bottom = ss(value_rect.bottom);
    let value_radius = (value_bottom - value_top) as f32 * 0.5;
    fill_round_rect_ss(
        dc,
        value_left,
        value_top,
        value_right,
        value_bottom,
        value_radius,
        col!(button_bg),
    )?;
    stroke_round_rect_ss(
        dc,
        value_left,
        value_top,
        value_right,
        value_bottom,
        value_radius,
        col!(button_border),
        (1.0 * unit).round().max(1.0) as i32,
    )?;
    if let Some(argb) = swatch {
        let dip = px_per_dip(unit);
        let size = (16.0 * dip).round() as i32;
        let left = value_rect.left + (value_rect.width() - size).max(0) / 2;
        let top = value_rect.top + (value_rect.height() - size).max(0) / 2;
        let radius = 5.0 * dip;
        let color = rgb(
            ((argb >> 16) & 0xFF) as u8,
            ((argb >> 8) & 0xFF) as u8,
            (argb & 0xFF) as u8,
        );
        fill_round_rect_ss(
            dc,
            ss(left),
            ss(top),
            ss(left + size),
            ss(top + size),
            radius,
            color,
        )?;
        stroke_round_rect_ss(
            dc,
            ss(left),
            ss(top),
            ss(left + size),
            ss(top + size),
            radius,
            col!(checkbox_border),
            (1.0 * unit).round().max(1.0) as i32,
        )?;
    } else {
        draw_text_ss(
            dc,
            value,
            value_left,
            value_top,
            value_right,
            value_bottom,
            &fonts.label,
            col!(text_primary),
            single_center_vcenter(),
        )?;
    }

    let decrease_hovered = hovered == Some(decrease_control);
    let decrease_pressed = pressed == Some(decrease_control) && decrease_hovered;
    draw_step_button(
        dc,
        decrease_rect,
        unit,
        "-",
        decrease_enabled,
        decrease_hovered,
        decrease_pressed,
        focused == Some(decrease_control),
        &fonts.label,
    )?;
    let increase_hovered = hovered == Some(increase_control);
    let increase_pressed = pressed == Some(increase_control) && increase_hovered;
    draw_step_button(
        dc,
        increase_rect,
        unit,
        "+",
        increase_enabled,
        increase_hovered,
        increase_pressed,
        focused == Some(increase_control),
        &fonts.label,
    )
}

/// Physical pixels per DIP for the active render scale.
pub(super) fn px_per_dip(unit: f32) -> f32 {
    unit / SS as f32
}

/// Row glyphs drawn on the 24-DIP icon grid (ADR-0044, ADR-0047).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowGlyph {
    Capture,
    Pin,
    History,
    ToggleMain,
    ClosePins,
    Power,
    HideUi,
    Bell,
    Loupe,
    Update,
    Settings,
    Palette,
    Pen,
    Clipboard,
}

fn draw_row_glyph(painter: &IconPainter, glyph: RowGlyph) -> Result<(), WinError> {
    match glyph {
        RowGlyph::Capture => {
            for segment in [
                &[(4.5, 9.0), (4.5, 4.5), (9.0, 4.5)][..],
                &[(15.0, 4.5), (19.5, 4.5), (19.5, 9.0)][..],
                &[(19.5, 15.0), (19.5, 19.5), (15.0, 19.5)][..],
                &[(9.0, 19.5), (4.5, 19.5), (4.5, 15.0)][..],
            ] {
                painter.polyline(segment, 1.0)?;
            }
            painter.dot(12.0, 12.0, 1.6)
        }
        RowGlyph::Pin => {
            painter.polyline(&[(7.5, 4.5), (16.5, 4.5)], 1.0)?;
            painter.polyline(&[(9.5, 4.5), (9.5, 10.0)], 1.0)?;
            painter.polyline(&[(14.5, 4.5), (14.5, 10.0)], 1.0)?;
            painter.polyline(&[(6.5, 10.0), (17.5, 10.0)], 1.0)?;
            painter.polyline(&[(12.0, 10.0), (12.0, 19.5)], 1.0)
        }
        RowGlyph::History => {
            painter.circle(12.0, 12.0, 7.5, 1.0)?;
            painter.polyline(&[(12.0, 7.5), (12.0, 12.0), (15.5, 14.0)], 1.0)
        }
        RowGlyph::ToggleMain => {
            painter.polyline(
                &[
                    (4.5, 5.5),
                    (19.5, 5.5),
                    (19.5, 18.5),
                    (4.5, 18.5),
                    (4.5, 5.5),
                ],
                1.0,
            )?;
            painter.polyline(&[(4.5, 9.5), (19.5, 9.5)], 1.0)
        }
        RowGlyph::ClosePins => {
            painter.polyline(&[(7.5, 7.5), (16.5, 16.5)], 1.0)?;
            painter.polyline(&[(16.5, 7.5), (7.5, 16.5)], 1.0)
        }
        RowGlyph::Power => {
            painter.circle(12.0, 12.5, 7.0, 1.0)?;
            painter.polyline(&[(12.0, 4.0), (12.0, 11.0)], 1.0)
        }
        RowGlyph::HideUi => {
            painter.polyline(
                &[
                    (4.5, 6.5),
                    (19.5, 6.5),
                    (19.5, 17.5),
                    (4.5, 17.5),
                    (4.5, 6.5),
                ],
                1.0,
            )?;
            painter.polyline(&[(5.0, 19.5), (19.0, 5.0)], 1.0)
        }
        RowGlyph::Bell => {
            painter.polyline(&[(7.0, 17.0), (17.0, 17.0)], 1.0)?;
            painter.polyline(
                &[
                    (8.0, 17.0),
                    (8.0, 10.5),
                    (9.5, 6.5),
                    (12.0, 5.5),
                    (14.5, 6.5),
                    (16.0, 10.5),
                    (16.0, 17.0),
                ],
                1.0,
            )?;
            painter.polyline(&[(10.5, 19.5), (13.5, 19.5)], 1.0)
        }
        RowGlyph::Loupe => {
            painter.circle(10.5, 10.5, 5.8, 1.0)?;
            painter.polyline(&[(14.8, 14.8), (19.5, 19.5)], 1.0)
        }
        RowGlyph::Update => {
            painter.polyline(&[(12.0, 4.5), (12.0, 14.5)], 1.0)?;
            painter.polyline(&[(7.5, 10.0), (12.0, 14.5), (16.5, 10.0)], 1.0)?;
            painter.polyline(&[(5.0, 19.5), (19.0, 19.5)], 1.0)
        }
        RowGlyph::Settings => {
            painter.polyline(&[(5.0, 8.0), (19.0, 8.0)], 1.0)?;
            painter.polyline(&[(5.0, 16.0), (19.0, 16.0)], 1.0)?;
            painter.dot(9.0, 8.0, 2.0)?;
            painter.dot(15.0, 16.0, 2.0)
        }
        RowGlyph::Clipboard => {
            painter.polyline(
                &[
                    (7.5, 7.0),
                    (5.5, 7.0),
                    (5.5, 19.5),
                    (18.5, 19.5),
                    (18.5, 7.0),
                    (16.5, 7.0),
                ],
                1.0,
            )?;
            painter.polyline(
                &[(9.0, 4.5), (15.0, 4.5), (15.0, 8.5), (9.0, 8.5), (9.0, 4.5)],
                1.0,
            )?;
            painter.polyline(&[(8.5, 12.0), (15.5, 12.0)], 1.0)?;
            painter.polyline(&[(8.5, 15.5), (13.5, 15.5)], 1.0)
        }
        RowGlyph::Palette => {
            painter.circle(12.0, 12.0, 7.5, 1.0)?;
            painter.dot(9.0, 9.5, 1.5)?;
            painter.dot(14.5, 9.0, 1.5)?;
            painter.dot(15.0, 14.0, 1.5)
        }
        RowGlyph::Pen => {
            painter.polyline(
                &[
                    (6.0, 18.0),
                    (7.5, 13.5),
                    (16.0, 5.0),
                    (19.0, 8.0),
                    (10.5, 16.5),
                    (6.0, 18.0),
                ],
                1.0,
            )?;
            painter.polyline(&[(13.5, 7.5), (16.5, 10.5)], 1.0)
        }
    }
}

/// Vivid rounded-square icon tile used at the start of every list row
/// (phone-style solid tint with a white glyph).
fn draw_icon_tile(
    dc: HDC,
    rect: RectI,
    unit: f32,
    tint: COLORREF,
    glyph: RowGlyph,
) -> Result<(), WinError> {
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    fill_round_rect_ss(
        dc,
        ss(rect.left),
        ss(rect.top),
        ss(rect.right),
        ss(rect.bottom),
        TILE_RADIUS_DIP * unit,
        tint,
    )?;
    let cx = (ss(rect.left) + ss(rect.right)) as f32 * 0.5;
    let cy = (ss(rect.top) + ss(rect.bottom)) as f32 * 0.5;
    let size_ss = ss(rect.width()) as f32 * 0.58;
    let painter = make_icon(dc, cx, cy, size_ss, unit, col!(white), 1.5);
    draw_row_glyph(&painter, glyph)
}

/// Hover/pressed fill and focus ring for an interactive row inside a card.
fn draw_row_state(
    dc: HDC,
    row: RectI,
    unit: f32,
    hovered: bool,
    pressed: bool,
    focused: bool,
) -> Result<(), WinError> {
    let inset = (4.0 * unit).round() as i32;
    let left = ss(row.left) + inset;
    let top = ss(row.top) + inset;
    let right = (ss(row.right) - inset).max(left);
    let bottom = (ss(row.bottom) - inset).max(top);
    let radius = 14.0 * unit;
    if pressed {
        fill_round_rect_ss(dc, left, top, right, bottom, radius, col!(row_pressed_bg))?;
    } else if hovered {
        fill_round_rect_ss(dc, left, top, right, bottom, radius, col!(row_hover_bg))?;
    }
    if focused {
        draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
    }
    Ok(())
}

/// One list row inside a grouped card: vivid icon tile, title + optional subtitle.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_list_row(
    dc: HDC,
    card: RectI,
    text_right: i32,
    unit: f32,
    fonts: &Fonts,
    glyph: RowGlyph,
    tint: COLORREF,
    title: &str,
    title_font: &OwnedFont,
    subtitle: &str,
    subtitle_color: COLORREF,
    hovered: bool,
    pressed: bool,
    focused: bool,
) -> Result<(), WinError> {
    if card.is_empty() || card.width() <= 0 || card.height() <= 0 {
        return Ok(());
    }
    let dip = px_per_dip(unit);
    draw_row_state(dc, card, unit, hovered, pressed, focused)?;

    let pad = (CARD_PADDING_DIP as f32 * dip).round() as i32;
    let tile = (ROW_TILE_DIP as f32 * dip).round() as i32;
    let tile_top = card.top + (card.height() - tile).max(0) / 2;
    let tile_rect = RectI::new(
        card.left + pad,
        tile_top,
        card.left + pad + tile,
        tile_top + tile,
    );
    draw_icon_tile(dc, tile_rect, unit, tint, glyph)?;

    let gap = (CARD_LABEL_GAP_DIP as f32 * dip).round() as i32;
    let text_left = tile_rect.right + gap;
    let text_right = text_right.max(text_left);
    let title_height = (21.0 * dip).round() as i32;
    let subtitle_height = (16.0 * dip).round() as i32;
    if subtitle.is_empty() {
        draw_text_ss(
            dc,
            title,
            ss(text_left),
            ss(card.top),
            ss(text_right),
            ss(card.bottom),
            title_font,
            col!(text_primary),
            single_left_vcenter_ellipsis(),
        )?;
        return Ok(());
    }
    let block = title_height + subtitle_height;
    let text_top = card.top + (card.height() - block).max(0) / 2;
    draw_text_ss(
        dc,
        title,
        ss(text_left),
        ss(text_top),
        ss(text_right),
        ss(text_top + title_height),
        title_font,
        col!(text_primary),
        single_left_vcenter_ellipsis(),
    )?;
    draw_text_ss(
        dc,
        subtitle,
        ss(text_left),
        ss(text_top + title_height),
        ss(text_right),
        ss(text_top + block),
        &fonts.row_sub,
        subtitle_color,
        single_left_vcenter_ellipsis(),
    )
}

/// Home-page recent-copy row: the same card/row language as `draw_list_row`,
/// but image entries replace the colored glyph tile with their actual decoded
/// thumbnail. Text entries keep the amber type tile and show their real
/// summary plus a type/count metadata line.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_recent_copy_row(
    dc: HDC,
    card: RectI,
    text_right: i32,
    unit: f32,
    fonts: &Fonts,
    kind: RecentCopyKind,
    thumbnail: Option<&Bitmap>,
    title: &str,
    subtitle: &str,
    hovered: bool,
    pressed: bool,
    focused: bool,
) -> Result<(), WinError> {
    if card.is_empty() || card.width() <= 0 || card.height() <= 0 {
        return Ok(());
    }
    let dip = px_per_dip(unit);
    draw_row_state(dc, card, unit, hovered, pressed, focused)?;
    let pad = (CARD_PADDING_DIP as f32 * dip).round() as i32;
    let tile = (ROW_TILE_DIP as f32 * dip).round() as i32;
    let tile_top = card.top + (card.height() - tile).max(0) / 2;
    let tile_rect = RectI::new(
        card.left + pad,
        tile_top,
        card.left + pad + tile,
        tile_top + tile,
    );
    if let Some(bitmap) = thumbnail.filter(|bitmap| !bitmap.is_empty()) {
        let radius = TILE_RADIUS_DIP * unit;
        fill_round_rect_ss(
            dc,
            ss(tile_rect.left),
            ss(tile_rect.top),
            ss(tile_rect.right),
            ss(tile_rect.bottom),
            radius,
            col!(preview_bg),
        )?;
        stroke_round_rect_ss(
            dc,
            ss(tile_rect.left),
            ss(tile_rect.top),
            ss(tile_rect.right),
            ss(tile_rect.bottom),
            radius,
            col!(divider),
            (1.0 * unit).round().max(1.0) as i32,
        )?;
        let inset = (3.0 * dip).round() as i32;
        let stage_left = tile_rect.left + inset;
        let stage_top = tile_rect.top + inset;
        let stage_right = tile_rect.right - inset;
        let stage_bottom = tile_rect.bottom - inset;
        let stage_width = i64::from((stage_right - stage_left).max(0));
        let stage_height = i64::from((stage_bottom - stage_top).max(0));
        if stage_width > 0 && stage_height > 0 {
            let source_width = i64::from(bitmap.width().max(1));
            let source_height = i64::from(bitmap.height().max(1));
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
                bitmap,
                RectI::new(
                    ss(dest_left),
                    ss(dest_top),
                    ss(dest_left + dest_width),
                    ss(dest_top + dest_height),
                ),
            )?;
        }
    } else {
        let (glyph, tint) = match kind {
            RecentCopyKind::Image => (RowGlyph::Capture, TINT_BLUE),
            RecentCopyKind::Text => (RowGlyph::Clipboard, TINT_AMBER),
        };
        draw_icon_tile(dc, tile_rect, unit, tint, glyph)?;
    }

    let gap = (CARD_LABEL_GAP_DIP as f32 * dip).round() as i32;
    let text_left = tile_rect.right + gap;
    let text_right = text_right.max(text_left);
    let title_height = (21.0 * dip).round() as i32;
    let subtitle_height = (16.0 * dip).round() as i32;
    if subtitle.is_empty() {
        draw_text_ss(
            dc,
            title,
            ss(text_left),
            ss(card.top),
            ss(text_right),
            ss(card.bottom),
            &fonts.row_title,
            col!(text_primary),
            single_left_vcenter_ellipsis(),
        )?;
        return Ok(());
    }
    let block = title_height + subtitle_height;
    let text_top = card.top + (card.height() - block).max(0) / 2;
    draw_text_ss(
        dc,
        title,
        ss(text_left),
        ss(text_top),
        ss(text_right),
        ss(text_top + title_height),
        &fonts.row_title,
        col!(text_primary),
        single_left_vcenter_ellipsis(),
    )?;
    draw_text_ss(
        dc,
        subtitle,
        ss(text_left),
        ss(text_top + title_height),
        ss(text_right),
        ss(text_top + block),
        &fonts.row_sub,
        col!(text_secondary),
        single_left_vcenter_ellipsis(),
    )
}

/// Small read-only shortcut pill used by the home quick-action rows
/// (ADR-0067). It shows the current effective binding or "未设置".
pub(super) fn draw_shortcut_pill(
    dc: HDC,
    rect: RectI,
    unit: f32,
    label: &str,
    font: &OwnedFont,
) -> Result<(), WinError> {
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    let left = ss(rect.left);
    let top = ss(rect.top);
    let right = ss(rect.right);
    let bottom = ss(rect.bottom);
    let radius = (bottom - top) as f32 * 0.5;
    fill_round_rect_ss(dc, left, top, right, bottom, radius, col!(button_bg))?;
    stroke_round_rect_ss(
        dc,
        left,
        top,
        right,
        bottom,
        radius,
        col!(button_border),
        (1.0 * unit).round().max(1.0) as i32,
    )?;
    let pad = (7.0 * unit).round() as i32;
    draw_text_ss(
        dc,
        label,
        left + pad,
        top,
        (right - pad).max(left + pad),
        bottom,
        font,
        col!(text_secondary),
        single_center_vcenter_ellipsis(),
    )
}

/// Pill toggle switch used by settings rows (replaces the old checkbox).
fn draw_switch(
    dc: HDC,
    rect: RectI,
    unit: f32,
    checked: bool,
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
    let radius = (bottom - top) as f32 * 0.5;
    let track = if checked {
        if pressed {
            col!(accent_pressed)
        } else if hovered {
            col!(accent_hover)
        } else {
            col!(accent)
        }
    } else if hovered || pressed {
        col!(switch_off_hover)
    } else {
        col!(switch_off)
    };
    fill_round_rect_ss(dc, left, top, right, bottom, radius, track)?;
    let pad = 3.0 * unit;
    let knob_diameter = (bottom - top) as f32 - pad * 2.0;
    let knob_radius = knob_diameter * 0.5;
    let knob_cx = if checked {
        right as f32 - pad - knob_radius
    } else {
        left as f32 + pad + knob_radius
    };
    let knob_cy = (top + bottom) as f32 * 0.5;
    fill_ellipse_ss(
        dc,
        knob_cx,
        knob_cy,
        knob_radius,
        knob_radius,
        col!(switch_knob),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_option_row(
    dc: HDC,
    row: RectI,
    unit: f32,
    fonts: &Fonts,
    glyph: RowGlyph,
    tint: COLORREF,
    title: &str,
    checked: bool,
    hovered: bool,
    pressed: bool,
    focused: bool,
) -> Result<(), WinError> {
    if row.is_empty() {
        return Ok(());
    }
    let dip = px_per_dip(unit);
    let switch_width = (SWITCH_WIDTH_DIP as f32 * dip).round() as i32;
    let switch_height = (SWITCH_HEIGHT_DIP as f32 * dip).round() as i32;
    let inset = (CARD_CONTROL_INSET_DIP as f32 * dip).round() as i32;
    let switch_right = row.right - inset;
    let switch_left = switch_right - switch_width;
    let gap = (CARD_LABEL_GAP_DIP as f32 * dip).round() as i32;
    draw_list_row(
        dc,
        row,
        switch_left - gap,
        unit,
        fonts,
        glyph,
        tint,
        title,
        &fonts.row_title,
        "",
        col!(text_secondary),
        hovered,
        pressed,
        focused,
    )?;

    let switch_top = row.top + (row.height() - switch_height).max(0) / 2;
    draw_switch(
        dc,
        RectI::new(
            switch_left,
            switch_top,
            switch_right,
            switch_top + switch_height,
        ),
        unit,
        checked,
        hovered,
        pressed,
    )
}

/// Row whose right side carries a filled accent pill button (e.g. 检查更新 /
/// 下载 vX.Y.Z / 安装 vX.Y.Z) instead of a switch.
pub(super) fn action_row_button_rect(row: RectI, action: &str, dpi: u32) -> RectI {
    let dpi = dpi.max(96);
    let button_width = dip_px(fit_content_button_width_dip(action, dpi), dpi);
    let button_height = dip_px(30, dpi);
    let inset = dip_px(CARD_CONTROL_INSET_DIP, dpi);
    let button_right = (row.right - inset).max(row.left);
    let button_left = (button_right - button_width).max(row.left);
    let button_top = row.top + (row.height() - button_height).max(0) / 2;
    RectI::new(
        button_left,
        button_top,
        button_right,
        button_top + button_height,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_action_row(
    dc: HDC,
    row: RectI,
    unit: f32,
    dpi: u32,
    fonts: &Fonts,
    glyph: RowGlyph,
    tint: COLORREF,
    title: &str,
    action: &str,
    hovered: bool,
    pressed: bool,
    focused: bool,
) -> Result<(), WinError> {
    if row.is_empty() {
        return Ok(());
    }
    let dip = px_per_dip(unit);
    let gap = (CARD_LABEL_GAP_DIP as f32 * dip).round() as i32;
    let button = action_row_button_rect(row, action, dpi);
    let button_left = button.left;
    draw_list_row(
        dc,
        row,
        button_left - gap,
        unit,
        fonts,
        glyph,
        tint,
        title,
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        focused,
    )?;
    draw_primary_button(
        dc,
        button,
        unit,
        action,
        hovered,
        pressed,
        false,
        &fonts.label,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_hotkey_keycap(
    dc: HDC,
    rect: RectI,
    unit: f32,
    fonts: &Fonts,
    caption: &str,
    value: &str,
    recording: bool,
    modified: bool,
    hovered: bool,
    pressed: bool,
    focused: bool,
) -> Result<(), WinError> {
    let left = ss(rect.left);
    let top = ss(rect.top);
    let right = ss(rect.right);
    let bottom = ss(rect.bottom);
    let radius = 12.0 * unit;
    if focused {
        draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
    }
    let (background, border, caption_color, value_color) = if recording {
        let background = if pressed {
            col!(accent_pressed)
        } else if hovered {
            col!(accent_hover)
        } else {
            col!(accent)
        };
        (
            background,
            background,
            col!(recording_caption),
            col!(recording_value),
        )
    } else {
        let background = if pressed {
            col!(key_pressed_bg)
        } else if hovered {
            col!(key_hover_bg)
        } else {
            col!(key_normal_bg)
        };
        let border = if modified {
            col!(accent)
        } else if hovered || pressed {
            col!(key_hover_border)
        } else {
            col!(key_normal_border)
        };
        let caption_color = if modified {
            col!(accent_text)
        } else {
            col!(key_normal_caption)
        };
        (background, border, caption_color, col!(text_primary))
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
        if modified && !recording {
            (1.5 * unit).round().max(1.0) as i32
        } else {
            (1.0 * unit).round().max(1.0) as i32
        },
    )?;
    let caption_top = top + (3.0 * unit).round() as i32;
    let caption_bottom = caption_top + (10.0 * unit).round() as i32;
    draw_text_ss(
        dc,
        caption,
        left + (6.0 * unit).round() as i32,
        caption_top,
        right - (6.0 * unit).round() as i32,
        caption_bottom,
        &fonts.caption,
        caption_color,
        single_center_vcenter_ellipsis(),
    )?;
    draw_text_ss(
        dc,
        value,
        left + (6.0 * unit).round() as i32,
        caption_bottom,
        right - (6.0 * unit).round() as i32,
        bottom - (1.0 * unit).round() as i32,
        &fonts.keycap,
        value_color,
        single_center_vcenter_ellipsis(),
    )
}
