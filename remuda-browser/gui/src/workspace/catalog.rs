//! Workspace catalog state and polling strategies, separate from window effects.

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(super) mod paired;
pub(super) mod reachability;
#[cfg(any(test, not(target_os = "android")))]
pub(crate) mod worker;

use self::reachability::{PeerStatus, Reachability};
#[cfg(any(test, not(target_os = "android")))]
use crate::connection::ssh::SshWorkspace;
use crate::workspace::node_operations::NodeTarget;
use crate::workspace::session::{Selection, Session};
#[cfg(any(test, not(target_os = "android")))]
use crate::workspace::STALE_HELPER;
use remuda_client_core::catalog::{CatalogSnapshot, ObservedCatalog, REMOTE_RETENTION};
use remuda_client_core::ssh_wire::WorkspacePeerInfo as Peer;
use remuda_core::session::identity::{
    observe_selection, SelectedSession, SessionAvailability, SnapshotFreshness,
};
use remuda_core::session::registry::RemoteTeamLeader;
use remuda_core::workspace::catalog::remote_leader_source;
use remuda_core::workspace::refresh::RefreshLane;
#[cfg(any(test, not(target_os = "android")))]
use remuda_core::workspace::refresh::{RefreshCadence, RefreshTicket};
use std::{
    collections::{HashMap, HashSet},
    time::{Instant, SystemTime},
};

#[cfg(any(test, not(target_os = "android")))]
use std::{collections::VecDeque, sync::mpsc, time::Duration};

pub(crate) fn peer_is_unique(peers: &[Peer], fingerprint: &str) -> bool {
    !fingerprint.is_empty()
        && peers
            .iter()
            .filter(|p| p.fingerprint == fingerprint)
            .count()
            == 1
        && peers
            .iter()
            .any(|p| p.fingerprint == fingerprint && p.admitted)
}

#[cfg(any(test, not(target_os = "android")))]
const DIRECTORY_PERIOD: Duration = Duration::from_secs(2);
#[cfg(any(test, not(target_os = "android")))]
const SESSION_PERIOD: Duration = Duration::from_secs(5);

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[cfg(any(test, not(target_os = "android")))]
pub(super) struct CatalogDirectory {
    #[serde(default)]
    pub(super) primary_alias: Option<String>,
    pub(super) primary_fingerprint: Option<String>,
    pub(super) peers: Vec<Peer>,
}

#[cfg(any(test, not(target_os = "android")))]
pub(super) trait SessionCatalogSource: Send + Sync {
    fn sessions(&self) -> Result<Vec<Session>, String>;
    fn directory(&self) -> Result<CatalogDirectory, String>;
    fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String>;
}

pub(super) enum CatalogTarget {
    Sessions,
    SessionsSoon,
    Nodes,
    Peer(String),
}

#[derive(Clone, Copy)]
pub(super) struct CatalogInterest<'a> {
    pub(super) selected_peer: Option<&'a str>,
    pub(super) expanded: &'a HashSet<String>,
}

impl<'a> CatalogInterest<'a> {
    pub(super) fn new(selection: Option<&'a Selection>, expanded: &'a HashSet<String>) -> Self {
        Self {
            selected_peer: selection.and_then(|selection| selection.peer.as_deref()),
            expanded,
        }
    }

    fn includes(self, fingerprint: &str) -> bool {
        self.selected_peer == Some(fingerprint) || self.expanded.contains(fingerprint)
    }
}

pub(super) enum CatalogEffect {
    #[cfg(any(test, not(target_os = "android")))]
    InvalidatePreview,
    #[cfg(any(test, not(target_os = "android")))]
    ClearSelection,
    ReconcileSelection,
    #[cfg(any(test, not(target_os = "android")))]
    PruneExpanded,
    #[cfg(any(test, not(target_os = "android")))]
    StaleHelper,
    #[cfg(any(target_os = "ios", target_os = "android", test))]
    ExpandPeer(String),
    #[cfg(any(target_os = "ios", target_os = "android", test))]
    SuspendInput,
}

/// One accepted observation comprising peer membership and session lists.
#[cfg(any(target_os = "ios", target_os = "android", test))]
pub(super) struct CatalogBatch {
    pub(super) primary_fingerprint: Option<String>,
    pub(super) nodes: Vec<CatalogNodeObservation>,
}

#[cfg(any(target_os = "ios", target_os = "android", test))]
pub(super) enum CatalogNodeObservation {
    Primary {
        changed: bool,
        rows: Option<Vec<Session>>,
    },
    Peer {
        peer: Peer,
        rows: Option<Vec<Session>>,
        unreachable: bool,
    },
}

