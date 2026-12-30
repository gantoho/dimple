//! GPUI-rendered application dialogs (ADR-0082, ADR-0083).
//!
//! All in-app message, confirmation, shortcut-reference and startup-error
//! dialogs use the same GPUI `WindowKind::Dialog` modal presentation as the
//! About dialog: native system caption/close button, centered work-area
//! window, GPUI Flexbox content, DirectWrite text, D3D11 rendering and
//! GPUI keyboard/mouse handling. Native system file dialogs and tray/context
//! menus remain OS-owned controls.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Bounds, Context, FocusHandle, FontWeight, QuitMode, Render, Rgba, SharedString,
    TitlebarOptions, Window, WindowAppearance, WindowBounds, WindowKind, WindowOptions, actions,
    div, prelude::*, px, rgb, size,
};
use gpui_platform_windows::WindowsPlatform;

use dimple_win::window::WindowHandle;

actions!(dimple_dialog, [ConfirmDialog, CancelDialog]);

const FRAME_WIDTH_DIP: f32 = 16.0;
const FRAME_HEIGHT_DIP: f32 = 39.0;
const CLIENT_MARGIN_DIP: f32 = 16.0;
const CARD_PADDING_X_DIP: f32 = 24.0;
const CARD_PADDING_TOP_DIP: f32 = 20.0;
const CARD_PADDING_BOTTOM_DIP: f32 = 18.0;
const ICON_SIZE_DIP: f32 = 40.0;
const ICON_GAP_DIP: f32 = 8.0;
const TITLE_HEIGHT_DIP: f32 = 24.0;
const TITLE_GAP_DIP: f32 = 6.0;
const BODY_FONT_DIP: f32 = 13.0;
const BODY_LINE_HEIGHT_DIP: f32 = 20.0;
const BUTTON_GAP_DIP: f32 = 14.0;
const BUTTON_HEIGHT_DIP: f32 = 34.0;
const HINT_HEIGHT_DIP: f32 = 16.0;
const DEFAULT_DIALOG_WIDTH_DIP: f32 = 440.0;
const SCROLLABLE_DIALOG_WIDTH_DIP: f32 = 560.0;
const MAX_COMPACT_BODY_LINES: usize = 10;
const MAX_SCROLLABLE_BODY_LINES: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum DialogIcon {
    Info,
    Warning,
    Question,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DialogPalette {
    bg: Rgba,
    card_bg: Rgba,
    text_primary: Rgba,
    text_secondary: Rgba,
    button_bg: Rgba,
    button_hover_bg: Rgba,
    button_pressed_bg: Rgba,
    accent: Rgba,
    accent_hover: Rgba,
    accent_pressed: Rgba,
    info: Rgba,
    warning: Rgba,
    question: Rgba,
    white: Rgba,
}

impl DialogPalette {
    fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                bg: rgb(0x0C0D0F),
                card_bg: rgb(0x1C1D21),
                text_primary: rgb(0xF6F7F9),
                text_secondary: rgb(0xA0A6B0),
                button_bg: rgb(0x292B31),
                button_hover_bg: rgb(0x34373E),
                button_pressed_bg: rgb(0x3D414A),
                accent: rgb(0x2F7CF6),
                accent_hover: rgb(0x438BFA),
                accent_pressed: rgb(0x2568D8),
                info: rgb(0x2F7CF6),
                warning: rgb(0xD97706),
                question: rgb(0x7C5CFA),
                white: rgb(0xFFFFFF),
            },
            _ => Self {
                bg: rgb(0xF2F3F6),
                card_bg: rgb(0xFFFFFF),
                text_primary: rgb(0x14161A),
                text_secondary: rgb(0x6A727E),
                button_bg: rgb(0xE7E9EE),
                button_hover_bg: rgb(0xDDE1E8),
                button_pressed_bg: rgb(0xD2D7E0),
                accent: rgb(0x2F7CF6),
                accent_hover: rgb(0x438BFA),
                accent_pressed: rgb(0x2568D8),
                info: rgb(0x2F7CF6),
                warning: rgb(0xD97706),
                question: rgb(0x7C5CFA),
                white: rgb(0xFFFFFF),
            },
        }
    }
}

struct DialogRequest {
    title: String,
    message: String,
    icon: DialogIcon,
    primary_label: String,
    secondary_label: Option<String>,
    scrollable: bool,
}

