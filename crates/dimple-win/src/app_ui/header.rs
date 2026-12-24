//! Main-window header: underline tabs and the two window actions.
//!
//! The header is a single row shared by the home, hotkey and settings pages
//! (ADR-0044, ADR-0045); page content lives in the parent module. The brand
//! mark and the shortcut reference moved out of the main window (ADR-0045).

use super::*;

/// Header: top inset + tab row + bottom inset, then a hairline divider.
const HEADER_TOP_DIP: i32 = 8;
const TAB_ROW_HEIGHT_DIP: i32 = 34;
const HEADER_BOTTOM_GAP_DIP: i32 = 6;
pub(super) const HEADER_HEIGHT_DIP: i32 =
    HEADER_TOP_DIP + TAB_ROW_HEIGHT_DIP + HEADER_BOTTOM_GAP_DIP;
/// Tab hit-area widths in page order (home, hotkey, settings).
const TAB_WIDTHS_DIP: [i32; 3] = [58, 92, 58];
const TAB_GAP_DIP: i32 = 6;
const TAB_PADDING_DIP: i32 = 12;
const TAB_UNDERLINE_DIP: i32 = 2;
/// Icon window-action buttons, vertically centred on the tab row.
const ACTION_ICON_DIP: i32 = 26;
const ACTION_GAP_DIP: i32 = 4;

#[derive(Clone, Copy, Debug)]
pub struct TabBarLayout {
    pub bar: RectI,
    pub home: RectI,
    pub hotkey: RectI,
    pub settings: RectI,
}

