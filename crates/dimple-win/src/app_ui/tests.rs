//! Layout, hit-test and rendering tests for the main window and the copy-history overlay.
use super::*;

#[test]
fn tab_bar_layout_hit_tests_every_tab_and_scales_with_dpi() {
    let tabs = tab_bar_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
    assert_eq!(tabs.bar.left, 14);
    assert_eq!(tabs.bar.top, 8);
    assert_eq!(tabs.bar.bottom, 42);
    assert_eq!(tabs.home.right, 72);
    assert_eq!(tabs.hotkey.left, 78);
    assert_eq!(tabs.hotkey.right, 170);
    assert_eq!(tabs.settings.left, 176);
    assert_eq!(tabs.settings.right, tabs.bar.right);
    assert_eq!(tabs.bar.right, 234);
    for tab in MainTab::ALL {
        let rect = tabs.rect(tab);
        assert!(rect.width() > 0 && rect.height() > 0);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(tabs.hit_test(center), Some(tab));
    }
    assert_eq!(tabs.hit_test(PointI::new(4, 4)), None);
    assert_eq!(tabs.hit_test(PointI::new(4, 70)), None);

    let scaled = tab_bar_layout(780, 144);
    assert_eq!(scaled.bar.left, 21);
    assert_eq!(scaled.bar.top, 12);
    assert_eq!(scaled.bar.bottom, 63);
    assert_eq!(scaled.home.right, scaled.hotkey.left - 9);
    assert_eq!(scaled.hotkey.right, scaled.settings.left - 9);
    assert_eq!(scaled.settings.right, 351);
    for tab in MainTab::ALL {
        let rect = scaled.rect(tab);
        assert!(rect.width() > tabs.rect(tab).width());
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(scaled.hit_test(center), Some(tab));
    }
}

#[test]
fn header_actions_layout_places_buttons_right_aligned_and_scales_with_dpi() {
    // Single-row header (ADR-0045): the two icon actions hug the right edge
    // and are vertically centred on the tab row.
    let width = MAIN_CLIENT_WIDTH_DIP as u32;
    let actions = header_actions_layout(width, 96);
    let tabs = tab_bar_layout(width, 96);
    assert_eq!(actions.hide.left, 330);
    assert_eq!(actions.hide.right, 356);
    assert_eq!(actions.hide.width(), 26);
    assert_eq!(actions.hide.height(), 26);
    assert_eq!(actions.hide.top, 12);
    assert_eq!(
        actions.hide.top + actions.hide.height() / 2,
        tabs.bar.top + tabs.bar.height() / 2
    );
    assert_eq!(actions.hide.right + 4, actions.exit.left);
    assert_eq!(actions.exit.left, 360);
    assert_eq!(actions.exit.right, MAIN_CLIENT_WIDTH_DIP - 14);
    for action in WindowAction::ALL {
        let rect = actions.rect(action);
        assert!(rect.width() > 0 && rect.height() > 0);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(actions.hit_test(center), Some(action));
    }
    assert_eq!(actions.hit_test(PointI::new(4, 4)), None);

    // The actions never collapse, even on very narrow windows.
    let narrow = header_actions_layout(240, 96);
    assert!(narrow.hide.width() > 0);
    assert!(narrow.exit.width() > 0);
    for action in WindowAction::ALL {
        let rect = narrow.rect(action);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(narrow.hit_test(center), Some(action));
    }

    let scaled = header_actions_layout(780, 144);
    assert_eq!(scaled.exit.right, 780 - 21);
    assert_eq!(scaled.hide.right, scaled.exit.left - 6);
    assert_eq!(scaled.hide.width(), 39);
    assert!(scaled.hide.left > tab_bar_layout(780, 144).bar.right);
    for action in WindowAction::ALL {
        let rect = scaled.rect(action);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(scaled.hit_test(center), Some(action));
    }
}

