//! Preferences slice: immediate hotkey/settings application and conflict tracking.

use dimple_render::overlay::{normalize_loupe_zoom, stepped_loupe_zoom};
use dimple_win::app_ui::{HotkeyControl, MainControl, MainTab, SettingsControl};
use dimple_win::hotkey::HotkeyBinding;
use dimple_win::window::{KeyModifiers, WindowHandle};
use dimple_win::{autostart, hotkey, update};

use crate::app::ui::toolbar::argb_to_hsv;
use crate::app::{App, Phase, VK_BACK, VK_DELETE, VK_ESCAPE};
use crate::config::{
    ANNOTATION_COLOR_PRESETS, ANNOTATION_WIDTH_MAX_DIP, ANNOTATION_WIDTH_MIN_DIP, PIN_OPACITY_MAX,
    PIN_OPACITY_MIN, PIN_OPACITY_STEP, normalize_history_retention_days,
    normalize_history_storage_mb, stepped_history_retention_days, stepped_history_storage_mb,
};

use super::history::now_unix_seconds;
use super::shell::{
    HOTKEY_CAPTURE, HOTKEY_CAPTURE_ALT, HOTKEY_CLOSE_PINS, HOTKEY_CLOSE_PINS_ALT, HOTKEY_HISTORY,
    HOTKEY_HISTORY_ALT, HOTKEY_OPEN_SETTINGS, HOTKEY_OPEN_SETTINGS_ALT, HOTKEY_PIN, HOTKEY_PIN_ALT,
    HOTKEY_TOGGLE_MAIN, HOTKEY_TOGGLE_MAIN_ALT, tray_tooltip,
};

/// Number of configurable global hotkeys (ADR-0041, ADR-0053).
pub(in crate::app) const HOTKEY_FIELD_COUNT: usize = 6;

/// Temporary registration id used to probe whether a rejected chord is still
/// owned by another application (never routed to an action).
const HOTKEY_PROBE_ID: i32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum HotkeyField {
    Capture,
    Pin,
    History,
    ToggleMain,
    ClosePins,
    OpenSettings,
}

impl HotkeyField {
    pub(in crate::app) const ALL: [HotkeyField; HOTKEY_FIELD_COUNT] = [
        HotkeyField::Capture,
        HotkeyField::Pin,
        HotkeyField::History,
        HotkeyField::ToggleMain,
        HotkeyField::ClosePins,
        HotkeyField::OpenSettings,
    ];

    pub(in crate::app) fn from_index(index: usize) -> Self {
        Self::ALL[index.min(Self::ALL.len() - 1)]
    }

    pub(in crate::app) fn index(self) -> usize {
        match self {
            HotkeyField::Capture => 0,
            HotkeyField::Pin => 1,
            HotkeyField::History => 2,
            HotkeyField::ToggleMain => 3,
            HotkeyField::ClosePins => 4,
            HotkeyField::OpenSettings => 5,
        }
    }

    pub(in crate::app) fn label(self) -> &'static str {
        match self {
            HotkeyField::Capture => "截图热键",
            HotkeyField::Pin => "贴图热键",
            HotkeyField::History => "历史热键",
            HotkeyField::ToggleMain => "窗口热键",
            HotkeyField::ClosePins => "关闭贴图",
            HotkeyField::OpenSettings => "设置热键",
        }
    }

    pub(in crate::app) fn clearable(self) -> bool {
        !matches!(self, HotkeyField::Capture)
    }

    pub(in crate::app) fn slot_ids(self) -> (i32, i32) {
        match self {
            HotkeyField::Capture => (HOTKEY_CAPTURE, HOTKEY_CAPTURE_ALT),
            HotkeyField::Pin => (HOTKEY_PIN, HOTKEY_PIN_ALT),
            HotkeyField::History => (HOTKEY_HISTORY, HOTKEY_HISTORY_ALT),
            HotkeyField::ToggleMain => (HOTKEY_TOGGLE_MAIN, HOTKEY_TOGGLE_MAIN_ALT),
            HotkeyField::ClosePins => (HOTKEY_CLOSE_PINS, HOTKEY_CLOSE_PINS_ALT),
            HotkeyField::OpenSettings => (HOTKEY_OPEN_SETTINGS, HOTKEY_OPEN_SETTINGS_ALT),
        }
    }
}

/// A hotkey conflict (duplicate action or cross-application registration
/// failure) shown continuously on the hotkey page while it lasts (ADR-0055).
/// `reminded` tracks whether the native reminder was already shown so the
/// marker stays visible without repeating the same dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) struct HotkeyConflict {
    pub(in crate::app) attempted: HotkeyBinding,
    pub(in crate::app) reason: String,
    pub(in crate::app) reminded: bool,
}

pub(in crate::app) struct SettingsUi {
    pub(in crate::app) update_title: String,
    pub(in crate::app) update_label: String,
    pub(in crate::app) recording: bool,
    pub(in crate::app) recording_target: Option<HotkeyField>,
    /// Short in-keycap hint for an unusable chord while recording.
    pub(in crate::app) recording_hint: Option<String>,
    pub(in crate::app) recording_restore: [bool; HOTKEY_FIELD_COUNT],
}

impl App {
    pub(in crate::app) fn hotkey_conflict(&self, field: HotkeyField) -> Option<&HotkeyConflict> {
        self.hotkeys.conflicts[field.index()].as_ref()
    }

