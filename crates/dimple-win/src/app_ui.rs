//! Self-drawn client areas for the main window's global-tab pages.
//!
//! The main window keeps a standard caption and paints its complete client
//! area into an opaque BGRA8 bitmap. GDI draws cards, icons and text on a 4x
//! supersampled DIB; this module box-filters it back to the client resolution
//! (ADR-0008). The home, hotkey and settings pages share one fixed-size window
//! and a persistent header tab bar, switching only their painted content
//! (ADR-0009, ADR-0010). Layouts use DIP coordinates converted with the
//! window DPI.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;

use dimple_core::{Bitmap, PointI, RectI};
use windows::Win32::Foundation::{COLORREF, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, BS_SOLID, CLIP_DEFAULT_PRECIS, CreateDIBSection, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK, DeleteObject,
    DrawTextW, Ellipse, ExtCreatePen, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, GdiAlphaBlend,
    GdiFlush, GetStockObject, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN, IntersectClipRect, LOGBRUSH,
    NULL_BRUSH, NULL_PEN, OUT_DEFAULT_PRECIS, PS_ENDCAP_ROUND, PS_GEOMETRIC, PS_JOIN_ROUND,
    PS_SOLID, Polyline, RestoreDC, RoundRect, SaveDC, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::core::PCWSTR;

use crate::error::{WinError, WinResultExt};
use crate::gdi::{MemoryDc, OwnedBitmap, ScreenDc, SelectedBitmapGuard};
use crate::theme::Theme;
use crate::util::wide_string;

const SS: i32 = 4;
/// Horizontal breathing room reserved on both sides of every pill-button
/// label. Button text must never be allowed to touch or overhang its rounded
/// edges (ADR-0072).
const BUTTON_LABEL_PADDING_DIP: f32 = 6.0;
/// Short symbol buttons (`-` / `+`) use wider padding so a one-glyph label
/// still forms a comfortable hit target without a fixed width.
const SYMBOL_BUTTON_PADDING_DIP: f32 = 11.0;

/// Window width (ADR-0047): phone-style grouped cards with a large page title
/// and a segmented page switcher.
pub const MAIN_CLIENT_WIDTH_DIP: i32 = 400;
/// Shared height (ADR-0048): header (102) + four grouped settings sections
/// (102–462) + 18 DIP bottom margin. The shortcut reference and reminders use
/// native system dialogs instead of inline strips.
pub const MAIN_CLIENT_HEIGHT_DIP: i32 = 580;
pub const SETTINGS_CLIENT_WIDTH_DIP: i32 = MAIN_CLIENT_WIDTH_DIP;
pub const SETTINGS_CLIENT_HEIGHT_DIP: i32 = MAIN_CLIENT_HEIGHT_DIP;
/// Inner padding of a list row (tile start offset).
const CARD_PADDING_DIP: i32 = 14;
/// Right inset of a row's trailing control.
const CARD_CONTROL_INSET_DIP: i32 = 14;
/// Gap between the row tile and its text block, and between text and control.
const CARD_LABEL_GAP_DIP: i32 = 12;
/// Page side margin (single source for every page).
const CONTENT_MARGIN_DIP: i32 = 16;
/// Shared footer button geometry: phone-style pill buttons.
const FOOTER_BUTTON_HEIGHT_DIP: i32 = 36;
/// Distance from the window bottom to the footer buttons.
const FOOTER_BOTTOM_DIP: i32 = 10;
/// Row metrics: hotkey rows, the home hero row and settings rows.
const ROW_HEIGHT_DIP: i32 = 48;
const HOME_ROW_HEIGHT_DIP: i32 = 72;
const SETTINGS_ROW_HEIGHT_DIP: i32 = 48;
/// Hotkey-page cards grouped by purpose, matching the settings-page visual
/// grammar (ADR-0068). Ranges index the six fixed hotkey rows in order.
const HOTKEY_GROUP_COUNT: usize = 4;
const HOTKEY_GROUP_GAP_DIP: i32 = 8;
const HOTKEY_GROUP_RANGES: [(usize, usize); HOTKEY_GROUP_COUNT] = [(0, 1), (1, 3), (3, 5), (5, 6)];
/// Number of newest copy-history entries shown on the home page (ADR-0067).
pub const HOME_RECENT_COUNT: usize = 3;
const HOME_SECTION_GAP_DIP: i32 = 14;
const HOME_SECTION_HEIGHT_DIP: i32 = 18;
const HOME_SECTION_BODY_GAP_DIP: i32 = 6;
const HOME_SECTION_INSET_DIP: i32 = 8;
const HOME_QUICK_ROW_HEIGHT_DIP: i32 = 52;
const HOME_RECENT_ROW_HEIGHT_DIP: i32 = 48;
const HOME_RECENT_EMPTY_HEIGHT_DIP: i32 = 84;
const HOME_QUICK_HOTKEY_WIDTH_DIP: i32 = 112;
const HOME_QUICK_HOTKEY_HEIGHT_DIP: i32 = 28;
/// Gap between settings section cards.
const SETTINGS_GROUP_GAP_DIP: i32 = 8;
/// Number of settings rows and section cards (ADR-0053, ADR-0070).
const SETTINGS_ROW_COUNT: usize = 14;
const SETTINGS_GROUP_COUNT: usize = 5;
/// Bottom margin below the last settings card when fully scrolled.
const SETTINGS_BOTTOM_MARGIN_DIP: i32 = 18;
/// Visible gap between the settings scroll viewport and the fixed footer.
const SETTINGS_FOOTER_GAP_DIP: i32 = 12;
/// Row ranges of the five settings section cards (index ranges into the
/// fourteen settings rows, ordered by category): startup (0–2), screenshot and
/// annotation (2–6), pin and history (6–11), window/notifications (11–13),
/// update (13–14).
const SETTINGS_GROUP_RANGES: [(usize, usize); SETTINGS_GROUP_COUNT] =
    [(0, 2), (2, 6), (6, 11), (11, 13), (13, 14)];
/// Scrollbar geometry and wheel step for the scrollable settings page.
const SCROLLBAR_WIDTH_DIP: i32 = 4;
const SCROLLBAR_MIN_THUMB_DIP: i32 = 24;
/// Scroll distance per mouse-wheel notch on the settings page (ADR-0053).
pub const SETTINGS_SCROLL_STEP_DIP: i32 = 64;
const ROW_TILE_DIP: i32 = 30;
const HOME_TILE_DIP: i32 = 36;
/// Phone-style grouped card corner radius.
const ROW_RADIUS_DIP: f32 = 20.0;
const TILE_RADIUS_DIP: f32 = 9.0;
const SWITCH_WIDTH_DIP: i32 = 42;
const SWITCH_HEIGHT_DIP: i32 = 26;
const KEYCAP_WIDTH_DIP: i32 = 132;
const KEYCAP_HEIGHT_DIP: i32 = 32;
/// First content row: directly below the header.
const CONTENT_TOP_DIP: i32 = HEADER_HEIGHT_DIP;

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
    tab_track_bg: COLORREF,
    switch_off: COLORREF,
    switch_off_hover: COLORREF,
    switch_knob: COLORREF,
    selection_bg: COLORREF,
    preview_bg: COLORREF,
    text_disabled: COLORREF,
}

impl Palette {
    const LIGHT: Self = Self {
        bg: rgb(0xF2, 0xF3, 0xF6),
        card_bg: rgb(0xFF, 0xFF, 0xFF),
        card_border: rgb(0xFF, 0xFF, 0xFF),
        text_primary: rgb(0x14, 0x16, 0x1A),
        text_secondary: rgb(0x6A, 0x72, 0x7E),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        accent_text: rgb(0x1D, 0x5F, 0xD6),
        focus_ring: rgb(0x93, 0xBC, 0xFA),
        button_bg: rgb(0xE7, 0xE9, 0xEE),
        button_border: rgb(0xE7, 0xE9, 0xEE),
        button_hover_bg: rgb(0xDD, 0xE1, 0xE8),
        button_hover_border: rgb(0xDD, 0xE1, 0xE8),
        button_pressed_bg: rgb(0xD2, 0xD7, 0xE0),
        row_hover_bg: rgb(0xF3, 0xF4, 0xF7),
        row_pressed_bg: rgb(0xEB, 0xED, 0xF2),
        danger: rgb(0xB4, 0x23, 0x18),
        danger_soft: rgb(0xFD, 0xF1, 0xEF),
        danger_pressed: rgb(0xFA, 0xE3, 0xDF),
        divider: rgb(0xEC, 0xEE, 0xF2),
        checkbox_border: rgb(0xC2, 0xC9, 0xD3),
        checkbox_hover_border: rgb(0x9C, 0xB7, 0xDC),
        warning_icon: rgb(0xD9, 0x77, 0x06),
        warning_text: rgb(0xB4, 0x53, 0x09),
        status_dot: rgb(0x2F, 0x7C, 0xF6),
        white: rgb(0xFF, 0xFF, 0xFF),
        recording_caption: rgb(0xE3, 0xEE, 0xFF),
        recording_value: rgb(0xFF, 0xFF, 0xFF),
        key_normal_caption: rgb(0x86, 0x8E, 0x99),
        key_normal_bg: rgb(0xF4, 0xF5, 0xF8),
        key_hover_bg: rgb(0xEC, 0xEE, 0xF3),
        key_pressed_bg: rgb(0xE2, 0xE5, 0xEB),
        key_normal_border: rgb(0xE4, 0xE7, 0xED),
        key_hover_border: rgb(0xC7, 0xD0, 0xDC),
        strip_bg: rgb(0xE9, 0xEB, 0xF0),
        tab_track_bg: rgb(0xE4, 0xE7, 0xEC),
        switch_off: rgb(0xD3, 0xD8, 0xE0),
        switch_off_hover: rgb(0xC3, 0xCA, 0xD5),
        switch_knob: rgb(0xFF, 0xFF, 0xFF),
        selection_bg: rgb(0xE7, 0xF0, 0xFE),
        preview_bg: rgb(0xF1, 0xF3, 0xF6),
        text_disabled: rgb(0x9A, 0xA2, 0xAD),
    };

