//! Global hotkey registration, parsing and formatting.

use std::fmt;

use thiserror::Error;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey, VK_D,
};

use crate::error::{WinError, WinResultExt};
use crate::window::{KeyModifiers, WindowHandle};

/// Default capture hotkey used when configuration is missing or invalid.
pub const DEFAULT_CAPTURE_HOTKEY: &str = "Alt+D";

/// Default clipboard-pin hotkey; the binding itself remains optional.
pub const DEFAULT_PIN_HOTKEY: &str = "Alt+P";

/// Default copy-history panel hotkey; the binding itself remains optional.
pub const DEFAULT_HISTORY_HOTKEY: &str = "Alt+H";

/// Default main-window show/hide hotkey; the binding itself remains optional.
pub const DEFAULT_TOGGLE_MAIN_HOTKEY: &str = "Alt+W";

/// Default close-all-pins hotkey; the binding itself remains optional.
pub const DEFAULT_CLOSE_PINS_HOTKEY: &str = "Alt+X";

const MOD_ALT_CODE: u32 = MOD_ALT.0;
const MOD_CONTROL_CODE: u32 = MOD_CONTROL.0;
const MOD_SHIFT_CODE: u32 = MOD_SHIFT.0;
const MOD_WIN_CODE: u32 = MOD_WIN.0;

/// A validated global hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotkeyBinding {
    modifiers: u32,
    virtual_key: u32,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self {
            modifiers: MOD_ALT_CODE,
            virtual_key: VK_D.0 as u32,
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HotkeyError {
    #[error("快捷键不能为空")]
    Empty,
    #[error("快捷键 {0:?} 无效")]
    InvalidToken(String),
    #[error("快捷键包含多个非修饰键")]
    MultipleKeys,
    #[error("快捷键不能只包含修饰键")]
    ModifiersOnly,
    #[error("快捷键重复使用了同一个修饰键")]
    DuplicateModifier,
    #[error("不支持的按键：{0}")]
    UnsupportedKey(String),
    #[error("除 F1–F24 和 PrintScreen 外，快捷键至少需要一个修饰键")]
    NeedsModifier,
}

impl HotkeyBinding {
    /// Parses a stable key chord such as `F1`, `PrintScreen` or
    /// `Ctrl+Shift+A`.
    pub fn parse(text: &str) -> Result<Self, HotkeyError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(HotkeyError::Empty);
        }

        let mut modifiers = 0u32;
        let mut key = None;
        for token in text.split('+').map(str::trim) {
            if token.is_empty() {
                return Err(HotkeyError::InvalidToken(token.to_owned()));
            }
            if let Some(flag) = modifier_flag(token) {
                if modifiers & flag != 0 {
                    return Err(HotkeyError::DuplicateModifier);
                }
                modifiers |= flag;
                continue;
            }
            if key
                .replace(
                    key_code(token).ok_or_else(|| HotkeyError::UnsupportedKey(token.to_owned()))?,
                )
                .is_some()
            {
                return Err(HotkeyError::MultipleKeys);
            }
        }

        let Some(virtual_key) = key else {
            return Err(if modifiers == 0 {
                HotkeyError::Empty
            } else {
                HotkeyError::ModifiersOnly
            });
        };
        Self::validate(modifiers, virtual_key, key_name(virtual_key).unwrap_or("?"))
    }

    /// Builds a binding from a recorded key press.
    pub fn from_pressed(virtual_key: u32, modifiers: KeyModifiers) -> Result<Self, HotkeyError> {
        if is_modifier_key(virtual_key) {
            return Err(HotkeyError::ModifiersOnly);
        }
        let name = key_name(virtual_key)
            .ok_or_else(|| HotkeyError::UnsupportedKey(format!("0x{virtual_key:02X}")))?;
        let flags = modifiers_from_pressed(modifiers);
        Self::validate(flags, virtual_key, name)
    }

    pub fn modifiers(self) -> u32 {
        self.modifiers
    }

    pub fn virtual_key(self) -> u32 {
        self.virtual_key
    }

    pub fn register(self, window: WindowHandle, id: i32) -> Result<(), WinError> {
        register(window, id, self.virtual_key, self.modifiers)
    }

    fn validate(modifiers: u32, virtual_key: u32, name: &str) -> Result<Self, HotkeyError> {
        if key_name(virtual_key).is_none() {
            return Err(HotkeyError::UnsupportedKey(name.to_owned()));
        }
        if modifiers == 0 && !standalone_allowed(virtual_key) {
            return Err(HotkeyError::NeedsModifier);
        }
        Ok(Self {
            modifiers,
            virtual_key,
        })
    }
}

