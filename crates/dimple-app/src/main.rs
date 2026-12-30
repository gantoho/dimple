#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(error) = dimple_app::run() {
        eprintln!("Dimple startup failed: {error}");
        // Release builds have no console, so fatal startup errors must be
        // visible to the user. Command-line usage errors stay on stderr.
        if !matches!(error, dimple_app::StartupError::Arguments(_)) {
            dimple_win::dialog::show_message(
                None,
                "Dimple 启动失败",
                &format!("Dimple 无法启动：{error}"),
                dimple_win::dialog::DialogIcon::Warning,
            );
        }
        std::process::exit(1);
    }
}
