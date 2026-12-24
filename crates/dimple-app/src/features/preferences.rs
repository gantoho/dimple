//! Preferences slice: hotkey recording, settings drafts and configuration commits.

use dimple_render::overlay::{normalize_loupe_zoom, stepped_loupe_zoom};
use dimple_win::app_ui::{
    HotkeyControl, MainControl, MainTab, SettingsControl, SettingsStatusTone, status_tone_for_text,
};
use dimple_win::hotkey::HotkeyBinding;
use dimple_win::window::{KeyModifiers, WindowHandle};
use dimple_win::{autostart, hotkey, update};

use crate::app::{App, Phase, VK_BACK, VK_DELETE, VK_ESCAPE};

use super::shell::{
    HOTKEY_CAPTURE, HOTKEY_CAPTURE_ALT, HOTKEY_CLOSE_PINS, HOTKEY_CLOSE_PINS_ALT, HOTKEY_HISTORY,
    HOTKEY_HISTORY_ALT, HOTKEY_PIN, HOTKEY_PIN_ALT, HOTKEY_TOGGLE_MAIN, HOTKEY_TOGGLE_MAIN_ALT,
    tray_tooltip,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum HotkeyField {
    Capture,
    Pin,
    History,
    ToggleMain,
    ClosePins,
}

impl HotkeyField {
    pub(in crate::app) const ALL: [HotkeyField; 5] = [
        HotkeyField::Capture,
        HotkeyField::Pin,
        HotkeyField::History,
        HotkeyField::ToggleMain,
        HotkeyField::ClosePins,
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
        }
    }

    pub(in crate::app) fn label(self) -> &'static str {
        match self {
            HotkeyField::Capture => "截图热键",
            HotkeyField::Pin => "贴图热键",
            HotkeyField::History => "历史热键",
            HotkeyField::ToggleMain => "窗口热键",
            HotkeyField::ClosePins => "关闭贴图",
        }
    }

    pub(in crate::app) fn clearable(self) -> bool {
        !matches!(self, HotkeyField::Capture)
    }

    pub(in crate::app) fn recording_prompt(self) -> &'static str {
        match self {
            HotkeyField::Capture => "请按下新的快捷键；按 Esc 取消录制。",
            HotkeyField::Pin => "请按下新的贴图快捷键，按 Backspace/Delete 清空；按 Esc 取消录制。",
            HotkeyField::History => {
                "请按下新的历史快捷键，按 Backspace/Delete 清空；按 Esc 取消录制。"
            }
            HotkeyField::ToggleMain => {
                "请按下新的窗口快捷键，按 Backspace/Delete 清空；按 Esc 取消录制。"
            }
            HotkeyField::ClosePins => {
                "请按下新的关闭贴图快捷键，按 Backspace/Delete 清空；按 Esc 取消录制。"
            }
        }
    }

    pub(in crate::app) fn recorded_message(self) -> &'static str {
        match self {
            HotkeyField::Capture => "新组合已记录",
            HotkeyField::Pin => "新贴图热键已记录",
            HotkeyField::History => "新历史热键已记录",
            HotkeyField::ToggleMain => "新窗口热键已记录",
            HotkeyField::ClosePins => "新关闭贴图热键已记录",
        }
    }

    pub(in crate::app) fn slot_ids(self) -> (i32, i32) {
        match self {
            HotkeyField::Capture => (HOTKEY_CAPTURE, HOTKEY_CAPTURE_ALT),
            HotkeyField::Pin => (HOTKEY_PIN, HOTKEY_PIN_ALT),
            HotkeyField::History => (HOTKEY_HISTORY, HOTKEY_HISTORY_ALT),
            HotkeyField::ToggleMain => (HOTKEY_TOGGLE_MAIN, HOTKEY_TOGGLE_MAIN_ALT),
            HotkeyField::ClosePins => (HOTKEY_CLOSE_PINS, HOTKEY_CLOSE_PINS_ALT),
        }
    }
}