impl DialogRequest {
    fn width_dip(&self) -> f32 {
        if self.scrollable {
            SCROLLABLE_DIALOG_WIDTH_DIP
        } else {
            DEFAULT_DIALOG_WIDTH_DIP
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DialogGeometry {
    outer_width: f32,
    outer_height: f32,
    card_width: f32,
    card_height: f32,
    body_width: f32,
    body_lines: usize,
}

fn estimate_body_lines(message: &str, body_width: f32) -> usize {
    let units_per_line = (body_width / BODY_FONT_DIP).max(8.0);
    let lines: usize = message
        .split('\n')
        .map(|line| {
            let units: f32 = line
                .chars()
                .map(|ch| if ch.is_ascii() { 0.58 } else { 1.0 })
                .sum();
            ((units / units_per_line).ceil() as usize).max(1)
        })
        .sum();
    lines.max(1)
}

fn dialog_geometry(request: &DialogRequest) -> DialogGeometry {
    let outer_width = request.width_dip();
    let card_width = outer_width - FRAME_WIDTH_DIP - 2.0 * CLIENT_MARGIN_DIP;
    let body_width = card_width - 2.0 * CARD_PADDING_X_DIP;
    let max_lines = if request.scrollable {
        MAX_SCROLLABLE_BODY_LINES
    } else {
        MAX_COMPACT_BODY_LINES
    };
    let body_lines = estimate_body_lines(&request.message, body_width).min(max_lines);
    let hint_height = if request.scrollable {
        HINT_HEIGHT_DIP
    } else {
        0.0
    };
    let card_height = CARD_PADDING_TOP_DIP
        + ICON_SIZE_DIP
        + ICON_GAP_DIP
        + TITLE_HEIGHT_DIP
        + TITLE_GAP_DIP
        + body_lines as f32 * BODY_LINE_HEIGHT_DIP
        + BUTTON_GAP_DIP
        + BUTTON_HEIGHT_DIP
        + CARD_PADDING_BOTTOM_DIP
        + hint_height;
    let outer_height = card_height + 2.0 * CLIENT_MARGIN_DIP + FRAME_HEIGHT_DIP;
    DialogGeometry {
        outer_width,
        outer_height,
        card_width,
        card_height,
        body_width,
        body_lines,
    }
}

struct DialogView {
    focus_handle: FocusHandle,
    title: SharedString,
    message: SharedString,
    icon: DialogIcon,
    primary_label: SharedString,
    secondary_label: Option<SharedString>,
    scrollable: bool,
    geometry: DialogGeometry,
    result: Rc<Cell<Option<bool>>>,
}

impl DialogView {
    fn finish(&mut self, window: &mut Window, confirmed: bool) {
        if self.result.get().is_none() {
            self.result.set(Some(confirmed));
        }
        window.remove_window();
    }
}

impl Render for DialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DialogPalette::for_appearance(window.appearance());
        let (icon_color, icon_glyph) = match self.icon {
            DialogIcon::Info => (palette.info, "i"),
            DialogIcon::Warning => (palette.warning, "!"),
            DialogIcon::Question => (palette.question, "?"),
        };
        let palette_for_hover = palette;
        let palette_for_active = palette;
        let primary_palette_hover = palette;
        let primary_palette_active = palette;
        let primary_label = self.primary_label.clone();
        let secondary_label = self.secondary_label.clone();
        let message = self.message.clone();
        let scrollable = self.scrollable;

        div()
            .id("dialog-root")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ConfirmDialog, window, _| {
                this.finish(window, true);
            }))
            .on_action(cx.listener(|this, _: &CancelDialog, window, _| {
                this.finish(window, false);
            }))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .size_full()
            .bg(palette.bg)
            .text_color(palette.text_primary)
            .font_family("Microsoft YaHei UI")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .flex_none()
                    .w(px(self.geometry.card_width))
                    .h(px(self.geometry.card_height))
                    .pt(px(CARD_PADDING_TOP_DIP))
                    .pb(px(CARD_PADDING_BOTTOM_DIP))
                    .px(px(CARD_PADDING_X_DIP))
                    .bg(palette.card_bg)
                    .rounded(px(20.0))
                    .child(
                        div()
                            .flex_none()
                            .size(px(ICON_SIZE_DIP))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(ICON_SIZE_DIP * 0.5))
                            .bg(icon_color)
                            .text_size(px(20.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.white)
                            .child(icon_glyph),
                    )
                    .child(
                        div()
                            .flex_none()
                            .mt(px(ICON_GAP_DIP))
                            .h(px(TITLE_HEIGHT_DIP))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .id("dialog-body")
                            .mt(px(TITLE_GAP_DIP))
                            .flex_1()
                            .w_full()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .w_full()
                                    .text_size(px(BODY_FONT_DIP))
                                    .line_height(px(BODY_LINE_HEIGHT_DIP))
                                    .text_color(palette.text_secondary)
                                    .when(!scrollable, |body| body.text_center())
                                    .child(message),
                            ),
                    )
                    .when(scrollable, |card| {
                        card.child(
                            div()
                                .flex_none()
                                .h(px(HINT_HEIGHT_DIP))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(10.5))
                                .text_color(palette.text_secondary)
                                .child("滚轮滚动查看全部"),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .mt(px(BUTTON_GAP_DIP))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .when_some(secondary_label, |row, label| {
                                row.child(
                                    div()
                                        .id("dialog-secondary-button")
                                        .role(gpui::Role::Button)
                                        .aria_label(label.clone())
                                        .h(px(BUTTON_HEIGHT_DIP))
                                        .px(px(16.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(BUTTON_HEIGHT_DIP * 0.5))
                                        .bg(palette_for_hover.button_bg)
                                        .hover(move |style| {
                                            style.bg(palette_for_hover.button_hover_bg)
                                        })
                                        .active(move |style| {
                                            style.bg(palette_for_active.button_pressed_bg)
                                        })
                                        .cursor_pointer()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(label)
                                        .on_click(cx.listener(|this, _, window, _| {
                                            this.finish(window, false);
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .id("dialog-primary-button")
                                    .role(gpui::Role::Button)
                                    .aria_label(primary_label.clone())
                                    .h(px(BUTTON_HEIGHT_DIP))
                                    .px(px(16.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(BUTTON_HEIGHT_DIP * 0.5))
                                    .bg(palette.accent)
                                    .hover(move |style| {
                                        style.bg(primary_palette_hover.accent_hover)
                                    })
                                    .active(move |style| {
                                        style.bg(primary_palette_active.accent_pressed)
                                    })
                                    .cursor_pointer()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.white)
                                    .child(primary_label)
                                    .on_click(cx.listener(|this, _, window, _| {
                                        this.finish(window, true);
                                    })),
                            ),
                    ),
            )
    }
}

fn dialog_window_options(title: &str, bounds: Bounds<gpui::Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_owned().into()),
            appears_transparent: false,
            traffic_light_position: None,
        }),
        kind: WindowKind::Dialog,
        is_resizable: false,
        is_minimizable: false,
        focus: true,
        show: true,
        ..Default::default()
    }
}

