//! List-row widgets: icon tiles, row cards, option/action rows and keycaps.
//!
//! Every page renders its content as rows (ADR-0044); the row helpers here are
//! shared by the home, hotkey and settings pages.

use super::*;

fn draw_check_glyph(dc: HDC, cx: f32, cy: f32, size_ss: f32, unit: f32) -> Result<(), WinError> {
    let painter = make_icon(dc, cx, cy, size_ss, unit, col!(white), 2.0);
    painter.polyline(&[(6.0, 12.5), (10.2, 16.8), (18.2, 7.8)], 1.0)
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
    let radius = 8.0 * unit;
    if focused {
        draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
    }
    let hovered = enabled && hovered;
    let pressed = enabled && pressed;
    let background = if pressed {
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
        col!(checkbox_border)
    } else if hovered || pressed {
        col!(text_primary)
    } else {
        col!(text_secondary)
    };
    draw_text_ss(
        dc,
        label,
        left,
        top,
        right,
        bottom,
        font,
        text_color,
        single_center_vcenter(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_loupe_zoom_row(
    dc: HDC,
    layout: &SettingsLayout,
    unit: f32,
    value: &str,
    decrease_enabled: bool,
    increase_enabled: bool,
    hovered: Option<SettingsControl>,
    pressed: Option<SettingsControl>,
    focused: Option<SettingsControl>,
    fonts: &Fonts,
) -> Result<(), WinError> {
    if layout.loupe_zoom.is_empty() {
        return Ok(());
    }

    let value_left = ss(layout.loupe_zoom_value.left);
    let value_top = ss(layout.loupe_zoom_value.top);
    let value_right = ss(layout.loupe_zoom_value.right);
    let value_bottom = ss(layout.loupe_zoom_value.bottom);
    fill_round_rect_ss(
        dc,
        value_left,
        value_top,
        value_right,
        value_bottom,
        8.0 * unit,
        col!(button_bg),
    )?;
    stroke_round_rect_ss(
        dc,
        value_left,
        value_top,
        value_right,
        value_bottom,
        8.0 * unit,
        col!(button_border),
        (1.0 * unit).round().max(1.0) as i32,
    )?;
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

    let decrease_hovered = hovered == Some(SettingsControl::LoupeZoomDecrease);
    let decrease_pressed = pressed == Some(SettingsControl::LoupeZoomDecrease) && decrease_hovered;
    draw_step_button(
        dc,
        layout.loupe_zoom_decrease,
        unit,
        "-",
        decrease_enabled,
        decrease_hovered,
        decrease_pressed,
        focused == Some(SettingsControl::LoupeZoomDecrease),
        &fonts.label,
    )?;
    let increase_hovered = hovered == Some(SettingsControl::LoupeZoomIncrease);
    let increase_pressed = pressed == Some(SettingsControl::LoupeZoomIncrease) && increase_hovered;
    draw_step_button(
        dc,
        layout.loupe_zoom_increase,
        unit,
        "+",
        increase_enabled,
        increase_hovered,
        increase_pressed,
        focused == Some(SettingsControl::LoupeZoomIncrease),
        &fonts.label,
    )
}

/// Blends `from` toward `to` by `amount` (0..=1) in 8-bit RGB.
fn mix_color(from: COLORREF, to: COLORREF, amount: f32) -> COLORREF {
    let amount = amount.clamp(0.0, 1.0);
    let blend = |shift: u32| {
        let a = ((from.0 >> shift) & 0xFF) as f32;
        let b = ((to.0 >> shift) & 0xFF) as f32;
        (a + (b - a) * amount).round().clamp(0.0, 255.0) as u32
    };
    COLORREF(blend(0) | (blend(8) << 8) | (blend(16) << 16))
}

/// Physical pixels per DIP for the active render scale.
pub(super) fn px_per_dip(unit: f32) -> f32 {
    unit / SS as f32
}

/// Row glyphs drawn on the 24-DIP icon grid (ADR-0044).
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
    }
}

/// Tinted rounded icon tile used at the start of every list row.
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
    let background = mix_color(tint, col!(card_bg), 0.16);
    let foreground = mix_color(tint, col!(text_primary), 0.06);
    fill_round_rect_ss(
        dc,
        ss(rect.left),
        ss(rect.top),
        ss(rect.right),
        ss(rect.bottom),
        8.0 * unit,
        background,
    )?;
    let cx = (ss(rect.left) + ss(rect.right)) as f32 * 0.5;
    let cy = (ss(rect.top) + ss(rect.bottom)) as f32 * 0.5;
    let size_ss = ss(rect.width()) as f32 * 0.62;
    let painter = make_icon(dc, cx, cy, size_ss, unit, foreground, 1.5);
    draw_row_glyph(&painter, glyph)
}

