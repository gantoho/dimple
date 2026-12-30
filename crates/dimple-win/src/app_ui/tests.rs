//! Layout, hit-test and rendering tests for the main window and the copy-history overlay.
use super::*;

#[test]
fn primary_button_text_uses_single_line_end_ellipsis() {
    let format = single_center_vcenter_ellipsis();
    assert_ne!(format.0 & DT_END_ELLIPSIS.0, 0);
    assert_eq!(format.0 & DT_CENTER.0, DT_CENTER.0);
    assert_eq!(format.0 & DT_SINGLELINE.0, DT_SINGLELINE.0);
}

fn measure_button_label_ss(dc: HDC, font: &OwnedFont, text: &str) -> i32 {
    let _font = SelectedObject::select(dc, font.0.into(), "measure button label")
        .expect("select button font for measuring");
    let mut buffer: Vec<u16> = text.encode_utf16().collect();
    let mut bounds = RECT::default();
    let format = DRAW_TEXT_FORMAT(
        windows::Win32::Graphics::Gdi::DT_CALCRECT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
    );
    // SAFETY: The DC, selected font, UTF-16 buffer, and measurement RECT are
    // live for this call.
    unsafe {
        let _ = DrawTextW(dc, &mut buffer, &mut bounds, format);
    }
    (bounds.right - bounds.left).max(0)
}

fn assert_button_label_fits(
    dc: HDC,
    font: &OwnedFont,
    rect: RectI,
    unit: f32,
    label: &str,
    context: &str,
) {
    let (left, right) = button_label_horizontal_bounds(ss(rect.left), ss(rect.right), unit);
    let available = (right - left).max(0);
    let measured = measure_button_label_ss(dc, font, label);
    assert!(
        measured <= available,
        "{context}: label {label:?} needs {measured} ss-px but padded button leaves {available} ss-px"
    );
}

#[test]
fn every_fixed_button_keeps_its_label_inside_padded_bounds_across_dpi() {
    let screen = ScreenDc::new().expect("screen dc for button fit test");
    let memory = MemoryDc::new(screen.hdc).expect("memory dc for button fit test");
    for dpi in [96, 120, 144, 168, 192] {
        let unit = dpi as f32 / 96.0 * SS as f32;
        let fonts = Fonts::new(unit).expect("button fit fonts");
        let width = dip_px(MAIN_CLIENT_WIDTH_DIP, dpi) as u32;
        let height = dip_px(MAIN_CLIENT_HEIGHT_DIP, dpi) as u32;
        let context = format!("dpi {dpi}");

        let main = main_layout(width, height, dpi);
        assert_button_label_fits(
            memory.hdc,
            &fonts.label,
            main.start,
            unit,
            "开始截图",
            &context,
        );

        let hotkeys = hotkey_layout(width, height, dpi);
        assert_button_label_fits(
            memory.hdc,
            &fonts.label,
            hotkeys.shortcuts,
            unit,
            "快捷键一览",
            &context,
        );
        assert_button_label_fits(
            memory.hdc,
            &fonts.label,
            hotkeys.restore_defaults,
            unit,
            "恢复默认",
            &context,
        );

        let settings = settings_layout(width, height, dpi, 0);
        for (rect, label) in [
            (settings.exit_program, "主程序"),
            (settings.exit_tray, "系统托盘"),
            (settings.about, "关于"),
            (settings.restore_defaults, "恢复默认"),
        ] {
            assert_button_label_fits(
                memory.hdc,
                &fonts.label,
                rect,
                unit,
                label,
                &queue_context(&context, "settings"),
            );
        }

        let full = history_panel_layout(
            dip_px(1280, dpi) as u32,
            dip_px(720, dpi) as u32,
            dpi,
            4,
            0,
            false,
            1.0,
        );
        let full_confirm = history_panel_layout(
            dip_px(1280, dpi) as u32,
            dip_px(720, dpi) as u32,
            dpi,
            4,
            0,
            true,
            1.0,
        );
        assert_eq!(
            full.rect(HistoryAction::Clear).width(),
            full.rect(HistoryAction::Close).width(),
            "two-character clear and close buttons should share fit-content width"
        );
        assert!(
            full_confirm.rect(HistoryAction::Clear).width()
                > full.rect(HistoryAction::Clear).width(),
            "confirmation label should get its own wider fit-content button"
        );
        for (action, label) in [
            (HistoryAction::Clear, "清空"),
            (HistoryAction::Close, "关闭"),
            (HistoryAction::ZoomOut, "-"),
            (HistoryAction::ZoomReset, "800%"),
            (HistoryAction::ZoomIn, "+"),
            (HistoryAction::Copy, "复制"),
            (HistoryAction::Edit, "编辑"),
            (HistoryAction::Delete, "删除"),
            (HistoryAction::Pin, "贴图"),
        ] {
            assert_button_label_fits(
                memory.hdc,
                &fonts.label,
                full.rect(action),
                unit,
                label,
                &queue_context(&context, "full history"),
            );
        }
        assert_button_label_fits(
            memory.hdc,
            &fonts.label,
            full_confirm.rect(HistoryAction::Clear),
            unit,
            "确认清空？",
            &queue_context(&context, "confirmed full history"),
        );

        let compact = compact_clipboard_layout(
            dip_px(COMPACT_CLIPBOARD_WIDTH_DIP, dpi) as u32,
            dip_px(compact_clipboard_height_dip(4), dpi) as u32,
            dpi,
            4,
            0,
            false,
        );
        let compact_confirm = compact_clipboard_layout(
            dip_px(COMPACT_CLIPBOARD_WIDTH_DIP, dpi) as u32,
            dip_px(compact_clipboard_height_dip(4), dpi) as u32,
            dpi,
            4,
            0,
            true,
        );
        assert_eq!(
            compact.rect(HistoryAction::Clear).width(),
            compact.rect(HistoryAction::Close).width(),
            "two-character clear and close buttons should share fit-content width"
        );
        assert!(
            compact_confirm.rect(HistoryAction::Clear).width()
                > compact.rect(HistoryAction::Clear).width(),
            "confirmation label should get its own wider fit-content button"
        );
        for (action, label) in [
            (HistoryAction::Clear, "清空"),
            (HistoryAction::Close, "关闭"),
        ] {
            assert_button_label_fits(
                memory.hdc,
                &fonts.label,
                compact.rect(action),
                unit,
                label,
                &queue_context(&context, "compact history"),
            );
        }
        assert_button_label_fits(
            memory.hdc,
            &fonts.label,
            compact_confirm.rect(HistoryAction::Clear),
            unit,
            "确认清空？",
            &queue_context(&context, "confirmed compact history"),
        );

        let stepper_buttons = [
            (settings.loupe_zoom_decrease, "-"),
            (settings.loupe_zoom_increase, "+"),
            (settings.annotation_color_prev, "-"),
            (settings.annotation_color_next, "+"),
            (settings.annotation_width_decrease, "-"),
            (settings.annotation_width_increase, "+"),
            (settings.pin_opacity_decrease, "-"),
            (settings.pin_opacity_increase, "+"),
            (settings.history_storage_decrease, "-"),
            (settings.history_storage_increase, "+"),
            (settings.history_retention_decrease, "-"),
            (settings.history_retention_increase, "+"),
        ];
        for (rect, label) in stepper_buttons {
            assert_button_label_fits(
                memory.hdc,
                &fonts.label,
                rect,
                unit,
                label,
                &queue_context(&context, "settings stepper"),
            );
        }

        for action in ["检查更新", "下载 v0.1.100", "安装 v0.1.100"] {
            let action_rect = action_row_button_rect(settings.update, action, dpi);
            assert_button_label_fits(
                memory.hdc,
                &fonts.label,
                action_rect,
                unit,
                action,
                &queue_context(&context, "settings action"),
            );
        }

        let zoomed = history_panel_layout(
            dip_px(1280, dpi) as u32,
            dip_px(720, dpi) as u32,
            dpi,
            4,
            0,
            false,
            8.0,
        );
        assert_button_label_fits(
            memory.hdc,
            &fonts.label,
            zoomed.rect(HistoryAction::ZoomReset),
            unit,
            "800%",
            &queue_context(&context, "zoomed history"),
        );
    }
}

