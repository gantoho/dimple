//! Current-user startup registration through the standard `Run` key.

use std::path::Path;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegSetValueExW,
};
use windows::core::PCWSTR;

use crate::error::{WinError, WinResultExt};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Dimple";

/// Builds the command stored in the Run entry.
pub fn command_for(exe: &Path) -> String {
    format!("\"{}\" --autostart", exe.display())
}

/// Adds, updates, or removes Dimple's entry under the current user's `Run`
/// key. The executable path is quoted and receives the internal `--autostart`
/// flag so the first instance starts in the background.
pub fn set_enabled(enabled: bool, exe: &Path) -> Result<(), WinError> {
    let key = RegistryKey::open_run_key()?;
    if enabled {
        let command = command_for(exe);
        let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes_len = wide.len() * std::mem::size_of::<u16>();
        // SAFETY: `wide` is NUL-terminated UTF-16 and the byte slice borrows it
        // for the duration of RegSetValueExW.
        let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), bytes_len) };
        let value_name = wide_static(VALUE_NAME);
        // SAFETY: The key is open for writing and both strings are live.
        let result = unsafe {
            RegSetValueExW(
                key.0,
                PCWSTR(value_name.as_ptr()),
                None,
                REG_SZ,
                Some(bytes),
            )
        };
        result.ok().context("RegSetValueExW(Dimple Run entry)")?;
    } else {
        let value_name = wide_static(VALUE_NAME);
        // SAFETY: The key is open for writing and the value name is live.
        let result = unsafe { RegDeleteValueW(key.0, PCWSTR(value_name.as_ptr())) };
        if result != ERROR_FILE_NOT_FOUND {
            result.ok().context("RegDeleteValueW(Dimple Run entry)")?;
        }
    }
    Ok(())
}

struct RegistryKey(HKEY);

impl RegistryKey {
    fn open_run_key() -> Result<Self, WinError> {
        let subkey = wide_static(RUN_SUBKEY);
        let mut key = HKEY::default();
        // SAFETY: The subkey name is live, the output handle is valid, and the
        // key is opened under HKCU with write permission.
        let result = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        };
        result.ok().context("RegCreateKeyExW(Dimple Run key)")?;
        Ok(Self(key))
    }
}

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: The handle was opened by RegCreateKeyExW in this module.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn wide_static(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_quotes_the_executable_and_adds_the_internal_flag() {
        let path = Path::new(r"C:\Program Files\Dimple\dimple.exe");
        assert_eq!(
            command_for(path),
            "\"C:\\Program Files\\Dimple\\dimple.exe\" --autostart"
        );
    }
}