pub(in crate::app) struct SettingsUi {
    pub(in crate::app) autostart: bool,
    pub(in crate::app) hide_ui: bool,
    pub(in crate::app) disable_notifications: bool,
    pub(in crate::app) exit_hides_to_tray: bool,
    pub(in crate::app) loupe_zoom: i32,
    pub(in crate::app) auto_update: bool,
    pub(in crate::app) update_title: String,
    pub(in crate::app) update_label: String,
    pub(in crate::app) status: String,
    pub(in crate::app) status_tone: SettingsStatusTone,
    pub(in crate::app) recording: bool,
    pub(in crate::app) recording_target: Option<HotkeyField>,
    pub(in crate::app) pending_capture: HotkeyBinding,
    pub(in crate::app) pending_pin: Option<HotkeyBinding>,
    pub(in crate::app) pending_history: Option<HotkeyBinding>,
    pub(in crate::app) pending_toggle_main: Option<HotkeyBinding>,
    pub(in crate::app) pending_close_pins: Option<HotkeyBinding>,
    pub(in crate::app) recording_restore: [bool; 5],
}

impl SettingsUi {
    pub(in crate::app) fn set_pending(&mut self, field: HotkeyField, value: Option<HotkeyBinding>) {
        match field {
            HotkeyField::Capture => {
                if let Some(binding) = value {
                    self.pending_capture = binding;
                }
            }
            HotkeyField::Pin => self.pending_pin = value,
            HotkeyField::History => self.pending_history = value,
            HotkeyField::ToggleMain => self.pending_toggle_main = value,
            HotkeyField::ClosePins => self.pending_close_pins = value,
        }
    }
}

