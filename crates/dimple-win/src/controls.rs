//! Native child controls used by settings and the IME validation spike.

use std::ffi::c_void;

use dimple_core::RectI;
use windows::Win32::Foundation::{HINSTANCE, HWND, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::{SS_LEFT, SS_NOPREFIX};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CreateWindowExW, DestroyWindow,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_WANTRETURN, GetWindowTextLengthW,
    GetWindowTextW, HMENU, IsWindow, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::PCWSTR;

use crate::error::{WinError, WinResultExt};
use crate::window::WindowHandle;

/// A native child control owned by a top-level window.
pub struct NativeControl {
    hwnd: HWND,
}

impl NativeControl {
    /// Creates a multiline native EDIT control.
    pub fn create_edit(
        parent: WindowHandle,
        bounds: RectI,
        control_id: u16,
    ) -> Result<Self, WinError> {
        validate_bounds(bounds)?;
        let instance = module_instance()?;
        let class = wide_string("EDIT");
        let empty = wide_string("");
        let style = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_VSCROLL.0
                | WS_TABSTOP.0
                | WS_BORDER.0
                | ES_MULTILINE as u32
                | ES_AUTOVSCROLL as u32
                | ES_WANTRETURN as u32
                | ES_NOHIDESEL as u32,
        );

        // SAFETY: All pointers refer to live, NUL-terminated UTF-16 buffers and
        // the parent window handle belongs to the UI thread. The returned
        // child window is owned by this guard.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(empty.as_ptr()),
                style,
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                Some(parent.hwnd()),
                Some(HMENU(control_id as usize as *mut c_void)),
                Some(instance),
                None,
            )
        }
        .context("CreateWindowExW(EDIT)")?;

        Ok(Self { hwnd })
    }

    /// Creates a native push button.
    pub fn create_button(
        parent: WindowHandle,
        label: &str,
        bounds: RectI,
        control_id: u16,
    ) -> Result<Self, WinError> {
        validate_bounds(bounds)?;
        let instance = module_instance()?;
        let class = wide_string("BUTTON");
        let label = wide_string(label);
        let style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32);

        // SAFETY: The class and label are live UTF-16 buffers and the parent
        // handle is a live top-level window on this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(label.as_ptr()),
                style,
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                Some(parent.hwnd()),
                Some(HMENU(control_id as usize as *mut c_void)),
                Some(instance),
                None,
            )
        }
        .context("CreateWindowExW(BUTTON)")?;

        Ok(Self { hwnd })
    }

    /// Creates a static text label. Newlines are preserved.
    pub fn create_label(
        parent: WindowHandle,
        text: &str,
        bounds: RectI,
        control_id: u16,
    ) -> Result<Self, WinError> {
        validate_bounds(bounds)?;
        let instance = module_instance()?;
        let class = wide_string("STATIC");
        let text = wide_string(text);
        let style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | SS_LEFT.0 | SS_NOPREFIX.0);

        // SAFETY: The class and label are live UTF-16 buffers and the parent
        // handle is a live top-level window on this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(text.as_ptr()),
                style,
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                Some(parent.hwnd()),
                Some(HMENU(control_id as usize as *mut c_void)),
                Some(instance),
                None,
            )
        }
        .context("CreateWindowExW(STATIC)")?;

        Ok(Self { hwnd })
    }

    /// Creates an auto-checkbox with a clickable label.
    pub fn create_checkbox(
        parent: WindowHandle,
        label: &str,
        bounds: RectI,
        control_id: u16,
    ) -> Result<Self, WinError> {
        validate_bounds(bounds)?;
        let instance = module_instance()?;
        let class = wide_string("BUTTON");
        let label = wide_string(label);
        let style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32);

        // SAFETY: The class and label are live UTF-16 buffers, the parent
        // handle is a live top-level window on this thread, and the returned
        // button is owned by this guard.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(label.as_ptr()),
                style,
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                Some(parent.hwnd()),
                Some(HMENU(control_id as usize as *mut c_void)),
                Some(instance),
                None,
            )
        }
        .context("CreateWindowExW(CHECKBOX)")?;

        Ok(Self { hwnd })
    }

    /// Returns the checked state of a button/checkbox.
    pub fn is_checked(&self) -> bool {
        // SAFETY: The control belongs to this UI thread and BM_GETCHECK takes
        // no pointer parameters.
        let result = unsafe { SendMessageW(self.hwnd, BM_GETCHECK, None, None) };
        result.0 == BST_CHECKED.0 as isize
    }

    /// Sets the checked state of a button/checkbox.
    pub fn set_checked(&self, checked: bool) -> Result<(), WinError> {
        let state = if checked {
            BST_CHECKED.0
        } else {
            BST_UNCHECKED.0
        };
        // SAFETY: The control belongs to this UI thread and BM_SETCHECK takes
        // the state in wParam with no pointer parameters.
        unsafe {
            let _ = SendMessageW(self.hwnd, BM_SETCHECK, Some(WPARAM(state as usize)), None);
        }
        Ok(())
    }

    /// Reads the complete control text as Unicode.
    pub fn text(&self) -> Result<String, WinError> {
        // SAFETY: The handle is a live native control owned by this value.
        let length = unsafe { GetWindowTextLengthW(self.hwnd) };
        if length <= 0 {
            return Ok(String::new());
        }
        let mut buffer = vec![0u16; length as usize + 1];
        // SAFETY: The buffer has room for the length plus a terminating NUL.
        let copied = unsafe { GetWindowTextW(self.hwnd, &mut buffer) };
        if copied < 0 {
            return Err(WinError::last_os_error("GetWindowTextW"));
        }
        Ok(String::from_utf16_lossy(&buffer[..copied as usize]))
    }

    /// Replaces the control text. Useful for local smoke tests.
    pub fn set_text(&self, text: &str) -> Result<(), WinError> {
        let text = wide_string(text);
        // SAFETY: The handle is live and the string is NUL-terminated.
        unsafe { SetWindowTextW(self.hwnd, PCWSTR(text.as_ptr())) }.context("SetWindowTextW")?;
        Ok(())
    }

    /// Gives keyboard focus to the control.
    pub fn focus(&self) -> Result<(), WinError> {
        // SAFETY: The control is a live window on the UI thread.
        unsafe { SetFocus(Some(self.hwnd)) }.context("SetFocus")?;
        Ok(())
    }
}

