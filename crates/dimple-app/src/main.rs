#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(error) = dimple_app::run() {
        eprintln!("Dimple startup failed: {error}");
        std::process::exit(1);
    }
}