#[test]
fn main_layout_hit_tests_actions_and_scales_with_dpi() {
    let layout = main_layout(MAIN_CLIENT_WIDTH_DIP as u32, 280, 96, false);
    assert_eq!(layout.start.width(), 96);
    assert_eq!(layout.start.height(), 30);
    assert_eq!(layout.hero_title.left, 70);
    assert_eq!(layout.start.left, MAIN_CLIENT_WIDTH_DIP - 120);
    assert_eq!(layout.start.right, MAIN_CLIENT_WIDTH_DIP - 24);
    assert_eq!(layout.start.top, 77);
    assert_eq!(layout.start.bottom, 107);
    assert_eq!(layout.hero.top, 60);
    assert_eq!(layout.hero.bottom, 124);
    assert!(layout.status.is_empty());
    let center = PointI::new(
        layout.start.left + layout.start.width() / 2,
        layout.start.top + layout.start.height() / 2,
    );
    assert_eq!(layout.hit_test(center), Some(MainAction::StartCapture));
    assert_eq!(layout.hit_test(PointI::new(2, 2)), None);
    assert_eq!(layout.hit_test(PointI::new(100, 140)), None);
    assert_eq!(layout.hit_test(PointI::new(100, 400)), None);

    // Status strip only takes space when a status is shown.
    let with_status = main_layout(MAIN_CLIENT_WIDTH_DIP as u32, 480, 96, true);
    assert_eq!(with_status.status.top, 130);
    assert_eq!(with_status.status.bottom, 174);

    let scaled = main_layout(600, 420, 144, false);
    assert_eq!(scaled.hero.left, 21);
    assert_eq!(scaled.hero.right, 579);
    assert_eq!(scaled.start.left, 420);
    assert_eq!(scaled.start.right, 564);
    assert_eq!(scaled.start.width(), 144);
    assert_eq!(scaled.hero_title.left, 105);
    assert!(scaled.hero.bottom > scaled.hero.top);
}

