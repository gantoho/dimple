//! System light/dark theme detection and caption color application.
//!
//! The main control window follows the Windows "app mode" setting
//! (`AppsUseLightTheme`). Caption darkening is best-effort: the DWM attribute
//! is ignored on builds that do not support it, leaving the system caption.

use std::ffi::c_void;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

use crate::window::WindowHandle;

/// Visual palette selected from the system app theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

impl Theme {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

const PERSONALIZE_KEY: windows::core::PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
const APPS_USE_LIGHT_THEME: windows::core::PCWSTR = w!("AppsUseLightTheme");

/// Returns the current system app theme, defaulting to light when the value
/// is missing or unreadable.
pub fn system_theme() -> Theme {
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `value` and `size` are valid in/out buffers for a REG_DWORD.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PERSONALIZE_KEY,
            APPS_USE_LIGHT_THEME,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    if status == ERROR_SUCCESS && size as usize == std::mem::size_of::<u32>() {
        theme_from_light_value(Some(value))
    } else {
        theme_from_light_value(None)
    }
}

/// Maps `AppsUseLightTheme` (1 = light, 0 = dark) to a palette.
pub fn theme_from_light_value(value: Option<u32>) -> Theme {
    match value {
        Some(0) => Theme::Dark,
        _ => Theme::Light,
    }
}

/// Asks DWM to render the caption in dark or light mode. Unknown attributes on
/// older Windows builds fail and are ignored; the system caption remains.
pub fn apply_title_bar_theme(window: WindowHandle, theme: Theme) {
    if !window.is_valid() {
        return;
    }
    let value: i32 = i32::from(theme.is_dark());
    // Attribute 20 (DWMWA_USE_IMMERSIVE_DARK_MODE) on Windows 10 2004+/11;
    // attribute 19 was used by earlier Windows 10 builds.
    for attribute in [20i32, 19i32] {
        // SAFETY: The HWND is live and the pointer references a local BOOL-sized
        // value for the duration of the call.
        let result = unsafe {
            DwmSetWindowAttribute(
                window.hwnd(),
                DWMWINDOWATTRIBUTE(attribute),
                &value as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            )
        };
        if result.is_ok() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_values_map_to_expected_theme() {
        assert_eq!(theme_from_light_value(Some(1)), Theme::Light);
        assert_eq!(theme_from_light_value(Some(0)), Theme::Dark);
        assert_eq!(theme_from_light_value(None), Theme::Light);
    }
}