impl fmt::Display for HotkeyBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.modifiers & MOD_CONTROL_CODE != 0 {
            parts.push("Ctrl");
        }
        if self.modifiers & MOD_ALT_CODE != 0 {
            parts.push("Alt");
        }
        if self.modifiers & MOD_SHIFT_CODE != 0 {
            parts.push("Shift");
        }
        if self.modifiers & MOD_WIN_CODE != 0 {
            parts.push("Win");
        }
        parts.push(key_name(self.virtual_key).unwrap_or("?"));
        formatter.write_str(&parts.join("+"))
    }
}

/// Returns true when the virtual key is itself a modifier.
pub fn is_modifier_key(virtual_key: u32) -> bool {
    matches!(virtual_key, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// Registers a system-wide hotkey on `window`.
///
/// `modifiers` uses the Win32 `MOD_*` flags; `MOD_NOREPEAT` is always added so
/// holding the key does not start repeated capture sessions. Conflicts are
/// returned as an error instead of replacing another registration.
pub fn register(
    window: WindowHandle,
    id: i32,
    virtual_key: u32,
    modifiers: u32,
) -> Result<(), WinError> {
    // SAFETY: The window belongs to this UI thread and the virtual-key and
    // modifier values are supplied by the caller. The registration is
    // unregistered explicitly during shutdown.
    unsafe {
        RegisterHotKey(
            Some(window.hwnd()),
            id,
            HOT_KEY_MODIFIERS(modifiers | MOD_NOREPEAT.0),
            virtual_key,
        )
    }
    .context("RegisterHotKey")
}

/// Releases a hotkey previously registered on `window`.
pub fn unregister(window: WindowHandle, id: i32) -> Result<(), WinError> {
    // SAFETY: The handle is used only as an opaque registration owner.
    unsafe { UnregisterHotKey(Some(window.hwnd()), id) }.context("UnregisterHotKey")
}

fn modifier_flag(token: &str) -> Option<u32> {
    match token.to_ascii_uppercase().as_str() {
        "CTRL" | "CONTROL" => Some(MOD_CONTROL_CODE),
        "ALT" => Some(MOD_ALT_CODE),
        "SHIFT" => Some(MOD_SHIFT_CODE),
        "WIN" | "WINDOWS" => Some(MOD_WIN_CODE),
        _ => None,
    }
}

fn modifiers_from_pressed(modifiers: KeyModifiers) -> u32 {
    let mut flags = 0;
    if modifiers.control {
        flags |= MOD_CONTROL_CODE;
    }
    if modifiers.alt {
        flags |= MOD_ALT_CODE;
    }
    if modifiers.shift {
        flags |= MOD_SHIFT_CODE;
    }
    if modifiers.win {
        flags |= MOD_WIN_CODE;
    }
    flags
}

fn standalone_allowed(virtual_key: u32) -> bool {
    (0x70..=0x87).contains(&virtual_key) || virtual_key == 0x2C
}

fn key_code(token: &str) -> Option<u32> {
    let name = token.to_ascii_uppercase();
    if let Some(number) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&number) {
            return Some(0x6F + number);
        }
    }
    if name.len() == 1 {
        let byte = name.as_bytes()[0];
        if byte.is_ascii_uppercase() || byte.is_ascii_digit() {
            return Some(u32::from(byte));
        }
    }
    SHIFTED_KEYS
        .iter()
        .find_map(|(code, key_name)| key_name.eq_ignore_ascii_case(&name).then_some(*code))
}

