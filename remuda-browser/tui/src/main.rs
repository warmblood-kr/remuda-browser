//! Independently invocable Browser terminal view.

mod terminal;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tui_contract_tests;
mod workspace;

pub use remuda::{
    agent, cluster, connection, daemon, distribution, document, drive, platform, script, session,
};
use std::{ffi::OsString, io::IsTerminal, path::Path, process::ExitCode};
use workspace::tui::entry;

fn main() -> ExitCode {
    if let Err(error) =
        remuda_workspace_policy::check_workspace_installation(remuda::distribution::BUILD_VERSION)
    {
        eprintln!("remuda: invalid workspace installation: {error}");
        std::process::exit(1);
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if matches!(&args[..], [flag] if flag == "--version") {
        println!("remuda-tui {}", remuda::distribution::BUILD_VERSION);
        return ExitCode::SUCCESS;
    }
    let [flag, mode, args @ ..] = args.as_slice() else {
        return invalid_entry();
    };
    if flag != "--workspace-entry-v1" {
        return invalid_entry();
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("remuda: Browser TUI requires an interactive terminal");
        return ExitCode::FAILURE;
    }
    match (mode.to_str(), args) {
        (Some("local" | "cluster"), [server, socket, extra @ ..]) if extra.len() <= 1 => {
            let Some(server) = server.to_str() else {
                return invalid_entry();
            };
            let extra = match extra.first().map(|arg| arg.to_str()) {
                Some(None) => return invalid_entry(),
                value => value.flatten(),
            };
            let socket = Path::new(socket);
            entry::with_existing_daemon(server, socket, |path| match mode.to_str() {
                Some("local") => entry::open_local(server, path, extra.map(str::to_owned)),
                _ => entry::open_cluster(server, path, extra),
            })
        }
        (Some("ssh"), [destination]) => {
            let Some(destination) = destination
                .to_str()
                .filter(|host| remuda_client_core::ssh::valid_ssh_destination(host))
            else {
                return invalid_entry();
            };
            entry::open_ssh(destination)
        }
        _ => invalid_entry(),
    }
}

fn invalid_entry() -> ExitCode {
    eprintln!("remuda: run `remuda`, `remuda cluster remote`, or `remuda browser HOST` to open the Browser TUI");
    ExitCode::FAILURE
}
