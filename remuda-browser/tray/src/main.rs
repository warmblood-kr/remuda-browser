//! Independent desktop Tray package using the existing Node/CLI contracts.

#[cfg(any(target_os = "macos", windows))]
fn main() -> std::process::ExitCode {
    use remuda::{
        distribution::{browser, BUILD_VERSION},
        workspace::{desktop_tray, onboarding},
    };
    use std::process::ExitCode;

    match std::env::args_os().nth(1).as_deref() {
        Some(arg) if arg == "--version" => {
            println!("remuda-tray {BUILD_VERSION}");
            return ExitCode::SUCCESS;
        }
        Some(_) => {
            eprintln!("Usage: remuda-tray [--version]");
            return ExitCode::FAILURE;
        }
        None => {}
    }
    let cli = onboarding::desktop_cli();
    let browser = std::env::current_exe()
        .ok()
        .and_then(|tray| browser::launch_path(&tray, BUILD_VERSION).ok().flatten())
        .filter(|path| path.is_file());
    match desktop_tray::run(cli.as_deref(), browser) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("remuda-tray: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn main() -> std::process::ExitCode {
    eprintln!("Remuda Tray is available on macOS and Windows.");
    std::process::ExitCode::FAILURE
}
