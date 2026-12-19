//! Native file dialogs. These calls run a Win32 modal message loop and must be
//! invoked on the UI thread with no application-state borrow held.

use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetSaveFileNameW, OFN_EXPLORER, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_NOREADONLYRETURN, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPEN_FILENAME_FLAGS,
    OPENFILENAMEW,
};
use windows::core::{Error, PCWSTR, PWSTR};

use crate::error::WinError;
use crate::window::WindowHandle;

const FILE_BUFFER_LEN: usize = 32_768;

fn wide_with_nul(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Shows the system "Save As" dialog configured for a PNG file.
///
/// Returns `Ok(None)` when the user cancels. `initial_directory` is optional;
/// the dialog falls back to its normal last-used directory when it is absent.
/// The caller is responsible for validating the returned extension.
pub fn save_png_dialog(
    owner: WindowHandle,
    initial_directory: Option<&Path>,
    initial_file_name: &str,
) -> Result<Option<PathBuf>, WinError> {
    let mut file_buffer = vec![0u16; FILE_BUFFER_LEN];
    let file_name: Vec<u16> = initial_file_name.encode_utf16().collect();
    if file_name.len() + 1 > file_buffer.len() {
        return Err(WinError::invalid("GetSaveFileNameW initial file name"));
    }
    file_buffer[..file_name.len()].copy_from_slice(&file_name);

    let directory: Option<Vec<u16>> = initial_directory.map(|path| {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    });
    let directory_ptr = directory
        .as_ref()
        .map_or(PCWSTR(std::ptr::null()), |value| PCWSTR(value.as_ptr()));

    // Double-NUL-terminated list of filter label/pattern pairs.
    let filter: Vec<u16> = "PNG 图片 (*.png)\0*.png\0\0".encode_utf16().collect();
    let title = wide_with_nul("保存截图");
    let default_extension = wide_with_nul("png");

    let flags = OFN_EXPLORER.0
        | OFN_PATHMUSTEXIST.0
        | OFN_OVERWRITEPROMPT.0
        | OFN_NOCHANGEDIR.0
        | OFN_HIDEREADONLY.0
        | OFN_NOREADONLYRETURN.0;

    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.hwnd(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buffer.as_mut_ptr()),
        nMaxFile: FILE_BUFFER_LEN as u32,
        lpstrInitialDir: directory_ptr,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OPEN_FILENAME_FLAGS(flags),
        lpstrDefExt: PCWSTR(default_extension.as_ptr()),
        ..OPENFILENAMEW::default()
    };

    // SAFETY: All pointers in `dialog` refer to live, NUL-terminated buffers
    // for the duration of the call. The owner is a UI-thread window.
    let saved = unsafe { GetSaveFileNameW(&mut dialog) };
    if !saved.as_bool() {
        // CommDlgExtendedError returns 0 for an ordinary cancel.
        // SAFETY: This query has no preconditions and only reads the calling
        // thread's last common-dialog error.
        let error = unsafe { CommDlgExtendedError() };
        if error.0 == 0 {
            return Ok(None);
        }
        return Err(WinError::api(
            "GetSaveFileNameW",
            Error::new(E_FAIL, format!("common dialog error 0x{:08X}", error.0)),
        ));
    }

    let length = file_buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(file_buffer.len());
    if length == 0 {
        return Err(WinError::invalid("GetSaveFileNameW result"));
    }
    let path = PathBuf::from(OsString::from_wide(&file_buffer[..length]));
    Ok(Some(path))
}
