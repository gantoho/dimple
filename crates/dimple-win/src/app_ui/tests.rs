//! Layout, hit-test and rendering tests for the main window and the copy-history overlay.
use super::*;

#[test]
fn tab_bar_layout_hit_tests_every_tab_and_scales_with_dpi() {
    let tabs = tab_bar_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
    assert_eq!(tabs.bar.left, 16);
    assert_eq!(tabs.bar.top, 56);
    assert_eq!(tabs.bar.bottom, 92);
    assert_eq!(tabs.bar.right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(tabs.home.left, 16);
    assert_eq!(tabs.home.right, 138);
    assert_eq!(tabs.hotkey.left, 138);
    assert_eq!(tabs.hotkey.right, 261);
    assert_eq!(tabs.settings.left, 261);
    assert_eq!(tabs.settings.right, tabs.bar.right);
    for tab in MainTab::ALL {
        let rect = tabs.rect(tab);
        assert!(rect.width() > 0 && rect.height() > 0);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(tabs.hit_test(center), Some(tab));
    }
    assert_eq!(tabs.hit_test(PointI::new(4, 4)), None);
    assert_eq!(tabs.hit_test(PointI::new(8, 70)), None);

    let scaled = tab_bar_layout(780, 144);
    assert_eq!(scaled.bar.left, 24);
    assert_eq!(scaled.bar.top, 84);
    assert_eq!(scaled.bar.bottom, 138);
    assert_eq!(scaled.home.right, scaled.hotkey.left);
    assert_eq!(scaled.hotkey.right, scaled.settings.left);
    assert_eq!(scaled.settings.right, 780 - 24);
    for tab in MainTab::ALL {
        let rect = scaled.rect(tab);
        assert!(rect.width() > tabs.rect(tab).width());
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(scaled.hit_test(center), Some(tab));
    }
}

#[test]
fn header_actions_layout_places_buttons_right_aligned_and_scales_with_dpi() {
    // Phone-style header (ADR-0047): the two icon actions hug the right edge
    // of the large title row.
    let width = MAIN_CLIENT_WIDTH_DIP as u32;
    let actions = header_actions_layout(width, 96);
    assert_eq!(actions.hide.left, 326);
    assert_eq!(actions.hide.right, 352);
    assert_eq!(actions.hide.width(), 26);
    assert_eq!(actions.hide.height(), 26);
    assert_eq!(actions.hide.top, 19);
    assert_eq!(actions.hide.top + actions.hide.height() / 2, 32);
    assert_eq!(actions.hide.right + 6, actions.exit.left);
    assert_eq!(actions.exit.left, 358);
    assert_eq!(actions.exit.right, MAIN_CLIENT_WIDTH_DIP - 16);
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
    assert_eq!(scaled.exit.right, 780 - 24);
    assert_eq!(scaled.hide.right, scaled.exit.left - 9);
    assert_eq!(scaled.hide.width(), 39);
    assert_eq!(scaled.hide.height(), 39);
    for action in WindowAction::ALL {
        let rect = scaled.rect(action);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(scaled.hit_test(center), Some(action));
    }
}

#[test]
fn main_layout_hit_tests_actions_and_scales_with_dpi() {
    let layout = main_layout(MAIN_CLIENT_WIDTH_DIP as u32, 280, 96);
    assert_eq!(layout.start.width(), 96);
    assert_eq!(layout.start.height(), 32);
    assert_eq!(layout.hero_title.left, 78);
    assert_eq!(layout.start.left, 276);
    assert_eq!(layout.start.right, 372);
    assert_eq!(layout.start.top, 122);
    assert_eq!(layout.start.bottom, 154);
    assert_eq!(layout.hero.left, 16);
    assert_eq!(layout.hero.right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(layout.hero.top, 102);
    assert_eq!(layout.hero.bottom, 174);
    let center = PointI::new(
        layout.start.left + layout.start.width() / 2,
        layout.start.top + layout.start.height() / 2,
    );
    assert_eq!(layout.hit_test(center), Some(MainAction::StartCapture));
    assert_eq!(layout.hit_test(PointI::new(2, 2)), None);
    assert_eq!(layout.hit_test(PointI::new(100, 140)), None);
    assert_eq!(layout.hit_test(PointI::new(100, 400)), None);

    let scaled = main_layout(600, 420, 144);
    assert_eq!(scaled.hero.left, 24);
    assert_eq!(scaled.hero.right, 576);
    assert_eq!(scaled.start.left, 414);
    assert_eq!(scaled.start.right, 558);
    assert_eq!(scaled.start.width(), 144);
    assert_eq!(scaled.start.height(), 48);
    assert_eq!(scaled.hero_title.left, 117);
    assert!(scaled.hero.bottom > scaled.hero.top);
}

#[test]
fn hotkey_layout_hit_tests_every_control() {
    let layout = hotkey_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
    );
    assert_eq!(layout.row_card(0).left, 16);
    assert_eq!(layout.row_card(0).right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(layout.row_card(0).top, 102);
    assert_eq!(layout.row_card(0).bottom, 150);
    assert_eq!(layout.row_card(4).top, 294);
    assert_eq!(layout.row_card(4).bottom, 342);
    assert_eq!(layout.group_card.left, 16);
    assert_eq!(layout.group_card.right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(layout.group_card.top, 102);
    assert_eq!(layout.group_card.bottom, 342);
    for index in 1..5 {
        assert_eq!(
            layout.row_card(index).top,
            layout.row_card(index - 1).bottom
        );
    }
    assert_eq!(layout.hotkey_title.left, 72);
    assert_eq!(layout.hotkey_title.right, layout.hotkey.left - 12);
    assert_eq!(layout.pin_hotkey_title.left, 72);
    assert_eq!(layout.history_hotkey_title.left, 72);
    assert_eq!(layout.toggle_main_hotkey_title.left, 72);
    assert_eq!(layout.close_pins_hotkey_title.left, 72);
    assert_eq!(layout.hotkey.left, MAIN_CLIENT_WIDTH_DIP - 162);
    assert_eq!(layout.hotkey.right, MAIN_CLIENT_WIDTH_DIP - 30);
    assert_eq!(layout.hotkey.width(), 132);
    assert_eq!(layout.hotkey.height(), 32);
    assert_eq!(layout.hotkey.top, 110);
    assert_eq!(layout.hotkey.bottom, 142);
    assert_eq!(layout.pin_hotkey.top, 158);
    assert_eq!(layout.history_hotkey.top, 206);
    assert_eq!(layout.toggle_main_hotkey.top, 254);
    assert_eq!(layout.close_pins_hotkey.top, 302);
    for control in [
        HotkeyControl::Hotkey,
        HotkeyControl::PinHotkey,
        HotkeyControl::HistoryHotkey,
        HotkeyControl::ToggleMainHotkey,
        HotkeyControl::ClosePinsHotkey,
    ] {
        let rect = layout.rect(control);
        assert_eq!(rect.left, 238);
        assert_eq!(rect.right, 370);
    }
    // Footer (ADR-0048): native shortcut-reference entry on the left and
    // restore-defaults on the right; no cancel/save buttons or status strip.
    assert_eq!(layout.shortcuts.left, 16);
    assert_eq!(layout.shortcuts.right, 112);
    assert_eq!(layout.shortcuts.top, MAIN_CLIENT_HEIGHT_DIP - 46);
    assert_eq!(layout.shortcuts.bottom, MAIN_CLIENT_HEIGHT_DIP - 10);
    assert_eq!(layout.restore_defaults.left, 288);
    assert_eq!(layout.restore_defaults.right, 384);
    assert_eq!(layout.restore_defaults.top, MAIN_CLIENT_HEIGHT_DIP - 46);
    assert_eq!(layout.restore_defaults.bottom, MAIN_CLIENT_HEIGHT_DIP - 10);
    assert!(layout.hotkey.left > layout.row_card(0).left);
    assert!(layout.hotkey.right < layout.row_card(0).right);
    assert!(layout.shortcuts.top > layout.row_card(4).bottom);
    assert!(layout.restore_defaults.top > layout.row_card(4).bottom);
    for control in HotkeyControl::TAB_ORDER {
        let rect = layout.rect(control);
        assert!(rect.width() > 0 && rect.height() > 0);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(layout.hit_test(center), Some(control));
    }
    assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
    let scaled = hotkey_layout(780, 450, 144);
    assert_eq!(scaled.hotkey.width(), 198);
    assert_eq!(scaled.hotkey.height(), 48);
    assert_eq!(scaled.row_card(0).left, 24);
    assert_eq!(scaled.row_card(0).right, 756);
    assert_eq!(scaled.pin_hotkey.top, scaled.hotkey.top + 72);
    assert_eq!(scaled.history_hotkey.top, scaled.pin_hotkey.top + 72);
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
    assert_eq!(layout.autostart.left, 16);
    assert_eq!(layout.autostart.right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(layout.autostart.top, 102);
    assert_eq!(layout.autostart.bottom, 150);
    // Startup group.
    assert_eq!(layout.auto_update.top, 150);
    assert_eq!(layout.auto_update.bottom, 198);
    // Screenshot group.
    assert_eq!(layout.hide_ui.top, 206);
    assert_eq!(layout.hide_ui.bottom, 254);
    assert_eq!(layout.loupe_zoom.top, 254);
    assert_eq!(layout.loupe_zoom.bottom, 302);
    // Window/notifications group.
    assert_eq!(layout.disable_notifications.top, 310);
    assert_eq!(layout.disable_notifications.bottom, 358);
    assert_eq!(layout.exit_action.top, 358);
    assert_eq!(layout.exit_action.bottom, 406);
    // Update group.
    assert_eq!(layout.update.top, 414);
    assert_eq!(layout.update.bottom, 462);
    for row in [
        layout.autostart,
        layout.auto_update,
        layout.hide_ui,
        layout.loupe_zoom,
        layout.disable_notifications,
        layout.exit_action,
        layout.update,
    ] {
        assert_eq!(row.height(), 48);
    }
    // Four category section cards; rows stack without gaps inside a card.
    assert_eq!(layout.groups[0].top, 102);
    assert_eq!(layout.groups[0].bottom, 198);
    assert_eq!(layout.groups[1].top, 206);
    assert_eq!(layout.groups[1].bottom, 302);
    assert_eq!(layout.groups[2].top, 310);
    assert_eq!(layout.groups[2].bottom, 406);
    assert_eq!(layout.groups[3].top, 414);
    assert_eq!(layout.groups[3].bottom, 462);
    for group in layout.groups {
        assert_eq!(group.left, 16);
        assert_eq!(group.right, MAIN_CLIENT_WIDTH_DIP - 16);
    }
    // Two side-by-side exit-button choices, right-aligned inside the row.
    assert_eq!(layout.exit_program.left, 170);
    assert_eq!(layout.exit_program.right, 254);
    assert_eq!(layout.exit_tray.left, 258);
    assert_eq!(layout.exit_tray.right, 370);
    assert_eq!(layout.exit_program.height(), 30);
    assert_eq!(layout.exit_program.top, 367);
    assert_eq!(layout.exit_tray.top, 367);
    assert_eq!(layout.exit_tray.right, layout.exit_action.right - 14);
    assert_eq!(layout.loupe_zoom_decrease.left, 268);
    assert_eq!(layout.loupe_zoom_decrease.right, 296);
    assert_eq!(layout.loupe_zoom_decrease.height(), 28);
    assert_eq!(layout.loupe_zoom_value.left, 299);
    assert_eq!(layout.loupe_zoom_value.right, 339);
    assert_eq!(layout.loupe_zoom_increase.left, 342);
    assert_eq!(layout.loupe_zoom_increase.right, 370);
    assert_eq!(layout.loupe_zoom_value.top, 264);
    assert!(layout.loupe_zoom_increase.right < layout.loupe_zoom.right);
    // Settings apply immediately and the footer is gone (ADR-0048): the last
    // group ends at 462 DIP with an 18 DIP bottom margin inside the 480 DIP
    // shared window height.
    assert_eq!(MAIN_CLIENT_HEIGHT_DIP, 480);
    assert_eq!(layout.groups[3].bottom, 462);
    assert_eq!(MAIN_CLIENT_HEIGHT_DIP - layout.groups[3].bottom, 18);
    for control in SettingsControl::TAB_ORDER {
        let rect = layout.rect(control);
        assert!(rect.width() > 0 && rect.height() > 0);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(layout.hit_test(center), Some(control));
    }
    assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
    assert_eq!(layout.hit_test(PointI::new(300, 470)), None);
    assert!(layout.autostart.bottom < layout.hide_ui.top);
    let scaled = settings_layout(780, 450, 144);
    assert_eq!(scaled.autostart.left, 24);
    assert_eq!(scaled.autostart.right, 780 - 24);
    assert_eq!(scaled.autostart.height(), 72);
}

#[test]
fn control_tab_orders_cycle_both_ways() {
    assert_eq!(WindowAction::HideToTray.next(false), WindowAction::Exit);
    assert_eq!(WindowAction::HideToTray.next(true), WindowAction::Exit);
    assert_eq!(HotkeyControl::Hotkey.next(false), HotkeyControl::PinHotkey);
    assert_eq!(
        HotkeyControl::Hotkey.next(true),
        HotkeyControl::RestoreDefaults
    );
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
        HotkeyControl::RestoreDefaults
    );
    assert_eq!(
        HotkeyControl::RestoreDefaults.next(false),
        HotkeyControl::Hotkey
    );
    assert_eq!(
        SettingsControl::Autostart.next(false),
        SettingsControl::AutoUpdate
    );
    assert_eq!(
        SettingsControl::AutoUpdate.next(false),
        SettingsControl::HideUi
    );
    assert_eq!(
        SettingsControl::Autostart.next(true),
        SettingsControl::Update
    );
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
        SettingsControl::Update
    );
    assert_eq!(
        SettingsControl::Update.next(false),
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
        MainControl::Hotkey(HotkeyControl::RestoreDefaults)
    );
    assert_eq!(
        MainControl::first_for_tab(MainTab::Settings),
        MainControl::Setting(SettingsControl::Autostart)
    );
    assert_eq!(
        MainControl::last_for_tab(MainTab::Settings),
        MainControl::Setting(SettingsControl::Update)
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

fn sample_main_surface() -> MainWindowSurface {
    MainWindowSurface {
        width: MAIN_CLIENT_WIDTH_DIP as u32,
        height: MAIN_CLIENT_HEIGHT_DIP as u32,
        dpi: 96,
        theme: Theme::Light,
        header: sample_header(MainTab::Home),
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

/// The active tab is marked by the filled accent pill inside its segment
/// (ADR-0047): probe a pixel clear of the centred label.
fn assert_active_tab_pill(bitmap: &Bitmap, tab: RectI) {
    assert_accent_pixel(
        bitmap,
        (tab.left + 10) as usize,
        (tab.top + tab.height() / 2) as usize,
    );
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
    assert_active_tab_pill(&main, tabs.home);
    assert_accent_at(
        &main,
        main_layout(
            MAIN_CLIENT_WIDTH_DIP as u32,
            MAIN_CLIENT_HEIGHT_DIP as u32,
            96,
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
        hotkey_conflict: false,
        pin_caption: "快捷键冲突",
        pin_value: "Alt+H",
        pin_recording: false,
        pin_conflict: true,
        history_caption: "当前热键",
        history_value: "Alt+H",
        history_recording: false,
        history_conflict: false,
        toggle_main_caption: "当前热键",
        toggle_main_value: "Alt+W",
        toggle_main_recording: false,
        toggle_main_conflict: false,
        close_pins_caption: "当前热键",
        close_pins_value: "Alt+X",
        close_pins_recording: false,
        close_pins_conflict: false,
        hovered: Some(HotkeyControl::RestoreDefaults),
        pressed: None,
        focused: Some(HotkeyControl::Hotkey),
    };
    let hotkey = render_hotkey_window(&hotkey_surface).expect("render hotkey");
    assert_eq!(
        (hotkey.width(), hotkey.height()),
        (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
    );
    assert_eq!(hotkey.data()[3], 255);
    assert_active_tab_pill(&hotkey, tabs.hotkey);
    // The footer now only carries secondary buttons (shortcut reference and
    // restore defaults), so its pixels must differ from the page background.
    let hotkey_geometry = hotkey_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
    );
    let restore_pixel = hotkey_geometry.restore_defaults.left as usize + 12;
    let restore_y = hotkey_geometry.restore_defaults.top as usize + 18;
    let restore_index = (restore_y * hotkey.width() as usize + restore_pixel) * 4;
    let page_index = (restore_y * hotkey.width() as usize + 8) * 4;
    assert_ne!(
        hotkey.data()[restore_index..restore_index + 3],
        hotkey.data()[page_index..page_index + 3]
    );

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
        hovered: Some(SettingsControl::Update),
        pressed: Some(SettingsControl::HideUi),
        focused: Some(SettingsControl::Autostart),
    };
    let settings = render_settings_window(&settings_surface).expect("render settings");
    assert_eq!(
        (settings.width(), settings.height()),
        (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
    );
    assert_eq!(settings.data()[3], 255);
    assert_active_tab_pill(&settings, tabs.settings);
    let settings_geometry = settings_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
    );
    // Default exit-button choice (exit the program) is the filled option.
    assert_accent_at(&settings, settings_geometry.exit_program);
    // With the footer removed (ADR-0048), the bottom margin shows the page
    // background rather than any button or status card.
    let bottom_pixel = &settings.data()[(470 * settings.width() as usize + 200) * 4..][..3];
    let margin_pixel = &settings.data()[(470 * settings.width() as usize + 8) * 4..][..3];
    assert_eq!(bottom_pixel, margin_pixel);

    let mut tray_surface = settings_surface;
    tray_surface.exit_hides_to_tray = true;
    let tray_settings = render_settings_window(&tray_surface).expect("render tray settings");
    assert_ne!(tray_settings.data(), settings.data());
    assert_accent_at(&tray_settings, settings_geometry.exit_tray);
    assert_eq!(
        settings_geometry.exit_action.width(),
        MAIN_CLIENT_WIDTH_DIP - 32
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
    assert_active_tab_pill(&dark, tabs.home);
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
