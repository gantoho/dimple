//! System-tray icon, notification parsing, and its small context menu.

use std::mem::size_of;

use windows::Win32::Foundation::{HINSTANCE, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetForegroundWindow, HICON, HMENU,
    HWND_NOTOPMOST, HWND_TOPMOST, IDI_APPLICATION, IsWindow, LoadIconW, MF_SEPARATOR, MF_STRING,
    PostMessageW, RegisterWindowMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetForegroundWindow, SetWindowPos, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_CONTEXTMENU, WM_NULL,
};
use windows::core::{PCWSTR, w};

use crate::error::{WinError, WinResultExt};
use crate::window::WindowHandle;

/// The application-defined message the tray icon posts to its owner window.
pub const CALLBACK_MESSAGE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
/// The tray icon identifier used by this single-icon application.
pub const ICON_ID: u32 = 1;
/// `NIN_KEYSELECT`; shellapi.h defines it as `WM_USER + 1` and the Windows
/// metadata does not name this value.
const NIN_KEYSELECT_ID: u32 = 1025;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    /// Left click or keyboard selection: start capture.
    Activate,
    /// Right click: open the tray menu.
    ContextMenu,
}

/// Decodes a `NOTIFYICON_VERSION_4` callback into the behavior Dimple needs.
///
/// `lParam` low word is the notification event and the high word is the icon
/// identifier. The cursor coordinates in `wParam` are not needed here.
pub fn classify_notification(lparam: isize) -> Option<TrayEvent> {
    let raw = lparam as usize;
    let event = (raw & 0xFFFF) as u32;
    let icon_id = ((raw >> 16) & 0xFFFF) as u32;
    if icon_id != ICON_ID {
        return None;
    }
    if event == NIN_SELECT || event == NIN_KEYSELECT_ID {
        // Version 4 shells also deliver raw button messages (WM_LBUTTONDOWN,
        // WM_LBUTTONUP, ...) around the semantic selection event. Reacting to
        // those would run the action several times per click and start on
        // button-down before Explorer finishes the click.
        Some(TrayEvent::Activate)
    } else if event == WM_CONTEXTMENU {
        // Only WM_CONTEXTMENU opens the menu. With NOTIFYICON_VERSION_4 a
        // right click delivers WM_RBUTTONUP *and* WM_CONTEXTMENU; reacting to
        // both would open the menu twice.
        Some(TrayEvent::ContextMenu)
    } else {
        None
    }
}

/// Returns whether a callback is routine shell noise: raw mouse messages,
/// hover popups, and balloon lifecycle notifications.
pub fn is_routine_notification(lparam: isize) -> bool {
    let event = (lparam as usize & 0xFFFF) as u32;
    matches!(
        event,
        0x0200..=0x0205 | 0x0402..=0x0407
    )
}

