//! Daemon catalog requests on either side of the GUI worker process.

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
use crate::workspace::catalog::SessionCatalogSource;
use crate::workspace::catalog::{peer_is_unique, CatalogDirectory};
use crate::workspace::session::{session_rows, Session, SESSION_VIEW_WIDTH};
#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
use crate::workspace::worker::{self as provider, read_worker_reply, read_worker_reply_with_abi};
use crate::workspace::worker::{
    worker_deadline, write_worker_reply, write_worker_reply_with_abi, WORKER_ABI,
};
use remuda_client_core::ssh_wire::WorkspacePeerInfo as Peer;
use std::time::Duration;

const DIRECTORY_ABI: &str = "--remuda-gui-directory-abi-2";

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
#[derive(Clone)]
pub(in crate::workspace) struct WorkerCatalog;

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
impl WorkerCatalog {
    fn fetch<T: serde::de::DeserializeOwned>(
        path: std::path::PathBuf,
        args: &[&str],
    ) -> Result<T, String> {
        provider::output(&path, args, provider::TIMEOUT).and_then(|bytes| read_worker_reply(&bytes))
    }
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
impl SessionCatalogSource for WorkerCatalog {
    fn sessions(&self) -> Result<Vec<Session>, String> {
        #[cfg(test)]
        let path = std::env::var_os("REMUDA_GUI_ACCEPTANCE_WORKER")
            .map(std::path::PathBuf::from)
            .map(Ok)
            .unwrap_or_else(std::env::current_exe);
        #[cfg(not(test))]
        let path = std::env::current_exe();
        Self::fetch(
            path.map_err(|error| error.to_string())?,
            &["--internal-list-worker", WORKER_ABI],
        )
    }

    fn directory(&self) -> Result<CatalogDirectory, String> {
        let path = std::env::current_exe().map_err(|error| error.to_string())?;
        let output = provider::output(
            &path,
            &["--internal-nodes-worker", DIRECTORY_ABI],
            provider::TIMEOUT,
        )?;
        read_worker_reply_with_abi(&output, DIRECTORY_ABI)
    }

    fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String> {
        let path = std::env::current_exe().map_err(|error| error.to_string())?;
        Self::fetch(path, &["--internal-peer-worker", peer, WORKER_ABI])
    }
}

// This worker makes only a List request. Its own deadline survives GUI exit,
// including when native IPC setup stalls before the client's read timeout.
pub(in crate::workspace) fn list_worker(abi: Option<&str>) -> i32 {
    let tagged = abi == Some(WORKER_ABI);
    worker_deadline();
    let path = remuda_client_core::ipc::socket_path("default");
    let rows =
        match remuda::connection::local::request(&path, &remuda_core::protocol::Request::List) {
            Ok(remuda_core::protocol::Response::Sessions(rows)) => rows,
            _ => return 1,
        };
    let view = match remuda_client_core::local::request_with_timeout(
        remuda::distribution::BUILD_VERSION,
        &path,
        &remuda_core::protocol::Request::RenderedSessionList {
            width: SESSION_VIEW_WIDTH,
        },
        Duration::from_secs(2),
    ) {
        Ok(remuda_core::protocol::Response::RenderedSessionList(view)) => Some(view),
        _ => None,
    };
    write_worker_reply(&session_rows(rows, view), tagged)
}

// A fingerprint is resolved again immediately before the authenticated request.
pub(in crate::workspace) fn peer_worker(fingerprint: Option<&str>, abi: Option<&str>) -> i32 {
    let Some(fingerprint) = fingerprint else {
        return 1;
    };
    let tagged = abi == Some(WORKER_ABI);
    use remuda::{
        cluster,
        cluster_api::{resolve_call, ResolvedCall},
        net::cluster_client::ClusterClient,
    };
    use remuda_core::protocol::{Request, Response};
    worker_deadline();
    let list = || -> Result<Vec<Session>, ()> {
        if !peer_is_unique(&discover_peers().map_err(|_| ())?, fingerprint) {
            return Err(());
        }
        let ResolvedCall::Remote {
            fingerprint: resolved,
            address,
            pinned_static_key,
        } = resolve_call(fingerprint, None).map_err(|_| ())?
        else {
            return Err(());
        };
        if resolved != fingerprint {
            return Err(());
        }
        let private = cluster::identity::load_static_private_key().map_err(|_| ())?;
        let Response::Sessions(rows) = ClusterClient::system()
            .request(address, &pinned_static_key, &private, &Request::List)
            .map_err(|_| ())?
        else {
            return Err(());
        };
        let view = match ClusterClient::system().request(
            address,
            &pinned_static_key,
            &private,
            &Request::RenderedSessionList {
                width: SESSION_VIEW_WIDTH,
            },
        ) {
            Ok(Response::RenderedSessionList(view)) => Some(view),
            _ => None,
        };
        if !peer_is_unique(&discover_peers().map_err(|_| ())?, fingerprint) {
            return Err(());
        }
        Ok(session_rows(rows, view))
    };
    match list() {
        Ok(rows) => write_worker_reply(&rows, tagged),
        Err(()) => 1,
    }
}

// A missing cluster is the normal local-only case; other errors are not.
pub(crate) fn discover_peers() -> std::io::Result<Vec<Peer>> {
    discover_directory().map(|directory| directory.peers)
}

fn discover_directory() -> std::io::Result<CatalogDirectory> {
    remuda::cluster::membership::nodes::snapshot().map(directory_from_snapshot)
}

fn directory_from_snapshot(
    snapshot: Option<remuda::cluster::membership::nodes::ClusterSnapshot>,
) -> CatalogDirectory {
    snapshot.map_or_else(CatalogDirectory::default, |snapshot| CatalogDirectory {
        primary_alias: snapshot.aliases.get(&snapshot.identity.node_fp).cloned(),
        primary_fingerprint: Some(snapshot.identity.node_fp.clone()),
        peers: remuda::connection::gateway::workspace_peers(snapshot),
    })
}

pub(in crate::workspace) fn nodes_worker(abi: Option<&str>) -> i32 {
    worker_deadline();
    match discover_directory() {
        Ok(directory) if abi == Some(DIRECTORY_ABI) => write_worker_reply_with_abi(&directory, abi),
        Ok(directory) => write_worker_reply(&directory.peers, abi == Some(WORKER_ABI)),
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_snapshot_keeps_membership_states_and_local_only_is_empty() {
        use remuda::cluster::identity::NodeIdentity;
        use remuda::cluster::membership::nodes::ClusterSnapshot;
        use remuda::cluster::membership::registry::Registry;
        assert!(directory_from_snapshot(None).peers.is_empty());
        let entries = serde_json::json!([
            {"node_fp":"self","static_pubkey":"x","state":"admitted","version":1,"by":"self"},
            {"node_fp":"peer1","static_pubkey":"x","state":"admitted","version":1,"by":"self"},
            {"node_fp":"peer2","static_pubkey":"x","state":"revoked","version":1,"by":"self"}
        ]);
        let snapshot = ClusterSnapshot {
            identity: NodeIdentity {
                node_name: "local".into(),
                node_fp: "self".into(),
                static_pubkey: vec![],
            },
            registry: Registry {
                authorized_nodes: serde_json::from_value(entries).unwrap(),
            },
            aliases: [("peer1".into(), "alpha".into())].into_iter().collect(),
        };
        let directory = directory_from_snapshot(Some(snapshot));
        assert_eq!(directory.primary_fingerprint.as_deref(), Some("self"));
        let peers = directory.peers;
        assert_eq!(peers[0].fingerprint, "peer1");
        assert_eq!(peers[0].label, "alpha");
        assert!(peers[0].admitted);
        assert_eq!(peers[1].fingerprint, "peer2");
        assert!(!peers[1].admitted);
    }
}
