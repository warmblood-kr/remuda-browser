use std::{
    io,
    path::Path,
    process::{Command, Stdio},
};

mod about;
mod invitation;
use remuda::workspace::desktop_tray::login;
mod picker;
mod updates;

pub fn pick_browser() {
    picker::open(None);
}

pub fn pick_workspace(node: remuda::workspace::onboarding::LocalNode) {
    picker::open(Some(node));
}

pub fn updates_window() {
    updates::open();
}

pub(crate) fn watch_updates() {
    if let Some(cli) = remuda::workspace::onboarding::desktop_cli() {
        remuda::workspace::desktop_tray::watch_updates(&cli);
    }
}

pub(crate) fn updates_available() -> bool {
    remuda::workspace::desktop_tray::updates_available()
}

pub(crate) fn open_updates() {
    let result = std::env::current_exe().and_then(|gui| Command::new(gui).arg("--updates").spawn());
    match result {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => eprintln!("remuda tray: cannot open Updates: {error}"),
    }
}

pub fn invite_window() {
    invitation::open();
}

pub fn about_window(details: String) {
    about::open(details);
}

/// Compatibility entry for CLIs that launch remuda-gui --tray.
pub fn main() -> i32 {
    let cli = remuda::workspace::onboarding::desktop_cli();
    let result = remuda::workspace::desktop_tray::run(cli.as_deref(), std::env::current_exe().ok());
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("remuda tray: {error}");
            1
        }
    }
}

fn installed_cli() -> io::Result<std::path::PathBuf> {
    remuda::workspace::onboarding::desktop_cli()
        .ok_or_else(|| io::Error::other("Start the installed tray with remuda tray, then retry."))
}

fn cli_command(cli: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(cli);
    command.args(args).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
