//! Per-session single-instance mutex and fixed-command forwarding.

use std::time::{Duration, Instant};
use std::{fs, sync::OnceLock};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, RegisterWindowMessageW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW,
};
use windows::core::{PCWSTR, w};

use crate::error::{WinError, WinResultExt};
use crate::os::random_u64;
use crate::paths::dimple_data_dir;
use crate::util::wide_string;

const INSTANCE_NAME: &str = "Local\\Dimple.SingleInstance";
const MAIN_WINDOW_CLASS: &str = "DimpleNativeWindow";
const MAIN_WINDOW_TITLE: &str = "Dimple";
const COMMAND_TOKEN_FILE: &str = "instance.token";
static COMMAND_TOKEN: OnceLock<u64> = OnceLock::new();
static COMMAND_MESSAGE: OnceLock<u32> = OnceLock::new();
/// Returned by the primary window's procedure after it has queued a forwarded
/// command. The sender requires this acknowledgement instead of assuming that
/// an untargeted broadcast reached a live instance.
pub const INSTANCE_COMMAND_ACK: isize = 0x4449_4D50;

/// Publishes this primary instance's command token. The per-user token file is
/// an authentication handshake, not a privilege boundary: processes already
/// running as the same user can read it. It still prevents unrelated sessions,
/// stale windows and blind broadcasts from injecting fixed commands.
pub fn create_command_token() -> Result<u64, WinError> {
    let directory = dimple_data_dir()?;
    fs::create_dir_all(&directory)
        .map_err(|_| WinError::invalid("create instance token directory"))?;
    let token = random_u64()?;
    fs::write(directory.join(COMMAND_TOKEN_FILE), format!("{token}\n"))
        .map_err(|_| WinError::invalid("write instance command token"))?;
    let _ = COMMAND_TOKEN.set(token);
    Ok(token)
}