    pub(in crate::app) fn set_hotkey_conflict(
        &mut self,
        field: HotkeyField,
        conflict: Option<HotkeyConflict>,
    ) {
        let changed = self.hotkeys.conflicts[field.index()] != conflict;
        self.hotkeys.conflicts[field.index()] = conflict;
        if changed {
            self.invalidate_main();
        }
    }

    pub(in crate::app) fn record_registration_conflict(
        &mut self,
        target: HotkeyField,
        attempted: HotkeyBinding,
        reason: String,
        reminded: bool,
    ) {
        log::info!("hotkey conflict for {target:?} {attempted}: {reason} (reminded={reminded})");
        let same = self.hotkeys.conflicts[target.index()]
            .as_ref()
            .is_some_and(|conflict| conflict.attempted == attempted && conflict.reason == reason);
        let reminded = reminded
            || (same
                && self.hotkeys.conflicts[target.index()]
                    .as_ref()
                    .is_some_and(|conflict| conflict.reminded));
        self.hotkeys.conflicts[target.index()] = Some(HotkeyConflict {
            attempted,
            reason,
            reminded,
        });
        self.invalidate_main();
    }

    /// Re-checks persistent hotkey conflicts: retries effective bindings that
    /// failed to register and probes rejected chords so cross-application
    /// conflicts disappear once the chord becomes available again (ADR-0055).
    pub(in crate::app) fn refresh_hotkey_conflicts(&mut self) {
        if self.phase != Phase::Idle
            || self
                .shell
                .settings
                .as_ref()
                .is_some_and(|settings| settings.recording)
        {
            return;
        }
        let Some(handle) = self.shell.main_handle else {
            return;
        };
        let mut changed = false;
        let bindings = self.hotkey_bindings();
        let ids = self.hotkey_ids();
        for field in HotkeyField::ALL {
            let index = field.index();
            let Some(binding) = bindings[index] else {
                continue;
            };
            if ids[index].is_some() {
                continue;
            }
            let (primary, _) = field.slot_ids();
            match binding.register(handle, primary) {
                Ok(()) => {
                    self.set_hotkey_id(index, Some(primary));
                    if self.hotkeys.conflicts[index]
                        .as_ref()
                        .is_some_and(|conflict| conflict.attempted == binding)
                    {
                        self.hotkeys.conflicts[index] = None;
                        changed = true;
                    }
                }
                Err(error) => {
                    let reason = format!("注册失败，可能已被其他程序占用：{error}");
                    let reminded = self.hotkeys.conflicts[index]
                        .as_ref()
                        .is_some_and(|conflict| conflict.attempted == binding && conflict.reminded);
                    let conflict = HotkeyConflict {
                        attempted: binding,
                        reason,
                        reminded,
                    };
                    if self.hotkeys.conflicts[index].as_ref() != Some(&conflict) {
                        self.hotkeys.conflicts[index] = Some(conflict);
                        changed = true;
                    }
                }
            }
        }
        let bindings = self.hotkey_bindings();
        let ids = self.hotkey_ids();
        for field in HotkeyField::ALL {
            let index = field.index();
            let Some(conflict) = self.hotkeys.conflicts[index].clone() else {
                continue;
            };
            let effective = bindings[index];
            if effective == Some(conflict.attempted) {
                if ids[index].is_some() {
                    self.hotkeys.conflicts[index] = None;
                    changed = true;
                }
                continue;
            }
            if let Some(other) = duplicate_hotkey_field(field, conflict.attempted, bindings) {
                let reason = format!("与“{}”相同", other.label());
                let next = HotkeyConflict {
                    attempted: conflict.attempted,
                    reason,
                    reminded: conflict.reminded,
                };
                if self.hotkeys.conflicts[index].as_ref() != Some(&next) {
                    self.hotkeys.conflicts[index] = Some(next);
                    changed = true;
                }
                continue;
            }
            if let Err(error) = conflict.attempted.register(handle, HOTKEY_PROBE_ID) {
                let reason = format!("注册失败，可能已被其他程序占用：{error}");
                let next = HotkeyConflict {
                    attempted: conflict.attempted,
                    reason,
                    reminded: conflict.reminded,
                };
                if self.hotkeys.conflicts[index].as_ref() != Some(&next) {
                    self.hotkeys.conflicts[index] = Some(next);
                    changed = true;
                }
            } else {
                if let Err(error) = hotkey::unregister(handle, HOTKEY_PROBE_ID) {
                    log::warn!("failed to release hotkey probe registration: {error}");
                }
                self.hotkeys.conflicts[index] = None;
                changed = true;
            }
        }
        if changed {
            self.invalidate_main();
        }
    }
    pub(in crate::app) fn open_settings(&mut self) {
        if self.exiting || self.phase != Phase::Idle || self.shell.main_handle.is_none() {
            return;
        }
        if self.shell.active_tab == MainTab::Settings && self.shell.settings.is_some() {
            self.cancel_recording_if_active();
            self.show_main();
            if let Some(handle) = self.shell.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        if self.shell.active_tab == MainTab::Hotkey {
            self.warn_pending_hotkey_conflicts();
        }
        self.cancel_recording_if_active();
        if self.shell.settings.is_none() {
            self.shell.settings = Some(self.build_settings_ui());
        }
        self.shell.active_tab = MainTab::Settings;
        self.shell.main_hovered = None;
        self.shell.main_pressed = None;
        self.shell.main_focused = Some(MainControl::Tab(MainTab::Settings));
        self.show_main();
        if let Some(handle) = self.shell.main_handle {
            let _ = handle.focus();
        }
        self.invalidate_main();
        log::info!("settings tab opened");
    }

    pub(in crate::app) fn build_settings_ui(&self) -> SettingsUi {
        SettingsUi {
            update_title: format!("当前版本 {}", update::current_version()),
            update_label: self.update_action_label(),
            recording: false,
            recording_target: None,
            recording_hint: None,
            recording_restore: [false; HOTKEY_FIELD_COUNT],
        }
    }

    pub(in crate::app) fn invoke_hotkey_control(&mut self, control: HotkeyControl) {
        match control {
            HotkeyControl::Hotkey => self.begin_hotkey_recording(HotkeyField::Capture),
            HotkeyControl::PinHotkey => self.begin_hotkey_recording(HotkeyField::Pin),
            HotkeyControl::HistoryHotkey => self.begin_hotkey_recording(HotkeyField::History),
            HotkeyControl::ToggleMainHotkey => self.begin_hotkey_recording(HotkeyField::ToggleMain),
            HotkeyControl::ClosePinsHotkey => self.begin_hotkey_recording(HotkeyField::ClosePins),
            HotkeyControl::OpenSettingsHotkey => {
                self.begin_hotkey_recording(HotkeyField::OpenSettings)
            }
            HotkeyControl::ShowShortcuts => self.show_shortcuts_overview(),
            HotkeyControl::RestoreDefaults => self.restore_default_hotkeys(),
        }
    }

    pub(in crate::app) fn invoke_settings_control(&mut self, control: SettingsControl) {
        match control {
            SettingsControl::Autostart => self.apply_autostart_setting(),
            SettingsControl::HideUi => {
                let target = !self.context.config.hide_ui_on_capture;
                self.apply_setting_change("截图前自动隐藏", |config| {
                    config.hide_ui_on_capture = target
                });
            }
            SettingsControl::DisableNotifications => {
                let target = !self.context.config.disable_notifications;
                self.apply_setting_change("禁止通知", |config| {
                    config.disable_notifications = target
                });
            }
            SettingsControl::ExitProgram | SettingsControl::ExitToTray => {
                let target = matches!(control, SettingsControl::ExitToTray);
                if self.context.config.exit_button_hides_to_tray != target {
                    self.apply_setting_change("退出按钮行为", |config| {
                        config.exit_button_hides_to_tray = target
                    });
                }
            }
            SettingsControl::LoupeZoomDecrease | SettingsControl::LoupeZoomIncrease => {
                let steps = if matches!(control, SettingsControl::LoupeZoomDecrease) {
                    -1
                } else {
                    1
                };
                let target = stepped_loupe_zoom(self.context.config.loupe_zoom, steps);
                if target != normalize_loupe_zoom(self.context.config.loupe_zoom) {
                    self.apply_setting_change("放大镜倍数", |config| {
                        config.loupe_zoom = target
                    });
                }
            }
            SettingsControl::Update => self.on_update_action(),
            SettingsControl::AutoUpdate => {
                let target = !self.context.config.check_updates_on_start;
                self.apply_setting_change("启动时检查更新", |config| {
                    config.check_updates_on_start = target
                });
            }
            SettingsControl::AnnotationColorPrev | SettingsControl::AnnotationColorNext => {
                let current =
                    crate::config::normalize_annotation_color(self.context.config.annotation_color);
                let index = ANNOTATION_COLOR_PRESETS
                    .iter()
                    .position(|color| *color == current)
                    .unwrap_or(0);
                let count = ANNOTATION_COLOR_PRESETS.len();
                let next = if matches!(control, SettingsControl::AnnotationColorPrev) {
                    (index + count - 1) % count
                } else {
                    (index + 1) % count
                };
                let target = ANNOTATION_COLOR_PRESETS[next];
                if target != current {
                    self.apply_setting_change("默认标注颜色", |config| {
                        config.annotation_color = target
                    });
                    self.sync_annotation_style();
                }
            }
            SettingsControl::AnnotationWidthDecrease | SettingsControl::AnnotationWidthIncrease => {
                let current =
                    crate::config::normalize_annotation_width(self.context.config.annotation_width);
                let steps = if matches!(control, SettingsControl::AnnotationWidthDecrease) {
                    -1
                } else {
                    1
                };
                let target =
                    (current + steps).clamp(ANNOTATION_WIDTH_MIN_DIP, ANNOTATION_WIDTH_MAX_DIP);
                if target != current {
                    self.apply_setting_change("默认标注线宽", |config| {
                        config.annotation_width = target
                    });
                    self.sync_annotation_style();
                }
            }
            SettingsControl::PinOpacityDecrease | SettingsControl::PinOpacityIncrease => {
                let current = crate::config::normalize_pin_opacity(self.context.config.pin_opacity);
                let steps = if matches!(control, SettingsControl::PinOpacityDecrease) {
                    -1
                } else {
                    1
                };
                let target =
                    (current + steps * PIN_OPACITY_STEP).clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
                if target != current {
                    self.apply_setting_change("贴图默认透明度", |config| {
                        config.pin_opacity = target
                    });
                }
            }
            SettingsControl::RecordHistory => {
                let target = !self.context.config.record_copy_history;
                self.apply_setting_change("记录复制历史", |config| {
                    config.record_copy_history = target
                });
                if !self.context.config.record_copy_history {
                    self.clear_persisted_copy_history();
                }
            }
            SettingsControl::HistoryStorageDecrease | SettingsControl::HistoryStorageIncrease => {
                let steps = if matches!(control, SettingsControl::HistoryStorageDecrease) {
                    -1
                } else {
                    1
                };
                let current = normalize_history_storage_mb(self.context.config.history_storage_mb);
                let target = stepped_history_storage_mb(current, steps);
                if target != current {
                    self.apply_setting_change("历史容量", |config| {
                        config.history_storage_mb = target
                    });
                    self.apply_copy_history_retention(now_unix_seconds());
                    self.persist_copy_history();
                }
            }
            SettingsControl::HistoryRetentionDecrease
            | SettingsControl::HistoryRetentionIncrease => {
                let steps = if matches!(control, SettingsControl::HistoryRetentionDecrease) {
                    -1
                } else {
                    1
                };
                let current =
                    normalize_history_retention_days(self.context.config.history_retention_days);
                let target = stepped_history_retention_days(current, steps);
                if target != current {
                    self.apply_setting_change("历史保留时间", |config| {
                        config.history_retention_days = target
                    });
                    self.apply_copy_history_retention(now_unix_seconds());
                    self.persist_copy_history();
                }
            }
            SettingsControl::ClipboardOnlyMode => {
                let target = !self.context.config.clipboard_only_mode;
                self.apply_setting_change("纯剪贴板模式", |config| {
                    config.clipboard_only_mode = target
                });
            }
            SettingsControl::About => self.open_about_dialog(),
            SettingsControl::RestoreDefaults => self.restore_default_settings(),
        }
    }

    /// Restores every settings-page option to its default while leaving
    /// hotkeys, updater state and recent picked colors untouched (ADR-0063).
    fn restore_default_settings(&mut self) {
        let previous = self.context.config.clone();
        let mut target = previous.clone();
        target.reset_settings_defaults();
        if target == previous {
            log::info!("settings already at defaults");
            return;
        }
        let autostart_changed = target.autostart != previous.autostart;
        let mut exe = None;
        if autostart_changed {
            match std::env::current_exe() {
                Ok(path) => exe = Some(path),
                Err(error) => {
                    self.queue_alert(
                        "Dimple 设置",
                        &format!("无法读取程序路径：{error}。恢复默认已取消。"),
                    );
                    return;
                }
            }
            if let Some(exe) = exe.as_ref()
                && let Err(error) = autostart::set_enabled(target.autostart, exe)
            {
                self.queue_alert(
                    "Dimple 设置",
                    &format!("无法修改开机自动启动：{error}。恢复默认已取消。"),
                );
                return;
            }
        }
        self.context.config = target;
        if let Err(error) = self.context.config.save(&self.context.paths.settings_file) {
            self.context.config = previous.clone();
            let rollback = if autostart_changed {
                exe.as_ref()
                    .and_then(|exe| autostart::set_enabled(previous.autostart, exe).err())
            } else {
                None
            };
            let message = match rollback {
                Some(rollback) => {
                    format!("无法保存默认设置：{error}；且无法回滚开机自启：{rollback}。")
                }
                None => format!("无法保存默认设置：{error}。已恢复原值。"),
            };
            self.queue_alert("Dimple 设置", &message);
        } else {
            self.sync_annotation_style();
            self.apply_copy_history_retention(now_unix_seconds());
            self.persist_copy_history();
            log::info!("settings restored to defaults");
        }
        self.invalidate_main();
    }

    /// Keeps the in-memory annotation style in sync with the persisted defaults
    /// after a setting change (ADR-0053).
    fn sync_annotation_style(&mut self) {
        self.annotation_color =
            crate::config::normalize_annotation_color(self.context.config.annotation_color);
        self.annotation_width_dip =
            crate::config::normalize_annotation_width(self.context.config.annotation_width);
        let (hue, saturation, value) = argb_to_hsv(self.annotation_color);
        self.annotation_hue = hue;
        self.annotation_saturation = saturation;
        self.annotation_value = value;
    }

    fn apply_setting_change(&mut self, label: &str, mutate: impl FnOnce(&mut crate::AppConfig)) {
        let previous = self.context.config.clone();
        mutate(&mut self.context.config);
        if let Err(error) = self.context.config.save(&self.context.paths.settings_file) {
            self.context.config = previous;
            self.queue_alert(
                "Dimple 设置",
                &format!("无法保存“{label}”设置：{error}。已恢复原值。"),
            );
        }
        self.invalidate_main();
    }

    fn apply_autostart_setting(&mut self) {
        let target = !self.context.config.autostart;
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(error) => {
                self.queue_alert(
                    "Dimple 设置",
                    &format!("无法读取程序路径：{error}。开机自启未修改。"),
                );
                return;
            }
        };
        if let Err(error) = autostart::set_enabled(target, &exe) {
            self.queue_alert("Dimple 设置", &format!("无法修改开机自动启动：{error}。"));
            return;
        }
        let previous = self.context.config.clone();
        self.context.config.autostart = target;
        if let Err(error) = self.context.config.save(&self.context.paths.settings_file) {
            let rollback = autostart::set_enabled(previous.autostart, &exe).err();
            self.context.config = previous;
            let message = match rollback {
                Some(rollback) => {
                    format!("无法保存“开机自动启动”设置：{error}；且无法回滚开机自启：{rollback}。")
                }
                None => format!("无法保存“开机自动启动”设置：{error}。已恢复原值。"),
            };
            self.queue_alert("Dimple 设置", &message);
        }
        self.invalidate_main();
    }

