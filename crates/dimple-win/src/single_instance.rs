//! Per-session single-instance mutex and fixed-command forwarding.

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, PostMessageW, RegisterWindowMessageW,
};
use windows::core::{PCWSTR, w};

use crate::error::{WinError, WinResultExt};

const INSTANCE_NAME: &str = "Local\\Dimple.SingleInstance";

/// Fixed commands accepted by the first instance.
pub const COMMAND_SHOW: u32 = 1;
pub const COMMAND_CAPTURE: u32 = 2;
pub const COMMAND_SETTINGS: u32 = 3;
pub const COMMAND_PIN_CLIPBOARD: u32 = 4;

/// A live per-session single-instance mutex.
pub struct SingleInstance {
    handle: HANDLE,
    primary: bool,
}

impl SingleInstance {
    /// Acquires the application's per-session mutex.
    ///
    /// The mutex is not owned; keeping the handle open is enough to make later
    /// `CreateMutexW` calls report `ERROR_ALREADY_EXISTS`.
    pub fn acquire() -> Result<Self, WinError> {
        Self::acquire_named(INSTANCE_NAME)
    }

    /// True when this process created the mutex rather than opening an
    /// existing one.
    pub fn is_primary(&self) -> bool {
        self.primary
    }

    fn acquire_named(name: &str) -> Result<Self, WinError> {
        let name = wide_string(name);
        // SAFETY: The name is a live NUL-terminated UTF-16 string. The mutex
        // has no security descriptor and is not initially owned.
        let handle =
            unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.context("CreateMutexW")?;
        // SAFETY: GetLastError reflects the successful CreateMutexW call.
        let primary = unsafe { GetLastError() } != ERROR_ALREADY_EXISTS;
        Ok(Self { handle, primary })
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: The handle was returned by CreateMutexW and is owned by this
        // guard. Closing it releases the single-instance reference.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Returns the registered window message used for fixed command forwarding.
pub fn command_message() -> Result<u32, WinError> {
    // SAFETY: The name is a static NUL-terminated UTF-16 string.
    let message = unsafe { RegisterWindowMessageW(w!("Dimple.SingleInstance.Command")) };
    if message == 0 {
        return Err(WinError::last_os_error("RegisterWindowMessageW"));
    }
    Ok(message)
}

/// Broadcasts a fixed command to all top-level windows in the current desktop.
///
/// Only the first instance's main window interprets this message; all other
/// windows ignore it.
pub fn broadcast_command(message: u32, command: u32) -> Result<(), WinError> {
    // SAFETY: HWND_BROADCAST does not reference a specific window, and the
    // message/command values come from this module's fixed set.
    unsafe {
        PostMessageW(
            Some(HWND_BROADCAST),
            message,
            WPARAM(command as usize),
            LPARAM(0),
        )
    }
    .context("PostMessageW(single-instance command)")
}

fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_is_not_primary() {
        let name = format!("Local\\Dimple.Test.{}", std::process::id());
        let first = SingleInstance::acquire_named(&name).expect("first mutex");
        let second = SingleInstance::acquire_named(&name).expect("second mutex");
        assert!(first.is_primary());
        assert!(!second.is_primary());
    }
}
