//! Shell slice: startup, main window, tray, single-instance, hotkey routing and effects.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::dialog::{DialogIcon, show_confirm_dialog, show_message_dialog};
use dimple_core::{PointI, RectI};
use dimple_render::clear_text_raster_cache;
use dimple_render::overlay::{normalize_loupe_zoom, stepped_loupe_zoom};
use dimple_win::app_ui::{
    HOME_RECENT_COUNT, HeaderSurface, HotkeyControl, HotkeyWindowSurface, MAIN_CLIENT_HEIGHT_DIP,
    MAIN_CLIENT_WIDTH_DIP, MainAction, MainControl, MainTab, MainWindowSurface,
    SETTINGS_SCROLL_STEP_DIP, SettingsControl, SettingsWindowSurface, WindowAction,
    header_actions_layout, hotkey_layout, main_layout, render_hotkey_window, render_main_window,
    render_settings_window, settings_layout, settings_max_scroll_px, settings_scrollbar_geometry,
    tab_bar_layout,
};
use dimple_win::client::present_window_frame;
use dimple_win::hotkey::HotkeyBinding;
use dimple_win::monitor::enumerate_monitors;
use dimple_win::os::{local_file_timestamp, random_u64};
use dimple_win::paths::pictures_dir;
use dimple_win::tray::{TrayEvent, TrayHotkeys, TrayIcon, TrayMenuChoice};
use dimple_win::window::{
    KeyModifiers, ModalScope, Window, WindowConfig, WindowEvent, WindowEventKind, WindowHandle,
    WindowKind, offscreen_helper_bounds, outer_size_for_client, request_quit,
};
use dimple_win::{
    autostart, filedialog, history_menu, hotkey, pin, shortcuts, single_instance, text_input,
    theme, tray,
};

use crate::StartupError;
use crate::app::{
    App, Effect, MSG_CAPTURE_READY, MSG_CLIPBOARD_HISTORY_READY, MSG_COPY_READY,
    MSG_HISTORY_ANCHOR_READY, MSG_HISTORY_BACKDROP_READY, MSG_HISTORY_COPY_READY,
    MSG_HISTORY_PREVIEW_READY, MSG_HISTORY_SAVE_READY, MSG_HISTORY_THUMBNAIL_READY,
    MSG_PIN_CLIPBOARD_READY, MSG_PIN_COPY_READY, MSG_PIN_SAVE_READY, MSG_PIN_ZOOM_READY,
    MSG_SAVE_READY, MSG_UPDATE_READY, MSG_WINDOW_REFINED, Phase, ScrollbarDrag, VK_ESCAPE,
    VK_RETURN, VK_SPACE, VK_TAB, scale_dip,
};
use crate::cli::StartupCommand;

use super::about::run_about_effect;
use super::history::{CopyHistoryEntry, history_panel_bounds};
use super::pin::PIN_DEFAULT_ZOOM;
use super::preferences::HotkeyField;

pub(in crate::app) const WINDOW_TITLE: &str = "Dimple";

pub(in crate::app) const HOTKEY_CAPTURE: i32 = 1;

pub(in crate::app) const HOTKEY_CAPTURE_ALT: i32 = 3;

pub(in crate::app) const HOTKEY_PIN: i32 = 2;

pub(in crate::app) const HOTKEY_PIN_ALT: i32 = 4;

pub(in crate::app) const HOTKEY_HISTORY: i32 = 5;

pub(in crate::app) const HOTKEY_HISTORY_ALT: i32 = 6;

pub(in crate::app) const HOTKEY_TOGGLE_MAIN: i32 = 7;

pub(in crate::app) const HOTKEY_TOGGLE_MAIN_ALT: i32 = 9;

pub(in crate::app) const HOTKEY_CLOSE_PINS: i32 = 8;

pub(in crate::app) const HOTKEY_CLOSE_PINS_ALT: i32 = 10;

pub(in crate::app) const HOTKEY_OPEN_SETTINGS: i32 = 11;

pub(in crate::app) const HOTKEY_OPEN_SETTINGS_ALT: i32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum AppMessage {
    CaptureReady,
    CopyReady,
    SaveReady,
    PinClipboardReady,
    PinCopyReady,
    PinSaveReady,
    UpdateReady,
    WindowRefined,
    HistoryPreviewReady,
    HistoryThumbnailReady,
    HistoryBackdropReady,
    PinZoomReady,
    HistoryCopyReady,
    HistorySaveReady,
    ClipboardHistoryReady,
    HistoryAnchorReady,
    TextCommit,
    TextCancel,
    TextMoved { x: i32, y: i32 },
    SearchChanged,
    SearchCommit,
    SearchBlur,
}

const TRAY_ACTIVATE_DEBOUNCE: Duration = Duration::from_millis(400);
const TRAY_DISMISS_GUARD: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum TrayMainAction {
    IgnoreDebounce,
    Hide,
    SuppressDismiss,
    Show,
}

/// Decides what a left-click on the tray icon does to the main popup. A click
/// on the tray while the popup is open first deactivates and dismisses it, so
/// a tray callback arriving immediately after that dismissal must not reopen
/// it (ADR-0081).
pub(in crate::app) fn tray_main_action(
    now: Instant,
    last_tray_activate: Option<Instant>,
    main_visible: bool,
    main_dismissed_at: Option<Instant>,
) -> TrayMainAction {
    if last_tray_activate.is_some_and(|last| now.duration_since(last) < TRAY_ACTIVATE_DEBOUNCE) {
        return TrayMainAction::IgnoreDebounce;
    }
    if main_visible {
        return TrayMainAction::Hide;
    }
    if main_dismissed_at.is_some_and(|at| now.duration_since(at) < TRAY_DISMISS_GUARD) {
        return TrayMainAction::SuppressDismiss;
    }
    TrayMainAction::Show
}

fn with_token(
    actual: usize,
    expected: usize,
    error: &'static str,
    message: AppMessage,
) -> Result<Option<AppMessage>, &'static str> {
    if actual == expected {
        Ok(Some(message))
    } else {
        Err(error)
    }
}

/// Decodes application-defined wakeups once and verifies their private token
/// before any state is touched. Keeping the token check next to the numeric
/// mapping prevents new handlers from accidentally bypassing it.
pub(in crate::app) fn decode_app_message(
    message: u32,
    wparam: usize,
    lparam: isize,
    token: usize,
) -> Result<Option<AppMessage>, &'static str> {
    match message {
        MSG_CAPTURE_READY => with_token(
            wparam,
            token,
            "ignored capture wake with an invalid token",
            AppMessage::CaptureReady,
        ),
        MSG_COPY_READY => with_token(
            wparam,
            token,
            "ignored copy wake with an invalid token",
            AppMessage::CopyReady,
        ),
        MSG_UPDATE_READY => with_token(
            wparam,
            token,
            "ignored update wake with an invalid token",
            AppMessage::UpdateReady,
        ),
        MSG_SAVE_READY => with_token(
            wparam,
            token,
            "ignored save wake with an invalid token",
            AppMessage::SaveReady,
        ),
        MSG_WINDOW_REFINED => with_token(
            wparam,
            token,
            "ignored window refinement wake with an invalid token",
            AppMessage::WindowRefined,
        ),
        MSG_HISTORY_PREVIEW_READY => with_token(
            wparam,
            token,
            "ignored history preview wake with an invalid token",
            AppMessage::HistoryPreviewReady,
        ),
        MSG_HISTORY_THUMBNAIL_READY => with_token(
            wparam,
            token,
            "ignored history thumbnail wake with an invalid token",
            AppMessage::HistoryThumbnailReady,
        ),
        MSG_HISTORY_BACKDROP_READY => with_token(
            wparam,
            token,
            "ignored history backdrop wake with an invalid token",
            AppMessage::HistoryBackdropReady,
        ),
        MSG_HISTORY_ANCHOR_READY => with_token(
            wparam,
            token,
            "ignored history anchor wake with an invalid token",
            AppMessage::HistoryAnchorReady,
        ),
        MSG_HISTORY_COPY_READY => with_token(
            wparam,
            token,
            "ignored history copy wake with an invalid token",
            AppMessage::HistoryCopyReady,
        ),
        MSG_HISTORY_SAVE_READY => with_token(
            wparam,
            token,
            "ignored history save wake with an invalid token",
            AppMessage::HistorySaveReady,
        ),
        MSG_PIN_CLIPBOARD_READY => with_token(
            wparam,
            token,
            "ignored pin-clipboard wake with an invalid token",
            AppMessage::PinClipboardReady,
        ),
        MSG_PIN_COPY_READY => with_token(
            wparam,
            token,
            "ignored pin-copy wake with an invalid token",
            AppMessage::PinCopyReady,
        ),
        MSG_PIN_SAVE_READY => with_token(
            wparam,
            token,
            "ignored pin-save wake with an invalid token",
            AppMessage::PinSaveReady,
        ),
        MSG_PIN_ZOOM_READY => with_token(
            wparam,
            token,
            "ignored pin-zoom wake with an invalid token",
            AppMessage::PinZoomReady,
        ),
        MSG_CLIPBOARD_HISTORY_READY => with_token(
            wparam,
            token,
            "ignored clipboard-history wake with an invalid token",
            AppMessage::ClipboardHistoryReady,
        ),
        text_input::MSG_TEXT_COMMIT => with_token(
            lparam as usize,
            token,
            "ignored text commit with an invalid token",
            AppMessage::TextCommit,
        ),
        text_input::MSG_TEXT_CANCEL => with_token(
            lparam as usize,
            token,
            "ignored text cancel with an invalid token",
            AppMessage::TextCancel,
        ),
        text_input::MSG_SEARCH_CHANGED => with_token(
            lparam as usize,
            token,
            "ignored search change with an invalid token",
            AppMessage::SearchChanged,
        ),
        text_input::MSG_SEARCH_COMMIT => with_token(
            lparam as usize,
            token,
            "ignored search commit with an invalid token",
            AppMessage::SearchCommit,
        ),
        text_input::MSG_SEARCH_BLUR => with_token(
            lparam as usize,
            token,
            "ignored search blur with an invalid token",
            AppMessage::SearchBlur,
        ),
        text_input::MSG_TEXT_MOVED => {
            if (wparam >> 32) as u32 != token as u32 {
                Err("ignored text move with an invalid token")
            } else {
                Ok(Some(AppMessage::TextMoved {
                    x: wparam as u32 as i32,
                    y: lparam as i32,
                }))
            }
        }
        _ => Ok(None),
    }
}

