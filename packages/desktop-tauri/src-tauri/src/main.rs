#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    if let Some(code) = pigu_desktop_tauri_lib::maybe_run_ssh_askpass() {
        return code;
    }
    pigu_desktop_tauri_lib::run(tauri::generate_context!());
    std::process::ExitCode::SUCCESS
}
