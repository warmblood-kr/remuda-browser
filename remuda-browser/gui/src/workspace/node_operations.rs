//! Node operations selected with the workspace connection.

use super::node_membership::MemberAdministration;
#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
use super::node_membership::NativeMembership;
#[cfg(any(test, not(target_os = "android")))]
use crate::connection::ssh::SshWorkspace;
#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
use crate::workspace::worker::{self as provider, read_worker_reply};
#[cfg(any(test, not(target_os = "android")))]
use crate::workspace::worker::{worker_deadline, write_worker_reply, WORKER_ABI};
#[cfg(any(test, not(target_os = "android")))]
use remuda::daemon::status::Node;
#[cfg(any(test, not(target_os = "android")))]
use remuda_client_core::ssh_wire::WorkspacePeerSessionOp;
#[cfg(any(test, not(target_os = "android")))]
use remuda_core::protocol::Request;
use remuda_core::protocol::{NodeMetrics, Response};
use remuda_core::workspace::agent_recovery::Operation as AgentRecovery;
use std::io;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) enum NodeTarget {
    Primary,
    Peer(String),
}

impl NodeTarget {
    pub(super) fn from_peer(peer: Option<&str>) -> Self {
        peer.map_or(Self::Primary, |fingerprint| Self::Peer(fingerprint.into()))
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn native(self) -> Node {
        match self {
            Self::Primary => Node::Local(remuda_client_core::ipc::socket_path("default")),
            Self::Peer(fingerprint) => Node::Peer(fingerprint),
        }
    }
}

#[cfg(any(test, not(target_os = "android")))]
pub(super) enum NodeOperation {
    Status,
    AgentRecovery(AgentRecovery),
    ForceClose { name: String, instance_id: String },
}

#[cfg(any(test, not(target_os = "android")))]
impl NodeOperation {
    pub(super) fn request(self) -> Request {
        match self {
            Self::Status => Request::NodeStatus,
            Self::AgentRecovery(operation) => Request::AgentRecovery(operation),
            Self::ForceClose { name, instance_id } => Request::ForceClose {
                name,
                instance_id,
                confirm: true,
            },
        }
    }
}

pub(super) trait NodeOperations: Send + Sync {
    fn membership(&self) -> Option<&dyn MemberAdministration> {
        None
    }

    fn agent_recovery(&self, _: NodeTarget, _: AgentRecovery) -> io::Result<Response> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn can_force_close(&self, target: &NodeTarget) -> bool;
    fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>>;
    fn force_close(
        &self,
        target: NodeTarget,
        name: String,
        instance_id: String,
    ) -> io::Result<Response>;
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
pub(super) struct NativeNodeOperations;

#[cfg(any(test, not(target_os = "android")))]
pub(super) fn status_worker(abi: Option<&str>, peer: Option<String>) -> i32 {
    if abi != Some(WORKER_ABI) {
        return 1;
    }
    worker_deadline();
    let node = peer.map_or_else(
        || Node::Local(remuda_client_core::ipc::socket_path("default")),
        Node::Peer,
    );
    match node.request() {
        Ok(sample) => write_worker_reply(&sample, true),
        Err(_) => 1,
    }
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
fn fetch_node_status(node: Node) -> std::io::Result<Option<remuda_core::protocol::NodeMetrics>> {
    #[cfg(test)]
    let path = std::env::var_os("REMUDA_GUI_ACCEPTANCE_WORKER")
        .map(std::path::PathBuf::from)
        .map(Ok)
        .unwrap_or_else(std::env::current_exe)?;
    #[cfg(not(test))]
    let path = std::env::current_exe()?;
    let mut args = vec!["--internal-status-worker", WORKER_ABI];
    if let Node::Peer(fp) = &node {
        args.push(fp);
    }
    let bytes = provider::output(&path, &args, provider::TIMEOUT).map_err(std::io::Error::other)?;
    read_worker_reply(&bytes).map_err(std::io::Error::other)
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
impl NodeOperations for NativeNodeOperations {
    fn agent_recovery(&self, target: NodeTarget, operation: AgentRecovery) -> io::Result<Response> {
        target.native().agent_recovery(operation)
    }

    fn membership(&self) -> Option<&dyn MemberAdministration> {
        Some(&NativeMembership)
    }

    fn can_force_close(&self, target: &NodeTarget) -> bool {
        cfg!(target_os = "macos") || matches!(target, NodeTarget::Peer(_))
    }

    fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>> {
        fetch_node_status(target.native())
    }

    fn force_close(
        &self,
        target: NodeTarget,
        name: String,
        instance_id: String,
    ) -> io::Result<Response> {
        target.native().force_close(name, instance_id)
    }
}

#[cfg(any(test, not(target_os = "android")))]
impl NodeOperations for SshWorkspace {
    fn agent_recovery(&self, target: NodeTarget, operation: AgentRecovery) -> io::Result<Response> {
        self.node_operations_request(target, NodeOperation::AgentRecovery(operation))
    }

    fn can_force_close(&self, _target: &NodeTarget) -> bool {
        self.supports_node_operations()
    }

    fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>> {
        match self.node_operations_request(target, NodeOperation::Status)? {
            Response::NodeStatus(sample) => Ok(sample),
            Response::Error(reason) => Err(io::Error::other(reason)),
            _ => Err(io::Error::other("node status unavailable")),
        }
    }

    fn force_close(
        &self,
        target: NodeTarget,
        name: String,
        instance_id: String,
    ) -> io::Result<Response> {
        self.node_operations_request(target, NodeOperation::ForceClose { name, instance_id })
    }
}

#[cfg(any(test, not(target_os = "android")))]
impl SshWorkspace {
    fn node_operations_request(
        &self,
        target: crate::workspace::node_operations::NodeTarget,
        operation: crate::workspace::node_operations::NodeOperation,
    ) -> io::Result<Response> {
        match target {
            NodeTarget::Primary => self.request(&operation.request()),
            NodeTarget::Peer(fingerprint) => self.request_peer(
                &fingerprint,
                match operation {
                    NodeOperation::Status => WorkspacePeerSessionOp::NodeStatus,
                    NodeOperation::AgentRecovery(operation) => {
                        WorkspacePeerSessionOp::AgentRecovery(operation)
                    }
                    NodeOperation::ForceClose { name, instance_id } => {
                        WorkspacePeerSessionOp::ForceClose {
                            name,
                            instance_id,
                            confirm: true,
                        }
                    }
                },
            ),
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
impl NodeOperations for remuda::net::paired_workspace::PairedConnection {
    fn agent_recovery(&self, target: NodeTarget, operation: AgentRecovery) -> io::Result<Response> {
        let node = match &target {
            NodeTarget::Primary => None,
            NodeTarget::Peer(fingerprint) => Some(fingerprint.as_str()),
        };
        self.agent_recovery(node, operation)
    }

    fn can_force_close(&self, _: &NodeTarget) -> bool {
        false
    }

    fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>> {
        let node = match &target {
            NodeTarget::Primary => None,
            NodeTarget::Peer(fingerprint) => Some(fingerprint.as_str()),
        };
        self.node_status(node)
    }

    fn force_close(&self, _: NodeTarget, _: String, _: String) -> io::Result<Response> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "force close is unavailable through this paired connection",
        ))
    }
}
