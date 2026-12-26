//! Native system message dialogs used for user-facing reminders.
//!
//! `MessageBoxW` is part of the Windows baseline and supplies the system
//! theme, DPI scaling, keyboard handling and accessibility for free. Callers
//! must invoke it on the UI thread without holding a mutable application
//! borrow, because the dialog runs a nested modal message loop.

use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON1, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK,
    MB_SETFOREGROUND, MB_YESNO, MessageBoxW,
};
use windows::core::PCWSTR;

use crate::util::wide_string;
use crate::window::WindowHandle;

/// Severity icon for a native message dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogIcon {
    Info,
    Warning,
    Question,
}

/// Shows a native OK-only message dialog owned by `owner` when available.
pub fn show_message(owner: Option<WindowHandle>, title: &str, text: &str, icon: DialogIcon) {
    let title = wide_string(title);
    let text = wide_string(text);
    let style = MB_OK
        | MB_SETFOREGROUND
        | match icon {
            DialogIcon::Info => MB_ICONINFORMATION,
            DialogIcon::Warning => MB_ICONWARNING,
            DialogIcon::Question => MB_ICONQUESTION,
        };
    let owner = owner
        .filter(|handle| handle.is_valid())
        .map(WindowHandle::hwnd);
    // SAFETY: The title and text buffers are NUL-terminated and live for the
    // whole call; `owner` is either a live HWND or `None`.
    unsafe {
        let _ = MessageBoxW(owner, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), style);
    }
}

/// Shows a native Yes/No confirmation dialog owned by `owner` when available.
/// `true` only when the user explicitly chooses Yes; closing the dialog counts
/// as No so a download is never installed implicitly.
pub fn show_confirm(
    owner: Option<WindowHandle>,
    title: &str,
    text: &str,
    icon: DialogIcon,
) -> bool {
    let title = wide_string(title);
    let text = wide_string(text);
    let style = MB_YESNO
        | MB_DEFBUTTON1
        | MB_SETFOREGROUND
        | match icon {
            DialogIcon::Info => MB_ICONINFORMATION,
            DialogIcon::Warning => MB_ICONWARNING,
            DialogIcon::Question => MB_ICONQUESTION,
        };
    let owner = owner
        .filter(|handle| handle.is_valid())
        .map(WindowHandle::hwnd);
    // SAFETY: The title and text buffers are NUL-terminated and live for the
    // whole call; `owner` is either a live HWND or `None`.
    let response =
        unsafe { MessageBoxW(owner, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), style) };
    response == IDYES
}
