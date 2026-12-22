//! Snapshot of visible top-level window regions for screenshot detection.
//!
//! The snapshot must be taken before Dimple creates its screenshot overlays:
//! after that, hit-testing against the live desktop would hit Dimple's own
//! windows. Entries are ordered top-to-bottom in the real Z order. Coordinates
//! are physical screen pixels.
//!
//! Each visible window is classified:
//! - [`WindowRegionKind::Candidate`] windows are normal selectable regions.
//! - [`WindowRegionKind::Blocker`] windows are opaque shell surfaces (desktop,
//!   taskbar); they block anything below them at the pointer.
//! - [`WindowRegionKind::Ignored`] windows are helper surfaces (tooltips/IME,
//!   layered non-activating overlays); they are skipped so the window below can
//!   be selected.

use std::mem::size_of;

use dimple_core::RectI;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDNEXT, GWL_EXSTYLE, GetClassNameW, GetTopWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, IsIconic, IsWindowVisible, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

use crate::error::WinError;

/// Opaque shell surfaces that visually cover whatever is below them.
const BLOCKING_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

/// Transient or synthetic surfaces that should never block a normal window.
const IGNORED_CLASSES: &[&str] = &[
    "tooltips_class32",
    "SysShadow",
    "MSCTFIME UI",
    "IME",
    "Default IME",
];

/// How a snapshot entry participates in pointer hit-testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRegionKind {
    Candidate,
    Blocker,
    Ignored,
}

/// One visible top-level window rectangle in physical screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRegion {
    pub bounds: RectI,
    pub kind: WindowRegionKind,
    /// Native top-level window handle, used to key UI Automation refinements.
    pub window: isize,
}

/// Captures visible top-level windows in real Z order, topmost first.
///
/// Call this before showing screenshot overlays. Windows that cannot be
/// queried are skipped rather than failing the whole snapshot. Blocker and
/// ignored entries are retained so the app can reproduce the visible stacking
/// order without querying the live desktop later.
pub fn top_level_window_regions() -> Result<Vec<WindowRegion>, WinError> {
    let mut regions = Vec::new();

    // SAFETY: GetTopWindow with a null parent returns the top of the
    // top-level Z order. The handle is only used for read-only queries.
    let mut current = match unsafe { GetTopWindow(None) } {
        Ok(hwnd) => hwnd,
        Err(_) => return Ok(regions),
    };

    while !current.0.is_null() {
        if let Some(region) = window_region(current) {
            regions.push(region);
        }
        // SAFETY: `current` came from the Z-order chain. GW_HWNDNEXT walks to
        // the next window; the final entry yields an error and ends the loop.
        match unsafe { GetWindow(current, GW_HWNDNEXT) } {
            Ok(next) => current = next,
            Err(_) => break,
        }
    }

    Ok(regions)
}

fn window_region(hwnd: HWND) -> Option<WindowRegion> {
    // SAFETY: hwnd is a live window drawn from the Z-order chain.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return None;
    }
    if is_cloaked(hwnd) {
        return None;
    }

    let bounds = window_bounds(hwnd)?;
    Some(WindowRegion {
        bounds,
        kind: window_kind(hwnd),
        window: hwnd.0 as isize,
    })
}

fn window_kind(hwnd: HWND) -> WindowRegionKind {
    if let Some(class) = window_class(hwnd) {
        if let Some(kind) = class_kind(&class) {
            return kind;
        }
    }

    // SAFETY: hwnd is a live top-level window and this query is read-only.
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if ex_style_is_ignored(ex_style) {
        WindowRegionKind::Ignored
    } else {
        WindowRegionKind::Candidate
    }
}

fn class_kind(class: &str) -> Option<WindowRegionKind> {
    if BLOCKING_CLASSES
        .iter()
        .any(|blocked| class.eq_ignore_ascii_case(blocked))
    {
        Some(WindowRegionKind::Blocker)
    } else if IGNORED_CLASSES
        .iter()
        .any(|ignored| class.eq_ignore_ascii_case(ignored))
    {
        Some(WindowRegionKind::Ignored)
    } else {
        None
    }
}