    pub(in crate::app) fn begin_hotkey_recording(&mut self, target: HotkeyField) {
        if self.phase != Phase::Idle
            || self.shell.active_tab != MainTab::Hotkey
            || self.shell.settings.is_none()
        {
            return;
        }
        if self
            .shell
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            if let Some(handle) = self.shell.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        let Some(main_handle) = self.shell.main_handle else {
            return;
        };
        let was_ids = self.hotkey_ids();
        let bindings = self.hotkey_bindings();
        let mut paused = [false; HOTKEY_FIELD_COUNT];
        let count = HotkeyField::ALL.len();
        for index in 0..count {
            let Some(id) = was_ids[index] else {
                continue;
            };
            if let Err(error) = hotkey::unregister(main_handle, id) {
                let mut restore_error = None;
                for restore_index in 0..index {
                    if !paused[restore_index] {
                        continue;
                    }
                    let (Some(binding), Some(old_id)) =
                        (bindings[restore_index], was_ids[restore_index])
                    else {
                        continue;
                    };
                    match binding.register(main_handle, old_id) {
                        Ok(()) => self.set_hotkey_id(restore_index, Some(old_id)),
                        Err(error) => {
                            log::warn!(
                                "failed to restore {} after recording pause failed: {error}",
                                hotkey_action_label(restore_index)
                            );
                            let reason = format!("注册失败，可能已被其他程序占用：{error}");
                            self.record_registration_conflict(
                                HotkeyField::from_index(restore_index),
                                binding,
                                reason,
                                true,
                            );
                            if restore_error.is_none() {
                                restore_error = Some(error.to_string());
                            }
                        }
                    }
                }
                let mut message = format!("无法暂停当前{}：{error}", hotkey_action_label(index));
                if let Some(restore_error) = restore_error {
                    message = format!("{message}；恢复原热键失败：{restore_error}");
                }
                self.queue_alert("Dimple 快捷键", &message);
                return;
            }
            self.set_hotkey_id(index, None);
            paused[index] = true;
        }
        if let Some(settings) = self.shell.settings.as_mut() {
            settings.recording = true;
            settings.recording_target = Some(target);
            settings.recording_hint = None;
            settings.recording_restore = std::array::from_fn(|index| was_ids[index].is_some());
        }
        self.invalidate_main();
        if let Err(error) = main_handle.focus() {
            log::warn!("failed to focus main window during recording: {error}");
        }
        log::info!("hotkey recording started for {target:?}");
    }