#[test]
fn hotkey_layout_hit_tests_every_control() {
    let layout = hotkey_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
        false,
    );
    assert_eq!(layout.row_card(0).left, 14);
    assert_eq!(layout.row_card(0).right, MAIN_CLIENT_WIDTH_DIP - 14);
    assert_eq!(layout.row_card(0).top, 60);
    assert_eq!(layout.row_card(0).bottom, 112);
    assert_eq!(layout.row_card(4).top, 292);
    assert_eq!(layout.row_card(4).bottom, 344);
    for index in 1..5 {
        assert_eq!(
            layout.row_card(index).top,
            layout.row_card(index - 1).bottom + 6
        );
    }
    assert_eq!(layout.hotkey_title.left, 64);
    assert_eq!(layout.hotkey_title.right, layout.hotkey.left - 10);
    assert_eq!(layout.pin_hotkey_title.left, 64);
    assert_eq!(layout.history_hotkey_title.left, 64);
    assert_eq!(layout.toggle_main_hotkey_title.left, 64);
    assert_eq!(layout.close_pins_hotkey_title.left, 64);
    assert_eq!(layout.hotkey.left, MAIN_CLIENT_WIDTH_DIP - 156);
    assert_eq!(layout.hotkey.right, MAIN_CLIENT_WIDTH_DIP - 24);
    assert_eq!(layout.hotkey.width(), 132);
    assert_eq!(layout.hotkey.height(), 32);
    assert_eq!(layout.hotkey.top, 70);
    assert_eq!(layout.hotkey.bottom, 102);
    assert_eq!(layout.pin_hotkey.top, 128);
    assert_eq!(layout.history_hotkey.top, 186);
    assert_eq!(layout.toggle_main_hotkey.top, 244);
    assert_eq!(layout.close_pins_hotkey.top, 302);
    for control in [
        HotkeyControl::Hotkey,
        HotkeyControl::PinHotkey,
        HotkeyControl::HistoryHotkey,
        HotkeyControl::ToggleMainHotkey,
        HotkeyControl::ClosePinsHotkey,
    ] {
        let rect = layout.rect(control);
        assert_eq!(rect.left, 244);
        assert_eq!(rect.right, 376);
    }
    assert_eq!(layout.save.left, 290);
    assert_eq!(layout.save.right, 386);
    assert_eq!(layout.save.top, MAIN_CLIENT_HEIGHT_DIP - 40);
    assert_eq!(layout.save.bottom, MAIN_CLIENT_HEIGHT_DIP - 10);
    assert_eq!(layout.cancel.left, 212);
    assert_eq!(layout.cancel.right, 284);
    assert!(layout.status_card.is_empty());
    // The reference card moved into its own dialog; the footer now carries
    // the dialog entry button on the left (ADR-0045).
    assert_eq!(layout.shortcuts.left, 14);
    assert_eq!(layout.shortcuts.right, 110);
    assert_eq!(layout.shortcuts.top, MAIN_CLIENT_HEIGHT_DIP - 40);
    let with_status = hotkey_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
        true,
    );
    assert_eq!(with_status.status_card.top, 350);
    assert_eq!(with_status.status_card.bottom, 394);
    assert!(layout.hotkey.left > layout.row_card(0).left);
    assert!(layout.hotkey.right < layout.row_card(0).right);
    assert!(layout.shortcuts.top > layout.row_card(4).bottom);
    assert!(with_status.status_card.top > with_status.row_card(4).bottom);
    for control in HotkeyControl::TAB_ORDER {
        let rect = layout.rect(control);
        assert!(rect.width() > 0 && rect.height() > 0);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(layout.hit_test(center), Some(control));
    }
    assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
    assert!(layout.cancel.right < layout.save.left);
    let scaled = hotkey_layout(780, 450, 144, false);
    assert_eq!(scaled.hotkey.width(), 198);
    assert_eq!(scaled.hotkey.height(), 48);
    assert_eq!(scaled.row_card(0).left, 21);
    assert_eq!(scaled.row_card(0).right, 759);
    assert_eq!(scaled.pin_hotkey.top, scaled.hotkey.top + 87);
    assert_eq!(scaled.history_hotkey.top, scaled.pin_hotkey.top + 87);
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
    assert_eq!(layout.autostart.left, 14);
    assert_eq!(layout.autostart.right, MAIN_CLIENT_WIDTH_DIP - 14);
    assert_eq!(layout.autostart.top, 60);
    assert_eq!(layout.autostart.bottom, 102);
    assert_eq!(layout.hide_ui.top, 107);
    assert_eq!(layout.hide_ui.bottom, 149);
    assert_eq!(layout.disable_notifications.top, 154);
    assert_eq!(layout.disable_notifications.bottom, 196);
    assert_eq!(layout.exit_action.top, 201);
    assert_eq!(layout.exit_action.bottom, 243);
    assert_eq!(layout.loupe_zoom.top, 248);
    assert_eq!(layout.loupe_zoom.bottom, 290);
    assert_eq!(layout.update.top, 295);
    assert_eq!(layout.update.bottom, 337);
    assert_eq!(layout.auto_update.top, 342);
    assert_eq!(layout.auto_update.bottom, 384);
    for row in [
        layout.autostart,
        layout.hide_ui,
        layout.disable_notifications,
        layout.exit_action,
        layout.loupe_zoom,
        layout.update,
        layout.auto_update,
    ] {
        assert_eq!(row.height(), 42);
    }
    // Two side-by-side exit-button choices, right-aligned inside the row.
    assert_eq!(layout.exit_program.left, 172);
    assert_eq!(layout.exit_program.right, 256);
    assert_eq!(layout.exit_tray.left, 260);
    assert_eq!(layout.exit_tray.right, 372);
    assert_eq!(layout.exit_program.height(), 30);
    assert_eq!(layout.exit_program.top, 207);
    assert_eq!(layout.exit_tray.top, 207);
    assert_eq!(layout.exit_tray.right, layout.exit_action.right - 14);
    assert_eq!(layout.loupe_zoom_decrease.left, 270);
    assert_eq!(layout.loupe_zoom_decrease.right, 298);
    assert_eq!(layout.loupe_zoom_decrease.height(), 26);
    assert_eq!(layout.loupe_zoom_value.left, 301);
    assert_eq!(layout.loupe_zoom_value.right, 341);
    assert_eq!(layout.loupe_zoom_increase.left, 344);
    assert_eq!(layout.loupe_zoom_increase.right, 372);
    assert_eq!(layout.loupe_zoom_value.top, 256);
    assert!(layout.loupe_zoom_increase.right < layout.loupe_zoom.right);
    // Status strip and bottom-anchored footer share the row gap; nothing overlaps.
    assert_eq!(layout.status_card.top, 389);
    assert_eq!(layout.status_card.bottom, 433);
    assert!(layout.save.top > layout.status_card.bottom);
    assert_eq!(layout.save.top, MAIN_CLIENT_HEIGHT_DIP - 40);
    assert_eq!(layout.save.bottom, MAIN_CLIENT_HEIGHT_DIP - 10);
    assert_eq!(layout.save.left, 290);
    assert_eq!(layout.save.right, 386);
    assert_eq!(layout.cancel.left, 212);
    for control in SettingsControl::TAB_ORDER {
        let rect = layout.rect(control);
        assert!(rect.width() > 0 && rect.height() > 0);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(layout.hit_test(center), Some(control));
    }
    assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
    assert!(layout.cancel.right < layout.save.left);
    assert!(layout.autostart.bottom < layout.hide_ui.top);
    let scaled = settings_layout(780, 450, 144);
    assert_eq!(scaled.autostart.left, 21);
    assert_eq!(scaled.autostart.right, 780 - 21);
    assert_eq!(scaled.autostart.height(), 63);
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
        HotkeyControl::ShowShortcuts
    );
    assert_eq!(
        HotkeyControl::ShowShortcuts.next(false),
        HotkeyControl::Cancel
    );
    assert_eq!(HotkeyControl::Save.next(false), HotkeyControl::Hotkey);
    assert_eq!(
        SettingsControl::Autostart.next(false),
        SettingsControl::HideUi
    );
    assert_eq!(SettingsControl::Autostart.next(true), SettingsControl::Save);
    assert_eq!(
        SettingsControl::DisableNotifications.next(false),
        SettingsControl::ExitProgram
    );
    assert_eq!(
        SettingsControl::ExitProgram.next(false),
        SettingsControl::ExitToTray
    );
    assert_eq!(
        SettingsControl::ExitToTray.next(false),
        SettingsControl::LoupeZoomDecrease
    );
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
        tab_counts: [None, Some(5), None],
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

