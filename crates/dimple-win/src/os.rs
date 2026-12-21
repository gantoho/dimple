//! Process-level Windows initialization helpers.

use std::marker::PhantomData;
use std::time::Duration;

use dimple_core::PointI;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXDRAG, SM_CYDRAG, SetCursorPos,
};

use crate::error::{WinError, WinResultExt};

/// Generates an unpredictable process-local token with the system-preferred
/// cryptographic RNG. Used to authenticate task wake-ups posted through the
/// window message queue; a fixed app-defined message id alone is forgeable by
/// any other process at the same integrity level.
pub fn random_u64() -> Result<u64, WinError> {
    let mut bytes = [0u8; 8];
    // SAFETY: `bytes` is a valid writable buffer for its full length; using the
    // system-preferred RNG needs no algorithm handle and has no initialization.
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.0 < 0 {
        return Err(WinError::invalid("BCryptGenRandom"));
    }
    Ok(u64::from_ne_bytes(bytes))
}

/// Keeps the current thread in a single-threaded COM apartment.
///
/// The guard is intentionally `!Send`: COM apartment membership is per-thread.
#[must_use = "dropping this guard uninitializes COM"]
pub struct ComApartment {
    _thread_affine: PhantomData<*mut ()>,
}

impl ComApartment {
    /// Initializes an STA for the calling thread.
    ///
    /// The UI thread must call this before creating Direct2D/DirectWrite
    /// objects or showing system dialogs. A thread that has already entered a
    /// different COM apartment is rejected rather than silently changed.
    pub fn initialize() -> Result<Self, WinError> {
        // SAFETY: `None` requests a fresh COM apartment for this thread.
        let result =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        result.ok().context("CoInitializeEx")?;
        Ok(Self {
            _thread_affine: PhantomData,
        })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: this guard owns one successful CoInitializeEx call for this
        // thread, and it is the only path that calls CoUninitialize.
        unsafe {
            CoUninitialize();
        }
    }
}

/// Best-effort PerMonitorV2 declaration for processes without a manifest.
///
/// The shipped executable embeds a DPI-aware manifest. Examples and tests that
/// are launched without it call this before creating windows. A failure simply
/// means the awareness was already set (or the OS rejected a duplicate call),
/// so callers continue and let the environment decide.
pub fn try_enable_per_monitor_v2() -> bool {
    // SAFETY: This must be called before any window is created; it does not
    // access Rust memory and only changes the calling process's DPI context.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

/// Returns the cursor position in virtual-screen physical pixels.
pub fn cursor_position() -> Result<PointI, WinError> {
    let mut point = POINT::default();
    // SAFETY: `point` is a valid out-pointer for GetCursorPos.
    unsafe { GetCursorPos(&mut point) }.context("GetCursorPos")?;
    Ok(PointI::new(point.x, point.y))
}

/// Movement in physical pixels required before a click becomes a drag.
///
/// Values come from the user's `SM_CXDRAG`/`SM_CYDRAG` settings. A minimum of
/// one pixel is enforced so a zero system setting cannot turn every click into
/// a drag.
pub fn mouse_drag_threshold() -> PointI {
    // SAFETY: GetSystemMetrics has no pointer arguments and reads a fixed
    // system setting for the current session.
    let x = unsafe { GetSystemMetrics(SM_CXDRAG) };
    // SAFETY: Same as the x query above.
    let y = unsafe { GetSystemMetrics(SM_CYDRAG) };
    PointI::new(x.max(1), y.max(1))
}

/// Waits until desktop composition has committed pending visual changes (such
/// as a just-hidden window) to the screen, so a subsequent screen capture does
/// not still see them.
///
/// `DwmFlush` synchronizes with the DWM compositor one composition cycle at a
/// time, so the flush is repeated across a few cycles with short pauses; the
/// total wait is bounded at roughly 100 ms and must run on a worker thread,
/// never on the UI thread. When DWM composition is disabled the API fails
/// quickly and `ShowWindow` already applied synchronously, so this is harmless.
pub fn settle_desktop_composition() {
    for _ in 0..4 {
        // SAFETY: DwmFlush takes no pointers and is valid on any thread.
        unsafe { DwmFlush() }.ok();
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Moves the cursor to an absolute screen position in physical pixels.
///
/// The input system synthesizes the corresponding mouse move afterwards, so
/// in-progress mouse gestures naturally follow the new position — this is how
/// keyboard pixel-nudging "moves the mouse" during a capture session.
pub fn set_cursor_position(point: PointI) -> Result<(), WinError> {
    // SAFETY: SetCursorPos takes plain coordinates and has no pointer
    // arguments; failure is reported instead of silently ignored.
    unsafe { SetCursorPos(point.x, point.y) }.context("SetCursorPos")
}

/// Formats a local timestamp suitable for a default screenshot file name.
pub fn local_file_timestamp() -> String {
    // SAFETY: GetLocalTime has no pointer arguments and returns a value.
    let time = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    )
}

/// Formats the current local time for local log lines.
pub fn local_timestamp() -> String {
    // SAFETY: GetLocalTime has no pointer arguments and returns a value.
    let time = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}
