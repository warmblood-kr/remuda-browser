//! Compose a single terminal workspace from the SSH session and cluster views.

mod attention;
pub mod cluster;
mod conversation;
pub(crate) mod documents;
pub mod entry;
pub mod local;
mod overview;
pub mod permissions;
use self::{cluster as cluster_tui, documents as tui_documents, local as tui};
use crate::connection::ssh::SshWorkspace;
use crate::session::port::RemotePort;
use std::sync::Arc;

/// Open the normal session workspace over an authenticated connection to its daemon.
pub fn run_ssh_browser(workspace: SshWorkspace) -> std::io::Result<()> {
    let root = Arc::new(RemotePort::with_link(
        workspace.destination(),
        Arc::new(workspace.clone()),
    ));
    let documents = tui_documents::Subscription::subscribe(
        tui_documents::TerminalConnection::ssh(workspace.clone()),
        tui_documents::Scope::Local,
    );
    let result = (|| {
        while tui::run_ssh(&workspace, &root, &documents)? {
            documents.set_scope(tui_documents::Scope::Cluster);
            cluster_tui::run_ssh(&workspace, root.clone(), &documents)?;
            documents.set_scope(tui_documents::Scope::Local);
        }
        Ok(())
    })();
    drop(documents);
    drop(root);
    workspace.disconnect();
    result
}
