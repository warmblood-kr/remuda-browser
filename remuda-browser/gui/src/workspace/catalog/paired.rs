//! Catalog polling and row projection for an authenticated paired connection.

use crate::workspace::catalog::{
    CatalogBatch, CatalogCoordinator, CatalogEffect, CatalogInterest, CatalogNodeObservation,
    CatalogState, CatalogTarget,
};
use crate::workspace::session::{
    recovery_id, session_rows, session_team_decoration, Session, SESSION_VIEW_WIDTH,
};
use remuda::{
    net::{
        join::ClientNodeSessions,
        paired_workspace::{PairedCatalogRefresh, PairedConnection},
    },
    remote_front::WorkspacePeerInfo as Peer,
};
use remuda_core::workspace::refresh::{RefreshLane, RefreshTicket};
use std::{
    collections::HashMap,
    io,
    sync::mpsc,
    time::{Duration, Instant},
};

const REFRESH_PERIOD: Duration = Duration::from_secs(12);
const RETRY_PERIOD: Duration = Duration::from_secs(3);
const FAILURE_LIMIT: u8 = 3;

pub(in crate::workspace) struct PairedCatalog {
    connection: PairedConnection,
    next_refresh: Instant,
    list_failures: u8,
    node_failures: HashMap<String, u8>,
    lane: RefreshLane,
    pending: Option<(RefreshTicket, mpsc::Receiver<PairedCatalogRefresh>)>,
}

impl PairedCatalog {
    pub(in crate::workspace) fn new(connection: PairedConnection, now: Instant) -> Self {
        Self {
            connection,
            next_refresh: now + REFRESH_PERIOD,
            list_failures: 0,
            node_failures: HashMap::new(),
            lane: RefreshLane::default(),
            pending: None,
        }
    }

    pub(in crate::workspace) fn observe(&mut self, nodes: Vec<ClientNodeSessions>) -> CatalogBatch {
        self.list_failures = 0;
        let mut issuers = nodes.iter().filter(|node| node.issuer);
        let primary_fingerprint = issuers
            .next()
            .filter(|node| !node.fingerprint.is_empty() && issuers.next().is_none())
            .map(|node| node.fingerprint.clone());
        self.node_failures
            .retain(|fingerprint, _| nodes.iter().any(|node| &node.fingerprint == fingerprint));
        let nodes = nodes
            .into_iter()
            .map(|node| self.observe_node(node))
            .collect();
        CatalogBatch {
            primary_fingerprint,
            nodes,
        }
    }

    fn observe_node(&mut self, node: ClientNodeSessions) -> CatalogNodeObservation {
        let changed = self.connection.observe_primary(&node);
        let misses = self
            .node_failures
            .entry(node.fingerprint.clone())
            .or_default();
        *misses = if node.sessions.is_some() {
            0
        } else {
            misses.saturating_add(1)
        };
        let rows = node
            .view
            .and_then(|view| {
                let validated = view.validate_for_display(None, SESSION_VIEW_WIDTH).ok()?;
                Some(session_rows(validated.sessions().to_vec(), Some(view)))
            })
            .or_else(|| {
                node.sessions.map(|rows| {
                    rows.into_iter()
                        .map(|row| {
                            let team = row.team.filter(|team| team.validate().is_ok());
                            Session {
                                name: row.name,
                                recovery_id: recovery_id(row.id, team.as_ref()),
                                instance_id: row.instance_id,
                                alive: row.alive,
                                unavailable: row.unavailable,
                                mouse_tracking: row.mouse_tracking,
                                decoration: team.as_ref().and_then(session_team_decoration),
                                leader: team.as_ref().and_then(|team| team.leader.clone()),
                                remote_leader: team.and_then(|team| team.remote_leader),
                            }
                        })
                        .collect()
                })
            });
        if node.issuer {
            CatalogNodeObservation::Primary { changed, rows }
        } else {
            CatalogNodeObservation::Peer {
                peer: Peer {
                    fingerprint: node.fingerprint,
                    label: node.label,
                    admitted: true,
                },
                rows,
                unreachable: *misses >= FAILURE_LIMIT,
            }
        }
    }

    fn start(&mut self, now: Instant) {
        let Some(ticket) = self.lane.start_now() else {
            return;
        };
        let connection = self.connection.clone();
        let (sender, receiver) = mpsc::channel();
        self.pending = Some((ticket, receiver));
        self.next_refresh = now + REFRESH_PERIOD;
        std::thread::spawn(move || {
            let _ = sender.send(connection.refresh_catalog());
        });
    }
}

impl CatalogCoordinator for PairedCatalog {
    fn refresh(
        &mut self,
        _state: &mut CatalogState,
        target: CatalogTarget,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect> {
        match target {
            CatalogTarget::Sessions | CatalogTarget::SessionsSoon => self.start(now),
            CatalogTarget::Peer(peer) if interest.includes(&peer) => self.start(now),
            _ => {}
        }
        Vec::new()
    }

    fn tick(
        &mut self,
        state: &mut CatalogState,
        _interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect> {
        let Some((ticket, receiver)) = &self.pending else {
            if now >= self.next_refresh {
                self.start(now);
            }
            return Vec::new();
        };
        let result = receiver.try_recv();
        if matches!(result, Err(mpsc::TryRecvError::Empty)) {
            return Vec::new();
        }
        let current = self.lane.complete(*ticket);
        self.pending = None;
        if !current {
            return Vec::new();
        }

        match result.map(PairedCatalogRefresh::accept) {
            Ok(Ok(nodes)) => state.apply_batch(self.observe(nodes)),
            failure => {
                self.list_failures = self.list_failures.saturating_add(1);
                self.next_refresh = now + RETRY_PERIOD;
                let denied = matches!(failure, Ok(Err(error)) if error.kind() == io::ErrorKind::PermissionDenied);
                vec![state.batch_failed(denied || self.list_failures >= FAILURE_LIMIT)]
            }
        }
    }
}