fn ex_style_is_ignored(ex_style: u32) -> bool {
    let layered = ex_style & WS_EX_LAYERED.0 != 0;
    let non_interactive = ex_style & (WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) != 0;
    layered && non_interactive
}

pub(crate) fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `cloaked` is a valid u32 out-buffer for the length passed below.
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    // Older or unusual window managers may not implement this query. Treat a
    // failed query as "not cloaked" so window selection still works.
    result.is_ok() && cloaked != 0
}

fn window_class(hwnd: HWND) -> Option<String> {
    let mut buffer = [0u16; 256];
    // SAFETY: `buffer` is a valid writable slice for the call; Windows writes
    // at most buffer.len() UTF-16 units, excluding the terminator.
    let length = unsafe { GetClassNameW(hwnd, &mut buffer) };
    let length = usize::try_from(length).ok()?;
    if length == 0 {
        return None;
    }
    let length = length.min(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..length]))
}

pub(crate) fn window_bounds(hwnd: HWND) -> Option<RectI> {
    let mut extended = RECT::default();
    // SAFETY: `extended` is a valid RECT out-buffer for the length passed below.
    let extended_result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut extended as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if extended_result.is_ok() {
        let bounds = RectI::new(extended.left, extended.top, extended.right, extended.bottom);
        if !bounds.is_empty() {
            return Some(bounds);
        }
    }

    let mut fallback = RECT::default();
    // SAFETY: `fallback` is a valid RECT out-buffer for GetWindowRect.
    unsafe { GetWindowRect(hwnd, &mut fallback) }.ok()?;
    let bounds = RectI::new(fallback.left, fallback.top, fallback.right, fallback.bottom);
    (!bounds.is_empty()).then_some(bounds)
}

#[cfg(test)]
mod tests {
    use dimple_core::PointI;

    use super::*;

    #[test]
    fn classifies_shell_blockers_and_helper_windows() {
        assert_eq!(class_kind("Progman"), Some(WindowRegionKind::Blocker));
        assert_eq!(class_kind("workerw"), Some(WindowRegionKind::Blocker));
        assert_eq!(class_kind("Shell_TrayWnd"), Some(WindowRegionKind::Blocker));
        assert_eq!(
            class_kind("tooltips_class32"),
            Some(WindowRegionKind::Ignored)
        );
        assert_eq!(class_kind("MSCTFIME UI"), Some(WindowRegionKind::Ignored));
        assert_eq!(class_kind("Notepad"), None);
        assert_eq!(class_kind("Chrome_WidgetWin_1"), None);
    }

    #[test]
    fn ignores_layered_non_interactive_overlays() {
        // WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE: a full-screen
        // hardware HUD must not shadow the app windows below it.
        assert!(ex_style_is_ignored(0x0808_0080));
        // WS_EX_LAYERED alone is also used by ordinary translucent windows.
        assert!(!ex_style_is_ignored(0x0008_0000));
        // WS_EX_NOACTIVATE alone is not enough either.
        assert!(!ex_style_is_ignored(0x0800_0000));
        assert!(!ex_style_is_ignored(0x0020_0100));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn includes_a_visible_top_level_window() {
        use std::thread;
        use std::time::Duration;

        use crate::window::{Window, WindowConfig, WindowKind};

        let window = Window::create(
            &WindowConfig {
                title: "Dimple window-region test",
                bounds: RectI::from_xywh(160, 160, 240, 160),
                kind: WindowKind::Standard,
                visible: true,
            },
            |_| {},
        )
        .expect("create a visible test window");
        window.handle().show();
        thread::sleep(Duration::from_millis(100));

        let regions = top_level_window_regions().expect("snapshot windows");
        let center = PointI::new(160 + 120, 160 + 80);
        assert!(
            regions
                .iter()
                .any(|region| region.kind == WindowRegionKind::Candidate
                    && region.bounds.contains_point(center)),
            "expected the visible test window at {center:?} in {regions:?}"
        );
    }
}