pub(super) fn assert_accent_pixel(bitmap: &Bitmap, x: usize, y: usize) {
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

/// The active tab is marked by a 2 DIP underline (spec 2.0): probe a pixel
/// inside it, clear of the rounded hover area and the label.
fn assert_active_tab_underline(bitmap: &Bitmap, tab: RectI, underline: COLORREF) {
    let x = (tab.left + 14) as usize;
    let y = (tab.bottom - 1) as usize;
    let index = (y * bitmap.width() as usize + x) * 4;
    let expected = (
        u32::from((underline.0 & 0xFF) as u8),
        u32::from(((underline.0 >> 8) & 0xFF) as u8),
        u32::from(((underline.0 >> 16) & 0xFF) as u8),
    );
    let actual = (
        u32::from(bitmap.data()[index + 2]),
        u32::from(bitmap.data()[index + 1]),
        u32::from(bitmap.data()[index]),
    );
    assert_eq!(actual, expected, "expected active-tab underline");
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
fn shortcuts_dialog_layout_scrolls_and_hits_close() {
    let layout = shortcuts_layout(
        SHORTCUTS_CLIENT_WIDTH_DIP as u32,
        SHORTCUTS_CLIENT_HEIGHT_DIP as u32,
        96,
    );
    assert_eq!(layout.close.left, 360);
    assert_eq!(layout.close.right, 386);
    assert_eq!(layout.close.top, 11);
    assert!(layout.hit_test(PointI::new(370, 24)));
    assert!(!layout.hit_test(PointI::new(20, 24)));
    assert!(layout.visible_rows() > 0);
    assert_eq!(
        layout.max_scroll(),
        crate::shortcuts::fixed_shortcut_row_count().saturating_sub(layout.visible_rows())
    );
    let scaled = shortcuts_layout(600, 720, 144);
    // DPI rounding may change the exact row count; the list must stay usable.
    assert!(scaled.visible_rows() > 0);
    assert_eq!(scaled.close.width(), 39);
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
    assert!(top_left[2] > 230 && top_left[1] > 230 && top_left[0] > 230);
    let tabs = tab_bar_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
    assert_active_tab_underline(&main, tabs.home, rgb(0x1F, 0x23, 0x28));
    assert_accent_at(
        &main,
        main_layout(
            MAIN_CLIENT_WIDTH_DIP as u32,
            MAIN_CLIENT_HEIGHT_DIP as u32,
            96,
            true,
        )
        .start,
    );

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
    };
    let hotkey = render_hotkey_window(&hotkey_surface).expect("render hotkey");
    assert_eq!(
        (hotkey.width(), hotkey.height()),
        (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
    );
    assert_eq!(hotkey.data()[3], 255);
    assert_active_tab_underline(&hotkey, tabs.hotkey, rgb(0x1F, 0x23, 0x28));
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

    // The shortcut reference is a standalone dialog now (ADR-0045): rendering
    // the hotkey page no longer depends on any list scroll state.
    let dialog_surface = ShortcutsWindowSurface {
        width: SHORTCUTS_CLIENT_WIDTH_DIP as u32,
        height: SHORTCUTS_CLIENT_HEIGHT_DIP as u32,
        dpi: 96,
        theme: Theme::Light,
        scroll: 0,
        close_hovered: false,
        close_pressed: false,
        close_focused: false,
    };
    let dialog = render_shortcuts_window(&dialog_surface).expect("render shortcut dialog");
    assert_eq!(
        (dialog.width(), dialog.height()),
        (
            SHORTCUTS_CLIENT_WIDTH_DIP as u32,
            SHORTCUTS_CLIENT_HEIGHT_DIP as u32
        )
    );
    assert_eq!(dialog.data()[3], 255);
    let mut scrolled_dialog = dialog_surface;
    scrolled_dialog.scroll = 1;
    let scrolled = render_shortcuts_window(&scrolled_dialog).expect("render scrolled dialog");
    assert_ne!(dialog.data(), scrolled.data());
    let max_scroll = shortcuts_layout(
        SHORTCUTS_CLIENT_WIDTH_DIP as u32,
        SHORTCUTS_CLIENT_HEIGHT_DIP as u32,
        96,
    )
    .max_scroll();
    scrolled_dialog.scroll = max_scroll;
    let clamped = render_shortcuts_window(&scrolled_dialog).expect("render clamped dialog");
    scrolled_dialog.scroll = usize::MAX;
    let overflowed = render_shortcuts_window(&scrolled_dialog).expect("render clamped dialog");
    assert_eq!(clamped.data(), overflowed.data());
    assert_ne!(scrolled.data(), clamped.data());

    let settings_surface = SettingsWindowSurface {
        width: SETTINGS_CLIENT_WIDTH_DIP as u32,
        height: SETTINGS_CLIENT_HEIGHT_DIP as u32,
        dpi: 96,
        theme: Theme::Light,
        header: sample_header(MainTab::Settings),
        autostart: true,
        hide_ui: false,
        disable_notifications: false,
        exit_hides_to_tray: false,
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
    assert_active_tab_underline(&settings, tabs.settings, rgb(0x1F, 0x23, 0x28));
    let settings_geometry = settings_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
    );
    assert_accent_at(&settings, settings_geometry.save);
    // Default exit-button choice (exit the program) is the filled option.
    assert_accent_at(&settings, settings_geometry.exit_program);

    let mut tray_surface = settings_surface;
    tray_surface.exit_hides_to_tray = true;
    let tray_settings = render_settings_window(&tray_surface).expect("render tray settings");
    assert_ne!(tray_settings.data(), settings.data());
    assert_accent_at(&tray_settings, settings_geometry.exit_tray);
    assert_eq!(
        settings_geometry.exit_action.width(),
        MAIN_CLIENT_WIDTH_DIP - 28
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
    assert_active_tab_underline(&dark, tabs.home, rgb(0xED, 0xEE, 0xF0));
    assert_accent_at(
        &dark,
        main_layout(
            MAIN_CLIENT_WIDTH_DIP as u32,
            MAIN_CLIENT_HEIGHT_DIP as u32,
            96,
            true,
        )
        .start,
    );

    let light_surface = sample_main_surface();
    let light = render_main_window(&light_surface).expect("render light main");
    assert_ne!(light.data()[0..3], dark.data()[0..3]);
    let _ = SETTINGS_CLIENT_HEIGHT_DIP;
}