/// One list row: rounded card, tinted icon tile, title + optional subtitle.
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
    let radius = ROW_RADIUS_DIP * unit;
    let left = ss(card.left);
    let top = ss(card.top);
    let right = ss(card.right);
    let bottom = ss(card.bottom);
    if focused {
        draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
    }
    let background = if pressed {
        col!(row_pressed_bg)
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
        col!(card_border),
        (1.0 * unit).round().max(1.0) as i32,
    )?;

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
    let title_height = (20.0 * dip).round() as i32;
    let subtitle_height = (15.0 * dip).round() as i32;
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
    let checkbox_size = (18.0 * dip).round() as i32;
    let inset = (CONTENT_MARGIN_DIP as f32 * dip).round() as i32;
    let checkbox_right = row.right - inset;
    let checkbox_left = checkbox_right - checkbox_size;
    let gap = (CARD_LABEL_GAP_DIP as f32 * dip).round() as i32;
    draw_list_row(
        dc,
        row,
        checkbox_left - gap,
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

    let cb_top = row.top + (row.height() - checkbox_size).max(0) / 2;
    let cb_left = ss(checkbox_left);
    let cb_top_ss = ss(cb_top);
    let cb_right = ss(checkbox_right);
    let cb_bottom = ss(cb_top + checkbox_size);
    let cb_radius = 6.0 * unit;
    let cb_border = (1.5 * unit).round().max(1.0) as i32;
    if checked {
        fill_round_rect_ss(
            dc,
            cb_left,
            cb_top_ss,
            cb_right,
            cb_bottom,
            cb_radius,
            col!(accent),
        )?;
        stroke_round_rect_ss(
            dc,
            cb_left,
            cb_top_ss,
            cb_right,
            cb_bottom,
            cb_radius,
            col!(accent),
            cb_border,
        )?;
        draw_check_glyph(
            dc,
            (cb_left + cb_right) as f32 * 0.5,
            (cb_top_ss + cb_bottom) as f32 * 0.5,
            (cb_right - cb_left) as f32,
            unit,
        )?;
    } else {
        fill_round_rect_ss(
            dc,
            cb_left,
            cb_top_ss,
            cb_right,
            cb_bottom,
            cb_radius,
            col!(card_bg),
        )?;
        let border = if hovered {
            col!(checkbox_hover_border)
        } else {
            col!(checkbox_border)
        };
        stroke_round_rect_ss(
            dc, cb_left, cb_top_ss, cb_right, cb_bottom, cb_radius, border, cb_border,
        )?;
    }
    Ok(())
}

/// Row whose right side carries a filled accent button (e.g. 检查更新 /
/// 下载并更新 vX.Y.Z) instead of a checkbox (interaction spec 3.8).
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
    let button_width = dip_px(96, dpi);
    let button_height = dip_px(28, dpi);
    let inset = dip_px(CARD_CONTROL_INSET_DIP, dpi);
    let button_right = row.right - inset;
    let button_left = button_right - button_width;
    let gap = (CARD_LABEL_GAP_DIP as f32 * dip).round() as i32;
    let button_top = row.top + (row.height() - button_height).max(0) / 2;
    let button = RectI::new(
        button_left,
        button_top,
        button_right,
        button_top + button_height,
    );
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
        hovered,
        pressed,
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
    let radius = 8.0 * unit;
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
        single_center_vcenter(),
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
        single_center_vcenter(),
    )
}
