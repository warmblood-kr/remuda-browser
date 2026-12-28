use crate::connection::ssh::SshWorkspace;
use crate::daemon::status::{Node, Status};
use crate::session::port::{RemotePort, SessionPort};
use crate::workspace::{
    inbox::{Inbox, NativeInbox},
    tui::documents::TerminalConnection,
};
use remuda_core::protocol::{Request, Response};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The root row of the cluster tree is supplied by the launching workspace.
/// A daemonless client treats its gateway as the root and keeps its peers on
/// the same separately polled and instance-bound remote lanes as a node TUI.
#[derive(Clone)]
pub(super) enum Endpoint {
    Daemon(PathBuf),
    Ssh {
        workspace: SshWorkspace,
        root: Arc<RemotePort>,
    },
}

impl Endpoint {
    pub(super) fn daemon(path: &Path) -> Self {
        Self::Daemon(path.to_path_buf())
    }

    pub(super) fn route(&self) -> Option<&str> {
        match self {
            Self::Daemon(_) => None,
            Self::Ssh { workspace, .. } => workspace.source_node(),
        }
    }

    pub(super) fn request(&self, request: &Request, timeout: Duration) -> io::Result<Response> {
        match self {
            Self::Daemon(path) => {
                crate::connection::local::request_with_timeout(path, request, timeout)
            }
            Self::Ssh { root, .. } => root.request(request),
        }
    }

    pub(super) fn capture(&self, name: &str, instance: Option<&str>) -> io::Result<Response> {
        match self {
            Self::Daemon(_) => self.request(
                &Request::CaptureStyled {
                    name: name.to_owned(),
                    scrollback: 0,
                },
                super::UI_REQUEST_TIMEOUT,
            ),
            Self::Ssh { root, .. } => root.capture_instance(name, instance, 0),
        }
    }

    pub(super) fn keymap(&self) -> Result<crate::terminal::keybindings::Snapshot, String> {
        match self {
            Self::Daemon(path) => crate::terminal::keybindings::fetch(path, Duration::from_secs(3)),
            Self::Ssh { workspace, .. } => crate::connection::ssh::keymap(workspace),
        }
    }

    pub(super) fn local_identity(&self) -> io::Result<Option<String>> {
        match self {
            Self::Daemon(_) => Ok(
                crate::cluster::membership::nodes::load()?.map(|(identity, _)| identity.node_fp)
            ),
            Self::Ssh { workspace, .. } => Ok(workspace.source_node().map(ToOwned::to_owned)),
        }
    }

    pub(super) fn node_aliases(&self) -> io::Result<std::collections::BTreeMap<String, String>> {
        match self {
            Self::Daemon(_) => crate::cluster::configuration::node_aliases(),
            // The SSH peer directory already supplies the gateway's aliases.
            Self::Ssh { .. } => Ok(Default::default()),
        }
    }

    pub(super) fn inbox(&self) -> Option<Arc<dyn Inbox>> {
        match self {
            Self::Daemon(path) => Some(Arc::new(NativeInbox::new(path))),
            Self::Ssh { .. } => None,
        }
    }

    pub(super) fn documents(&self) -> TerminalConnection {
        match self {
            Self::Daemon(path) => TerminalConnection::Daemon(path.clone()),
            Self::Ssh { workspace, .. } => TerminalConnection::ssh(workspace.clone()),
        }
    }

    pub(super) fn update_status(&self, status: &mut Status, root: bool, peer: Option<String>) {
        use crate::connection::gateway::WorkspacePeerSessionOp;
        match self {
            Self::Daemon(path) => status.update(if root {
                Some(Node::local(path))
            } else {
                peer.map(Node::Peer)
            }),
            Self::Ssh { workspace, .. } => {
                let gateway = if root {
                    workspace.source_node().map(ToOwned::to_owned)
                } else {
                    peer
                };
                let workspace = workspace.clone();
                status.update_with(gateway.map(Node::Peer), move |node| {
                    let Node::Peer(node) = node else {
                        return Err(io::Error::other("missing SSH node identity"));
                    };
                    let response = if workspace.source_node() == Some(node.as_str()) {
                        workspace.request(&Request::NodeStatus)?
                    } else {
                        workspace.request_peer(&node, WorkspacePeerSessionOp::NodeStatus)?
                    };
                    match response {
                        Response::NodeStatus(sample) => Ok(sample),
                        _ => Err(io::Error::other("node status unavailable")),
                    }
                });
            }
        }
    }
}
