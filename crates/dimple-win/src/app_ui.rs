//! Self-drawn client areas for the main window's global-tab pages.
//!
//! The main window keeps a standard caption and paints its complete client
//! area into an opaque BGRA8 bitmap. GDI draws cards, icons and text on a 4x
//! supersampled DIB; this module box-filters it back to the client resolution
//! (ADR-0008). The home, hotkey and settings pages share one fixed-size window
//! and a persistent header tab bar, switching only their painted content
//! (ADR-0009, ADR-0010). Layouts use DIP coordinates converted with the
//! window DPI.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;

use dimple_core::{Bitmap, PointI, RectI};
use windows::Win32::Foundation::{COLORREF, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, BS_SOLID, CLIP_DEFAULT_PRECIS, CreateDIBSection, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK, DeleteObject,
    DrawTextW, Ellipse, ExtCreatePen, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, GdiAlphaBlend,
    GetStockObject, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN, LOGBRUSH, NULL_BRUSH, NULL_PEN,
    OUT_DEFAULT_PRECIS, PS_ENDCAP_ROUND, PS_GEOMETRIC, PS_JOIN_ROUND, PS_SOLID, Polyline,
    RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::PCWSTR;

use crate::error::{WinError, WinResultExt};
use crate::gdi::{MemoryDc, OwnedBitmap, ScreenDc, SelectedBitmapGuard};
use crate::shortcuts;
use crate::theme::Theme;
use crate::util::wide_string;

const SS: i32 = 4;

/// 460 DIP keeps the header actions clear of the tab strip (tabs end at 240,
/// the right action group spans 170 + 24 margin) while staying narrow.
pub const MAIN_CLIENT_WIDTH_DIP: i32 = 300;
/// Shared height (ADR-0040, ADR-0041): fits the hotkey page with five hotkey
/// rows, a visible status card (five shortcut rows) and the settings page with
/// the update card and magnifier zoom row.
pub const MAIN_CLIENT_HEIGHT_DIP: i32 = 456;
pub const SETTINGS_CLIENT_WIDTH_DIP: i32 = MAIN_CLIENT_WIDTH_DIP;
pub const SETTINGS_CLIENT_HEIGHT_DIP: i32 = MAIN_CLIENT_HEIGHT_DIP;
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
const CARD_TOP_DIP: i32 = 48;
const CARD_PADDING_DIP: i32 = 14;
const CARD_CONTROL_INSET_DIP: i32 = 12;
const CARD_LABEL_GAP_DIP: i32 = 10;
const STATUS_HEIGHT_DIP: i32 = 52;
const SHORTCUT_CARD_TITLE_DIP: i32 = 16;
const SHORTCUT_CARD_TITLE_GAP_DIP: i32 = 1;
const SHORTCUT_CARD_PADDING_DIP: i32 = 5;
const SHORTCUT_CARD_SIDE_PADDING_DIP: i32 = 12;
const SHORTCUT_ROW_HEIGHT_DIP: i32 = 15;
const SHORTCUT_WHEEL_ROWS_PER_NOTCH: i32 = 2;
/// Page side margin (single source for every page).
const CONTENT_MARGIN_DIP: i32 = 12;
/// Vertical gap between stacked blocks (cards, status, header).
const CARD_GAP_DIP: i32 = 6;
/// Tab strip geometry inside the header.
const HEADER_BAR_TOP_DIP: i32 = 8;
const HEADER_BAR_WIDTH_DIP: i32 = 156;
const HEADER_BAR_HEIGHT_DIP: i32 = 28;
/// Icon window-action buttons (compact enough to coexist with the tabs).
const ACTION_ICON_DIP: i32 = 26;
const ACTION_GAP_DIP: i32 = 4;
/// Shared footer button geometry.
const FOOTER_BUTTON_HEIGHT_DIP: i32 = 30;
const FOOTER_CANCEL_WIDTH_DIP: i32 = 72;
const FOOTER_SAVE_WIDTH_DIP: i32 = 88;
const FOOTER_BUTTON_GAP_DIP: i32 = 6;
/// Distance from the window bottom to the footer buttons.
const FOOTER_BOTTOM_DIP: i32 = 10;

const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF((red as u32) | ((green as u32) << 8) | ((blue as u32) << 16))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Palette {
    bg: COLORREF,
    card_bg: COLORREF,
    card_border: COLORREF,
    text_primary: COLORREF,
    text_secondary: COLORREF,
    accent: COLORREF,
    accent_hover: COLORREF,
    accent_pressed: COLORREF,
    accent_text: COLORREF,
    focus_ring: COLORREF,
    button_bg: COLORREF,
    button_border: COLORREF,
    button_hover_bg: COLORREF,
    button_hover_border: COLORREF,
    button_pressed_bg: COLORREF,
    row_hover_bg: COLORREF,
    row_pressed_bg: COLORREF,
    danger: COLORREF,
    danger_soft: COLORREF,
    danger_pressed: COLORREF,
    divider: COLORREF,
    checkbox_border: COLORREF,
    checkbox_hover_border: COLORREF,
    warning_icon: COLORREF,
    warning_text: COLORREF,
    status_dot: COLORREF,
    white: COLORREF,
    recording_caption: COLORREF,
    recording_value: COLORREF,
    key_normal_caption: COLORREF,
    key_normal_bg: COLORREF,
    key_hover_bg: COLORREF,
    key_pressed_bg: COLORREF,
    key_normal_border: COLORREF,
    key_hover_border: COLORREF,
    tab_hover_bg: COLORREF,
    tab_pressed_bg: COLORREF,
    selection_bg: COLORREF,
    preview_bg: COLORREF,
    text_disabled: COLORREF,
}

impl Palette {
    const LIGHT: Self = Self {
        bg: rgb(0xF5, 0xF6, 0xF8),
        card_bg: rgb(0xFF, 0xFF, 0xFF),
        card_border: rgb(0xE2, 0xE6, 0xEC),
        text_primary: rgb(0x1F, 0x23, 0x28),
        text_secondary: rgb(0x57, 0x60, 0x6A),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        accent_text: rgb(0x1D, 0x5F, 0xD6),
        focus_ring: rgb(0x93, 0xBC, 0xFA),
        button_bg: rgb(0xFF, 0xFF, 0xFF),
        button_border: rgb(0xD9, 0xDE, 0xE6),
        button_hover_bg: rgb(0xF7, 0xF8, 0xFA),
        button_hover_border: rgb(0xC7, 0xD0, 0xDC),
        button_pressed_bg: rgb(0xEE, 0xF1, 0xF5),
        row_hover_bg: rgb(0xF4, 0xF5, 0xF7),
        row_pressed_bg: rgb(0xEC, 0xEE, 0xF2),
        danger: rgb(0xB4, 0x23, 0x18),
        danger_soft: rgb(0xFD, 0xF1, 0xEF),
        danger_pressed: rgb(0xFA, 0xE3, 0xDF),
        divider: rgb(0xE9, 0xEC, 0xF0),
        checkbox_border: rgb(0xC2, 0xC9, 0xD3),
        checkbox_hover_border: rgb(0x9C, 0xB7, 0xDC),
        warning_icon: rgb(0xD9, 0x77, 0x06),
        warning_text: rgb(0xB4, 0x53, 0x09),
        status_dot: rgb(0x2F, 0x7C, 0xF6),
        white: rgb(0xFF, 0xFF, 0xFF),
        recording_caption: rgb(0xE3, 0xEE, 0xFF),
        recording_value: rgb(0xFF, 0xFF, 0xFF),
        key_normal_caption: rgb(0x86, 0x8E, 0x99),
        key_normal_bg: rgb(0xF7, 0xF8, 0xFA),
        key_hover_bg: rgb(0xF0, 0xF2, 0xF5),
        key_pressed_bg: rgb(0xE8, 0xEB, 0xEF),
        key_normal_border: rgb(0xDD, 0xE1, 0xE7),
        key_hover_border: rgb(0xC7, 0xD0, 0xDC),
        tab_hover_bg: rgb(0xEC, 0xEE, 0xF2),
        tab_pressed_bg: rgb(0xE2, 0xE5, 0xEA),
        selection_bg: rgb(0xE7, 0xF0, 0xFE),
        preview_bg: rgb(0xF1, 0xF3, 0xF6),
        text_disabled: rgb(0x9A, 0xA2, 0xAD),
    };

    const DARK: Self = Self {
        bg: rgb(0x1B, 0x1D, 0x21),
        card_bg: rgb(0x24, 0x27, 0x2D),
        card_border: rgb(0x34, 0x38, 0x40),
        text_primary: rgb(0xE8, 0xEA, 0xED),
        text_secondary: rgb(0xA8, 0xAE, 0xB8),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        accent_text: rgb(0x86, 0xB9, 0xFF),
        focus_ring: rgb(0x5B, 0x86, 0xCC),
        button_bg: rgb(0x24, 0x27, 0x2D),
        button_border: rgb(0x3A, 0x3F, 0x48),
        button_hover_bg: rgb(0x2C, 0x30, 0x38),
        button_hover_border: rgb(0x4A, 0x51, 0x5C),
        button_pressed_bg: rgb(0x33, 0x38, 0x42),
        row_hover_bg: rgb(0x2B, 0x2F, 0x36),
        row_pressed_bg: rgb(0x32, 0x37, 0x40),
        danger: rgb(0xF9, 0x70, 0x66),
        danger_soft: rgb(0x3A, 0x20, 0x20),
        danger_pressed: rgb(0x4A, 0x26, 0x26),
        divider: rgb(0x33, 0x37, 0x3E),
        checkbox_border: rgb(0x59, 0x61, 0x6D),
        checkbox_hover_border: rgb(0x7B, 0xA6, 0xE8),
        warning_icon: rgb(0xF0, 0xA4, 0x3A),
        warning_text: rgb(0xF2, 0xB4, 0x5C),
        status_dot: rgb(0x2F, 0x7C, 0xF6),
        white: rgb(0xFF, 0xFF, 0xFF),
        recording_caption: rgb(0xE3, 0xEE, 0xFF),
        recording_value: rgb(0xFF, 0xFF, 0xFF),
        key_normal_caption: rgb(0x8E, 0x96, 0xA3),
        key_normal_bg: rgb(0x2B, 0x2F, 0x36),
        key_hover_bg: rgb(0x32, 0x37, 0x40),
        key_pressed_bg: rgb(0x3A, 0x40, 0x4A),
        key_normal_border: rgb(0x3B, 0x41, 0x4B),
        key_hover_border: rgb(0x52, 0x5B, 0x68),
        tab_hover_bg: rgb(0x2C, 0x30, 0x38),
        tab_pressed_bg: rgb(0x34, 0x39, 0x43),
        selection_bg: rgb(0x22, 0x33, 0x4D),
        preview_bg: rgb(0x1E, 0x21, 0x26),
        text_disabled: rgb(0x6B, 0x72, 0x7D),
    };

    const fn for_theme(theme: Theme) -> Self {
        match theme {
            Theme::Light => Self::LIGHT,
            Theme::Dark => Self::DARK,
        }
    }
}

thread_local! {
    static ACTIVE_PALETTE: Cell<Palette> = const { Cell::new(Palette::LIGHT) };
    static ACTIVE_RENDER_SCALE: Cell<i32> = const { Cell::new(SS) };
}

fn palette() -> Palette {
    ACTIVE_PALETTE.with(Cell::get)
}

fn set_palette(theme: Theme) {
    ACTIVE_PALETTE.with(|active| active.set(Palette::for_theme(theme)));
}

macro_rules! col {
    ($field:ident) => {
        palette().$field
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainTab {
    Home,
    Hotkey,
    Settings,
}

impl MainTab {
    pub const ALL: [MainTab; 3] = [MainTab::Home, MainTab::Hotkey, MainTab::Settings];

    pub const fn label(self) -> &'static str {
        match self {
            MainTab::Home => "首页",
            MainTab::Hotkey => "快捷键",
            MainTab::Settings => "设置",
        }
    }
}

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
pub enum MainAction {
    StartCapture,
}

impl MainAction {
    pub const ALL: [MainAction; 1] = [MainAction::StartCapture];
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
}

#[derive(Clone, Copy, Debug)]
pub struct MainLayout {
    pub start: RectI,
    pub hero_title: RectI,
    hero: RectI,
    status: RectI,
}

impl MainLayout {
    pub fn rect(&self, action: MainAction) -> RectI {
        match action {
            MainAction::StartCapture => self.start,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<MainAction> {
        MainAction::ALL
            .into_iter()
            .find(|action| self.rect(*action).contains_point(point))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MainWindowSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub header: HeaderSurface,
    pub status: &'a str,
    pub hovered: Option<MainAction>,
    pub pressed: Option<MainAction>,
    pub focused: Option<MainAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyControl {
    Hotkey,
    PinHotkey,
    HistoryHotkey,
    ToggleMainHotkey,
    ClosePinsHotkey,
    Cancel,
    Save,
}

impl HotkeyControl {
    pub const TAB_ORDER: [HotkeyControl; 7] = [
        HotkeyControl::Hotkey,
        HotkeyControl::PinHotkey,
        HotkeyControl::HistoryHotkey,
        HotkeyControl::ToggleMainHotkey,
        HotkeyControl::ClosePinsHotkey,
        HotkeyControl::Cancel,
        HotkeyControl::Save,
    ];

    pub fn next(self, backwards: bool) -> Self {
        let count = Self::TAB_ORDER.len();
        let index = Self::TAB_ORDER
            .iter()
            .position(|control| *control == self)
            .unwrap_or(0);
        let next = if backwards {
            (index + count - 1) % count
        } else {
            (index + 1) % count
        };
        Self::TAB_ORDER[next]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HotkeyLayout {
    pub hotkey: RectI,
    pub hotkey_title: RectI,
    pub pin_hotkey: RectI,
    pub pin_hotkey_title: RectI,
    pub history_hotkey: RectI,
    pub history_hotkey_title: RectI,
    pub toggle_main_hotkey: RectI,
    pub toggle_main_hotkey_title: RectI,
    pub close_pins_hotkey: RectI,
    pub close_pins_hotkey_title: RectI,
    pub cancel: RectI,
    pub save: RectI,
    hotkey_card: RectI,
    status_card: RectI,
    shortcuts_card: RectI,
    shortcuts_viewport: RectI,
    shortcut_row_height: i32,
}

impl HotkeyLayout {
    pub fn rect(&self, control: HotkeyControl) -> RectI {
        match control {
            HotkeyControl::Hotkey => self.hotkey,
            HotkeyControl::PinHotkey => self.pin_hotkey,
            HotkeyControl::HistoryHotkey => self.history_hotkey,
            HotkeyControl::ToggleMainHotkey => self.toggle_main_hotkey,
            HotkeyControl::ClosePinsHotkey => self.close_pins_hotkey,
            HotkeyControl::Cancel => self.cancel,
            HotkeyControl::Save => self.save,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<HotkeyControl> {
        HotkeyControl::TAB_ORDER
            .into_iter()
            .find(|control| self.rect(*control).contains_point(point))
    }

    pub fn shortcut_visible_rows(&self) -> usize {
        if self.shortcut_row_height <= 0 {
            return 0;
        }
        (self.shortcuts_viewport.height().max(0) / self.shortcut_row_height) as usize
    }

    pub fn shortcut_max_scroll(&self) -> usize {
        shortcuts::fixed_shortcut_row_count().saturating_sub(self.shortcut_visible_rows())
    }
}

/// Scrolls the shortcut reference by whole wheel notches, clamped to the list.
/// Positive wheel deltas move toward the first rows.
pub fn scroll_shortcut_rows(current: usize, wheel_delta: i32, max_scroll: usize) -> usize {
    let notches = wheel_delta / 120;
    if notches == 0 {
        return current.min(max_scroll);
    }
    let rows = notches.saturating_mul(SHORTCUT_WHEEL_ROWS_PER_NOTCH);
    if rows > 0 {
        current.saturating_sub(rows as usize)
    } else {
        current.saturating_add((-rows) as usize).min(max_scroll)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HotkeyWindowSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub header: HeaderSurface,
    pub hotkey_caption: &'a str,
    pub hotkey_value: &'a str,
    pub hotkey_recording: bool,
    pub hotkey_modified: bool,
    pub pin_caption: &'a str,
    pub pin_value: &'a str,
    pub pin_recording: bool,
    pub pin_modified: bool,
    pub history_caption: &'a str,
    pub history_value: &'a str,
    pub history_recording: bool,
    pub history_modified: bool,
    pub toggle_main_caption: &'a str,
    pub toggle_main_value: &'a str,
    pub toggle_main_recording: bool,
    pub toggle_main_modified: bool,
    pub close_pins_caption: &'a str,
    pub close_pins_value: &'a str,
    pub close_pins_recording: bool,
    pub close_pins_modified: bool,
    pub status: &'a str,
    pub status_tone: SettingsStatusTone,
    pub hovered: Option<HotkeyControl>,
    pub pressed: Option<HotkeyControl>,
    pub focused: Option<HotkeyControl>,
    pub shortcut_scroll: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsControl {
    Autostart,
    HideUi,
    DisableNotifications,
    LoupeZoomDecrease,
    LoupeZoomIncrease,
    Update,
    AutoUpdate,
    Cancel,
    Save,
}

impl SettingsControl {
    pub const TAB_ORDER: [SettingsControl; 9] = [
        SettingsControl::Autostart,
        SettingsControl::HideUi,
        SettingsControl::DisableNotifications,
        SettingsControl::LoupeZoomDecrease,
        SettingsControl::LoupeZoomIncrease,
        SettingsControl::Update,
        SettingsControl::AutoUpdate,
        SettingsControl::Cancel,
        SettingsControl::Save,
    ];

    pub fn next(self, backwards: bool) -> Self {
        let count = Self::TAB_ORDER.len();
        let index = Self::TAB_ORDER
            .iter()
            .position(|control| *control == self)
            .unwrap_or(0);
        let next = if backwards {
            (index + count - 1) % count
        } else {
            (index + 1) % count
        };
        Self::TAB_ORDER[next]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsStatusTone {
    Info,
    Warning,
}

#[derive(Clone, Copy, Debug)]
pub struct SettingsLayout {
    pub autostart: RectI,
    pub hide_ui: RectI,
    pub disable_notifications: RectI,
    pub loupe_zoom: RectI,
    pub loupe_zoom_decrease: RectI,
    pub loupe_zoom_increase: RectI,
    loupe_zoom_value: RectI,
    pub update: RectI,
    pub auto_update: RectI,
    pub cancel: RectI,
    pub save: RectI,
    options_card: RectI,
    update_card: RectI,
    status_card: RectI,
}

impl SettingsLayout {
    pub fn rect(&self, control: SettingsControl) -> RectI {
        match control {
            SettingsControl::Autostart => self.autostart,
            SettingsControl::HideUi => self.hide_ui,
            SettingsControl::DisableNotifications => self.disable_notifications,
            SettingsControl::LoupeZoomDecrease => self.loupe_zoom_decrease,
            SettingsControl::LoupeZoomIncrease => self.loupe_zoom_increase,
            SettingsControl::Update => self.update,
            SettingsControl::AutoUpdate => self.auto_update,
            SettingsControl::Cancel => self.cancel,
            SettingsControl::Save => self.save,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<SettingsControl> {
        SettingsControl::TAB_ORDER
            .into_iter()
            .find(|control| self.rect(*control).contains_point(point))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SettingsWindowSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub header: HeaderSurface,
    pub autostart: bool,
    pub hide_ui: bool,
    pub disable_notifications: bool,
    /// Draft zoom shown in the stepper, e.g. `8×`.
    pub loupe_zoom_label: &'a str,
    pub loupe_zoom_decrease_enabled: bool,
    pub loupe_zoom_increase_enabled: bool,
    pub auto_update: bool,
    /// Version shown as the update row title, e.g. `当前版本 0.1.0`.
    pub update_title: &'a str,
    /// Label of the update action, e.g. `检查更新` or `下载并更新 v0.2.0`.
    pub update_label: &'a str,
    pub status: &'a str,
    pub status_tone: SettingsStatusTone,
    pub hovered: Option<SettingsControl>,
    pub pressed: Option<SettingsControl>,
    pub focused: Option<SettingsControl>,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainControl {
    Tab(MainTab),
    Window(WindowAction),
    Home(MainAction),
    Hotkey(HotkeyControl),
    Setting(SettingsControl),
}

const HEADER_CONTROL_COUNT: usize = 5;

const HOME_ORDER: [MainControl; 6] = [
    MainControl::Tab(MainTab::Home),
    MainControl::Tab(MainTab::Hotkey),
    MainControl::Tab(MainTab::Settings),
    MainControl::Window(WindowAction::HideToTray),
    MainControl::Window(WindowAction::Exit),
    MainControl::Home(MainAction::StartCapture),
];

const HOTKEY_ORDER: [MainControl; 12] = [
    MainControl::Tab(MainTab::Home),
    MainControl::Tab(MainTab::Hotkey),
    MainControl::Tab(MainTab::Settings),
    MainControl::Window(WindowAction::HideToTray),
    MainControl::Window(WindowAction::Exit),
    MainControl::Hotkey(HotkeyControl::Hotkey),
    MainControl::Hotkey(HotkeyControl::PinHotkey),
    MainControl::Hotkey(HotkeyControl::HistoryHotkey),
    MainControl::Hotkey(HotkeyControl::ToggleMainHotkey),
    MainControl::Hotkey(HotkeyControl::ClosePinsHotkey),
    MainControl::Hotkey(HotkeyControl::Cancel),
    MainControl::Hotkey(HotkeyControl::Save),
];

const SETTINGS_ORDER: [MainControl; 14] = [
    MainControl::Tab(MainTab::Home),
    MainControl::Tab(MainTab::Hotkey),
    MainControl::Tab(MainTab::Settings),
    MainControl::Window(WindowAction::HideToTray),
    MainControl::Window(WindowAction::Exit),
    MainControl::Setting(SettingsControl::Autostart),
    MainControl::Setting(SettingsControl::HideUi),
    MainControl::Setting(SettingsControl::DisableNotifications),
    MainControl::Setting(SettingsControl::LoupeZoomDecrease),
    MainControl::Setting(SettingsControl::LoupeZoomIncrease),
    MainControl::Setting(SettingsControl::Update),
    MainControl::Setting(SettingsControl::AutoUpdate),
    MainControl::Setting(SettingsControl::Cancel),
    MainControl::Setting(SettingsControl::Save),
];

impl MainControl {
    pub fn tab_order(active: MainTab) -> &'static [MainControl] {
        match active {
            MainTab::Home => &HOME_ORDER,
            MainTab::Hotkey => &HOTKEY_ORDER,
            MainTab::Settings => &SETTINGS_ORDER,
        }
    }

    pub fn first_for_tab(active: MainTab) -> MainControl {
        Self::tab_order(active)[HEADER_CONTROL_COUNT]
    }

    pub fn last_for_tab(active: MainTab) -> MainControl {
        let order = Self::tab_order(active);
        order[order.len() - 1]
    }

    pub fn next_in_tab(self, active: MainTab, backwards: bool) -> MainControl {
        let order = Self::tab_order(active);
        let Some(index) = order.iter().position(|control| *control == self) else {
            return if backwards {
                Self::last_for_tab(active)
            } else {
                Self::first_for_tab(active)
            };
        };
        let count = order.len();
        let next = if backwards {
            (index + count - 1) % count
        } else {
            (index + 1) % count
        };
        order[next]
    }
}

fn dip_px(value: i32, dpi: u32) -> i32 {
    let scaled = i64::from(value) * i64::from(dpi.max(1));
    ((scaled + 48) / 96) as i32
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

    let bar_width = dip_px(HEADER_BAR_WIDTH_DIP, dpi);
    let bar_height = dip_px(HEADER_BAR_HEIGHT_DIP, dpi);
    let bar_left = content_left.min((content_right - bar_width).max(content_left));
    let bar_top = dip_px(HEADER_BAR_TOP_DIP, dpi);
    let bar = RectI::new(
        bar_left,
        bar_top,
        (bar_left + bar_width).min(content_right),
        bar_top + bar_height,
    );
    let padding = dip_px(3, dpi);
    let inner_left = bar.left + padding;
    let inner_right = (bar.right - padding).max(inner_left);
    let inner_top = bar.top + padding;
    let inner_bottom = (bar.bottom - padding).max(inner_top);
    let inner_width = (inner_right - inner_left).max(0);
    let tab_width = inner_width / 3;
    let home = RectI::new(inner_left, inner_top, inner_left + tab_width, inner_bottom);
    let hotkey = RectI::new(home.right, inner_top, home.right + tab_width, inner_bottom);
    let settings = RectI::new(hotkey.right, inner_top, inner_right, inner_bottom);
    let tabs = TabBarLayout {
        bar,
        home,
        hotkey,
        settings,
    };

    let action_height = dip_px(ACTION_ICON_DIP, dpi);
    let action_top = bar_top + (bar_height - action_height).max(0) / 2;
    let hide_width = dip_px(ACTION_ICON_DIP, dpi);
    let exit_width = dip_px(ACTION_ICON_DIP, dpi);
    let action_gap = dip_px(ACTION_GAP_DIP, dpi);
    let actions_width = hide_width + action_gap + exit_width;
    let hide_left = (content_right - actions_width).max(content_left);
    let hide = RectI::new(
        hide_left,
        action_top,
        (hide_left + hide_width).min(content_right),
        action_top + action_height,
    );
    let exit_left = (hide.right + action_gap).min(content_right);
    let exit = RectI::new(
        exit_left,
        action_top,
        (exit_left + exit_width).min(content_right),
        action_top + action_height,
    );
    // Below the tab strip's clearance the action group would sit on top of
    // the tabs; it collapses to empty rects instead (render skips them and
    // hit-testing misses), and the tray menu keeps both functions (spec 7.1).
    let clearance = bar.right + dip_px(12, dpi);
    let actions = if hide.left < clearance {
        let empty = RectI::new(hide_left, action_top, hide_left, action_top + action_height);
        HeaderActionsLayout {
            hide: empty,
            exit: RectI::new(exit_left, action_top, exit_left, action_top + action_height),
        }
    } else {
        HeaderActionsLayout { hide, exit }
    };
    HeaderRects { tabs, actions }
}

pub fn tab_bar_layout(width: u32, dpi: u32) -> TabBarLayout {
    header_rects(width, dpi).tabs
}

pub fn header_actions_layout(width: u32, dpi: u32) -> HeaderActionsLayout {
    header_rects(width, dpi).actions
}

pub fn main_layout(width: u32, _height: u32, dpi: u32) -> MainLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let hero_top = dip_px(CARD_TOP_DIP, dpi);
    let hero = RectI::new(left, hero_top, right, hero_top + dip_px(48, dpi));
    let title_left = hero.left + dip_px(CARD_PADDING_DIP, dpi);
    let start_width = dip_px(112, dpi);
    let start_height = dip_px(30, dpi);
    let start_right = (hero.right - dip_px(CARD_CONTROL_INSET_DIP, dpi)).max(title_left);
    let start_left = (start_right - start_width).max(title_left);
    let hero_title = RectI::new(
        title_left,
        hero.top,
        (start_left - dip_px(CARD_LABEL_GAP_DIP, dpi)).max(title_left),
        hero.bottom,
    );
    let start_top = hero.top + (hero.height() - start_height).max(0) / 2;
    let start = RectI::new(
        start_left,
        start_top,
        start_left + start_width,
        start_top + start_height,
    );

    let status_top = hero.bottom + dip_px(CARD_GAP_DIP, dpi);
    let status = RectI::new(left, status_top, right, status_top + dip_px(22, dpi));

    MainLayout {
        start,
        hero_title,
        hero,
        status,
    }
}

fn footer_rects(right: i32, footer_top: i32, dpi: u32) -> (RectI, RectI) {
    let button_height = dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi);
    let save_width = dip_px(FOOTER_SAVE_WIDTH_DIP, dpi);
    let cancel_width = dip_px(FOOTER_CANCEL_WIDTH_DIP, dpi);
    let button_gap = dip_px(FOOTER_BUTTON_GAP_DIP, dpi);
    let save = RectI::new(
        right - save_width,
        footer_top,
        right,
        footer_top + button_height,
    );
    let cancel = RectI::new(
        save.left - button_gap - cancel_width,
        footer_top,
        save.left - button_gap,
        footer_top + button_height,
    );
    (cancel, save)
}

fn footer_top(height: u32, dpi: u32) -> i32 {
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    (height_i - dip_px(FOOTER_BOTTOM_DIP, dpi) - dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi)).max(0)
}

pub fn hotkey_layout(width: u32, height: u32, dpi: u32, status_visible: bool) -> HotkeyLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let card_top = dip_px(CARD_TOP_DIP, dpi);
    let row_height = dip_px(36, dpi);
    let row_padding = dip_px(3, dpi);
    let row_gap = dip_px(2, dpi);
    let row_count = 5;
    let card_height = row_padding * 2 + row_height * row_count + row_gap * (row_count - 1);
    let hotkey_card = RectI::new(left, card_top, right, card_top + card_height);
    let key_width = dip_px(168, dpi);
    let key_right = (hotkey_card.right - dip_px(CARD_CONTROL_INSET_DIP, dpi)).max(left);
    let key_left = (key_right - key_width).max(left);
    let title_left = hotkey_card.left + dip_px(CARD_PADDING_DIP, dpi);
    let title_right = (key_left - dip_px(CARD_LABEL_GAP_DIP, dpi)).max(title_left);
    let mut keys = [RectI::new(key_left, 0, key_left, 0); 5];
    let mut titles = [RectI::new(title_left, 0, title_left, 0); 5];
    for (index, (key, title)) in keys.iter_mut().zip(titles.iter_mut()).enumerate() {
        let top = hotkey_card.top + row_padding + index as i32 * (row_height + row_gap);
        *key = RectI::new(key_left, top, key_left + key_width, top + row_height);
        *title = RectI::new(title_left, top, title_right, top + row_height);
    }
    let [
        hotkey,
        pin_hotkey,
        history_hotkey,
        toggle_main_hotkey,
        close_pins_hotkey,
    ] = keys;
    let [
        hotkey_title,
        pin_hotkey_title,
        history_hotkey_title,
        toggle_main_hotkey_title,
        close_pins_hotkey_title,
    ] = titles;
    let footer_top = footer_top(height, dpi);
    let status_top = hotkey_card.bottom + dip_px(CARD_GAP_DIP, dpi);
    let status_card = if status_visible {
        RectI::new(
            left,
            status_top,
            right,
            status_top + dip_px(STATUS_HEIGHT_DIP, dpi),
        )
    } else {
        RectI::new(left, status_top, left, status_top)
    };
    let shortcuts_top = if status_visible {
        status_card.bottom + dip_px(CARD_GAP_DIP, dpi)
    } else {
        status_top
    };
    let shortcuts_bottom = (footer_top - dip_px(CARD_GAP_DIP, dpi)).max(shortcuts_top);
    let shortcuts_card = RectI::new(left, shortcuts_top, right, shortcuts_bottom);
    let shortcuts_padding = dip_px(SHORTCUT_CARD_SIDE_PADDING_DIP, dpi);
    let shortcuts_left = shortcuts_card.left + shortcuts_padding;
    let shortcuts_right = (shortcuts_card.right - shortcuts_padding).max(shortcuts_left);
    let shortcuts_viewport_top = (shortcuts_card.top
        + dip_px(
            SHORTCUT_CARD_PADDING_DIP + SHORTCUT_CARD_TITLE_DIP + SHORTCUT_CARD_TITLE_GAP_DIP,
            dpi,
        ))
    .min(shortcuts_card.bottom);
    let shortcuts_viewport_bottom = (shortcuts_card.bottom
        - dip_px(SHORTCUT_CARD_PADDING_DIP, dpi))
    .max(shortcuts_viewport_top);
    let shortcuts_viewport = RectI::new(
        shortcuts_left,
        shortcuts_viewport_top,
        shortcuts_right,
        shortcuts_viewport_bottom,
    );
    let shortcut_row_height = dip_px(SHORTCUT_ROW_HEIGHT_DIP, dpi).max(1);
    let (cancel, save) = footer_rects(right, footer_top, dpi);
    HotkeyLayout {
        hotkey,
        hotkey_title,
        pin_hotkey,
        pin_hotkey_title,
        history_hotkey,
        history_hotkey_title,
        toggle_main_hotkey,
        toggle_main_hotkey_title,
        close_pins_hotkey,
        close_pins_hotkey_title,
        cancel,
        save,
        hotkey_card,
        status_card,
        shortcuts_card,
        shortcuts_viewport,
        shortcut_row_height,
    }
}

pub fn settings_layout(width: u32, height: u32, dpi: u32) -> SettingsLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let card_top = dip_px(CARD_TOP_DIP, dpi);
    let options_card = RectI::new(left, card_top, right, card_top + dip_px(136, dpi));
    let row_left = options_card.left + dip_px(6, dpi);
    let row_right = options_card.right - dip_px(6, dpi);
    let row_height = dip_px(32, dpi);
    let autostart_top = options_card.top + dip_px(4, dpi);
    let autostart = RectI::new(
        row_left,
        autostart_top,
        row_right,
        autostart_top + row_height,
    );
    let hide_ui_top = autostart.bottom;
    let hide_ui = RectI::new(row_left, hide_ui_top, row_right, hide_ui_top + row_height);
    let disable_notifications_top = hide_ui.bottom;
    let disable_notifications = RectI::new(
        row_left,
        disable_notifications_top,
        row_right,
        disable_notifications_top + row_height,
    );
    let loupe_zoom_top = disable_notifications.bottom;
    let loupe_zoom = RectI::new(
        row_left,
        loupe_zoom_top,
        row_right,
        loupe_zoom_top + row_height,
    );
    let step_height = dip_px(26, dpi);
    let step_top = loupe_zoom.top + (row_height - step_height).max(0) / 2;
    let step_width = dip_px(28, dpi);
    let step_value_width = dip_px(40, dpi);
    let step_gap = dip_px(3, dpi);
    let step_right = row_right - dip_px(6, dpi);
    let loupe_zoom_increase = RectI::new(
        step_right - step_width,
        step_top,
        step_right,
        step_top + step_height,
    );
    let step_value_left = loupe_zoom_increase.left - step_gap - step_value_width;
    let loupe_zoom_value = RectI::new(
        step_value_left,
        step_top,
        step_value_left + step_value_width,
        step_top + step_height,
    );
    let loupe_zoom_decrease = RectI::new(
        step_value_left - step_gap - step_width,
        step_top,
        step_value_left - step_gap,
        step_top + step_height,
    );

    let update_card_top = options_card.bottom + dip_px(CARD_GAP_DIP, dpi);
    let update_card = RectI::new(
        left,
        update_card_top,
        right,
        update_card_top + dip_px(72, dpi),
    );
    let update_top = update_card.top + dip_px(4, dpi);
    let update = RectI::new(row_left, update_top, row_right, update_top + row_height);
    let auto_update_top = update.bottom;
    let auto_update = RectI::new(
        row_left,
        auto_update_top,
        row_right,
        auto_update_top + row_height,
    );

    let status_top = update_card.bottom + dip_px(CARD_GAP_DIP, dpi);
    let status_card = RectI::new(
        left,
        status_top,
        right,
        status_top + dip_px(STATUS_HEIGHT_DIP, dpi),
    );
    // The footer stays bottom-anchored but never rides over the status card
    // in short windows, and never loses its edge margin: in windows tall
    // enough for the page both constraints hold at once.
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    let footer_top = footer_top(height, dpi)
        .max(status_card.bottom + dip_px(CARD_GAP_DIP, dpi))
        .min(
            (height_i - dip_px(FOOTER_BOTTOM_DIP, dpi) - dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi))
                .max(0),
        );
    let (cancel, save) = footer_rects(right, footer_top, dpi);

    SettingsLayout {
        autostart,
        hide_ui,
        disable_notifications,
        loupe_zoom,
        loupe_zoom_decrease,
        loupe_zoom_increase,
        loupe_zoom_value,
        update,
        auto_update,
        cancel,
        save,
        options_card,
        update_card,
        status_card,
    }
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

fn warning_status(text: &str) -> bool {
    ["失败", "无法", "不可用", "无效", "错误", "已回滚"]
        .iter()
        .any(|keyword| text.contains(keyword))
}

pub fn status_tone_for_text(text: &str) -> SettingsStatusTone {
    if warning_status(text) {
        SettingsStatusTone::Warning
    } else {
        SettingsStatusTone::Info
    }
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

struct OwnedFont(HFONT);

impl Drop for OwnedFont {
    fn drop(&mut self) {
        // SAFETY: The font is owned here and is not selected into a DC.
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
        // SAFETY: Restores the object selected before this guard.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
        }
    }
}

struct Fonts {
    heading: OwnedFont,
    label: OwnedFont,

    status: OwnedFont,
    caption: OwnedFont,
    row_value: OwnedFont,
    shortcut: OwnedFont,
}

impl Fonts {
    fn new(unit: f32) -> Result<Self, WinError> {
        Ok(Self {
            heading: create_font(16.0, FW_SEMIBOLD, unit)?,
            label: create_font(13.5, FW_SEMIBOLD, unit)?,

            status: create_font(12.0, FW_NORMAL, unit)?,
            caption: create_font(10.5, FW_SEMIBOLD, unit)?,
            row_value: create_font(16.0, FW_SEMIBOLD, unit)?,
            shortcut: create_font(11.0, FW_NORMAL, unit)?,
        })
    }
}

fn create_font(
    size_dip: f32,
    weight: windows::Win32::Graphics::Gdi::FONT_WEIGHT,
    unit: f32,
) -> Result<OwnedFont, WinError> {
    let height = (size_dip * unit).round().max(8.0) as i32;
    let face = wide_string("Microsoft YaHei UI");
    // SAFETY: The face name is NUL-terminated and outlives the call.
    let font = unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight.0 as i32,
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
    if is_invalid_gdi_handle(HGDIOBJ(font.0)) {
        return Err(WinError::last_os_error("CreateFontW(app ui)"));
    }
    Ok(OwnedFont(font))
}

struct DibCanvas {
    selection: Option<SelectedBitmapGuard>,
    _dib: OwnedBitmap,
    _screen: ScreenDc,
    memory: MemoryDc,
    bits: *mut u8,
    scale: i32,
    ss_width: i32,
    ss_height: i32,
}

impl DibCanvas {
    fn new(width: i32, height: i32) -> Result<Self, WinError> {
        let scale = render_scale();
        let ss_width = width
            .checked_mul(scale)
            .ok_or_else(|| WinError::invalid("app ui supersampled width"))?;
        let ss_height = height
            .checked_mul(scale)
            .ok_or_else(|| WinError::invalid("app ui supersampled height"))?;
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
        // SAFETY: `info` is valid and the DIB stays selected into the memory
        // DC for the lifetime of this canvas.
        let raw = unsafe {
            CreateDIBSection(Some(screen.hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        }
        .context("CreateDIBSection(app ui)")?;
        if bits.is_null() {
            return Err(WinError::invalid("app ui DIB bits"));
        }
        let dib = OwnedBitmap::from_raw(raw);
        let selection = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;
        let mut canvas = Self {
            selection: Some(selection),
            _dib: dib,
            _screen: screen,
            memory,
            bits: bits.cast::<u8>(),
            scale,
            ss_width,
            ss_height,
        };
        canvas.fill_background();
        Ok(canvas)
    }

    fn fill_background(&mut self) {
        self.fill_solid_color(col!(bg));
    }

    fn fill_solid_color(&mut self, color: COLORREF) {
        let byte_count = (self.ss_width as usize)
            .saturating_mul(self.ss_height as usize)
            .saturating_mul(4);
        // SAFETY: The DIB owns exactly ss_width * ss_height * 4 writable bytes
        // and no GDI drawing has started yet.
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits, byte_count) };
        let pixel = [
            (color.0 & 0xFF) as u8,
            ((color.0 >> 8) & 0xFF) as u8,
            ((color.0 >> 16) & 0xFF) as u8,
            255,
        ];
        for chunk in pixels.chunks_exact_mut(4) {
            chunk.copy_from_slice(&pixel);
        }
    }

    fn downsample(&self, width: u32, height: u32) -> Vec<u8> {
        let ss = self.scale as usize;
        let total = (ss * ss) as u32;
        let mut output = Vec::with_capacity(width as usize * height as usize * 4);
        let pixels = self.pixels();
        for y in 0..height as usize {
            for x in 0..width as usize {
                let mut sum_b = 0u32;
                let mut sum_g = 0u32;
                let mut sum_r = 0u32;
                for sy in 0..ss {
                    let row = (y * ss + sy) * self.ss_width as usize;
                    for sx in 0..ss {
                        let index = (row + x * ss + sx) * 4;
                        sum_b += u32::from(pixels[index]);
                        sum_g += u32::from(pixels[index + 1]);
                        sum_r += u32::from(pixels[index + 2]);
                    }
                }
                output.push(((sum_b + total / 2) / total) as u8);
                output.push(((sum_g + total / 2) / total) as u8);
                output.push(((sum_r + total / 2) / total) as u8);
                output.push(255);
            }
        }
        output
    }

    fn downsample_overlay(
        &self,
        white: &DibCanvas,
        width: u32,
        height: u32,
        backdrop_alpha: u8,
        backdrop: Option<&Bitmap>,
    ) -> Vec<u8> {
        let ss = self.scale as usize;
        let total = (ss * ss) as u32;
        let backdrop_alpha = u32::from(backdrop_alpha);
        let backdrop_bitmap = backdrop.filter(|bitmap| !bitmap.is_empty());
        let mut output = Vec::with_capacity(width as usize * height as usize * 4);
        let dark = self.pixels();
        let light = white.pixels();
        for y in 0..height as usize {
            for x in 0..width as usize {
                let mut sum_b = 0u32;
                let mut sum_g = 0u32;
                let mut sum_r = 0u32;
                let mut sum_coverage = 0u32;
                let mut sum_alpha = 0u32;
                for sy in 0..ss {
                    let row = (y * ss + sy) * self.ss_width as usize;
                    for sx in 0..ss {
                        let index = (row + x * ss + sx) * 4;
                        let b = u32::from(dark[index]);
                        let g = u32::from(dark[index + 1]);
                        let r = u32::from(dark[index + 2]);
                        let diff_b = u32::from(light[index].saturating_sub(dark[index]));
                        let diff_g = u32::from(light[index + 1].saturating_sub(dark[index + 1]));
                        let diff_r = u32::from(light[index + 2].saturating_sub(dark[index + 2]));
                        let diff = (diff_b + diff_g + diff_r + 1) / 3;
                        let coverage = 255 - diff.min(255);
                        let alpha = coverage + ((255 - coverage) * backdrop_alpha + 127) / 255;
                        sum_b += b;
                        sum_g += g;
                        sum_r += r;
                        sum_coverage += coverage;
                        sum_alpha += alpha;
                    }
                }
                let blue = (sum_b + total / 2) / total;
                let green = (sum_g + total / 2) / total;
                let red = (sum_r + total / 2) / total;
                if let Some(backdrop) = backdrop_bitmap {
                    let coverage = (sum_coverage + total / 2) / total;
                    let remaining = 255 - coverage;
                    let [backdrop_b, backdrop_g, backdrop_r] =
                        sample_backdrop_rgb(backdrop, x as u32, y as u32, width, height);
                    let dim = (255 - backdrop_alpha) as f32 / 255.0;
                    let background_weight = dim * remaining as f32 / 255.0;
                    output.extend_from_slice(&[
                        quantize_rgb(blue as f32 + backdrop_b * background_weight),
                        quantize_rgb(green as f32 + backdrop_g * background_weight),
                        quantize_rgb(red as f32 + backdrop_r * background_weight),
                        255,
                    ]);
                } else {
                    let alpha = ((sum_alpha + total / 2) / total) as u8;
                    output.extend_from_slice(&[
                        (blue as u8).min(alpha),
                        (green as u8).min(alpha),
                        (red as u8).min(alpha),
                        alpha,
                    ]);
                }
            }
        }
        output
    }

    fn pixels(&self) -> &[u8] {
        let byte_count = (self.ss_width as usize)
            .saturating_mul(self.ss_height as usize)
            .saturating_mul(4);
        // SAFETY: The DIB remains alive and selected for `&self`; the slice
        // covers exactly its pixel buffer.
        unsafe { std::slice::from_raw_parts(self.bits, byte_count) }
    }

    fn release_selection(&mut self) {
        self.selection.take();
    }
}

fn render_scale() -> i32 {
    ACTIVE_RENDER_SCALE.with(Cell::get)
}

struct RenderScaleGuard {
    previous: i32,
}

impl RenderScaleGuard {
    fn enter(scale: i32) -> Self {
        let previous = ACTIVE_RENDER_SCALE.with(|active| active.replace(scale.max(1)));
        Self { previous }
    }
}

impl Drop for RenderScaleGuard {
    fn drop(&mut self) {
        ACTIVE_RENDER_SCALE.with(|active| active.set(self.previous));
    }
}

fn ss(value: i32) -> i32 {
    value.saturating_mul(render_scale())
}

fn is_invalid_gdi_handle(handle: HGDIOBJ) -> bool {
    handle.0.is_null() || handle.0 == (-1isize as *mut c_void)
}

fn create_brush(color: COLORREF) -> Result<HBRUSH, WinError> {
    // SAFETY: CreateSolidBrush has no preconditions beyond process state.
    let brush = unsafe { CreateSolidBrush(color) };
    if is_invalid_gdi_handle(HGDIOBJ(brush.0)) {
        return Err(WinError::last_os_error("CreateSolidBrush(app ui)"));
    }
    Ok(brush)
}

fn create_pen(color: COLORREF, width_px: i32) -> Result<OwnedPen, WinError> {
    let log_brush = LOGBRUSH {
        lbStyle: BS_SOLID,
        lbColor: color,
        lbHatch: 0,
    };
    let style = PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_ROUND;
    // SAFETY: The log brush is valid for the lifetime of the call.
    let pen = unsafe { ExtCreatePen(style, width_px.max(1) as u32, &log_brush, None) };
    if is_invalid_gdi_handle(HGDIOBJ(pen.0)) {
        return Err(WinError::last_os_error("ExtCreatePen(app ui)"));
    }
    Ok(OwnedPen(pen))
}

fn get_stock_object(flag: windows::Win32::Graphics::Gdi::GET_STOCK_OBJECT_FLAGS) -> HGDIOBJ {
    // SAFETY: Stock objects are process-wide and never deleted by the caller.
    unsafe { GetStockObject(flag) }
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
    let brush = OwnedBrush(create_brush(color)?);
    let _brush_guard = SelectedObject::select(dc, brush.0.into(), "SelectObject(fill brush)")?;
    let null_pen = get_stock_object(NULL_PEN);
    let _pen_guard = SelectedObject::select(dc, null_pen, "SelectObject(NULL_PEN)")?;
    let radius = radius
        .min((right - left) as f32 * 0.5)
        .min((bottom - top) as f32 * 0.5)
        .round()
        .max(0.0) as i32;
    // SAFETY: The DC, brush and pen are live.
    unsafe {
        let _ = RoundRect(dc, left, top, right, bottom, radius * 2, radius * 2);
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
    let pen = create_pen(color, width_px)?;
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

fn fill_rect_ss(
    dc: HDC,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: COLORREF,
) -> Result<(), WinError> {
    if right <= left || bottom <= top {
        return Ok(());
    }
    let brush = OwnedBrush(create_brush(color)?);
    let rect = RECT {
        left,
        top,
        right,
        bottom,
    };
    // SAFETY: The rect and brush are live.
    unsafe {
        let _ = FillRect(dc, &rect, brush.0);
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

fn single_left_vcenter() -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0)
}

fn single_left_vcenter_ellipsis() -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0)
}

fn single_right_vcenter_ellipsis() -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(
        DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
    )
}

fn single_center_vcenter() -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0)
}

fn wrap_left_top() -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0)
}

#[allow(clippy::too_many_arguments)]
fn draw_text_ss(
    dc: HDC,
    text: &str,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    font: &OwnedFont,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) -> Result<(), WinError> {
    if text.is_empty() || right <= left || bottom <= top {
        return Ok(());
    }
    let mut buffer: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left,
        top,
        right,
        bottom,
    };
    let _font_guard = SelectedObject::select(dc, font.0.into(), "SelectObject(app ui font)")?;
    // SAFETY: The DC, font, buffer and rect are live for the call.
    unsafe {
        let _ = SetTextColor(dc, color);
        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = DrawTextW(dc, &mut buffer, &mut rect, format);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_text_px(
    dc: HDC,
    text: &str,
    rect: RectI,
    font: &OwnedFont,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) -> Result<(), WinError> {
    draw_text_ss(
        dc,
        text,
        ss(rect.left),
        ss(rect.top),
        ss(rect.right),
        ss(rect.bottom),
        font,
        color,
        format,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_card(
    dc: HDC,
    rect: RectI,
    radius_dip: f32,
    unit: f32,
    fill: COLORREF,
    border: COLORREF,
) -> Result<(), WinError> {
    if rect.is_empty() || rect.width() <= 0 || rect.height() <= 0 {
        return Ok(());
    }
    let left = ss(rect.left);
    let top = ss(rect.top);
    let right = ss(rect.right);
    let bottom = ss(rect.bottom);
    let radius = radius_dip * unit;
    fill_round_rect_ss(dc, left, top, right, bottom, radius, fill)?;
    stroke_round_rect_ss(
        dc,
        left,
        top,
        right,
        bottom,
        radius,
        border,
        (1.0 * unit).round().max(1.0) as i32,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_focus_ring_ss(
    dc: HDC,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: f32,
    unit: f32,
) -> Result<(), WinError> {
    let pad = (2.0 * unit).round().max(1.0) as i32;
    let width = (1.5 * unit).round().max(1.0) as i32;
    stroke_round_rect_ss(
        dc,
        left - pad,
        top - pad,
        right + pad,
        bottom + pad,
        radius + pad as f32,
        col!(focus_ring),
        width,
    )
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

    fn polyline(&self, points: &[(f32, f32)], width_scale: f32) -> Result<(), WinError> {
        if points.len() < 2 {
            return Ok(());
        }
        let mapped = self.map_points(points);
        let width = ((self.stroke_px as f32) * width_scale).round().max(1.0) as i32;
        let pen = create_pen(self.color, width)?;
        let _guard = SelectedObject::select(self.dc, pen.0.into(), "SelectObject(icon pen)")?;
        // SAFETY: The DC and mapped points are live.
        unsafe {
            let _ = Polyline(self.dc, &mapped);
        }
        Ok(())
    }
}

fn make_icon(
    dc: HDC,
    cx: f32,
    cy: f32,
    size_ss: f32,
    unit: f32,
    color: COLORREF,
    stroke_dip: f32,
) -> IconPainter {
    IconPainter {
        dc,
        cx,
        cy,
        scale: size_ss / 24.0,
        color,
        stroke_px: (stroke_dip * unit).round().max(1.0) as i32,
    }
}

fn draw_check_glyph(dc: HDC, cx: f32, cy: f32, size_ss: f32, unit: f32) -> Result<(), WinError> {
    let painter = make_icon(dc, cx, cy, size_ss, unit, col!(white), 2.0);
    painter.polyline(&[(6.0, 12.5), (10.2, 16.8), (18.2, 7.8)], 1.0)
}

#[allow(clippy::too_many_arguments)]
fn draw_primary_button(
    dc: HDC,
    rect: RectI,
    unit: f32,
    label: &str,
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
    let background = if pressed {
        col!(accent_pressed)
    } else if hovered {
        col!(accent_hover)
    } else {
        col!(accent)
    };
    fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
    draw_text_ss(
        dc,
        label,
        left,
        top,
        right,
        bottom,
        font,
        col!(white),
        single_center_vcenter(),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_secondary_button(
    dc: HDC,
    rect: RectI,
    unit: f32,
    label: &str,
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
    let background = if pressed {
        col!(button_pressed_bg)
    } else if hovered {
        col!(button_hover_bg)
    } else {
        col!(button_bg)
    };
    let border = if hovered || pressed {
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
    let text_color = if hovered || pressed {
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
fn draw_loupe_zoom_row(
    dc: HDC,
    layout: &SettingsLayout,
    unit: f32,
    label: &str,
    value: &str,
    decrease_enabled: bool,
    increase_enabled: bool,
    hovered: Option<SettingsControl>,
    pressed: Option<SettingsControl>,
    focused: Option<SettingsControl>,
    fonts: &Fonts,
) -> Result<(), WinError> {
    let row = layout.loupe_zoom;
    if row.is_empty() {
        return Ok(());
    }
    let label_left = ss(row.left) + (34.0 * unit).round() as i32;
    let label_right = ss(layout.loupe_zoom_decrease.left) - (8.0 * unit).round() as i32;
    draw_text_ss(
        dc,
        label,
        label_left,
        ss(row.top),
        label_right.max(label_left),
        ss(row.bottom),
        &fonts.label,
        col!(text_primary),
        single_left_vcenter_ellipsis(),
    )?;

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
        (Some(col!(tab_pressed_bg)), col!(text_primary))
    } else if hovered {
        (Some(col!(tab_hover_bg)), col!(text_primary))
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

#[allow(clippy::too_many_arguments)]
fn draw_option_row(
    dc: HDC,
    row: RectI,
    unit: f32,
    title: &str,
    checked: bool,
    hovered: bool,
    pressed: bool,
    focused: bool,
    fonts: &Fonts,
) -> Result<(), WinError> {
    if row.is_empty() {
        return Ok(());
    }
    let left = ss(row.left);
    let top = ss(row.top);
    let right = ss(row.right);
    let bottom = ss(row.bottom);
    let radius = 8.0 * unit;
    if pressed || hovered {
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
    if focused {
        draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
    }
    let dpi_scale = unit;
    let checkbox_size = (18.0 * dpi_scale).round() as i32;
    let checkbox_left = left + (8.0 * unit).round() as i32;
    let checkbox_top = top + ((bottom - top) - checkbox_size) / 2;
    // Draw the checkbox using exact supersampled coordinates to avoid rounding.
    let cb_left = checkbox_left;
    let cb_top = checkbox_top;
    let cb_right = cb_left + checkbox_size;
    let cb_bottom = cb_top + checkbox_size;
    let cb_radius = 6.0 * unit;
    let cb_border = (1.5 * unit).round().max(1.0) as i32;
    if checked {
        fill_round_rect_ss(
            dc,
            cb_left,
            cb_top,
            cb_right,
            cb_bottom,
            cb_radius,
            col!(accent),
        )?;
        stroke_round_rect_ss(
            dc,
            cb_left,
            cb_top,
            cb_right,
            cb_bottom,
            cb_radius,
            col!(accent),
            cb_border,
        )?;
        draw_check_glyph(
            dc,
            (cb_left + cb_right) as f32 * 0.5,
            (cb_top + cb_bottom) as f32 * 0.5,
            checkbox_size as f32,
            unit,
        )?;
    } else {
        fill_round_rect_ss(
            dc,
            cb_left,
            cb_top,
            cb_right,
            cb_bottom,
            cb_radius,
            col!(white),
        )?;
        let border = if hovered {
            col!(checkbox_hover_border)
        } else {
            col!(checkbox_border)
        };
        stroke_round_rect_ss(
            dc, cb_left, cb_top, cb_right, cb_bottom, cb_radius, border, cb_border,
        )?;
    }

    let text_left = cb_right + (8.0 * unit).round() as i32;
    draw_text_ss(
        dc,
        title,
        text_left,
        top,
        right - (8.0 * unit).round() as i32,
        bottom,
        &fonts.label,
        col!(text_primary),
        single_left_vcenter_ellipsis(),
    )
}

/// Row whose right side carries an accent-colored action label (e.g. 检查更新
/// / 下载并更新 vX.Y.Z) instead of a checkbox (interaction spec 3.8).
#[allow(clippy::too_many_arguments)]
fn draw_action_row(
    dc: HDC,
    row: RectI,
    unit: f32,
    title: &str,
    action: &str,
    hovered: bool,
    pressed: bool,
    focused: bool,
    fonts: &Fonts,
) -> Result<(), WinError> {
    if row.is_empty() {
        return Ok(());
    }
    let left = ss(row.left);
    let top = ss(row.top);
    let right = ss(row.right);
    let bottom = ss(row.bottom);
    let radius = 8.0 * unit;
    if pressed || hovered {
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
    if focused {
        draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
    }
    let text_left = left + (10.0 * unit).round() as i32;
    let text_right = right - (10.0 * unit).round() as i32;
    let mid = text_left + (text_right - text_left) / 2;
    draw_text_ss(
        dc,
        title,
        text_left,
        top,
        mid,
        bottom,
        &fonts.label,
        col!(text_primary),
        single_left_vcenter_ellipsis(),
    )?;
    draw_text_ss(
        dc,
        action,
        mid,
        top,
        text_right,
        bottom,
        &fonts.label,
        col!(accent),
        single_right_vcenter_ellipsis(),
    )?;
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
    for tab in MainTab::ALL {
        let rect = tabs.rect(tab);
        let left = ss(rect.left);
        let top = ss(rect.top);
        let right = ss(rect.right);
        let bottom = ss(rect.bottom);
        let radius = 8.0 * unit;
        let active = tab == header.active_tab;
        let hovered = header.hovered_tab == Some(tab);
        let pressed = header.pressed_tab == Some(tab) && hovered;
        if header.focused_tab == Some(tab) {
            draw_focus_ring_ss(dc, left, top, right, bottom, radius, unit)?;
        }
        // Active state is a filled pill (Toolbox style); hover/press tint it
        // one step darker on both active and inactive tabs.
        if active || hovered || pressed {
            fill_round_rect_ss(
                dc,
                left,
                top,
                right,
                bottom,
                radius,
                if pressed {
                    col!(tab_pressed_bg)
                } else {
                    col!(tab_hover_bg)
                },
            )?;
        }
        let foreground = if active {
            col!(accent_text)
        } else {
            col!(text_secondary)
        };
        draw_text_ss(
            dc,
            tab.label(),
            left,
            top,
            right,
            bottom,
            &fonts.label,
            foreground,
            single_center_vcenter(),
        )?;
    }
    Ok(())
}

fn draw_window_header(
    dc: HDC,
    width: u32,
    dpi: u32,
    unit: f32,
    fonts: &Fonts,
    header: &HeaderSurface,
) -> Result<(), WinError> {
    // Header background strip: a full-width band in the card color with a
    // hairline divider, so the tab row reads as its own surface (spec 2.0).
    let tabs = tab_bar_layout(width, dpi);
    let strip_bottom = tabs.bar.bottom + dip_px(CARD_GAP_DIP, dpi);
    fill_rect_ss(dc, 0, 0, ss(width as i32), ss(strip_bottom), col!(card_bg))?;
    let hairline = (1.0 * unit).round().max(1.0) as i32;
    fill_rect_ss(
        dc,
        0,
        ss(strip_bottom) - hairline,
        ss(width as i32),
        ss(strip_bottom),
        col!(divider),
    )?;
    draw_tab_bar(dc, width, dpi, unit, fonts, header)?;
    draw_header_actions(dc, width, dpi, unit, header)
}

fn draw_status_card(
    dc: HDC,
    rect: RectI,
    unit: f32,
    fonts: &Fonts,
    status: &str,
    tone: SettingsStatusTone,
) -> Result<(), WinError> {
    if status.is_empty() {
        return Ok(());
    }
    let warning = tone == SettingsStatusTone::Warning;
    let status_left = ss(rect.left);
    let status_top = ss(rect.top);
    let status_right = ss(rect.right);
    let status_bottom = ss(rect.bottom);
    let dot_radius = 3.0 * unit;
    let dot_cx = status_left as f32 + dot_radius + (2.0 * unit);
    let dot_cy = status_top as f32 + (10.0 * unit);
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
    let status_text_left = status_left + (14.0 * unit).round() as i32;
    let status_text_right = status_right - (4.0 * unit).round() as i32;
    let status_text_top = status_top + (2.0 * unit).round() as i32;
    let status_text_bottom = status_bottom - (2.0 * unit).round() as i32;
    draw_text_ss(
        dc,
        status,
        status_text_left,
        status_text_top,
        status_text_right,
        status_text_bottom,
        &fonts.status,
        if warning {
            col!(warning_text)
        } else {
            col!(text_secondary)
        },
        wrap_left_top(),
    )
}

fn draw_shortcut_reference_card(
    dc: HDC,
    layout: &HotkeyLayout,
    unit: f32,
    dpi: u32,
    fonts: &Fonts,
    scroll: usize,
) -> Result<(), WinError> {
    draw_card(
        dc,
        layout.shortcuts_card,
        12.0,
        unit,
        col!(card_bg),
        col!(card_border),
    )?;
    if layout.shortcuts_card.is_empty() {
        return Ok(());
    }
    let padding = dip_px(SHORTCUT_CARD_SIDE_PADDING_DIP, dpi);
    let content_left = layout.shortcuts_card.left + padding;
    let content_right = (layout.shortcuts_card.right - padding).max(content_left);
    let title_top = layout.shortcuts_card.top + dip_px(SHORTCUT_CARD_PADDING_DIP, dpi);
    let title_bottom =
        (title_top + dip_px(SHORTCUT_CARD_TITLE_DIP, dpi)).min(layout.shortcuts_card.bottom);
    draw_text_px(
        dc,
        "快捷键一览",
        RectI::new(content_left, title_top, content_right, title_bottom),
        &fonts.label,
        col!(text_primary),
        single_left_vcenter_ellipsis(),
    )?;
    let viewport = layout.shortcuts_viewport;
    if viewport.is_empty() {
        return Ok(());
    }
    let visible_rows = layout.shortcut_visible_rows();
    if visible_rows == 0 {
        return Ok(());
    }
    let max_scroll = layout.shortcut_max_scroll();
    let scroll = scroll.min(max_scroll);
    let scrollbar_width = dip_px(3, dpi);
    let scrollbar_gap = dip_px(4, dpi);
    let show_scrollbar = max_scroll > 0;
    let row_content_right = if show_scrollbar {
        (viewport.right - scrollbar_width - scrollbar_gap).max(viewport.left)
    } else {
        viewport.right
    };
    if show_scrollbar {
        draw_text_px(
            dc,
            "滚轮浏览",
            RectI::new(content_left, title_top, row_content_right, title_bottom),
            &fonts.caption,
            col!(text_secondary),
            single_right_vcenter_ellipsis(),
        )?;
    }
    let content_width = row_content_right.saturating_sub(viewport.left);
    let action_width = content_width * 44 / 100;
    let action_right = viewport.left + action_width;
    let keys_left = (action_right + dip_px(6, dpi)).min(row_content_right);
    let total_rows = shortcuts::fixed_shortcut_row_count();
    let start = scroll.min(total_rows);
    let end = (start + visible_rows).min(total_rows);
    let row_height = layout.shortcut_row_height;
    let mut row_index = 0usize;
    for group in shortcuts::FIXED_SHORTCUT_GROUPS {
        let header_index = row_index;
        if header_index >= start && header_index < end {
            let top = viewport.top + (header_index - start) as i32 * row_height;
            draw_text_px(
                dc,
                group.title,
                RectI::new(viewport.left, top, row_content_right, top + row_height),
                &fonts.caption,
                col!(accent_text),
                single_left_vcenter_ellipsis(),
            )?;
        }
        row_index += 1;
        for item in group.items {
            let item_index = row_index;
            if item_index >= start && item_index < end {
                let top = viewport.top + (item_index - start) as i32 * row_height;
                draw_text_px(
                    dc,
                    item.action,
                    RectI::new(viewport.left, top, action_right, top + row_height),
                    &fonts.shortcut,
                    col!(text_primary),
                    single_left_vcenter_ellipsis(),
                )?;
                draw_text_px(
                    dc,
                    item.keys,
                    RectI::new(keys_left, top, row_content_right, top + row_height),
                    &fonts.shortcut,
                    col!(text_secondary),
                    single_right_vcenter_ellipsis(),
                )?;
            }
            row_index += 1;
        }
    }
    if show_scrollbar {
        let track = RectI::new(
            viewport.right - scrollbar_width,
            viewport.top,
            viewport.right,
            viewport.bottom,
        );
        let radius = ss(scrollbar_width) as f32 * 0.5;
        fill_round_rect_ss(
            dc,
            ss(track.left),
            ss(track.top),
            ss(track.right),
            ss(track.bottom),
            radius,
            col!(divider),
        )?;
        let track_height = track.height();
        let thumb_min = dip_px(24, dpi).min(track_height);
        let thumb_height =
            (((track_height as i64 * visible_rows as i64) / total_rows.max(1) as i64) as i32)
                .max(thumb_min)
                .min(track_height);
        let travel = track_height - thumb_height;
        let thumb_top =
            track.top + ((travel as i64 * scroll as i64) / max_scroll.max(1) as i64) as i32;
        fill_round_rect_ss(
            dc,
            ss(track.left),
            ss(thumb_top),
            ss(track.right),
            ss(thumb_top + thumb_height),
            radius,
            col!(checkbox_border),
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_footer(
    dc: HDC,
    unit: f32,
    fonts: &Fonts,
    cancel: RectI,
    cancel_hovered: bool,
    cancel_pressed: bool,
    cancel_focused: bool,
    save: RectI,
    save_hovered: bool,
    save_pressed: bool,
    save_focused: bool,
) -> Result<(), WinError> {
    draw_secondary_button(
        dc,
        cancel,
        unit,
        "取消",
        cancel_hovered,
        cancel_pressed,
        cancel_focused,
        &fonts.label,
    )?;
    draw_primary_button(
        dc,
        save,
        unit,
        "保存",
        save_hovered,
        save_pressed,
        save_focused,
        &fonts.label,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_hotkey_keycap(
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
    let caption_top = top + (2.0 * unit).round() as i32;
    let caption_bottom = caption_top + (12.0 * unit).round() as i32;
    draw_text_ss(
        dc,
        caption,
        left + (8.0 * unit).round() as i32,
        caption_top,
        right - (8.0 * unit).round() as i32,
        caption_bottom,
        &fonts.caption,
        caption_color,
        single_center_vcenter(),
    )?;
    draw_text_ss(
        dc,
        value,
        left + (8.0 * unit).round() as i32,
        caption_bottom,
        right - (8.0 * unit).round() as i32,
        bottom - (1.0 * unit).round() as i32,
        &fonts.row_value,
        value_color,
        single_center_vcenter(),
    )
}

fn downsample_canvas(canvas: &mut DibCanvas, width: u32, height: u32) -> Result<Bitmap, WinError> {
    let data = canvas.downsample(width, height);
    canvas.release_selection();
    Bitmap::from_bgra8(width, height, data).map_err(|_| WinError::invalid("app ui bitmap"))
}

fn quantize_rgb(value: f32) -> u8 {
    (value + 0.5).clamp(0.0, 255.0) as u8
}

/// Bilinearly samples a BGRA backdrop at an output pixel centre.
fn sample_backdrop_rgb(bitmap: &Bitmap, x: u32, y: u32, width: u32, height: u32) -> [f32; 3] {
    let source_width = bitmap.width() as i64;
    let source_height = bitmap.height() as i64;
    if source_width <= 0 || source_height <= 0 || width == 0 || height == 0 {
        return [0.0; 3];
    }
    let fx = ((x as f32 + 0.5) / width as f32) * source_width as f32 - 0.5;
    let fy = ((y as f32 + 0.5) / height as f32) * source_height as f32 - 0.5;
    let x0 = fx.floor();
    let y0 = fy.floor();
    let tx = (fx - x0).clamp(0.0, 1.0);
    let ty = (fy - y0).clamp(0.0, 1.0);
    let ix0 = (x0 as i64).clamp(0, source_width - 1);
    let ix1 = ((x0 as i64) + 1).clamp(0, source_width - 1);
    let iy0 = (y0 as i64).clamp(0, source_height - 1);
    let iy1 = ((y0 as i64) + 1).clamp(0, source_height - 1);
    let data = bitmap.data();
    let width = bitmap.width() as usize;
    let sample = |ix: usize, iy: usize| -> [f32; 3] {
        let index = (iy * width + ix) * 4;
        [
            f32::from(data[index]),
            f32::from(data[index + 1]),
            f32::from(data[index + 2]),
        ]
    };
    let top_left = sample(ix0 as usize, iy0 as usize);
    let top_right = sample(ix1 as usize, iy0 as usize);
    let bottom_left = sample(ix0 as usize, iy1 as usize);
    let bottom_right = sample(ix1 as usize, iy1 as usize);
    let mut output = [0.0f32; 3];
    for channel in 0..3 {
        let top = top_left[channel] + (top_right[channel] - top_left[channel]) * tx;
        let bottom = bottom_left[channel] + (bottom_right[channel] - bottom_left[channel]) * tx;
        output[channel] = top + (bottom - top) * ty;
    }
    output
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

pub fn render_main_window(surface: &MainWindowSurface<'_>) -> Result<Bitmap, WinError> {
    set_palette(surface.theme);
    if surface.width == 0 || surface.height == 0 {
        return Err(WinError::invalid("main window bitmap dimensions"));
    }
    let dpi = surface.dpi.max(1);
    let width_i =
        i32::try_from(surface.width).map_err(|_| WinError::invalid("main window width"))?;
    let height_i =
        i32::try_from(surface.height).map_err(|_| WinError::invalid("main window height"))?;
    let mut canvas = DibCanvas::new(width_i, height_i)?;
    let dc = canvas.memory.hdc;
    let unit = dpi as f32 / 96.0 * SS as f32;
    let fonts = Fonts::new(unit)?;
    let layout = main_layout(surface.width, surface.height, dpi);

    draw_window_header(dc, surface.width, dpi, unit, &fonts, &surface.header)?;

    // Primary action card
    draw_card(
        dc,
        layout.hero,
        12.0,
        unit,
        col!(card_bg),
        col!(card_border),
    )?;
    draw_text_px(
        dc,
        "开始截图",
        layout.hero_title,
        &fonts.heading,
        col!(text_primary),
        single_left_vcenter(),
    )?;
    let start_hovered = surface.hovered == Some(MainAction::StartCapture);
    let start_pressed = surface.pressed == Some(MainAction::StartCapture) && start_hovered;
    let start_focused = surface.focused == Some(MainAction::StartCapture);
    draw_primary_button(
        dc,
        layout.start,
        unit,
        "开始截图",
        start_hovered,
        start_pressed,
        start_focused,
        &fonts.label,
    )?;

    // Status line
    if !surface.status.is_empty() {
        let tone = status_tone_for_text(surface.status);
        let warning = tone == SettingsStatusTone::Warning;
        let status_left = ss(layout.status.left);
        let status_top = ss(layout.status.top);
        let status_right = ss(layout.status.right);
        let status_bottom = ss(layout.status.bottom);
        let dot_radius = 3.0 * unit;
        let dot_cx = status_left as f32 + dot_radius + (2.0 * unit);
        let dot_cy = (status_top + status_bottom) as f32 * 0.5;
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
            status_left + (14.0 * unit).round() as i32,
            status_top,
            status_right,
            status_bottom,
            &fonts.status,
            if warning {
                col!(warning_text)
            } else {
                col!(text_secondary)
            },
            single_left_vcenter_ellipsis(),
        )?;
    }

    downsample_canvas(&mut canvas, surface.width, surface.height)
}

pub fn render_hotkey_window(surface: &HotkeyWindowSurface<'_>) -> Result<Bitmap, WinError> {
    set_palette(surface.theme);
    if surface.width == 0 || surface.height == 0 {
        return Err(WinError::invalid("hotkey window bitmap dimensions"));
    }
    let dpi = surface.dpi.max(1);
    let width_i =
        i32::try_from(surface.width).map_err(|_| WinError::invalid("hotkey window width"))?;
    let height_i =
        i32::try_from(surface.height).map_err(|_| WinError::invalid("hotkey window height"))?;
    let mut canvas = DibCanvas::new(width_i, height_i)?;
    let dc = canvas.memory.hdc;
    let unit = dpi as f32 / 96.0 * SS as f32;
    let fonts = Fonts::new(unit)?;
    let layout = hotkey_layout(
        surface.width,
        surface.height,
        dpi,
        !surface.status.is_empty(),
    );

    draw_window_header(dc, surface.width, dpi, unit, &fonts, &surface.header)?;

    // Hotkey card with capture, pin, history, window and close-pins rows
    draw_card(
        dc,
        layout.hotkey_card,
        12.0,
        unit,
        col!(card_bg),
        col!(card_border),
    )?;
    let hotkey_rows = [
        (
            "截图热键",
            HotkeyControl::Hotkey,
            layout.hotkey_title,
            layout.hotkey,
            surface.hotkey_caption,
            surface.hotkey_value,
            surface.hotkey_recording,
            surface.hotkey_modified,
        ),
        (
            "贴图热键",
            HotkeyControl::PinHotkey,
            layout.pin_hotkey_title,
            layout.pin_hotkey,
            surface.pin_caption,
            surface.pin_value,
            surface.pin_recording,
            surface.pin_modified,
        ),
        (
            "历史热键",
            HotkeyControl::HistoryHotkey,
            layout.history_hotkey_title,
            layout.history_hotkey,
            surface.history_caption,
            surface.history_value,
            surface.history_recording,
            surface.history_modified,
        ),
        (
            "窗口热键",
            HotkeyControl::ToggleMainHotkey,
            layout.toggle_main_hotkey_title,
            layout.toggle_main_hotkey,
            surface.toggle_main_caption,
            surface.toggle_main_value,
            surface.toggle_main_recording,
            surface.toggle_main_modified,
        ),
        (
            "关闭贴图",
            HotkeyControl::ClosePinsHotkey,
            layout.close_pins_hotkey_title,
            layout.close_pins_hotkey,
            surface.close_pins_caption,
            surface.close_pins_value,
            surface.close_pins_recording,
            surface.close_pins_modified,
        ),
    ];
    for (title, control, title_rect, key_rect, caption, value, recording, modified) in hotkey_rows {
        draw_text_px(
            dc,
            title,
            title_rect,
            &fonts.heading,
            col!(text_primary),
            single_left_vcenter(),
        )?;
        let key_hovered = surface.hovered == Some(control);
        let key_pressed = surface.pressed == Some(control) && key_hovered;
        draw_hotkey_keycap(
            dc,
            key_rect,
            unit,
            &fonts,
            caption,
            value,
            recording,
            modified,
            key_hovered,
            key_pressed,
            surface.focused == Some(control),
        )?;
    }

    draw_status_card(
        dc,
        layout.status_card,
        unit,
        &fonts,
        surface.status,
        surface.status_tone,
    )?;
    draw_shortcut_reference_card(dc, &layout, unit, dpi, &fonts, surface.shortcut_scroll)?;

    let cancel_hovered = surface.hovered == Some(HotkeyControl::Cancel);
    let cancel_pressed = surface.pressed == Some(HotkeyControl::Cancel) && cancel_hovered;
    let save_hovered = surface.hovered == Some(HotkeyControl::Save);
    let save_pressed = surface.pressed == Some(HotkeyControl::Save) && save_hovered;
    draw_footer(
        dc,
        unit,
        &fonts,
        layout.cancel,
        cancel_hovered,
        cancel_pressed,
        surface.focused == Some(HotkeyControl::Cancel),
        layout.save,
        save_hovered,
        save_pressed,
        surface.focused == Some(HotkeyControl::Save),
    )?;

    downsample_canvas(&mut canvas, surface.width, surface.height)
}

pub fn render_settings_window(surface: &SettingsWindowSurface<'_>) -> Result<Bitmap, WinError> {
    set_palette(surface.theme);
    if surface.width == 0 || surface.height == 0 {
        return Err(WinError::invalid("settings window bitmap dimensions"));
    }
    let dpi = surface.dpi.max(1);
    let width_i =
        i32::try_from(surface.width).map_err(|_| WinError::invalid("settings window width"))?;
    let height_i =
        i32::try_from(surface.height).map_err(|_| WinError::invalid("settings window height"))?;
    let mut canvas = DibCanvas::new(width_i, height_i)?;
    let dc = canvas.memory.hdc;
    let unit = dpi as f32 / 96.0 * SS as f32;
    let fonts = Fonts::new(unit)?;
    let layout = settings_layout(surface.width, surface.height, dpi);

    draw_window_header(dc, surface.width, dpi, unit, &fonts, &surface.header)?;

    // Options card
    draw_card(
        dc,
        layout.options_card,
        12.0,
        unit,
        col!(card_bg),
        col!(card_border),
    )?;
    let autostart_hovered = surface.hovered == Some(SettingsControl::Autostart);
    let autostart_pressed =
        surface.pressed == Some(SettingsControl::Autostart) && autostart_hovered;
    draw_option_row(
        dc,
        layout.autostart,
        unit,
        "开机自动启动",
        surface.autostart,
        autostart_hovered,
        autostart_pressed,
        surface.focused == Some(SettingsControl::Autostart),
        &fonts,
    )?;
    let divider_y = ss(layout.autostart.bottom);
    fill_rect_ss(
        dc,
        ss(layout.options_card.left + dip_px(14, dpi)),
        divider_y,
        ss(layout.options_card.right - dip_px(14, dpi)),
        divider_y + (1.0 * unit).round().max(1.0) as i32,
        col!(divider),
    )?;
    let hide_ui_hovered = surface.hovered == Some(SettingsControl::HideUi);
    let hide_ui_pressed = surface.pressed == Some(SettingsControl::HideUi) && hide_ui_hovered;
    draw_option_row(
        dc,
        layout.hide_ui,
        unit,
        "截图前自动隐藏 Dimple 窗口",
        surface.hide_ui,
        hide_ui_hovered,
        hide_ui_pressed,
        surface.focused == Some(SettingsControl::HideUi),
        &fonts,
    )?;
    let divider_y = ss(layout.hide_ui.bottom);
    fill_rect_ss(
        dc,
        ss(layout.options_card.left + dip_px(14, dpi)),
        divider_y,
        ss(layout.options_card.right - dip_px(14, dpi)),
        divider_y + (1.0 * unit).round().max(1.0) as i32,
        col!(divider),
    )?;
    let disable_notifications_hovered =
        surface.hovered == Some(SettingsControl::DisableNotifications);
    let disable_notifications_pressed = surface.pressed
        == Some(SettingsControl::DisableNotifications)
        && disable_notifications_hovered;
    draw_option_row(
        dc,
        layout.disable_notifications,
        unit,
        "禁止通知",
        surface.disable_notifications,
        disable_notifications_hovered,
        disable_notifications_pressed,
        surface.focused == Some(SettingsControl::DisableNotifications),
        &fonts,
    )?;
    let divider_y = ss(layout.disable_notifications.bottom);
    fill_rect_ss(
        dc,
        ss(layout.options_card.left + dip_px(14, dpi)),
        divider_y,
        ss(layout.options_card.right - dip_px(14, dpi)),
        divider_y + (1.0 * unit).round().max(1.0) as i32,
        col!(divider),
    )?;
    draw_loupe_zoom_row(
        dc,
        &layout,
        unit,
        "放大镜倍数",
        surface.loupe_zoom_label,
        surface.loupe_zoom_decrease_enabled,
        surface.loupe_zoom_increase_enabled,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;

    // Update card (ADR-0024)
    draw_card(
        dc,
        layout.update_card,
        12.0,
        unit,
        col!(card_bg),
        col!(card_border),
    )?;
    let update_hovered = surface.hovered == Some(SettingsControl::Update);
    let update_pressed = surface.pressed == Some(SettingsControl::Update) && update_hovered;
    draw_action_row(
        dc,
        layout.update,
        unit,
        surface.update_title,
        surface.update_label,
        update_hovered,
        update_pressed,
        surface.focused == Some(SettingsControl::Update),
        &fonts,
    )?;
    let divider_y = ss(layout.update.bottom);
    fill_rect_ss(
        dc,
        ss(layout.update_card.left + dip_px(14, dpi)),
        divider_y,
        ss(layout.update_card.right - dip_px(14, dpi)),
        divider_y + (1.0 * unit).round().max(1.0) as i32,
        col!(divider),
    )?;
    let auto_update_hovered = surface.hovered == Some(SettingsControl::AutoUpdate);
    let auto_update_pressed =
        surface.pressed == Some(SettingsControl::AutoUpdate) && auto_update_hovered;
    draw_option_row(
        dc,
        layout.auto_update,
        unit,
        "启动时检查更新",
        surface.auto_update,
        auto_update_hovered,
        auto_update_pressed,
        surface.focused == Some(SettingsControl::AutoUpdate),
        &fonts,
    )?;

    draw_status_card(
        dc,
        layout.status_card,
        unit,
        &fonts,
        surface.status,
        surface.status_tone,
    )?;

    let cancel_hovered = surface.hovered == Some(SettingsControl::Cancel);
    let cancel_pressed = surface.pressed == Some(SettingsControl::Cancel) && cancel_hovered;
    let save_hovered = surface.hovered == Some(SettingsControl::Save);
    let save_pressed = surface.pressed == Some(SettingsControl::Save) && save_hovered;
    draw_footer(
        dc,
        unit,
        &fonts,
        layout.cancel,
        cancel_hovered,
        cancel_pressed,
        surface.focused == Some(SettingsControl::Cancel),
        layout.save,
        save_hovered,
        save_pressed,
        surface.focused == Some(SettingsControl::Save),
    )?;

    downsample_canvas(&mut canvas, surface.width, surface.height)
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

    #[test]
    fn tab_bar_layout_hit_tests_every_tab_and_scales_with_dpi() {
        let tabs = tab_bar_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
        assert_eq!(tabs.bar.left, 12);
        assert_eq!(tabs.bar.right, 168);
        assert_eq!(tabs.bar.top, 8);
        assert_eq!(tabs.bar.bottom, 36);
        assert_eq!(tabs.home.right, tabs.hotkey.left);
        assert_eq!(tabs.hotkey.right, tabs.settings.left);
        assert_eq!(tabs.settings.right, tabs.bar.right - 3);
        for tab in MainTab::ALL {
            let rect = tabs.rect(tab);
            assert!(rect.width() > 0 && rect.height() > 0);
            let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            assert_eq!(tabs.hit_test(center), Some(tab));
        }
        assert_eq!(tabs.hit_test(PointI::new(4, 4)), None);

        let scaled = tab_bar_layout(780, 144);
        assert!(scaled.bar.width() > tabs.bar.width());
        assert_eq!(scaled.home.right, scaled.hotkey.left);
        assert_eq!(scaled.hotkey.right, scaled.settings.left);
        assert_eq!(scaled.settings.right, scaled.bar.right - 5);
        assert_eq!(scaled.bar.left, 18);
        assert_eq!(scaled.bar.right, 252);
        assert_eq!(scaled.bar.top, 12);
        assert_eq!(scaled.bar.bottom, 54);
        for tab in MainTab::ALL {
            let rect = scaled.rect(tab);
            let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            assert_eq!(scaled.hit_test(center), Some(tab));
        }
    }

    #[test]
    fn header_actions_layout_places_buttons_right_aligned_and_scales_with_dpi() {
        // Geometry at a width that fits: buttons hug the right edge, clear of
        // the tab strip, and every button hit-tests its own center.
        let wide = 600i32;
        let tabs = tab_bar_layout(wide as u32, 96);
        let actions = header_actions_layout(wide as u32, 96);
        assert_eq!(actions.hide.left, wide - 68);
        assert_eq!(actions.hide.width(), 26);
        assert_eq!(actions.hide.height(), 26);
        assert_eq!(actions.hide.top, 9);
        assert_eq!(actions.hide.bottom, 35);
        assert_eq!(actions.hide.right + 4, actions.exit.left);
        assert_eq!(actions.exit.left, wide - 38);
        assert_eq!(actions.exit.width(), 26);
        assert_eq!(actions.exit.right, wide - 12);
        assert_eq!(
            tabs.bar.top + tabs.bar.height() / 2,
            actions.hide.top + actions.hide.height() / 2
        );
        for action in WindowAction::ALL {
            let rect = actions.rect(action);
            assert!(rect.width() > 0 && rect.height() > 0);
            let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            assert_eq!(actions.hit_test(center), Some(action));
        }
        assert_eq!(actions.hit_test(PointI::new(4, 4)), None);
        assert_eq!(actions.hit_test(PointI::new(tabs.bar.right + 8, 42)), None);

        // Too narrow: the group collapses to empty rects so it can never sit
        // on top of the tabs; the tray menu keeps both functions.
        let narrow = header_actions_layout(240, 96);
        assert_eq!(narrow.hide.width(), 0);
        assert_eq!(narrow.exit.width(), 0);
        for action in WindowAction::ALL {
            let rect = narrow.rect(action);
            assert_eq!(
                narrow.hit_test(PointI::new(
                    rect.left + rect.width() / 2,
                    rect.top + rect.height() / 2
                )),
                None
            );
        }

        // Whatever the product width is, the invariant holds: either the
        // actions are hidden, or they start at least 12 DIP clear of the tabs.
        let current_tabs = tab_bar_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
        let current = header_actions_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
        assert!(current.hide.width() == 0 || current.hide.left >= current_tabs.bar.right + 12);

        let scaled_tabs = tab_bar_layout(780, 144);
        let scaled = header_actions_layout(780, 144);
        assert!(scaled.hide.left > scaled_tabs.bar.right);
        assert!(scaled.hide.width() > actions.hide.width());
        assert_eq!(scaled.exit.right, 780 - 18);
        assert_eq!(scaled.hide.right + 6, scaled.exit.left);
        for action in WindowAction::ALL {
            let rect = scaled.rect(action);
            let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            assert_eq!(scaled.hit_test(center), Some(action));
        }
    }

    #[test]
    fn main_layout_hit_tests_actions_and_scales_with_dpi() {
        let layout = main_layout(MAIN_CLIENT_WIDTH_DIP as u32, 280, 96);
        assert_eq!(layout.start.width(), 112);
        assert_eq!(layout.start.height(), 30);
        assert_eq!(layout.hero_title.left, 26);
        assert_eq!(layout.hero_title.right + 10, layout.start.left);
        assert_eq!(layout.start.left, MAIN_CLIENT_WIDTH_DIP - 136);
        assert_eq!(layout.start.right, MAIN_CLIENT_WIDTH_DIP - 24);
        assert_eq!(layout.start.top, 57);
        assert_eq!(layout.start.bottom, 87);
        assert_eq!(layout.hero.top, 48);
        assert_eq!(layout.hero.bottom, 96);
        assert_eq!(layout.status.top, 102);
        assert_eq!(layout.status.bottom, 124);
        let center = PointI::new(
            layout.start.left + layout.start.width() / 2,
            layout.start.top + layout.start.height() / 2,
        );
        assert_eq!(layout.hit_test(center), Some(MainAction::StartCapture));
        assert_eq!(layout.hit_test(PointI::new(2, 2)), None);
        assert_eq!(layout.hit_test(PointI::new(100, 140)), None);

        let scaled = main_layout(MAIN_CLIENT_WIDTH_DIP as u32 * 144 / 96, 420, 144);
        assert_eq!(
            scaled.start.left,
            (layout.start.left as f32 * 1.5).round() as i32
        );
        assert!(scaled.start.width() > layout.start.width());
        assert_eq!(scaled.start.right, (MAIN_CLIENT_WIDTH_DIP - 24) * 144 / 96);
        assert_eq!(
            scaled.status.bottom,
            (layout.status.bottom as f32 * 1.5).round() as i32
        );
        assert!(scaled.status.top > scaled.hero.bottom);
    }

    #[test]
    fn hotkey_layout_hit_tests_every_control() {
        let layout = hotkey_layout(
            MAIN_CLIENT_WIDTH_DIP as u32,
            MAIN_CLIENT_HEIGHT_DIP as u32,
            96,
            false,
        );
        assert_eq!(layout.hotkey_card.left, 12);
        assert_eq!(layout.hotkey_card.right, MAIN_CLIENT_WIDTH_DIP - 12);
        assert_eq!(layout.hotkey_card.top, 48);
        assert_eq!(layout.hotkey_card.bottom, 242);
        assert_eq!(layout.hotkey_title.left, 26);
        assert_eq!(layout.hotkey_title.right + 10, layout.hotkey.left);
        assert_eq!(layout.pin_hotkey_title.left, 26);
        assert_eq!(layout.pin_hotkey_title.right + 10, layout.pin_hotkey.left);
        assert_eq!(layout.history_hotkey_title.left, 26);
        assert_eq!(
            layout.history_hotkey_title.right + 10,
            layout.history_hotkey.left
        );
        assert_eq!(layout.toggle_main_hotkey_title.left, 26);
        assert_eq!(
            layout.toggle_main_hotkey_title.right + 10,
            layout.toggle_main_hotkey.left
        );
        assert_eq!(layout.close_pins_hotkey_title.left, 26);
        assert_eq!(
            layout.close_pins_hotkey_title.right + 10,
            layout.close_pins_hotkey.left
        );
        assert_eq!(layout.hotkey.left, MAIN_CLIENT_WIDTH_DIP - 192);
        assert_eq!(layout.hotkey.right, MAIN_CLIENT_WIDTH_DIP - 24);
        assert_eq!(layout.hotkey.width(), 168);
        assert_eq!(layout.hotkey.height(), 36);
        assert_eq!(layout.hotkey.top, 51);
        assert_eq!(layout.hotkey.bottom, 87);
        assert_eq!(layout.pin_hotkey.left, MAIN_CLIENT_WIDTH_DIP - 192);
        assert_eq!(layout.pin_hotkey.right, MAIN_CLIENT_WIDTH_DIP - 24);
        assert_eq!(layout.pin_hotkey.top, 89);
        assert_eq!(layout.pin_hotkey.bottom, 125);
        assert_eq!(layout.history_hotkey.left, MAIN_CLIENT_WIDTH_DIP - 192);
        assert_eq!(layout.history_hotkey.right, MAIN_CLIENT_WIDTH_DIP - 24);
        assert_eq!(layout.history_hotkey.top, 127);
        assert_eq!(layout.history_hotkey.bottom, 163);
        assert_eq!(layout.toggle_main_hotkey.left, MAIN_CLIENT_WIDTH_DIP - 192);
        assert_eq!(layout.toggle_main_hotkey.right, MAIN_CLIENT_WIDTH_DIP - 24);
        assert_eq!(layout.toggle_main_hotkey.top, 165);
        assert_eq!(layout.toggle_main_hotkey.bottom, 201);
        assert_eq!(layout.close_pins_hotkey.left, MAIN_CLIENT_WIDTH_DIP - 192);
        assert_eq!(layout.close_pins_hotkey.right, MAIN_CLIENT_WIDTH_DIP - 24);
        assert_eq!(layout.close_pins_hotkey.top, 203);
        assert_eq!(layout.close_pins_hotkey.bottom, 239);
        assert_eq!(layout.save.top, MAIN_CLIENT_HEIGHT_DIP - 40);
        assert_eq!(layout.save.bottom, MAIN_CLIENT_HEIGHT_DIP - 10);
        assert!(layout.status_card.is_empty());
        assert_eq!(layout.shortcuts_card.left, 12);
        assert_eq!(layout.shortcuts_card.right, MAIN_CLIENT_WIDTH_DIP - 12);
        assert_eq!(layout.shortcuts_card.top, 248);
        assert_eq!(layout.shortcuts_card.bottom, 410);
        assert_eq!(
            layout.shortcuts_viewport,
            RectI::new(24, 270, MAIN_CLIENT_WIDTH_DIP - 24, 405)
        );
        assert_eq!(layout.shortcut_row_height, 15);
        assert_eq!(layout.shortcut_visible_rows(), 9);
        assert_eq!(
            layout.shortcut_max_scroll(),
            crate::shortcuts::fixed_shortcut_row_count() - 9
        );
        let with_status = hotkey_layout(
            MAIN_CLIENT_WIDTH_DIP as u32,
            MAIN_CLIENT_HEIGHT_DIP as u32,
            96,
            true,
        );
        assert_eq!(with_status.status_card.top, 248);
        assert_eq!(with_status.status_card.bottom, 300);
        assert_eq!(with_status.shortcuts_card.top, 306);
        assert_eq!(with_status.shortcuts_card.bottom, 410);
        assert_eq!(
            with_status.shortcuts_viewport,
            RectI::new(24, 328, MAIN_CLIENT_WIDTH_DIP - 24, 405)
        );
        assert_eq!(with_status.shortcut_visible_rows(), 5);
        assert_eq!(
            with_status.shortcut_max_scroll(),
            crate::shortcuts::fixed_shortcut_row_count() - 5
        );
        assert!(layout.hotkey.left > layout.hotkey_card.left);
        assert!(layout.hotkey.right < layout.hotkey_card.right);
        assert!(layout.shortcuts_card.top > layout.hotkey_card.bottom);
        assert!(with_status.status_card.top > with_status.hotkey_card.bottom);
        for control in HotkeyControl::TAB_ORDER {
            let rect = layout.rect(control);
            assert!(rect.width() > 0 && rect.height() > 0);
            let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            assert_eq!(layout.hit_test(center), Some(control));
        }
        assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
        assert!(layout.cancel.right < layout.save.left);
        let scaled = hotkey_layout(780, 450, 144, false);
        assert!(scaled.hotkey.width() > layout.hotkey.width());
        assert_eq!(scaled.hotkey.width(), 252);
        assert_eq!(scaled.hotkey.height(), 54);
        assert_eq!(scaled.pin_hotkey.top, scaled.hotkey.bottom + 3);
        assert_eq!(scaled.history_hotkey.top, scaled.pin_hotkey.bottom + 3);
        assert_eq!(
            scaled.toggle_main_hotkey.top,
            scaled.history_hotkey.bottom + 3
        );
        assert_eq!(
            scaled.close_pins_hotkey.top,
            scaled.toggle_main_hotkey.bottom + 3
        );
        let center = PointI::new(
            scaled.hotkey.left + scaled.hotkey.width() / 2,
            scaled.hotkey.top + scaled.hotkey.height() / 2,
        );
        assert_eq!(scaled.hit_test(center), Some(HotkeyControl::Hotkey));
    }

    #[test]
    fn settings_layout_hit_tests_every_control() {
        let layout = settings_layout(
            SETTINGS_CLIENT_WIDTH_DIP as u32,
            SETTINGS_CLIENT_HEIGHT_DIP as u32,
            96,
        );
        assert_eq!(layout.options_card.left, 12);
        assert_eq!(layout.options_card.right, MAIN_CLIENT_WIDTH_DIP - 12);
        assert_eq!(layout.options_card.top, 48);
        assert_eq!(layout.options_card.bottom, 184);
        assert_eq!(layout.autostart.height(), 32);
        assert_eq!(layout.hide_ui.height(), 32);
        assert_eq!(layout.disable_notifications.height(), 32);
        assert_eq!(layout.loupe_zoom.height(), 32);
        assert_eq!(layout.autostart.top, 52);
        assert_eq!(layout.autostart.bottom, 84);
        assert_eq!(layout.hide_ui.top, 84);
        assert_eq!(layout.hide_ui.bottom, 116);
        assert_eq!(layout.disable_notifications.top, 116);
        assert_eq!(layout.disable_notifications.bottom, 148);
        assert_eq!(layout.loupe_zoom.top, 148);
        assert_eq!(layout.loupe_zoom.bottom, 180);
        assert_eq!(layout.loupe_zoom_decrease.width(), 28);
        assert_eq!(layout.loupe_zoom_decrease.height(), 26);
        assert_eq!(layout.loupe_zoom_increase.width(), 28);
        assert_eq!(layout.loupe_zoom_increase.height(), 26);
        assert!(layout.loupe_zoom_decrease.right < layout.loupe_zoom_value.left);
        assert!(layout.loupe_zoom_value.right < layout.loupe_zoom_increase.left);
        assert!(layout.loupe_zoom_increase.right < layout.loupe_zoom.right);
        assert_eq!(layout.update.top, 194);
        assert_eq!(layout.auto_update.bottom, 258);
        // The footer adapts: it never rides over the status card and keeps
        // its edge margin in short windows (spec 7.1).
        assert!(layout.save.top > layout.status_card.bottom);
        assert!(layout.save.bottom <= MAIN_CLIENT_HEIGHT_DIP - 8);
        assert_eq!(layout.save.top, 416);
        assert_eq!(layout.save.bottom, 446);
        assert_eq!(layout.status_card.top, 268);
        assert_eq!(layout.status_card.bottom, 320);
        for control in SettingsControl::TAB_ORDER {
            let rect = layout.rect(control);
            assert!(rect.width() > 0 && rect.height() > 0);
            let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            assert_eq!(layout.hit_test(center), Some(control));
        }
        assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
        assert!(layout.cancel.right < layout.save.left);
        assert_eq!(layout.autostart.bottom, layout.hide_ui.top);
        assert!(layout.status_card.top > layout.options_card.bottom);
        assert!(layout.hide_ui.right > layout.hide_ui.left);
        let scaled = settings_layout(780, 450, 144);
        assert_eq!(scaled.options_card.left, 18);
        assert_eq!(scaled.options_card.right, 780 - 18);
        assert_eq!(scaled.autostart.height(), 48);
    }

    #[test]
    fn control_tab_orders_cycle_both_ways() {
        assert_eq!(WindowAction::HideToTray.next(false), WindowAction::Exit);
        assert_eq!(WindowAction::HideToTray.next(true), WindowAction::Exit);
        assert_eq!(HotkeyControl::Hotkey.next(false), HotkeyControl::PinHotkey);
        assert_eq!(HotkeyControl::Hotkey.next(true), HotkeyControl::Save);
        assert_eq!(
            HotkeyControl::PinHotkey.next(false),
            HotkeyControl::HistoryHotkey
        );
        assert_eq!(
            HotkeyControl::HistoryHotkey.next(false),
            HotkeyControl::ToggleMainHotkey
        );
        assert_eq!(
            HotkeyControl::ToggleMainHotkey.next(false),
            HotkeyControl::ClosePinsHotkey
        );
        assert_eq!(
            HotkeyControl::ClosePinsHotkey.next(false),
            HotkeyControl::Cancel
        );
        assert_eq!(HotkeyControl::Save.next(false), HotkeyControl::Hotkey);
        assert_eq!(
            SettingsControl::Autostart.next(false),
            SettingsControl::HideUi
        );
        assert_eq!(SettingsControl::Autostart.next(true), SettingsControl::Save);
        assert_eq!(
            SettingsControl::Save.next(false),
            SettingsControl::Autostart
        );

        assert_eq!(
            MainControl::first_for_tab(MainTab::Home),
            MainControl::Home(MainAction::StartCapture)
        );
        assert_eq!(
            MainControl::last_for_tab(MainTab::Home),
            MainControl::Home(MainAction::StartCapture)
        );
        assert_eq!(
            MainControl::Tab(MainTab::Home).next_in_tab(MainTab::Home, false),
            MainControl::Tab(MainTab::Hotkey)
        );
        assert_eq!(
            MainControl::Tab(MainTab::Home).next_in_tab(MainTab::Home, true),
            MainControl::Home(MainAction::StartCapture)
        );
        assert_eq!(
            MainControl::Tab(MainTab::Hotkey).next_in_tab(MainTab::Home, false),
            MainControl::Tab(MainTab::Settings)
        );
        assert_eq!(
            MainControl::Tab(MainTab::Settings).next_in_tab(MainTab::Home, false),
            MainControl::Window(WindowAction::HideToTray)
        );
        assert_eq!(
            MainControl::Window(WindowAction::HideToTray).next_in_tab(MainTab::Home, false),
            MainControl::Window(WindowAction::Exit)
        );
        assert_eq!(
            MainControl::Window(WindowAction::Exit).next_in_tab(MainTab::Home, false),
            MainControl::Home(MainAction::StartCapture)
        );
        assert_eq!(
            MainControl::Home(MainAction::StartCapture).next_in_tab(MainTab::Home, false),
            MainControl::Tab(MainTab::Home)
        );
        assert_eq!(
            MainControl::Home(MainAction::StartCapture).next_in_tab(MainTab::Home, true),
            MainControl::Window(WindowAction::Exit)
        );
        assert_eq!(
            MainControl::Window(WindowAction::HideToTray).next_in_tab(MainTab::Home, true),
            MainControl::Tab(MainTab::Settings)
        );
        assert_eq!(
            MainControl::first_for_tab(MainTab::Hotkey),
            MainControl::Hotkey(HotkeyControl::Hotkey)
        );
        assert_eq!(
            MainControl::last_for_tab(MainTab::Hotkey),
            MainControl::Hotkey(HotkeyControl::Save)
        );
        assert_eq!(
            MainControl::first_for_tab(MainTab::Settings),
            MainControl::Setting(SettingsControl::Autostart)
        );
        assert_eq!(
            MainControl::last_for_tab(MainTab::Settings),
            MainControl::Setting(SettingsControl::Save)
        );
        assert_eq!(
            MainControl::Tab(MainTab::Settings).next_in_tab(MainTab::Hotkey, true),
            MainControl::Tab(MainTab::Hotkey)
        );
        assert_eq!(
            MainControl::Tab(MainTab::Settings).next_in_tab(MainTab::Hotkey, false),
            MainControl::Window(WindowAction::HideToTray)
        );
        assert_eq!(
            MainControl::Window(WindowAction::Exit).next_in_tab(MainTab::Settings, false),
            MainControl::Setting(SettingsControl::Autostart)
        );
    }

    #[test]
    fn status_tone_flags_warning_keywords() {
        assert_eq!(
            status_tone_for_text("正在录制截图热键。"),
            SettingsStatusTone::Info
        );
        assert_eq!(
            status_tone_for_text("无法注册截图热键：冲突"),
            SettingsStatusTone::Warning
        );
        assert_eq!(
            status_tone_for_text("设置保存失败；已回滚。"),
            SettingsStatusTone::Warning
        );
    }

    fn sample_header(active_tab: MainTab) -> HeaderSurface {
        HeaderSurface {
            active_tab,
            hovered_tab: Some(MainTab::Hotkey),
            pressed_tab: None,
            focused_tab: Some(active_tab),
            hovered_action: None,
            pressed_action: None,
            focused_action: None,
        }
    }

    fn sample_main_surface<'a>() -> MainWindowSurface<'a> {
        MainWindowSurface {
            width: MAIN_CLIENT_WIDTH_DIP as u32,
            height: MAIN_CLIENT_HEIGHT_DIP as u32,
            dpi: 96,
            theme: Theme::Light,
            header: sample_header(MainTab::Home),
            status: "设置已保存。",
            hovered: Some(MainAction::StartCapture),
            pressed: None,
            focused: Some(MainAction::StartCapture),
        }
    }

    fn assert_accent_pixel(bitmap: &Bitmap, x: usize, y: usize) {
        let index = (y * bitmap.width() as usize + x) * 4;
        let blue = u32::from(bitmap.data()[index]);
        let red = u32::from(bitmap.data()[index + 2]);
        assert!(
            blue > red + 80,
            "expected accent-colored pixels, got blue={blue} red={red}"
        );
    }

    fn assert_accent_at(bitmap: &Bitmap, rect: RectI) {
        assert_accent_pixel(
            bitmap,
            rect.left as usize + 10,
            rect.top as usize + rect.height() as usize / 2,
        );
    }

    /// The active tab is a filled pill (spec 2.0): probe its background just
    /// inside the left edge, clear of the centered label.
    fn assert_active_tab_pill(bitmap: &Bitmap, tab: RectI, pill: COLORREF) {
        let x = (tab.left + 3) as usize;
        let y = (tab.top + tab.height() / 2) as usize;
        let index = (y * bitmap.width() as usize + x) * 4;
        let expected = (
            u32::from((pill.0 & 0xFF) as u8),
            u32::from(((pill.0 >> 8) & 0xFF) as u8),
            u32::from(((pill.0 >> 16) & 0xFF) as u8),
        );
        let actual = (
            u32::from(bitmap.data()[index + 2]),
            u32::from(bitmap.data()[index + 1]),
            u32::from(bitmap.data()[index]),
        );
        assert_eq!(actual, expected, "expected active-tab pill background");
    }

    #[test]
    fn shortcut_wheel_scrolls_by_two_rows_and_clamps() {
        let max = 24;
        assert_eq!(scroll_shortcut_rows(0, -120, max), 2);
        assert_eq!(scroll_shortcut_rows(0, -240, max), 4);
        assert_eq!(scroll_shortcut_rows(4, 120, max), 2);
        assert_eq!(scroll_shortcut_rows(0, 120, max), 0);
        assert_eq!(scroll_shortcut_rows(23, -120, max), 24);
        assert_eq!(scroll_shortcut_rows(24, -240, max), 24);
        assert_eq!(scroll_shortcut_rows(10, 60, max), 10);
        assert_eq!(scroll_shortcut_rows(30, 0, max), 24);
        assert_eq!(scroll_shortcut_rows(2, -120, 1), 1);
        assert_eq!(scroll_shortcut_rows(2, 120, 0), 0);
    }

    #[test]
    fn renders_opaque_main_hotkey_and_settings_frames() {
        let main = render_main_window(&sample_main_surface()).expect("render main");
        assert_eq!(
            (main.width(), main.height()),
            (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
        );
        let top_left = &main.data()[0..4];
        assert_eq!(top_left[3], 255);
        assert!(top_left[2] > 240 && top_left[1] > 240 && top_left[0] > 240);
        let tabs = tab_bar_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
        assert_active_tab_pill(&main, tabs.home, rgb(0xEC, 0xEE, 0xF2));

        let hotkey_surface = HotkeyWindowSurface {
            width: MAIN_CLIENT_WIDTH_DIP as u32,
            height: MAIN_CLIENT_HEIGHT_DIP as u32,
            dpi: 96,
            theme: Theme::Light,
            header: sample_header(MainTab::Hotkey),
            hotkey_caption: "正在录制",
            hotkey_value: "请按下快捷键…",
            hotkey_recording: true,
            hotkey_modified: false,
            pin_caption: "当前热键",
            pin_value: "Alt+P",
            pin_recording: false,
            pin_modified: true,
            history_caption: "当前热键",
            history_value: "Alt+H",
            history_recording: false,
            history_modified: false,
            toggle_main_caption: "当前热键",
            toggle_main_value: "Alt+W",
            toggle_main_recording: false,
            toggle_main_modified: false,
            close_pins_caption: "当前热键",
            close_pins_value: "Alt+X",
            close_pins_recording: false,
            close_pins_modified: false,
            status: "请按下新的快捷键；按 Esc 取消录制。",
            status_tone: SettingsStatusTone::Info,
            hovered: Some(HotkeyControl::Hotkey),
            pressed: Some(HotkeyControl::Hotkey),
            focused: Some(HotkeyControl::Hotkey),
            shortcut_scroll: 0,
        };
        let hotkey = render_hotkey_window(&hotkey_surface).expect("render hotkey");
        assert_eq!(
            (hotkey.width(), hotkey.height()),
            (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
        );
        assert_eq!(hotkey.data()[3], 255);
        assert_active_tab_pill(&hotkey, tabs.hotkey, rgb(0xEC, 0xEE, 0xF2));
        assert_accent_at(
            &hotkey,
            hotkey_layout(
                MAIN_CLIENT_WIDTH_DIP as u32,
                MAIN_CLIENT_HEIGHT_DIP as u32,
                96,
                true,
            )
            .save,
        );
        let mut scrolled_surface = hotkey_surface;
        scrolled_surface.shortcut_scroll = 24;
        let scrolled = render_hotkey_window(&scrolled_surface).expect("render scrolled hotkey");
        assert_ne!(hotkey.data(), scrolled.data());
        scrolled_surface.shortcut_scroll = usize::MAX;
        let clamped = render_hotkey_window(&scrolled_surface).expect("render clamped hotkey");
        assert_eq!(scrolled.data(), clamped.data());

        let settings_surface = SettingsWindowSurface {
            width: SETTINGS_CLIENT_WIDTH_DIP as u32,
            height: SETTINGS_CLIENT_HEIGHT_DIP as u32,
            dpi: 96,
            theme: Theme::Light,
            header: sample_header(MainTab::Settings),
            autostart: true,
            hide_ui: false,
            disable_notifications: false,
            loupe_zoom_label: "8×",
            loupe_zoom_decrease_enabled: true,
            loupe_zoom_increase_enabled: false,
            auto_update: false,
            update_title: "当前版本 0.1.0",
            update_label: "检查更新",
            status: "无法注册截图热键：冲突。请重新输入，或按 Esc 取消。",
            status_tone: SettingsStatusTone::Warning,
            hovered: Some(SettingsControl::Save),
            pressed: Some(SettingsControl::HideUi),
            focused: Some(SettingsControl::Autostart),
        };
        let settings = render_settings_window(&settings_surface).expect("render settings");
        assert_eq!(
            (settings.width(), settings.height()),
            (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
        );
        assert_eq!(settings.data()[3], 255);
        assert_active_tab_pill(&settings, tabs.settings, rgb(0xEC, 0xEE, 0xF2));
        assert_accent_at(
            &settings,
            settings_layout(
                MAIN_CLIENT_WIDTH_DIP as u32,
                MAIN_CLIENT_HEIGHT_DIP as u32,
                96,
            )
            .save,
        );
    }

    #[test]
    fn dark_theme_uses_dark_surfaces_and_keeps_accent() {
        let mut surface = sample_main_surface();
        surface.theme = Theme::Dark;
        let dark = render_main_window(&surface).expect("render dark main");
        assert_eq!(
            (dark.width(), dark.height()),
            (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
        );
        let top_left = &dark.data()[0..4];
        assert_eq!(top_left[3], 255);
        assert!(top_left[0] < 60 && top_left[1] < 60 && top_left[2] < 60);
        let tabs = tab_bar_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
        assert_active_tab_pill(&dark, tabs.home, rgb(0x2C, 0x30, 0x38));
        assert_accent_at(
            &dark,
            main_layout(
                MAIN_CLIENT_WIDTH_DIP as u32,
                MAIN_CLIENT_HEIGHT_DIP as u32,
                96,
            )
            .start,
        );

        let light_surface = sample_main_surface();
        let light = render_main_window(&light_surface).expect("render light main");
        assert_ne!(light.data()[0..3], dark.data()[0..3]);
        let _ = SETTINGS_CLIENT_HEIGHT_DIP;
    }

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
