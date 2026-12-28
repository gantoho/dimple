//! Main-window header: phone-style large page title, segmented page switcher
//! and the two window actions (ADR-0047).
//!
//! The header is shared by the home, hotkey and settings pages; page content
//! lives in the parent module.

use super::*;

/// Header: title row + segmented tab track + bottom gap (no divider).
const TITLE_TOP_DIP: i32 = 14;
const TITLE_ROW_HEIGHT_DIP: i32 = 36;
const TAB_ROW_TOP_DIP: i32 = 56;
const TAB_ROW_HEIGHT_DIP: i32 = 36;
const TAB_TRACK_INSET_DIP: i32 = 3;
pub(super) const HEADER_HEIGHT_DIP: i32 = 102;
/// Icon window-action buttons, vertically centred on the title row.
const ACTION_ICON_DIP: i32 = 26;
const ACTION_GAP_DIP: i32 = 6;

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

    // Segmented tab track: three equal segments spanning the content width.
    let tab_top = dip_px(TAB_ROW_TOP_DIP, dpi);
    let tab_bottom = tab_top + dip_px(TAB_ROW_HEIGHT_DIP, dpi);
    let track_width = (content_right - content_left).max(0);
    let boundary = |index: i32| content_left + track_width * index / 3;
    let home = RectI::new(boundary(0), tab_top, boundary(1), tab_bottom);
    let hotkey = RectI::new(boundary(1), tab_top, boundary(2), tab_bottom);
    let settings = RectI::new(boundary(2), tab_top, content_right, tab_bottom);
    let bar = RectI::new(content_left, tab_top, content_right, tab_bottom);
    let tabs = TabBarLayout {
        bar,
        home,
        hotkey,
        settings,
    };

    // The two icon actions hug the right edge, centred on the title row.
    let title_top = dip_px(TITLE_TOP_DIP, dpi);
    let title_height = dip_px(TITLE_ROW_HEIGHT_DIP, dpi);
    let action_size = dip_px(ACTION_ICON_DIP, dpi);
    let action_top = title_top + (title_height - action_size).max(0) / 2;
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
    let radius = (bottom - top) as f32 * 0.5;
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
    // Compact icon instead of a text label: a down-chevron into a tray for
    // "hide to tray", a cross for "exit", drawn on the 24-DIP grid.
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
    if tabs.bar.is_empty() {
        return Ok(());
    }
    let bar_left = ss(tabs.bar.left);
    let bar_top = ss(tabs.bar.top);
    let bar_right = ss(tabs.bar.right);
    let bar_bottom = ss(tabs.bar.bottom);
    fill_round_rect_ss(
        dc,
        bar_left,
        bar_top,
        bar_right,
        bar_bottom,
        (bar_bottom - bar_top) as f32 * 0.5,
        col!(tab_track_bg),
    )?;
    let inset = ss(dip_px(TAB_TRACK_INSET_DIP, dpi));
    for (index, tab) in MainTab::ALL.into_iter().enumerate() {
        let rect = tabs.rect(tab);
        if rect.is_empty() {
            continue;
        }
        let left = ss(rect.left) + inset;
        let top = ss(rect.top) + inset;
        let right = (ss(rect.right) - inset).max(left);
        let bottom = (ss(rect.bottom) - inset).max(top);
        let radius = (bottom - top) as f32 * 0.5;
        let active = tab == header.active_tab;
        let hovered = header.hovered_tab == Some(tab);
        let pressed = header.pressed_tab == Some(tab) && hovered;
        if header.focused_tab == Some(tab) {
            draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
        }
        let background = if active {
            Some(col!(accent))
        } else if pressed {
            Some(col!(row_pressed_bg))
        } else if hovered {
            Some(col!(row_hover_bg))
        } else {
            None
        };
        if let Some(background) = background {
            fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
        }
        let count = header.tab_counts.get(index).copied().flatten();
        let label = match count {
            Some(count) => format!("{} {count}", tab.label()),
            None => tab.label().to_owned(),
        };
        let foreground = if active {
            col!(white)
        } else if hovered || pressed {
            col!(text_primary)
        } else {
            col!(text_secondary)
        };
        draw_text_ss(
            dc,
            &label,
            left,
            top,
            right,
            bottom,
            &fonts.tab,
            foreground,
            single_center_vcenter_ellipsis(),
        )?;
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
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let header_bottom = dip_px(HEADER_HEIGHT_DIP, dpi);
    fill_rect_ss(dc, 0, 0, ss(width_i), ss(header_bottom), col!(bg))?;
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let actions = header_actions_layout(width, dpi);
    let title_top = dip_px(TITLE_TOP_DIP, dpi);
    let title_bottom = title_top + dip_px(TITLE_ROW_HEIGHT_DIP, dpi);
    draw_text_ss(
        dc,
        header.active_tab.label(),
        ss(margin),
        ss(title_top),
        ss(actions.hide.left - margin),
        ss(title_bottom),
        &fonts.page_title,
        col!(text_primary),
        single_left_vcenter(),
    )?;
    draw_header_actions(dc, width, dpi, unit, header)?;
    draw_tab_bar(dc, width, dpi, unit, fonts, header)
}