impl TabBarLayout {
    pub fn rect(&self, tab: MainTab) -> RectI {
        match tab {
            MainTab::Home => self.home,
            MainTab::Hotkey => self.hotkey,
            MainTab::Settings => self.settings,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<MainTab> {
        MainTab::ALL
            .into_iter()
            .find(|tab| self.rect(*tab).contains_point(point))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAction {
    HideToTray,
    Exit,
}

impl WindowAction {
    pub const ALL: [WindowAction; 2] = [WindowAction::HideToTray, WindowAction::Exit];

    pub fn next(self, backwards: bool) -> Self {
        let count = Self::ALL.len();
        let index = Self::ALL
            .iter()
            .position(|action| *action == self)
            .unwrap_or(0);
        let next = if backwards {
            (index + count - 1) % count
        } else {
            (index + 1) % count
        };
        Self::ALL[next]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HeaderActionsLayout {
    pub hide: RectI,
    pub exit: RectI,
}

impl HeaderActionsLayout {
    pub fn rect(&self, action: WindowAction) -> RectI {
        match action {
            WindowAction::HideToTray => self.hide,
            WindowAction::Exit => self.exit,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<WindowAction> {
        WindowAction::ALL
            .into_iter()
            .find(|action| self.rect(*action).contains_point(point))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HeaderSurface {
    pub active_tab: MainTab,
    pub hovered_tab: Option<MainTab>,
    pub pressed_tab: Option<MainTab>,
    pub focused_tab: Option<MainTab>,
    pub hovered_action: Option<WindowAction>,
    pub pressed_action: Option<WindowAction>,
    pub focused_action: Option<WindowAction>,
    /// Optional count drawn after the tab label, in `MainTab::ALL` order.
    pub tab_counts: [Option<u32>; 3],
}

struct HeaderRects {
    tabs: TabBarLayout,
    actions: HeaderActionsLayout,
}

fn header_rects(width: u32, dpi: u32) -> HeaderRects {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let content_left = margin;
    let content_right = (width_i - margin).max(content_left);

    // Tab row: left-aligned text tabs with fixed widths per page (ADR-0044).
    let tab_top = dip_px(HEADER_TOP_DIP, dpi);
    let tab_height = dip_px(TAB_ROW_HEIGHT_DIP, dpi);
    let tab_gap = dip_px(TAB_GAP_DIP, dpi);
    let mut left = content_left;
    let mut tab_rects = [RectI::new(content_left, tab_top, content_left, tab_top); 3];
    for (index, width_dip) in TAB_WIDTHS_DIP.into_iter().enumerate() {
        let tab_width = dip_px(width_dip, dpi);
        tab_rects[index] = RectI::new(left, tab_top, left + tab_width, tab_top + tab_height);
        left += tab_width + tab_gap;
    }
    let [home, hotkey, settings] = tab_rects;
    let bar = RectI::new(
        content_left,
        tab_top,
        tab_rects[2].right.max(content_left),
        tab_top + tab_height,
    );
    let tabs = TabBarLayout {
        bar,
        home,
        hotkey,
        settings,
    };

    // The two icon actions hug the right edge, centred on the tab row.
    let action_size = dip_px(ACTION_ICON_DIP, dpi);
    let action_top = tab_top + (tab_height - action_size).max(0) / 2;
    let action_gap = dip_px(ACTION_GAP_DIP, dpi);
    let exit_left = (content_right - action_size).max(content_left);
    let exit = RectI::new(
        exit_left,
        action_top,
        exit_left + action_size,
        action_top + action_size,
    );
    let hide_left = (exit.left - action_gap - action_size).max(content_left);
    let hide = RectI::new(
        hide_left,
        action_top,
        hide_left + action_size,
        action_top + action_size,
    );
    HeaderRects {
        tabs,
        actions: HeaderActionsLayout { hide, exit },
    }
}

pub fn tab_bar_layout(width: u32, dpi: u32) -> TabBarLayout {
    header_rects(width, dpi).tabs
}

pub fn header_actions_layout(width: u32, dpi: u32) -> HeaderActionsLayout {
    header_rects(width, dpi).actions
}

#[allow(clippy::too_many_arguments)]
fn draw_header_action_button(
    dc: HDC,
    rect: RectI,
    unit: f32,
    action: WindowAction,
    hovered: bool,
    pressed: bool,
    focused: bool,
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
    let danger_active = action == WindowAction::Exit && (hovered || pressed);
    let (background, foreground) = if danger_active {
        (
            Some(if pressed {
                col!(danger_pressed)
            } else {
                col!(danger_soft)
            }),
            col!(danger),
        )
    } else if pressed {
        (Some(col!(row_pressed_bg)), col!(text_primary))
    } else if hovered {
        (Some(col!(row_hover_bg)), col!(text_primary))
    } else {
        (None, col!(text_secondary))
    };
    if let Some(background) = background {
        fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
    }
    // Compact icon instead of a text label (spec 2.0): a down-chevron into a
    // tray for "hide to tray", a cross for "exit", drawn on the 24-DIP grid.
    let painter = make_icon(
        dc,
        (left + right) as f32 / 2.0,
        (top + bottom) as f32 / 2.0,
        14.0 * unit,
        unit,
        foreground,
        1.5,
    );
    let segments: &[&[(f32, f32)]] = if action == WindowAction::Exit {
        &[&[(7.5, 7.5), (16.5, 16.5)], &[(16.5, 7.5), (7.5, 16.5)]]
    } else {
        &[
            &[(5.5, 8.5), (12.0, 15.0), (18.5, 8.5)],
            &[(4.5, 19.5), (19.5, 19.5)],
        ]
    };
    for segment in segments {
        painter.polyline(segment, 1.0)?;
    }
    Ok(())
}

fn draw_header_actions(
    dc: HDC,
    width: u32,
    dpi: u32,
    unit: f32,
    header: &HeaderSurface,
) -> Result<(), WinError> {
    let layout = header_actions_layout(width, dpi);
    for action in WindowAction::ALL {
        let rect = layout.rect(action);
        let hovered = header.hovered_action == Some(action);
        let pressed = header.pressed_action == Some(action) && hovered;
        let focused = header.focused_action == Some(action);
        draw_header_action_button(dc, rect, unit, action, hovered, pressed, focused)?;
    }
    Ok(())
}

fn draw_tab_bar(
    dc: HDC,
    width: u32,
    dpi: u32,
    unit: f32,
    fonts: &Fonts,
    header: &HeaderSurface,
) -> Result<(), WinError> {
    let tabs = tab_bar_layout(width, dpi);
    let dip = px_per_dip(unit);
    let pad = (TAB_PADDING_DIP as f32 * dip).round() as i32;
    let underline = (TAB_UNDERLINE_DIP as f32 * dip).round().max(1.0) as i32;
    for (index, tab) in MainTab::ALL.into_iter().enumerate() {
        let rect = tabs.rect(tab);
        if rect.is_empty() {
            continue;
        }
        let left = ss(rect.left);
        let top = ss(rect.top);
        let right = ss(rect.right);
        let bottom = ss(rect.bottom);
        let radius = 8.0 * unit;
        let active = tab == header.active_tab;
        let hovered = header.hovered_tab == Some(tab);
        let pressed = header.pressed_tab == Some(tab) && hovered;
        if hovered || pressed {
            fill_round_rect_ss(
                dc,
                left,
                top,
                right,
                bottom,
                radius,
                if pressed {
                    col!(row_pressed_bg)
                } else {
                    col!(row_hover_bg)
                },
            )?;
        }
        if header.focused_tab == Some(tab) {
            draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
        }
        let count = header.tab_counts.get(index).copied().flatten();
        let count_width = if count.is_some() {
            (18.0 * dip).round() as i32
        } else {
            0
        };
        let label_left = ss(rect.left + pad);
        let label_right = ss(rect.right - pad - count_width).max(label_left);
        let foreground = if active {
            col!(text_primary)
        } else {
            col!(text_secondary)
        };
        draw_text_ss(
            dc,
            tab.label(),
            label_left,
            top,
            label_right,
            bottom,
            &fonts.tab,
            foreground,
            single_left_vcenter(),
        )?;
        if let Some(count) = count {
            draw_text_ss(
                dc,
                &count.to_string(),
                label_right,
                top,
                ss(rect.right - pad),
                bottom,
                &fonts.caption,
                col!(text_secondary),
                single_right_vcenter_ellipsis(),
            )?;
        }
        if active {
            fill_rect_ss(
                dc,
                ss(rect.left + pad),
                ss(rect.bottom - underline),
                ss(rect.right - pad),
                bottom,
                col!(text_primary),
            )?;
        }
    }
    Ok(())
}

pub(super) fn draw_window_header(
    dc: HDC,
    width: u32,
    dpi: u32,
    unit: f32,
    fonts: &Fonts,
    header: &HeaderSurface,
) -> Result<(), WinError> {
    // Single-row header (ADR-0045): tabs on the left, the two window actions
    // on the right, with a hairline divider underneath.
    let header_bottom = dip_px(HEADER_HEIGHT_DIP, dpi);
    fill_rect_ss(dc, 0, 0, ss(width as i32), ss(header_bottom), col!(bg))?;
    let hairline = (1.0 * unit).round().max(1.0) as i32;
    fill_rect_ss(
        dc,
        0,
        ss(header_bottom) - hairline,
        ss(width as i32),
        ss(header_bottom),
        col!(divider),
    )?;
    draw_header_actions(dc, width, dpi, unit, header)?;
    draw_tab_bar(dc, width, dpi, unit, fonts, header)
}