impl App {
    pub(in crate::app) fn open_settings(&mut self) {
        if self.exiting || self.phase != Phase::Idle || self.main_handle.is_none() {
            return;
        }
        if self.active_tab == MainTab::Settings && self.settings.is_some() {
            self.cancel_recording_if_active("已取消录制，仍使用当前生效的热键。");
            self.show_main();
            if let Some(handle) = self.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        self.cancel_recording_if_active("已取消录制，仍使用当前生效的热键。");
        if self.settings.is_none() {
            self.settings = Some(self.build_settings_ui());
        }
        self.active_tab = MainTab::Settings;
        self.main_hovered = None;
        self.main_pressed = None;
        self.main_focused = Some(MainControl::Tab(MainTab::Settings));
        self.show_main();
        if let Some(handle) = self.main_handle {
            let _ = handle.focus();
        }
        self.invalidate_main();
        log::info!("settings tab opened");
    }

    pub(in crate::app) fn build_settings_ui(&self) -> SettingsUi {
        SettingsUi {
            autostart: self.context.config.autostart,
            hide_ui: self.context.config.hide_ui_on_capture,
            disable_notifications: self.context.config.disable_notifications,
            exit_hides_to_tray: self.context.config.exit_button_hides_to_tray,
            loupe_zoom: normalize_loupe_zoom(self.context.config.loupe_zoom),
            auto_update: self.context.config.check_updates_on_start,
            update_title: format!("当前版本 {}", update::current_version()),
            update_label: self.update_action_label(),
            status: String::new(),
            status_tone: SettingsStatusTone::Info,
            recording: false,
            pending_capture: self.capture_hotkey,
            recording_target: None,
            pending_pin: self.pin_hotkey,
            pending_history: self.history_hotkey,
            pending_toggle_main: self.toggle_main_hotkey,
            pending_close_pins: self.close_pins_hotkey,
            recording_restore: [false; 5],
        }
    }

    pub(in crate::app) fn invoke_hotkey_control(&mut self, control: HotkeyControl) {
        match control {
            HotkeyControl::Hotkey => self.begin_hotkey_recording(HotkeyField::Capture),
            HotkeyControl::PinHotkey => self.begin_hotkey_recording(HotkeyField::Pin),
            HotkeyControl::HistoryHotkey => self.begin_hotkey_recording(HotkeyField::History),
            HotkeyControl::ToggleMainHotkey => self.begin_hotkey_recording(HotkeyField::ToggleMain),
            HotkeyControl::ClosePinsHotkey => self.begin_hotkey_recording(HotkeyField::ClosePins),
            HotkeyControl::ShowShortcuts => self.open_shortcuts_dialog(),
            HotkeyControl::Cancel => self.cancel_settings(),
            HotkeyControl::Save => self.save_settings(),
        }
    }

    pub(in crate::app) fn invoke_settings_control(&mut self, control: SettingsControl) {
        match control {
            SettingsControl::Autostart => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.autostart = !settings.autostart;
                }
                self.invalidate_main();
            }
            SettingsControl::HideUi => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.hide_ui = !settings.hide_ui;
                }
                self.invalidate_main();
            }
            SettingsControl::DisableNotifications => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.disable_notifications = !settings.disable_notifications;
                }
                self.invalidate_main();
            }
            SettingsControl::ExitProgram | SettingsControl::ExitToTray => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.exit_hides_to_tray = matches!(control, SettingsControl::ExitToTray);
                }
                self.invalidate_main();
            }
            SettingsControl::LoupeZoomDecrease | SettingsControl::LoupeZoomIncrease => {
                let steps = if matches!(control, SettingsControl::LoupeZoomDecrease) {
                    -1
                } else {
                    1
                };
                if let Some(settings) = self.settings.as_mut() {
                    settings.loupe_zoom = stepped_loupe_zoom(settings.loupe_zoom, steps);
                }
                self.invalidate_main();
            }
            SettingsControl::Update => self.on_update_action(),
            SettingsControl::AutoUpdate => {
                if let Some(settings) = self.settings.as_mut() {
                    settings.auto_update = !settings.auto_update;
                }
                self.invalidate_main();
            }
            SettingsControl::Cancel => self.cancel_settings(),
            SettingsControl::Save => self.save_settings(),
        }
    }

    pub(in crate::app) fn begin_hotkey_recording(&mut self, target: HotkeyField) {
        if self.phase != Phase::Idle
            || self.active_tab != MainTab::Hotkey
            || self.settings.is_none()
        {
            return;
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            if let Some(handle) = self.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        let Some(main_handle) = self.main_handle else {
            return;
        };
        let was_ids = self.hotkey_ids();
        let bindings = self.hotkey_bindings();
        let mut paused = [false; 5];
        let count = 5;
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
                self.set_settings_status(&message);
                return;
            }
            self.set_hotkey_id(index, None);
            paused[index] = true;
        }
        if let Some(settings) = self.settings.as_mut() {
            settings.recording = true;
            settings.recording_target = Some(target);
            settings.recording_restore = [
                was_ids[0].is_some(),
                was_ids[1].is_some(),
                was_ids[2].is_some(),
                was_ids[3].is_some(),
                was_ids[4].is_some(),
            ];
            settings.status = target.recording_prompt().to_owned();
            settings.status_tone = SettingsStatusTone::Info;
        }
        self.invalidate_main();
        if let Err(error) = main_handle.focus() {
            log::warn!("failed to focus main window during recording: {error}");
        }
        log::info!("hotkey recording started for {target:?}");
    }

    pub(in crate::app) fn cancel_recording(&mut self, message: &str) {
        let restore = {
            let Some(settings) = self.settings.as_mut() else {
                return;
            };
            if !settings.recording {
                return;
            }
            settings.recording = false;
            settings.recording_target = None;
            settings.status = message.to_owned();
            settings.status_tone = status_tone_for_text(message);
            settings.recording_restore
        };
        self.invalidate_main();
        if let Err(error) = self.restore_active_hotkeys(restore) {
            self.set_settings_status(&format!("{message} 但恢复原热键失败：{error}"));
        }
    }

    pub(in crate::app) fn hotkey_ids(&self) -> [Option<i32>; 5] {
        [
            self.capture_hotkey_id,
            self.pin_hotkey_id,
            self.history_hotkey_id,
            self.toggle_main_hotkey_id,
            self.close_pins_hotkey_id,
        ]
    }

    pub(in crate::app) fn hotkey_bindings(&self) -> [Option<HotkeyBinding>; 5] {
        [
            Some(self.capture_hotkey),
            self.pin_hotkey,
            self.history_hotkey,
            self.toggle_main_hotkey,
            self.close_pins_hotkey,
        ]
    }

    pub(in crate::app) fn set_hotkey_id(&mut self, index: usize, id: Option<i32>) {
        match index {
            0 => self.capture_hotkey_id = id,
            1 => self.pin_hotkey_id = id,
            2 => self.history_hotkey_id = id,
            3 => self.toggle_main_hotkey_id = id,
            _ => self.close_pins_hotkey_id = id,
        }
    }

    pub(in crate::app) fn restore_active_hotkeys(
        &mut self,
        restore: [bool; 5],
    ) -> Result<(), String> {
        let bindings = self.hotkey_bindings();
        let ids = self.hotkey_ids();
        let count = HotkeyField::ALL.len();
        let Some(handle) = self.main_handle else {
            for index in 0..count {
                if restore[index] && bindings[index].is_some() && ids[index].is_none() {
                    return Err("主窗口不可用".to_owned());
                }
            }
            return Ok(());
        };
        for index in 0..count {
            if !restore[index] || ids[index].is_some() {
                continue;
            }
            let Some(binding) = bindings[index] else {
                continue;
            };
            let (primary, alternate) = HotkeyField::from_index(index).slot_ids();
            let id = free_hotkey_id(primary, alternate, ids[index]);
            binding
                .register(handle, id)
                .map_err(|error| error.to_string())?;
            self.set_hotkey_id(index, Some(id));
        }
        Ok(())
    }

    pub(in crate::app) fn save_settings(&mut self) {
        if self.phase != Phase::Idle {
            return;
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.set_settings_status("请先完成录制，或按 Esc 取消录制。");
            if let Some(handle) = self.main_handle {
                let _ = handle.focus();
            }
            return;
        }
        let Some((
            candidate,
            candidates,
            autostart_target,
            hide_ui_target,
            disable_notifications_target,
            exit_hides_to_tray_target,
            loupe_zoom_target,
        )) = self.settings.as_ref().map(|settings| {
            (
                settings.pending_capture,
                [
                    Some(settings.pending_capture),
                    settings.pending_pin,
                    settings.pending_history,
                    settings.pending_toggle_main,
                    settings.pending_close_pins,
                ],
                settings.autostart,
                settings.hide_ui,
                settings.disable_notifications,
                settings.exit_hides_to_tray,
                normalize_loupe_zoom(settings.loupe_zoom),
            )
        })
        else {
            return;
        };
        for left in 0..candidates.len() {
            for right in (left + 1)..candidates.len() {
                if candidates[left].is_some() && candidates[left] == candidates[right] {
                    self.set_settings_status(
                        "截图、贴图、历史、窗口和关闭贴图热键不能相同，请修改后再保存。",
                    );
                    return;
                }
            }
        }

        let old_hotkey = self.capture_hotkey;
        let old_pin = self.pin_hotkey;
        let old_history = self.history_hotkey;
        let old_toggle_main = self.toggle_main_hotkey;
        let old_close_pins = self.close_pins_hotkey;
        let old_bindings = [
            Some(old_hotkey),
            old_pin,
            old_history,
            old_toggle_main,
            old_close_pins,
        ];
        let old_ids = self.hotkey_ids();
        let old_autostart = self.context.config.autostart;
        let Some(main_handle) = self.main_handle else {
            self.set_settings_status("主窗口不可用，无法保存设置。");
            return;
        };

        let hotkey_count = HotkeyField::ALL.len();
        let needs_registration: [bool; 5] = std::array::from_fn(|index| {
            candidates[index].is_some_and(|binding| {
                old_ids[index].is_none() || old_bindings[index] != Some(binding)
            })
        });
        let needs_unregister: [bool; 5] = std::array::from_fn(|index| {
            old_ids[index].is_some() && candidates[index] != old_bindings[index]
        });
        let slots: [i32; 5] = std::array::from_fn(|index| {
            let (primary, alternate) = HotkeyField::from_index(index).slot_ids();
            free_hotkey_id(primary, alternate, old_ids[index])
        });

        // Registering a candidate chord while the old chord stays active needs
        // a free slot id. A direct swap also reuses a chord owned by another
        // action, so release that own registration first and restore it on
        // failure.
        let mut released: Vec<(usize, HotkeyBinding, i32)> = Vec::new();
        for index in 0..hotkey_count {
            if !needs_registration[index] {
                continue;
            }
            let Some(candidate_binding) = candidates[index] else {
                continue;
            };
            for other in 0..hotkey_count {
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
                        let rollback_error =
                            self.rollback_hotkey_changes(main_handle, &[None; 5], &released);
                        let message = rollback_message(
                            format!("无法更新{}：{error}", hotkey_action_label(index)),
                            rollback_error,
                        );
                        self.set_settings_status(&message);
                        return;
                    }
                }
            }
        }

        let mut candidate_ids = [None; 5];
        for index in 0..hotkey_count {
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
                    let message = rollback_message(message, rollback_error);
                    self.set_settings_status(&message);
                    self.notify_tray("Dimple 热键", &message);
                    return;
                }
            }
        }

        // Only touch the Run key when enabling autostart or when the state
        // actually changes. This keeps a restricted registry from blocking a
        // hotkey-only save.
        let apply_autostart = autostart_target || autostart_target != old_autostart;
        let exe = if apply_autostart {
            match std::env::current_exe() {
                Ok(exe) => Some(exe),
                Err(error) => {
                    let rollback_error =
                        self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
                    let message = rollback_message(
                        format!("无法读取程序路径：{error}；已回滚热键更改"),
                        rollback_error,
                    );
                    self.set_settings_status(&message);
                    return;
                }
            }
        } else {
            None
        };
        if let Some(exe) = exe.as_ref() {
            if let Err(error) = autostart::set_enabled(autostart_target, exe) {
                let rollback_error =
                    self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
                let message = rollback_message(
                    format!("应用开机自启失败：{error}；已回滚热键更改"),
                    rollback_error,
                );
                self.set_settings_status(&message);
                self.notify_tray("Dimple 设置", &message);
                return;
            }
        }

        let mut new_config = self.context.config.clone();
        new_config.hotkeys.capture = candidate.to_string();
        new_config.hotkeys.pin_clipboard = candidates[1].map(|binding| binding.to_string());
        new_config.hotkeys.history = candidates[2].map(|binding| binding.to_string());
        new_config.hotkeys.toggle_main = candidates[3].map(|binding| binding.to_string());
        new_config.hotkeys.close_pins = candidates[4].map(|binding| binding.to_string());
        new_config.autostart = autostart_target;
        new_config.hide_ui_on_capture = hide_ui_target;
        new_config.disable_notifications = disable_notifications_target;
        new_config.exit_button_hides_to_tray = exit_hides_to_tray_target;
        new_config.loupe_zoom = loupe_zoom_target;
        if let Some(settings) = self.settings.as_ref() {
            new_config.check_updates_on_start = settings.auto_update;
        }
        if let Err(error) = new_config.save(&self.context.paths.settings_file) {
            let autostart_rollback = exe
                .as_ref()
                .and_then(|exe| autostart::set_enabled(old_autostart, exe).err());
            let rollback_error =
                self.rollback_hotkey_changes(main_handle, &candidate_ids, &released);
            let mut message = match (&exe, autostart_rollback) {
                (_, Some(rollback_error)) => format!(
                    "保存设置失败：{error}；已回滚热键，但开机自启回滚失败：{rollback_error}"
                ),
                (Some(_), None) => {
                    format!("保存设置失败：{error}；已回滚热键和开机自启")
                }
                (None, None) => format!("保存设置失败：{error}；已回滚热键更改"),
            };
            message = rollback_message(message, rollback_error);
            self.set_settings_status(&message);
            self.notify_tray("Dimple 设置", &message);
            return;
        }

        for index in 0..hotkey_count {
            if !needs_unregister[index] || released.iter().any(|(slot, _, _)| *slot == index) {
                continue;
            }
            if let Some(id) = old_ids[index] {
                if let Err(error) = hotkey::unregister(main_handle, id) {
                    log::warn!(
                        "failed to unregister old {} hotkey after save: {error}",
                        hotkey_action_label(index)
                    );
                }
            }
        }
        for index in 0..hotkey_count {
            let new_id = if needs_registration[index] {
                candidate_ids[index]
            } else if needs_unregister[index] {
                None
            } else {
                old_ids[index]
            };
            self.set_hotkey_id(index, new_id);
        }
        self.context.config = new_config;
        self.capture_hotkey = candidate;
        self.pin_hotkey = candidates[1];
        self.history_hotkey = candidates[2];
        self.toggle_main_hotkey = candidates[3];
        self.close_pins_hotkey = candidates[4];
        self.refresh_hotkey_ui();
        self.close_settings_view();
        let autostart_text = if autostart_target {
            "已开启"
        } else {
            "已关闭"
        };
        let hide_ui_text = if hide_ui_target {
            "已开启"
        } else {
            "已关闭"
        };
        let disable_notifications_text = if disable_notifications_target {
            "已开启"
        } else {
            "已关闭"
        };
        let exit_button_text = if exit_hides_to_tray_target {
            "最小化到托盘"
        } else {
            "退出主程序"
        };
        let optional_text = |binding: Option<HotkeyBinding>| {
            binding
                .map(|binding| binding.to_string())
                .unwrap_or_else(|| "未设置".to_owned())
        };
        self.set_status(&format!(
            "设置已保存：截图热键 {candidate}，贴图热键{}，历史热键{}，窗口热键{}，关闭贴图热键{}，开机自启{autostart_text}，截图前自动隐藏窗口{hide_ui_text}，禁止通知{disable_notifications_text}，退出按钮{exit_button_text}，放大镜倍数{loupe_zoom_target}×。",
            optional_text(candidates[1]),
            optional_text(candidates[2]),
            optional_text(candidates[3]),
            optional_text(candidates[4]),
        ));
        log::info!("settings saved");
    }

    pub(in crate::app) fn rollback_hotkey_changes(
        &mut self,
        handle: WindowHandle,
        candidate_ids: &[Option<i32>; 5],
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
                if failure.is_none() {
                    failure = Some(error.to_string());
                }
            }
        }
        failure
    }

    pub(in crate::app) fn cancel_settings(&mut self) {
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.cancel_recording("已取消录制。");
        }
        self.close_settings_view();
        self.set_status("设置已取消。");
        log::info!("settings canceled");
    }

    pub(in crate::app) fn close_settings_view(&mut self) {
        self.settings = None;
        self.active_tab = MainTab::Home;
        self.main_hovered = None;
        self.main_pressed = None;
        self.main_focused = None;
        self.invalidate_main();
    }

    pub(in crate::app) fn set_settings_status(&mut self, message: &str) {
        log::warn!("settings: {message}");
        let changed = if let Some(settings) = self.settings.as_mut() {
            settings.status = message.to_owned();
            settings.status_tone = status_tone_for_text(message);
            true
        } else {
            false
        };
        if changed {
            self.invalidate_main();
        }
    }

    pub(in crate::app) fn refresh_hotkey_ui(&mut self) {
        let capture = self.capture_hotkey.to_string();
        let pin = self.pin_hotkey.map(|binding| binding.to_string());
        self.invalidate_main();
        if let Some(tray) = self.tray.as_mut() {
            if let Err(error) = tray.set_tooltip(&tray_tooltip(&capture, pin.as_deref())) {
                log::warn!("failed to update tray tooltip: {error}");
            }
        }
    }

    pub(in crate::app) fn on_recording_key(&mut self, virtual_key: u32, modifiers: KeyModifiers) {
        if virtual_key == VK_ESCAPE {
            self.cancel_recording("已取消录制，仍使用当前生效的热键。");
            return;
        }
        if hotkey::is_modifier_key(virtual_key) {
            return;
        }
        let Some(target) = self
            .settings
            .as_ref()
            .and_then(|settings| settings.recording_target)
        else {
            return;
        };
        if target.clearable() && matches!(virtual_key, VK_BACK | VK_DELETE) {
            let label = target.label();
            let restore = {
                let Some(settings) = self.settings.as_mut() else {
                    return;
                };
                settings.recording = false;
                settings.recording_target = None;
                settings.set_pending(target, None);
                settings.status = format!("{label}已清空；点击“保存”后生效。");
                settings.status_tone = SettingsStatusTone::Info;
                settings.recording_restore
            };
            self.invalidate_main();
            if let Err(error) = self.restore_active_hotkeys(restore) {
                self.set_settings_status(&format!("{label}已清空，但恢复原热键失败：{error}"));
            }
            log::info!("recorded empty {target:?} hotkey candidate");
            return;
        }
        let candidate = match HotkeyBinding::from_pressed(virtual_key, modifiers) {
            Ok(candidate) => candidate,
            Err(error) => {
                self.set_settings_status(&format!(
                    "该组合不可用：{error}。请重新输入，或按 Esc 取消。"
                ));
                if let Some(handle) = self.main_handle {
                    let _ = handle.focus();
                }
                return;
            }
        };
        let duplicate = self.settings.as_ref().is_some_and(|settings| {
            pending_hotkey_conflict(
                target,
                candidate,
                [
                    Some(settings.pending_capture),
                    settings.pending_pin,
                    settings.pending_history,
                    settings.pending_toggle_main,
                    settings.pending_close_pins,
                ],
            )
        });
        let restore = {
            let Some(settings) = self.settings.as_mut() else {
                return;
            };
            settings.recording = false;
            settings.recording_target = None;
            settings.set_pending(target, Some(candidate));
            let recorded = target.recorded_message();
            if duplicate {
                settings.status = format!("{recorded}；与其他待保存热键相同，请修改后再保存。");
                settings.status_tone = SettingsStatusTone::Warning;
            } else {
                settings.status = format!("{recorded}；点击“保存”后生效。");
                settings.status_tone = SettingsStatusTone::Info;
            }
            settings.recording_restore
        };
        self.invalidate_main();
        if let Err(error) = self.restore_active_hotkeys(restore) {
            self.set_settings_status(&format!("新组合已记录，但恢复原热键失败：{error}"));
        }
        log::info!("recorded {target:?} hotkey candidate {candidate}");
    }

    pub(in crate::app) fn cancel_recording_if_active(&mut self, message: &str) {
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.recording)
        {
            self.cancel_recording(message);
        }
    }

    pub(in crate::app) fn settings_dirty(&self) -> bool {
        let Some(settings) = self.settings.as_ref() else {
            return false;
        };
        settings.recording
            || settings.pending_capture != self.capture_hotkey
            || settings.pending_pin != self.pin_hotkey
            || settings.pending_history != self.history_hotkey
            || settings.pending_toggle_main != self.toggle_main_hotkey
            || settings.pending_close_pins != self.close_pins_hotkey
            || settings.autostart != self.context.config.autostart
            || settings.hide_ui != self.context.config.hide_ui_on_capture
            || settings.disable_notifications != self.context.config.disable_notifications
            || settings.exit_hides_to_tray != self.context.config.exit_button_hides_to_tray
            || normalize_loupe_zoom(settings.loupe_zoom)
                != normalize_loupe_zoom(self.context.config.loupe_zoom)
            || settings.auto_update != self.context.config.check_updates_on_start
    }
}

pub(in crate::app) fn free_hotkey_id(primary: i32, alternate: i32, active: Option<i32>) -> i32 {
    if active == Some(primary) {
        alternate
    } else {
        primary
    }
}

pub(in crate::app) fn pending_hotkey_conflict(
    target: HotkeyField,
    candidate: HotkeyBinding,
    pending: [Option<HotkeyBinding>; 5],
) -> bool {
    HotkeyField::ALL
        .iter()
        .any(|field| *field != target && pending[field.index()] == Some(candidate))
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