    const DARK: Self = Self {
        bg: rgb(0x0C, 0x0D, 0x0F),
        card_bg: rgb(0x1C, 0x1D, 0x21),
        card_border: rgb(0x1C, 0x1D, 0x21),
        text_primary: rgb(0xF6, 0xF7, 0xF9),
        text_secondary: rgb(0xA0, 0xA6, 0xB0),
        accent: rgb(0x2F, 0x7C, 0xF6),
        accent_hover: rgb(0x43, 0x8B, 0xFA),
        accent_pressed: rgb(0x25, 0x68, 0xD8),
        accent_text: rgb(0x86, 0xB9, 0xFF),
        focus_ring: rgb(0x5B, 0x86, 0xCC),
        button_bg: rgb(0x29, 0x2B, 0x31),
        button_border: rgb(0x29, 0x2B, 0x31),
        button_hover_bg: rgb(0x34, 0x37, 0x3E),
        button_hover_border: rgb(0x34, 0x37, 0x3E),
        button_pressed_bg: rgb(0x3D, 0x41, 0x4A),
        row_hover_bg: rgb(0x26, 0x28, 0x2D),
        row_pressed_bg: rgb(0x2E, 0x31, 0x38),
        danger: rgb(0xF9, 0x70, 0x66),
        danger_soft: rgb(0x3A, 0x20, 0x20),
        danger_pressed: rgb(0x4A, 0x26, 0x26),
        divider: rgb(0x2A, 0x2C, 0x32),
        checkbox_border: rgb(0x3F, 0x44, 0x4D),
        checkbox_hover_border: rgb(0x6E, 0x8F, 0xC0),
        warning_icon: rgb(0xF0, 0xA4, 0x3A),
        warning_text: rgb(0xF2, 0xB4, 0x5C),
        status_dot: rgb(0x2F, 0x7C, 0xF6),
        white: rgb(0xFF, 0xFF, 0xFF),
        recording_caption: rgb(0xE3, 0xEE, 0xFF),
        recording_value: rgb(0xFF, 0xFF, 0xFF),
        key_normal_caption: rgb(0x8E, 0x96, 0xA3),
        key_normal_bg: rgb(0x24, 0x26, 0x2B),
        key_hover_bg: rgb(0x2C, 0x2F, 0x36),
        key_pressed_bg: rgb(0x34, 0x38, 0x40),
        key_normal_border: rgb(0x2F, 0x32, 0x38),
        key_hover_border: rgb(0x4A, 0x51, 0x5C),
        strip_bg: rgb(0x1C, 0x1D, 0x21),
        tab_track_bg: rgb(0x1C, 0x1D, 0x21),
        switch_off: rgb(0x3A, 0x3E, 0x46),
        switch_off_hover: rgb(0x47, 0x4C, 0x56),
        switch_knob: rgb(0xFF, 0xFF, 0xFF),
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
    PinClipboard,
    OpenHistory,
    OpenRecent(usize),
}

impl MainAction {
    pub const ALL: [MainAction; 6] = [
        MainAction::StartCapture,
        MainAction::PinClipboard,
        MainAction::OpenHistory,
        MainAction::OpenRecent(0),
        MainAction::OpenRecent(1),
        MainAction::OpenRecent(2),
    ];
}

/// One copy-history entry rendered on the home page (ADR-0067, ADR-0077).
/// Text entries carry their stored one-line summary; image entries carry a
/// lazily decoded thumbnail when available and metadata while it loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecentCopyKind {
    Image,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentCopyView {
    pub kind: RecentCopyKind,
    pub title: String,
    /// Secondary metadata line (type/count or PNG size).
    pub subtitle: String,
    pub thumbnail: Option<Arc<Bitmap>>,
}

#[derive(Clone, Copy, Debug)]
pub struct MainLayout {
    pub start: RectI,
    pub hero_title: RectI,
    hero: RectI,
    pub quick_label: RectI,
    pub quick_card: RectI,
    pub quick_pin: RectI,
    pub quick_history: RectI,
    pub recent_label: RectI,
    pub recent_card: RectI,
    pub recent_rows: [RectI; HOME_RECENT_COUNT],
}

impl MainLayout {
    pub fn rect(&self, action: MainAction) -> RectI {
        match action {
            MainAction::StartCapture => self.start,
            MainAction::PinClipboard => self.quick_pin,
            MainAction::OpenHistory => self.quick_history,
            MainAction::OpenRecent(index) => self
                .recent_rows
                .get(index)
                .copied()
                .unwrap_or(RectI::default()),
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<MainAction> {
        self.hit_test_with_recent(point, HOME_RECENT_COUNT)
    }

    /// Hit-tests only the recent rows that currently exist, so an empty slot
    /// never behaves like a clickable control.
    pub fn hit_test_with_recent(&self, point: PointI, recent_count: usize) -> Option<MainAction> {
        MainAction::ALL.into_iter().find(|action| {
            let available = match action {
                MainAction::OpenRecent(index) => *index < recent_count.min(HOME_RECENT_COUNT),
                _ => true,
            };
            available && self.rect(*action).contains_point(point)
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MainWindowSurface<'a> {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub theme: Theme,
    pub header: HeaderSurface,
    pub hovered: Option<MainAction>,
    pub pressed: Option<MainAction>,
    pub focused: Option<MainAction>,
    pub quick_pin_hotkey: &'a str,
    pub quick_history_hotkey: &'a str,
    pub recent_copies: &'a [RecentCopyView],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyControl {
    Hotkey,
    PinHotkey,
    HistoryHotkey,
    ToggleMainHotkey,
    ClosePinsHotkey,
    /// Opens the settings page (ADR-0053).
    OpenSettingsHotkey,
    /// Opens the native shortcut-reference dialog (ADR-0045, ADR-0048).
    ShowShortcuts,
    /// Resets all six global hotkeys to their default chords (ADR-0048, ADR-0053).
    RestoreDefaults,
}

impl HotkeyControl {
    pub const TAB_ORDER: [HotkeyControl; 8] = [
        HotkeyControl::Hotkey,
        HotkeyControl::PinHotkey,
        HotkeyControl::HistoryHotkey,
        HotkeyControl::ToggleMainHotkey,
        HotkeyControl::ClosePinsHotkey,
        HotkeyControl::OpenSettingsHotkey,
        HotkeyControl::ShowShortcuts,
        HotkeyControl::RestoreDefaults,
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
    pub open_settings_hotkey: RectI,
    pub open_settings_hotkey_title: RectI,
    pub shortcuts: RectI,
    pub restore_defaults: RectI,
    pub group_cards: [RectI; HOTKEY_GROUP_COUNT],
    hotkey_cards: [RectI; 6],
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
            HotkeyControl::OpenSettingsHotkey => self.open_settings_hotkey,
            HotkeyControl::ShowShortcuts => self.shortcuts,
            HotkeyControl::RestoreDefaults => self.restore_defaults,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<HotkeyControl> {
        HotkeyControl::TAB_ORDER
            .into_iter()
            .find(|control| self.rect(*control).contains_point(point))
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
    pub hotkey_conflict: bool,
    pub pin_caption: &'a str,
    pub pin_value: &'a str,
    pub pin_recording: bool,
    pub pin_conflict: bool,
    pub history_caption: &'a str,
    pub history_value: &'a str,
    pub history_recording: bool,
    pub history_conflict: bool,
    pub toggle_main_caption: &'a str,
    pub toggle_main_value: &'a str,
    pub toggle_main_recording: bool,
    pub toggle_main_conflict: bool,
    pub close_pins_caption: &'a str,
    pub close_pins_value: &'a str,
    pub close_pins_recording: bool,
    pub close_pins_conflict: bool,
    pub open_settings_caption: &'a str,
    pub open_settings_value: &'a str,
    pub open_settings_recording: bool,
    pub open_settings_conflict: bool,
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
    AnnotationColorPrev,
    AnnotationColorNext,
    AnnotationWidthDecrease,
    AnnotationWidthIncrease,
    PinOpacityDecrease,
    PinOpacityIncrease,
    RecordHistory,
    HistoryStorageDecrease,
    HistoryStorageIncrease,
    HistoryRetentionDecrease,
    HistoryRetentionIncrease,
    ClipboardOnlyMode,
    Update,
    AutoUpdate,
    /// Opens the self-drawn About popup (ADR-0082).
    About,
    /// Resets all settings-page values to defaults without changing hotkeys (ADR-0063).
    RestoreDefaults,
}

impl SettingsControl {
    pub const TAB_ORDER: [SettingsControl; 23] = [
        SettingsControl::Autostart,
        SettingsControl::AutoUpdate,
        SettingsControl::HideUi,
        SettingsControl::LoupeZoomDecrease,
        SettingsControl::LoupeZoomIncrease,
        SettingsControl::AnnotationColorPrev,
        SettingsControl::AnnotationColorNext,
        SettingsControl::AnnotationWidthDecrease,
        SettingsControl::AnnotationWidthIncrease,
        SettingsControl::PinOpacityDecrease,
        SettingsControl::PinOpacityIncrease,
        SettingsControl::RecordHistory,
        SettingsControl::HistoryStorageDecrease,
        SettingsControl::HistoryStorageIncrease,
        SettingsControl::HistoryRetentionDecrease,
        SettingsControl::HistoryRetentionIncrease,
        SettingsControl::ClipboardOnlyMode,
        SettingsControl::DisableNotifications,
        SettingsControl::ExitProgram,
        SettingsControl::ExitToTray,
        SettingsControl::Update,
        SettingsControl::About,
        SettingsControl::RestoreDefaults,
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
    pub annotation_color: RectI,
    pub annotation_color_prev: RectI,
    pub annotation_color_next: RectI,
    annotation_color_value: RectI,
    pub annotation_width: RectI,
    pub annotation_width_decrease: RectI,
    pub annotation_width_increase: RectI,
    annotation_width_value: RectI,
    pub pin_opacity: RectI,
    pub pin_opacity_decrease: RectI,
    pub pin_opacity_increase: RectI,
    pin_opacity_value: RectI,
    pub record_history: RectI,
    pub history_storage: RectI,
    pub history_storage_decrease: RectI,
    pub history_storage_increase: RectI,
    history_storage_value: RectI,
    pub history_retention: RectI,
    pub history_retention_decrease: RectI,
    pub history_retention_increase: RectI,
    history_retention_value: RectI,
    pub clipboard_only_mode: RectI,
    pub update: RectI,
    pub auto_update: RectI,
    pub about: RectI,
    pub restore_defaults: RectI,
    pub groups: [RectI; SETTINGS_GROUP_COUNT],
    /// Visible region below the header and above the fixed footer; rows
    /// scrolled outside are not hit.
    pub viewport: RectI,
    pub scroll_px: i32,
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
            SettingsControl::AnnotationColorPrev => self.annotation_color_prev,
            SettingsControl::AnnotationColorNext => self.annotation_color_next,
            SettingsControl::AnnotationWidthDecrease => self.annotation_width_decrease,
            SettingsControl::AnnotationWidthIncrease => self.annotation_width_increase,
            SettingsControl::PinOpacityDecrease => self.pin_opacity_decrease,
            SettingsControl::PinOpacityIncrease => self.pin_opacity_increase,
            SettingsControl::RecordHistory => self.record_history,
            SettingsControl::HistoryStorageDecrease => self.history_storage_decrease,
            SettingsControl::HistoryStorageIncrease => self.history_storage_increase,
            SettingsControl::HistoryRetentionDecrease => self.history_retention_decrease,
            SettingsControl::HistoryRetentionIncrease => self.history_retention_increase,
            SettingsControl::ClipboardOnlyMode => self.clipboard_only_mode,
            SettingsControl::Update => self.update,
            SettingsControl::AutoUpdate => self.auto_update,
            SettingsControl::About => self.about,
            SettingsControl::RestoreDefaults => self.restore_defaults,
        }
    }

    pub fn hit_test(&self, point: PointI) -> Option<SettingsControl> {
        if self.restore_defaults.contains_point(point) {
            return Some(SettingsControl::RestoreDefaults);
        }
        if self.about.contains_point(point) {
            return Some(SettingsControl::About);
        }
        if !self.viewport.contains_point(point) {
            return None;
        }
        SettingsControl::TAB_ORDER
            .into_iter()
            .filter(|control| {
                !matches!(
                    control,
                    SettingsControl::RestoreDefaults | SettingsControl::About
                )
            })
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
    /// Vertical scroll offset in physical pixels (ADR-0053).
    pub scroll_px: i32,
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
    /// Default annotation color shown as a swatch (`0xAARRGGBB`).
    pub annotation_color: u32,
    /// Default annotation stroke width label, e.g. `3 px`.
    pub annotation_width_label: &'a str,
    pub annotation_width_decrease_enabled: bool,
    pub annotation_width_increase_enabled: bool,
    /// Default pin opacity label, e.g. `100%`.
    pub pin_opacity_label: &'a str,
    pub pin_opacity_decrease_enabled: bool,
    pub pin_opacity_increase_enabled: bool,
    pub record_history: bool,
    pub history_storage_label: &'a str,
    pub history_storage_decrease_enabled: bool,
    pub history_storage_increase_enabled: bool,
    pub history_retention_label: &'a str,
    pub history_retention_decrease_enabled: bool,
    pub history_retention_increase_enabled: bool,
    pub clipboard_only_mode: bool,
    pub auto_update: bool,
    /// Version shown as the update row title, e.g. `当前版本 0.1.0`.
    pub update_title: &'a str,
    /// Label of the update action, e.g. `检查更新`, `下载 v0.2.0`,
    /// `下载 42%`, or `安装 v0.2.0`.
    pub update_label: &'a str,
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

const HOME_ORDER: [MainControl; 8] = [
    MainControl::Tab(MainTab::Home),
    MainControl::Tab(MainTab::Hotkey),
    MainControl::Tab(MainTab::Settings),
    MainControl::Window(WindowAction::HideToTray),
    MainControl::Window(WindowAction::Exit),
    MainControl::Home(MainAction::StartCapture),
    MainControl::Home(MainAction::PinClipboard),
    MainControl::Home(MainAction::OpenHistory),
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
    MainControl::Hotkey(HotkeyControl::ShowShortcuts),
    MainControl::Hotkey(HotkeyControl::RestoreDefaults),
];

const SETTINGS_ORDER: [MainControl; 28] = [
    MainControl::Tab(MainTab::Home),
    MainControl::Tab(MainTab::Hotkey),
    MainControl::Tab(MainTab::Settings),
    MainControl::Window(WindowAction::HideToTray),
    MainControl::Window(WindowAction::Exit),
    MainControl::Setting(SettingsControl::Autostart),
    MainControl::Setting(SettingsControl::AutoUpdate),
    MainControl::Setting(SettingsControl::HideUi),
    MainControl::Setting(SettingsControl::LoupeZoomDecrease),
    MainControl::Setting(SettingsControl::LoupeZoomIncrease),
    MainControl::Setting(SettingsControl::AnnotationColorPrev),
    MainControl::Setting(SettingsControl::AnnotationColorNext),
    MainControl::Setting(SettingsControl::AnnotationWidthDecrease),
    MainControl::Setting(SettingsControl::AnnotationWidthIncrease),
    MainControl::Setting(SettingsControl::PinOpacityDecrease),
    MainControl::Setting(SettingsControl::PinOpacityIncrease),
    MainControl::Setting(SettingsControl::RecordHistory),
    MainControl::Setting(SettingsControl::HistoryStorageDecrease),
    MainControl::Setting(SettingsControl::HistoryStorageIncrease),
    MainControl::Setting(SettingsControl::HistoryRetentionDecrease),
    MainControl::Setting(SettingsControl::HistoryRetentionIncrease),
    MainControl::Setting(SettingsControl::ClipboardOnlyMode),
    MainControl::Setting(SettingsControl::DisableNotifications),
    MainControl::Setting(SettingsControl::ExitProgram),
    MainControl::Setting(SettingsControl::ExitToTray),
    MainControl::Setting(SettingsControl::Update),
    MainControl::Setting(SettingsControl::About),
    MainControl::Setting(SettingsControl::RestoreDefaults),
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

pub fn main_layout(width: u32, _height: u32, dpi: u32) -> MainLayout {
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
    let start_width = dip_px(fit_content_button_width_dip("开始截图", dpi), dpi);
    let start_height = dip_px(32, dpi);
    let start_right = (hero.right - dip_px(CARD_LABEL_GAP_DIP, dpi)).max(title_left);
    let start_left = (start_right - start_width).max(title_left);
    let hero_title = RectI::new(
        title_left,
        hero.top + dip_px(10, dpi),
        (start_left - label_gap).max(title_left),
        hero.bottom - dip_px(10, dpi),
    );
    let start_top = hero.top + (hero.height() - start_height).max(0) / 2;
    let start = RectI::new(
        start_left,
        start_top,
        start_left + start_width,
        start_top + start_height,
    );
    let section_left = (left + dip_px(HOME_SECTION_INSET_DIP, dpi)).min(right);
    let quick_label_top = hero.bottom + dip_px(HOME_SECTION_GAP_DIP, dpi);
    let quick_label = RectI::new(
        section_left,
        quick_label_top,
        right,
        quick_label_top + dip_px(HOME_SECTION_HEIGHT_DIP, dpi),
    );
    let quick_top = quick_label.bottom + dip_px(HOME_SECTION_BODY_GAP_DIP, dpi);
    let quick_row_height = dip_px(HOME_QUICK_ROW_HEIGHT_DIP, dpi);
    let quick_pin = RectI::new(left, quick_top, right, quick_top + quick_row_height);
    let quick_history = RectI::new(
        left,
        quick_pin.bottom,
        right,
        quick_pin.bottom + quick_row_height,
    );
    let quick_card = RectI::new(left, quick_top, right, quick_history.bottom);
    let recent_label_top = quick_card.bottom + dip_px(HOME_SECTION_GAP_DIP, dpi);
    let recent_label = RectI::new(
        section_left,
        recent_label_top,
        right,
        recent_label_top + dip_px(HOME_SECTION_HEIGHT_DIP, dpi),
    );
    let recent_top = recent_label.bottom + dip_px(HOME_SECTION_BODY_GAP_DIP, dpi);
    let recent_row_height = dip_px(HOME_RECENT_ROW_HEIGHT_DIP, dpi);
    let mut recent_rows = [RectI::new(left, recent_top, right, recent_top); HOME_RECENT_COUNT];
    for (index, row) in recent_rows.iter_mut().enumerate() {
        let top = recent_top + index as i32 * recent_row_height;
        *row = RectI::new(left, top, right, top + recent_row_height);
    }
    let recent_card = RectI::new(
        left,
        recent_top,
        right,
        recent_rows[HOME_RECENT_COUNT - 1].bottom,
    );

    MainLayout {
        start,
        hero_title,
        hero,
        quick_label,
        quick_card,
        quick_pin,
        quick_history,
        recent_label,
        recent_card,
        recent_rows,
    }
}

/// Height-fitted recent-copy card: fixed empty state or one 48-DIP row per
/// actual entry, never taller than the three-entry layout reservation.
fn home_recent_card_rect(layout: &MainLayout, recent_count: usize, dpi: u32) -> RectI {
    let count = recent_count.min(HOME_RECENT_COUNT);
    let bottom = if count == 0 {
        layout.recent_card.top + dip_px(HOME_RECENT_EMPTY_HEIGHT_DIP, dpi)
    } else {
        layout.recent_rows[count - 1].bottom
    };
    RectI::new(
        layout.recent_card.left,
        layout.recent_card.top,
        layout.recent_card.right,
        bottom,
    )
}

fn footer_top(height: u32, dpi: u32) -> i32 {
    let height_i = i32::try_from(height).unwrap_or(0).max(0);
    (height_i - dip_px(FOOTER_BOTTOM_DIP, dpi) - dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi)).max(0)
}

pub fn hotkey_layout(width: u32, height: u32, dpi: u32) -> HotkeyLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let row_top = dip_px(CONTENT_TOP_DIP, dpi);
    let row_height = dip_px(ROW_HEIGHT_DIP, dpi);
    let padding = dip_px(CARD_PADDING_DIP, dpi);
    let tile = dip_px(ROW_TILE_DIP, dpi);
    let label_gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    let keycap_width = dip_px(KEYCAP_WIDTH_DIP, dpi);
    let keycap_height = dip_px(KEYCAP_HEIGHT_DIP, dpi);
    let mut cards = [RectI::new(left, row_top, left, row_top); 6];
    let mut keys = [RectI::new(left, row_top, left, row_top); 6];
    let mut titles = [RectI::new(left, row_top, left, row_top); 6];
    let mut group_cards = [RectI::new(left, row_top, left, row_top); HOTKEY_GROUP_COUNT];
    let mut top = row_top;
    let group_gap = dip_px(HOTKEY_GROUP_GAP_DIP, dpi);
    for (group_index, (start, end)) in HOTKEY_GROUP_RANGES.into_iter().enumerate() {
        if group_index > 0 {
            top += group_gap;
        }
        let group_top = top;
        for index in start..end {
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
            top += row_height;
        }
        group_cards[group_index] = RectI::new(left, group_top, right, top);
    }
    let [
        hotkey,
        pin_hotkey,
        history_hotkey,
        toggle_main_hotkey,
        close_pins_hotkey,
        open_settings_hotkey,
    ] = keys;
    let [
        hotkey_title,
        pin_hotkey_title,
        history_hotkey_title,
        toggle_main_hotkey_title,
        close_pins_hotkey_title,
        open_settings_hotkey_title,
    ] = titles;
    let footer_top = footer_top(height, dpi);
    let button_height = dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi);
    // Footer entries (ADR-0048): native shortcut reference on the left,
    // restore-defaults on the right.
    let shortcuts = RectI::new(
        left,
        footer_top,
        left + dip_px(fit_content_button_width_dip("快捷键一览", dpi), dpi),
        footer_top + button_height,
    );
    let restore_defaults = RectI::new(
        (right - dip_px(fit_content_button_width_dip("恢复默认", dpi), dpi)).max(left),
        footer_top,
        right,
        footer_top + button_height,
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
        open_settings_hotkey,
        open_settings_hotkey_title,
        shortcuts,
        restore_defaults,
        group_cards,
        hotkey_cards: cards,
    }
}

/// Maximum vertical scroll offset of the settings content at `dpi` (ADR-0053,
/// ADR-0063). The scrollable viewport stops above the fixed footer so the
/// restore-defaults button stays visible.
pub fn settings_max_scroll_px(dpi: u32) -> i32 {
    let dpi = dpi.max(96);
    let content_height = CONTENT_TOP_DIP
        + SETTINGS_ROW_COUNT as i32 * SETTINGS_ROW_HEIGHT_DIP
        + (SETTINGS_GROUP_COUNT as i32 - 1) * SETTINGS_GROUP_GAP_DIP
        + SETTINGS_BOTTOM_MARGIN_DIP;
    let viewport_bottom_height = MAIN_CLIENT_HEIGHT_DIP
        - FOOTER_BOTTOM_DIP
        - FOOTER_BUTTON_HEIGHT_DIP
        - SETTINGS_FOOTER_GAP_DIP;
    (dip_px(content_height, dpi) - dip_px(viewport_bottom_height, dpi)).max(0)
}

pub fn settings_layout(width: u32, height: u32, dpi: u32, scroll_px: i32) -> SettingsLayout {
    let dpi = dpi.max(96);
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let scroll_px = scroll_px.clamp(0, settings_max_scroll_px(dpi));
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let left = margin;
    let right = (width_i - margin).max(left);
    let viewport_top = dip_px(CONTENT_TOP_DIP, dpi);
    let row_top = viewport_top - scroll_px;
    let row_height = dip_px(SETTINGS_ROW_HEIGHT_DIP, dpi);
    let group_gap = dip_px(SETTINGS_GROUP_GAP_DIP, dpi);
    let control_inset = dip_px(CARD_CONTROL_INSET_DIP, dpi);
    let mut rows = [RectI::new(left, row_top, right, row_top); SETTINGS_ROW_COUNT];
    let mut groups = [RectI::new(left, row_top, right, row_top); SETTINGS_GROUP_COUNT];
    let mut top = row_top;
    for (group_index, (start, end)) in SETTINGS_GROUP_RANGES.into_iter().enumerate() {
        if group_index > 0 {
            top += group_gap;
        }
        let group_top = top;
        for row in &mut rows[start..end] {
            *row = RectI::new(left, top, right, top + row_height);
            top += row_height;
        }
        groups[group_index] = RectI::new(left, group_top, right, top);
    }
    // Rows are ordered by setting category: startup, screenshot/annotation,
    // pin/history, window/notifications, update (ADR-0053).
    let [
        autostart,
        auto_update,
        hide_ui,
        loupe_zoom,
        annotation_color,
        annotation_width,
        pin_opacity,
        record_history,
        history_storage,
        history_retention,
        clipboard_only_mode,
        disable_notifications,
        exit_action,
        update,
    ] = rows;

    // Exit-button behavior: two side-by-side pill choices on the right.
    let option_height = dip_px(30, dpi);
    let option_top = exit_action.top + (row_height - option_height).max(0) / 2;
    let option_gap = dip_px(4, dpi);
    let option_right = (exit_action.right - control_inset).max(exit_action.left);
    let exit_tray_width = dip_px(fit_content_button_width_dip("系统托盘", dpi), dpi);
    let exit_program_width = dip_px(fit_content_button_width_dip("主程序", dpi), dpi);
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

    let stepper = |row: RectI| -> (RectI, RectI, RectI) {
        let step_height = dip_px(28, dpi);
        let step_top = row.top + (row_height - step_height).max(0) / 2;
        let decrease_width = dip_px(symbol_button_width_dip("-", dpi), dpi);
        let increase_width = dip_px(symbol_button_width_dip("+", dpi), dpi);
        let step_value_width = dip_px(40, dpi);
        let step_gap = dip_px(3, dpi);
        let step_right = (row.right - control_inset).max(row.left);
        let increase = RectI::new(
            (step_right - increase_width).max(row.left),
            step_top,
            step_right,
            step_top + step_height,
        );
        let value = RectI::new(
            (increase.left - step_gap - step_value_width).max(row.left),
            step_top,
            (increase.left - step_gap).max(row.left),
            step_top + step_height,
        );
        let decrease = RectI::new(
            (value.left - step_gap - decrease_width).max(row.left),
            step_top,
            (value.left - step_gap).max(row.left),
            step_top + step_height,
        );
        (decrease, value, increase)
    };
    let (loupe_zoom_decrease, loupe_zoom_value, loupe_zoom_increase) = stepper(loupe_zoom);
    let (annotation_color_prev, annotation_color_value, annotation_color_next) =
        stepper(annotation_color);
    let (annotation_width_decrease, annotation_width_value, annotation_width_increase) =
        stepper(annotation_width);
    let (pin_opacity_decrease, pin_opacity_value, pin_opacity_increase) = stepper(pin_opacity);
    let (history_storage_decrease, history_storage_value, history_storage_increase) =
        stepper(history_storage);
    let (history_retention_decrease, history_retention_value, history_retention_increase) =
        stepper(history_retention);

    let footer_button_top = footer_top(height, dpi);
    let footer_button_height = dip_px(FOOTER_BUTTON_HEIGHT_DIP, dpi);
    let about_width = dip_px(fit_content_button_width_dip("关于", dpi), dpi);
    let about = RectI::new(
        left,
        footer_button_top,
        (left + about_width).min(right),
        footer_button_top + footer_button_height,
    );
    let restore_defaults = RectI::new(
        (right - dip_px(fit_content_button_width_dip("恢复默认", dpi), dpi)).max(left),
        footer_button_top,
        right,
        footer_button_top + footer_button_height,
    );
    let viewport_bottom =
        (footer_button_top - dip_px(SETTINGS_FOOTER_GAP_DIP, dpi)).max(viewport_top);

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
        annotation_color,
        annotation_color_prev,
        annotation_color_next,
        annotation_color_value,
        annotation_width,
        annotation_width_decrease,
        annotation_width_increase,
        annotation_width_value,
        pin_opacity,
        pin_opacity_decrease,
        pin_opacity_increase,
        pin_opacity_value,
        record_history,
        history_storage,
        history_storage_decrease,
        history_storage_value,
        history_storage_increase,
        history_retention,
        history_retention_decrease,
        history_retention_value,
        history_retention_increase,
        clipboard_only_mode,
        update,
        auto_update,
        about,
        restore_defaults,
        groups,
        viewport: RectI::new(0, viewport_top, width_i, viewport_bottom),
        scroll_px,
    }
}

fn warning_status(text: &str) -> bool {
    ["失败", "无法", "不可用", "无效", "错误", "已回滚", "未覆盖"]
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

struct OwnedFont(HFONT, i32, i32);

impl Drop for OwnedFont {
    fn drop(&mut self) {
        // SAFETY: The font is owned here and is not selected into a DC.
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

struct TextCommand {
    text: String,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    height_px: i32,
    weight: i32,
    color: COLORREF,
    format: u32,
    clip: Option<RectI>,
}

thread_local! {
    static DEFERRED_TEXT_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_TEXT_CLIP: Cell<Option<RectI>> = const { Cell::new(None) };
    static DEFERRED_TEXT_COMMANDS: RefCell<Vec<TextCommand>> = const { RefCell::new(Vec::new()) };
}

struct DeferredTextScope {
    finished: bool,
}

impl DeferredTextScope {
    fn start() -> Self {
        DEFERRED_TEXT_ACTIVE.with(|active| active.set(true));
        DEFERRED_TEXT_CLIP.with(|clip| clip.set(None));
        DEFERRED_TEXT_COMMANDS.with(|commands| commands.borrow_mut().clear());
        Self { finished: false }
    }

    fn finish(mut self, bitmap: &mut Bitmap) -> Result<(), WinError> {
        self.finished = true;
        DEFERRED_TEXT_ACTIVE.with(|active| active.set(false));
        DEFERRED_TEXT_CLIP.with(|clip| clip.set(None));
        let commands =
            DEFERRED_TEXT_COMMANDS.with(|commands| std::mem::take(&mut *commands.borrow_mut()));
        flush_deferred_text(bitmap, &commands)
    }
}

impl Drop for DeferredTextScope {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        DEFERRED_TEXT_ACTIVE.with(|active| active.set(false));
        DEFERRED_TEXT_CLIP.with(|clip| clip.set(None));
        DEFERRED_TEXT_COMMANDS.with(|commands| commands.borrow_mut().clear());
    }
}

struct DeferredClipGuard {
    previous: Option<RectI>,
}

fn deferred_text_clip(clip: Option<RectI>) -> DeferredClipGuard {
    let previous = DEFERRED_TEXT_CLIP.with(|cell| cell.replace(clip));
    DeferredClipGuard { previous }
}

impl Drop for DeferredClipGuard {
    fn drop(&mut self) {
        DEFERRED_TEXT_CLIP.with(|cell| cell.set(self.previous));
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
    page_title: OwnedFont,
    tab: OwnedFont,
    hero_title: OwnedFont,
    row_title: OwnedFont,
    row_sub: OwnedFont,
    label: OwnedFont,
    heading: OwnedFont,
    status: OwnedFont,
    caption: OwnedFont,
    keycap: OwnedFont,
    section: OwnedFont,
}

impl Fonts {
    fn new(unit: f32) -> Result<Self, WinError> {
        Ok(Self {
            page_title: create_font(24.0, FW_SEMIBOLD, unit)?,
            tab: create_font(13.0, FW_SEMIBOLD, unit)?,
            hero_title: create_font(16.0, FW_SEMIBOLD, unit)?,
            row_title: create_font(14.0, FW_SEMIBOLD, unit)?,
            row_sub: create_font(11.0, FW_NORMAL, unit)?,
            label: create_font(13.0, FW_SEMIBOLD, unit)?,
            heading: create_font(18.0, FW_SEMIBOLD, unit)?,
            status: create_font(11.5, FW_NORMAL, unit)?,
            caption: create_font(10.5, FW_SEMIBOLD, unit)?,
            keycap: create_font(13.0, FW_SEMIBOLD, unit)?,
            section: create_font(12.0, FW_SEMIBOLD, unit)?,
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
    Ok(OwnedFont(font, height, weight.0 as i32))
}

fn create_native_font(height_px: i32, weight: i32) -> Result<OwnedFont, WinError> {
    let face = wide_string("Microsoft YaHei UI");
    // SAFETY: The face name is NUL-terminated and outlives the call.
    let font = unsafe {
        CreateFontW(
            -height_px.max(8),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    };
    if is_invalid_gdi_handle(HGDIOBJ(font.0)) {
        return Err(WinError::last_os_error("CreateFontW(app ui native)"));
    }
    Ok(OwnedFont(font, height_px, weight))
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
        let dib = OwnedBitmap::from_raw(raw);
        if bits.is_null() {
            return Err(WinError::invalid("app ui DIB bits"));
        }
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

    fn raster_guard(&self) -> crate::raster::RasterGuard {
        crate::raster::RasterGuard::new(self.bits, self.ss_width, self.ss_height)
    }

    fn fill_solid_color(&mut self, color: COLORREF) {
        let pixel_count = (self.ss_width as usize).saturating_mul(self.ss_height as usize);
        let word = u32::from_le_bytes([
            (color.0 & 0xFF) as u8,
            ((color.0 >> 8) & 0xFF) as u8,
            ((color.0 >> 16) & 0xFF) as u8,
            255,
        ]);
        // SAFETY: The DIB owns exactly ss_width * ss_height 32-bit pixels and
        // no GDI drawing has started yet.
        let words = unsafe { std::slice::from_raw_parts_mut(self.bits.cast::<u32>(), pixel_count) };
        words.fill(word);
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
        let direct_backdrop =
            backdrop_bitmap.filter(|bitmap| bitmap.width() == width && bitmap.height() == height);
        let scaled_backdrop =
            backdrop_bitmap.filter(|bitmap| bitmap.width() != width || bitmap.height() != height);
        let dim = 255u32.saturating_sub(backdrop_alpha);
        let denominator = 255u32 * 255u32;
        let mut output = vec![0u8; width as usize * height as usize * 4];
        let dark = self.pixels();
        let light = white.pixels();

        if ss == 1 {
            // Common case after the supersample threshold change: one sample
            // per output pixel, avoiding sums and inner loops entirely.
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let index = (y * self.ss_width as usize + x) * 4;
                    let blue = u32::from(dark[index]);
                    let green = u32::from(dark[index + 1]);
                    let red = u32::from(dark[index + 2]);
                    let diff_b = u32::from(light[index].saturating_sub(dark[index]));
                    let diff_g = u32::from(light[index + 1].saturating_sub(dark[index + 1]));
                    let diff_r = u32::from(light[index + 2].saturating_sub(dark[index + 2]));
                    let coverage = 255 - ((diff_b + diff_g + diff_r + 1) / 3).min(255);
                    let out_index = (y * width as usize + x) * 4;
                    if let Some(backdrop) = direct_backdrop {
                        let backdrop_index = out_index;
                        let weight = dim * (255 - coverage);
                        let backdrop_pixels = backdrop.data();
                        let backdrop_b = u32::from(backdrop_pixels[backdrop_index]);
                        let backdrop_g = u32::from(backdrop_pixels[backdrop_index + 1]);
                        let backdrop_r = u32::from(backdrop_pixels[backdrop_index + 2]);
                        output[out_index] =
                            (blue + (backdrop_b * weight + denominator / 2) / denominator) as u8;
                        output[out_index + 1] =
                            (green + (backdrop_g * weight + denominator / 2) / denominator) as u8;
                        output[out_index + 2] =
                            (red + (backdrop_r * weight + denominator / 2) / denominator) as u8;
                        output[out_index + 3] = 255;
                    } else if let Some(backdrop) = scaled_backdrop {
                        let remaining = 255 - coverage;
                        let [backdrop_b, backdrop_g, backdrop_r] =
                            sample_backdrop_rgb(backdrop, x as u32, y as u32, width, height);
                        let dim = (255 - backdrop_alpha) as f32 / 255.0;
                        let background_weight = dim * remaining as f32 / 255.0;
                        output[out_index] =
                            quantize_rgb(blue as f32 + backdrop_b * background_weight);
                        output[out_index + 1] =
                            quantize_rgb(green as f32 + backdrop_g * background_weight);
                        output[out_index + 2] =
                            quantize_rgb(red as f32 + backdrop_r * background_weight);
                        output[out_index + 3] = 255;
                    } else {
                        let alpha =
                            (coverage + ((255 - coverage) * backdrop_alpha + 127) / 255) as u8;
                        output[out_index] = (blue as u8).min(alpha);
                        output[out_index + 1] = (green as u8).min(alpha);
                        output[out_index + 2] = (red as u8).min(alpha);
                        output[out_index + 3] = alpha;
                    }
                }
            }
            return output;
        }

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
                let out_index = (y * width as usize + x) * 4;
                if let Some(backdrop) = direct_backdrop {
                    let coverage = (sum_coverage + total / 2) / total;
                    let weight = dim * (255 - coverage);
                    let backdrop_pixels = backdrop.data();
                    let backdrop_b = u32::from(backdrop_pixels[out_index]);
                    let backdrop_g = u32::from(backdrop_pixels[out_index + 1]);
                    let backdrop_r = u32::from(backdrop_pixels[out_index + 2]);
                    output[out_index] =
                        (blue + (backdrop_b * weight + denominator / 2) / denominator) as u8;
                    output[out_index + 1] =
                        (green + (backdrop_g * weight + denominator / 2) / denominator) as u8;
                    output[out_index + 2] =
                        (red + (backdrop_r * weight + denominator / 2) / denominator) as u8;
                    output[out_index + 3] = 255;
                } else if let Some(backdrop) = scaled_backdrop {
                    let coverage = (sum_coverage + total / 2) / total;
                    let remaining = 255 - coverage;
                    let [backdrop_b, backdrop_g, backdrop_r] =
                        sample_backdrop_rgb(backdrop, x as u32, y as u32, width, height);
                    let dim = (255 - backdrop_alpha) as f32 / 255.0;
                    let background_weight = dim * remaining as f32 / 255.0;
                    output[out_index] = quantize_rgb(blue as f32 + backdrop_b * background_weight);
                    output[out_index + 1] =
                        quantize_rgb(green as f32 + backdrop_g * background_weight);
                    output[out_index + 2] =
                        quantize_rgb(red as f32 + backdrop_r * background_weight);
                    output[out_index + 3] = 255;
                } else {
                    let alpha = ((sum_alpha + total / 2) / total) as u8;
                    output[out_index] = (blue as u8).min(alpha);
                    output[out_index + 1] = (green as u8).min(alpha);
                    output[out_index + 2] = (red as u8).min(alpha);
                    output[out_index + 3] = alpha;
                }
            }
        }
        output
    }

    fn pixels(&self) -> &[u8] {
        // Flush batched GDI drawing before reading the DIB directly.
        // SAFETY: GdiFlush has no pointer preconditions and drains the calling
        // thread's batched GDI output.
        unsafe {
            let _ = GdiFlush();
        }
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
    if crate::raster::is_active() {
        crate::raster::fill_round_rect(left, top, right, bottom, radius, color);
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
    if crate::raster::is_active() {
        crate::raster::stroke_round_rect(left, top, right, bottom, radius, width_px, color);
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
    if crate::raster::is_active() {
        crate::raster::fill_rect(left, top, right, bottom, color);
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
    if crate::raster::is_active() {
        crate::raster::fill_ellipse(cx, cy, rx, ry, color);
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

fn single_center_vcenter_ellipsis() -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(
        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
    )
}

fn button_label_horizontal_bounds(left: i32, right: i32, unit: f32) -> (i32, i32) {
    let padding = (BUTTON_LABEL_PADDING_DIP * unit).round().max(1.0) as i32;
    let label_left = left.saturating_add(padding);
    let label_right = right.saturating_sub(padding).max(label_left);
    (label_left, label_right)
}

/// CSS-like `width: fit-content` for a single-line text button at `dpi`.
fn fit_content_button_width_dip(label: &str, dpi: u32) -> i32 {
    fit_content_button_width_with_padding_dip(label, dpi, BUTTON_LABEL_PADDING_DIP)
}

fn symbol_button_width_dip(label: &str, dpi: u32) -> i32 {
    fit_content_button_width_with_padding_dip(label, dpi, SYMBOL_BUTTON_PADDING_DIP)
}

fn fit_content_button_width_with_padding_dip(label: &str, dpi: u32, padding_dip: f32) -> i32 {
    type ButtonWidthCache = std::sync::Mutex<std::collections::HashMap<(String, u32, u32), i32>>;
    let dpi = dpi.max(96);
    static CACHE: std::sync::OnceLock<ButtonWidthCache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let key = (label.to_owned(), dpi, padding_dip.to_bits());
    if let Ok(cache) = cache.lock()
        && let Some(width) = cache.get(&key).copied()
    {
        return width;
    }
    let width = measure_button_label_width_dip(label, dpi, padding_dip).unwrap_or_else(|| {
        // Pure fallback if the OS refuses even a temporary measuring DC:
        // derive width from the current label's characters and label font size.
        const LABEL_FONT_SIZE_DIP: f32 = 13.0;
        let text_width: f32 = label
            .chars()
            .map(|ch| {
                if ch.is_ascii() {
                    LABEL_FONT_SIZE_DIP * 0.6
                } else {
                    LABEL_FONT_SIZE_DIP
                }
            })
            .sum();
        (text_width + 2.0 * padding_dip).ceil() as i32 + 1
    });
    if let Ok(mut cache) = cache.lock() {
        cache.insert(key, width);
    }
    width
}

fn measure_button_label_width_dip(label: &str, dpi: u32, padding_dip: f32) -> Option<i32> {
    // Measure at the same native resolution and font quality used by the
    // deferred text pass so ClearType-hinted labels are never clipped by a
    // button sized from the supersampled font metrics.
    let scale = dpi as f32 / 96.0;
    let height_px = (13.0 * scale).round().max(8.0) as i32;
    let screen = ScreenDc::new().ok()?;
    let memory = MemoryDc::new(screen.hdc).ok()?;
    let font = create_native_font(height_px, FW_SEMIBOLD.0 as i32).ok()?;
    let _selected =
        SelectedObject::select(memory.hdc, font.0.into(), "measure button label").ok()?;
    let format = DRAW_TEXT_FORMAT(
        windows::Win32::Graphics::Gdi::DT_CALCRECT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
    );
    let mut buffer: Vec<u16> = label.encode_utf16().collect();
    let mut bounds = RECT::default();
    // SAFETY: The selected font, memory DC, UTF-16 buffer and measurement
    // rectangle remain live for this call.
    unsafe {
        let _ = DrawTextW(memory.hdc, &mut buffer, &mut bounds, format);
    }
    let label_px = (bounds.right - bounds.left).max(0) as f32;
    let padding_px = padding_dip * scale;
    // Convert back to DIP and add one DIP of rounding headroom so the measured
    // label still fits after dip_px() rounds the button rectangle.
    Some(((label_px + 2.0 * padding_px) / scale).ceil() as i32 + 1)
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
    if DEFERRED_TEXT_ACTIVE.with(Cell::get) {
        let scale = render_scale().max(1);
        let height_px = ((font.1 as f32) / scale as f32).round().max(8.0) as i32;
        let command = TextCommand {
            text: text.to_owned(),
            left: scale_down_coord(left, scale),
            top: scale_down_coord(top, scale),
            right: scale_down_coord(right, scale),
            bottom: scale_down_coord(bottom, scale),
            height_px,
            weight: font.2,
            color,
            format: format.0,
            clip: DEFERRED_TEXT_CLIP.with(Cell::get),
        };
        DEFERRED_TEXT_COMMANDS.with(|commands| commands.borrow_mut().push(command));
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
    crate::raster::mark_gdi_dirty();
    Ok(())
}

fn scale_down_coord(value: i32, scale: i32) -> i32 {
    (value as f32 / scale as f32).round() as i32
}

fn flush_deferred_text(bitmap: &mut Bitmap, commands: &[TextCommand]) -> Result<(), WinError> {
    if commands.is_empty() {
        return Ok(());
    }
    let width =
        i32::try_from(bitmap.width()).map_err(|_| WinError::invalid("deferred text width"))?;
    let height =
        i32::try_from(bitmap.height()).map_err(|_| WinError::invalid("deferred text height"))?;
    let screen = ScreenDc::new()?;
    let memory = MemoryDc::new(screen.hdc)?;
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
    // SAFETY: `info` is valid and the returned DIB is owned below.
    let raw =
        unsafe { CreateDIBSection(Some(screen.hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .context("CreateDIBSection(deferred text)")?;
    let dib = OwnedBitmap::from_raw(raw);
    if bits.is_null() {
        return Err(WinError::invalid("deferred text DIB bits"));
    }
    let selection = SelectedBitmapGuard::select(memory.hdc, dib.raw)?;
    // SAFETY: Both buffers are tightly packed BGRA8 pixels of equal length.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bitmap.data().as_ptr(),
            bits.cast::<u8>(),
            bitmap.data().len(),
        );
    }
    let dc = memory.hdc;
    let mut fonts: HashMap<(i32, i32), OwnedFont> = HashMap::new();
    for command in commands {
        let key = (command.height_px, command.weight);
        if let std::collections::hash_map::Entry::Vacant(entry) = fonts.entry(key) {
            entry.insert(create_native_font(key.0, key.1)?);
        }
        let Some(font) = fonts.get(&key) else {
            continue;
        };
        let mut buffer: Vec<u16> = command.text.encode_utf16().collect();
        if buffer.is_empty() {
            continue;
        }
        // SAFETY: The DC is live; SaveDC/RestoreDC balance clip changes.
        let saved_dc = unsafe { SaveDC(dc) };
        if saved_dc != 0
            && let Some(clip) = command.clip
        {
            // SAFETY: `dc` is a live memory DC.
            unsafe {
                let _ = IntersectClipRect(dc, clip.left, clip.top, clip.right, clip.bottom);
            }
        }
        let mut rect = RECT {
            left: command.left,
            top: command.top,
            right: command.right,
            bottom: command.bottom,
        };
        {
            let _font_guard =
                SelectedObject::select(dc, font.0.into(), "SelectObject(native text)")?;
            // SAFETY: DC, font, buffer and rect are live.
            unsafe {
                let _ = SetTextColor(dc, command.color);
                let _ = SetBkMode(dc, TRANSPARENT);
                let _ = DrawTextW(dc, &mut buffer, &mut rect, DRAW_TEXT_FORMAT(command.format));
            }
        }
        if saved_dc != 0 {
            // SAFETY: Restores the state saved immediately above.
            unsafe {
                let _ = RestoreDC(dc, saved_dc);
            }
        }
    }
    // SAFETY: Drain GDI text drawing before reading the DIB directly.
    unsafe {
        let _ = GdiFlush();
    }
    let target = bitmap.data_mut();
    // SAFETY: `bits` owns width * height * 4 bytes, same as `target`.
    unsafe {
        std::ptr::copy_nonoverlapping(bits.cast::<u8>(), target.as_mut_ptr(), target.len());
    }
    for pixel in target.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    drop(selection);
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
        if crate::raster::is_active() {
            let raster_points: Vec<(i32, i32)> =
                mapped.iter().map(|point| (point.x, point.y)).collect();
            crate::raster::stroke_polyline(&raster_points, width, self.color);
            return Ok(());
        }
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
        if crate::raster::is_active() {
            let center = self.map(cx, cy);
            let r = (radius * self.scale).max(1.0);
            crate::raster::stroke_ellipse(
                center.x as f32,
                center.y as f32,
                r,
                r,
                width,
                self.color,
            );
            return Ok(());
        }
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
    let radius = (bottom - top) as f32 * 0.5;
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
    let (label_left, label_right) = button_label_horizontal_bounds(left, right, unit);
    draw_text_ss(
        dc,
        label,
        label_left,
        top,
        label_right,
        bottom,
        font,
        col!(white),
        single_center_vcenter_ellipsis(),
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
    let radius = (bottom - top) as f32 * 0.5;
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
    fill_round_rect_ss(dc, left, top, right, bottom, radius, background)?;
    let text_color = if hovered || pressed {
        col!(text_primary)
    } else {
        col!(text_secondary)
    };
    let (label_left, label_right) = button_label_horizontal_bounds(left, right, unit);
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

fn draw_shortcuts_button(
    dc: HDC,
    rect: RectI,
    unit: f32,
    label: &str,
    control: HotkeyControl,
    surface: &HotkeyWindowSurface<'_>,
    font: &OwnedFont,
) -> Result<(), WinError> {
    let hovered = surface.hovered == Some(control);
    let pressed = surface.pressed == Some(control) && hovered;
    draw_secondary_button(
        dc,
        rect,
        unit,
        label,
        hovered,
        pressed,
        surface.focused == Some(control),
        font,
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
    let _raster = canvas.raster_guard();
    let deferred_text = DeferredTextScope::start();
    let dc = canvas.memory.hdc;
    let unit = dpi as f32 / 96.0 * SS as f32;
    let fonts = Fonts::new(unit)?;
    let layout = main_layout(surface.width, surface.height, dpi);

    draw_window_header(dc, surface.width, dpi, unit, &fonts, &surface.header)?;

    // Primary action row (ADR-0044)
    let start_hovered = surface.hovered == Some(MainAction::StartCapture);
    let start_pressed = surface.pressed == Some(MainAction::StartCapture) && start_hovered;
    let start_focused = surface.focused == Some(MainAction::StartCapture);
    let gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    draw_group_card(dc, layout.hero, unit)?;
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

    // Home quick actions and recent copies (ADR-0067).
    draw_text_ss(
        dc,
        "快捷操作",
        ss(layout.quick_label.left),
        ss(layout.quick_label.top),
        ss(layout.quick_label.right),
        ss(layout.quick_label.bottom),
        &fonts.section,
        col!(text_secondary),
        single_left_vcenter(),
    )?;
    draw_group_card(dc, layout.quick_card, unit)?;
    let control_inset = dip_px(CARD_CONTROL_INSET_DIP, dpi);
    let quick_key_width = dip_px(HOME_QUICK_HOTKEY_WIDTH_DIP, dpi);
    let quick_key_height = dip_px(HOME_QUICK_HOTKEY_HEIGHT_DIP, dpi);
    let quick_rows = [
        (
            MainAction::PinClipboard,
            layout.quick_pin,
            RowGlyph::Pin,
            TINT_VIOLET,
            "贴图剪贴板",
            "把剪贴板内容贴到屏幕上",
            surface.quick_pin_hotkey,
        ),
        (
            MainAction::OpenHistory,
            layout.quick_history,
            RowGlyph::History,
            TINT_TEAL,
            "复制历史",
            "查看并复用最近复制的内容",
            surface.quick_history_hotkey,
        ),
    ];
    for (action, row, glyph, tint, title, subtitle, hotkey) in quick_rows {
        let key_right = row.right - control_inset;
        let key_left = key_right - quick_key_width;
        let key_top = row.top + (row.height() - quick_key_height).max(0) / 2;
        let key_rect = RectI::new(key_left, key_top, key_right, key_top + quick_key_height);
        let hovered = surface.hovered == Some(action);
        let pressed = surface.pressed == Some(action) && hovered;
        let focused = surface.focused == Some(action);
        draw_list_row(
            dc,
            row,
            key_left - gap,
            unit,
            &fonts,
            glyph,
            tint,
            title,
            &fonts.row_title,
            subtitle,
            col!(text_secondary),
            hovered,
            pressed,
            focused,
        )?;
        draw_shortcut_pill(dc, key_rect, unit, hotkey, &fonts.caption)?;
    }

    draw_text_ss(
        dc,
        "最近复制",
        ss(layout.recent_label.left),
        ss(layout.recent_label.top),
        ss(layout.recent_label.right),
        ss(layout.recent_label.bottom),
        &fonts.section,
        col!(text_secondary),
        single_left_vcenter(),
    )?;
    let recent_count = surface.recent_copies.len().min(HOME_RECENT_COUNT);
    if recent_count > 0 {
        draw_text_ss(
            dc,
            "点击条目打开",
            ss(layout.recent_label.left),
            ss(layout.recent_label.top),
            ss(layout.recent_label.right),
            ss(layout.recent_label.bottom),
            &fonts.row_sub,
            col!(text_secondary),
            single_right_vcenter_ellipsis(),
        )?;
    }
    let recent_card = home_recent_card_rect(&layout, recent_count, dpi);
    draw_group_card(dc, recent_card, unit)?;
    if recent_count == 0 {
        draw_text_ss(
            dc,
            "还没有最近复制的内容",
            ss(recent_card.left),
            ss(recent_card.top),
            ss(recent_card.right),
            ss(recent_card.bottom),
            &fonts.status,
            col!(text_secondary),
            single_center_vcenter_ellipsis(),
        )?;
    } else {
        for (index, view) in surface
            .recent_copies
            .iter()
            .take(HOME_RECENT_COUNT)
            .enumerate()
        {
            let row = layout.recent_rows[index];
            let action = MainAction::OpenRecent(index);
            let hovered = surface.hovered == Some(action);
            let pressed = surface.pressed == Some(action) && hovered;
            let focused = surface.focused == Some(action);
            draw_recent_copy_row(
                dc,
                row,
                row.right - control_inset,
                unit,
                &fonts,
                view.kind,
                view.thumbnail.as_deref(),
                &view.title,
                &view.subtitle,
                hovered,
                pressed,
                focused,
            )?;
        }
    }

    let mut frame = downsample_canvas(&mut canvas, surface.width, surface.height)?;
    deferred_text.finish(&mut frame)?;
    Ok(frame)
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
    let _raster = canvas.raster_guard();
    let deferred_text = DeferredTextScope::start();
    let dc = canvas.memory.hdc;
    let unit = dpi as f32 / 96.0 * SS as f32;
    let fonts = Fonts::new(unit)?;
    let layout = hotkey_layout(surface.width, surface.height, dpi);

    draw_window_header(dc, surface.width, dpi, unit, &fonts, &surface.header)?;

    // Six hotkey rows grouped in one card (ADR-0044, ADR-0053).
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
            surface.hotkey_conflict,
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
            surface.pin_conflict,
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
            surface.history_conflict,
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
            surface.toggle_main_conflict,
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
            surface.close_pins_conflict,
        ),
        (
            "设置热键",
            "打开设置页",
            HotkeyControl::OpenSettingsHotkey,
            RowGlyph::Settings,
            TINT_GREEN,
            layout.open_settings_hotkey,
            surface.open_settings_caption,
            surface.open_settings_value,
            surface.open_settings_recording,
            surface.open_settings_conflict,
        ),
    ];
    let gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
    for group in layout.group_cards {
        draw_group_card(dc, group, unit)?;
    }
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
            conflict,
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
            conflict,
            key_hovered,
            key_pressed,
            surface.focused == Some(control),
        )?;
    }

    draw_shortcuts_button(
        dc,
        layout.shortcuts,
        unit,
        "快捷键一览",
        HotkeyControl::ShowShortcuts,
        surface,
        &fonts.label,
    )?;
    draw_shortcuts_button(
        dc,
        layout.restore_defaults,
        unit,
        "恢复默认",
        HotkeyControl::RestoreDefaults,
        surface,
        &fonts.label,
    )?;

    let mut frame = downsample_canvas(&mut canvas, surface.width, surface.height)?;
    deferred_text.finish(&mut frame)?;
    Ok(frame)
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
    let _raster = canvas.raster_guard();
    let deferred_text = DeferredTextScope::start();
    let dc = canvas.memory.hdc;
    let unit = dpi as f32 / 96.0 * SS as f32;
    let fonts = Fonts::new(unit)?;
    let layout = settings_layout(surface.width, surface.height, dpi, surface.scroll_px);

    draw_window_header(dc, surface.width, dpi, unit, &fonts, &surface.header)?;

    // Page content scrolls below the header (ADR-0053): clip every card, row
    // and control to the viewport, then draw the scrollbar above the clip.
    // SAFETY: `dc` is a live memory DC; SaveDC saves its current clip region.
    let saved_dc = unsafe { SaveDC(dc) };
    let viewport = layout.viewport;
    if saved_dc != 0 {
        // SAFETY: `dc` is a live memory DC and the rectangle is in its
        // supersampled device coordinates.
        unsafe {
            IntersectClipRect(
                dc,
                ss(viewport.left),
                ss(viewport.top),
                ss(viewport.right),
                ss(viewport.bottom),
            );
        }
    }
    let raster_clip = crate::raster::clip_guard((saved_dc != 0).then(|| {
        RectI::new(
            ss(viewport.left),
            ss(viewport.top),
            ss(viewport.right),
            ss(viewport.bottom),
        )
    }));
    let text_clip = deferred_text_clip((saved_dc != 0).then_some(viewport));

    // Five category-based phone-style groups with eleven rows (ADR-0047,
    // ADR-0053): startup, screenshot/annotation, pin/history,
    // window/notifications, update.
    for group in layout.groups {
        draw_group_card(dc, group, unit)?;
    }
    let gap = dip_px(CARD_LABEL_GAP_DIP, dpi);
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
    draw_stepper_row(
        dc,
        layout.loupe_zoom_value,
        layout.loupe_zoom_decrease,
        layout.loupe_zoom_increase,
        unit,
        surface.loupe_zoom_label,
        None,
        surface.loupe_zoom_decrease_enabled,
        surface.loupe_zoom_increase_enabled,
        SettingsControl::LoupeZoomDecrease,
        SettingsControl::LoupeZoomIncrease,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;

    // Default annotation color: shared row card plus a swatch stepper.
    let color_focused = matches!(
        surface.focused,
        Some(SettingsControl::AnnotationColorPrev | SettingsControl::AnnotationColorNext)
    );
    draw_list_row(
        dc,
        layout.annotation_color,
        layout.annotation_color_prev.left - gap,
        unit,
        &fonts,
        RowGlyph::Palette,
        TINT_RED,
        "默认标注颜色",
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        color_focused,
    )?;
    draw_stepper_row(
        dc,
        layout.annotation_color_value,
        layout.annotation_color_prev,
        layout.annotation_color_next,
        unit,
        "",
        Some(surface.annotation_color),
        true,
        true,
        SettingsControl::AnnotationColorPrev,
        SettingsControl::AnnotationColorNext,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;

    // Default annotation stroke width.
    let width_focused = matches!(
        surface.focused,
        Some(SettingsControl::AnnotationWidthDecrease | SettingsControl::AnnotationWidthIncrease)
    );
    draw_list_row(
        dc,
        layout.annotation_width,
        layout.annotation_width_decrease.left - gap,
        unit,
        &fonts,
        RowGlyph::Pen,
        TINT_BLUE,
        "默认标注线宽",
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        width_focused,
    )?;
    draw_stepper_row(
        dc,
        layout.annotation_width_value,
        layout.annotation_width_decrease,
        layout.annotation_width_increase,
        unit,
        surface.annotation_width_label,
        None,
        surface.annotation_width_decrease_enabled,
        surface.annotation_width_increase_enabled,
        SettingsControl::AnnotationWidthDecrease,
        SettingsControl::AnnotationWidthIncrease,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;

    // Default pin opacity for newly created pins.
    let opacity_focused = matches!(
        surface.focused,
        Some(SettingsControl::PinOpacityDecrease | SettingsControl::PinOpacityIncrease)
    );
    draw_list_row(
        dc,
        layout.pin_opacity,
        layout.pin_opacity_decrease.left - gap,
        unit,
        &fonts,
        RowGlyph::Pin,
        TINT_VIOLET,
        "贴图默认透明度",
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        opacity_focused,
    )?;
    draw_stepper_row(
        dc,
        layout.pin_opacity_value,
        layout.pin_opacity_decrease,
        layout.pin_opacity_increase,
        unit,
        surface.pin_opacity_label,
        None,
        surface.pin_opacity_decrease_enabled,
        surface.pin_opacity_increase_enabled,
        SettingsControl::PinOpacityDecrease,
        SettingsControl::PinOpacityIncrease,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;

    let record_history_hovered = surface.hovered == Some(SettingsControl::RecordHistory);
    let record_history_pressed =
        surface.pressed == Some(SettingsControl::RecordHistory) && record_history_hovered;
    draw_option_row(
        dc,
        layout.record_history,
        unit,
        &fonts,
        RowGlyph::History,
        TINT_TEAL,
        "记录复制历史",
        surface.record_history,
        record_history_hovered,
        record_history_pressed,
        surface.focused == Some(SettingsControl::RecordHistory),
    )?;

    let history_storage_focused = matches!(
        surface.focused,
        Some(SettingsControl::HistoryStorageDecrease | SettingsControl::HistoryStorageIncrease)
    );
    draw_list_row(
        dc,
        layout.history_storage,
        layout.history_storage_decrease.left - gap,
        unit,
        &fonts,
        RowGlyph::History,
        TINT_TEAL,
        "历史容量 (MB)",
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        history_storage_focused,
    )?;
    draw_stepper_row(
        dc,
        layout.history_storage_value,
        layout.history_storage_decrease,
        layout.history_storage_increase,
        unit,
        surface.history_storage_label,
        None,
        surface.history_storage_decrease_enabled,
        surface.history_storage_increase_enabled,
        SettingsControl::HistoryStorageDecrease,
        SettingsControl::HistoryStorageIncrease,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;
    let history_retention_focused = matches!(
        surface.focused,
        Some(SettingsControl::HistoryRetentionDecrease | SettingsControl::HistoryRetentionIncrease)
    );
    draw_list_row(
        dc,
        layout.history_retention,
        layout.history_retention_decrease.left - gap,
        unit,
        &fonts,
        RowGlyph::Clipboard,
        TINT_BLUE,
        "保留天数 (天)",
        &fonts.row_title,
        "",
        col!(text_secondary),
        false,
        false,
        history_retention_focused,
    )?;
    draw_stepper_row(
        dc,
        layout.history_retention_value,
        layout.history_retention_decrease,
        layout.history_retention_increase,
        unit,
        surface.history_retention_label,
        None,
        surface.history_retention_decrease_enabled,
        surface.history_retention_increase_enabled,
        SettingsControl::HistoryRetentionDecrease,
        SettingsControl::HistoryRetentionIncrease,
        surface.hovered,
        surface.pressed,
        surface.focused,
        &fonts,
    )?;

    let clipboard_only_hovered = surface.hovered == Some(SettingsControl::ClipboardOnlyMode);
    let clipboard_only_pressed =
        surface.pressed == Some(SettingsControl::ClipboardOnlyMode) && clipboard_only_hovered;
    draw_option_row(
        dc,
        layout.clipboard_only_mode,
        unit,
        &fonts,
        RowGlyph::Clipboard,
        TINT_BLUE,
        "纯剪贴板模式",
        surface.clipboard_only_mode,
        clipboard_only_hovered,
        clipboard_only_pressed,
        surface.focused == Some(SettingsControl::ClipboardOnlyMode),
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
            "主程序",
            exit_program_hovered,
            exit_program_pressed,
            surface.focused == Some(SettingsControl::ExitProgram),
            &fonts.label,
        )?;
        draw_primary_button(
            dc,
            layout.exit_tray,
            unit,
            "系统托盘",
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
            "主程序",
            exit_program_hovered,
            exit_program_pressed,
            surface.focused == Some(SettingsControl::ExitProgram),
            &fonts.label,
        )?;
        draw_secondary_button(
            dc,
            layout.exit_tray,
            unit,
            "系统托盘",
            exit_tray_hovered,
            exit_tray_pressed,
            surface.focused == Some(SettingsControl::ExitToTray),
            &fonts.label,
        )?;
    }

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

    drop(text_clip);
    drop(raster_clip);
    if saved_dc != 0 {
        // SAFETY: Restores the clip region saved before page content.
        unsafe {
            let _ = RestoreDC(dc, saved_dc);
        }
    }
    let about_hovered = surface.hovered == Some(SettingsControl::About);
    let about_pressed = surface.pressed == Some(SettingsControl::About) && about_hovered;
    draw_secondary_button(
        dc,
        layout.about,
        unit,
        "关于",
        about_hovered,
        about_pressed,
        surface.focused == Some(SettingsControl::About),
        &fonts.label,
    )?;
    let restore_hovered = surface.hovered == Some(SettingsControl::RestoreDefaults);
    let restore_pressed =
        surface.pressed == Some(SettingsControl::RestoreDefaults) && restore_hovered;
    draw_secondary_button(
        dc,
        layout.restore_defaults,
        unit,
        "恢复默认",
        restore_hovered,
        restore_pressed,
        surface.focused == Some(SettingsControl::RestoreDefaults),
        &fonts.label,
    )?;
    draw_settings_scrollbar(dc, &layout, surface.width, dpi)?;

    let mut frame = downsample_canvas(&mut canvas, surface.width, surface.height)?;
    deferred_text.finish(&mut frame)?;
    Ok(frame)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsScrollbarGeometry {
    pub track: RectI,
    pub thumb: RectI,
}

/// Physical pixel-space geometry of the settings page scrollbar; used for
/// drawing and pointer dragging (ADR-0053).
pub fn settings_scrollbar_geometry(
    layout: &SettingsLayout,
    width: u32,
    dpi: u32,
) -> Option<SettingsScrollbarGeometry> {
    let dpi = dpi.max(96);
    let max_scroll = settings_max_scroll_px(dpi);
    if max_scroll <= 0 {
        return None;
    }
    let width_i = i32::try_from(width).unwrap_or(0).max(0);
    let margin = dip_px(CONTENT_MARGIN_DIP, dpi);
    let bar_width = dip_px(SCROLLBAR_WIDTH_DIP, dpi).max(1);
    let center = width_i - margin / 2;
    let left = (center - bar_width / 2).max(0);
    let right = (left + bar_width).min(width_i);
    let inset = dip_px(6, dpi);
    let track_top = layout.viewport.top + inset;
    let track_bottom = (layout.viewport.bottom - inset).max(track_top);
    let track_height = track_bottom - track_top;
    if track_height <= 0 || right <= left {
        return None;
    }
    let content_height = dip_px(
        CONTENT_TOP_DIP
            + SETTINGS_ROW_COUNT as i32 * SETTINGS_ROW_HEIGHT_DIP
            + (SETTINGS_GROUP_COUNT as i32 - 1) * SETTINGS_GROUP_GAP_DIP
            + SETTINGS_BOTTOM_MARGIN_DIP,
        dpi,
    );
    let content_below_header = (content_height - layout.viewport.top).max(1);
    let thumb_height =
        ((track_height as i64 * track_height as i64) / i64::from(content_below_header)).clamp(
            i64::from(dip_px(SCROLLBAR_MIN_THUMB_DIP, dpi).max(1)),
            i64::from(track_height.max(1)),
        ) as i32;
    let travel = (track_height - thumb_height).max(0);
    let thumb_top =
        track_top + ((travel as i64 * i64::from(layout.scroll_px)) / i64::from(max_scroll)) as i32;
    Some(SettingsScrollbarGeometry {
        track: RectI::new(left, track_top, right, track_bottom),
        thumb: RectI::new(left, thumb_top, right, thumb_top + thumb_height),
    })
}

/// Thin right-edge scrollbar shown while the settings page overflows.
fn draw_settings_scrollbar(
    dc: HDC,
    layout: &SettingsLayout,
    width: u32,
    dpi: u32,
) -> Result<(), WinError> {
    let Some(geometry) = settings_scrollbar_geometry(layout, width, dpi) else {
        return Ok(());
    };
    let radius = geometry.track.width() as f32 * 0.5;
    fill_round_rect_ss(
        dc,
        ss(geometry.track.left),
        ss(geometry.track.top),
        ss(geometry.track.right),
        ss(geometry.track.bottom),
        radius,
        col!(divider),
    )?;
    fill_round_rect_ss(
        dc,
        ss(geometry.thumb.left),
        ss(geometry.thumb.top),
        ss(geometry.thumb.right),
        ss(geometry.thumb.bottom),
        radius,
        col!(checkbox_border),
    )?;
    Ok(())
}

mod header;
mod history;
mod rows;
use header::{HEADER_HEIGHT_DIP, draw_window_header};
pub use header::{
    HeaderActionsLayout, HeaderSurface, TabBarLayout, WindowAction, header_actions_layout,
    tab_bar_layout,
};
#[cfg(test)]
use rows::action_row_button_rect;
use rows::{
    RowGlyph, draw_action_row, draw_group_card, draw_hotkey_keycap, draw_list_row, draw_option_row,
    draw_recent_copy_row, draw_shortcut_pill, draw_stepper_row,
};

pub use history::{
    COMPACT_CLIPBOARD_ANCHOR_GAP_DIP, COMPACT_CLIPBOARD_MARGIN_DIP, COMPACT_CLIPBOARD_WIDTH_DIP,
    CompactClipboardSurface, HISTORY_LIST_WIDTH_DIP, HISTORY_OVERLAY_BACKDROP_ALPHA,
    HISTORY_PREVIEW_ZOOM_MAX, HISTORY_PREVIEW_ZOOM_MIN, HISTORY_PREVIEW_ZOOM_STEP,
    HISTORY_THUMBNAIL_AREA_HEIGHT_DIP, HistoryAction, HistoryEditLayout, HistoryPanelLayout,
    HistoryPanelRow, HistoryPanelSurface, HistoryPreviewContent, HistoryScrollbarGeometry,
    clamp_history_preview_pan, clamp_history_preview_zoom, compact_clipboard_bounds_for,
    compact_clipboard_bounds_near, compact_clipboard_height_dip, compact_clipboard_layout,
    history_edit_background, history_edit_layout, history_edit_scrollbar_thumb,
    history_edit_scrollbar_track, history_edit_text_color, history_panel_layout,
    history_preview_fit_rect, history_preview_viewport, history_preview_zoom_percent,
    history_scrollbar_geometry, history_search_input_rect, render_compact_clipboard,
    render_history_panel,
};

#[cfg(test)]
mod tests;
