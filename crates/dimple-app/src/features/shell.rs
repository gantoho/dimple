//! Shell slice: startup, main window, tray, single-instance, hotkey routing and effects.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dimple_core::{PointI, RectI};
use dimple_render::clear_text_raster_cache;
use dimple_render::overlay::stepped_loupe_zoom;
use dimple_win::app_ui::{
    HeaderSurface, HotkeyControl, HotkeyWindowSurface, MAIN_CLIENT_HEIGHT_DIP,
    MAIN_CLIENT_WIDTH_DIP, MainAction, MainControl, MainTab, MainWindowSurface,
    SHORTCUTS_CLIENT_HEIGHT_DIP, SHORTCUTS_CLIENT_WIDTH_DIP, SettingsControl,
    SettingsWindowSurface, ShortcutsLayout, ShortcutsWindowSurface, WindowAction,
    header_actions_layout, hotkey_layout, main_layout, render_hotkey_window, render_main_window,
    render_settings_window, render_shortcuts_window, scroll_shortcut_rows, settings_layout,
    shortcuts_layout, tab_bar_layout,
};
use dimple_win::client::present_window_frame;
use dimple_win::hotkey::HotkeyBinding;
use dimple_win::monitor::enumerate_monitors;
use dimple_win::os::{local_file_timestamp, random_u64};
use dimple_win::paths::pictures_dir;
use dimple_win::tray::{TrayEvent, TrayHotkeys, TrayIcon, TrayMenuChoice};
use dimple_win::window::{
    KeyModifiers, ModalScope, Window, WindowConfig, WindowEvent, WindowEventKind, WindowKind,
    offscreen_helper_bounds, outer_size_for_client, request_quit,
};
use dimple_win::{autostart, filedialog, hotkey, pin, single_instance, text_input, theme, tray};

use crate::StartupError;
use crate::app::{
    App, Effect, MSG_CAPTURE_READY, MSG_COPY_READY, MSG_HISTORY_BACKDROP_READY,
    MSG_HISTORY_PREVIEW_READY, MSG_HISTORY_THUMBNAIL_READY, MSG_PIN_CLIPBOARD_READY,
    MSG_PIN_COPY_READY, MSG_PIN_SAVE_READY, MSG_PIN_ZOOM_READY, MSG_SAVE_READY, MSG_UPDATE_READY,
    MSG_WINDOW_REFINED, Phase, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB, scale_dip,
};
use crate::cli::StartupCommand;

use super::history::history_panel_bounds;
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