impl Drop for NativeControl {
    fn drop(&mut self) {
        // SAFETY: Destroying a child control is safe; if the parent was already
        // destroyed the window is no longer valid and we skip the call.
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn validate_bounds(bounds: RectI) -> Result<(), WinError> {
    if bounds.width() <= 0 || bounds.height() <= 0 {
        return Err(WinError::invalid("child control bounds"));
    }
    Ok(())
}

fn module_instance() -> Result<HINSTANCE, WinError> {
    // SAFETY: Null selects the executable's module handle.
    let module = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW")?;
    Ok(module.into())
}

fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{Window, WindowConfig, WindowKind};

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn native_controls_round_trip_unicode_text() {
        let config = WindowConfig {
            title: "Dimple M0 control check",
            bounds: RectI::from_xywh(80, 80, 360, 260),
            kind: WindowKind::Standard,
            visible: false,
        };
        let window = Window::create(&config, |_| {}).expect("create test parent");
        let edit = NativeControl::create_edit(window.handle(), RectI::from_xywh(8, 8, 320, 150), 1)
            .expect("create edit");
        let button = NativeControl::create_button(
            window.handle(),
            "提交",
            RectI::from_xywh(8, 170, 120, 32),
            2,
        )
        .expect("create button");
        let checkbox = NativeControl::create_checkbox(
            window.handle(),
            "开机自启",
            RectI::from_xywh(150, 170, 180, 32),
            3,
        )
        .expect("create checkbox");

        let text = "中文输入测试 😀";
        edit.set_text(text).expect("set Unicode text");
        assert_eq!(edit.text().expect("read Unicode text"), text);
        assert_eq!(button.text().expect("read button label"), "提交");
        assert!(!checkbox.is_checked());
        checkbox.set_checked(true).expect("check checkbox");
        assert!(checkbox.is_checked());
    }
}