fn read_command_token() -> Option<u64> {
    let directory = dimple_data_dir().ok()?;
    fs::read_to_string(directory.join(COMMAND_TOKEN_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Checks whether a queued single-instance message carries the current token.
/// Before a token is published (for example in a constrained profile where
/// writing user data failed) forwarding falls back to the fixed-command ACK
/// path rather than disabling single-instance behavior entirely.
pub fn is_valid_command_token(value: isize) -> bool {
    COMMAND_TOKEN
        .get()
        .is_none_or(|token| *token as isize == value)
}

/// Fixed commands accepted by the first instance.
pub const COMMAND_SHOW: u32 = 1;
pub const COMMAND_CAPTURE: u32 = 2;
pub const COMMAND_SETTINGS: u32 = 3;
pub const COMMAND_PIN_CLIPBOARD: u32 = 4;
/// Graceful exit requested by the installer or uninstaller. It is deliberately
/// separate from closing the main window, which only hides Dimple to the tray.
pub const COMMAND_SHUTDOWN: u32 = 5;

/// Fixed command whitelist accepted by the primary instance.
pub fn is_valid_command(command: u32) -> bool {
    matches!(command, COMMAND_SHOW..=COMMAND_SHUTDOWN)
}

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
    if let Some(message) = COMMAND_MESSAGE.get() {
        return Ok(*message);
    }
    // SAFETY: The name is a static NUL-terminated UTF-16 string.
    let message = unsafe { RegisterWindowMessageW(w!("Dimple.SingleInstance.Command")) };
    if message == 0 {
        return Err(WinError::last_os_error("RegisterWindowMessageW"));
    }
    Ok(*COMMAND_MESSAGE.get_or_init(|| message))
}

/// Delivers a fixed command to the primary instance and waits for its
/// acknowledgement. `FindWindowW` may briefly fail while the primary is still
/// initializing after taking the mutex, so retry with a bounded deadline rather
/// than losing the launch's command forever.
pub fn deliver_command(message: u32, command: u32) -> Result<(), WinError> {
    let class_name = wide_string(MAIN_WINDOW_CLASS);
    let title = wide_string(MAIN_WINDOW_TITLE);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let command_token = read_command_token().unwrap_or(0) as isize;
        // SAFETY: Both buffers are live NUL-terminated UTF-16 strings. The
        // lookup only reads window metadata and does not dereference state.
        let found = unsafe { FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR(title.as_ptr())) };
        if let Ok(hwnd) = found {
            let mut answer = 0usize;
            // SAFETY: `hwnd` identifies a top-level window; SendMessageTimeout
            // is bounded and writes the result through a valid out-pointer.
            let sent = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    message,
                    WPARAM(command as usize),
                    LPARAM(command_token),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    2000,
                    Some(&mut answer),
                )
            };
            if sent.0 != 0 && answer == INSTANCE_COMMAND_ACK as usize {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            return Err(WinError::invalid(
                "primary Dimple window did not acknowledge the command",
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// True when `message` is the registered single-instance command id.
pub fn is_command_message(message: u32) -> bool {
    command_message().is_ok_and(|registered| registered == message)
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

    #[test]
    fn validates_fixed_command_range() {
        for command in [
            COMMAND_SHOW,
            COMMAND_CAPTURE,
            COMMAND_SETTINGS,
            COMMAND_PIN_CLIPBOARD,
            COMMAND_SHUTDOWN,
        ] {
            assert!(is_valid_command(command), "{command} should be accepted");
        }
        assert!(!is_valid_command(0));
        assert!(!is_valid_command(6));
        assert!(!is_valid_command(u32::MAX));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn concurrent_forwarded_commands_are_acked_and_processed_once() {
        use crate::window::{
            Window, WindowConfig, WindowEventKind, WindowKind, request_quit, run_message_loop,
        };
        use dimple_core::RectI;
        use std::sync::{Arc, Mutex, mpsc};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

        let message = command_message().expect("instance command message");
        let processed = Arc::new(Mutex::new(Vec::new()));
        let handler_processed = Arc::clone(&processed);
        let _window = Window::create(
            &WindowConfig {
                title: MAIN_WINDOW_TITLE,
                bounds: RectI::from_xywh(0, 0, 64, 64),
                kind: WindowKind::Canvas,
                visible: false,
            },
            move |event| {
                if let WindowEventKind::AppMessage {
                    message: incoming,
                    wparam,
                    ..
                } = event.kind
                    && incoming == message
                {
                    let mut commands = handler_processed.lock().expect("processed lock");
                    commands.push(wparam as u32);
                    if commands.len() >= 2 {
                        request_quit();
                    }
                }
            },
        )
        .expect("create hidden primary window stand-in");

        // Safety net so a lost message cannot hang the test process forever.
        let (cancel_tx, cancel_rx) = mpsc::channel::<()>();
        // SAFETY: GetCurrentThreadId has no preconditions and refers to this
        // test's UI thread while it is captured here.
        let thread_id = unsafe { GetCurrentThreadId() };
        let watchdog = std::thread::spawn(move || {
            if cancel_rx.recv_timeout(Duration::from_secs(5)).is_err() {
                // SAFETY: Posting WM_QUIT to the test's UI thread has no pointer
                // preconditions; the thread id was captured on that thread.
                unsafe {
                    let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
        });

        let (result_tx, result_rx) = mpsc::channel();
        let spawn = |command: u32| {
            let result_tx = result_tx.clone();
            std::thread::spawn(move || {
                let outcome = deliver_command(message, command);
                let _ = result_tx.send((command, outcome));
            });
        };
        spawn(COMMAND_SETTINGS);
        spawn(COMMAND_CAPTURE);
        drop(result_tx);

        run_message_loop().expect("run hidden test message loop");
        let _ = cancel_tx.send(());
        let _ = watchdog.join();

        let results: Vec<_> = result_rx.iter().collect();
        assert_eq!(results.len(), 2, "both forwarders should report a result");
        for (command, outcome) in &results {
            assert!(
                outcome.is_ok(),
                "command {command} should be acknowledged: {outcome:?}"
            );
        }
        let commands = processed.lock().expect("processed lock");
        assert_eq!(commands.len(), 2, "each command processed exactly once");
        assert!(commands.contains(&COMMAND_SETTINGS));
        assert!(commands.contains(&COMMAND_CAPTURE));
    }
}