pub(super) trait CatalogCoordinator {
    fn refresh(
        &mut self,
        state: &mut CatalogState,
        target: CatalogTarget,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect>;

    fn tick(
        &mut self,
        state: &mut CatalogState,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect>;

    fn drain(
        &mut self,
        _state: &mut CatalogState,
        _interest: CatalogInterest<'_>,
    ) -> Vec<CatalogEffect> {
        Vec::new()
    }
}

/// A disconnected SSH workspace has no local or remote catalog to poll.
#[cfg(any(test, not(target_os = "android")))]
pub(super) struct DisconnectedCatalog;

#[cfg(any(test, not(target_os = "android")))]
impl CatalogCoordinator for DisconnectedCatalog {
    fn refresh(
        &mut self,
        _state: &mut CatalogState,
        _target: CatalogTarget,
        _interest: CatalogInterest<'_>,
        _now: Instant,
    ) -> Vec<CatalogEffect> {
        Vec::new()
    }

    fn tick(
        &mut self,
        _state: &mut CatalogState,
        _interest: CatalogInterest<'_>,
        _now: Instant,
    ) -> Vec<CatalogEffect> {
        Vec::new()
    }
}

#[cfg(any(test, not(target_os = "android")))]
pub(super) struct SplitCatalog<T>(pub(super) T);

#[cfg(any(test, not(target_os = "android")))]
impl<T: SessionCatalogSource + Clone + 'static> CatalogCoordinator for SplitCatalog<T> {
    fn refresh(
        &mut self,
        state: &mut CatalogState,
        target: CatalogTarget,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect> {
        match target {
            CatalogTarget::Sessions => {
                state.refresh_sessions(&self.0);
                vec![CatalogEffect::InvalidatePreview]
            }
            CatalogTarget::SessionsSoon => {
                state.session_cadence.request_now();
                Vec::new()
            }
            CatalogTarget::Nodes => {
                let effect = if interest
                    .selected_peer
                    .is_some_and(|fp| !peer_is_unique(&state.peers, fp))
                {
                    CatalogEffect::ClearSelection
                } else {
                    CatalogEffect::InvalidatePreview
                };
                state.refresh_nodes(&self.0, now);
                vec![effect]
            }
            CatalogTarget::Peer(peer) => {
                state.queue_peer_refresh(&self.0, peer, true);
                Vec::new()
            }
        }
    }

    fn tick(
        &mut self,
        state: &mut CatalogState,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect> {
        if state.node_cadence.take(now, DIRECTORY_PERIOD, false) {
            if let Some(ticket) = state.node_refresh.start_now() {
                state.load_nodes(&self.0, ticket);
            }
        }
        if state.session_cadence.take(now, SESSION_PERIOD, false) {
            if let Some(ticket) = state.session_refresh.start_now() {
                state.load_sessions(&self.0, ticket);
            }
        }
        if state.peer_cadence.take(now, SESSION_PERIOD, false) {
            state.refresh_peer_rows(&self.0, interest);
        }
        Vec::new()
    }

    fn drain(
        &mut self,
        state: &mut CatalogState,
        interest: CatalogInterest<'_>,
    ) -> Vec<CatalogEffect> {
        state.drain_split(&self.0, interest)
    }
}

#[cfg(any(test, not(target_os = "android")))]
type PeerJob = (RefreshTicket, String);
#[cfg(any(test, not(target_os = "android")))]
type RemoteResult = (PeerJob, Result<Vec<Session>, String>);

#[derive(Default)]
pub(super) struct PeerSessions {
    pub(super) rows: ObservedCatalog<Session>,
    pub(super) loading: bool,
    pub(super) refresh: RefreshLane,
    pub(super) status: PeerStatus,
}

impl PeerSessions {
    #[cfg(any(test, not(target_os = "android")))]
    fn mark_stale(&mut self) {
        self.rows.mark_stale();
        if self.status.state == Reachability::Reachable {
            self.status.state = Reachability::Connecting;
        }
    }

    pub(super) fn rows_are_current(&self) -> bool {
        self.rows
            .freshness_at(Instant::now(), Some(SystemTime::now()), REMOTE_RETENTION)
            == SnapshotFreshness::Fresh
    }

    pub(super) fn observe_rows<Error>(
        &mut self,
        result: Result<Vec<Session>, Error>,
    ) -> Result<(), Error> {
        let wall_now = SystemTime::now();
        self.rows.observe_at(result, Instant::now(), wall_now)?;
        self.status.last_updated_at = Some(wall_now);
        Ok(())
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn observe(&mut self, result: Result<Vec<Session>, String>) -> Result<(), String> {
        let result = self.observe_rows(result);
        if result.is_ok() {
            self.status.state = Reachability::Reachable;
        } else {
            self.status.state = if self.status.last_updated_at.is_some() {
                Reachability::Connecting
            } else {
                Reachability::Offline
            };
        }
        result
    }
}

pub(super) struct CatalogState {
    pub(super) sessions: CatalogSnapshot<Session>,
    pub(super) loading: bool,
    #[cfg(any(test, not(target_os = "android")))]
    pub(super) session_refresh: RefreshLane,
    #[cfg(any(test, not(target_os = "android")))]
    pub(super) sender: mpsc::Sender<(RefreshTicket, Result<Vec<Session>, String>)>,
    #[cfg(any(test, not(target_os = "android")))]
    results: mpsc::Receiver<(RefreshTicket, Result<Vec<Session>, String>)>,
    pub(super) peers: Vec<Peer>,
    pub(super) primary_fingerprint: Option<String>,
    pub(super) primary_alias: Option<String>,
    paired: bool,
    pub(super) nodes_loading: bool,
    pub(super) nodes_error: bool,
    #[cfg(any(test, not(target_os = "android")))]
    pub(super) node_refresh: RefreshLane,
    #[cfg(any(test, not(target_os = "android")))]
    pub(super) nodes_sender: mpsc::Sender<(RefreshTicket, Result<CatalogDirectory, String>)>,
    #[cfg(any(test, not(target_os = "android")))]
    nodes_results: mpsc::Receiver<(RefreshTicket, Result<CatalogDirectory, String>)>,
    pub(super) remote_sessions: HashMap<String, PeerSessions>,
    #[cfg(any(test, not(target_os = "android")))]
    remote_active: Option<PeerJob>,
    #[cfg(any(test, not(target_os = "android")))]
    remote_pending: VecDeque<PeerJob>,
    #[cfg(any(test, not(target_os = "android")))]
    pub(super) remote_sender: mpsc::Sender<RemoteResult>,
    #[cfg(any(test, not(target_os = "android")))]
    remote_results: mpsc::Receiver<RemoteResult>,
    #[cfg(any(test, not(target_os = "android")))]
    node_cadence: RefreshCadence<Instant>,
    #[cfg(any(test, not(target_os = "android")))]
    peer_cadence: RefreshCadence<Instant>,
    #[cfg(any(test, not(target_os = "android")))]
    session_cadence: RefreshCadence<Instant>,
}

impl CatalogState {
    pub(super) fn new() -> Self {
        #[cfg(any(test, not(target_os = "android")))]
        let (sender, results) = mpsc::channel();
        #[cfg(any(test, not(target_os = "android")))]
        let (nodes_sender, nodes_results) = mpsc::channel();
        #[cfg(any(test, not(target_os = "android")))]
        let (remote_sender, remote_results) = mpsc::channel();
        Self {
            sessions: Default::default(),
            loading: false,
            #[cfg(any(test, not(target_os = "android")))]
            session_refresh: RefreshLane::default(),
            #[cfg(any(test, not(target_os = "android")))]
            sender,
            #[cfg(any(test, not(target_os = "android")))]
            results,
            peers: vec![],
            primary_fingerprint: None,
            primary_alias: None,
            paired: false,
            nodes_loading: false,
            nodes_error: false,
            #[cfg(any(test, not(target_os = "android")))]
            node_refresh: RefreshLane::default(),
            #[cfg(any(test, not(target_os = "android")))]
            nodes_sender,
            #[cfg(any(test, not(target_os = "android")))]
            nodes_results,
            remote_sessions: HashMap::new(),
            #[cfg(any(test, not(target_os = "android")))]
            remote_active: None,
            #[cfg(any(test, not(target_os = "android")))]
            remote_pending: VecDeque::new(),
            #[cfg(any(test, not(target_os = "android")))]
            remote_sender,
            #[cfg(any(test, not(target_os = "android")))]
            remote_results,
            #[cfg(any(test, not(target_os = "android")))]
            node_cadence: RefreshCadence::new(Instant::now()),
            #[cfg(any(test, not(target_os = "android")))]
            peer_cadence: RefreshCadence::new(Instant::now()),
            #[cfg(any(test, not(target_os = "android")))]
            session_cadence: RefreshCadence::new(Instant::now()),
        }
    }

    #[cfg(any(target_os = "ios", target_os = "android", test))]
    pub(super) fn apply_batch(&mut self, batch: CatalogBatch) -> Vec<CatalogEffect> {
        self.paired = true;
        let mut effects = Vec::new();
        let previous_peers = std::mem::take(&mut self.peers);
        let mut previous_sessions = std::mem::take(&mut self.remote_sessions);
        self.sessions.mark_stale();
        self.loading = false;
        self.primary_fingerprint = batch.primary_fingerprint;
        for observation in batch.nodes {
            match observation {
                CatalogNodeObservation::Primary { changed, rows } => {
                    if changed && rows.is_none() {
                        self.sessions.presentation_rows_mut().clear();
                    }
                    let _ = self.sessions.observe(rows.ok_or(()));
                }
                CatalogNodeObservation::Peer {
                    peer,
                    rows,
                    unreachable,
                } => {
                    let fingerprint = &peer.fingerprint;
                    if !previous_peers
                        .iter()
                        .any(|peer| &peer.fingerprint == fingerprint)
                    {
                        effects.push(CatalogEffect::ExpandPeer(fingerprint.clone()));
                    }
                    let mut remote = previous_sessions.remove(fingerprint).unwrap_or_default();
                    if remote.observe_rows(rows.ok_or(())).is_ok() {
                        remote.status.state = Reachability::Reachable;
                    } else if unreachable || remote.status.state == Reachability::Unknown {
                        remote.status.state = Reachability::Offline;
                    }
                    self.remote_sessions.insert(fingerprint.clone(), remote);
                    self.peers.push(peer);
                }
            }
        }
        effects.push(CatalogEffect::ReconcileSelection);
        effects
    }

    #[cfg(any(target_os = "ios", target_os = "android", test))]
    pub(super) fn batch_failed(&mut self, suspend_input: bool) -> CatalogEffect {
        self.sessions.mark_stale();
        for peer in self.remote_sessions.values_mut() {
            peer.rows.mark_stale();
        }
        if suspend_input {
            CatalogEffect::SuspendInput
        } else {
            CatalogEffect::ReconcileSelection
        }
    }

    pub(super) fn mouse_tracking(&self, selection: &Selection) -> bool {
        self.current_session(selection)
            .is_some_and(|row| row.mouse_tracking)
    }

    pub(super) fn current_session(&self, selection: &Selection) -> Option<&Session> {
        let SelectedSession::Current(index) = self.selection_state(selection) else {
            return None;
        };
        match self.tree_peer(selection) {
            Some(peer) => self.remote_sessions.get(peer)?.rows.get(index),
            None => self.sessions.get(index),
        }
    }

    pub(super) fn recovered_session(
        &self,
        old: &Selection,
        id: &str,
    ) -> Option<(Option<String>, Session)> {
        let peer = self.tree_peer(old);
        let rows = match peer {
            Some(peer) => self.remote_sessions.get(peer)?.rows.rows(),
            None => self.sessions.rows(),
        };
        let row = rows
            .iter()
            .find(|row| row.recovery_id.as_deref() == Some(id) && row.name == old.name)?;
        let instance = row.instance_id.as_ref()?;
        let replacement =
            self.bind_selection(peer.map(str::to_owned), row.name.clone(), instance.clone())?;
        if replacement.peer != old.peer || instance == &old.instance {
            return None;
        }
        self.current_session(&replacement)
            .map(|current| (peer.map(str::to_owned), current.clone()))
    }

    pub(super) fn bind_selection(
        &self,
        tree_peer: Option<String>,
        name: String,
        instance: String,
    ) -> Option<Selection> {
        let peer = match self.bind_node(tree_peer.as_deref())? {
            NodeTarget::Primary => None,
            NodeTarget::Peer(peer) => Some(peer),
        };
        Some(Selection {
            peer,
            name,
            instance,
        })
    }

    /// Bind a tree address to a stable workspace destination.
    pub(super) fn bind_node(&self, tree_peer: Option<&str>) -> Option<NodeTarget> {
        let peer = match tree_peer {
            None if self.paired => Some(self.primary_fingerprint.as_deref()?),
            peer => peer,
        };
        Some(NodeTarget::from_peer(peer))
    }

    /// Project the pinned node onto the tree, which shows the gateway at the root.
    pub(super) fn tree_peer<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        let peer = selection.peer.as_deref();
        if self.paired && peer == self.primary_fingerprint.as_deref() {
            None
        } else {
            peer
        }
    }

    pub(super) fn selection_state(&self, s: &Selection) -> SelectedSession {
        let tree_peer = self.tree_peer(s);
        match (self.paired, s.peer.as_deref(), tree_peer) {
            (true, None, _) => SelectedSession::Stale,
            (true, Some(node), None) if self.peers.iter().any(|peer| peer.fingerprint == node) => {
                SelectedSession::Stale
            }
            _ => self.observed_session(tree_peer, &s.name, &s.instance),
        }
    }

    pub(super) fn observed_session(
        &self,
        peer: Option<&str>,
        name: &str,
        instance: &str,
    ) -> SelectedSession {
        let (rows, fresh) = if let Some(fp) = peer {
            let Some(sessions) = self.remote_sessions.get(fp) else {
                return SelectedSession::Stale;
            };
            (
                sessions.rows.rows(),
                self.peer_current(fp) && sessions.rows_are_current(),
            )
        } else {
            (
                self.sessions.rows(),
                !self.loading && self.sessions.is_current(),
            )
        };
        observe_selection(
            if fresh {
                SnapshotFreshness::Fresh
            } else {
                SnapshotFreshness::Stale
            },
            rows.iter().map(|row| {
                (
                    row.name.as_str(),
                    row.instance_id.as_deref(),
                    SessionAvailability::from_flags(row.alive, row.unavailable),
                )
            }),
            name,
            Some(instance),
        )
    }

    pub(super) fn remote_leader_label<'a>(
        &'a self,
        source_peer: Option<&str>,
        relation: &RemoteTeamLeader,
        primary_label: &'a str,
    ) -> Option<&'a str> {
        if self.nodes_loading || self.nodes_error {
            return None;
        }
        let primary = self.primary_fingerprint.as_deref();
        let primary_source = primary.map(|node| (node, None));
        let peers = self
            .peers
            .iter()
            .map(|peer| (peer.fingerprint.as_str(), Some(peer)));
        let leader_node = remote_leader_source(
            relation,
            source_peer.or(primary)?,
            primary_source.into_iter().chain(peers),
            |peer, name, instance| {
                let target = peer.map(|peer| peer.fingerprint.as_str());
                if target.is_some_and(|fp| {
                    !self
                        .peer_status(fp)
                        .is_some_and(|status| status.state == Reachability::Reachable)
                }) {
                    return SelectedSession::Stale;
                }
                self.observed_session(target, name, instance)
            },
        )?;
        Some(leader_node.map_or(primary_label, |peer| peer.label.as_str()))
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn invalidate_peer_rows(&mut self) {
        self.remote_pending.clear();
        for sessions in self.remote_sessions.values_mut() {
            sessions.loading = false;
            sessions.mark_stale();
            sessions.refresh.invalidate();
        }
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn refresh_nodes(
        &mut self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        now: Instant,
    ) {
        self.invalidate_peer_rows();
        self.node_cadence.take(now, DIRECTORY_PERIOD, true);
        self.node_refresh.request();
        self.nodes_loading = true;
        self.launch_nodes(catalog);
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn launch_nodes(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        if let Some(ticket) = self.node_refresh.start() {
            self.load_nodes(catalog, ticket);
        }
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn load_nodes(
        &self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        ticket: RefreshTicket,
    ) {
        let sender = self.nodes_sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.directory();
            let _ = sender.send((ticket, result));
        });
    }

    pub(super) fn peer_current(&self, fingerprint: &str) -> bool {
        !self.nodes_loading && !self.nodes_error && peer_is_unique(&self.peers, fingerprint)
    }

    pub(super) fn peer_status(&self, fingerprint: &str) -> Option<PeerStatus> {
        let peer = self.remote_sessions.get(fingerprint)?;
        let mut status = peer.status;
        if status.state == Reachability::Reachable && !peer.rows_are_current() {
            status.state = Reachability::Connecting;
        } else if status.state == Reachability::Connecting
            && status
                .last_updated_at
                .and_then(|last| SystemTime::now().duration_since(last).ok())
                .is_some_and(|age| age >= REMOTE_RETENTION)
        {
            status.state = Reachability::Offline;
        }
        Some(status)
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn refresh_peer_rows(
        &mut self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        interest: CatalogInterest<'_>,
    ) {
        let mut peers: Vec<_> = self
            .peers
            .iter()
            .filter(|peer| peer.admitted)
            .map(|peer| peer.fingerprint.clone())
            .collect();
        peers.sort_by_key(|fp| !interest.includes(fp));
        for fp in peers {
            self.queue_peer_refresh(catalog, fp, false);
        }
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn queue_peer_refresh(
        &mut self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        fp: String,
        foreground: bool,
    ) {
        if !self.peer_current(&fp) {
            return;
        }
        let sessions = self.remote_sessions.entry(fp.clone()).or_default();
        if !foreground
            && (sessions.refresh.active().is_some()
                || self.remote_pending.iter().any(|(_, queued)| queued == &fp))
        {
            return;
        }
        sessions.loading |= foreground;
        let ticket = sessions.refresh.request();
        self.remote_pending.retain(|(_, queued)| queued != &fp);
        if foreground {
            self.remote_pending.push_front((ticket, fp));
        } else {
            self.remote_pending.push_back((ticket, fp));
        }
        self.launch_peer(catalog);
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn take_peer_job(&mut self) -> Option<PeerJob> {
        if self.remote_active.is_some() {
            return None;
        }
        while let Some(job) = self.remote_pending.pop_front() {
            let (ticket, fp) = &job;
            let admitted = self.peer_current(fp);
            let Some(sessions) = self.remote_sessions.get_mut(fp) else {
                continue;
            };
            if !admitted {
                sessions.refresh.invalidate();
                sessions.loading = false;
            } else if sessions.refresh.latest() == Some(*ticket)
                && sessions.refresh.start() == Some(*ticket)
            {
                self.remote_active = Some(job.clone());
                return Some(job);
            }
        }
        None
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn launch_peer(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        let Some(job) = self.take_peer_job() else {
            return;
        };
        let sender = self.remote_sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.peer_sessions(&job.1);
            let _ = sender.send((job, result));
        });
    }
    #[cfg(any(test, not(target_os = "android")))]
    fn refresh_sessions(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        self.session_refresh.request();
        self.loading = true;
        self.launch(catalog);
    }
    #[cfg(any(test, not(target_os = "android")))]
    fn launch(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        if let Some(ticket) = self.session_refresh.start() {
            self.load_sessions(catalog, ticket);
        }
    }
    #[cfg(any(test, not(target_os = "android")))]
    fn load_sessions(
        &self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        ticket: RefreshTicket,
    ) {
        let sender = self.sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.sessions();
            let _ = sender.send((ticket, result));
        });
    }
    #[cfg(test)]
    pub(super) fn pause_peer_worker(&mut self) -> PeerJob {
        let placeholder = self.remote_active.get_or_insert_with(|| {
            let ticket = RefreshLane::default().start_now().unwrap();
            (ticket, "fixture-worker".into())
        });
        placeholder.clone()
    }
    #[cfg(test)]
    pub(super) fn start_test_peer_job(&mut self) -> PeerJob {
        self.remote_active = None;
        self.take_peer_job().unwrap()
    }
    #[cfg(test)]
    pub(super) fn peer_work_is_idle(&self) -> bool {
        self.remote_active.is_none() && self.remote_pending.is_empty()
    }
    #[cfg(any(test, not(target_os = "android")))]
    fn drain_split(
        &mut self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        interest: CatalogInterest<'_>,
    ) -> Vec<CatalogEffect> {
        let mut effects = Vec::new();
        while let Ok((ticket, result)) = self.results.try_recv() {
            if self.session_refresh.complete(ticket) {
                self.loading = false;
                if self
                    .sessions
                    .observe(result)
                    .is_err_and(|error| error == STALE_HELPER)
                {
                    effects.push(CatalogEffect::StaleHelper);
                }
                if interest.selected_peer.is_none() {
                    effects.push(CatalogEffect::ReconcileSelection);
                }
            }
            self.launch(catalog);
        }
        while let Ok((ticket, result)) = self.nodes_results.try_recv() {
            if self.node_refresh.complete(ticket) {
                let was_unavailable = self.nodes_loading || self.nodes_error;
                self.nodes_loading = false;
                match result {
                    Ok(CatalogDirectory {
                        primary_alias,
                        primary_fingerprint,
                        peers,
                    }) => {
                        self.primary_alias = primary_alias;
                        self.primary_fingerprint = primary_fingerprint;
                        let new_member = peers.iter().any(|peer| {
                            peer.admitted && !peer_is_unique(&self.peers, &peer.fingerprint)
                        });
                        self.peers = peers;
                        self.nodes_error = false;
                        if interest
                            .selected_peer
                            .is_some_and(|fp| !peer_is_unique(&self.peers, fp))
                        {
                            effects.push(CatalogEffect::ClearSelection);
                        }
                        effects.push(CatalogEffect::PruneExpanded);
                        let peers = &self.peers;
                        self.remote_sessions
                            .retain(|fp, _| peer_is_unique(peers, fp));
                        if was_unavailable || new_member {
                            self.peer_cadence.request_now();
                        }
                    }
                    Err(error) => {
                        if error == STALE_HELPER {
                            effects.push(CatalogEffect::StaleHelper);
                        }
                        self.nodes_error = true;
                        self.invalidate_peer_rows();
                        if interest.selected_peer.is_some() {
                            effects.push(CatalogEffect::ReconcileSelection);
                        }
                    }
                }
            }
            self.launch_nodes(catalog);
        }
        while let Ok((job, result)) = self.remote_results.try_recv() {
            if self.remote_active.as_ref() != Some(&job) {
                continue;
            }
            self.remote_active = None;
            let (ticket, fp) = job;
            let admitted = self.peer_current(&fp);
            if let Some(sessions) = self.remote_sessions.get_mut(&fp) {
                let accepted = sessions.refresh.complete(ticket);
                if accepted && admitted {
                    sessions.loading = false;
                    if sessions
                        .observe(result)
                        .is_err_and(|error| error == STALE_HELPER)
                    {
                        effects.push(CatalogEffect::StaleHelper);
                    }
                    if interest.selected_peer == Some(fp.as_str()) {
                        effects.push(CatalogEffect::ReconcileSelection);
                    }
                }
            }
            self.launch_peer(catalog);
        }
        effects
    }
}

#[cfg(any(test, not(target_os = "android")))]
impl SessionCatalogSource for SshWorkspace {
    fn sessions(&self) -> Result<Vec<Session>, String> {
        SshWorkspace::sessions(self)
    }

    fn directory(&self) -> Result<CatalogDirectory, String> {
        Ok(CatalogDirectory {
            primary_alias: None,
            primary_fingerprint: self.source_node().map(str::to_owned),
            peers: self.peers()?,
        })
    }

    fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String> {
        SshWorkspace::peer_sessions(self, peer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_tree_root_binds_to_the_observed_node() {
        let mut catalog = CatalogState::new();
        assert!(matches!(catalog.bind_node(None), Some(NodeTarget::Primary)));

        catalog.apply_batch(CatalogBatch {
            primary_fingerprint: None,
            nodes: vec![],
        });
        assert!(catalog.bind_node(None).is_none());

        catalog.apply_batch(CatalogBatch {
            primary_fingerprint: Some("first".into()),
            nodes: vec![],
        });
        let selected = catalog.bind_node(None);
        catalog.apply_batch(CatalogBatch {
            primary_fingerprint: Some("second".into()),
            nodes: vec![],
        });
        assert!(matches!(selected, Some(NodeTarget::Peer(node)) if node == "first"));
        assert!(
            matches!(catalog.bind_node(None), Some(NodeTarget::Peer(node)) if node == "second")
        );
    }

    #[test]
    fn recovery_follows_only_the_same_logical_session_on_the_pinned_node() {
        let mut catalog = CatalogState::new();
        catalog.apply_batch(CatalogBatch {
            primary_fingerprint: Some("original".into()),
            nodes: vec![CatalogNodeObservation::Primary {
                changed: false,
                rows: Some(vec![Session {
                    name: "agent".into(),
                    recovery_id: Some("other".into()),
                    instance_id: Some("replacement".into()),
                    alive: true,
                    unavailable: false,
                    mouse_tracking: false,
                    decoration: None,
                    leader: None,
                    remote_leader: None,
                }]),
            }],
        });
        let old = catalog
            .bind_selection(None, "agent".into(), "old".into())
            .unwrap();
        assert!(catalog.recovered_session(&old, "stable").is_none());
        catalog.apply_batch(CatalogBatch {
            primary_fingerprint: Some("original".into()),
            nodes: vec![CatalogNodeObservation::Primary {
                changed: false,
                rows: Some(
                    catalog
                        .sessions
                        .rows()
                        .iter()
                        .cloned()
                        .map(|mut row| {
                            row.recovery_id = Some("stable".into());
                            row
                        })
                        .collect(),
                ),
            }],
        });
        assert_eq!(
            catalog
                .recovered_session(&old, "stable")
                .unwrap()
                .1
                .instance_id
                .as_deref(),
            Some("replacement"),
        );
        catalog.primary_fingerprint = Some("another".into());
        assert!(catalog.recovered_session(&old, "stable").is_none());
    }

    #[test]
    fn remote_leader_uses_only_current_unique_instances_on_the_claimed_node() {
        use remuda_core::session::registry::TeamLeader;
        const PRIMARY: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        const PEER: &str = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";
        let row = |instance: &str| Session {
            recovery_id: None,
            name: "leader".into(),
            instance_id: Some(instance.into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        };
        let relation = |target: &str| RemoteTeamLeader {
            node_fingerprint: target.into(),
            leader: TeamLeader {
                name: "leader".into(),
                instance_id: "current".into(),
            },
        };
        let mut state = CatalogState::new();
        state.primary_fingerprint = Some(PRIMARY.into());
        state.peers = vec![Peer {
            fingerprint: PEER.into(),
            label: "Peer".into(),
            admitted: true,
        }];
        state.sessions.replace(vec![row("current")]);
        state
            .remote_sessions
            .entry(PEER.into())
            .or_default()
            .observe(Ok(vec![row("current")]))
            .unwrap();

        assert_eq!(
            state.remote_leader_label(None, &relation(PEER), "Primary"),
            Some("Peer")
        );
        assert_eq!(
            state.remote_leader_label(Some(PEER), &relation(PRIMARY), "Primary"),
            Some("Primary")
        );
        assert_eq!(
            state.remote_leader_label(Some(PEER), &relation(PEER), "Primary"),
            None
        );
        let remote = state.remote_sessions.get_mut(PEER).unwrap();
        remote
            .observe(Ok(vec![row("current"), row("restarted")]))
            .unwrap();
        assert_eq!(
            state.remote_leader_label(None, &relation(PEER), "Primary"),
            None
        );
        state
            .remote_sessions
            .get_mut(PEER)
            .unwrap()
            .observe(Ok(vec![row("restarted")]))
            .unwrap();
        assert_eq!(
            state.remote_leader_label(None, &relation(PEER), "Primary"),
            None
        );

        let remote = state.remote_sessions.get_mut(PEER).unwrap();
        remote.observe(Ok(vec![row("current")])).unwrap();
        remote.rows.mark_stale();
        assert_eq!(
            state.remote_leader_label(None, &relation(PEER), "Primary"),
            None
        );

        let remote = state.remote_sessions.get_mut(PEER).unwrap();
        remote.rows.replace_at(
            vec![row("current")],
            Instant::now(),
            SystemTime::now() - REMOTE_RETENTION,
        );
        assert_eq!(
            state.remote_leader_label(None, &relation(PEER), "Primary"),
            None
        );

        state
            .remote_sessions
            .get_mut(PEER)
            .unwrap()
            .observe(Ok(vec![row("current")]))
            .unwrap();
        state.peers[0].admitted = false;
        assert_eq!(
            state.remote_leader_label(None, &relation(PEER), "Primary"),
            None
        );
    }

    #[test]
    fn periodic_catalog_discovers_new_peers_and_revokes_old_authority() {
        use crate::workspace::catalog::reachability::Reachability;
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct Catalog {
            members: Arc<Mutex<Vec<Peer>>>,
            listed: Arc<Mutex<Vec<String>>>,
        }

        impl SessionCatalogSource for Catalog {
            fn sessions(&self) -> Result<Vec<Session>, String> {
                Ok(Vec::new())
            }

            fn directory(&self) -> Result<CatalogDirectory, String> {
                Ok(CatalogDirectory {
                    peers: self.members.lock().unwrap().clone(),
                    ..Default::default()
                })
            }

            fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String> {
                self.listed.lock().unwrap().push(peer.into());
                Ok(if peer == "old" {
                    vec![session()]
                } else {
                    Vec::new()
                })
            }
        }

        fn peer(fingerprint: &str) -> Peer {
            Peer {
                fingerprint: fingerprint.into(),
                label: fingerprint.into(),
                admitted: true,
            }
        }

        fn session() -> Session {
            Session {
                recovery_id: None,
                name: "proof".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            }
        }

        let fixture = Catalog {
            members: Arc::new(Mutex::new(vec![peer("old"), peer("new")])),
            listed: Default::default(),
        };
        let mut coordinator = SplitCatalog(fixture.clone());
        let mut state = CatalogState::new();
        state.peers = vec![peer("old")];
        let selection = Selection {
            peer: Some("old".into()),
            name: "proof".into(),
            instance: "instance".into(),
        };
        state
            .remote_sessions
            .entry("old".into())
            .or_default()
            .observe(Ok(vec![session()]))
            .unwrap();
        let expanded = HashSet::new();
        let interest = CatalogInterest::new(Some(&selection), &expanded);
        let now = Instant::now() + DIRECTORY_PERIOD;
        coordinator.tick(&mut state, interest, now);
        assert!(
            state.node_refresh.active().is_some(),
            "periodic tick must request the directory without user interaction"
        );
        assert!(matches!(
            state.selection_state(&selection),
            SelectedSession::Current(_)
        ));

        let deadline = Instant::now() + Duration::from_secs(2);
        while !state.peer_current("new") {
            coordinator.drain(&mut state, interest);
            assert!(Instant::now() < deadline, "new member never appeared");
            std::thread::yield_now();
        }
        coordinator.tick(&mut state, interest, now);
        while !state.peer_status("new").is_some_and(|status| {
            status.state == Reachability::Reachable && status.last_updated_at.is_some()
        }) {
            coordinator.drain(&mut state, interest);
            assert!(
                Instant::now() < deadline,
                "one peer List must update reachability for collapsed peers"
            );
            std::thread::yield_now();
        }
        assert!(state.remote_sessions["new"].rows.is_current());

        // An unchanged directory refresh must preserve live authority and
        // must not issue a second peer List independently of its cadence.
        coordinator.tick(&mut state, interest, now + DIRECTORY_PERIOD);
        while state.node_refresh.active().is_some() {
            coordinator.drain(&mut state, interest);
            assert!(
                Instant::now() < deadline,
                "unchanged directory was not observed"
            );
            std::thread::yield_now();
        }
        assert!(matches!(
            state.selection_state(&selection),
            SelectedSession::Current(_)
        ));
        assert_eq!(&*fixture.listed.lock().unwrap(), &["old", "new"]);

        *fixture.members.lock().unwrap() = vec![peer("new")];
        coordinator.tick(&mut state, interest, now + DIRECTORY_PERIOD * 2);
        let mut cleared_selection = false;
        while state.peer_current("old") {
            cleared_selection |= coordinator
                .drain(&mut state, interest)
                .iter()
                .any(|effect| matches!(effect, CatalogEffect::ClearSelection));
            assert!(Instant::now() < deadline, "revoked member stayed current");
            std::thread::yield_now();
        }
        assert!(cleared_selection);
        assert!(!state.remote_sessions.contains_key("old"));
        assert_eq!(state.selection_state(&selection), SelectedSession::Stale);
        assert!(state.remote_sessions["new"].rows.is_current());
    }

    #[test]
    fn workspace_catalog_policy_drives_refresh_and_tick_without_a_view() {
        let mut coordinator = SplitCatalog(super::worker::WorkerCatalog);
        let mut state = CatalogState::new();
        // An outstanding load leaves the new generation queued and prevents
        // this state-machine test from spawning another worker.
        let active = state.session_refresh.start_now().unwrap();
        let expanded = HashSet::new();
        let interest = CatalogInterest::new(None, &expanded);
        let now = Instant::now();
        let effects = coordinator.refresh(&mut state, CatalogTarget::Sessions, interest, now);
        assert!(matches!(
            effects.as_slice(),
            [CatalogEffect::InvalidatePreview]
        ));
        assert!(state.loading);
        let queued = state.session_refresh.latest().unwrap();
        assert_ne!(active, queued);
        assert_eq!(state.session_refresh.active(), Some(active));

        coordinator.refresh(&mut state, CatalogTarget::SessionsSoon, interest, now);
        coordinator.tick(&mut state, interest, now);
        assert_eq!(
            state.session_cadence.next(Duration::from_secs(5)),
            Some(now + Duration::from_secs(5))
        );
        assert_eq!(state.session_refresh.latest(), Some(queued));
    }
}