impl App {
    pub(in crate::app) fn create_ui(&mut self, show_main: bool) -> Result<(), StartupError> {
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
        self.capture_hotkey = capture_hotkey;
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
        self.pin_hotkey = pin_hotkey;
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
        self.history_hotkey = history_hotkey;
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
        self.toggle_main_hotkey = toggle_main_hotkey;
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
        self.close_pins_hotkey = close_pins_hotkey;
        let close_pins_text = close_pins_hotkey.map(|binding| binding.to_string());
        if close_pins_config_error.is_some() {
            self.context.config.hotkeys.close_pins = close_pins_text.clone();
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

        self._main_window = Some(window);
        self.main_handle = Some(handle);
        theme::apply_title_bar_theme(handle, self.theme);

        if show_main {
            handle.show();
            handle.activate();
            let _ = handle.focus();
            self.main_visible = true;
        }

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
        match capture_hotkey.register(handle, HOTKEY_CAPTURE) {
            Ok(()) => {
                self.capture_hotkey_id = Some(HOTKEY_CAPTURE);
                log::info!("registered capture hotkey {hotkey_text}");
            }
            Err(error) => {
                log::warn!("failed to register capture hotkey {hotkey_text}: {error}");
                setup_errors.push(format!("截图热键 {hotkey_text} 注册失败：{error}"));
            }
        }
        if let Some(binding) = pin_hotkey {
            match binding.register(handle, HOTKEY_PIN) {
                Ok(()) => {
                    self.pin_hotkey_id = Some(HOTKEY_PIN);
                    log::info!("registered pin hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register pin hotkey {binding}: {error}");
                    setup_errors.push(format!("贴图热键 {binding} 注册失败：{error}"));
                }
            }
        }
        if let Some(binding) = history_hotkey {
            match binding.register(handle, HOTKEY_HISTORY) {
                Ok(()) => {
                    self.history_hotkey_id = Some(HOTKEY_HISTORY);
                    log::info!("registered history hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register history hotkey {binding}: {error}");
                    setup_errors.push(format!("历史热键 {binding} 注册失败：{error}"));
                }
            }
        }
        if let Some(binding) = toggle_main_hotkey {
            match binding.register(handle, HOTKEY_TOGGLE_MAIN) {
                Ok(()) => {
                    self.toggle_main_hotkey_id = Some(HOTKEY_TOGGLE_MAIN);
                    log::info!("registered toggle-main hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register toggle-main hotkey {binding}: {error}");
                    setup_errors.push(format!("窗口热键 {binding} 注册失败：{error}"));
                }
            }
        }
        if let Some(binding) = close_pins_hotkey {
            match binding.register(handle, HOTKEY_CLOSE_PINS) {
                Ok(()) => {
                    self.close_pins_hotkey_id = Some(HOTKEY_CLOSE_PINS);
                    log::info!("registered close-pins hotkey {binding}");
                }
                Err(error) => {
                    log::warn!("failed to register close-pins hotkey {binding}: {error}");
                    setup_errors.push(format!("关闭贴图热键 {binding} 注册失败：{error}"));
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
                self.history_handle = Some(window.handle());
                self._history_window = Some(window);
            }
            Err(error) => {
                log::warn!("failed to create copy history panel window: {error}");
            }
        }

        match TrayIcon::install(handle, &tray_tooltip(&hotkey_text, pin_text.as_deref())) {
            Ok(tray) => {
                self.taskbar_created_message = tray::taskbar_created_message().unwrap_or(0);
                self.tray = Some(tray);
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
                        self.tray_menu_host = Some(host);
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

        if !show_main && self.tray.is_none() {
            handle.show();
            handle.activate();
            let _ = handle.focus();
            self.main_visible = true;
        }

        if !setup_errors.is_empty() && self.tray.is_some() {
            self.notify_tray("Dimple 启动", &setup_errors.join("；"));
        }

        if !setup_errors.is_empty() {
            self.set_status(&setup_errors.join("；"));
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
        if let Some(handle) = self.main_handle {
            let _ = handle.move_to(main_window_bounds());
        }
    }

    pub(in crate::app) fn on_main_event(&mut self, event: WindowEvent) {
        if self.exiting {
            return;
        }
        match event.kind {
            WindowEventKind::HotKey { id } => {
                if Some(id) == self.capture_hotkey_id {
                    self.start_capture();
                } else if Some(id) == self.pin_hotkey_id {
                    self.on_pin_hotkey();
                } else if Some(id) == self.history_hotkey_id {
                    self.open_history_panel();
                } else if Some(id) == self.toggle_main_hotkey_id {
                    self.toggle_main_window();
                } else if Some(id) == self.close_pins_hotkey_id {
                    self.close_all_pins();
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
            WindowEventKind::DpiChanged { .. } => {
                self.reposition_main_bottom_right();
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
            _ => {}
        }
        self.on_main_view_event(event);
    }

    pub(in crate::app) fn on_main_view_event(&mut self, event: WindowEvent) {
        match event.kind {
            WindowEventKind::Paint => self.paint_main_window(),
            WindowEventKind::Size { .. } => self.invalidate_main(),
            WindowEventKind::MouseMove { x, y, .. } => {
                let next = self.ui_hit_test(x, y);
                if self.main_hovered != next {
                    self.main_hovered = next;
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseLeave => {
                if self.main_hovered.take().is_some() {
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseDown { x, y, .. } => {
                if let Some(control) = self.ui_hit_test(x, y) {
                    self.main_pressed = Some(control);
                    self.main_focused = Some(control);
                    self.invalidate_main();
                }
            }
            WindowEventKind::MouseUp { x, y, .. } => {
                let pressed = self.main_pressed.take();
                if pressed.is_some() {
                    self.invalidate_main();
                }
                if let Some(pressed) = pressed {
                    if self.ui_hit_test(x, y) == Some(pressed) {
                        self.invoke_control(pressed);
                    }
                }
            }
            WindowEventKind::KeyDown {
                virtual_key,
                modifiers,
            } => self.on_main_key(virtual_key, modifiers),
            _ => {}
        }
    }

    pub(in crate::app) fn on_main_deactivated(&mut self) {
        let mut changed = false;
        if self.main_hovered.take().is_some() {
            changed = true;
        }
        if self.main_pressed.take().is_some() {
            changed = true;
        }
        if changed {
            self.invalidate_main();
        }
        self.cancel_recording_if_active("窗口失去激活，已取消录制。");
    }

    pub(in crate::app) fn close_main_window(&mut self) {
        self.cancel_recording_if_active("窗口关闭到托盘，已取消录制。");
        if self.tray.is_some() {
            self.hide_main();
        } else {
            self.request_exit();
        }
    }

    pub(in crate::app) fn minimize_main_window(&mut self) {
        self.cancel_recording_if_active("窗口已最小化，已取消录制。");
        // Minimize hides to the tray like closing does, so the window can
        // always be brought back from the tray icon. Without a tray there is
        // nowhere to hide, so it falls back to a real taskbar minimize.
        if self.tray.is_some() {
            self.hide_main();
            let hotkey = self.capture_hotkey.to_string();
            self.set_status(&format!(
                "已收进托盘；按{hotkey} 截图，左键单击托盘图标重新显示窗口，右键打开菜单。"
            ));
        } else if let Some(handle) = self.main_handle {
            handle.minimize();
        }
    }

    pub(in crate::app) fn on_main_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        let recording = self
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
                if let Some(control) = self.main_focused {
                    self.invoke_control(control);
                }
            }
            VK_ESCAPE if self.active_tab != MainTab::Home => self.cancel_settings(),
            _ => {}
        }
    }

    pub(in crate::app) fn refresh_theme(&mut self) {
        let next = theme::system_theme();
        if next == self.theme {
            return;
        }
        self.theme = next;
        if let Some(handle) = self.main_handle {
            theme::apply_title_bar_theme(handle, next);
        }
        self.invalidate_main();
        self.invalidate_history_panel();
        log::info!("system theme changed to {:?}", next);
    }

    pub(in crate::app) fn cycle_focus(&mut self, backwards: bool) {
        let next = match self.main_focused {
            Some(control) => control.next_in_tab(self.active_tab, backwards),
            None if backwards => MainControl::last_for_tab(self.active_tab),
            None => MainControl::first_for_tab(self.active_tab),
        };
        self.main_focused = Some(next);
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
        if self.active_tab == tab {
            return;
        }
        match tab {
            MainTab::Home => {
                self.cancel_recording_if_active("已取消录制。");
                let dirty = self.settings_dirty();
                self.close_settings_view();
                self.main_focused = Some(MainControl::Tab(MainTab::Home));
                if dirty {
                    self.set_status("未保存的设置更改已取消。");
                }
                log::info!("main tab switched to home");
            }
            MainTab::Hotkey | MainTab::Settings => {
                if self.settings.is_none() {
                    self.settings = Some(self.build_settings_ui());
                } else {
                    self.cancel_recording_if_active("已取消录制，仍使用当前生效的热键。");
                }
                self.active_tab = tab;
                self.main_hovered = None;
                self.main_pressed = None;
                self.invalidate_main();
                log::info!("main tab switched to {}", tab.label());
            }
        }
    }

    pub(in crate::app) fn header_surface(&self) -> HeaderSurface {
        // The hotkey tab counts the configured global hotkeys (ADR-0044).
        let configured = 1 + [
            self.pin_hotkey.is_some(),
            self.history_hotkey.is_some(),
            self.toggle_main_hotkey.is_some(),
            self.close_pins_hotkey.is_some(),
        ]
        .into_iter()
        .filter(|configured| *configured)
        .count() as u32;
        let mut tab_counts = [None; 3];
        tab_counts[1] = Some(configured);
        HeaderSurface {
            active_tab: self.active_tab,
            hovered_tab: tab_of(self.main_hovered),
            pressed_tab: tab_of(self.main_pressed),
            focused_tab: tab_of(self.main_focused),
            hovered_action: window_action_of(self.main_hovered),
            pressed_action: window_action_of(self.main_pressed),
            focused_action: window_action_of(self.main_focused),
            tab_counts,
        }
    }

    pub(in crate::app) fn invoke_window_action(&mut self, action: WindowAction) {
        match action {
            WindowAction::HideToTray => {
                self.cancel_recording_if_active("已隐藏到托盘，已取消录制。");
                if self.tray.is_some() {
                    self.hide_main();
                    let hotkey = self.capture_hotkey.to_string();
                    self.set_status(&format!(
                        "已隐藏到托盘；按 {hotkey} 截图，左键单击托盘图标重新显示窗口，右键打开菜单。"
                    ));
                } else if self.active_tab == MainTab::Home {
                    self.set_status("托盘不可用，无法隐藏窗口。");
                } else {
                    self.set_settings_status("托盘不可用，无法隐藏窗口。");
                }
            }
            WindowAction::Exit => {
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
        if self.tray.is_none() {
            self.request_exit();
            return;
        }
        self.cancel_recording_if_active("已最小化到托盘，已取消录制。");
        self.hide_main();
        self.set_status("已最小化到托盘，主程序仍在运行。");
    }

    pub(in crate::app) fn invoke_main_action(&mut self, action: MainAction) {
        match action {
            MainAction::StartCapture => self.start_capture(),
        }
    }

    pub(in crate::app) fn ui_hit_test(&self, x: i32, y: i32) -> Option<MainControl> {
        let handle = self.main_handle?;
        let size = handle.client_size().ok()?;
        let dpi = handle.dpi();
        let point = PointI::new(x, y);
        if let Some(tab) = tab_bar_layout(size.width, dpi).hit_test(point) {
            return Some(MainControl::Tab(tab));
        }
        if let Some(action) = header_actions_layout(size.width, dpi).hit_test(point) {
            return Some(MainControl::Window(action));
        }
        match self.active_tab {
            MainTab::Home => {
                main_layout(size.width, size.height, dpi, !self.main_status.is_empty())
                    .hit_test(point)
                    .map(MainControl::Home)
            }
            MainTab::Hotkey => {
                let settings = self.settings.as_ref()?;
                hotkey_layout(size.width, size.height, dpi, !settings.status.is_empty())
                    .hit_test(point)
                    .map(MainControl::Hotkey)
            }
            MainTab::Settings => {
                self.settings.as_ref()?;
                settings_layout(size.width, size.height, dpi)
                    .hit_test(point)
                    .map(MainControl::Setting)
            }
        }
    }

    pub(in crate::app) fn invalidate_main(&self) {
        if let Some(handle) = self.main_handle {
            if let Err(error) = handle.invalidate() {
                log::warn!("failed to invalidate main window: {error}");
            }
        }
    }

    pub(in crate::app) fn paint_main_window(&self) {
        let Some(handle) = self.main_handle else {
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
        let frame = match self.active_tab {
            MainTab::Home => {
                let surface = MainWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.theme,
                    header,
                    status: &self.main_status,
                    hovered: home_action_of(self.main_hovered),
                    pressed: home_action_of(self.main_pressed),
                    focused: home_action_of(self.main_focused),
                };
                render_main_window(&surface)
            }
            MainTab::Hotkey => {
                let Some(settings) = self.settings.as_ref() else {
                    return;
                };
                let capture_recording =
                    settings.recording && settings.recording_target == Some(HotkeyField::Capture);
                let capture_modified =
                    !capture_recording && settings.pending_capture != self.capture_hotkey;
                let (capture_caption, capture_value) = if capture_recording {
                    ("正在录制".to_owned(), "请按下快捷键。".to_owned())
                } else if capture_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings.pending_capture.to_string(),
                    )
                } else {
                    ("当前热键".to_owned(), self.capture_hotkey.to_string())
                };
                let pin_recording =
                    settings.recording && settings.recording_target == Some(HotkeyField::Pin);
                let pin_modified = !pin_recording && settings.pending_pin != self.pin_hotkey;
                let (pin_caption, pin_value) = if pin_recording {
                    (
                        "正在录制".to_owned(),
                        "请按下快捷键，Backspace/Delete 清空。".to_owned(),
                    )
                } else if pin_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings
                            .pending_pin
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                } else {
                    (
                        "当前热键".to_owned(),
                        self.pin_hotkey
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                };
                let history_recording =
                    settings.recording && settings.recording_target == Some(HotkeyField::History);
                let history_modified =
                    !history_recording && settings.pending_history != self.history_hotkey;
                let (history_caption, history_value) = if history_recording {
                    (
                        "正在录制".to_owned(),
                        "请按下快捷键，Backspace/Delete 清空。".to_owned(),
                    )
                } else if history_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings
                            .pending_history
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                } else {
                    (
                        "当前热键".to_owned(),
                        self.history_hotkey
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                };
                let toggle_main_recording = settings.recording
                    && settings.recording_target == Some(HotkeyField::ToggleMain);
                let toggle_main_modified = !toggle_main_recording
                    && settings.pending_toggle_main != self.toggle_main_hotkey;
                let (toggle_main_caption, toggle_main_value) = if toggle_main_recording {
                    (
                        "正在录制".to_owned(),
                        "请按下快捷键，Backspace/Delete 清空。".to_owned(),
                    )
                } else if toggle_main_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings
                            .pending_toggle_main
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                } else {
                    (
                        "当前热键".to_owned(),
                        self.toggle_main_hotkey
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                };
                let close_pins_recording =
                    settings.recording && settings.recording_target == Some(HotkeyField::ClosePins);
                let close_pins_modified =
                    !close_pins_recording && settings.pending_close_pins != self.close_pins_hotkey;
                let (close_pins_caption, close_pins_value) = if close_pins_recording {
                    (
                        "正在录制".to_owned(),
                        "请按下快捷键，Backspace/Delete 清空。".to_owned(),
                    )
                } else if close_pins_modified {
                    (
                        "待保存的新热键".to_owned(),
                        settings
                            .pending_close_pins
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                } else {
                    (
                        "当前热键".to_owned(),
                        self.close_pins_hotkey
                            .map(|binding| binding.to_string())
                            .unwrap_or_else(|| "未设置".to_owned()),
                    )
                };
                let surface = HotkeyWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.theme,
                    header,
                    hotkey_caption: &capture_caption,
                    hotkey_value: &capture_value,
                    hotkey_recording: capture_recording,
                    hotkey_modified: capture_modified,
                    pin_caption: &pin_caption,
                    pin_value: &pin_value,
                    pin_recording,
                    pin_modified,
                    history_caption: &history_caption,
                    history_value: &history_value,
                    history_recording,
                    history_modified,
                    toggle_main_caption: &toggle_main_caption,
                    toggle_main_value: &toggle_main_value,
                    toggle_main_recording,
                    toggle_main_modified,
                    close_pins_caption: &close_pins_caption,
                    close_pins_value: &close_pins_value,
                    close_pins_recording,
                    close_pins_modified,
                    status: &settings.status,
                    status_tone: settings.status_tone,
                    hovered: hotkey_control_of(self.main_hovered),
                    pressed: hotkey_control_of(self.main_pressed),
                    focused: hotkey_control_of(self.main_focused),
                };
                render_hotkey_window(&surface)
            }
            MainTab::Settings => {
                let Some(settings) = self.settings.as_ref() else {
                    return;
                };
                let loupe_zoom_label = format!("{}×", settings.loupe_zoom);
                let surface = SettingsWindowSurface {
                    width: size.width,
                    height: size.height,
                    dpi,
                    theme: self.theme,
                    header,
                    autostart: settings.autostart,
                    hide_ui: settings.hide_ui,
                    disable_notifications: settings.disable_notifications,
                    exit_hides_to_tray: settings.exit_hides_to_tray,
                    loupe_zoom_label: &loupe_zoom_label,
                    loupe_zoom_decrease_enabled: stepped_loupe_zoom(settings.loupe_zoom, -1)
                        != settings.loupe_zoom,
                    loupe_zoom_increase_enabled: stepped_loupe_zoom(settings.loupe_zoom, 1)
                        != settings.loupe_zoom,
                    auto_update: settings.auto_update,
                    update_title: &settings.update_title,
                    update_label: &settings.update_label,
                    status: &settings.status,
                    status_tone: settings.status_tone,
                    hovered: setting_control_of(self.main_hovered),
                    pressed: setting_control_of(self.main_pressed),
                    focused: setting_control_of(self.main_focused),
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
        if message == MSG_CAPTURE_READY {
            if wparam != self.message_token {
                log::warn!("ignored capture wake with an invalid token");
                return;
            }
            self.on_capture_ready();
            return;
        }
        if message == MSG_COPY_READY {
            if wparam != self.message_token {
                log::warn!("ignored copy wake with an invalid token");
                return;
            }
            self.on_copy_ready();
            return;
        }
        if message == MSG_UPDATE_READY {
            if wparam != self.message_token {
                log::warn!("ignored update wake with an invalid token");
                return;
            }
            self.on_update_ready();
            return;
        }
        if message == MSG_SAVE_READY {
            if wparam != self.message_token {
                log::warn!("ignored save wake with an invalid token");
                return;
            }
            self.on_save_ready();
            return;
        }
        if message == MSG_WINDOW_REFINED {
            if wparam != self.message_token {
                log::warn!("ignored window refinement wake with an invalid token");
                return;
            }
            self.on_window_refined();
            return;
        }
        if message == MSG_HISTORY_PREVIEW_READY {
            if wparam != self.message_token {
                log::warn!("ignored history preview wake with an invalid token");
                return;
            }
            self.on_history_preview_ready();
            return;
        }
        if message == MSG_HISTORY_THUMBNAIL_READY {
            if wparam != self.message_token {
                log::warn!("ignored history thumbnail wake with an invalid token");
                return;
            }
            self.on_history_thumbnail_ready();
            return;
        }
        if message == MSG_HISTORY_BACKDROP_READY {
            if wparam != self.message_token {
                log::warn!("ignored history backdrop wake with an invalid token");
                return;
            }
            self.on_history_backdrop_ready();
            return;
        }
        if message == text_input::MSG_TEXT_COMMIT {
            if lparam as usize != self.message_token {
                log::warn!("ignored text commit with an invalid token");
                return;
            }
            self.commit_text_edit();
            return;
        }
        if message == text_input::MSG_TEXT_CANCEL {
            if lparam as usize != self.message_token {
                log::warn!("ignored text cancel with an invalid token");
                return;
            }
            self.cancel_text_edit();
            return;
        }
        if message == text_input::MSG_TEXT_MOVED {
            if (wparam >> 32) as u32 != self.message_token as u32 {
                log::warn!("ignored text move with an invalid token");
                return;
            }
            self.on_text_input_moved(wparam as u32 as i32, lparam as i32);
            return;
        }
        if message == MSG_PIN_CLIPBOARD_READY {
            if wparam != self.message_token {
                log::warn!("ignored pin-clipboard wake with an invalid token");
                return;
            }
            self.on_pin_clipboard_ready();
            return;
        }
        if message == MSG_PIN_COPY_READY {
            if wparam != self.message_token {
                log::warn!("ignored pin-copy wake with an invalid token");
                return;
            }
            self.on_pin_copy_ready();
            return;
        }
        if message == MSG_PIN_SAVE_READY {
            if wparam != self.message_token {
                log::warn!("ignored pin-save wake with an invalid token");
                return;
            }
            self.on_pin_save_ready();
            return;
        }
        if message == MSG_PIN_ZOOM_READY {
            if wparam != self.message_token {
                log::warn!("ignored pin-zoom wake with an invalid token");
                return;
            }
            self.on_pin_zoom_ready();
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
                    let now = Instant::now();
                    let debounced = self
                        .last_tray_activate
                        .is_some_and(|last| now.duration_since(last) < Duration::from_millis(400));
                    if debounced {
                        return;
                    }
                    self.last_tray_activate = Some(now);
                    log::info!("tray icon activated");
                    self.show_primary_window();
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
        if self.taskbar_created_message != 0 && message == self.taskbar_created_message {
            if let Some(tray) = self.tray.as_mut() {
                if let Err(error) = tray.reinstall() {
                    log::warn!("failed to restore tray icon after Explorer restart: {error}");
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
        if let Some(handle) = self.main_handle {
            // show_restored: SW_SHOW alone cannot bring back a minimized
            // window, which made the window appear unrecoverable from the tray.
            handle.show_restored();
            if !handle.activate() {
                // The visible tray-menu helper can take foreground even while
                // the hidden control window cannot; once this thread owns the
                // foreground, handing it to the main window succeeds.
                if let Some(host) = self.tray_menu_host.as_ref().map(Window::handle) {
                    let _ = host.activate();
                    let _ = handle.activate();
                }
            }
            let _ = handle.focus();
            self.main_visible = true;
            self.main_hovered = None;
            self.main_pressed = None;
            self.invalidate_main();
        }
    }

    /// Opens (or focuses) the standalone shortcut-reference dialog (ADR-0045).
    pub(in crate::app) fn open_shortcuts_dialog(&mut self) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        if let Some(handle) = self.shortcuts_handle {
            handle.show();
            handle.activate();
            let _ = handle.focus();
            return;
        }
        let weak = self.this.clone();
        let window = match Window::create(
            &WindowConfig {
                title: "Dimple 快捷键一览",
                bounds: shortcuts_dialog_bounds(),
                kind: WindowKind::Canvas,
                visible: false,
            },
            move |event| {
                if let Some(app) = weak.upgrade() {
                    let effects = {
                        let mut state = app.borrow_mut();
                        state.on_shortcuts_event(event);
                        state.take_effects()
                    };
                    for effect in effects {
                        run_effect(&app, effect);
                    }
                }
            },
        ) {
            Ok(window) => window,
            Err(error) => {
                log::warn!("failed to create shortcut dialog: {error}");
                self.set_status("无法打开快捷键一览窗口。");
                return;
            }
        };
        let handle = window.handle();
        self.shortcuts_window = Some(window);
        self.shortcuts_handle = Some(handle);
        self.shortcuts_scroll = 0;
        self.shortcuts_wheel_remainder = 0;
        self.shortcuts_close_hovered = false;
        self.shortcuts_close_pressed = false;
        theme::apply_title_bar_theme(handle, self.theme);
        handle.show();
        handle.activate();
        let _ = handle.focus();
        log::info!("shortcut reference dialog opened");
    }

    pub(in crate::app) fn close_shortcuts_dialog(&mut self) {
        if self.shortcuts_window.is_none() {
            return;
        }
        self.shortcuts_handle = None;
        // Dropping the window destroys its HWND on the UI thread.
        self.shortcuts_window = None;
        self.shortcuts_scroll = 0;
        self.shortcuts_wheel_remainder = 0;
        self.shortcuts_close_hovered = false;
        self.shortcuts_close_pressed = false;
        if self.main_visible {
            if let Some(handle) = self.main_handle {
                let _ = handle.focus();
            }
        }
    }

    fn shortcuts_layout_now(&self) -> ShortcutsLayout {
        self.shortcuts_handle
            .and_then(|handle| {
                let size = handle.client_size().ok()?;
                Some(shortcuts_layout(size.width, size.height, handle.dpi()))
            })
            .unwrap_or_else(|| {
                shortcuts_layout(
                    SHORTCUTS_CLIENT_WIDTH_DIP as u32,
                    SHORTCUTS_CLIENT_HEIGHT_DIP as u32,
                    96,
                )
            })
    }

    fn invalidate_shortcuts_dialog(&self) {
        if let Some(handle) = self.shortcuts_handle {
            let _ = handle.invalidate();
        }
    }

    fn paint_shortcuts_dialog(&self) {
        let Some(handle) = self.shortcuts_handle else {
            return;
        };
        let size = match handle.client_size() {
            Ok(size) => size,
            Err(error) => {
                log::warn!("failed to measure shortcut dialog: {error}");
                return;
            }
        };
        let surface = ShortcutsWindowSurface {
            width: size.width,
            height: size.height,
            dpi: handle.dpi(),
            theme: self.theme,
            scroll: self.shortcuts_scroll,
            close_hovered: self.shortcuts_close_hovered,
            close_pressed: self.shortcuts_close_pressed,
            close_focused: false,
        };
        match render_shortcuts_window(&surface) {
            Ok(frame) => {
                if let Err(error) = present_window_frame(handle, &frame) {
                    log::warn!("failed to present shortcut dialog: {error}");
                }
            }
            Err(error) => log::warn!("failed to render shortcut dialog: {error}"),
        }
    }

    fn on_shortcuts_event(&mut self, event: WindowEvent) {
        if self.shortcuts_handle.is_none() {
            return;
        }
        match event.kind {
            WindowEventKind::Paint => self.paint_shortcuts_dialog(),
            WindowEventKind::Size { .. } | WindowEventKind::DpiChanged { .. } => {
                self.invalidate_shortcuts_dialog();
            }
            WindowEventKind::MouseMove { x, y, .. } => {
                let point = PointI::new(x, y);
                let hovered = self.shortcuts_layout_now().hit_test(point);
                if hovered != self.shortcuts_close_hovered {
                    self.shortcuts_close_hovered = hovered;
                    self.invalidate_shortcuts_dialog();
                }
            }
            WindowEventKind::MouseLeave => {
                if self.shortcuts_close_hovered {
                    self.shortcuts_close_hovered = false;
                    self.invalidate_shortcuts_dialog();
                }
            }
            WindowEventKind::MouseDown { x, y, .. } => {
                if self.shortcuts_layout_now().hit_test(PointI::new(x, y)) {
                    self.shortcuts_close_pressed = true;
                    self.invalidate_shortcuts_dialog();
                }
            }
            WindowEventKind::MouseUp { x, y, .. } => {
                let pressed = std::mem::take(&mut self.shortcuts_close_pressed);
                if pressed {
                    self.invalidate_shortcuts_dialog();
                    if self.shortcuts_layout_now().hit_test(PointI::new(x, y)) {
                        self.close_shortcuts_dialog();
                    }
                }
            }
            WindowEventKind::MouseWheel { delta, .. } => {
                // Precision touchpads and smooth-scroll mice deliver deltas
                // smaller than one notch (WHEEL_DELTA = 120); accumulate them
                // so scrolling still works instead of being dropped.
                const WHEEL_DELTA: i32 = 120;
                self.shortcuts_wheel_remainder += delta;
                let notches = self.shortcuts_wheel_remainder / WHEEL_DELTA;
                if notches == 0 {
                    return;
                }
                self.shortcuts_wheel_remainder -= notches * WHEEL_DELTA;
                let max_scroll = self.shortcuts_layout_now().max_scroll();
                let next =
                    scroll_shortcut_rows(self.shortcuts_scroll, notches * WHEEL_DELTA, max_scroll);
                if next != self.shortcuts_scroll {
                    self.shortcuts_scroll = next;
                    self.invalidate_shortcuts_dialog();
                }
            }
            WindowEventKind::KeyDown { virtual_key, .. }
                if virtual_key == VK_ESCAPE || virtual_key == VK_RETURN =>
            {
                self.close_shortcuts_dialog();
            }
            WindowEventKind::Close | WindowEventKind::Minimize => self.close_shortcuts_dialog(),
            _ => {}
        }
    }

    pub(in crate::app) fn hide_main(&mut self) {
        // The dialog belongs to the main window: hiding one hides the other.
        self.close_shortcuts_dialog();
        if let Some(handle) = self.main_handle {
            handle.hide();
            self.main_visible = false;
            self.main_hovered = None;
            self.main_pressed = None;
        }
    }

    pub(in crate::app) fn set_status(&mut self, text: &str) {
        self.main_status = text.to_owned();
        self.invalidate_main();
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
        self.prepared_update = None;
        self.copy_history.clear();
        self.pins.clear();
        self.editing_pin_id = None;
        self.effects.clear();
        self.capture = None;
        self.gpu = None;
        clear_text_raster_cache();
        self.settings = None;
        self.active_tab = MainTab::Home;
        self.phase = Phase::Idle;
        self.restore_main = false;
        self.unregister_hotkeys(true);
        self.tray = None;
        self.tray_menu_host = None;
        self.release_history_panel();
        log::info!("Dimple exit requested");
        request_quit();
    }

    pub(in crate::app) fn shutdown(&mut self) {
        self.drop_text_edit();
        self.restore_session_ime();
        self.drain_pending_saves_for_exit();
        self.cancel_all_background_jobs();
        self.prepared_update = None;
        self.copy_history.clear();
        self.pins.clear();
        self.editing_pin_id = None;
        self.effects.clear();
        self.capture = None;
        self.gpu = None;
        self.settings = None;
        self.active_tab = MainTab::Home;
        self.restore_main = false;
        self.unregister_hotkeys(false);
        self.tray = None;
        self.tray_menu_host = None;
        self.release_history_panel();
        self.close_shortcuts_dialog();
    }

    pub(in crate::app) fn unregister_hotkeys(&mut self, log_errors: bool) {
        let Some(handle) = self.main_handle else {
            self.capture_hotkey_id = None;
            self.pin_hotkey_id = None;
            self.history_hotkey_id = None;
            self.toggle_main_hotkey_id = None;
            self.close_pins_hotkey_id = None;
            return;
        };
        if let Some(id) = self.capture_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister capture hotkey: {error}");
                }
            }
        }
        if let Some(id) = self.pin_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister pin hotkey: {error}");
                }
            }
        }
        if let Some(id) = self.history_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister history hotkey: {error}");
                }
            }
        }
        if let Some(id) = self.toggle_main_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister toggle-main hotkey: {error}");
                }
            }
        }
        if let Some(id) = self.close_pins_hotkey_id.take() {
            if let Err(error) = hotkey::unregister(handle, id) {
                if log_errors {
                    log::warn!("failed to unregister close-pins hotkey: {error}");
                }
            }
        }
    }

    pub(in crate::app) fn notify_tray(&self, title: &str, message: &str) {
        if self.context.config.disable_notifications {
            // Interaction spec 6: the switch only suppresses the popup; every
            // failure is already logged and shown in a status line.
            log::info!("tray notification suppressed ({title}): {message}");
            return;
        }
        if let Some(tray) = self.tray.as_ref() {
            if let Err(error) = tray.notify(title, message) {
                log::warn!("failed to show tray notification: {error}");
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
        if self.main_visible {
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

pub(in crate::app) fn run_effect(app: &Rc<RefCell<App>>, effect: Effect) {
    match effect {
        Effect::TrayMenu { anchor } => {
            let prepared = {
                let state = app.borrow();
                if state.exiting || state.phase != Phase::Idle {
                    None
                } else {
                    state
                        .tray_menu_host
                        .as_ref()
                        .map(Window::handle)
                        .or(state.main_handle)
                        .map(|owner| {
                            (
                                owner,
                                state.capture_hotkey.to_string(),
                                state.pin_hotkey.map(|binding| binding.to_string()),
                                state.history_hotkey.map(|binding| binding.to_string()),
                                state.toggle_main_hotkey.map(|binding| binding.to_string()),
                                state.close_pins_hotkey.map(|binding| binding.to_string()),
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
                !state.exiting && state.pins.iter().any(|pin| pin.id == pin_id)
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
        Effect::PinSaveDialog { pin_id, owner } => {
            let prepared = {
                let state = app.borrow();
                if state.exiting {
                    None
                } else {
                    state.pins.iter().find(|pin| pin.id == pin_id).map(|_| {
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
    }
}

pub(in crate::app) fn tray_tooltip(hotkey: &str, pin_hotkey: Option<&str>) -> String {
    match pin_hotkey {
        Some(pin) => format!("Dimple ·{hotkey} 截图，{pin} 贴图"),
        None => format!("Dimple ·{hotkey} 截图"),
    }
}

pub(in crate::app) fn canvas_window_bounds(client_width_dip: i32, client_height_dip: i32) -> RectI {
    if let Ok(monitors) = enumerate_monitors() {
        if let Some(primary) = monitors.into_iter().find(|monitor| monitor.is_primary) {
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

/// Shortcut dialog sits directly above the main window, right-aligned with it,
/// clamped into the primary work area (ADR-0045).
fn shortcuts_dialog_bounds() -> RectI {
    let main = main_window_bounds();
    let dialog = canvas_window_bounds(SHORTCUTS_CLIENT_WIDTH_DIP, SHORTCUTS_CLIENT_HEIGHT_DIP);
    let gap = 12;
    if let Ok(monitors) = enumerate_monitors() {
        if let Some(primary) = monitors.iter().find(|monitor| monitor.is_primary) {
            let work = primary.work_area;
            let x = (main.right - dialog.width())
                .clamp(work.left, (work.right - dialog.width()).max(work.left));
            let y = (main.top - gap - dialog.height())
                .clamp(work.top, (work.bottom - dialog.height()).max(work.top));
            return RectI::from_xywh(x, y, dialog.width(), dialog.height());
        }
    }
    RectI::from_xywh(
        main.left,
        (main.top - gap - dialog.height()).max(0),
        dialog.width(),
        dialog.height(),
    )
}