impl App {
    pub(in crate::app) fn create_ui(&mut self, show_main: bool) -> Result<(), StartupError> {
        // Native popup menus follow the system theme from the very first menu
        // (ADR-0048); unsupported systems keep their default appearance.
        theme::apply_menu_theme(self.shell.theme);
        // Every worker wake-up carries this unguessable token. Without it a
        // same-user process could post an app-defined message id and make the
        // UI poll the wrong pending task or commit/cancel unrelated state.
        self.message_token = random_u64()? as usize;
        let configured_hotkey = self.context.config.hotkeys.capture.clone();
        let default_hotkey = HotkeyBinding::default();
        let (capture_hotkey, hotkey_config_error) = match HotkeyBinding::parse(&configured_hotkey) {
            Ok(binding) => (binding, None),
            Err(error) => {
                log::warn!(
                    "invalid configured capture hotkey; falling back to {default_hotkey}: {error}"
                );
                (default_hotkey, Some(error))
            }
        };
        self.hotkeys.capture = capture_hotkey;
        let hotkey_text = capture_hotkey.to_string();
        if hotkey_config_error.is_some() {
            self.context.config.hotkeys.capture = hotkey_text.clone();
        }
        let configured_pin = self.context.config.hotkeys.pin_clipboard.clone();
        let default_pin = HotkeyBinding::parse(hotkey::DEFAULT_PIN_HOTKEY).ok();
        let (pin_hotkey, pin_config_error) = match configured_pin.as_deref().map(str::trim) {
            None | Some("") => (None, None),
            Some(text) => match HotkeyBinding::parse(text) {
                Ok(binding) => (Some(binding), None),
                Err(error) => {
                    log::warn!(
                        "invalid configured pin hotkey; falling back to {default_pin:?}: {error}"
                    );
                    (default_pin, Some(error))
                }
            },
        };
        self.hotkeys.pin = pin_hotkey;
        let pin_text = pin_hotkey.map(|binding| binding.to_string());
        if pin_config_error.is_some() {
            self.context.config.hotkeys.pin_clipboard = pin_text.clone();
        }
        let configured_history = self.context.config.hotkeys.history.clone();
        let default_history = HotkeyBinding::parse(hotkey::DEFAULT_HISTORY_HOTKEY).ok();
        let (history_hotkey, history_config_error) = match configured_history
            .as_deref()
            .map(str::trim)
        {
            None | Some("") => (None, None),
            Some(text) => match HotkeyBinding::parse(text) {
                Ok(binding) => (Some(binding), None),
                Err(error) => {
                    log::warn!(
                        "invalid configured history hotkey; falling back to {default_history:?}: {error}"
                    );
                    (default_history, Some(error))
                }
            },
        };
        self.hotkeys.history = history_hotkey;
        let history_text = history_hotkey.map(|binding| binding.to_string());
        if history_config_error.is_some() {
            self.context.config.hotkeys.history = history_text.clone();
        }
        let configured_toggle_main = self.context.config.hotkeys.toggle_main.clone();
        let default_toggle_main = HotkeyBinding::parse(hotkey::DEFAULT_TOGGLE_MAIN_HOTKEY).ok();
        let (toggle_main_hotkey, toggle_main_config_error) = match configured_toggle_main
            .as_deref()
            .map(str::trim)
        {
            None | Some("") => (None, None),
            Some(text) => match HotkeyBinding::parse(text) {
                Ok(binding) => (Some(binding), None),
                Err(error) => {
                    log::warn!(
                        "invalid configured toggle-main hotkey; falling back to {default_toggle_main:?}: {error}"
                    );
                    (default_toggle_main, Some(error))
                }
            },
        };
        self.hotkeys.toggle_main = toggle_main_hotkey;
        let toggle_main_text = toggle_main_hotkey.map(|binding| binding.to_string());
        if toggle_main_config_error.is_some() {
            self.context.config.hotkeys.toggle_main = toggle_main_text.clone();
        }
        let configured_close_pins = self.context.config.hotkeys.close_pins.clone();
        let default_close_pins = HotkeyBinding::parse(hotkey::DEFAULT_CLOSE_PINS_HOTKEY).ok();
        let (close_pins_hotkey, close_pins_config_error) = match configured_close_pins
            .as_deref()
            .map(str::trim)
        {
            None | Some("") => (None, None),
            Some(text) => match HotkeyBinding::parse(text) {
                Ok(binding) => (Some(binding), None),
                Err(error) => {
                    log::warn!(
                        "invalid configured close-pins hotkey; falling back to {default_close_pins:?}: {error}"
                    );
                    (default_close_pins, Some(error))
                }
            },
        };
        self.hotkeys.close_pins = close_pins_hotkey;
        let close_pins_text = close_pins_hotkey.map(|binding| binding.to_string());
        if close_pins_config_error.is_some() {
            self.context.config.hotkeys.close_pins = close_pins_text.clone();
        }
        let configured_open_settings = self.context.config.hotkeys.open_settings.clone();
        let default_open_settings =
            HotkeyBinding::parse(crate::config::DEFAULT_OPEN_SETTINGS_HOTKEY).ok();
        let (open_settings_hotkey, open_settings_config_error) = match configured_open_settings
            .as_deref()
            .map(str::trim)
        {
            None | Some("") => (None, None),
            Some(text) => match HotkeyBinding::parse(text) {
                Ok(binding) => (Some(binding), None),
                Err(error) => {
                    log::warn!(
                        "invalid configured open-settings hotkey; falling back to {default_open_settings:?}: {error}"
                    );
                    (default_open_settings, Some(error))
                }
            },
        };
        self.hotkeys.open_settings = open_settings_hotkey;
        let open_settings_text = open_settings_hotkey.map(|binding| binding.to_string());
        if open_settings_config_error.is_some() {
            self.context.config.hotkeys.open_settings = open_settings_text.clone();
        }

        let bounds = main_window_bounds();
        let weak = self.this.clone();
        let window = Window::create(
            &WindowConfig {
                title: WINDOW_TITLE,
                bounds,
                kind: WindowKind::Canvas,
                visible: false,
            },
            move |event| {
                if let Some(app) = weak.upgrade() {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.on_main_event(event);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(&app, effect);
                    }
                }
            },
        )?;
        let handle = window.handle();

        self.shell.main_window = Some(window);
        self.shell.main_handle = Some(handle);
        theme::apply_title_bar_theme(handle, self.shell.theme);

        let mut setup_errors = Vec::new();
        if let Some(error) = hotkey_config_error {
            setup_errors.push(format!(
                "配置中的截图热键无效，已回退到{hotkey_text}：{error}"
            ));
        }
        if let Some(error) = pin_config_error {
            let fallback = pin_text.as_deref().unwrap_or("未设置");
            setup_errors.push(format!("配置中的贴图热键无效，已回退到{fallback}：{error}"));
        }
        if let Some(error) = history_config_error {
            let fallback = history_text.as_deref().unwrap_or("未设置");
            setup_errors.push(format!("配置中的历史热键无效，已回退到{fallback}：{error}"));
        }
        if let Some(error) = toggle_main_config_error {
            let fallback = toggle_main_text.as_deref().unwrap_or("未设置");
            setup_errors.push(format!("配置中的窗口热键无效，已回退到{fallback}：{error}"));
        }
        if let Some(error) = close_pins_config_error {
            let fallback = close_pins_text.as_deref().unwrap_or("未设置");
            setup_errors.push(format!(
                "配置中的关闭贴图热键无效，已回退到{fallback}：{error}"
            ));
        }
        if let Some(error) = open_settings_config_error {
            let fallback = open_settings_text.as_deref().unwrap_or("未设置");
            setup_errors.push(format!("配置中的设置热键无效，已回退到{fallback}：{error}"));
        }
        match capture_hotkey.register(handle, HOTKEY_CAPTURE) {
            Ok(()) => {
                self.hotkeys.capture_id = Some(HOTKEY_CAPTURE);
                log::info!("registered capture hotkey {hotkey_text}");
            }
            Err(error) => {
                log::warn!("failed to register capture hotkey {hotkey_text}: {error}");
                setup_errors.push(format!("截图热键 {hotkey_text} 注册失败：{error}"));
                self.record_registration_conflict(
                    HotkeyField::Capture,
                    capture_hotkey,
                    format!("注册失败，可能已被其他程序占用：{error}"),
                    true,
                );
            }
        }
        if let Some(binding) = pin_hotkey {
            match binding.register(handle, HOTKEY_PIN) {
                Ok(()) => {
                    self.hotkeys.pin_id = Some(HOTKEY_PIN);
                    log::info!("registered pin hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register pin hotkey {binding}: {error}");
                    setup_errors.push(format!("贴图热键 {binding} 注册失败：{error}"));
                    self.record_registration_conflict(
                        HotkeyField::Pin,
                        binding,
                        format!("注册失败，可能已被其他程序占用：{error}"),
                        true,
                    );
                }
            }
        }
        if let Some(binding) = history_hotkey {
            match binding.register(handle, HOTKEY_HISTORY) {
                Ok(()) => {
                    self.hotkeys.history_id = Some(HOTKEY_HISTORY);
                    log::info!("registered history hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register history hotkey {binding}: {error}");
                    setup_errors.push(format!("历史热键 {binding} 注册失败：{error}"));
                    self.record_registration_conflict(
                        HotkeyField::History,
                        binding,
                        format!("注册失败，可能已被其他程序占用：{error}"),
                        true,
                    );
                }
            }
        }
        if let Some(binding) = toggle_main_hotkey {
            match binding.register(handle, HOTKEY_TOGGLE_MAIN) {
                Ok(()) => {
                    self.hotkeys.toggle_main_id = Some(HOTKEY_TOGGLE_MAIN);
                    log::info!("registered toggle-main hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register toggle-main hotkey {binding}: {error}");
                    setup_errors.push(format!("窗口热键 {binding} 注册失败：{error}"));
                    self.record_registration_conflict(
                        HotkeyField::ToggleMain,
                        binding,
                        format!("注册失败，可能已被其他程序占用：{error}"),
                        true,
                    );
                }
            }
        }
        if let Some(binding) = close_pins_hotkey {
            match binding.register(handle, HOTKEY_CLOSE_PINS) {
                Ok(()) => {
                    self.hotkeys.close_pins_id = Some(HOTKEY_CLOSE_PINS);
                    log::info!("registered close-pins hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register close-pins hotkey {binding}: {error}");
                    setup_errors.push(format!("关闭贴图热键 {binding} 注册失败：{error}"));
                    self.record_registration_conflict(
                        HotkeyField::ClosePins,
                        binding,
                        format!("注册失败，可能已被其他程序占用：{error}"),
                        true,
                    );
                }
            }
        }
        if let Some(binding) = open_settings_hotkey {
            match binding.register(handle, HOTKEY_OPEN_SETTINGS) {
                Ok(()) => {
                    self.hotkeys.open_settings_id = Some(HOTKEY_OPEN_SETTINGS);
                    log::info!("registered open-settings hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register open-settings hotkey {binding}: {error}");
                    setup_errors.push(format!("设置热键 {binding} 注册失败：{error}"));
                    self.record_registration_conflict(
                        HotkeyField::OpenSettings,
                        binding,
                        format!("注册失败，可能已被其他程序占用：{error}"),
                        true,
                    );
                }
            }
        }

