//! Independent desktop Tray package using the existing Node/CLI contracts.

#[cfg(any(target_os = "macos", windows))]
fn main() -> std::process::ExitCode {
    use remuda::{distribution::BUILD_VERSION, workspace::onboarding};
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
    let result =
        std::env::current_exe().and_then(|anchor| remuda_tray::run(cli.as_deref(), anchor));
    match result {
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
