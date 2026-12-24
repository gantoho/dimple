//! System light/dark theme detection and caption color application.
//!
//! The main control window follows the Windows "app mode" setting
//! (`AppsUseLightTheme`). Caption darkening is best-effort: the DWM attribute
//! is ignored on builds that do not support it, leaving the system caption.

use std::ffi::c_void;
use std::mem::transmute;
use std::sync::OnceLock;

use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE, HWND};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::core::{BOOL, PCSTR, PCWSTR, w};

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

/// `PreferredAppMode` values understood by uxtheme (undocumented ordinals
/// 104/133/135/136 are resolved dynamically, ADR-0048/ADR-0050).
const PREFERRED_APP_MODE_ALLOW_DARK: i32 = 1;
const PREFERRED_APP_MODE_FORCE_DARK: i32 = 2;
const PREFERRED_APP_MODE_FORCE_LIGHT: i32 = 3;

type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
type AllowDarkModeForWindowFn = unsafe extern "system" fn(HWND, BOOL) -> BOOL;
type FlushMenuThemesFn = unsafe extern "system" fn();
type RefreshImmersiveColorPolicyStateFn = unsafe extern "system" fn();

struct UxThemeApis {
    set_preferred_app_mode: Option<SetPreferredAppModeFn>,
    allow_dark_mode_for_window: Option<AllowDarkModeForWindowFn>,
    flush_menu_themes: Option<FlushMenuThemesFn>,
    refresh_color_policy: Option<RefreshImmersiveColorPolicyStateFn>,
}

fn uxtheme_apis() -> &'static UxThemeApis {
    static APIS: OnceLock<UxThemeApis> = OnceLock::new();
    APIS.get_or_init(|| {
        // SAFETY: uxtheme is loaded for the process lifetime and the ordinals
        // are only cast when GetProcAddress returned a non-null address for
        // that exact module.
        unsafe {
            let Ok(module): Result<HMODULE, _> = LoadLibraryW(w!("uxtheme.dll")) else {
                return UxThemeApis {
                    set_preferred_app_mode: None,
                    allow_dark_mode_for_window: None,
                    flush_menu_themes: None,
                    refresh_color_policy: None,
                };
            };
            let set_mode = GetProcAddress(module, PCSTR(135usize as *const u8));
            let allow_window = GetProcAddress(module, PCSTR(133usize as *const u8));
            let flush = GetProcAddress(module, PCSTR(136usize as *const u8));
            let refresh = GetProcAddress(module, PCSTR(104usize as *const u8));
            UxThemeApis {
                set_preferred_app_mode: set_mode.map(|address| transmute(address)),
                allow_dark_mode_for_window: allow_window.map(|address| transmute(address)),
                flush_menu_themes: flush.map(|address| transmute(address)),
                refresh_color_policy: refresh.map(|address| transmute(address)),
            }
        }
    })
}

fn preferred_app_mode(theme: Theme) -> i32 {
    if theme.is_dark() {
        PREFERRED_APP_MODE_FORCE_DARK
    } else {
        PREFERRED_APP_MODE_FORCE_LIGHT
    }
}

/// Applies the system app theme to native popup menus (tray, pin and history
/// context menus). uxtheme exports are resolved dynamically and invoked only
/// when present; older systems keep their default menu appearance.
pub fn apply_menu_theme(theme: Theme) {
    let apis = uxtheme_apis();
    if let Some(set_mode) = apis.set_preferred_app_mode {
        let target = preferred_app_mode(theme);
        // Some Windows 10/11 builds fail to switch directly into ForceLight;
        // entering AllowDark first makes the transition reliable.
        if target == PREFERRED_APP_MODE_FORCE_LIGHT {
            // SAFETY: The function pointer came from the loaded uxtheme module.
            unsafe {
                set_mode(PREFERRED_APP_MODE_ALLOW_DARK);
            }
            refresh_color_policy(apis);
        }
        // SAFETY: The function pointer came from the loaded uxtheme module.
        unsafe {
            set_mode(target);
        }
        refresh_color_policy(apis);
    }
    if let Some(flush) = apis.flush_menu_themes {
        // SAFETY: The function pointer came from the loaded uxtheme module.
        unsafe {
            flush();
        }
    }
}

fn refresh_color_policy(apis: &UxThemeApis) {
    if let Some(refresh) = apis.refresh_color_policy {
        // SAFETY: The function pointer came from the loaded uxtheme module.
        unsafe {
            refresh();
        }
    }
}

/// Applies the menu-compatible visual style to the window that owns a popup
/// menu; uxtheme draws dark menus against the owner window's theme.
pub fn apply_menu_owner_theme(window: WindowHandle, theme: Theme) {
    if !window.is_valid() {
        return;
    }
    let apis = uxtheme_apis();
    if let Some(allow) = apis.allow_dark_mode_for_window {
        // SAFETY: The HWND is live for the duration of the call.
        unsafe {
            let _ = allow(window.hwnd(), BOOL::from(theme.is_dark()));
        }
    }
    let subapp = if theme.is_dark() {
        w!("DarkMode_Explorer")
    } else {
        PCWSTR::null()
    };
    // SAFETY: The HWND is live and the static UTF-16 string is NUL-terminated.
    unsafe {
        let _ = SetWindowTheme(window.hwnd(), subapp, PCWSTR::null());
    }
}

/// Refreshes the current system theme, global uxtheme menu mode and the owner
/// window style right before a native popup menu is shown.
pub fn prepare_menu_theme(owner: WindowHandle) {
    let theme = system_theme();
    apply_menu_theme(theme);
    apply_menu_owner_theme(owner, theme);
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

    #[test]
    fn preferred_app_mode_follows_theme() {
        assert_eq!(
            preferred_app_mode(Theme::Dark),
            PREFERRED_APP_MODE_FORCE_DARK
        );
        assert_eq!(
            preferred_app_mode(Theme::Light),
            PREFERRED_APP_MODE_FORCE_LIGHT
        );
    }
}