        if self.context.config.autostart {
            match std::env::current_exe() {
                Ok(exe) => {
                    if let Err(error) = autostart::set_enabled(true, &exe) {
                        setup_errors.push(format!("刷新开机自启失败：{error}"));
                    }
                }
                Err(error) => {
                    setup_errors.push(format!("无法读取程序路径以刷新开机自启：{error}"));
                }
            }
        }

        let weak = self.this.clone();
        match Window::create(
            &WindowConfig {
                title: "Dimple 复制历史",
                bounds: history_panel_bounds(),
                kind: WindowKind::HistoryPanel,
                visible: false,
            },
            move |event| {
                if let Some(app) = weak.upgrade() {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.on_history_event(event);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(&app, effect);
                    }
                }
            },
        ) {
            Ok(window) => {
                self.history.handle = Some(window.handle());
                self.history.window = Some(window);
            }
            Err(error) => {
                log::warn!("failed to create copy history panel window: {error}");
            }
        }

        match TrayIcon::install(handle, &tray_tooltip(&hotkey_text, pin_text.as_deref())) {
            Ok(tray) => {
                self.shell.taskbar_created_message = tray::taskbar_created_message().unwrap_or(0);
                self.shell.tray = Some(tray);
                match Window::create(
                    &WindowConfig {
                        title: "Dimple 托盘菜单宿主",
                        bounds: offscreen_helper_bounds(),
                        kind: WindowKind::TrayMenuHost,
                        visible: false,
                    },
                    |_| {},
                ) {
                    Ok(host) => {
                        host.handle().show_inactive();
                        self.shell.tray_menu_host = Some(host);
                    }
                    Err(error) => {
                        log::warn!("failed to create tray menu host window: {error}");
                    }
                }
                log::info!("tray icon installed");
            }
            Err(error) => {
                log::warn!("failed to install tray icon: {error}");
                setup_errors.push(format!("托盘不可用：{error}"));
            }
        }

        if let Some(error) = &self.context.logging_error {
            setup_errors.push(format!("文件日志不可用：{error}"));
        }
        setup_errors.extend(startup_notices(&self.context));

        if show_main || self.shell.tray.is_none() {
            self.show_main();
        }

        if !setup_errors.is_empty() {
            self.queue_alert("Dimple 启动", &setup_errors.join("；"));
        }
        log::info!(
            "Dimple {} interactive shell ready",
            env!("CARGO_PKG_VERSION")
        );
        // Optional silent update check (ADR-0024): only records the result for
        // the settings page; never downloads or prompts.
        if self.context.config.check_updates_on_start {
            self.check_update_now(true);
        }
        Ok(())
    }

    /// Re-docks the non-draggable main window to the bottom-right corner of
    /// the primary work area (ADR-0026).
    pub(in crate::app) fn reposition_main_bottom_right(&mut self) {
        if let Some(handle) = self.shell.main_handle {
            let _ = handle.move_to(main_window_bounds());
        }
    }

    pub(in crate::app) fn on_main_event(&mut self, event: WindowEvent) {
        if self.exiting {
            return;
        }
        match event.kind {
            WindowEventKind::HotKey { id } => {
                if Some(id) == self.hotkeys.capture_id {
                    self.start_capture();
                } else if Some(id) == self.hotkeys.pin_id {
                    self.on_pin_hotkey();
                } else if Some(id) == self.hotkeys.history_id {
                    self.open_history_panel();
                } else if Some(id) == self.hotkeys.toggle_main_id {
                    self.toggle_main_window();
                } else if Some(id) == self.hotkeys.close_pins_id {
                    self.close_all_pins();
                } else if Some(id) == self.hotkeys.open_settings_id {
                    self.open_settings();
                }
                return;
            }
            WindowEventKind::SettingChanged => {
                self.refresh_theme();
                self.reposition_main_bottom_right();
                return;
            }
            // The non-draggable main window re-docks to the bottom-right
            // corner when the work area or resolution changes (ADR-0026).
            WindowEventKind::DisplayChanged => {
                self.reposition_main_bottom_right();
                return;
            }
            WindowEventKind::ClipboardChanged => {
                self.on_clipboard_changed();
                return;
            }
            WindowEventKind::DpiChanged { .. } => {
                self.shell.settings_scroll_drag = None;
                self.reposition_main_bottom_right();
                self.clamp_settings_scroll();
                self.invalidate_main();
                return;
            }
            WindowEventKind::AppMessage {
                message,
                wparam,
                lparam,
            } => {
                self.on_app_message(message, wparam, lparam);
                return;
            }
            WindowEventKind::Close => {
                self.close_main_window();
                return;
            }
            WindowEventKind::Minimize => {
                self.minimize_main_window();
                return;
            }
            WindowEventKind::Activated { active: false } => {
                self.on_main_deactivated();
                return;
            }
            WindowEventKind::Activated { active: true } => {
                self.shell.main_activated = true;
                self.shell.main_dismissed_at = None;
                self.refresh_hotkey_conflicts();
                return;
            }
            _ => {}
        }
        self.on_main_view_event(event);
    }

    pub(in crate::app) fn on_main_view_event(&mut self, event: WindowEvent) {
        match event.kind {
            WindowEventKind::Paint => self.paint_main_window(),
            WindowEventKind::Size { .. } => {
                self.shell.settings_scroll_drag = None;
                self.invalidate_main();
            }
            WindowEventKind::MouseMove { x, y, .. } => {
                if let Some(drag) = self.shell.settings_scroll_drag {
                    let dpi = self
                        .shell
                        .main_handle
                        .map(|handle| handle.dpi())
                        .unwrap_or(96);
                    let next =
                        (drag.offset_for_pointer(y) as i32).clamp(0, settings_max_scroll_px(dpi));
                    if next != self.shell.settings_scroll {
                        self.shell.settings_scroll = next;
                        self.shell.main_hovered = None;
                        self.shell.main_pressed = None;
                        self.invalidate_main();
                    }
                    return;
                }
                let next = self.ui_hit_test(x, y);
                if self.shell.main_hovered != next {
                    self.shell.main_hovered = next;
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseLeave => {
                if self.shell.main_hovered.take().is_some() {
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseDown { x, y, .. } => {
                if self.start_settings_scroll_drag(x, y) {
                    self.invalidate_main();
                    return;
                }
                if let Some(control) = self.ui_hit_test(x, y) {
                    self.shell.main_pressed = Some(control);
                    self.shell.main_focused = Some(control);
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseUp { x, y, .. } => {
                if self.shell.settings_scroll_drag.take().is_some() {
                    self.invalidate_main();
                    return;
                }
                let pressed = self.shell.main_pressed.take();
                if pressed.is_some() {
                    self.invalidate_main();
                }
                if let Some(pressed) = pressed
                    && self.ui_hit_test(x, y) == Some(pressed)
                {
                    self.invoke_control(pressed);
                }
            }
            WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            } => self.on_main_key(virtual_key, modifiers),
            WindowEventKind::MouseWheel { delta, .. }
                if self.shell.active_tab == MainTab::Settings && self.shell.settings.is_some() =>
            {
                self.scroll_settings_by_wheel(delta);
            }
            _ => {}
        }
    }

    /// Starts dragging the settings scrollbar thumb or jumps to the clicked
    /// track position. Returns true when the pointer hit the scrollbar.
    pub(in crate::app) fn start_settings_scroll_drag(&mut self, x: i32, y: i32) -> bool {
        if self.shell.active_tab != MainTab::Settings || self.shell.settings.is_none() {
            return false;
        }
        let Some(handle) = self.shell.main_handle else {
            return false;
        };
        let Ok(size) = handle.client_size() else {
            return false;
        };
        let dpi = handle.dpi().max(96);
        let max_scroll = settings_max_scroll_px(dpi);
        if max_scroll <= 0 {
            return false;
        }
        let layout = settings_layout(
            size.width,
            size.height,
            dpi,
            self.shell.settings_scroll.clamp(0, max_scroll),
        );
        let Some(geometry) = settings_scrollbar_geometry(&layout, size.width, dpi) else {
            return false;
        };
        let padding = scale_dip(6, dpi);
        let hit_rect = RectI::new(
            geometry.track.left - padding,
            geometry.track.top,
            geometry.track.right + padding,
            geometry.track.bottom,
        );
        let point = PointI::new(x, y);
        if !hit_rect.contains_point(point) {
            return false;
        }
        let grab_offset = if geometry.thumb.contains_point(point) {
            y.saturating_sub(geometry.thumb.top)
        } else {
            geometry.thumb.height() / 2
        };
        let drag = ScrollbarDrag {
            track: geometry.track,
            thumb_height: geometry.thumb.height(),
            grab_offset,
            max_scroll: max_scroll as usize,
        };
        self.shell.settings_scroll = (drag.offset_for_pointer(y) as i32).clamp(0, max_scroll);
        self.shell.settings_scroll_drag = Some(drag);
        self.shell.main_hovered = None;
        self.shell.main_pressed = None;
        true
    }

    /// Scrolls the settings page with the mouse wheel (64 DIP per notch) when
    /// the page is active (ADR-0053).
    pub(in crate::app) fn scroll_settings_by_wheel(&mut self, delta: i32) {
        let steps = delta / 120;
        if steps == 0 {
            return;
        }
        let Some(handle) = self.shell.main_handle else {
            return;
        };
        let dpi = handle.dpi();
        let max_scroll = settings_max_scroll_px(dpi);
        let step_px = scale_dip(SETTINGS_SCROLL_STEP_DIP, dpi);
        let next = (self.shell.settings_scroll - steps * step_px).clamp(0, max_scroll);
        if next != self.shell.settings_scroll {
            self.shell.settings_scroll = next;
            self.shell.main_hovered = None;
            self.shell.main_pressed = None;
            self.invalidate_main();
        }
    }

    fn clamp_settings_scroll(&mut self) {
        let Some(handle) = self.shell.main_handle else {
            return;
        };
        let max_scroll = settings_max_scroll_px(handle.dpi());
        self.shell.settings_scroll = self.shell.settings_scroll.clamp(0, max_scroll);
    }

    /// Adjusts the settings scroll offset so the focused row is fully visible
    /// inside the settings viewport (ADR-0053).
    fn ensure_settings_focus_visible(&mut self, control: MainControl) {
        let MainControl::Setting(control) = control else {
            return;
        };
        if matches!(
            control,
            SettingsControl::RestoreDefaults | SettingsControl::About
        ) {
            return;
        }
        let Some(handle) = self.shell.main_handle else {
            return;
        };
        let Ok(size) = handle.client_size() else {
            return;
        };
        let dpi = handle.dpi();
        let max_scroll = settings_max_scroll_px(dpi);
        let current = self.shell.settings_scroll.clamp(0, max_scroll);
        let layout = settings_layout(size.width, size.height, dpi, current);
        let rect = layout.rect(control);
        let viewport = layout.viewport;
        let mut next = current;
        if rect.top < viewport.top {
            next -= viewport.top - rect.top;
        } else if rect.bottom > viewport.bottom {
            next += rect.bottom - viewport.bottom;
        }
        let next = next.clamp(0, max_scroll);
        if next != self.shell.settings_scroll {
            self.shell.settings_scroll = next;
        }
    }

    pub(in crate::app) fn on_main_deactivated(&mut self) {
        let activated = self.shell.main_activated;
        self.shell.main_activated = false;
        let mut changed = false;
        self.shell.settings_scroll_drag = None;
        if self.shell.main_hovered.take().is_some() {
            changed = true;
        }
        if self.shell.main_pressed.take().is_some() {
            changed = true;
        }
        if changed {
            self.invalidate_main();
        }
        self.cancel_recording_if_active();
        // The initial inactive notification while a window is being shown can
        // arrive while our own popup is still foreground; only a real loss to
        // another window dismisses the tray popup (ADR-0081).
        let foreground_self = self.shell.main_handle.is_some_and(|handle| {
            dimple_win::window::foreground_window_raw() == handle.raw_handle()
        });
        if activated && self.shell.main_visible && !foreground_self {
            self.hide_main();
            self.shell.main_dismissed_at = Some(Instant::now());
        }
    }

    pub(in crate::app) fn close_main_window(&mut self) {
        self.cancel_recording_if_active();
        self.warn_pending_hotkey_conflicts();
        if self.shell.tray.is_some() {
            self.hide_main();
        } else {
            self.request_exit();
        }
    }

    pub(in crate::app) fn minimize_main_window(&mut self) {
        self.cancel_recording_if_active();
        self.warn_pending_hotkey_conflicts();
        // Minimize hides to the tray like closing does, so the window can
        // always be brought back from the tray icon. Without a tray there is
        // nowhere to hide, so it falls back to a real taskbar minimize.
        if self.shell.tray.is_some() {
            self.hide_main();
        } else if let Some(handle) = self.shell.main_handle {
            handle.minimize();
        }
    }

    pub(in crate::app) fn on_main_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        let recording = self
            .shell
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording);
        if recording {
            self.on_recording_key(virtual_key, modifiers);
            return;
        }
        match virtual_key {
            VK_TAB => self.cycle_focus(modifiers.shift),
            VK_RETURN | VK_SPACE => {
                if let Some(control) = self.shell.main_focused {
                    self.invoke_control(control);
                }
            }
            VK_ESCAPE if self.shell.active_tab != MainTab::Home => self.cancel_settings(),
            _ => {}
        }
    }

    pub(in crate::app) fn refresh_theme(&mut self) {
        let next = theme::system_theme();
        if next == self.shell.theme {
            return;
        }
        self.shell.theme = next;
        theme::apply_menu_theme(next);
        if let Some(handle) = self.shell.main_handle {
            theme::apply_title_bar_theme(handle, next);
        }
        self.invalidate_main();
        self.invalidate_history_panel();
        if self
            .capture
            .as_ref()
            .and_then(|capture| capture.toolbar.as_ref())
            .is_some()
        {
            self.show_toolbar();
        }
        log::info!("system theme changed to {:?}", next);
    }

    pub(in crate::app) fn cycle_focus(&mut self, backwards: bool) {
        let next = match self.shell.main_focused {
            Some(control) => control.next_in_tab(self.shell.active_tab, backwards),
            None if backwards => MainControl::last_for_tab(self.shell.active_tab),
            None => MainControl::first_for_tab(self.shell.active_tab),
        };
        self.shell.main_focused = Some(next);
        if self.shell.active_tab == MainTab::Settings && self.shell.settings.is_some() {
            self.ensure_settings_focus_visible(next);
        }
        self.invalidate_main();
    }

    pub(in crate::app) fn invoke_control(&mut self, control: MainControl) {
        match control {
            MainControl::Tab(tab) => self.activate_tab(tab),
            MainControl::Window(action) => self.invoke_window_action(action),
            MainControl::Home(action) => self.invoke_main_action(action),
            MainControl::Hotkey(control) => self.invoke_hotkey_control(control),
            MainControl::Setting(control) => self.invoke_settings_control(control),
        }
    }

    pub(in crate::app) fn activate_tab(&mut self, tab: MainTab) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        if self.shell.active_tab == tab {
            return;
        }
        match tab {
            MainTab::Home => {
                self.cancel_recording_if_active();
                if self.shell.active_tab == MainTab::Hotkey {
                    self.warn_pending_hotkey_conflicts();
                }
                self.close_settings_view();
                self.shell.main_focused = Some(MainControl::Tab(MainTab::Home));
                log::info!("main tab switched to home");
            }
            MainTab::Hotkey | MainTab::Settings => {
                self.cancel_recording_if_active();
                if self.shell.active_tab == MainTab::Hotkey && tab == MainTab::Settings {
                    self.warn_pending_hotkey_conflicts();
                }
                if self.shell.settings.is_none() {
                    self.shell.settings = Some(self.build_settings_ui());
                }
                self.shell.active_tab = tab;
                self.shell.main_hovered = None;
                self.shell.main_pressed = None;
                if tab == MainTab::Hotkey {
                    self.refresh_hotkey_conflicts();
                }
                self.invalidate_main();
                log::info!("main tab switched to {}", tab.label());
            }
        }
    }

    pub(in crate::app) fn header_surface(&self) -> HeaderSurface {
        // The hotkey tab counts the configured global hotkeys (ADR-0044).
        let configured = 1 + [
            self.hotkeys.pin.is_some(),
            self.hotkeys.history.is_some(),
            self.hotkeys.toggle_main.is_some(),
            self.hotkeys.close_pins.is_some(),
            self.hotkeys.open_settings.is_some(),
        ]
        .into_iter()
        .filter(|configured| *configured)
        .count() as u32;
        let mut tab_counts = [None; 3];
        tab_counts[1] = Some(configured);
        HeaderSurface {
            active_tab: self.shell.active_tab,
            hovered_tab: tab_of(self.shell.main_hovered),
            pressed_tab: tab_of(self.shell.main_pressed),
            focused_tab: tab_of(self.shell.main_focused),
            hovered_action: window_action_of(self.shell.main_hovered),
            pressed_action: window_action_of(self.shell.main_pressed),
            focused_action: window_action_of(self.shell.main_focused),
            tab_counts,
        }
    }

    pub(in crate::app) fn invoke_window_action(&mut self, action: WindowAction) {
        match action {
            WindowAction::HideToTray => {
                self.cancel_recording_if_active();
                if self.shell.tray.is_some() {
                    self.warn_pending_hotkey_conflicts();
                    self.hide_main();
                } else {
                    self.queue_alert("Dimple", "托盘不可用，无法隐藏窗口。");
                }
            }
            WindowAction::Exit => {
                self.cancel_recording_if_active();
                self.warn_pending_hotkey_conflicts();
                if self.context.config.exit_button_hides_to_tray {
                    self.minimize_to_tray_from_exit_button();
                } else {
                    self.request_exit();
                }
            }
        }
    }

    /// Exit button configured as "minimize to tray" (ADR-0046). Falls back to a
    /// real exit when the tray icon is unavailable so the button always works.
    fn minimize_to_tray_from_exit_button(&mut self) {
        if self.shell.tray.is_none() {
            self.request_exit();
            return;
        }
        self.hide_main();
    }

    pub(in crate::app) fn invoke_main_action(&mut self, action: MainAction) {
        match action {
            MainAction::StartCapture => self.start_capture(),
            MainAction::PinClipboard => self.try_pin_from_clipboard(),
            MainAction::OpenHistory => self.open_history_panel(),
            MainAction::OpenRecent(index) => self.open_history_entry(index),
        }
    }

    pub(in crate::app) fn ui_hit_test(&self, x: i32, y: i32) -> Option<MainControl> {
        let handle = self.shell.main_handle?;
        let size = handle.client_size().ok()?;
        let dpi = handle.dpi();
        let point = PointI::new(x, y);
        if let Some(tab) = tab_bar_layout(size.width, dpi).hit_test(point) {
            return Some(MainControl::Tab(tab));
        }
        if let Some(action) = header_actions_layout(size.width, dpi).hit_test(point) {
            return Some(MainControl::Window(action));
        }
        match self.shell.active_tab {
            MainTab::Home => {
                let recent_count = self.history.store.len().min(HOME_RECENT_COUNT);
                main_layout(size.width, size.height, dpi)
                    .hit_test_with_recent(point, recent_count)
                    .map(MainControl::Home)
            }
            MainTab::Hotkey => {
                self.shell.settings.as_ref()?;
                hotkey_layout(size.width, size.height, dpi)
                    .hit_test(point)
                    .map(MainControl::Hotkey)
            }
            MainTab::Settings => {
                self.shell.settings.as_ref()?;
                let scroll = self
                    .shell
                    .settings_scroll
                    .clamp(0, settings_max_scroll_px(dpi));
                settings_layout(size.width, size.height, dpi, scroll)
                    .hit_test(point)
                    .map(MainControl::Setting)
            }
        }
    }

    pub(in crate::app) fn invalidate_main(&self) {
        if let Some(handle) = self.shell.main_handle
            && let Err(error) = handle.invalidate()
        {
            log::warn!("failed to invalidate main window: {error}");
        }
    }

    pub(in crate::app) fn paint_main_window(&mut self) {
        let Some(handle) = self.shell.main_handle else {
            return;
        };
        let size = match handle.client_size() {
            Ok(size) => size,
            Err(error) => {
                log::warn!("failed to measure main window client area: {error}");
                return;
            }
        };
        let dpi = handle.dpi();
        let header = self.header_surface();
        let frame = match self.shell.active_tab {
            MainTab::Home => {
                self.sync_home_recent_thumbnails();
                let pin_hotkey = self
                    .hotkeys
                    .pin
                    .map(|binding| binding.to_string())
                    .unwrap_or_else(|| "未设置".to_owned());
                let history_hotkey = self
                    .hotkeys
                    .history
                    .map(|binding| binding.to_string())
                    .unwrap_or_else(|| "未设置".to_owned());
                let recent_copies = self.home_recent_views(HOME_RECENT_COUNT);
                let surface = MainWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.shell.theme,
                    header,
                    hovered: home_action_of(self.shell.main_hovered),
                    pressed: home_action_of(self.shell.main_pressed),
                    focused: home_action_of(self.shell.main_focused),
                    quick_pin_hotkey: &pin_hotkey,
                    quick_history_hotkey: &history_hotkey,
                    recent_copies: &recent_copies,
                };
                render_main_window(&surface)
            }
            MainTab::Hotkey => {
                let Some(settings) = self.shell.settings.as_ref() else {
                    return;
                };
                let describe = |field: HotkeyField,
                                current: Option<HotkeyBinding>|
                 -> (String, String, bool) {
                    let recording_here =
                        settings.recording && settings.recording_target == Some(field);
                    if recording_here {
                        let value =
                            settings
                                .recording_hint
                                .clone()
                                .unwrap_or_else(|| match field {
                                    HotkeyField::Capture => "请按下快捷键。".to_owned(),
                                    _ => "请按下快捷键，Backspace/Delete 清空。".to_owned(),
                                });
                        ("正在录制".to_owned(), value, false)
                    } else if let Some(conflict) = self.hotkey_conflict(field) {
                        (
                            "快捷键冲突".to_owned(),
                            conflict.attempted.to_string(),
                            true,
                        )
                    } else {
                        (
                            "当前热键".to_owned(),
                            current
                                .map(|binding| binding.to_string())
                                .unwrap_or_else(|| "未设置".to_owned()),
                            false,
                        )
                    }
                };
                let (capture_caption, capture_value, capture_conflict) =
                    describe(HotkeyField::Capture, Some(self.hotkeys.capture));
                let (pin_caption, pin_value, pin_conflict) =
                    describe(HotkeyField::Pin, self.hotkeys.pin);
                let (history_caption, history_value, history_conflict) =
                    describe(HotkeyField::History, self.hotkeys.history);
                let (toggle_main_caption, toggle_main_value, toggle_main_conflict) =
                    describe(HotkeyField::ToggleMain, self.hotkeys.toggle_main);
                let (close_pins_caption, close_pins_value, close_pins_conflict) =
                    describe(HotkeyField::ClosePins, self.hotkeys.close_pins);
                let (open_settings_caption, open_settings_value, open_settings_conflict) =
                    describe(HotkeyField::OpenSettings, self.hotkeys.open_settings);
                let surface = HotkeyWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.shell.theme,
                    header,
                    hotkey_caption: &capture_caption,
                    hotkey_value: &capture_value,
                    hotkey_recording: settings.recording
                        && settings.recording_target == Some(HotkeyField::Capture),
                    hotkey_conflict: capture_conflict,
                    pin_caption: &pin_caption,
                    pin_value: &pin_value,
                    pin_recording: settings.recording
                        && settings.recording_target == Some(HotkeyField::Pin),
                    pin_conflict,
                    history_caption: &history_caption,
                    history_value: &history_value,
                    history_recording: settings.recording
                        && settings.recording_target == Some(HotkeyField::History),
                    history_conflict,
                    toggle_main_caption: &toggle_main_caption,
                    toggle_main_value: &toggle_main_value,
                    toggle_main_recording: settings.recording
                        && settings.recording_target == Some(HotkeyField::ToggleMain),
                    toggle_main_conflict,
                    close_pins_caption: &close_pins_caption,
                    close_pins_value: &close_pins_value,
                    close_pins_recording: settings.recording
                        && settings.recording_target == Some(HotkeyField::ClosePins),
                    close_pins_conflict,
                    open_settings_caption: &open_settings_caption,
                    open_settings_value: &open_settings_value,
                    open_settings_recording: settings.recording
                        && settings.recording_target == Some(HotkeyField::OpenSettings),
                    open_settings_conflict,
                    hovered: hotkey_control_of(self.shell.main_hovered),
                    pressed: hotkey_control_of(self.shell.main_pressed),
                    focused: hotkey_control_of(self.shell.main_focused),
                };
                render_hotkey_window(&surface)
            }
            MainTab::Settings => {
                let Some(settings) = self.shell.settings.as_ref() else {
                    return;
                };
                let config = &self.context.config;
                let zoom = normalize_loupe_zoom(config.loupe_zoom);
                let loupe_zoom_label = format!("{zoom}×");
                let annotation_color =
                    crate::config::normalize_annotation_color(config.annotation_color);
                let annotation_width =
                    crate::config::normalize_annotation_width(config.annotation_width);
                let pin_opacity = crate::config::normalize_pin_opacity(config.pin_opacity);
                let annotation_width_label = format!("{annotation_width} px");
                let pin_opacity_label = format!("{pin_opacity}%");
                let history_storage =
                    crate::config::normalize_history_storage_mb(config.history_storage_mb);
                let history_retention =
                    crate::config::normalize_history_retention_days(config.history_retention_days);
                let history_storage_label = format!("{history_storage}");
                let history_retention_label = format!("{history_retention}");
                let scroll = self
                    .shell
                    .settings_scroll
                    .clamp(0, settings_max_scroll_px(dpi));
                let surface = SettingsWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.shell.theme,
                    header,
                    scroll_px: scroll,
                    autostart: config.autostart,
                    hide_ui: config.hide_ui_on_capture,
                    disable_notifications: config.disable_notifications,
                    exit_hides_to_tray: config.exit_button_hides_to_tray,
                    loupe_zoom_label: &loupe_zoom_label,
                    loupe_zoom_decrease_enabled: stepped_loupe_zoom(zoom, -1) != zoom,
                    loupe_zoom_increase_enabled: stepped_loupe_zoom(zoom, 1) != zoom,
                    annotation_color,
                    annotation_width_label: &annotation_width_label,
                    annotation_width_decrease_enabled: annotation_width
                        > crate::config::ANNOTATION_WIDTH_MIN_DIP,
                    annotation_width_increase_enabled: annotation_width
                        < crate::config::ANNOTATION_WIDTH_MAX_DIP,
                    pin_opacity_label: &pin_opacity_label,
                    pin_opacity_decrease_enabled: pin_opacity > crate::config::PIN_OPACITY_MIN,
                    pin_opacity_increase_enabled: pin_opacity < crate::config::PIN_OPACITY_MAX,
                    record_history: config.record_copy_history,
                    history_storage_label: &history_storage_label,
                    history_storage_decrease_enabled: crate::config::stepped_history_storage_mb(
                        history_storage,
                        -1,
                    ) != history_storage,
                    history_storage_increase_enabled: crate::config::stepped_history_storage_mb(
                        history_storage,
                        1,
                    ) != history_storage,
                    history_retention_label: &history_retention_label,
                    history_retention_decrease_enabled:
                        crate::config::stepped_history_retention_days(history_retention, -1)
                            != history_retention,
                    history_retention_increase_enabled:
                        crate::config::stepped_history_retention_days(history_retention, 1)
                            != history_retention,
                    clipboard_only_mode: config.clipboard_only_mode,
                    auto_update: config.check_updates_on_start,
                    update_title: &settings.update_title,
                    update_label: &settings.update_label,
                    hovered: setting_control_of(self.shell.main_hovered),
                    pressed: setting_control_of(self.shell.main_pressed),
                    focused: setting_control_of(self.shell.main_focused),
                };
                render_settings_window(&surface)
            }
        };
        match frame {
            Ok(frame) => {
                if let Err(error) = present_window_frame(handle, &frame) {
                    log::warn!("failed to present main window frame: {error}");
                }
            }
            Err(error) => log::warn!("failed to render main window frame: {error}"),
        }
    }

    pub(in crate::app) fn on_app_message(&mut self, message: u32, wparam: usize, lparam: isize) {
        if self.command_message != 0 && message == self.command_message {
            self.on_forwarded_command(wparam as u32);
            return;
        }
        if message == tray::CALLBACK_MESSAGE {
            if self.phase != Phase::Idle || self.exiting {
                return;
            }
            match tray::classify_notification(lparam) {
                // A single left click re-shows the control window; capture
                // stays on the hotkey and the tray menu (interaction spec 6).
                // One physical click can deliver several left-button flavors,
                // so activations within a short window are collapsed.
                Some(TrayEvent::Activate) => {
                    log::info!("tray icon activated");
                    self.on_tray_activate();
                }
                Some(TrayEvent::ContextMenu) => {
                    log::info!("tray context menu requested");
                    self.effects.push(Effect::TrayMenu {
                        anchor: tray::notification_anchor(wparam),
                    });
                }
                None => {
                    // Routine shell noise (raw button messages, hover popups,
                    // balloon lifecycle) is expected with version 4 callbacks;
                    // anything else should stay visible for diagnosis.
                    if !tray::is_routine_notification(lparam) {
                        log::info!("unhandled tray notification lparam={lparam:#x}");
                    }
                }
            }
            return;
        }
        if self.shell.taskbar_created_message != 0 && message == self.shell.taskbar_created_message
        {
            if let Some(tray) = self.shell.tray.as_mut()
                && let Err(error) = tray.reinstall()
            {
                log::warn!("failed to restore tray icon after Explorer restart: {error}");
            }
            return;
        }
        match decode_app_message(message, wparam, lparam, self.message_token) {
            Ok(Some(message)) => self.handle_app_message(message),
            Ok(None) => {
                if message >= crate::app::APP_MESSAGE_BASE {
                    log::warn!(
                        "ignored unknown application message {message:#x} with wparam={wparam:#x}"
                    );
                }
            }
            Err(reason) => log::warn!("{reason}"),
        }
    }

    fn handle_app_message(&mut self, message: AppMessage) {
        match message {
            AppMessage::CaptureReady => self.on_capture_ready(),
            AppMessage::CopyReady => self.on_copy_ready(),
            AppMessage::SaveReady => self.on_save_ready(),
            AppMessage::PinClipboardReady => self.on_pin_clipboard_ready(),
            AppMessage::PinCopyReady => self.on_pin_copy_ready(),
            AppMessage::PinSaveReady => self.on_pin_save_ready(),
            AppMessage::UpdateReady => self.on_update_ready(),
            AppMessage::WindowRefined => self.on_window_refined(),
            AppMessage::HistoryPreviewReady => self.on_history_preview_ready(),
            AppMessage::HistoryThumbnailReady => self.on_history_thumbnail_ready(),
            AppMessage::HistoryBackdropReady => self.on_history_backdrop_ready(),
            AppMessage::PinZoomReady => self.on_pin_zoom_ready(),
            AppMessage::HistoryCopyReady => self.on_history_copy_ready(),
            AppMessage::HistorySaveReady => self.on_history_save_ready(),
            AppMessage::ClipboardHistoryReady => self.on_clipboard_history_ready(),
            AppMessage::HistoryAnchorReady => self.on_history_anchor_ready(),
            AppMessage::TextCommit => {
                if self.history.edit.is_some() {
                    self.commit_history_edit();
                } else {
                    self.commit_text_edit();
                }
            }
            AppMessage::TextCancel => {
                if self.history.edit.is_some() {
                    self.cancel_history_edit(true);
                } else if self.history.search_input.is_some() {
                    self.on_history_search_cancel();
                } else {
                    self.cancel_text_edit();
                }
            }
            AppMessage::TextMoved { x, y } => self.on_text_input_moved(x, y),
            AppMessage::SearchChanged => {
                if self.history.search_input.is_some() {
                    self.on_history_search_changed();
                }
            }
            AppMessage::SearchCommit => {
                if self.history.search_input.is_some() {
                    self.on_history_search_commit();
                }
            }
            AppMessage::SearchBlur => {
                if self.history.search_input.is_some() {
                    self.on_history_search_blur();
                }
            }
        }
    }

    pub(in crate::app) fn on_forwarded_command(&mut self, command: u32) {
        if self.exiting {
            return;
        }
        // The installer and uninstaller must be able to stop a background
        // instance even while the settings page is recording a hotkey. Unlike
        // closing the main window, this ends the whole process cleanly.
        if command == single_instance::COMMAND_SHUTDOWN {
            self.request_exit();
            return;
        }
        let recording = self
            .shell
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording);
        if recording && command != single_instance::COMMAND_SETTINGS {
            return;
        }
        match command {
            single_instance::COMMAND_SHOW => {
                if self.phase == Phase::Idle {
                    self.show_primary_window();
                }
            }
            single_instance::COMMAND_CAPTURE => self.start_capture(),
            single_instance::COMMAND_SETTINGS => self.open_settings(),
            single_instance::COMMAND_PIN_CLIPBOARD => self.try_pin_from_clipboard(),
            _ => log::warn!("unknown forwarded command {command}"),
        }
    }

    pub(in crate::app) fn apply_tray_menu_choice(&mut self, choice: TrayMenuChoice) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        match choice {
            TrayMenuChoice::ShowWindow => self.show_primary_window(),
            TrayMenuChoice::Capture => self.start_capture(),
            TrayMenuChoice::PinClipboard => self.try_pin_from_clipboard(),
            TrayMenuChoice::History => self.open_history_panel(),
            TrayMenuChoice::Settings => self.open_settings(),
            TrayMenuChoice::Exit => self.request_exit(),
        }
    }

    pub(in crate::app) fn show_main(&mut self) {
        if self.phase != Phase::Idle || self.exiting {
            return;
        }
        self.hide_history_panel();
        if let Some(handle) = self.shell.main_handle {
            if !self.shell.main_visible {
                self.shell.main_activated = false;
            }
            self.shell.main_dismissed_at = None;
            // show_restored: SW_SHOW alone cannot bring back a minimized
            // window, which made the window appear unrecoverable from the tray.
            handle.show_restored();
            if !handle.activate() {
                // The visible tray-menu helper can take foreground even while
                // the hidden control window cannot; once this thread owns the
                // foreground, handing it to the main window succeeds.
                if let Some(host) = self.shell.tray_menu_host.as_ref().map(Window::handle) {
                    let _ = host.activate();
                    let _ = handle.activate();
                }
            }
            let _ = handle.focus();
            self.shell.main_visible = true;
            self.shell.main_activated = handle.is_foreground();
            self.shell.main_hovered = None;
            self.shell.main_pressed = None;
            self.invalidate_main();
        }
        self.refresh_hotkey_conflicts();
    }

    /// Shows the fixed shortcut reference in a GPUI modal dialog
    /// (ADR-0083), scrollable for the full grouped reference.
    pub(in crate::app) fn show_shortcuts_overview(&mut self) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        self.cancel_recording_if_active();
        let title = "快捷键一览";
        let message = shortcuts::reference_text();
        log::warn!("dialog ({title}): {message}");
        self.effects.push(Effect::Alert {
            title: title.to_owned(),
            message,
            icon: DialogIcon::Info,
            scrollable: true,
        });
        log::info!("shortcut reference dialog requested");
    }

    pub(in crate::app) fn hide_main(&mut self) {
        if let Some(handle) = self.shell.main_handle {
            handle.hide();
        }
        self.shell.main_visible = false;
        self.shell.main_activated = false;
        self.shell.main_hovered = None;
        self.shell.main_pressed = None;
    }

    /// Former inline status messages are logged only; user-visible reminders
    /// use native system dialogs or tray notifications (ADR-0048).
    pub(in crate::app) fn set_status(&mut self, text: &str) {
        log::info!("status: {text}");
    }

    pub(in crate::app) fn queue_alert(&mut self, title: &str, message: &str) {
        self.queue_dialog(title, message, DialogIcon::Warning);
    }

    pub(in crate::app) fn queue_info(&mut self, title: &str, message: &str) {
        self.queue_dialog(title, message, DialogIcon::Info);
    }

    fn queue_dialog(&mut self, title: &str, message: &str, icon: DialogIcon) {
        log::warn!("dialog ({title}): {message}");
        self.effects.push(Effect::Alert {
            title: title.to_owned(),
            message: message.to_owned(),
            icon,
            scrollable: false,
        });
    }

    pub(in crate::app) fn request_exit(&mut self) {
        if self.exiting {
            return;
        }
        self.exiting = true;
        self.drop_text_edit();
        self.restore_session_ime();
        self.drain_pending_saves_for_exit();
        self.cancel_all_background_jobs();
        self.update.prepared = None;
        self.persist_copy_history();
        self.history.store.clear();
        self.pin_ui.pins.clear();
        self.editing_pin_id = None;
        self.editing_history_image = None;
        self.reopen_history_after_edit = None;
        self.effects.clear();
        self.capture = None;
        self.gpu = None;
        clear_text_raster_cache();
        self.shell.settings = None;
        self.shell.active_tab = MainTab::Home;
        self.phase = Phase::Idle;
        self.restore_main = false;
        self.unregister_hotkeys(true);
        self.shell.tray = None;
        self.shell.tray_menu_host = None;
        self.release_history_panel();
        log::info!("Dimple exit requested");
        request_quit();
    }

    pub(in crate::app) fn shutdown(&mut self) {
        self.drop_text_edit();
        self.restore_session_ime();
        self.drain_pending_saves_for_exit();
        self.cancel_all_background_jobs();
        self.update.prepared = None;
        if !self.exiting {
            self.persist_copy_history();
        }
        self.history.store.clear();
        self.pin_ui.pins.clear();
        self.editing_pin_id = None;
        self.editing_history_image = None;
        self.reopen_history_after_edit = None;
        self.effects.clear();
        self.capture = None;
        self.gpu = None;
        self.shell.settings = None;
        self.shell.active_tab = MainTab::Home;
        self.restore_main = false;
        self.unregister_hotkeys(false);
        self.shell.tray = None;
        self.shell.tray_menu_host = None;
        self.release_history_panel();
    }

    pub(in crate::app) fn unregister_hotkeys(&mut self, log_errors: bool) {
        let Some(handle) = self.shell.main_handle else {
            self.hotkeys.capture_id = None;
            self.hotkeys.pin_id = None;
            self.hotkeys.history_id = None;
            self.hotkeys.toggle_main_id = None;
            self.hotkeys.close_pins_id = None;
            self.hotkeys.open_settings_id = None;
            return;
        };
        if let Some(id) = self.hotkeys.capture_id.take()
            && let Err(error) = hotkey::unregister(handle, id)
            && log_errors
        {
            log::warn!("failed to unregister capture hotkey: {error}");
        }
        if let Some(id) = self.hotkeys.pin_id.take()
            && let Err(error) = hotkey::unregister(handle, id)
            && log_errors
        {
            log::warn!("failed to unregister pin hotkey: {error}");
        }
        if let Some(id) = self.hotkeys.history_id.take()
            && let Err(error) = hotkey::unregister(handle, id)
            && log_errors
        {
            log::warn!("failed to unregister history hotkey: {error}");
        }
        if let Some(id) = self.hotkeys.toggle_main_id.take()
            && let Err(error) = hotkey::unregister(handle, id)
            && log_errors
        {
            log::warn!("failed to unregister toggle-main hotkey: {error}");
        }
        if let Some(id) = self.hotkeys.close_pins_id.take()
            && let Err(error) = hotkey::unregister(handle, id)
            && log_errors
        {
            log::warn!("failed to unregister close-pins hotkey: {error}");
        }
        if let Some(id) = self.hotkeys.open_settings_id.take()
            && let Err(error) = hotkey::unregister(handle, id)
            && log_errors
        {
            log::warn!("failed to unregister open-settings hotkey: {error}");
        }
    }

    pub(in crate::app) fn notify_tray(&self, title: &str, message: &str) {
        if self.context.config.disable_notifications {
            // Interaction spec 6: the switch only suppresses the popup; every
            // failure is already logged and shown in a status line.
            log::info!("tray notification suppressed ({title}): {message}");
            return;
        }
        if let Some(tray) = self.shell.tray.as_ref()
            && let Err(error) = tray.notify(title, message)
        {
            log::warn!("failed to show tray notification: {error}");
        }
    }

    fn on_tray_activate(&mut self) {
        let now = Instant::now();
        match tray_main_action(
            now,
            self.shell.last_tray_activate,
            self.shell.main_visible,
            self.shell.main_dismissed_at,
        ) {
            TrayMainAction::IgnoreDebounce => {}
            TrayMainAction::Hide => {
                self.shell.last_tray_activate = Some(now);
                self.hide_main();
                self.shell.main_dismissed_at = Some(now);
            }
            TrayMainAction::SuppressDismiss => {
                self.shell.last_tray_activate = Some(now);
            }
            TrayMainAction::Show => {
                self.shell.last_tray_activate = Some(now);
                self.shell.main_dismissed_at = None;
                self.show_primary_window();
            }
        }
    }

    pub(in crate::app) fn show_primary_window(&mut self) {
        self.show_main();
    }

    pub(in crate::app) fn toggle_main_window(&mut self) {
        if self.phase != Phase::Idle || self.exiting {
            return;
        }
        if self.shell.main_visible {
            self.invoke_window_action(WindowAction::HideToTray);
        } else {
            self.show_primary_window();
        }
    }

    pub(in crate::app) fn apply_startup_command(&mut self, command: StartupCommand) {
        match command {
            StartupCommand::Show | StartupCommand::Background | StartupCommand::Shutdown => {}
            StartupCommand::Capture => self.start_capture(),
            StartupCommand::Settings => self.open_settings(),
            StartupCommand::PinClipboard => self.try_pin_from_clipboard(),
        }
    }
}