    pub(in crate::app) fn cancel_recording(&mut self) {
        let restore = {
            let Some(settings) = self.shell.settings.as_mut() else {
                return;
            };
            if !settings.recording {
                return;
            }
            settings.recording = false;
            settings.recording_target = None;
            settings.recording_hint = None;
            settings.recording_restore
        };
        self.invalidate_main();
        if let Err(error) = self.restore_active_hotkeys(restore) {
            self.queue_alert(
                "Dimple 快捷键",
                &format!("已取消录制，但恢复原热键失败：{error}。"),
            );
        }
    }

    pub(in crate::app) fn hotkey_ids(&self) -> [Option<i32>; HOTKEY_FIELD_COUNT] {
        [
            self.hotkeys.capture_id,
            self.hotkeys.pin_id,
            self.hotkeys.history_id,
            self.hotkeys.toggle_main_id,
            self.hotkeys.close_pins_id,
            self.hotkeys.open_settings_id,
        ]
    }

    pub(in crate::app) fn hotkey_bindings(&self) -> [Option<HotkeyBinding>; HOTKEY_FIELD_COUNT] {
        [
            Some(self.hotkeys.capture),
            self.hotkeys.pin,
            self.hotkeys.history,
            self.hotkeys.toggle_main,
            self.hotkeys.close_pins,
            self.hotkeys.open_settings,
        ]
    }

