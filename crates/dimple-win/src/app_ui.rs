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

/// Window width (ADR-0044): fits the tabs and the five 52 DIP hotkey rows
/// with their keycaps.
pub const MAIN_CLIENT_WIDTH_DIP: i32 = 400;
/// Shared height (ADR-0045): header (48) + content rows + status strip +
/// footer. The shortcut reference lives in its own dialog.
pub const MAIN_CLIENT_HEIGHT_DIP: i32 = 480;
pub const SETTINGS_CLIENT_WIDTH_DIP: i32 = MAIN_CLIENT_WIDTH_DIP;
pub const SETTINGS_CLIENT_HEIGHT_DIP: i32 = MAIN_CLIENT_HEIGHT_DIP;
/// Inner padding of a row card (tile start offset).
const CARD_PADDING_DIP: i32 = 10;
/// Right inset of a row's trailing control.
const CARD_CONTROL_INSET_DIP: i32 = 10;
/// Gap between the row tile and its text block, and between text and control.
const CARD_LABEL_GAP_DIP: i32 = 10;
const STATUS_HEIGHT_DIP: i32 = 44;
const SHORTCUT_CARD_PADDING_DIP: i32 = 5;
const SHORTCUT_CARD_SIDE_PADDING_DIP: i32 = 12;
const SHORTCUT_ROW_HEIGHT_DIP: i32 = 15;
const SHORTCUT_WHEEL_ROWS_PER_NOTCH: i32 = 2;
/// Page side margin (single source for every page).
const CONTENT_MARGIN_DIP: i32 = 14;
/// Vertical gap between stacked rows and blocks.
const CARD_GAP_DIP: i32 = 6;
/// Shared footer button geometry.
const FOOTER_BUTTON_HEIGHT_DIP: i32 = 30;
const FOOTER_CANCEL_WIDTH_DIP: i32 = 72;
const FOOTER_SAVE_WIDTH_DIP: i32 = 96;
const FOOTER_BUTTON_GAP_DIP: i32 = 6;
/// Distance from the window bottom to the footer buttons.
const FOOTER_BOTTOM_DIP: i32 = 10;
/// Row card metrics: hotkey rows, the home hero row and settings rows.
const ROW_HEIGHT_DIP: i32 = 52;
const HOME_ROW_HEIGHT_DIP: i32 = 64;
const SETTINGS_ROW_HEIGHT_DIP: i32 = 42;
const SETTINGS_ROW_GAP_DIP: i32 = 5;
const ROW_TILE_DIP: i32 = 30;
const HOME_TILE_DIP: i32 = 36;
const ROW_RADIUS_DIP: f32 = 10.0;
const KEYCAP_WIDTH_DIP: i32 = 132;
const KEYCAP_HEIGHT_DIP: i32 = 32;
/// First content row: header plus one card gap.
const CONTENT_TOP_DIP: i32 = HEADER_HEIGHT_DIP + CARD_GAP_DIP * 2;

/// Per-row icon tints (ADR-0044), mixed with the card background at draw time.
const TINT_BLUE: COLORREF = rgb(0x3B, 0x82, 0xF6);
const TINT_VIOLET: COLORREF = rgb(0xA8, 0x55, 0xF7);
const TINT_TEAL: COLORREF = rgb(0x14, 0xB8, 0xA6);
const TINT_AMBER: COLORREF = rgb(0xF5, 0x9E, 0x0B);
const TINT_RED: COLORREF = rgb(0xEF, 0x44, 0x44);
const TINT_GREEN: COLORREF = rgb(0x22, 0xC5, 0x5E);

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
    strip_bg: COLORREF,
    selection_bg: COLORREF,
    preview_bg: COLORREF,
    text_disabled: COLORREF,
}

impl Palette {
    const LIGHT: Self = Self {
        bg: rgb(0xF2, 0xF3, 0xF5),
        card_bg: rgb(0xFF, 0xFF, 0xFF),
        card_border: rgb(0xE1, 0xE4, 0xE9),
        text_primary: rgb(0x1F, 0x23, 0x28),
        text_secondary: rgb(0x5B, 0x64, 0x70),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        accent_text: rgb(0x1D, 0x5F, 0xD6),
        focus_ring: rgb(0x93, 0xBC, 0xFA),
        button_bg: rgb(0xFF, 0xFF, 0xFF),
        button_border: rgb(0xD9, 0xDE, 0xE6),
        button_hover_bg: rgb(0xF7, 0xF8, 0xFA),
        button_hover_border: rgb(0xC7, 0xD0, 0xDC),
        button_pressed_bg: rgb(0xEE, 0xF0, 0xF4),
        row_hover_bg: rgb(0xF7, 0xF8, 0xFA),
        row_pressed_bg: rgb(0xEE, 0xF0, 0xF4),
        danger: rgb(0xB4, 0x23, 0x18),
        danger_soft: rgb(0xFD, 0xF1, 0xEF),
        danger_pressed: rgb(0xFA, 0xE3, 0xDF),
        divider: rgb(0xE6, 0xE9, 0xED),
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
        strip_bg: rgb(0xE9, 0xEB, 0xEF),
        selection_bg: rgb(0xE7, 0xF0, 0xFE),
        preview_bg: rgb(0xF1, 0xF3, 0xF6),
        text_disabled: rgb(0x9A, 0xA2, 0xAD),
    };

