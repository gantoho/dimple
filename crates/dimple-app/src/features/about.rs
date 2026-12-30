//! GPUI-rendered About modal dialog (ADR-0082).
//!
//! The dialog is a native GPUI `WindowKind::Dialog` window with the system
//! caption/close button and a GPUI-rendered client area. GPUI owns the dialog
//! window, rendering, focus and key dispatch; the existing Win32 UI thread
//! keeps ownership of the main tray window and its state.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Bounds, Context, FocusHandle, FontWeight, Image, ImageFormat, QuitMode, Render, RenderImage,
    Rgba, SharedString, TitlebarOptions, Window, WindowAppearance, WindowBounds, WindowKind,
    WindowOptions, actions, div, img, prelude::*, px, rgb, size,
};
use gpui_platform_windows::WindowsPlatform;

use crate::app::{App as DimpleApp, Effect, Phase};

actions!(dimple_about, [CloseAboutDialog]);

/// Self-drawn client area size (the GPUI bounds below describe the outer
/// window, so the native caption/frame is added explicitly).
const ABOUT_CLIENT_WIDTH_DIP: f32 = 360.0;
const ABOUT_CLIENT_HEIGHT_DIP: f32 = 304.0;
const ABOUT_FRAME_WIDTH_DIP: f32 = 16.0;
const ABOUT_FRAME_HEIGHT_DIP: f32 = 39.0;
const ABOUT_WINDOW_WIDTH_DIP: f32 = ABOUT_CLIENT_WIDTH_DIP + ABOUT_FRAME_WIDTH_DIP;
const ABOUT_WINDOW_HEIGHT_DIP: f32 = ABOUT_CLIENT_HEIGHT_DIP + ABOUT_FRAME_HEIGHT_DIP;
const ABOUT_LOGO_PNG: &[u8] = include_bytes!("../../../../assets/dimple_logo.png");

#[derive(Clone, Copy)]
struct AboutPalette {
    bg: Rgba,
    card_bg: Rgba,
    text_primary: Rgba,
    text_secondary: Rgba,
    accent: Rgba,
    accent_hover: Rgba,
    accent_pressed: Rgba,
    accent_text: Rgba,
    white: Rgba,
}

impl AboutPalette {
    fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                bg: rgb(0x0C0D0F),
                card_bg: rgb(0x1C1D21),
                text_primary: rgb(0xF6F7F9),
                text_secondary: rgb(0xA0A6B0),
                accent: rgb(0x2F7CF6),
                accent_hover: rgb(0x438BFA),
                accent_pressed: rgb(0x2568D8),
                accent_text: rgb(0x86B9FF),
                white: rgb(0xFFFFFF),
            },
            _ => Self {
                bg: rgb(0xF2F3F6),
                card_bg: rgb(0xFFFFFF),
                text_primary: rgb(0x14161A),
                text_secondary: rgb(0x6A727E),
                accent: rgb(0x2F7CF6),
                accent_hover: rgb(0x438BFA),
                accent_pressed: rgb(0x2568D8),
                accent_text: rgb(0x1D5FD6),
                white: rgb(0xFFFFFF),
            },
        }
    }
}

struct AboutDialogView {
    focus_handle: FocusHandle,
    version_label: SharedString,
    logo: Option<Arc<RenderImage>>,
}

