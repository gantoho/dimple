//! Native context menu for the copy-history overlay (ADR-0049).

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetForegroundWindow, HMENU, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, PostMessageW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_NULL,
};
use windows::core::w;

use crate::error::{WinError, WinResultExt};
use crate::theme;
use crate::window::WindowHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryMenuChoice {
    Edit,
    Copy,
    SaveAs,
    Pin,
    TogglePin,
    Delete,
}

#[derive(Clone, Copy, Debug)]
pub struct HistoryMenuOptions {
    pub is_image: bool,
    pub allow_edit: bool,
    pub allow_copy: bool,
    pub allow_save_as: bool,
    pub allow_pin: bool,
    pub allow_delete: bool,
    pub pinned: bool,
    pub allow_toggle_pin: bool,
}

const MENU_EDIT: u32 = 304;
const MENU_COPY: u32 = 301;
const MENU_SAVE_AS: u32 = 306;
const MENU_PIN: u32 = 302;
const MENU_DELETE: u32 = 303;
const MENU_TOGGLE_PIN: u32 = 305;

/// Shows the copy-history context menu at the cursor and returns the chosen
/// action. Unavailable items stay visible but grayed out.
pub fn show_history_menu(
    owner: WindowHandle,
    options: HistoryMenuOptions,
) -> Result<Option<HistoryMenuChoice>, WinError> {
    let HistoryMenuOptions {
        is_image,
        allow_edit,
        allow_copy,
        allow_save_as,
        allow_pin,
        allow_delete,
        pinned,
        allow_toggle_pin,
    } = options;
    theme::prepare_menu_theme(owner);
    // SAFETY: CreatePopupMenu takes no arguments and returns an owned menu handle.
    let menu: HMENU = unsafe { CreatePopupMenu() }.context("CreatePopupMenu")?;
    let result = (|| -> Result<Option<HistoryMenuChoice>, WinError> {
        let edit_flags = if allow_edit {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        let edit_label = if is_image {
            w!("编辑图片")
        } else {
            w!("编辑文字")
        };
        // SAFETY: The label is a static UTF-16 literal and `menu` is valid.
        unsafe { AppendMenuW(menu, edit_flags, MENU_EDIT as usize, edit_label) }
            .context("AppendMenuW(history edit)")?;
        let copy_label = if is_image {
            w!("复制图片")
        } else {
            w!("复制文字")
        };
        let copy_flags = if allow_copy {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        // SAFETY: The labels are static UTF-16 literals and `menu` is valid.
        unsafe { AppendMenuW(menu, copy_flags, MENU_COPY as usize, copy_label) }
            .context("AppendMenuW(history copy)")?;
        let save_as_flags = if allow_save_as {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        // SAFETY: Same contract as above.
        unsafe {
            AppendMenuW(
                menu,
                save_as_flags,
                MENU_SAVE_AS as usize,
                w!("另存为图片…"),
            )
        }
        .context("AppendMenuW(history save as)")?;
        let pin_flags = if allow_pin {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        // SAFETY: Same contract as above.
        unsafe { AppendMenuW(menu, pin_flags, MENU_PIN as usize, w!("贴图")) }
            .context("AppendMenuW(history pin)")?;
        let toggle_pin_flags = if allow_toggle_pin {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        let toggle_pin_label = if pinned {
            w!("取消固定")
        } else {
            w!("固定到历史")
        };
        // SAFETY: The label is a static UTF-16 literal and `menu` is valid.
        unsafe {
            AppendMenuW(
                menu,
                toggle_pin_flags,
                MENU_TOGGLE_PIN as usize,
                toggle_pin_label,
            )
        }
        .context("AppendMenuW(history toggle pinned)")?;
        // SAFETY: Separator ignores the label.
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, w!("")) }
            .context("AppendMenuW(history separator)")?;
        let delete_flags = if allow_delete {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        // SAFETY: Same contract as above.
        unsafe { AppendMenuW(menu, delete_flags, MENU_DELETE as usize, w!("删除")) }
            .context("AppendMenuW(history delete)")?;

        let mut point = POINT::default();
        // SAFETY: The out-pointer is valid; failure falls back to (0, 0).
        unsafe {
            let _ = GetCursorPos(&mut point);
        }
        // SAFETY: Reading the foreground window has no preconditions.
        let previous_foreground = unsafe { GetForegroundWindow() };
        let _ = owner.activate();
        // SAFETY: The menu, owner, and point are valid for the duration of the call.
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
        // SAFETY: WM_NULL after the modal menu is the documented workaround.
        unsafe {
            let _ = PostMessageW(
                Some(owner.hwnd()),
                WM_NULL,
                Default::default(),
                Default::default(),
            );
        }
        if selected.0 == 0 {
            // SAFETY: Restore the previous foreground window only if it is alive.
            unsafe {
                if !previous_foreground.is_invalid()
                    && previous_foreground != owner.hwnd()
                    && windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(previous_foreground))
                        .as_bool()
                    && GetForegroundWindow() == owner.hwnd()
                {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(
                        previous_foreground,
                    );
                }
            }
        }
        Ok(match selected.0 as u32 {
            MENU_EDIT => Some(HistoryMenuChoice::Edit),
            MENU_COPY => Some(HistoryMenuChoice::Copy),
            MENU_SAVE_AS => Some(HistoryMenuChoice::SaveAs),
            MENU_PIN => Some(HistoryMenuChoice::Pin),
            MENU_TOGGLE_PIN => Some(HistoryMenuChoice::TogglePin),
            MENU_DELETE => Some(HistoryMenuChoice::Delete),
            _ => None,
        })
    })();
    // SAFETY: The menu is no longer displayed and owned by this call.
    unsafe {
        let _ = DestroyMenu(menu);
    }
    result
}