pub(in crate::app) fn tab_of(control: Option<MainControl>) -> Option<MainTab> {
    match control {
        Some(MainControl::Tab(tab)) => Some(tab),
        _ => None,
    }
}

pub(in crate::app) fn home_action_of(control: Option<MainControl>) -> Option<MainAction> {
    match control {
        Some(MainControl::Home(action)) => Some(action),
        _ => None,
    }
}

pub(in crate::app) fn window_action_of(control: Option<MainControl>) -> Option<WindowAction> {
    match control {
        Some(MainControl::Window(action)) => Some(action),
        _ => None,
    }
}

pub(in crate::app) fn hotkey_control_of(control: Option<MainControl>) -> Option<HotkeyControl> {
    match control {
        Some(MainControl::Hotkey(control)) => Some(control),
        _ => None,
    }
}

pub(in crate::app) fn setting_control_of(control: Option<MainControl>) -> Option<SettingsControl> {
    match control {
        Some(MainControl::Setting(control)) => Some(control),
        _ => None,
    }
}

fn dialog_owner(state: &App) -> Option<WindowHandle> {
    if state.exiting {
        return None;
    }
    // The copy history panel is topmost; own native dialogs by it while
    // visible so the dialog is never covered (ADR-0056).
    let history_owner = if state.history.visible {
        state.history.handle.filter(|handle| handle.is_valid())
    } else {
        None
    };
    history_owner.or_else(|| state.shell.main_handle.filter(|_| state.shell.main_visible))
}