/// Decodes the icon anchor from a `NOTIFYICON_VERSION_4` callback's `wParam`.
///
/// The low and high words are signed 16-bit screen coordinates of the icon.
/// Returns `None` when the shell supplied no usable anchor.
pub fn notification_anchor(wparam: usize) -> Option<(i32, i32)> {
    if wparam == 0 {
        return None;
    }
    let x = (wparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    Some((x, y))
}

/// Returns the registered `TaskbarCreated` message identifier.
pub fn taskbar_created_message() -> Result<u32, WinError> {
    // SAFETY: The pointer refers to a static NUL-terminated UTF-16 string.
    let message = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    if message == 0 {
        return Err(WinError::last_os_error(
            "RegisterWindowMessageW(TaskbarCreated)",
        ));
    }
    Ok(message)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayMenuChoice {
    ShowWindow,
    Capture,
    PinClipboard,
    History,
    Settings,
    Exit,
}

const MENU_SHOW: u32 = 101;
const MENU_CAPTURE: u32 = 102;
const MENU_EXIT: u32 = 103;
const MENU_SETTINGS: u32 = 104;
const MENU_PIN_CLIPBOARD: u32 = 105;
const MENU_HISTORY: u32 = 106;

/// Displays the tray context menu and returns the chosen action.
///
/// `owner` must be a visible top-level window of this thread; a hidden window
/// cannot reliably become foreground, which makes the menu open behind the
/// Windows 11 tray flyout or close as soon as it appears. Uses `TPM_RETURNCMD`
/// so the menu choice is returned directly instead of arriving later as a
/// WM_COMMAND.
pub fn show_menu(
    owner: WindowHandle,
    anchor: Option<(i32, i32)>,
    capture_hotkey: &str,
    pin_hotkey: Option<&str>,
    history_hotkey: Option<&str>,
) -> Result<Option<TrayMenuChoice>, WinError> {
    // SAFETY: The popup menu is created and destroyed by this function.
    let menu: HMENU = unsafe { CreatePopupMenu() }.context("CreatePopupMenu")?;
    let capture_label: Vec<u16> = format!("截图\t{capture_hotkey}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let pin_label: Vec<u16> = match pin_hotkey.filter(|text| !text.is_empty()) {
        Some(hotkey) => format!("将剪贴板内容贴图	{hotkey}"),
        None => "将剪贴板内容贴图".to_owned(),
    }
    .encode_utf16()
    .chain(std::iter::once(0))
    .collect();
    let history_label: Vec<u16> = match history_hotkey.filter(|text| !text.is_empty()) {
        Some(hotkey) => format!("复制历史	{hotkey}"),
        None => "复制历史".to_owned(),
    }
    .encode_utf16()
    .chain(std::iter::once(0))
    .collect();
    let result = (|| -> Result<Option<TrayMenuChoice>, WinError> {
        // SAFETY: Each label is a live NUL-terminated UTF-16 string and the
        // menu handle is valid for the duration of this closure.
        unsafe {
            AppendMenuW(
                menu,
                MF_STRING,
                MENU_CAPTURE as usize,
                PCWSTR(capture_label.as_ptr()),
            )
        }
        .context("AppendMenuW(capture)")?;
        // SAFETY: Same lifetime argument as above.
        unsafe { AppendMenuW(menu, MF_STRING, MENU_SHOW as usize, w!("显示主窗口")) }
            .context("AppendMenuW(show)")?;
        // SAFETY: Same lifetime argument as above.
        unsafe {
            AppendMenuW(
                menu,
                MF_STRING,
                MENU_PIN_CLIPBOARD as usize,
                PCWSTR(pin_label.as_ptr()),
            )
        }
        .context("AppendMenuW(pin clipboard)")?;
        // SAFETY: Same lifetime argument as above.
        unsafe {
            AppendMenuW(
                menu,
                MF_STRING,
                MENU_HISTORY as usize,
                PCWSTR(history_label.as_ptr()),
            )
        }
        .context("AppendMenuW(history)")?;
        // SAFETY: Same lifetime argument as above.
        unsafe { AppendMenuW(menu, MF_STRING, MENU_SETTINGS as usize, w!("设置…")) }
            .context("AppendMenuW(settings)")?;
        // SAFETY: The separator ignores the label argument.
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, w!("")) }.context("AppendMenuW(separator)")?;
        // SAFETY: Same lifetime argument as above.
        unsafe { AppendMenuW(menu, MF_STRING, MENU_EXIT as usize, w!("退出")) }
            .context("AppendMenuW(exit)")?;

        let point = match anchor {
            Some((x, y)) => POINT { x, y },
            None => {
                let mut point = POINT::default();
                // SAFETY: The cursor position is an out-parameter with no preconditions.
                unsafe {
                    let _ = GetCursorPos(&mut point);
                }
                point
            }
        };
        // SAFETY: GetForegroundWindow only reads the foreground window handle.
        let previous_foreground = unsafe { GetForegroundWindow() };
        // SAFETY: The owner is a valid top-level window. The owner is raised to
        // the topmost band before the popup opens so the menu appears above the
        // always-on-top Windows 11 tray overflow pane even when foreground
        // activation is denied.
        unsafe {
            let _ = SetWindowPos(
                owner.hwnd(),
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let _ = owner.activate();
        // SAFETY: The menu, owner window, and optional parameters are valid.
        let selected = unsafe {
            TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD.0 | TPM_NONOTIFY.0 | TPM_RIGHTBUTTON.0,
                point.x,
                point.y,
                owner.hwnd(),
                None,
            )
        };
        // SAFETY: WM_NULL after the modal menu is the documented workaround for
        // a stuck tray menu; PostMessage does not touch Rust memory.
        unsafe {
            let _ = PostMessageW(
                Some(owner.hwnd()),
                WM_NULL,
                Default::default(),
                Default::default(),
            );
            // Drop the temporary topmost band again.
            let _ = SetWindowPos(
                owner.hwnd(),
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        if selected.0 == 0 {
            // SAFETY: Only hand foreground back when our helper still owns it
            // and the previous window is still alive.
            unsafe {
                if !previous_foreground.is_invalid()
                    && previous_foreground != owner.hwnd()
                    && IsWindow(Some(previous_foreground)).as_bool()
                    && GetForegroundWindow() == owner.hwnd()
                {
                    let _ = SetForegroundWindow(previous_foreground);
                }
            }
        }
        let id = selected.0 as u32;
        Ok(match id {
            MENU_SHOW => Some(TrayMenuChoice::ShowWindow),
            MENU_CAPTURE => Some(TrayMenuChoice::Capture),
            MENU_PIN_CLIPBOARD => Some(TrayMenuChoice::PinClipboard),
            MENU_HISTORY => Some(TrayMenuChoice::History),
            MENU_SETTINGS => Some(TrayMenuChoice::Settings),
            MENU_EXIT => Some(TrayMenuChoice::Exit),
            _ => None,
        })
    })();

    // SAFETY: The menu is owned by this function and is no longer displayed.
    unsafe {
        let _ = DestroyMenu(menu);
    }
    result
}

/// A live shell tray icon attached to an owner window.
pub struct TrayIcon {
    window: WindowHandle,
    icon: HICON,
    tooltip: String,
    added: bool,
}

impl TrayIcon {
    /// Loads the executable's icon resource and adds a v4 tray icon.
    pub fn install(window: WindowHandle, tooltip: &str) -> Result<Self, WinError> {
        let icon = load_icon()?;
        let mut tray = Self {
            window,
            icon,
            tooltip: tooltip.to_owned(),
            added: false,
        };
        tray.add()?;
        Ok(tray)
    }

    /// Re-adds the icon after Explorer has restarted.
    pub fn reinstall(&mut self) -> Result<(), WinError> {
        if self.added {
            let _ = self.remove();
        }
        self.add()
    }

    /// Shows a balloon notification for startup or save errors.
    pub fn notify(&self, title: &str, message: &str) -> Result<(), WinError> {
        let mut data = self.data(NIF_INFO);
        data.dwInfoFlags = NIIF_WARNING;
        copy_wide(&mut data.szInfoTitle, title);
        copy_wide(&mut data.szInfo, message);
        // SAFETY: The icon belongs to this object and all notification strings
        // are live inside the data structure.
        let notified = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        if !notified.as_bool() {
            return Err(WinError::last_os_error("Shell_NotifyIconW(NIF_INFO)"));
        }
        Ok(())
    }

    /// Updates the tray tooltip without replacing the icon.
    pub fn set_tooltip(&mut self, tooltip: &str) -> Result<(), WinError> {
        let data = self.data(NIF_TIP);
        // SAFETY: The icon was added by this object and `data` is a live
        // NOTIFYICONDATAW with a valid owner window and icon ID.
        let updated = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        if !updated.as_bool() {
            return Err(WinError::last_os_error("Shell_NotifyIconW(NIM_MODIFY)"));
        }
        self.tooltip = tooltip.to_owned();
        Ok(())
    }

    fn add(&mut self) -> Result<(), WinError> {
        let data = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP);
        // SAFETY: `data` points to a live NUL-terminated tooltip and valid
        // handles. The owner window lives on the same UI thread.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        if !added.as_bool() {
            return Err(WinError::last_os_error("Shell_NotifyIconW(NIM_ADD)"));
        }
        self.added = true;

        let mut version = self.data(NIF_MESSAGE);
        version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: `version` is a live v4 NOTIFYICONDATAW for the icon that was
        // just added. Failure is returned without leaking the added icon.
        let set_version = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &version) };
        if !set_version.as_bool() {
            let _ = self.remove();
            return Err(WinError::last_os_error("Shell_NotifyIconW(NIM_SETVERSION)"));
        }
        Ok(())
    }

    fn remove(&mut self) -> Result<(), WinError> {
        if !self.added {
            return Ok(());
        }
        let data = self.data(windows::Win32::UI::Shell::NIF_MESSAGE);
        // SAFETY: The icon was added by this object and the owner window is
        // still alive for the duration of the call.
        let removed = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
        self.added = false;
        if !removed.as_bool() {
            return Err(WinError::last_os_error("Shell_NotifyIconW(NIM_DELETE)"));
        }
        Ok(())
    }

    fn data(&self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window.hwnd(),
            uID: ICON_ID,
            uFlags: flags,
            uCallbackMessage: CALLBACK_MESSAGE,
            hIcon: self.icon,
            ..NOTIFYICONDATAW::default()
        };
        copy_wide(&mut data.szTip, &self.tooltip);
        data
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

