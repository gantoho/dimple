//! Windows platform services for Dimple.

#![cfg(windows)]

pub mod app_ui;
pub mod autostart;
pub mod capture_gdi;
pub mod client;
pub mod clipboard;
pub mod dialog;
pub mod error;
pub mod filedialog;
mod gdi;
pub mod history_menu;
pub mod hotkey;
pub mod ime;
pub mod layered;
pub mod monitor;
pub mod os;
pub mod paths;
pub mod pin;
mod raster;
pub mod shortcuts;
pub mod single_instance;
pub mod text_input;
pub mod theme;
pub mod toolbar;
pub mod tray;
pub mod update;
pub mod util;
pub mod window;
pub mod window_elements;
pub mod window_regions;

pub use error::{WinError, WinResultExt};