pub(in crate::app) fn run_effect(app: &Rc<RefCell<App>>, effect: Effect) {
    match effect {
        Effect::Alert {
            title,
            message,
            icon,
            scrollable,
        } => {
            let owner = {
                let state = app.borrow();
                if state.exiting {
                    return;
                }
                dialog_owner(&state)
            };
            {
                let _modal = ModalScope::enter();
                if let Err(error) = show_message_dialog(owner, &title, &message, icon, scrollable) {
                    log::error!("failed to show GPUI message dialog: {error}");
                }
            }
            if let Some(handle) = owner.filter(|handle| handle.is_valid()) {
                let _ = handle.activate();
                let _ = handle.focus();
            }
        }
        Effect::ConfirmUpdateInstall { version } => {
            let (owner, can_confirm) = {
                let state = app.borrow();
                (
                    dialog_owner(&state),
                    !state.exiting
                        && state.phase == Phase::Idle
                        && state
                            .update
                            .prepared
                            .as_ref()
                            .is_some_and(|prepared| prepared.version == version),
                )
            };
            if !can_confirm {
                return;
            }
            let accepted = {
                let _modal = ModalScope::enter();
                match show_confirm_dialog(
                    owner,
                    "Dimple 更新",
                    &format!("新版本 v{version} 已下载。是否立即安装并重启 Dimple？"),
                    DialogIcon::Question,
                    "立即安装",
                    "稍后",
                ) {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        log::error!("failed to show GPUI confirm dialog: {error}");
                        false
                    }
                }
            };
            if let Some(handle) = owner.filter(|handle| handle.is_valid()) {
                let _ = handle.activate();
                let _ = handle.focus();
            }
            if accepted {
                let effects = {
                    let mut state = app.borrow_mut();
                    state.accept_update_install(&version);
                    state.take_effects()
                };
                for effect in effects {
                    run_effect(app, effect);
                }
            }
        }
        Effect::TrayMenu { anchor } => {
            let prepared = {
                let state = app.borrow();
                if state.exiting || state.phase != Phase::Idle {
                    None
                } else {
                    state
                        .shell
                        .tray_menu_host
                        .as_ref()
                        .map(Window::handle)
                        .or(state.shell.main_handle)
                        .map(|owner| {
                            (
                                owner,
                                state.hotkeys.capture.to_string(),
                                state.hotkeys.pin.map(|binding| binding.to_string()),
                                state.hotkeys.history.map(|binding| binding.to_string()),
                                state.hotkeys.toggle_main.map(|binding| binding.to_string()),
                                state.hotkeys.close_pins.map(|binding| binding.to_string()),
                                state
                                    .hotkeys
                                    .open_settings
                                    .map(|binding| binding.to_string()),
                            )
                        })
                }
            };
            let Some((
                owner,
                capture_hotkey,
                pin_hotkey,
                history_hotkey,
                toggle_main_hotkey,
                close_pins_hotkey,
                open_settings_hotkey,
            )) = prepared
            else {
                return;
            };
            let menu_result = {
                let _modal = ModalScope::enter();
                let hotkeys = TrayHotkeys {
                    capture: &capture_hotkey,
                    pin: pin_hotkey.as_deref(),
                    history: history_hotkey.as_deref(),
                    toggle_main: toggle_main_hotkey.as_deref(),
                    close_pins: close_pins_hotkey.as_deref(),
                    open_settings: open_settings_hotkey.as_deref(),
                };
                tray::show_menu(owner, anchor, &hotkeys)
            };
            match menu_result {
                Ok(Some(choice)) => {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.apply_tray_menu_choice(choice);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(app, effect);
                    }
                }
                Ok(None) => {}
                Err(error) => log::warn!("tray menu failed: {error}"),
            }
        }
        Effect::SaveDialog { owner } => {
            let (initial_directory, initial_file_name) = {
                let mut state = app.borrow_mut();
                state.hide_toolbar();
                let directory = state
                    .last_save_dir
                    .clone()
                    .filter(|path| path.is_dir())
                    .or_else(|| pictures_dir().ok());
                (directory, format!("Dimple_{}.png", local_file_timestamp()))
            };

            if owner.is_valid() {
                let _ = owner.activate();
                let _ = owner.focus();
            }
            let result = {
                let _modal = ModalScope::enter();
                filedialog::save_png_dialog(owner, initial_directory.as_deref(), &initial_file_name)
            };
            if owner.is_valid() {
                let _ = owner.focus();
            }

            let mut state = app.borrow_mut();
            match result {
                Ok(Some(path)) => state.start_save(path),
                Ok(None) => {
                    state.refresh_selection_hint();
                    state.show_toolbar();
                }
                Err(error) => {
                    log::warn!("save dialog failed: {error}");
                    state.show_capture_hint("无法打开保存对话框；请 Ctrl+S 重试。".to_owned());
                    state.show_toolbar();
                }
            }
        }
        Effect::PinMenu {
            pin_id,
            owner,
            allow_reset,
            allow_edit,
        } => {
            let exists = {
                let state = app.borrow();
                !state.exiting && state.pin_ui.pins.iter().any(|pin| pin.id == pin_id)
            };
            if !exists {
                return;
            }
            let menu_result = {
                let _modal = ModalScope::enter();
                pin::show_pin_menu(owner, allow_reset, allow_edit)
            };
            match menu_result {
                Ok(Some(choice)) => {
                    let effects = {
                        let mut state = app.borrow_mut();
                        if state.exiting {
                            Vec::new()
                        } else {
                            match choice {
                                pin::PinMenuChoice::Edit => {
                                    state.begin_pin_edit(pin_id);
                                    Vec::new()
                                }
                                pin::PinMenuChoice::Copy => {
                                    state.begin_pin_copy(pin_id);
                                    Vec::new()
                                }
                                pin::PinMenuChoice::SaveAs => {
                                    state.queue_pin_save_dialog(pin_id, owner);
                                    state.take_effects()
                                }
                                pin::PinMenuChoice::ResetZoom => {
                                    if let Err(error) =
                                        state.set_pin_zoom(pin_id, PIN_DEFAULT_ZOOM, None)
                                    {
                                        state.pin_operation_failed(&format!(
                                            "无法重置贴图缩放：{error}"
                                        ));
                                    }
                                    Vec::new()
                                }
                                pin::PinMenuChoice::Close => {
                                    state.close_pin(pin_id);
                                    Vec::new()
                                }
                            }
                        }
                    };
                    for effect in effects {
                        run_effect(app, effect);
                    }
                }
                Ok(None) => {}
                Err(error) => log::warn!("pin menu failed: {error}"),
            }
        }
        Effect::HistoryMenu { owner, key } => {
            let prepared = {
                let state = app.borrow();
                state.history_menu_state(&key)
            };
            let Some(availability) = prepared else {
                return;
            };
            let menu_result = {
                let _modal = ModalScope::enter();
                history_menu::show_history_menu(
                    owner,
                    history_menu::HistoryMenuOptions {
                        is_image: availability.is_image,
                        allow_edit: availability.allow_edit,
                        allow_copy: availability.allow_copy,
                        allow_save_as: availability.allow_save_as,
                        allow_pin: availability.allow_pin,
                        allow_delete: availability.allow_delete,
                        pinned: availability.pinned,
                        allow_toggle_pin: availability.allow_toggle_pin,
                    },
                )
            };
            match menu_result {
                Ok(Some(choice)) => {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.apply_history_menu_choice(key, choice);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(app, effect);
                    }
                }
                Ok(None) => {}
                Err(error) => log::warn!("history menu failed: {error}"),
            }
        }
        Effect::HistorySaveDialog { key } => {
            let prepared = {
                let state = app.borrow();
                if state.exiting {
                    None
                } else {
                    state.history.handle.and_then(|owner| {
                        let index = state.history.store.index_of(&key)?;
                        if !matches!(
                            state.history.store.get(index),
                            Some(CopyHistoryEntry::Image { .. })
                        ) {
                            return None;
                        }
                        let directory = state
                            .last_save_dir
                            .clone()
                            .filter(|path| path.is_dir())
                            .or_else(|| pictures_dir().ok());
                        Some((
                            owner,
                            directory,
                            format!("Dimple_{}.png", local_file_timestamp()),
                        ))
                    })
                }
            };
            let Some((owner, initial_directory, initial_file_name)) = prepared else {
                return;
            };
            if owner.is_valid() {
                let _ = owner.activate();
                let _ = owner.focus();
            }
            let result = {
                let _modal = ModalScope::enter();
                filedialog::save_png_dialog(owner, initial_directory.as_deref(), &initial_file_name)
            };
            if owner.is_valid() {
                let _ = owner.focus();
            }
            let mut state = app.borrow_mut();
            match result {
                Ok(Some(path)) => state.start_history_save(key, path),
                Ok(None) => {}
                Err(error) => {
                    log::warn!("history save dialog failed: {error}");
                    if state.history.visible {
                        state.history.status = "无法打开保存对话框；请重试。".to_owned();
                        state.invalidate_history_panel();
                    }
                }
            }
        }
        Effect::PinSaveDialog { pin_id, owner } => {
            let prepared = {
                let state = app.borrow();
                if state.exiting {
                    None
                } else {
                    state
                        .pin_ui
                        .pins
                        .iter()
                        .find(|pin| pin.id == pin_id)
                        .map(|_| {
                            let directory = state
                                .last_save_dir
                                .clone()
                                .filter(|path| path.is_dir())
                                .or_else(|| pictures_dir().ok());
                            (directory, format!("Dimple_{}.png", local_file_timestamp()))
                        })
                }
            };
            let Some((initial_directory, initial_file_name)) = prepared else {
                return;
            };
            if owner.is_valid() {
                let _ = owner.activate();
                let _ = owner.focus();
            }
            let result = {
                let _modal = ModalScope::enter();
                filedialog::save_png_dialog(owner, initial_directory.as_deref(), &initial_file_name)
            };
            if owner.is_valid() {
                let _ = owner.focus();
            }
            let mut state = app.borrow_mut();
            match result {
                Ok(Some(path)) => state.start_pin_save(pin_id, path),
                Ok(None) => {}
                Err(error) => {
                    log::warn!("pin save dialog failed: {error}");
                    state.pin_operation_failed("无法打开保存对话框；请重试。");
                }
            }
        }
        Effect::ShowAboutDialog => run_about_effect(app),
    }
}