#[allow(clippy::manual_dangling_ptr)]
fn copy_wide<const N: usize>(destination: &mut [u16; N], text: &str) {
    for (slot, unit) in destination
        .iter_mut()
        .take(N.saturating_sub(1))
        .zip(text.encode_utf16())
    {
        *slot = unit;
    }
}

#[allow(clippy::manual_dangling_ptr)]
fn load_icon() -> Result<HICON, WinError> {
    // SAFETY: Null asks for this executable's module handle. LoadIconW does not
    // take ownership of the returned shared icon handle.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .context("GetModuleHandleW")?
        .into();
    // SAFETY: Resource id 1 is the application icon embedded by build.rs.
    if let Ok(icon) = unsafe { LoadIconW(Some(instance), PCWSTR(1usize as *const u16)) } {
        return Ok(icon);
    }
    // SAFETY: The stock application icon is always available and shared.
    unsafe { LoadIconW(None, IDI_APPLICATION) }.context("LoadIconW(IDI_APPLICATION)")
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::Shell::NIN_POPUPCLOSE;
    use windows::Win32::UI::WindowsAndMessaging::{WM_LBUTTONUP, WM_RBUTTONUP};

    use super::*;

    #[test]
    fn notify_data_matches_the_documented_layout_and_flags() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<NOTIFYICONDATAW>(), 976);
        assert_eq!((NIF_MESSAGE | NIF_ICON | NIF_TIP).0, 0x7);
        assert_eq!(CALLBACK_MESSAGE, 0x8001);
    }

    #[test]
    fn notification_classification_requires_the_icon_id() {
        let event = |event: u32, icon: u32| -> isize {
            ((event as usize) | ((icon as usize) << 16)) as isize
        };
        assert_eq!(
            classify_notification(event(NIN_SELECT, ICON_ID)),
            Some(TrayEvent::Activate)
        );
        assert_eq!(
            classify_notification(event(WM_CONTEXTMENU, ICON_ID)),
            Some(TrayEvent::ContextMenu)
        );
        assert_eq!(
            classify_notification(event(NIN_KEYSELECT_ID, ICON_ID)),
            Some(TrayEvent::Activate)
        );
        // NIN_POPUPCLOSE (1031) fires when the pointer leaves the icon and is
        // not an activation.
        assert_eq!(classify_notification(event(NIN_POPUPCLOSE, ICON_ID)), None);
        assert_eq!(classify_notification(event(NIN_SELECT, ICON_ID + 1)), None);
        // Version 4 delivers raw button messages next to the semantic events;
        // they must be ignored so one click does not activate several times.
        assert_eq!(classify_notification(event(WM_LBUTTONUP, ICON_ID)), None);
        assert_eq!(classify_notification(event(WM_RBUTTONUP, ICON_ID)), None);
    }

    #[test]
    fn routine_notifications_are_filtered_from_diagnostics() {
        let event = |event: u32| -> isize { (event as usize | (ICON_ID as usize) << 16) as isize };
        assert!(is_routine_notification(event(WM_LBUTTONUP)));
        assert!(is_routine_notification(event(NIN_POPUPCLOSE)));
        assert!(!is_routine_notification(event(NIN_SELECT)));
        assert!(!is_routine_notification(event(WM_CONTEXTMENU)));
    }

    #[test]
    fn notification_anchor_decodes_signed_screen_coordinates() {
        assert_eq!(notification_anchor(0x0394_0645), Some((1605, 916)));
        let negative = ((0xFFF6u16 as usize) << 16) | 50;
        assert_eq!(notification_anchor(negative), Some((50, -10)));
        assert_eq!(notification_anchor(0), None);
    }
}