    const DARK: Self = Self {
        bg: rgb(0x17, 0x18, 0x1B),
        card_bg: rgb(0x21, 0x23, 0x28),
        card_border: rgb(0x2B, 0x2D, 0x33),
        text_primary: rgb(0xED, 0xEE, 0xF0),
        text_secondary: rgb(0x9A, 0xA0, 0xA9),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        accent_text: rgb(0x86, 0xB9, 0xFF),
        focus_ring: rgb(0x5B, 0x86, 0xCC),
        button_bg: rgb(0x21, 0x23, 0x28),
        button_border: rgb(0x3A, 0x3F, 0x48),
        button_hover_bg: rgb(0x2C, 0x30, 0x38),
        button_hover_border: rgb(0x4A, 0x51, 0x5C),
        button_pressed_bg: rgb(0x33, 0x38, 0x42),
        row_hover_bg: rgb(0x28, 0x2B, 0x31),
        row_pressed_bg: rgb(0x2F, 0x32, 0x3A),
        danger: rgb(0xF9, 0x70, 0x66),
        danger_soft: rgb(0x3A, 0x20, 0x20),
        danger_pressed: rgb(0x4A, 0x26, 0x26),
        divider: rgb(0x2A, 0x2C, 0x31),
        checkbox_border: rgb(0x4A, 0x51, 0x5C),
        checkbox_hover_border: rgb(0x6E, 0x8F, 0xC0),
        warning_icon: rgb(0xF0, 0xA4, 0x3A),
        warning_text: rgb(0xF2, 0xB4, 0x5C),
        status_dot: rgb(0x2F, 0x7C, 0xF6),
        white: rgb(0xFF, 0xFF, 0xFF),
        recording_caption: rgb(0xE3, 0xEE, 0xFF),
        recording_value: rgb(0xFF, 0xFF, 0xFF),
        key_normal_caption: rgb(0x8E, 0x96, 0xA3),
        key_normal_bg: rgb(0x26, 0x29, 0x30),
        key_hover_bg: rgb(0x2D, 0x31, 0x3A),
        key_pressed_bg: rgb(0x34, 0x39, 0x44),
        key_normal_border: rgb(0x36, 0x3A, 0x41),
        key_hover_border: rgb(0x52, 0x5B, 0x68),
        strip_bg: rgb(0x1F, 0x21, 0x25),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainAction {
    StartCapture,
}

impl MainAction {
    pub const ALL: [MainAction; 1] = [MainAction::StartCapture];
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
    /// Opens the standalone shortcut-reference dialog (ADR-0045).
    ShowShortcuts,
    Cancel,
    Save,
}

impl HotkeyControl {
    pub const TAB_ORDER: [HotkeyControl; 8] = [
        HotkeyControl::Hotkey,
        HotkeyControl::PinHotkey,
        HotkeyControl::HistoryHotkey,
        HotkeyControl::ToggleMainHotkey,
        HotkeyControl::ClosePinsHotkey,
        HotkeyControl::ShowShortcuts,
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
    pub shortcuts: RectI,
    pub cancel: RectI,
    pub save: RectI,
    hotkey_cards: [RectI; 5],
    status_card: RectI,
}

impl HotkeyLayout {
    /// Row card behind the hotkey keycap at `CONTROL_ORDER[index]`.
    pub fn row_card(&self, index: usize) -> RectI {
        self.hotkey_cards.get(index).copied().unwrap_or_default()
    }
    pub fn rect(&self, control: HotkeyControl) -> RectI {
        match control {
            HotkeyControl::Hotkey => self.hotkey,
            HotkeyControl::PinHotkey => self.pin_hotkey,
            HotkeyControl::HistoryHotkey => self.history_hotkey,
            HotkeyControl::ToggleMainHotkey => self.toggle_main_hotkey,
            HotkeyControl::ClosePinsHotkey => self.close_pins_hotkey,
            HotkeyControl::ShowShortcuts => self.shortcuts,
            HotkeyControl::Cancel => self.cancel,
            HotkeyControl::Save => self.save,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<HotkeyControl> {
        HotkeyControl::TAB_ORDER
            .into_iter()
            .find(|control| self.rect(*control).contains_point(point))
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsControl {
    Autostart,
    HideUi,
    DisableNotifications,
    ExitProgram,
    ExitToTray,
    LoupeZoomDecrease,
    LoupeZoomIncrease,
    Update,
    AutoUpdate,
    Cancel,
    Save,
}

impl SettingsControl {
    pub const TAB_ORDER: [SettingsControl; 11] = [
        SettingsControl::Autostart,
        SettingsControl::HideUi,
        SettingsControl::DisableNotifications,
        SettingsControl::ExitProgram,
        SettingsControl::ExitToTray,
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
    pub exit_action: RectI,
    pub exit_program: RectI,
    pub exit_tray: RectI,
    pub loupe_zoom: RectI,
    pub loupe_zoom_decrease: RectI,
    pub loupe_zoom_increase: RectI,
    loupe_zoom_value: RectI,
    pub update: RectI,
    pub auto_update: RectI,
    pub cancel: RectI,
    pub save: RectI,
    status_card: RectI,
}

impl SettingsLayout {
    pub fn rect(&self, control: SettingsControl) -> RectI {
        match control {
            SettingsControl::Autostart => self.autostart,
            SettingsControl::HideUi => self.hide_ui,
            SettingsControl::DisableNotifications => self.disable_notifications,
            SettingsControl::ExitProgram => self.exit_program,
            SettingsControl::ExitToTray => self.exit_tray,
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
    /// Draft choice for the header "退出" button: true hides to tray, false
    /// exits the program (ADR-0046).
    pub exit_hides_to_tray: bool,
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

const SETTINGS_ORDER: [MainControl; 16] = [
    MainControl::Tab(MainTab::Home),
    MainControl::Tab(MainTab::Hotkey),
    MainControl::Tab(MainTab::Settings),
    MainControl::Window(WindowAction::HideToTray),
    MainControl::Window(WindowAction::Exit),
    MainControl::Setting(SettingsControl::Autostart),
    MainControl::Setting(SettingsControl::HideUi),
    MainControl::Setting(SettingsControl::DisableNotifications),
    MainControl::Setting(SettingsControl::ExitProgram),
    MainControl::Setting(SettingsControl::ExitToTray),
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

/// Shared list-card geometry for the shortcut reference card (ADR-0044).
fn shortcut_viewport(card: RectI, dpi: u32) -> RectI {
    let side = dip_px(SHORTCUT_CARD_SIDE_PADDING_DIP, dpi);
    let padding = dip_px(SHORTCUT_CARD_PADDING_DIP, dpi);
    let left = card.left + side;
    let right = (card.right - side).max(left);
    // The dialog title bar already names the list, so the card has no header.
    let top = (card.top + padding).min(card.bottom);
    let bottom = (card.bottom - padding).max(top);
    RectI::new(left, top, right, bottom)
}

pub fn main_layout(width: u32, _height: u32, dpi: u32, status_visible: bool) -> MainLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let row_top = dip_px(CONTENT_TOP_DIP, dpi);
    let row_height = dip_px(HOME_ROW_HEIGHT_DIP, dpi);
    let hero = RectI::new(left, row_top, right, row_top + row_height);
    let padding = dip_px(CARD_PADDING_DIP, dpi);
    let tile = dip_px(HOME_TILE_DIP, dpi);
    let label_gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    let title_left = hero.left + padding + tile + label_gap;
    let start_width = dip_px(96, dpi);
    let start_height = dip_px(30, dpi);
    let start_right = (hero.right - dip_px(CARD_CONTROL_INSET_DIP, dpi)).max(title_left);
    let start_left = (start_right - start_width).max(title_left);
    let hero_title = RectI::new(
        title_left,
        hero.top + dip_px(8, dpi),
        (start_left - label_gap).max(title_left),
        hero.bottom - dip_px(6, dpi),
    );
    let start_top = hero.top + (hero.height() - start_height).max(0) / 2;
    let start = RectI::new(
        start_left,
        start_top,
        start_left + start_width,
        start_top + start_height,
    );

    let gap = dip_px(CARD_GAP_DIP, dpi);
    let status_top = hero.bottom + gap;
    let status = if status_visible {
        RectI::new(
            left,
            status_top,
            right,
            status_top + dip_px(STATUS_HEIGHT_DIP, dpi),
        )
    } else {
        RectI::new(left, status_top, left, status_top)
    };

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
    let row_top = dip_px(CONTENT_TOP_DIP, dpi);
    let row_height = dip_px(ROW_HEIGHT_DIP, dpi);
    let row_gap = dip_px(CARD_GAP_DIP, dpi);
    let padding = dip_px(CARD_PADDING_DIP, dpi);
    let tile = dip_px(ROW_TILE_DIP, dpi);
    let label_gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    let keycap_width = dip_px(KEYCAP_WIDTH_DIP, dpi);
    let keycap_height = dip_px(KEYCAP_HEIGHT_DIP, dpi);
    let mut cards = [RectI::new(left, row_top, left, row_top); 5];
    let mut keys = [RectI::new(left, row_top, left, row_top); 5];
    let mut titles = [RectI::new(left, row_top, left, row_top); 5];
    for index in 0..5 {
        let top = row_top + index as i32 * (row_height + row_gap);
        let card = RectI::new(left, top, right, top + row_height);
        cards[index] = card;
        let key_right = (card.right - dip_px(CARD_CONTROL_INSET_DIP, dpi)).max(card.left);
        let key_left = (key_right - keycap_width).max(card.left);
        let key_top = card.top + (row_height - keycap_height).max(0) / 2;
        keys[index] = RectI::new(
            key_left,
            key_top,
            key_left + keycap_width,
            key_top + keycap_height,
        );
        let title_left = card.left + padding + tile + label_gap;
        let title_right = (key_left - label_gap).max(title_left);
        titles[index] = RectI::new(title_left, card.top, title_right, card.bottom);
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
    let status_top = cards[4].bottom + row_gap;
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
    let (cancel, save) = footer_rects(right, footer_top, dpi);
    // Shortcut-reference dialog entry on the left of the footer (ADR-0045).
    let shortcuts_width = dip_px(96, dpi);
    let shortcuts = RectI::new(
        left,
        footer_top,
        left + shortcuts_width,
        footer_top + dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi),
    );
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
        shortcuts,
        cancel,
        save,
        hotkey_cards: cards,
        status_card,
    }
}

pub fn settings_layout(width: u32, height: u32, dpi: u32) -> SettingsLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let row_top = dip_px(CONTENT_TOP_DIP, dpi);
    let row_height = dip_px(SETTINGS_ROW_HEIGHT_DIP, dpi);
    let row_gap = dip_px(SETTINGS_ROW_GAP_DIP, dpi);
    let row = |index: i32| {
        let top = row_top + index * (row_height + row_gap);
        RectI::new(left, top, right, top + row_height)
    };
    let autostart = row(0);
    let hide_ui = row(1);
    let disable_notifications = row(2);
    let exit_action = row(3);
    let loupe_zoom = row(4);
    let update = row(5);
    let auto_update = row(6);

    // Exit-button behavior: two side-by-side choices on the right of the row.
    let option_height = dip_px(30, dpi);
    let option_top = exit_action.top + (row_height - option_height).max(0) / 2;
    let option_gap = dip_px(4, dpi);
    let option_right = (exit_action.right - margin).max(exit_action.left);
    let exit_tray_width = dip_px(112, dpi);
    let exit_program_width = dip_px(84, dpi);
    let exit_tray = RectI::new(
        (option_right - exit_tray_width).max(exit_action.left),
        option_top,
        option_right,
        option_top + option_height,
    );
    let exit_program = RectI::new(
        (exit_tray.left - option_gap - exit_program_width).max(exit_action.left),
        option_top,
        (exit_tray.left - option_gap).max(exit_action.left),
        option_top + option_height,
    );

    let step_height = dip_px(26, dpi);
    let step_top = loupe_zoom.top + (row_height - step_height).max(0) / 2;
    let step_width = dip_px(28, dpi);
    let step_value_width = dip_px(40, dpi);
    let step_gap = dip_px(3, dpi);
    let step_right = (loupe_zoom.right - margin).max(loupe_zoom.left);
    let raise = |width: i32, right: i32| {
        let left = (right - width).max(loupe_zoom.left);
        RectI::new(left, step_top, right, step_top + step_height)
    };
    let loupe_zoom_increase = raise(step_width, step_right);
    let loupe_zoom_value = raise(step_value_width, loupe_zoom_increase.left - step_gap);
    let loupe_zoom_decrease = raise(step_width, loupe_zoom_value.left - step_gap);

    let status_top = auto_update.bottom + row_gap;
    let status_card = RectI::new(
        left,
        status_top,
        right,
        status_top + dip_px(STATUS_HEIGHT_DIP, dpi),
    );
    // The footer stays bottom-anchored but never rides over the status strip
    // in short windows, and never loses its edge margin.
    let footer_top = footer_top(height, dpi)
        .max(status_card.bottom + row_gap)
        .min(
            (height_i - dip_px(FOOTER_BOTTOM_DIP, dpi) - dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi))
                .max(0),
        );
    let (cancel, save) = footer_rects(right, footer_top, dpi);

    SettingsLayout {
        autostart,
        hide_ui,
        disable_notifications,
        exit_action,
        exit_program,
        exit_tray,
        loupe_zoom,
        loupe_zoom_decrease,
        loupe_zoom_increase,
        loupe_zoom_value,
        update,
        auto_update,
        cancel,
        save,
        status_card,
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
    tab: OwnedFont,
    hero_title: OwnedFont,
    row_title: OwnedFont,
    row_sub: OwnedFont,
    label: OwnedFont,
    heading: OwnedFont,
    status: OwnedFont,
    caption: OwnedFont,
    shortcut: OwnedFont,
    keycap: OwnedFont,
}

impl Fonts {
    fn new(unit: f32) -> Result<Self, WinError> {
        Ok(Self {
            tab: create_font(13.0, FW_SEMIBOLD, unit)?,
            hero_title: create_font(15.0, FW_SEMIBOLD, unit)?,
            row_title: create_font(13.5, FW_SEMIBOLD, unit)?,
            row_sub: create_font(10.5, FW_NORMAL, unit)?,
            label: create_font(12.5, FW_SEMIBOLD, unit)?,
            heading: create_font(16.0, FW_SEMIBOLD, unit)?,
            status: create_font(11.5, FW_NORMAL, unit)?,
            caption: create_font(10.5, FW_SEMIBOLD, unit)?,
            shortcut: create_font(11.0, FW_NORMAL, unit)?,
            keycap: create_font(13.5, FW_SEMIBOLD, unit)?,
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

    /// Stroked circle on the 24-DIP icon grid.
    fn circle(&self, cx: f32, cy: f32, radius: f32, width_scale: f32) -> Result<(), WinError> {
        let width = ((self.stroke_px as f32) * width_scale).round().max(1.0) as i32;
        let pen = create_pen(self.color, width)?;
        let _pen_guard = SelectedObject::select(self.dc, pen.0.into(), "SelectObject(icon pen)")?;
        let null_brush = get_stock_object(NULL_BRUSH);
        let _brush_guard = SelectedObject::select(self.dc, null_brush, "SelectObject(NULL_BRUSH)")?;
        let center = self.map(cx, cy);
        let r = (radius * self.scale).round().max(1.0) as i32;
        // SAFETY: The DC, pen and brush are live for the call.
        unsafe {
            let _ = Ellipse(
                self.dc,
                center.x - r,
                center.y - r,
                center.x + r,
                center.y + r,
            );
        }
        Ok(())
    }

    /// Filled dot on the 24-DIP icon grid.
    fn dot(&self, cx: f32, cy: f32, radius: f32) -> Result<(), WinError> {
        let center = self.map(cx, cy);
        let r = (radius * self.scale).max(1.0);
        fill_ellipse_ss(self.dc, center.x as f32, center.y as f32, r, r, self.color)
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

fn draw_status_card(
    dc: HDC,
    rect: RectI,
    unit: f32,
    fonts: &Fonts,
    status: &str,
    tone: SettingsStatusTone,
) -> Result<(), WinError> {
    if status.is_empty() || rect.is_empty() {
        return Ok(());
    }
    let warning = tone == SettingsStatusTone::Warning;
    let status_left = ss(rect.left);
    let status_top = ss(rect.top);
    let status_right = ss(rect.right);
    let status_bottom = ss(rect.bottom);
    // Rounded strip instead of a card: the status reads as its own layer
    // between the rows and the footer (ADR-0044).
    fill_round_rect_ss(
        dc,
        status_left,
        status_top,
        status_right,
        status_bottom,
        8.0 * unit,
        col!(strip_bg),
    )?;
    let dot_radius = 3.0 * unit;
    let dot_cx = status_left as f32 + 14.0 * unit;
    let dot_cy = status_top as f32 + 12.0 * unit;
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
    let status_text_left = status_left + (24.0 * unit).round() as i32;
    let status_text_right = status_right - (10.0 * unit).round() as i32;
    let status_text_top = status_top + (4.0 * unit).round() as i32;
    let status_text_bottom = status_bottom - (4.0 * unit).round() as i32;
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

/// Read-only shortcut reference card. `interactive` adds the wheel hint and
/// the proportional scrollbar (hotkey page only, ADR-0039/ADR-0044).
#[allow(clippy::too_many_arguments)]
fn draw_shortcut_card(
    dc: HDC,
    card: RectI,
    viewport: RectI,
    unit: f32,
    dpi: u32,
    fonts: &Fonts,
    scroll: usize,
    interactive: bool,
) -> Result<(), WinError> {
    draw_card(
        dc,
        card,
        ROW_RADIUS_DIP,
        unit,
        col!(card_bg),
        col!(card_border),
    )?;
    if card.is_empty() || viewport.is_empty() {
        return Ok(());
    }
    let row_height = dip_px(SHORTCUT_ROW_HEIGHT_DIP, dpi).max(1);
    let visible_rows = (viewport.height().max(0) / row_height) as usize;
    if visible_rows == 0 {
        return Ok(());
    }
    let total_rows = shortcuts::fixed_shortcut_row_count();
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let scroll = scroll.min(max_scroll);
    let scrollbar_width = dip_px(3, dpi);
    let scrollbar_gap = dip_px(4, dpi);
    let show_scrollbar = interactive && max_scroll > 0;
    let row_content_right = if show_scrollbar {
        (viewport.right - scrollbar_width - scrollbar_gap).max(viewport.left)
    } else {
        viewport.right
    };
    let content_width = row_content_right.saturating_sub(viewport.left);
    let action_width = content_width * 44 / 100;
    let action_right = viewport.left + action_width;
    let keys_left = (action_right + dip_px(6, dpi)).min(row_content_right);
    let start = scroll.min(total_rows);
    let end = (start + visible_rows).min(total_rows);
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

fn downsample_canvas(canvas: &mut DibCanvas, width: u32, height: u32) -> Result<Bitmap, WinError> {
    let data = canvas.downsample(width, height);
    canvas.release_selection();
    Bitmap::from_bgra8(width, height, data).map_err(|_| WinError::invalid("app ui bitmap"))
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
    let status_visible = !surface.status.is_empty();
    let layout = main_layout(surface.width, surface.height, dpi, status_visible);

    draw_window_header(dc, surface.width, dpi, unit, &fonts, &surface.header)?;

    // Primary action row (ADR-0044)
    let start_hovered = surface.hovered == Some(MainAction::StartCapture);
    let start_pressed = surface.pressed == Some(MainAction::StartCapture) && start_hovered;
    let start_focused = surface.focused == Some(MainAction::StartCapture);
    let gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    draw_list_row(
        dc,
        layout.hero,
        layout.start.left - gap,
        unit,
        &fonts,
        RowGlyph::Capture,
        TINT_BLUE,
        "截图",
        &fonts.hero_title,
        "框选屏幕区域，添加标注后复制或保存",
        col!(text_secondary),
        false,
        false,
        false,
    )?;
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

    // Status strip
    if status_visible {
        let tone = status_tone_for_text(surface.status);
        draw_status_card(dc, layout.status, unit, &fonts, surface.status, tone)?;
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

    // Five hotkey rows, each its own list card (ADR-0044).
    let hotkey_rows = [
        (
            "截图热键",
            "截取屏幕区域",
            HotkeyControl::Hotkey,
            RowGlyph::Capture,
            TINT_BLUE,
            layout.hotkey,
            surface.hotkey_caption,
            surface.hotkey_value,
            surface.hotkey_recording,
            surface.hotkey_modified,
        ),
        (
            "贴图热键",
            "把剪贴板内容贴到屏幕上",
            HotkeyControl::PinHotkey,
            RowGlyph::Pin,
            TINT_VIOLET,
            layout.pin_hotkey,
            surface.pin_caption,
            surface.pin_value,
            surface.pin_recording,
            surface.pin_modified,
        ),
        (
            "历史热键",
            "打开复制历史浮层",
            HotkeyControl::HistoryHotkey,
            RowGlyph::History,
            TINT_TEAL,
            layout.history_hotkey,
            surface.history_caption,
            surface.history_value,
            surface.history_recording,
            surface.history_modified,
        ),
        (
            "窗口热键",
            "显示或隐藏主窗口",
            HotkeyControl::ToggleMainHotkey,
            RowGlyph::ToggleMain,
            TINT_AMBER,
            layout.toggle_main_hotkey,
            surface.toggle_main_caption,
            surface.toggle_main_value,
            surface.toggle_main_recording,
            surface.toggle_main_modified,
        ),
        (
            "关闭贴图",
            "关闭全部贴图窗口",
            HotkeyControl::ClosePinsHotkey,
            RowGlyph::ClosePins,
            TINT_RED,
            layout.close_pins_hotkey,
            surface.close_pins_caption,
            surface.close_pins_value,
            surface.close_pins_recording,
            surface.close_pins_modified,
        ),
    ];
    let gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    for (index, row) in hotkey_rows.into_iter().enumerate() {
        let (
            title,
            description,
            control,
            glyph,
            tint,
            key_rect,
            caption,
            value,
            recording,
            modified,
        ) = row;
        draw_list_row(
            dc,
            layout.row_card(index),
            key_rect.left - gap,
            unit,
            &fonts,
            glyph,
            tint,
            title,
            &fonts.row_title,
            description,
            col!(text_secondary),
            false,
            false,
            false,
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
    draw_secondary_button(
        dc,
        layout.shortcuts,
        unit,
        "快捷键一览",
        surface.hovered == Some(HotkeyControl::ShowShortcuts),
        surface.pressed == Some(HotkeyControl::ShowShortcuts)
            && surface.hovered == Some(HotkeyControl::ShowShortcuts),
        surface.focused == Some(HotkeyControl::ShowShortcuts),
        &fonts.label,
    )?;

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

    // Seven option rows, each its own list card (ADR-0044, ADR-0046)
    let autostart_hovered = surface.hovered == Some(SettingsControl::Autostart);
    let autostart_pressed =
        surface.pressed == Some(SettingsControl::Autostart) && autostart_hovered;
    draw_option_row(
        dc,
        layout.autostart,
        unit,
        &fonts,
        RowGlyph::Power,
        TINT_GREEN,
        "开机自动启动",
        surface.autostart,
        autostart_hovered,
        autostart_pressed,
        surface.focused == Some(SettingsControl::Autostart),
    )?;
    let hide_ui_hovered = surface.hovered == Some(SettingsControl::HideUi);
    let hide_ui_pressed = surface.pressed == Some(SettingsControl::HideUi) && hide_ui_hovered;
    draw_option_row(
        dc,
        layout.hide_ui,
        unit,
        &fonts,
        RowGlyph::HideUi,
        TINT_BLUE,
        "截图前自动隐藏 Dimple 窗口",
        surface.hide_ui,
        hide_ui_hovered,
        hide_ui_pressed,
        surface.focused == Some(SettingsControl::HideUi),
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
        &fonts,
        RowGlyph::Bell,
        TINT_AMBER,
        "禁止通知",
        surface.disable_notifications,
        disable_notifications_hovered,
        disable_notifications_pressed,
        surface.focused == Some(SettingsControl::DisableNotifications),
    )?;

    // Exit-button behavior row: two mutually exclusive choices (ADR-0046).
    let exit_program_hovered = surface.hovered == Some(SettingsControl::ExitProgram);
    let exit_program_pressed =
        surface.pressed == Some(SettingsControl::ExitProgram) && exit_program_hovered;
    let exit_tray_hovered = surface.hovered == Some(SettingsControl::ExitToTray);
    let exit_tray_pressed =
        surface.pressed == Some(SettingsControl::ExitToTray) && exit_tray_hovered;
    let gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    draw_list_row(
        dc,
        layout.exit_action,
        layout.exit_program.left - gap,
        unit,
        &fonts,
        RowGlyph::Power,
        TINT_RED,
        "退出按钮行为",
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        false,
    )?;
    if surface.exit_hides_to_tray {
        draw_secondary_button(
            dc,
            layout.exit_program,
            unit,
            "退出主程序",
            exit_program_hovered,
            exit_program_pressed,
            surface.focused == Some(SettingsControl::ExitProgram),
            &fonts.label,
        )?;
        draw_primary_button(
            dc,
            layout.exit_tray,
            unit,
            "最小化到托盘",
            exit_tray_hovered,
            exit_tray_pressed,
            surface.focused == Some(SettingsControl::ExitToTray),
            &fonts.label,
        )?;
    } else {
        draw_primary_button(
            dc,
            layout.exit_program,
            unit,
            "退出主程序",
            exit_program_hovered,
            exit_program_pressed,
            surface.focused == Some(SettingsControl::ExitProgram),
            &fonts.label,
        )?;
        draw_secondary_button(
            dc,
            layout.exit_tray,
            unit,
            "最小化到托盘",
            exit_tray_hovered,
            exit_tray_pressed,
            surface.focused == Some(SettingsControl::ExitToTray),
            &fonts.label,
        )?;
    }

    // Magnifier zoom row: shared row card plus the -/value/+ stepper.
    let zoom_focused = matches!(
        surface.focused,
        Some(SettingsControl::LoupeZoomDecrease | SettingsControl::LoupeZoomIncrease)
    );
    draw_list_row(
        dc,
        layout.loupe_zoom,
        layout.loupe_zoom_decrease.left - gap,
        unit,
        &fonts,
        RowGlyph::Loupe,
        TINT_VIOLET,
        "放大镜倍数",
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        zoom_focused,
    )?;
    draw_loupe_zoom_row(
        dc,
        &layout,
        unit,
        surface.loupe_zoom_label,
        surface.loupe_zoom_decrease_enabled,
        surface.loupe_zoom_increase_enabled,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;

    // Update rows (ADR-0024)
    let update_hovered = surface.hovered == Some(SettingsControl::Update);
    let update_pressed = surface.pressed == Some(SettingsControl::Update) && update_hovered;
    draw_action_row(
        dc,
        layout.update,
        unit,
        dpi,
        &fonts,
        RowGlyph::Update,
        TINT_TEAL,
        surface.update_title,
        surface.update_label,
        update_hovered,
        update_pressed,
        surface.focused == Some(SettingsControl::Update),
    )?;
    let auto_update_hovered = surface.hovered == Some(SettingsControl::AutoUpdate);
    let auto_update_pressed =
        surface.pressed == Some(SettingsControl::AutoUpdate) && auto_update_hovered;
    draw_option_row(
        dc,
        layout.auto_update,
        unit,
        &fonts,
        RowGlyph::Update,
        TINT_TEAL,
        "启动时检查更新",
        surface.auto_update,
        auto_update_hovered,
        auto_update_pressed,
        surface.focused == Some(SettingsControl::AutoUpdate),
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

/// Standalone shortcut-reference dialog size (ADR-0045).
pub const SHORTCUTS_CLIENT_WIDTH_DIP: i32 = 400;
pub const SHORTCUTS_CLIENT_HEIGHT_DIP: i32 = 480;
const DIALOG_TITLE_HEIGHT_DIP: i32 = 48;

#[derive(Clone, Copy, Debug)]
pub struct ShortcutsWindowSurface {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub scroll: usize,
    pub close_hovered: bool,
    pub close_pressed: bool,
    pub close_focused: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ShortcutsLayout {
    pub close: RectI,
    card: RectI,
    viewport: RectI,
    row_height: i32,
}

impl ShortcutsLayout {
    pub fn hit_test(&self, point: PointI) -> bool {
        self.close.contains_point(point)
    }

    pub fn visible_rows(&self) -> usize {
        if self.row_height <= 0 {
            return 0;
        }
        (self.viewport.height().max(0) / self.row_height) as usize
    }

    pub fn max_scroll(&self) -> usize {
        shortcuts::fixed_shortcut_row_count().saturating_sub(self.visible_rows())
    }
}

pub fn shortcuts_layout(width: u32, height: u32, dpi: u32) -> ShortcutsLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let title_height = dip_px(DIALOG_TITLE_HEIGHT_DIP, dpi);
    let close_size = dip_px(26, dpi);
    let close_top = (title_height - close_size).max(0) / 2;
    let close = RectI::new(
        (right - close_size).max(left),
        close_top,
        right,
        close_top + close_size,
    );
    let card_top = title_height + dip_px(CARD_GAP_DIP * 2, dpi);
    let card = RectI::new(left, card_top, right, (height_i - margin).max(card_top));
    let viewport = shortcut_viewport(card, dpi);
    ShortcutsLayout {
        close,
        card,
        viewport,
        row_height: dip_px(SHORTCUT_ROW_HEIGHT_DIP, dpi).max(1),
    }
}

fn draw_dialog_close_button(
    dc: HDC,
    rect: RectI,
    unit: f32,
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
    let foreground = if hovered || pressed {
        col!(text_primary)
    } else {
        col!(text_secondary)
    };
    let painter = make_icon(
        dc,
        (left + right) as f32 / 2.0,
        (top + bottom) as f32 / 2.0,
        14.0 * unit,
        unit,
        foreground,
        1.5,
    );
    painter.polyline(&[(7.5, 7.5), (16.5, 16.5)], 1.0)?;
    painter.polyline(&[(16.5, 7.5), (7.5, 16.5)], 1.0)
}

/// Renders the standalone shortcut-reference dialog (ADR-0045): a title row
/// with a close button above the same grouped, scrollable shortcut list.
pub fn render_shortcuts_window(surface: &ShortcutsWindowSurface) -> Result<Bitmap, WinError> {
    set_palette(surface.theme);
    if surface.width == 0 || surface.height == 0 {
        return Err(WinError::invalid("shortcut dialog dimensions"));
    }
    let dpi = surface.dpi.max(1);
    let width_i =
        i32::try_from(surface.width).map_err(|_| WinError::invalid("shortcut dialog width"))?;
    let height_i =
        i32::try_from(surface.height).map_err(|_| WinError::invalid("shortcut dialog height"))?;
    let mut canvas = DibCanvas::new(width_i, height_i)?;
    let dc = canvas.memory.hdc;
    let unit = dpi as f32 / 96.0 * SS as f32;
    let fonts = Fonts::new(unit)?;
    let layout = shortcuts_layout(surface.width, surface.height, dpi);

    let title_height = dip_px(DIALOG_TITLE_HEIGHT_DIP, dpi);
    fill_rect_ss(dc, 0, 0, ss(width_i), ss(title_height), col!(bg))?;
    let hairline = (1.0 * unit).round().max(1.0) as i32;
    fill_rect_ss(
        dc,
        0,
        ss(title_height) - hairline,
        ss(width_i),
        ss(title_height),
        col!(divider),
    )?;
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    draw_text_ss(
        dc,
        "快捷键一览",
        ss(margin),
        0,
        ss(layout.close.left - dip_px(8, dpi)),
        ss(title_height),
        &fonts.hero_title,
        col!(text_primary),
        single_left_vcenter(),
    )?;
    draw_dialog_close_button(
        dc,
        layout.close,
        unit,
        surface.close_hovered,
        surface.close_pressed && surface.close_hovered,
        surface.close_focused,
    )?;
    draw_shortcut_card(
        dc,
        layout.card,
        layout.viewport,
        unit,
        dpi,
        &fonts,
        surface.scroll,
        true,
    )?;
    downsample_canvas(&mut canvas, surface.width, surface.height)
}

mod header;
mod history;
mod rows;
use header::{HEADER_HEIGHT_DIP, draw_window_header};
pub use header::{
    HeaderActionsLayout, HeaderSurface, TabBarLayout, WindowAction, header_actions_layout,
    tab_bar_layout,
};
use rows::{
    RowGlyph, draw_action_row, draw_hotkey_keycap, draw_list_row, draw_loupe_zoom_row,
    draw_option_row, px_per_dip,
};

pub use history::{
    HISTORY_LIST_WIDTH_DIP, HISTORY_OVERLAY_BACKDROP_ALPHA, HISTORY_THUMBNAIL_SLOT_DIP,
    HistoryAction, HistoryPanelLayout, HistoryPanelRow, HistoryPanelSurface, HistoryPreviewContent,
    history_panel_layout, render_history_panel,
};

#[cfg(test)]
mod tests;
