//! Windows platform services for Dimple.

#![cfg(windows)]

pub mod app_ui;
pub mod autostart;
pub mod capture_gdi;
pub mod client;
pub mod clipboard;
pub mod controls;
pub mod error;
pub mod filedialog;
mod gdi;
pub mod hotkey;
pub mod layered;
pub mod monitor;
pub mod os;
pub mod paths;
pub mod pin;
pub mod single_instance;
pub mod theme;
pub mod toolbar;
pub mod tray;
pub mod window;
pub mod window_regions;

pub use error::{WinError, WinResultExt};
