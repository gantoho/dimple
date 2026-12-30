//! User data directories resolved through Windows Known Folders.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Pictures, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::GUID;

use crate::error::{WinError, WinResultExt};

fn known_folder(folder: &GUID, context: &'static str) -> Result<PathBuf, WinError> {
    // SAFETY: The Known Folder ID is a static GUID. The returned PWSTR is
    // allocated by the shell and freed below with CoTaskMemFree.
    let raw = unsafe { SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None) }.context(context)?;
    if raw.0.is_null() {
        return Err(WinError::invalid(context));
    }

    // SAFETY: SHGetKnownFolderPath returns a NUL-terminated UTF-16 string. The
    // memory stays valid until CoTaskMemFree is called below.
    let wide = unsafe { raw.as_wide() };
    let path = PathBuf::from(OsString::from_wide(wide));

    // SAFETY: The pointer came from SHGetKnownFolderPath and is freed exactly
    // once here.
    unsafe {
        CoTaskMemFree(Some(raw.0.cast()));
    }

    Ok(path)
}

/// `%LOCALAPPDATA%` for the current user, resolved through Known Folders.
pub fn local_app_data_dir() -> Result<PathBuf, WinError> {
    known_folder(&FOLDERID_LocalAppData, "SHGetKnownFolderPath(LocalAppData)")
}

/// The current user's Pictures folder, resolved through Known Folders.
pub fn pictures_dir() -> Result<PathBuf, WinError> {
    known_folder(&FOLDERID_Pictures, "SHGetKnownFolderPath(Pictures)")
}

/// The per-user Dimple data directory (`%LOCALAPPDATA%\Dimple`).
pub fn dimple_data_dir() -> Result<PathBuf, WinError> {
    Ok(local_app_data_dir()?.join("Dimple"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_a_user_data_directory() {
        let path = local_app_data_dir().expect("known folder");
        assert!(path.is_absolute());
        let data = dimple_data_dir().expect("dimple data dir");
        assert!(data.ends_with("Dimple"));
    }
}