fn queue_context(base: &str, part: &str) -> String {
    format!("{base} {part}")
}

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
fn header_hide_icon_chevron_is_not_closed_into_a_triangle() {
    let frame = render_main_window(&sample_main_surface()).expect("render main window");
    let actions = header_actions_layout(MAIN_CLIENT_WIDTH_DIP as u32, 96);
    let hide = actions.hide;
    let center_x = hide.left + hide.width() / 2;
    let center_y = hide.top + hide.height() / 2;
    // Midpoint of the segment that would close the V into a triangle. The
    // open chevron must leave the header background visible here.
    let close_line_y = (f32::from(center_y as i16) + (8.5 - 12.0) * 14.0 / 24.0).round() as i32;
    let index = (close_line_y as usize * frame.width() as usize + center_x as usize) * 4;
    let pixel = &frame.data()[index..index + 4];
    assert!(
        pixel[0] > 200 && pixel[1] > 200 && pixel[2] > 200,
        "closed chevron left a stroke at the V top midpoint: {pixel:?}"
    );
}

#[test]
fn main_layout_hit_tests_actions_and_scales_with_dpi() {
    let layout = main_layout(MAIN_CLIENT_WIDTH_DIP as u32, 280, 96);
    let start_width = dip_px(fit_content_button_width_dip("开始截图", 96), 96);
    assert_eq!(layout.start.width(), start_width);
    assert_eq!(layout.start.height(), 32);
    assert_eq!(layout.hero_title.left, 78);
    assert_eq!(layout.start.left, 372 - start_width);
    assert_eq!(layout.start.right, 372);
    assert_eq!(layout.start.top, 122);
    assert_eq!(layout.start.bottom, 154);
    assert_eq!(layout.hero.left, 16);
    assert_eq!(layout.hero.right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(layout.hero.top, 102);
    assert_eq!(layout.hero.bottom, 174);
    assert_eq!(layout.quick_label.left, 24);
    assert_eq!(layout.quick_label.top, 188);
    assert_eq!(layout.quick_label.bottom, 206);
    assert_eq!(layout.quick_card.top, 212);
    assert_eq!(layout.quick_card.bottom, 316);
    assert_eq!(layout.quick_pin.top, 212);
    assert_eq!(layout.quick_pin.bottom, 264);
    assert_eq!(layout.quick_history.top, 264);
    assert_eq!(layout.quick_history.bottom, 316);
    assert_eq!(layout.quick_card.left, 16);
    assert_eq!(layout.quick_card.right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(layout.recent_label.top, 330);
    assert_eq!(layout.recent_label.bottom, 348);
    assert_eq!(layout.recent_rows[0].top, 354);
    assert_eq!(layout.recent_rows[0].bottom, 402);
    assert_eq!(layout.recent_rows[2].top, 450);
    assert_eq!(layout.recent_rows[2].bottom, 498);
    assert_eq!(layout.recent_card.bottom, 498);
    assert_eq!(home_recent_card_rect(&layout, 0, 96).height(), 84);
    assert_eq!(home_recent_card_rect(&layout, 1, 96).height(), 48);
    assert_eq!(home_recent_card_rect(&layout, 3, 96).height(), 144);
    let center = PointI::new(
        layout.start.left + layout.start.width() / 2,
        layout.start.top + layout.start.height() / 2,
    );
    assert_eq!(layout.hit_test(center), Some(MainAction::StartCapture));
    for action in [
        MainAction::PinClipboard,
        MainAction::OpenHistory,
        MainAction::OpenRecent(0),
        MainAction::OpenRecent(1),
        MainAction::OpenRecent(2),
    ] {
        let rect = layout.rect(action);
        let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
        assert_eq!(layout.hit_test(center), Some(action));
    }
    let first_recent = layout.rect(MainAction::OpenRecent(0));
    let second_recent = layout.rect(MainAction::OpenRecent(1));
    let first_center = PointI::new(
        first_recent.left + first_recent.width() / 2,
        first_recent.top + first_recent.height() / 2,
    );
    let second_center = PointI::new(
        second_recent.left + second_recent.width() / 2,
        second_recent.top + second_recent.height() / 2,
    );
    assert_eq!(layout.hit_test_with_recent(first_center, 0), None);
    assert_eq!(
        layout.hit_test_with_recent(first_center, 1),
        Some(MainAction::OpenRecent(0))
    );
    assert_eq!(layout.hit_test_with_recent(second_center, 1), None);
    assert_eq!(
        layout.hit_test_with_recent(second_center, 2),
        Some(MainAction::OpenRecent(1))
    );
    assert_eq!(layout.hit_test(PointI::new(2, 2)), None);
    assert_eq!(layout.hit_test(PointI::new(100, 140)), None);
    assert_eq!(layout.hit_test(PointI::new(100, 520)), None);

    let scaled = main_layout(600, 420, 144);
    let scaled_start_width = dip_px(fit_content_button_width_dip("开始截图", 144), 144);
    assert_eq!(scaled.hero.left, 24);
    assert_eq!(scaled.hero.right, 576);
    assert_eq!(scaled.start.left, 558 - scaled_start_width);
    assert_eq!(scaled.start.right, 558);
    assert_eq!(scaled.start.width(), scaled_start_width);
    assert_eq!(scaled.start.height(), 48);
    assert_eq!(scaled.hero_title.left, 117);
    assert!(scaled.hero.bottom > scaled.hero.top);
    assert_eq!(scaled.quick_card.left, 24);
    assert_eq!(scaled.quick_card.right, 576);
    assert_eq!(scaled.quick_pin.height(), 78);
    assert_eq!(scaled.quick_history.height(), 78);
    assert_eq!(scaled.recent_rows[0].top, 531);
    assert_eq!(scaled.recent_rows[2].bottom, 747);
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
    assert_eq!(layout.row_card(1).top, 158);
    assert_eq!(layout.row_card(1).bottom, 206);
    assert_eq!(layout.row_card(2).top, 206);
    assert_eq!(layout.row_card(2).bottom, 254);
    assert_eq!(layout.row_card(3).top, 262);
    assert_eq!(layout.row_card(3).bottom, 310);
    assert_eq!(layout.row_card(4).top, 310);
    assert_eq!(layout.row_card(4).bottom, 358);
    assert_eq!(layout.row_card(5).top, 366);
    assert_eq!(layout.row_card(5).bottom, 414);
    assert_eq!(layout.group_cards[0], RectI::new(16, 102, 384, 150));
    assert_eq!(layout.group_cards[1], RectI::new(16, 158, 384, 254));
    assert_eq!(layout.group_cards[2], RectI::new(16, 262, 384, 358));
    assert_eq!(layout.group_cards[3], RectI::new(16, 366, 384, 414));
    for index in 1..layout.group_cards.len() {
        assert_eq!(
            layout.group_cards[index].top,
            layout.group_cards[index - 1].bottom + 8
        );
    }
    assert_eq!(layout.hotkey_title.left, 72);
    assert_eq!(layout.hotkey_title.right, layout.hotkey.left - 12);
    assert_eq!(layout.pin_hotkey_title.left, 72);
    assert_eq!(layout.history_hotkey_title.left, 72);
    assert_eq!(layout.toggle_main_hotkey_title.left, 72);
    assert_eq!(layout.close_pins_hotkey_title.left, 72);
    assert_eq!(layout.open_settings_hotkey_title.left, 72);
    assert_eq!(layout.hotkey.left, MAIN_CLIENT_WIDTH_DIP - 162);
    assert_eq!(layout.hotkey.right, MAIN_CLIENT_WIDTH_DIP - 30);
    assert_eq!(layout.hotkey.width(), 132);
    assert_eq!(layout.hotkey.height(), 32);
    assert_eq!(layout.hotkey.top, 110);
    assert_eq!(layout.hotkey.bottom, 142);
    assert_eq!(layout.pin_hotkey.top, 166);
    assert_eq!(layout.history_hotkey.top, 214);
    assert_eq!(layout.toggle_main_hotkey.top, 270);
    assert_eq!(layout.close_pins_hotkey.top, 318);
    assert_eq!(layout.open_settings_hotkey.top, 374);
    assert_eq!(layout.open_settings_hotkey.bottom, 406);
    for control in [
        HotkeyControl::Hotkey,
        HotkeyControl::PinHotkey,
        HotkeyControl::HistoryHotkey,
        HotkeyControl::ToggleMainHotkey,
        HotkeyControl::ClosePinsHotkey,
        HotkeyControl::OpenSettingsHotkey,
    ] {
        let rect = layout.rect(control);
        assert_eq!(rect.left, 238);
        assert_eq!(rect.right, 370);
    }
    // Footer (ADR-0048): native shortcut-reference entry on the left and
    // restore-defaults on the right; no cancel/save buttons or status strip.
    assert_eq!(layout.shortcuts.left, 16);
    let shortcuts_width = dip_px(fit_content_button_width_dip("快捷键一览", 96), 96);
    assert_eq!(layout.shortcuts.width(), shortcuts_width);
    assert_eq!(layout.shortcuts.right, 16 + shortcuts_width);
    assert_eq!(layout.shortcuts.top, MAIN_CLIENT_HEIGHT_DIP - 46);
    assert_eq!(layout.shortcuts.bottom, MAIN_CLIENT_HEIGHT_DIP - 10);
    let restore_width = dip_px(fit_content_button_width_dip("恢复默认", 96), 96);
    assert_eq!(layout.restore_defaults.width(), restore_width);
    assert_eq!(layout.restore_defaults.left, 384 - restore_width);
    assert_eq!(layout.restore_defaults.right, 384);
    assert_eq!(layout.restore_defaults.top, MAIN_CLIENT_HEIGHT_DIP - 46);
    assert_eq!(layout.restore_defaults.bottom, MAIN_CLIENT_HEIGHT_DIP - 10);
    assert!(layout.hotkey.left > layout.row_card(0).left);
    assert!(layout.hotkey.right < layout.row_card(0).right);
    assert!(layout.shortcuts.top > layout.row_card(5).bottom);
    assert!(layout.restore_defaults.top > layout.row_card(5).bottom);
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
    assert_eq!(scaled.pin_hotkey.top, scaled.hotkey.top + 84);
    assert_eq!(scaled.history_hotkey.top, scaled.pin_hotkey.top + 72);
    assert_eq!(scaled.group_cards[1].top - scaled.group_cards[0].bottom, 12);
    let center = PointI::new(
        scaled.hotkey.left + scaled.hotkey.width() / 2,
        scaled.hotkey.top + scaled.hotkey.height() / 2,
    );
    assert_eq!(scaled.hit_test(center), Some(HotkeyControl::Hotkey));
}

#[test]
fn settings_layout_hit_tests_every_control() {
    let height = MAIN_CLIENT_HEIGHT_DIP;
    let footer_top = height - FOOTER_BOTTOM_DIP - FOOTER_BUTTON_HEIGHT_DIP;
    let viewport_bottom = footer_top - SETTINGS_FOOTER_GAP_DIP;
    let content_height = CONTENT_TOP_DIP
        + SETTINGS_ROW_COUNT as i32 * SETTINGS_ROW_HEIGHT_DIP
        + (SETTINGS_GROUP_COUNT as i32 - 1) * SETTINGS_GROUP_GAP_DIP
        + SETTINGS_BOTTOM_MARGIN_DIP;
    let max_scroll = content_height - viewport_bottom;
    assert_eq!(settings_max_scroll_px(96), max_scroll);
    assert_eq!(
        settings_max_scroll_px(144),
        dip_px(content_height, 144) - dip_px(viewport_bottom, 144)
    );
    let layout = settings_layout(
        SETTINGS_CLIENT_WIDTH_DIP as u32,
        SETTINGS_CLIENT_HEIGHT_DIP as u32,
        96,
        0,
    );
    assert_eq!(layout.autostart.left, 16);
    assert_eq!(layout.autostart.right, MAIN_CLIENT_WIDTH_DIP - 16);
    assert_eq!(layout.autostart.top, 102);
    assert_eq!(layout.autostart.bottom, 150);
    // Startup group.
    assert_eq!(layout.auto_update.top, 150);
    assert_eq!(layout.auto_update.bottom, 198);
    // Screenshot/annotation group.
    assert_eq!(layout.hide_ui.top, 206);
    assert_eq!(layout.hide_ui.bottom, 254);
    assert_eq!(layout.loupe_zoom.top, 254);
    assert_eq!(layout.loupe_zoom.bottom, 302);
    assert_eq!(layout.annotation_color.top, 302);
    assert_eq!(layout.annotation_color.bottom, 350);
    assert_eq!(layout.annotation_width.top, 350);
    assert_eq!(layout.annotation_width.bottom, 398);
    // Pin/history group.
    assert_eq!(layout.pin_opacity.top, 406);
    assert_eq!(layout.pin_opacity.bottom, 454);
    assert_eq!(layout.record_history.top, 454);
    assert_eq!(layout.record_history.bottom, 502);
    assert_eq!(layout.history_storage.top, 502);
    assert_eq!(layout.history_storage.bottom, 550);
    assert_eq!(layout.history_retention.top, 550);
    assert_eq!(layout.history_retention.bottom, 598);
    assert_eq!(layout.clipboard_only_mode.top, 598);
    assert_eq!(layout.clipboard_only_mode.bottom, 646);
    // Window/notifications group.
    assert_eq!(layout.disable_notifications.top, 654);
    assert_eq!(layout.disable_notifications.bottom, 702);
    assert_eq!(layout.exit_action.top, 702);
    assert_eq!(layout.exit_action.bottom, 750);
    // Update group.
    assert_eq!(layout.update.top, 758);
    assert_eq!(layout.update.bottom, 806);
    for row in [
        layout.autostart,
        layout.auto_update,
        layout.hide_ui,
        layout.loupe_zoom,
        layout.annotation_color,
        layout.annotation_width,
        layout.pin_opacity,
        layout.record_history,
        layout.history_storage,
        layout.history_retention,
        layout.clipboard_only_mode,
        layout.disable_notifications,
        layout.exit_action,
        layout.update,
    ] {
        assert_eq!(row.height(), 48);
    }
    // Five category section cards; rows stack without gaps inside a card.
    assert_eq!(layout.groups[0].top, 102);
    assert_eq!(layout.groups[0].bottom, 198);
    assert_eq!(layout.groups[1].top, 206);
    assert_eq!(layout.groups[1].bottom, 398);
    assert_eq!(layout.groups[2].top, 406);
    assert_eq!(layout.groups[2].bottom, 646);
    assert_eq!(layout.groups[3].top, 654);
    assert_eq!(layout.groups[3].bottom, 750);
    assert_eq!(layout.groups[4].top, 758);
    assert_eq!(layout.groups[4].bottom, 806);
    for group in layout.groups {
        assert_eq!(group.left, 16);
        assert_eq!(group.right, MAIN_CLIENT_WIDTH_DIP - 16);
    }
    // Two side-by-side exit-button choices, right-aligned inside the row.
    let exit_program_width = dip_px(fit_content_button_width_dip("主程序", 96), 96);
    let exit_tray_width = dip_px(fit_content_button_width_dip("系统托盘", 96), 96);
    assert_eq!(layout.exit_tray.right, 370);
    assert_eq!(layout.exit_tray.width(), exit_tray_width);
    assert_eq!(layout.exit_program.right, layout.exit_tray.left - 4);
    assert_eq!(layout.exit_program.width(), exit_program_width);
    assert_eq!(layout.exit_program.height(), 30);
    assert_eq!(layout.exit_program.top, 711);
    assert_eq!(layout.exit_tray.top, 711);
    assert_eq!(layout.exit_tray.right, layout.exit_action.right - 14);
    let decrease_width = dip_px(symbol_button_width_dip("-", 96), 96);
    let increase_width = dip_px(symbol_button_width_dip("+", 96), 96);
    assert_eq!(layout.loupe_zoom_decrease.height(), 28);
    assert_eq!(layout.loupe_zoom_decrease.width(), decrease_width);
    assert_eq!(layout.loupe_zoom_increase.width(), increase_width);
    assert_eq!(layout.loupe_zoom_increase.right, 370);
    assert_eq!(
        layout.loupe_zoom_value.right,
        layout.loupe_zoom_increase.left - 3
    );
    assert_eq!(layout.loupe_zoom_value.width(), 40);
    assert_eq!(
        layout.loupe_zoom_decrease.right,
        layout.loupe_zoom_value.left - 3
    );
    assert_eq!(layout.loupe_zoom_value.top, 264);
    assert!(layout.loupe_zoom_increase.right < layout.loupe_zoom.right);
    assert_eq!(layout.annotation_color_next.right, 370);
    assert_eq!(layout.annotation_width_increase.right, 370);
    assert_eq!(layout.pin_opacity_increase.right, 370);
    // The content scrolls below the 102 DIP header and above the fixed footer
    // plus its visible gap (ADR-0053, ADR-0063).
    assert_eq!(layout.viewport.top, 102);
    assert_eq!(layout.viewport.bottom, viewport_bottom);
    assert_eq!(layout.scroll_px, 0);
    let about_width = dip_px(fit_content_button_width_dip("关于", 96), 96);
    assert_eq!(layout.about.left, 16);
    assert_eq!(layout.about.width(), about_width);
    assert_eq!(layout.about.right, 16 + about_width);
    assert_eq!(layout.about.top, footer_top);
    assert_eq!(layout.about.bottom, footer_top + FOOTER_BUTTON_HEIGHT_DIP);
    assert!(layout.about.right < layout.restore_defaults.left);
    let about_center = PointI::new(
        layout.about.left + layout.about.width() / 2,
        layout.about.top + layout.about.height() / 2,
    );
    assert_eq!(layout.hit_test(about_center), Some(SettingsControl::About));
    let restore_width = dip_px(fit_content_button_width_dip("恢复默认", 96), 96);
    assert_eq!(layout.restore_defaults.left, 384 - restore_width);
    assert_eq!(layout.restore_defaults.right, 384);
    assert_eq!(layout.restore_defaults.top, footer_top);
    assert_eq!(
        layout.restore_defaults.bottom,
        footer_top + FOOTER_BUTTON_HEIGHT_DIP
    );
    let restore_center = PointI::new(
        layout.restore_defaults.left + layout.restore_defaults.width() / 2,
        layout.restore_defaults.top + layout.restore_defaults.height() / 2,
    );
    assert_eq!(
        layout.hit_test(restore_center),
        Some(SettingsControl::RestoreDefaults)
    );
    let mut seen = [false; SettingsControl::TAB_ORDER.len()];
    for scroll in [0, max_scroll] {
        let scrolled = settings_layout(
            SETTINGS_CLIENT_WIDTH_DIP as u32,
            SETTINGS_CLIENT_HEIGHT_DIP as u32,
            96,
            scroll,
        );
        assert_eq!(scrolled.scroll_px, scroll);
        for (index, control) in SettingsControl::TAB_ORDER.into_iter().enumerate() {
            let rect = scrolled.rect(control);
            assert!(rect.width() > 0 && rect.height() > 0);
            let center = PointI::new(rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            if matches!(
                control,
                SettingsControl::RestoreDefaults | SettingsControl::About
            ) {
                // The fixed footer buttons stay hit-testable at any scroll.
                assert_eq!(scrolled.hit_test(center), Some(control));
                seen[index] = true;
            } else if scrolled.viewport.contains_point(center) {
                assert_eq!(scrolled.hit_test(center), Some(control));
                seen[index] = true;
            }
        }
        // Rows scrolled above the viewport are not hit-testable.
        let above = scrolled.rect(SettingsControl::Autostart);
        if scroll > 0 {
            assert!(above.bottom <= scrolled.viewport.top);
            let above_center = PointI::new(
                above.left + above.width() / 2,
                above.top + above.height() / 2,
            );
            assert_eq!(scrolled.hit_test(above_center), None);
        }
    }
    assert!(seen.iter().all(|hit| *hit));
    assert_eq!(layout.hit_test(PointI::new(4, 4)), None);
    assert_eq!(layout.hit_test(PointI::new(300, height + 10)), None);
    assert!(layout.autostart.bottom < layout.hide_ui.top);
    // The scroll offset is clamped to the maximum.
    let clamped = settings_layout(
        SETTINGS_CLIENT_WIDTH_DIP as u32,
        SETTINGS_CLIENT_HEIGHT_DIP as u32,
        96,
        9999,
    );
    assert_eq!(clamped.scroll_px, max_scroll);
    assert_eq!(
        clamped.autostart.bottom,
        layout.autostart.bottom - max_scroll
    );
    let scaled = settings_layout(780, 450, 144, 0);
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
        HotkeyControl::OpenSettingsHotkey
    );
    assert_eq!(
        HotkeyControl::OpenSettingsHotkey.next(false),
        HotkeyControl::ShowShortcuts
    );
    assert_eq!(
        HotkeyControl::OpenSettingsHotkey.next(true),
        HotkeyControl::ClosePinsHotkey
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
        SettingsControl::LoupeZoomIncrease.next(false),
        SettingsControl::AnnotationColorPrev
    );
    assert_eq!(
        SettingsControl::AnnotationWidthIncrease.next(false),
        SettingsControl::PinOpacityDecrease
    );
    assert_eq!(
        SettingsControl::RecordHistory.next(false),
        SettingsControl::HistoryStorageDecrease
    );
    assert_eq!(
        SettingsControl::HistoryStorageDecrease.next(false),
        SettingsControl::HistoryStorageIncrease
    );
    assert_eq!(
        SettingsControl::HistoryStorageIncrease.next(false),
        SettingsControl::HistoryRetentionDecrease
    );
    assert_eq!(
        SettingsControl::HistoryRetentionDecrease.next(false),
        SettingsControl::HistoryRetentionIncrease
    );
    assert_eq!(
        SettingsControl::HistoryRetentionIncrease.next(false),
        SettingsControl::ClipboardOnlyMode
    );
    assert_eq!(
        SettingsControl::ClipboardOnlyMode.next(false),
        SettingsControl::DisableNotifications
    );
    assert_eq!(
        SettingsControl::Autostart.next(true),
        SettingsControl::RestoreDefaults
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
    assert_eq!(SettingsControl::Update.next(false), SettingsControl::About);
    assert_eq!(
        SettingsControl::About.next(false),
        SettingsControl::RestoreDefaults
    );
    assert_eq!(
        SettingsControl::RestoreDefaults.next(false),
        SettingsControl::Autostart
    );
    assert_eq!(
        SettingsControl::RestoreDefaults.next(true),
        SettingsControl::About
    );
    assert_eq!(SettingsControl::About.next(true), SettingsControl::Update);

    assert_eq!(
        MainControl::first_for_tab(MainTab::Home),
        MainControl::Home(MainAction::StartCapture)
    );
    assert_eq!(
        MainControl::last_for_tab(MainTab::Home),
        MainControl::Home(MainAction::OpenHistory)
    );
    assert_eq!(
        MainControl::Tab(MainTab::Home).next_in_tab(MainTab::Home, false),
        MainControl::Tab(MainTab::Hotkey)
    );
    assert_eq!(
        MainControl::Tab(MainTab::Home).next_in_tab(MainTab::Home, true),
        MainControl::Home(MainAction::OpenHistory)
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
        MainControl::Home(MainAction::PinClipboard)
    );
    assert_eq!(
        MainControl::Home(MainAction::PinClipboard).next_in_tab(MainTab::Home, false),
        MainControl::Home(MainAction::OpenHistory)
    );
    assert_eq!(
        MainControl::Home(MainAction::OpenHistory).next_in_tab(MainTab::Home, false),
        MainControl::Tab(MainTab::Home)
    );
    assert_eq!(
        MainControl::Home(MainAction::StartCapture).next_in_tab(MainTab::Home, true),
        MainControl::Window(WindowAction::Exit)
    );
    assert_eq!(
        MainControl::Home(MainAction::PinClipboard).next_in_tab(MainTab::Home, true),
        MainControl::Home(MainAction::StartCapture)
    );
    assert_eq!(
        MainControl::Home(MainAction::OpenHistory).next_in_tab(MainTab::Home, true),
        MainControl::Home(MainAction::PinClipboard)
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
        MainControl::Setting(SettingsControl::RestoreDefaults)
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

fn sample_main_surface_with_recent(recent_copies: &[RecentCopyView]) -> MainWindowSurface<'_> {
    MainWindowSurface {
        width: MAIN_CLIENT_WIDTH_DIP as u32,
        height: MAIN_CLIENT_HEIGHT_DIP as u32,
        dpi: 96,
        theme: Theme::Light,
        header: sample_header(MainTab::Home),
        hovered: Some(MainAction::StartCapture),
        pressed: None,
        focused: Some(MainAction::StartCapture),
        quick_pin_hotkey: "Alt+E",
        quick_history_hotkey: "Alt+V",
        recent_copies,
    }
}

fn sample_main_surface() -> MainWindowSurface<'static> {
    sample_main_surface_with_recent(&[])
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
        rect.left as usize + 3,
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
        open_settings_caption: "当前热键",
        open_settings_value: "Alt+S",
        open_settings_recording: false,
        open_settings_conflict: false,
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

    let mut settings_surface = SettingsWindowSurface {
        width: SETTINGS_CLIENT_WIDTH_DIP as u32,
        height: SETTINGS_CLIENT_HEIGHT_DIP as u32,
        dpi: 96,
        theme: Theme::Light,
        header: sample_header(MainTab::Settings),
        scroll_px: 0,
        autostart: true,
        hide_ui: false,
        disable_notifications: false,
        exit_hides_to_tray: false,
        loupe_zoom_label: "8×",
        loupe_zoom_decrease_enabled: true,
        loupe_zoom_increase_enabled: false,
        annotation_color: 0xFFFF3B30,
        annotation_width_label: "3 px",
        annotation_width_decrease_enabled: true,
        annotation_width_increase_enabled: true,
        pin_opacity_label: "100%",
        pin_opacity_decrease_enabled: true,
        pin_opacity_increase_enabled: false,
        record_history: true,
        history_storage_label: "200",
        history_storage_decrease_enabled: true,
        history_storage_increase_enabled: true,
        history_retention_label: "30",
        history_retention_decrease_enabled: true,
        history_retention_increase_enabled: true,
        clipboard_only_mode: false,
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
        0,
    );
    // At scroll 0 the viewport bottom still shows a content row clipped above
    // the footer gap, not the page background.
    let viewport_check_y = settings_geometry.viewport.bottom as usize - 4;
    let bottom_pixel =
        &settings.data()[(viewport_check_y * settings.width() as usize + 200) * 4..][..3];
    let margin_pixel =
        &settings.data()[(viewport_check_y * settings.width() as usize + 8) * 4..][..3];
    assert_ne!(bottom_pixel, margin_pixel);
    // A visible gap separates the clipped viewport from the footer button.
    let gap_y = settings_geometry.viewport.bottom as usize + 2;
    let gap_pixel = &settings.data()[(gap_y * settings.width() as usize + 200) * 4..][..3];
    let gap_margin_pixel = &settings.data()[(gap_y * settings.width() as usize + 8) * 4..][..3];
    assert_eq!(gap_pixel, gap_margin_pixel);
    // The fixed footer carries the secondary "恢复默认" button on the right.
    let restore_pixel = (settings_geometry.restore_defaults.left as usize + 12) * 4;
    let restore_row =
        (settings_geometry.restore_defaults.top as usize + 18) * settings.width() as usize * 4;
    let footer_button_pixel = &settings.data()[restore_row + restore_pixel..][..3];
    let footer_page_pixel = &settings.data()[restore_row + 8 * 4..][..3];
    assert_ne!(footer_button_pixel, footer_page_pixel);
    // Scrolled to the bottom, the exit options and update group are visible
    // with the 18 DIP bottom margin above the footer showing page background.
    settings_surface.scroll_px = settings_max_scroll_px(96);
    let scrolled = render_settings_window(&settings_surface).expect("render scrolled settings");
    assert_active_tab_pill(&scrolled, tabs.settings);
    let scrolled_geometry = settings_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
        settings_max_scroll_px(96),
    );
    assert_accent_at(&scrolled, scrolled_geometry.exit_program);
    let bottom_y = scrolled_geometry.viewport.bottom as usize - 4;
    let bottom_pixel = &scrolled.data()[(bottom_y * scrolled.width() as usize + 200) * 4..][..3];
    let margin_pixel = &scrolled.data()[(bottom_y * scrolled.width() as usize + 8) * 4..][..3];
    assert_eq!(bottom_pixel, margin_pixel);
    // The scrollbar track/thumb is drawn in the right margin.
    let bar_index = (300 * scrolled.width() as usize + 392) * 4;
    let page_index = (300 * scrolled.width() as usize + 396) * 4;
    assert_ne!(
        scrolled.data()[bar_index..bar_index + 3],
        scrolled.data()[page_index..page_index + 3]
    );

    let mut tray_surface = settings_surface;
    tray_surface.exit_hides_to_tray = true;
    let tray_settings = render_settings_window(&tray_surface).expect("render tray settings");
    assert_ne!(tray_settings.data(), scrolled.data());
    assert_accent_at(&tray_settings, scrolled_geometry.exit_tray);
    assert_eq!(
        settings_geometry.exit_action.width(),
        MAIN_CLIENT_WIDTH_DIP - 32
    );
}

#[test]
fn renders_home_quick_actions_and_up_to_three_recent_copies() {
    let thumbnail =
        Bitmap::from_bgra8(2, 2, [0u8, 255, 0, 255].repeat(4)).expect("green recent thumbnail");
    let recent = vec![
        RecentCopyView {
            kind: RecentCopyKind::Image,
            title: "图片 · 1920 × 1080".to_owned(),
            subtitle: "PNG · 12.0 MB".to_owned(),
            thumbnail: Some(std::sync::Arc::new(thumbnail)),
        },
        RecentCopyView {
            kind: RecentCopyKind::Text,
            title: "复制历史里的真实文字摘要".to_owned(),
            subtitle: "文字 · 12 字 · 1 行".to_owned(),
            thumbnail: None,
        },
        RecentCopyView {
            kind: RecentCopyKind::Text,
            title: "第二条".to_owned(),
            subtitle: "文字 · 3 字 · 1 行".to_owned(),
            thumbnail: None,
        },
    ];
    let mut surface = sample_main_surface_with_recent(&recent);
    surface.hovered = Some(MainAction::OpenRecent(1));
    surface.pressed = Some(MainAction::PinClipboard);
    surface.focused = Some(MainAction::OpenHistory);
    let frame = render_main_window(&surface).expect("render populated home");
    assert_eq!(
        (frame.width(), frame.height()),
        (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
    );
    let layout = main_layout(
        MAIN_CLIENT_WIDTH_DIP as u32,
        MAIN_CLIENT_HEIGHT_DIP as u32,
        96,
    );
    let row = layout.recent_rows[0];
    // The image row's left tile replaces the colored image glyph with the
    // actual thumbnail (30 DIP tile inset 14 DIP from the row's left edge).
    let tile_center_x = (row.left + 14 + 15) as usize;
    let tile_center_y = (row.top + 24) as usize;
    let pixel = (tile_center_y * frame.width() as usize + tile_center_x) * 4;
    assert!(
        frame.data()[pixel + 1] > 200 && frame.data()[pixel] < 80 && frame.data()[pixel + 2] < 80,
        "expected the green recent thumbnail in the image row, got {:?}",
        &frame.data()[pixel..pixel + 3]
    );

    let empty = render_main_window(&sample_main_surface()).expect("render empty recent home");
    assert_eq!(
        (empty.width(), empty.height()),
        (MAIN_CLIENT_WIDTH_DIP as u32, MAIN_CLIENT_HEIGHT_DIP as u32)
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