    pub(in crate::app) fn set_hotkey_id(&mut self, index: usize, id: Option<i32>) {
        match index {
            0 => self.hotkeys.capture_id = id,
            1 => self.hotkeys.pin_id = id,
            2 => self.hotkeys.history_id = id,
            3 => self.hotkeys.toggle_main_id = id,
            4 => self.hotkeys.close_pins_id = id,
            _ => self.hotkeys.open_settings_id = id,
        }
    }

    pub(in crate::app) fn restore_active_hotkeys(
        &mut self,
        restore: [bool; HOTKEY_FIELD_COUNT],
    ) -> Result<(), String> {
        let bindings = self.hotkey_bindings();
        let ids = self.hotkey_ids();
        let count = HotkeyField::ALL.len();
        let Some(handle) = self.shell.main_handle else {
            for index in 0..count {
                if restore[index] && bindings[index].is_some() && ids[index].is_none() {
                    return Err("主窗口不可用".to_owned());
                }
            }
            return Ok(());
        };
        let mut first_error = None;
        for index in 0..count {
            if !restore[index] || ids[index].is_some() {
                continue;
            }
            let Some(binding) = bindings[index] else {
                continue;
            };
            let (primary, alternate) = HotkeyField::from_index(index).slot_ids();
            let id = free_hotkey_id(primary, alternate, ids[index]);
            match binding.register(handle, id) {
                Ok(()) => {
                    self.set_hotkey_id(index, Some(id));
                    if self.hotkeys.conflicts[index]
                        .as_ref()
                        .is_some_and(|conflict| conflict.attempted == binding)
                    {
                        self.hotkeys.conflicts[index] = None;
                    }
                }
                Err(error) => {
                    let reason = format!("注册失败，可能已被其他程序占用：{error}");
                    self.record_registration_conflict(
                        HotkeyField::from_index(index),
                        binding,
                        reason,
                        true,
                    );
                    if first_error.is_none() {
                        first_error = Some(error.to_string());
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Applies a complete set of hotkeys in one transaction (ADR-0048): the
    /// new chords are registered first, the configuration is saved, and only
    /// then are the replaced chords released. Any failure rolls back hotkeys
    /// and configuration so the old bindings keep working.
    fn apply_hotkey_candidates(
        &mut self,
        candidates: [Option<HotkeyBinding>; HOTKEY_FIELD_COUNT],
        persist: bool,
    ) -> Result<(), String> {
        let count = HotkeyField::ALL.len();
        for left in 0..count {
            for right in (left + 1)..count {
                if candidates[left].is_some() && candidates[left] == candidates[right] {
                    return Err("热键不能相同".to_owned());
                }
            }
        }
        let Some(main_handle) = self.shell.main_handle else {
            return Err("主窗口不可用".to_owned());
        };
        let old_bindings = self.hotkey_bindings();
        let old_ids = self.hotkey_ids();
        let needs_registration: [bool; HOTKEY_FIELD_COUNT] = std::array::from_fn(|index| {
            candidates[index].is_some_and(|binding| {
                old_ids[index].is_none() || old_bindings[index] != Some(binding)
            })
        });
        let needs_unregister: [bool; HOTKEY_FIELD_COUNT] = std::array::from_fn(|index| {
            old_ids[index].is_some() && candidates[index] != old_bindings[index]
        });
        let slots: [i32; HOTKEY_FIELD_COUNT] = std::array::from_fn(|index| {
            let (primary, alternate) = HotkeyField::from_index(index).slot_ids();
            free_hotkey_id(primary, alternate, old_ids[index])
        });

        // Registering a candidate chord while the old chord stays active needs
        // a free slot id. A direct swap also reuses a chord owned by another
        // action, so release that own registration first and restore it on
        // failure.
        let mut released: Vec<(usize, HotkeyBinding, i32)> = Vec::new();
        for index in 0..count {
            if !needs_registration[index] {
                continue;
            }
            let Some(candidate_binding) = candidates[index] else {
                continue;
            };
            for other in 0..count {
                if other == index {
                    continue;
                }
                let (Some(id), Some(old_binding)) = (old_ids[other], old_bindings[other]) else {
                    continue;
                };
                if old_binding != candidate_binding
                    || released.iter().any(|(slot, _, _)| *slot == other)
                {
                    continue;
                }
                match hotkey::unregister(main_handle, id) {
                    Ok(()) => released.push((other, old_binding, id)),
                    Err(error) => {
                        let rollback_error = self.rollback_hotkey_changes(
                            main_handle,
                            &[None; HOTKEY_FIELD_COUNT],
                            &released,
                        );
                        return Err(rollback_message(
                            format!("无法更新{}：{error}", hotkey_action_label(index)),
                            rollback_error,
                        ));
                    }
                }
            }
        }

        let mut candidate_ids = [None; HOTKEY_FIELD_COUNT];
        for index in 0..count {
            if !needs_registration[index] {
                continue;
            }
            let Some(binding) = candidates[index] else {
                continue;
            };
            match binding.register(main_handle, slots[index]) {
                Ok(()) => candidate_ids[index] = Some(slots[index]),
                Err(error) => {
                    let rollback_error =
                        self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
                    let mut message =
                        format!("无法注册{} {binding}：{error}", hotkey_action_label(index));
                    if old_ids[index].is_some() {
                        message.push_str("；原热键保持不变");
                    } else {
                        message.push_str("；新热键未启用");
                    }
                    return Err(rollback_message(message, rollback_error));
                }
            }
        }

        if persist {
            let mut new_config = self.context.config.clone();
            if let Some(capture) = candidates[0] {
                new_config.hotkeys.capture = capture.to_string();
            }
            new_config.hotkeys.pin_clipboard = candidates[1].map(|binding| binding.to_string());
            new_config.hotkeys.history = candidates[2].map(|binding| binding.to_string());
            new_config.hotkeys.toggle_main = candidates[3].map(|binding| binding.to_string());
            new_config.hotkeys.close_pins = candidates[4].map(|binding| binding.to_string());
            new_config.hotkeys.open_settings = candidates[5].map(|binding| binding.to_string());
            if let Err(error) = new_config.save(&self.context.paths.settings_file) {
                let rollback_error =
                    self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
                return Err(rollback_message(
                    format!("无法保存热键配置：{error}"),
                    rollback_error,
                ));
            }
            self.context.config = new_config;
        }

        for index in 0..count {
            if !needs_unregister[index] || released.iter().any(|(slot, _, _)| *slot == index) {
                continue;
            }
            if let Some(id) = old_ids[index]
                && let Err(error) = hotkey::unregister(main_handle, id)
            {
                log::warn!(
                    "failed to unregister old {} hotkey after apply: {error}",
                    hotkey_action_label(index)
                );
            }
        }
        for index in 0..count {
            let new_id = if needs_registration[index] {
                candidate_ids[index]
            } else if needs_unregister[index] {
                None
            } else {
                old_ids[index]
            };
            self.set_hotkey_id(index, new_id);
        }
        if let Some(capture) = candidates[0] {
            self.hotkeys.capture = capture;
        }
        self.hotkeys.pin = candidates[1];
        self.hotkeys.history = candidates[2];
        self.hotkeys.toggle_main = candidates[3];
        self.hotkeys.close_pins = candidates[4];
        self.hotkeys.open_settings = candidates[5];
        self.refresh_hotkey_ui();
        Ok(())
    }

    fn restore_default_hotkeys(&mut self) {
        self.cancel_recording_if_active();
        let defaults = [
            HotkeyBinding::parse(hotkey::DEFAULT_CAPTURE_HOTKEY).ok(),
            HotkeyBinding::parse(hotkey::DEFAULT_PIN_HOTKEY).ok(),
            HotkeyBinding::parse(hotkey::DEFAULT_HISTORY_HOTKEY).ok(),
            HotkeyBinding::parse(hotkey::DEFAULT_TOGGLE_MAIN_HOTKEY).ok(),
            HotkeyBinding::parse(hotkey::DEFAULT_CLOSE_PINS_HOTKEY).ok(),
            HotkeyBinding::parse(crate::config::DEFAULT_OPEN_SETTINGS_HOTKEY).ok(),
        ];
        let Some(capture) = defaults[0] else {
            self.queue_alert("Dimple 快捷键", "默认快捷键配置无效，无法恢复默认。");
            return;
        };
        let candidates = [
            Some(capture),
            defaults[1],
            defaults[2],
            defaults[3],
            defaults[4],
            defaults[5],
        ];
        match self.apply_hotkey_candidates(candidates, true) {
            Ok(()) => {
                self.hotkeys.conflicts = std::array::from_fn(|_| None);
                self.invalidate_main();
                log::info!("hotkeys restored to defaults");
            }
            Err(error) => {
                self.queue_alert("Dimple 快捷键", &format!("无法恢复默认快捷键：{error}"));
            }
        }
    }

    pub(in crate::app) fn rollback_hotkey_changes(
        &mut self,
        handle: WindowHandle,
        candidate_ids: &[Option<i32>; HOTKEY_FIELD_COUNT],
        released: &[(usize, HotkeyBinding, i32)],
    ) -> Option<String> {
        for id in candidate_ids.iter().flatten() {
            if let Err(error) = hotkey::unregister(handle, *id) {
                log::warn!("failed to unregister candidate hotkey during rollback: {error}");
            }
        }
        let mut failure = None;
        for &(slot, binding, id) in released {
            if let Err(error) = binding.register(handle, id) {
                self.set_hotkey_id(slot, None);
                log::warn!(
                    "failed to restore old {} hotkey: {error}",
                    hotkey_action_label(slot)
                );
                let reason = format!("注册失败，可能已被其他程序占用：{error}");
                self.record_registration_conflict(
                    HotkeyField::from_index(slot),
                    binding,
                    reason,
                    true,
                );
                if failure.is_none() {
                    failure = Some(error.to_string());
                }
            }
        }
        failure
    }

    pub(in crate::app) fn cancel_settings(&mut self) {
        if self
            .shell
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.cancel_recording();
        }
        if self.shell.active_tab == MainTab::Hotkey {
            self.warn_pending_hotkey_conflicts();
        }
        self.close_settings_view();
        log::info!("settings closed");
    }

    /// Reminds the user once about newly detected hotkey conflicts when leaving
    /// the hotkey page or closing the program window. The conflict markers stay
    /// on the hotkey page while the conflict persists (ADR-0055).
    pub(in crate::app) fn warn_pending_hotkey_conflicts(&mut self) {
        self.refresh_hotkey_conflicts();
        let mut fields = Vec::new();
        let mut lines = Vec::new();
        for field in HotkeyField::ALL {
            if let Some(conflict) = self.hotkeys.conflicts[field.index()].as_ref() {
                if conflict.reminded {
                    continue;
                }
                fields.push(field);
                lines.push(format!(
                    "· {} {}：{}",
                    field.label(),
                    conflict.attempted,
                    conflict.reason
                ));
            }
        }
        if lines.is_empty() {
            return;
        }
        for field in fields {
            if let Some(conflict) = self.hotkeys.conflicts[field.index()].as_mut() {
                conflict.reminded = true;
            }
        }
        let message = format!("以下快捷键存在冲突：\n\n{}", lines.join("\n"));
        self.queue_alert("Dimple 快捷键冲突", &message);
    }

    pub(in crate::app) fn close_settings_view(&mut self) {
        self.shell.settings = None;
        self.shell.settings_scroll = 0;
        self.shell.active_tab = MainTab::Home;
        self.shell.main_hovered = None;
        self.shell.main_pressed = None;
        self.shell.main_focused = None;
        self.invalidate_main();
    }

    pub(in crate::app) fn refresh_hotkey_ui(&mut self) {
        let capture = self.hotkeys.capture.to_string();
        let pin = self.hotkeys.pin.map(|binding| binding.to_string());
        self.invalidate_main();
        if let Some(tray) = self.shell.tray.as_mut()
            && let Err(error) = tray.set_tooltip(&tray_tooltip(&capture, pin.as_deref()))
        {
            log::warn!("failed to update tray tooltip: {error}");
        }
    }

    pub(in crate::app) fn on_recording_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        if virtual_key == VK_ESCAPE {
            self.cancel_recording();
            return;
        }
        if hotkey::is_modifier_key(virtual_key) {
            return;
        }
        let Some(target) = self
            .shell
            .settings
            .as_ref()
            .and_then(|settings| settings.recording_target)
        else {
            return;
        };
        if target.clearable() && matches!(virtual_key, VK_BACK | VK_DELETE) {
            let restore = self.finish_recording();
            if let Err(error) = self.restore_active_hotkeys(restore) {
                self.queue_alert(
                    "Dimple 快捷键",
                    &format!("恢复原热键失败，无法清空{}：{error}。", target.label()),
                );
                return;
            }
            let mut candidates = self.hotkey_bindings();
            candidates[target.index()] = None;
            match self.apply_hotkey_candidates(candidates, true) {
                Ok(()) => {
                    self.set_hotkey_conflict(target, None);
                    self.refresh_hotkey_conflicts();
                    self.invalidate_main();
                    log::info!("cleared {target:?} hotkey");
                }
                Err(error) => {
                    self.record_hotkey_conflict(target, None, error);
                }
            }
            return;
        }
        let candidate = match HotkeyBinding::from_pressed(virtual_key, modifiers) {
            Ok(candidate) => candidate,
            Err(error) => {
                if let Some(settings) = self.shell.settings.as_mut() {
                    settings.recording_hint = Some(format!("该组合不可用：{error}，请重新输入。"));
                }
                self.invalidate_main();
                if let Some(handle) = self.shell.main_handle {
                    let _ = handle.focus();
                }
                return;
            }
        };
        let active = self.hotkey_bindings();
        let duplicate_of = duplicate_hotkey_field(target, candidate, active);
        let restore = self.finish_recording();
        if let Err(error) = self.restore_active_hotkeys(restore) {
            self.queue_alert("Dimple 快捷键", &format!("恢复原热键失败：{error}。"));
            return;
        }
        if let Some(other) = duplicate_of {
            self.record_hotkey_conflict(
                target,
                Some(candidate),
                format!("与“{}”相同", other.label()),
            );
            return;
        }
        let mut candidates = self.hotkey_bindings();
        candidates[target.index()] = Some(candidate);
        match self.apply_hotkey_candidates(candidates, true) {
            Ok(()) => {
                self.set_hotkey_conflict(target, None);
                self.refresh_hotkey_conflicts();
                self.invalidate_main();
                log::info!("applied {target:?} hotkey {candidate}");
            }
            Err(reason) => {
                self.record_hotkey_conflict(target, Some(candidate), reason);
            }
        }
    }

    fn finish_recording(&mut self) -> [bool; HOTKEY_FIELD_COUNT] {
        let Some(settings) = self.shell.settings.as_mut() else {
            return [false; HOTKEY_FIELD_COUNT];
        };
        settings.recording = false;
        settings.recording_target = None;
        settings.recording_hint = None;
        settings.recording_restore
    }

    fn record_hotkey_conflict(
        &mut self,
        target: HotkeyField,
        attempted: Option<HotkeyBinding>,
        reason: String,
    ) {
        let Some(attempted) = attempted else {
            return;
        };
        self.record_registration_conflict(target, attempted, reason, false);
    }

    pub(in crate::app) fn cancel_recording_if_active(&mut self) {
        if self
            .shell
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.cancel_recording();
        }
    }
}

pub(in crate::app) fn free_hotkey_id(primary: i32, alternate: i32, active: Option<i32>) -> i32 {
    if active == Some(primary) {
        alternate
    } else {
        primary
    }
}

#[cfg(test)]
pub(in crate::app) fn pending_hotkey_conflict(
    target: HotkeyField,
    candidate: HotkeyBinding,
    pending: [Option<HotkeyBinding>; HOTKEY_FIELD_COUNT],
) -> bool {
    duplicate_hotkey_field(target, candidate, pending).is_some()
}

fn duplicate_hotkey_field(
    target: HotkeyField,
    candidate: HotkeyBinding,
    bindings: [Option<HotkeyBinding>; HOTKEY_FIELD_COUNT],
) -> Option<HotkeyField> {
    HotkeyField::ALL
        .into_iter()
        .find(|field| *field != target && bindings[field.index()] == Some(candidate))
}

pub(in crate::app) fn hotkey_action_label(index: usize) -> &'static str {
    HotkeyField::from_index(index).label()
}

pub(in crate::app) fn rollback_message(prefix: String, rollback_error: Option<String>) -> String {
    match rollback_error {
        Some(error) => format!("{prefix}；恢复原热键失败：{error}。"),
        None => format!("{prefix}。"),
    }
}