fn dialog_key_bindings() -> [gpui::KeyBinding; 3] {
    [
        gpui::KeyBinding::new("escape", CancelDialog, None),
        gpui::KeyBinding::new("enter", ConfirmDialog, None),
        gpui::KeyBinding::new("space", ConfirmDialog, None),
    ]
}

fn run_gpui_dialog(request: &DialogRequest) -> Result<bool, String> {
    let geometry = dialog_geometry(request);
    let result = Rc::new(Cell::new(None));
    let view_result = Rc::clone(&result);
    let platform = WindowsPlatform::new(false)
        .map_err(|error| format!("failed to initialize GPUI Windows platform: {error:#}"))?;
    let application = gpui::Application::with_platform(Rc::new(platform))
        .with_quit_mode(QuitMode::LastWindowClosed);
    let title = request.title.clone();
    let message = request.message.clone();
    let primary_label = request.primary_label.clone();
    let secondary_label = request.secondary_label.clone();
    let icon = request.icon;
    let scrollable = request.scrollable;
    application.run(move |cx| {
        cx.bind_keys(dialog_key_bindings());
        let bounds = Bounds::centered(
            None,
            size(px(geometry.outer_width), px(geometry.outer_height)),
            cx,
        );
        cx.open_window(dialog_window_options(&title, bounds), move |window, cx| {
            let view = cx.new(|cx| {
                let focus_handle = cx.focus_handle();
                focus_handle.focus(window, cx);
                DialogView {
                    focus_handle,
                    title: title.into(),
                    message: message.into(),
                    icon,
                    primary_label: primary_label.into(),
                    secondary_label: secondary_label.map(Into::into),
                    scrollable,
                    geometry,
                    result: view_result,
                }
            });
            window.activate_window();
            view
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    Ok(result.get().unwrap_or(false))
}

fn run_with_owner(owner: Option<WindowHandle>, request: DialogRequest) -> Result<bool, String> {
    let owner = owner.filter(|handle| handle.is_valid());
    if let Some(owner) = owner {
        let _ = owner.activate();
        let _ = owner.focus();
    }
    let result = run_gpui_dialog(&request);
    if let Some(owner) = owner {
        // Safety net: GPUI re-enables the owner when the dialog window is
        // destroyed, but the application must never keep it disabled even if
        // GPUI reports an error before creating the window.
        owner.set_enabled(true);
        let _ = owner.activate();
        let _ = owner.focus();
    }
    result
}

pub(in crate::app) fn show_message_dialog(
    owner: Option<WindowHandle>,
    title: &str,
    message: &str,
    icon: DialogIcon,
    scrollable: bool,
) -> Result<(), String> {
    let request = DialogRequest {
        title: title.to_owned(),
        message: message.replace("\r\n", "\n").replace('\r', "\n"),
        icon,
        primary_label: if scrollable {
            "关闭".to_owned()
        } else {
            "确定".to_owned()
        },
        secondary_label: None,
        scrollable,
    };
    run_with_owner(owner, request).map(|_| ())
}

pub(in crate::app) fn show_confirm_dialog(
    owner: Option<WindowHandle>,
    title: &str,
    message: &str,
    icon: DialogIcon,
    confirm_label: &str,
    cancel_label: &str,
) -> Result<bool, String> {
    let request = DialogRequest {
        title: title.to_owned(),
        message: message.replace("\r\n", "\n").replace('\r', "\n"),
        icon,
        primary_label: confirm_label.to_owned(),
        secondary_label: Some(cancel_label.to_owned()),
        scrollable: false,
    };
    run_with_owner(owner, request)
}

/// Shows a fatal startup error through the same GPUI dialog style. Used by
/// `main` before the normal shell exists; errors are logged to stderr.
pub(crate) fn show_startup_error_dialog(title: &str, message: &str) {
    if let Err(error) = show_message_dialog(None, title, message, DialogIcon::Warning, false) {
        eprintln!("Dimple startup dialog failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_geometry_wraps_and_clamps_long_content() {
        let short = DialogRequest {
            title: "提示".to_owned(),
            message: "操作完成。".to_owned(),
            icon: DialogIcon::Info,
            primary_label: "确定".to_owned(),
            secondary_label: None,
            scrollable: false,
        };
        let short_geometry = dialog_geometry(&short);
        assert_eq!(short_geometry.body_lines, 1);
        assert!(short_geometry.outer_height < 300.0);
        assert!(short_geometry.body_width > 300.0);

        let long = DialogRequest {
            message: "很长的错误消息。".repeat(200),
            ..short
        };
        let long_geometry = dialog_geometry(&long);
        assert_eq!(long_geometry.body_lines, MAX_COMPACT_BODY_LINES);
        assert!(long_geometry.card_height > short_geometry.card_height);
    }

    #[test]
    fn scrollable_dialog_uses_wider_layout_and_capped_body() {
        let request = DialogRequest {
            title: "快捷键一览".to_owned(),
            message: (0..60)
                .map(|i| format!("动作 {i}    Ctrl+{i}"))
                .collect::<Vec<_>>()
                .join("\n"),
            icon: DialogIcon::Info,
            primary_label: "关闭".to_owned(),
            secondary_label: None,
            scrollable: true,
        };
        let geometry = dialog_geometry(&request);
        assert_eq!(geometry.outer_width, SCROLLABLE_DIALOG_WIDTH_DIP);
        assert_eq!(geometry.body_lines, MAX_SCROLLABLE_BODY_LINES);
        assert!(geometry.body_width > 400.0);
    }

    #[test]
    fn dialog_palette_follows_system_appearance() {
        let dark = DialogPalette::for_appearance(WindowAppearance::Dark);
        let light = DialogPalette::for_appearance(WindowAppearance::Light);
        assert_eq!(dark.bg, rgb(0x0C0D0F));
        assert_eq!(light.bg, rgb(0xF2F3F6));
        assert_eq!(dark.accent, light.accent);
        assert_ne!(dark.card_bg, light.card_bg);
    }
}