impl Render for AboutDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = AboutPalette::for_appearance(window.appearance());
        div()
            .id("about-dialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &CloseAboutDialog, window, _| {
                window.remove_window();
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
                    .w(px(328.0))
                    .h(px(272.0))
                    .pt(px(18.0))
                    .pb(px(16.0))
                    .bg(palette.card_bg)
                    .rounded(px(20.0))
                    .child(match self.logo.clone() {
                        Some(logo) => img(logo).size(px(64.0)).into_any_element(),
                        None => div()
                            .size(px(64.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(14.0))
                            .bg(palette.accent)
                            .text_size(px(28.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.white)
                            .child("D")
                            .into_any_element(),
                    })
                    .child(
                        div()
                            .mt(px(8.0))
                            .text_size(px(24.0))
                            .line_height(px(34.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Dimple"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .line_height(px(20.0))
                            .text_color(palette.text_secondary)
                            .child("Windows 截图、标注与贴图工具"),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .line_height(px(20.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.accent_text)
                            .child(self.version_label.clone()),
                    )
                    .child(
                        div()
                            .mt(px(8.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .text_size(px(11.5))
                            .line_height(px(17.0))
                            .text_color(palette.text_secondary)
                            .child("轻量、快速的 Windows 截图、标注与贴图工具。")
                            .child("常驻系统托盘，随时响应。"),
                    )
                    .child(
                        div()
                            .id("about-close-button")
                            .role(gpui::Role::Button)
                            .aria_label("关闭")
                            .mt(px(12.0))
                            .h(px(34.0))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(17.0))
                            .bg(palette.accent)
                            .hover(move |style| style.bg(palette.accent_hover))
                            .active(move |style| style.bg(palette.accent_pressed))
                            .cursor_pointer()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.white)
                            .child("关闭")
                            .on_click(|_, window, _| window.remove_window()),
                    ),
            )
    }
}

fn about_window_options(bounds: Bounds<gpui::Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("关于 Dimple".into()),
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

fn about_key_bindings() -> [gpui::KeyBinding; 3] {
    [
        gpui::KeyBinding::new("escape", CloseAboutDialog, None),
        gpui::KeyBinding::new("enter", CloseAboutDialog, None),
        gpui::KeyBinding::new("space", CloseAboutDialog, None),
    ]
}

/// Runs the GPUI About dialog in a nested modal event loop on the UI thread.
///
/// GPUI's Windows `Dialog` window kind attaches to the active window (the
/// Dimple tray popup), disables it while open, and re-enables/refocuses it
/// when the dialog is destroyed. Messages for the disabled main window remain
/// queued in Dimple's event queue until the GPUI loop returns.
fn run_gpui_about_dialog() -> Result<(), String> {
    let platform = WindowsPlatform::new(false)
        .map_err(|error| format!("failed to initialize GPUI Windows platform: {error:#}"))?;
    let application = gpui::Application::with_platform(Rc::new(platform))
        .with_quit_mode(QuitMode::LastWindowClosed);
    application.run(|cx| {
        cx.bind_keys(about_key_bindings());
        let bounds = Bounds::centered(
            None,
            size(px(ABOUT_WINDOW_WIDTH_DIP), px(ABOUT_WINDOW_HEIGHT_DIP)),
            cx,
        );
        let version_label: SharedString = format!("版本 {}", env!("CARGO_PKG_VERSION")).into();
        let logo = Image::from_bytes(ImageFormat::Png, ABOUT_LOGO_PNG.to_vec())
            .to_image_data(cx.svg_renderer())
            .ok();
        cx.open_window(about_window_options(bounds), move |window, cx| {
            let logo = logo.clone();
            let view = cx.new(|cx| {
                let focus_handle = cx.focus_handle();
                focus_handle.focus(window, cx);
                AboutDialogView {
                    focus_handle,
                    version_label,
                    logo,
                }
            });
            window.activate_window();
            view
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    Ok(())
}

impl DimpleApp {
    pub(in crate::app) fn open_about_dialog(&mut self) {
        if self.exiting || self.phase != Phase::Idle {
            return;
        }
        self.cancel_recording_if_active();
        self.effects.push(Effect::ShowAboutDialog);
    }
}

/// Executes the queued About effect after the App borrow has been released.
/// GPUI runs its own modal loop on the UI thread; no App borrow is held here.
pub(in crate::app) fn run_about_effect(app: &Rc<std::cell::RefCell<DimpleApp>>) {
    let main = {
        let state = app.borrow();
        if state.exiting || state.phase != Phase::Idle {
            None
        } else {
            state.shell.main_handle.filter(|handle| handle.is_valid())
        }
    };
    let Some(main) = main else {
        return;
    };
    // The main tray popup must be the active window so GPUI's native Dialog
    // window attaches to and disables it instead of an unrelated window.
    let _ = main.activate();
    let _ = main.focus();
    let outcome = run_gpui_about_dialog();
    let error = {
        let mut state = app.borrow_mut();
        main.set_enabled(true);
        if state.shell.main_visible {
            let _ = main.activate();
            let _ = main.focus();
            state.shell.main_activated = main.is_foreground();
        }
        state.invalidate_main();
        outcome.err()
    };
    if let Some(error) = error {
        log::warn!("failed to open GPUI About dialog: {error}");
        let effects = {
            let mut state = app.borrow_mut();
            state.queue_alert("Dimple 关于", &format!("无法打开关于对话框：{error}"));
            state.take_effects()
        };
        for effect in effects {
            crate::app::features::shell::run_effect(app, effect);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{WindowBounds, point};

    #[test]
    fn about_logo_is_an_embedded_png() {
        assert!(ABOUT_LOGO_PNG.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    }

    #[test]
    fn about_window_options_use_native_gpui_dialog_and_fixed_size() {
        let bounds = Bounds::new(point(px(40.0), px(50.0)), size(px(376.0), px(343.0)));
        let options = about_window_options(bounds);
        assert_eq!(options.kind, WindowKind::Dialog);
        assert!(!options.is_resizable);
        assert!(!options.is_minimizable);
        assert!(options.focus);
        assert!(options.show);
        let titlebar = options.titlebar.expect("native titlebar");
        assert_eq!(titlebar.title.as_deref(), Some("关于 Dimple"));
        assert!(!titlebar.appears_transparent);
        let WindowBounds::Windowed(actual) = options.window_bounds.expect("window bounds") else {
            panic!("expected windowed bounds");
        };
        assert_eq!(actual, bounds);
    }

    #[test]
    fn about_palette_follows_system_appearance() {
        let dark = AboutPalette::for_appearance(WindowAppearance::Dark);
        let light = AboutPalette::for_appearance(WindowAppearance::Light);
        assert_eq!(dark.bg, rgb(0x0C0D0F));
        assert_eq!(dark.card_bg, rgb(0x1C1D21));
        assert_eq!(light.bg, rgb(0xF2F3F6));
        assert_eq!(light.card_bg, rgb(0xFFFFFF));
        assert_ne!(dark.text_primary, light.text_primary);
    }
}
