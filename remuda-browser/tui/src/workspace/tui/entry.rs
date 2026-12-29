//! Workspace TUI entry points used by both the Browser executable and the legacy CLI.

use crate::connection::ssh::{BootstrapFailure, SshWorkspace};
use remuda_client_core::ssh::ssh_arguments;
use std::{
    path::Path,
    process::{Command, ExitCode},
};

/// Physical CLI path used when the managed TUI is outside the Node directory.
pub const CLI_ENV: &str = "REMUDA_WORKSPACE_CLI";

pub fn open_cluster(server: &str, path: &Path, target: Option<&str>) -> ExitCode {
    let node = remote_node_label(crate::platform::hostname::hostname);
    cluster_remote(server, path, &node, target)
}

pub fn open_ssh(destination: &str) -> ExitCode {
    match SshWorkspace::connect(destination) {
        Ok(workspace) => match super::run_ssh_browser(workspace) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(error) => return fail(format!("remuda browser: {error}")),
        },
        Err(BootstrapFailure::LegacyHelperMissing) => (),
        Err(error) => return fail(format!("remuda browser: {error}")),
    }

    // Keep the command on the server fixed. Host trust and user authentication
    // use the user's SSH configuration and known_hosts.
    match Command::new("ssh")
        .args(ssh_arguments(destination))
        .status()
    {
        Ok(status) => status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from),
        Err(error) => fail(format!("remuda browser: could not run ssh: {error}")),
    }
}

pub fn open_local(server: &str, path: &Path, mut notice: Option<String>) -> ExitCode {
    loop {
        let clustered = match crate::cluster::membership::nodes::snapshot() {
            Ok(snapshot) => snapshot.is_some(),
            Err(error) => {
                if notice.is_none() {
                    notice = Some(format!("cluster unavailable: {error}"));
                }
                false
            }
        };
        match super::local::run_local_browser(path, server, notice.take(), clustered) {
            Ok(false) => return ExitCode::SUCCESS,
            Ok(true) => {
                let node = remote_node_label(crate::platform::hostname::hostname);
                let result = cluster_remote(server, path, &node, None);
                if result != ExitCode::SUCCESS {
                    return result;
                }
            }
            Err(error) => return fail(format!("tui: {error}")),
        }
    }
}

fn cluster_remote(server: &str, path: &Path, node: &str, target: Option<&str>) -> ExitCode {
    let snapshot = match crate::cluster::membership::nodes::snapshot() {
        Ok(snapshot) => snapshot,
        Err(error) => return fail(format!("cluster remote: {error}")),
    };
    // Canonicalize user text once, before any UI, peer choice or action.
    let canonical = match (target, snapshot.as_ref()) {
        (Some(target), Some(snapshot)) => {
            match crate::cluster::membership::addressing::canonicalize_remote_target(
                target, snapshot, node,
            ) {
                Ok(address) => Some(address),
                Err(error) => return fail(format!("cluster remote: {error}")),
            }
        }
        _ => None,
    };
    if let Some(address) = canonical.as_ref().filter(|address| address.peer) {
        // Transport policy before the tree waits: admitted, endpoint, pinned key.
        if let Err(error) =
            crate::cluster::membership::addressing::resolve_target(&address.node_fp, None)
        {
            let missing_endpoint = error.kind() == std::io::ErrorKind::InvalidInput
                && snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot
                        .entries()
                        .iter()
                        .find(|entry| entry.node_fp == address.node_fp)
                        .is_some_and(|entry| entry.endpoint.is_none())
                });
            if missing_endpoint {
                return fail(format!(
                    "cluster remote: node {} has no registry endpoint; run `remuda cluster advertise` on that node",
                    address.node_fp
                ));
            }
            return fail(format!("cluster remote: {error}"));
        }
    }
    if let Some(target) = canonical
        .as_ref()
        .filter(|address| address.session.is_none())
    {
        return cluster_remote_node_screen(server, path, target);
    }
    let target = canonical
        .as_ref()
        .map_or_else(|| target.map(str::to_owned), |address| Some(address.text()));
    match snapshot {
        Some(snapshot) => {
            let poller = match crate::workspace::catalog::remote::RemotePoller::from_registry(
                &snapshot.registry,
                &snapshot.identity.node_fp,
            ) {
                Ok(poller) => poller,
                Err(error) => return fail(format!("cluster remote: {error}")),
            };
            if let Err(error) = poller.start() {
                return fail(format!("cluster remote: {error}"));
            }
            let source = poller.source();
            let selection = poller.selection();
            with_existing_daemon(server, path, |path| {
                match super::cluster::run_with_remote_selection(
                    path,
                    node,
                    target.as_deref(),
                    source.as_ref(),
                    &selection,
                ) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => fail(format!("cluster remote: {error}")),
                }
            })
        }
        None => with_existing_daemon(server, path, |path| {
            match super::cluster::run(path, node, target.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(format!("cluster remote: {error}")),
            }
        }),
    }
}

/// `cluster remote NODE` shows NODE's session screen, as plain `remuda` does
/// there. Only whole-node targets reach this path.
fn cluster_remote_node_screen(
    server: &str,
    path: &Path,
    target: &crate::cluster::membership::addressing::RemoteTargetAddress,
) -> ExitCode {
    if !target.peer {
        return with_existing_daemon(server, path, |path| {
            match super::local::run(path, server, None) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(format!("cluster remote: {error}")),
            }
        });
    }
    let port = match crate::session::port::RemotePort::system(&target.node_fp) {
        Ok(port) => port,
        Err(error) => return fail(format!("cluster remote: {}: {error}", target.node_fp)),
    };
    let label = format!("{} (remote)", target.node_fp);
    with_existing_daemon(server, path, |path| {
        match super::local::run_port(path, &port, &label, None) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(format!("cluster remote: {error}")),
        }
    })
}

pub fn remote_node_label(os_hostname: impl FnOnce() -> std::io::Result<String>) -> String {
    os_hostname().unwrap_or_else(|_| "local".into())
}

/// Run the workspace only against a daemon that already exists.
pub fn with_existing_daemon(
    server: &str,
    path: &Path,
    f: impl FnOnce(&Path) -> ExitCode,
) -> ExitCode {
    match remuda_client_core::ipc::require_existing(server, path) {
        Ok(()) => f(path),
        Err(error) => fail(error),
    }
}

fn fail(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("remuda: {message}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::remote_node_label;

    #[test]
    fn remote_node_label_uses_injected_os_hostname() {
        assert_eq!(remote_node_label(|| Ok("from-os".into())), "from-os");
    }

    #[test]
    fn remote_node_label_falls_back_to_local_when_os_lookup_fails() {
        let label = remote_node_label(|| Err(std::io::Error::other("hostname lookup failed")));
        assert_eq!(label, "local");
    }
}