pub(in crate::app) fn tray_tooltip(hotkey: &str, pin_hotkey: Option<&str>) -> String {
    match pin_hotkey {
        Some(pin) => format!("Dimple ·{hotkey} 截图，{pin} 贴图"),
        None => format!("Dimple ·{hotkey} 截图"),
    }
}

/// Startup notices that must be visible without a console: degraded config
/// loading and an incomplete update from the previous launch.
pub(in crate::app) fn startup_notices(context: &crate::AppContext) -> Vec<String> {
    let mut notices = Vec::new();
    if let Some(notice) = context.config_source.startup_notice() {
        notices.push(notice);
    }
    if let Some(notice) = &context.update_failure {
        notices.push(notice.clone());
    }
    notices
}

pub(in crate::app) fn canvas_window_bounds(client_width_dip: i32, client_height_dip: i32) -> RectI {
    if let Ok(monitors) = enumerate_monitors()
        && let Some(primary) = monitors.into_iter().find(|monitor| monitor.is_primary)
    {
        let dpi = primary.dpi.max(96);
        let client_width = scale_dip(client_width_dip, dpi);
        let client_height = scale_dip(client_height_dip, dpi);
        let (outer_width, outer_height) =
            match outer_size_for_client(WindowKind::Canvas, client_width, client_height, dpi) {
                Ok(size) => size,
                Err(error) => {
                    log::warn!("failed to measure window frame: {error}");
                    (client_width, client_height)
                }
            };
        let work = primary.work_area;
        // Dock to the bottom-right of the work area, clear of the taskbar
        // (ADR-0026); clamp keeps an oversized window inside the work area.
        let x = (work.right - outer_width).max(work.left);
        let y = (work.bottom - outer_height).max(work.top);
        return RectI::from_xywh(x, y, outer_width, outer_height);
    }
    RectI::from_xywh(
        160,
        160,
        scale_dip(client_width_dip, 96),
        scale_dip(client_height_dip, 96),
    )
}

pub(in crate::app) fn main_window_bounds() -> RectI {
    canvas_window_bounds(MAIN_CLIENT_WIDTH_DIP, MAIN_CLIENT_HEIGHT_DIP)
}
