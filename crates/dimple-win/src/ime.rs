//! Input-method control for capture sessions (ADR-0021).
//!
//! A TSF-based IME (Microsoft Pinyin and most modern Chinese IMEs) consumes
//! letter keystrokes at the message pump before any window sees them, so
//! WASD-style key handling needs the IME keyboard actually closed — hiding
//! its UI alone is not enough. The session therefore closes the TSF keyboard
//! compartment (and, for older IMEs, switches the IMM32 conversion mode to
//! alphanumeric), saving the previous state to restore when the session ends.

use std::mem::ManuallyDrop;

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::UI::Input::Ime::{
    IME_CMODE_ALPHANUMERIC, IME_CONVERSION_MODE, IME_SENTENCE_MODE, ImmGetContext,
    ImmGetConversionStatus, ImmReleaseContext, ImmSetConversionStatus,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_ThreadMgr, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, ITfCompartment, ITfCompartmentMgr,
    ITfThreadMgr,
};
use windows::core::Interface;

use crate::window::WindowHandle;

/// Saved input-method state of the UI thread, restored when the session ends.
pub struct ImeState {
    window: WindowHandle,
    imm: Option<ImmModes>,
    tf: Option<(ITfCompartment, Option<i32>)>,
}

#[derive(Clone, Copy)]
struct ImmModes {
    conversion: IME_CONVERSION_MODE,
    sentence: IME_SENTENCE_MODE,
}

fn int_variant(value: i32) -> VARIANT {
    let mut variant = VARIANT::default();
    // Writing a well-formed VT_I4 variant; the union is zeroed first and only
    // written, never read back.
    variant.Anonymous.Anonymous = ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_I4,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 { lVal: value },
    });
    variant
}

fn variant_int(variant: &VARIANT) -> Option<i32> {
    // SAFETY: reading the union fields only after checking the vt tag.
    unsafe {
        if variant.Anonymous.Anonymous.vt == VT_I4 {
            Some(variant.Anonymous.Anonymous.Anonymous.lVal)
        } else {
            None
        }
    }
}

/// Closes the IME for the session and returns the previous state so it can be
/// restored later. Best effort per API: a system without TSF or without an
/// IME simply yields `None` fields and the session continues.
pub fn force_english(window: WindowHandle) -> Option<ImeState> {
    let tf = tf_force_closed();
    let imm = imm_force_english(window);
    if tf.is_none() && imm.is_none() {
        return None;
    }
    Some(ImeState { window, imm, tf })
}

/// Restores the input-method state saved by [`force_english`].
pub fn restore(window: WindowHandle, state: ImeState) {
    let ImeState { imm, tf, window: _ } = state;
    if let Some(modes) = imm {
        // SAFETY: same context ownership rules as `imm_force_english`.
        unsafe {
            let context = ImmGetContext(window.hwnd());
            if !context.is_invalid() {
                let _ = ImmSetConversionStatus(context, modes.conversion, modes.sentence);
                let _ = ImmReleaseContext(window.hwnd(), context);
            }
        }
    }
    if let Some((compartment, saved)) = tf {
        // SAFETY: `compartment` is a live COM interface; the variant is
        // well-formed. Clearing (VT_EMPTY) falls back to the system default.
        unsafe {
            let value = match saved {
                Some(value) => int_variant(value),
                None => VARIANT::default(),
            };
            let _ = compartment.SetValue(0, &value);
        }
    }
}

/// Closes the TSF keyboard-open compartment and saves its previous value.
fn tf_force_closed() -> Option<(ITfCompartment, Option<i32>)> {
    // SAFETY: COM is initialized on this (UI) thread; all interfaces are
    // released by their smart pointers.
    unsafe {
        let manager: ITfThreadMgr =
            CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER).ok()?;
        let compartments: ITfCompartmentMgr = manager.cast().ok()?;
        let compartment: ITfCompartment = compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
            .ok()?;
        let saved = compartment
            .GetValue()
            .ok()
            .and_then(|value| variant_int(&value));
        let closed = int_variant(0);
        compartment.SetValue(0, &closed).ok()?;
        Some((compartment, saved))
    }
}

/// Re-asserts the closed keyboard while the session runs.
///
/// A user can reopen the IME mid-session (for example Microsoft Pinyin
/// toggles EN/中文 with a bare Shift tap), which would start eating letter
/// keys again. The session calls this after every key event so such toggles
/// are immediately switched back off.
pub fn close_keyboard(state: &ImeState) {
    if let Some((compartment, _)) = state.tf.as_ref() {
        // SAFETY: `compartment` is a live COM interface; the variant is a
        // well-formed VT_I4.
        unsafe {
            let closed = int_variant(0);
            let _ = compartment.SetValue(0, &closed);
        }
    }
    if let Some(modes) = state.imm {
        // SAFETY: same context ownership rules as `imm_force_english`.
        unsafe {
            let context = ImmGetContext(state.window.hwnd());
            if !context.is_invalid() {
                let english = IME_CONVERSION_MODE(IME_CMODE_ALPHANUMERIC.0);
                let _ = ImmSetConversionStatus(context, english, modes.sentence);
                let _ = ImmReleaseContext(state.window.hwnd(), context);
            }
        }
    }
}

/// Switches the legacy IMM32 conversion mode to alphanumeric and saves the
/// previous modes.
fn imm_force_english(window: WindowHandle) -> Option<ImmModes> {
    // SAFETY: ImmGetContext returns a context owned by the system for this
    // window's thread; it is released before returning.
    unsafe {
        let context = ImmGetContext(window.hwnd());
        if context.is_invalid() {
            return None;
        }
        let mut conversion = IME_CONVERSION_MODE(0);
        let mut sentence = IME_SENTENCE_MODE(0);
        let read =
            ImmGetConversionStatus(context, Some(&mut conversion), Some(&mut sentence)).as_bool();
        let saved = if read {
            let english = IME_CONVERSION_MODE(IME_CMODE_ALPHANUMERIC.0);
            if ImmSetConversionStatus(context, english, sentence).as_bool() {
                Some(ImmModes {
                    conversion,
                    sentence,
                })
            } else {
                None
            }
        } else {
            None
        };
        let _ = ImmReleaseContext(window.hwnd(), context);
        saved
    }
}
