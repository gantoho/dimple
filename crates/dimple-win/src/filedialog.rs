//! Native file dialogs. These calls run a Win32 modal message loop and must be
//! invoked on the UI thread with no application-state borrow held.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IBindCtx,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FILEOPENDIALOGOPTIONS, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_NOREADONLYRETURN,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FileSaveDialog, IFileSaveDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, PCWSTR, w};

use crate::error::{WinError, WinResultExt};
use crate::window::WindowHandle;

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
    // SAFETY: COM is initialized on the UI thread before dialogs are shown.
    let dialog: IFileSaveDialog =
        unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }
            .context("CoCreateInstance(FileSaveDialog)")?;

    let title = w!("保存截图");
    let filter = [COMDLG_FILTERSPEC {
        pszName: w!("PNG 图片 (*.png)"),
        pszSpec: w!("*.png"),
    }];
    let file_name = wide_with_nul(initial_file_name);
    let options = FILEOPENDIALOGOPTIONS(
        FOS_FORCEFILESYSTEM.0
            | FOS_PATHMUSTEXIST.0
            | FOS_OVERWRITEPROMPT.0
            | FOS_NOCHANGEDIR.0
            | FOS_NOREADONLYRETURN.0,
    );
    // SAFETY: All pointers refer to buffers live for the duration of each call.
    unsafe {
        dialog
            .SetTitle(title)
            .context("IFileSaveDialog::SetTitle")?;
        dialog
            .SetFileTypes(&filter)
            .context("IFileSaveDialog::SetFileTypes")?;
        dialog
            .SetFileTypeIndex(1)
            .context("IFileSaveDialog::SetFileTypeIndex")?;
        dialog
            .SetDefaultExtension(w!("png"))
            .context("IFileSaveDialog::SetDefaultExtension")?;
        dialog
            .SetFileName(PCWSTR(file_name.as_ptr()))
            .context("IFileSaveDialog::SetFileName")?;
        dialog
            .SetOptions(options)
            .context("IFileSaveDialog::SetOptions")?;
        if let Some(directory) = initial_directory {
            let directory: Vec<u16> = directory
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(folder) = SHCreateItemFromParsingName::<PCWSTR, Option<&IBindCtx>, IShellItem>(
                PCWSTR(directory.as_ptr()),
                None,
            ) {
                dialog
                    .SetFolder(&folder)
                    .context("IFileSaveDialog::SetFolder")?;
            }
        }
    }

    // SAFETY: The owner is a UI-thread window and Show blocks in the dialog's
    // modal message loop without holding any App borrow.
    match unsafe { dialog.Show(Some(owner.hwnd())) } {
        Ok(()) => {}
        Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(None),
        Err(error) => return Err(WinError::api("IFileSaveDialog::Show", error)),
    }

    // SAFETY: The dialog completed successfully, so a result item exists.
    let item = unsafe { dialog.GetResult() }.context("IFileSaveDialog::GetResult")?;
    // SAFETY: The returned PWSTR is allocated by COM and freed below.
    let raw_name =
        unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.context("IShellItem::GetDisplayName")?;
    if raw_name.0.is_null() {
        return Err(WinError::invalid("IShellItem::GetDisplayName result"));
    }
    // SAFETY: `GetDisplayName` returns a NUL-terminated UTF-16 string owned
    // by the caller until CoTaskMemFree is called below.
    let wide = unsafe { raw_name.as_wide() };
    let path = PathBuf::from(OsString::from_wide(wide));
    // SAFETY: The pointer came from IShellItem::GetDisplayName and is freed
    // exactly once here.
    unsafe {
        CoTaskMemFree(Some(raw_name.0.cast()));
    }
    if path.as_os_str().is_empty() {
        return Err(WinError::invalid("IFileSaveDialog result"));
    }
    Ok(Some(path))
}
