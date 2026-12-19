//! In-place text editing support for the capture overlay (spec 3.5).
//!
//! Text is edited directly on the frozen frame and rendered with the same
//! DirectWrite path as the final primitive, so there is no separate input
//! window: the editing text *is* the text. This module owns the two pieces of
//! platform glue that in-place editing needs:
//!
//! * the IME attach switch — Dimple's windows swallow `WM_IME_SETCONTEXT`
//!   (ADR-0021) so letter keys never turn into input, except while text is
//!   being edited, where the input method is deliberately allowed;
//! * composition extraction — on `WM_IME_COMPOSITION` the window procedure
//!   reads the committed result and the preview string here.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::Ime::{
    GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, HIMC, IME_COMPOSITION_STRING,
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
};

thread_local! {
    /// Whether an input method may attach to Dimple's windows right now.
    static IME_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Allows (or forbids) IME attachment while in-place text editing is active.
pub fn set_ime_allowed(allowed: bool) {
    IME_ALLOWED.with(|flag| flag.set(allowed));
}

/// Called from the window procedure's `WM_IME_SETCONTEXT` handling.
pub(crate) fn ime_allowed() -> bool {
    IME_ALLOWED.with(|flag| flag.get())
}

/// The input-method state read from one `WM_IME_COMPOSITION` message.
#[derive(Default)]
pub struct Composition {
    /// Text committed by the input method on this message.
    pub result: String,
    /// The in-progress composition preview, if any.
    pub preview: String,
    /// Caret position inside the preview, in UTF-16 code units.
    pub cursor: usize,
}

/// Reads the committed text and composition preview for `hwnd`.
pub(crate) fn read_composition(hwnd: HWND) -> Composition {
    // SAFETY: The context is owned by the system for this thread and is
    // released before returning; buffers are only read through their sizes.
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.is_invalid() {
            return Composition::default();
        }
        let result = read_string(context, GCS_RESULTSTR);
        let preview = read_string(context, GCS_COMPSTR);
        let cursor = ImmGetCompositionStringW(context, GCS_CURSORPOS, None, 0).max(0) as usize;
        let _ = ImmReleaseContext(hwnd, context);
        Composition {
            result,
            preview,
            cursor,
        }
    }
}

/// Reads one NUL-less composition string by UTF-16 code units.
fn read_string(context: HIMC, index: IME_COMPOSITION_STRING) -> String {
    // SAFETY: The first call asks for the byte size; the second fills exactly
    // that many bytes into a buffer that outlives the call.
    unsafe {
        let bytes = ImmGetCompositionStringW(context, index, None, 0);
        if bytes <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u8; bytes as usize];
        let written = ImmGetCompositionStringW(
            context,
            index,
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            bytes as u32,
        );
        if written <= 0 {
            return String::new();
        }
        let units: Vec<u16> = buffer[..written as usize]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    }
}