fn key_name(virtual_key: u32) -> Option<&'static str> {
    if (0x70..=0x87).contains(&virtual_key) {
        return F_NAMES.get((virtual_key - 0x70) as usize).copied();
    }
    if (0x41..=0x5A).contains(&virtual_key) {
        return LETTERS.get((virtual_key - 0x41) as usize).copied();
    }
    if (0x30..=0x39).contains(&virtual_key) {
        return DIGITS.get((virtual_key - 0x30) as usize).copied();
    }
    SHIFTED_KEYS
        .iter()
        .find_map(|(code, name)| (*code == virtual_key).then_some(*name))
}

const LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];
const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
const F_NAMES: [&str; 24] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15",
    "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
];

/// Named non-letter keys supported by the recording UI.
const SHIFTED_KEYS: &[(u32, &str)] = &[
    (0x2C, "PrintScreen"),
    (0x20, "Space"),
    (0x09, "Tab"),
    (0x0D, "Enter"),
    (0x08, "Backspace"),
    (0x2D, "Insert"),
    (0x2E, "Delete"),
    (0x24, "Home"),
    (0x23, "End"),
    (0x21, "PageUp"),
    (0x22, "PageDown"),
    (0x26, "Up"),
    (0x28, "Down"),
    (0x25, "Left"),
    (0x27, "Right"),
    (0xBD, "Minus"),
    (0xBB, "Equal"),
    (0xDB, "LeftBracket"),
    (0xDD, "RightBracket"),
    (0xDC, "Backslash"),
    (0xBA, "Semicolon"),
    (0xDE, "Quote"),
    (0xBC, "Comma"),
    (0xBE, "Period"),
    (0xBF, "Slash"),
    (0xC0, "Backquote"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_a_two_key_chord() {
        let default = HotkeyBinding::default();
        assert_eq!(default.to_string(), DEFAULT_CAPTURE_HOTKEY);
        assert_eq!(default.to_string(), "Alt+D");
    }

    #[test]
    fn history_default_is_an_alt_h_chord() {
        let binding = HotkeyBinding::parse(DEFAULT_HISTORY_HOTKEY).expect("history hotkey");
        assert_eq!(binding.to_string(), "Alt+H");
    }

    #[test]
    fn parses_default_and_modifier_chords() {
        let f1 = HotkeyBinding::parse("F1").expect("F1");
        assert_eq!(f1.virtual_key(), 0x70);
        assert_eq!(f1.modifiers(), 0);

        let chord = HotkeyBinding::parse("ctrl + shift + a").expect("chord");
        assert_eq!(chord.to_string(), "Ctrl+Shift+A");
        assert_eq!(
            HotkeyBinding::parse(&chord.to_string()).expect("round trip"),
            chord
        );
    }

    #[test]
    fn rejects_unsafe_or_incomplete_chords() {
        assert_eq!(HotkeyBinding::parse(""), Err(HotkeyError::Empty));
        assert_eq!(HotkeyBinding::parse("A"), Err(HotkeyError::NeedsModifier));
        assert_eq!(
            HotkeyBinding::parse("Ctrl+Shift"),
            Err(HotkeyError::ModifiersOnly)
        );
        assert_eq!(
            HotkeyBinding::parse("Ctrl+A+B"),
            Err(HotkeyError::MultipleKeys)
        );
        assert_eq!(
            HotkeyBinding::parse("Ctrl+Ctrl+A"),
            Err(HotkeyError::DuplicateModifier)
        );
        assert!(matches!(
            HotkeyBinding::parse("Ctrl+NoSuchKey"),
            Err(HotkeyError::UnsupportedKey(_))
        ));
    }

    #[test]
    fn a_modifier_plus_printscreen_is_valid() {
        let chord = HotkeyBinding::parse("Alt+PrintScreen").expect("chord");
        assert_eq!(chord.to_string(), "Alt+PrintScreen");
    }

    #[test]
    fn from_pressed_uses_current_modifiers() {
        let chord = HotkeyBinding::from_pressed(
            0x41,
            KeyModifiers {
                control: true,
                alt: false,
                shift: false,
                win: false,
            },
        )
        .expect("Ctrl+A");
        assert_eq!(chord.to_string(), "Ctrl+A");
        assert_eq!(
            HotkeyBinding::from_pressed(
                0x11,
                KeyModifiers {
                    control: true,
                    ..Default::default()
                }
            ),
            Err(HotkeyError::ModifiersOnly)
        );
    }
}
