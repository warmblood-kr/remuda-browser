//! Cluster tree for local sessions and read-only remote snapshots. Kept
//! separate from the herd TUI so its navigation cannot change that workflow.

use crate::cluster::operator::browser::DocumentRequest;
use crate::connection::local::RawMode;
use crate::terminal::input::{
    paste_input, to_bytes, unsupported_request_reason, BracketedPasteCapture,
};
use crate::terminal::output::{render_preview_row, visible_width};
use crate::workspace::catalog::remote::{
    RemoteInputTransport, RemoteNodeSnapshot, RemoteSelection as RemotePollSelection,
    RemoteSessionSnapshot, RemoteSnapshot, RemoteSource, RemoteState,
};
use crate::workspace::tui::{attention, conversation, documents as tui_documents};
use close_request::confirmed_close;
use composer::{ComposerAction, LineComposer};
use confirm::{Confirmation, Decision};
use ended::EndedState;
use queue::{InputQueue, PendingBatch, QueueEvent, QueueState};
use remote_calls::{RemoteCall, RemoteDispatcher, RemotePort};
use remuda_core::clock::Clock;
use remuda_core::protocol::{Request, Response, INVALID_REMOTE_REQUEST};
use remuda_core::session::agent::StyledCell;
use remuda_core::session::identity::{
    observe_summary_selection, reconcile_selection, SelectedSession, SnapshotFreshness,
};
use remuda_core::session::registry::{RemoteTeamLeader, SessionSummary};
use remuda_core::workspace::catalog::{remote_leader_source, CatalogSnapshot, Selection};
use remuda_core::workspace::refresh::{RefreshCadence, RefreshLane, RefreshTicket};
use remuda_core::workspace::session_view::{SessionView, ViewEntry};
use sender::InputSender;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

type QueueIdentity = queue::BatchIdentity;

fn session_row_index(
    sessions: &[SessionSummary],
    name: &str,
    instance: Option<&str>,
) -> Option<usize> {
    reconcile_selection(
        sessions
            .iter()
            .map(|row| (row.name.as_str(), row.instance_id.as_deref())),
        Some(name),
        instance,
    )
    .index
}

pub mod close_request;
/// Below this many columns there is no room for two panes: the tree stacks above the pane.
const SPLIT_MIN_COLS: usize = 60;
const UI_REQUEST_TIMEOUT: Duration = Duration::from_millis(250);

/// The local rendered list is fetched at the tree's maximum display width; the
/// painter validates and fits it again at the width actually available.
const LOCAL_VIEW_WIDTH: u16 = 48;
const LOCAL_VIEW_TTL: Duration = Duration::from_secs(30);
/// At most one synchronous local view request per second; the daemon `List`
/// still runs every loop, so a stalled node does not get a second timeout.
const LOCAL_VIEW_REFRESH: Duration = Duration::from_secs(1);

/// Remote rendered views are display-only. A failed view keeps the last one
/// while its rows match the retained list; the node's retention window, not a
/// separate TTL, expires it, and a fresh success replaces it.
const REMOTE_VIEW_WIDTH: u16 = 48;
const REMOTE_VIEW_REFRESH: Duration = Duration::from_secs(2);
const REMOTE_VIEW_RETRY_BASE: Duration = Duration::from_secs(1);
const REMOTE_VIEW_RETRY_MAX: Duration = Duration::from_secs(30);
const REMOTE_VIEW_UNSUPPORTED_BACKOFF: Duration = Duration::from_secs(300);
/// `">    "` / `"     "` before every local row's rendered content.
const LOCAL_ROW_PREFIX_WIDTH: usize = 5;
/// Remote session rows share the local `">    "` prefix width.
const REMOTE_ROW_PREFIX_WIDTH: usize = LOCAL_ROW_PREFIX_WIDTH;
const REMOTE_KEYS_COALESCE_INTERVAL: Duration = Duration::from_millis(40);
const REMOTE_PASTE_FAILURE_NOTICE: &str =
    "remote input stopped after a failed chunk; remaining lines dropped";
const REMOTE_PARTIAL_INPUT_NOTICE: &str =
    "partial input may remain at the remote prompt; your new line would be appended to the leftover fragment and run with it — confirm sending again to send anyway";
// Retain the original public paths for existing TUI input users.
pub use crate::terminal::input::{composer, queue, sender};
pub mod confirm;
mod drive;
mod endpoint;
use endpoint::Endpoint;
pub mod ended;
pub mod remote_calls;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttentionSignals {
    pub stale: bool,
    pub ended: bool,
    pub pending_input: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Local,
    Reachable,
    Live,
    Ended,
}

pub fn matches_query(query: &str, name: &str) -> bool {
    name.to_lowercase().contains(&query.to_lowercase())
}

pub fn is_attention(signals: AttentionSignals) -> bool {
    signals.stale || signals.ended || signals.pending_input
}

pub fn render_badge(badge: Badge) -> &'static str {
    match badge {
        Badge::Local => "local",
        Badge::Reachable => "reachable",
        Badge::Live => "live",
        Badge::Ended => "ended",
    }
}

/// Status marker for a remote node.
pub fn status_glyph(state: RemoteState) -> char {
    match state {
        RemoteState::Reachable => '●',
        RemoteState::Stale => '?',
        RemoteState::Reconnecting => '~',
        RemoteState::Unreachable => 'x',
    }
}

/// Derive display age from the absolute collection timestamp. `now` is the
/// wall sample carried by the snapshot, so the row's age and its expiry agree.
fn last_updated_age(node: &RemoteNodeSnapshot, now: SystemTime) -> Option<Duration> {
    node.last_updated_age_at(now)
}

/// The status cell for a node row: the state glyph, plus how old the retained
/// list is when the node is not reachable. The age is what makes a stale row
/// honest instead of a live-looking row with a different glyph.
fn remote_node_status(node: &RemoteNodeSnapshot, now: SystemTime) -> String {
    let glyph = status_glyph(node.state);
    match (node.state, last_updated_age(node, now)) {
        (RemoteState::Stale, Some(age)) => format!("{glyph} {}s", age.as_secs()),
        (RemoteState::Unreachable, Some(age)) if node.expired => {
            format!("{glyph} {}s", age.as_secs())
        }
        _ => glyph.to_string(),
    }
}

/// Status marker for a session.
pub fn session_glyph(alive: bool) -> char {
    if alive {
        '●'
    } else {
        '-'
    }
}

/// A session that reports an error outranks its liveness in the one-cell column.
pub const ERROR_GLYPH: char = '!';

pub fn cluster_tree_has_sessions(
    local_sessions: &[SessionSummary],
    remote_snapshot: &RemoteSnapshot,
) -> bool {
    !local_sessions.is_empty()
        || remote_snapshot
            .nodes
            .iter()
            .any(|node| !node.sessions.is_empty())
}

pub struct ClusterUi {
    layout_hints: crate::workspace::presentation_policy::LayoutHints,
    file_link_hits: bool,
    node: String,
    local_targets: Vec<String>,
    local_fingerprint: Option<String>,
    sessions: CatalogSnapshot<SessionSummary>,
    catalog_refresh: RefreshLane,
    local_view: Option<LocalView>,
    local_view_requested_at: Option<Duration>,
    selected: usize,
    active: usize,
    expanded: bool,
    synced_at: Duration,
    snapshot_at: Option<Duration>,
    query: Option<String>,
    attention_only: bool,
    attention: attention::Attention,
    composer: LineComposer,
    keymap: crate::terminal::keybindings::Snapshot,
    composer_focused: bool,
    modes: crate::workspace::presentation_policy::ModeHistory,
    inbox_available: bool,
    composer_target: Option<(String, String)>,
    input_sender: InputSender,
    input_queue: InputQueue,
    uncertain_visible_since: std::cell::RefCell<HashMap<QueueIdentity, Duration>>,
    notice: Option<(String, Duration)>,
    input_notice: Option<(String, Duration)>,
    input_notice_target: Option<(Option<String>, String, String)>,
    input_delivery_target: Option<(Option<String>, String, String)>,
    pending_close: Option<PendingClose>,
    remote_close_confirmation: Option<RemoteCloseTarget>,
    confirmation: Confirmation,
    ended: Option<EndedState>,
    last_frame: Option<EndedState>,
    remote_snapshot: RemoteSnapshot,
    remote_views: HashMap<String, RemoteNodeView>,
    remote_expanded: HashSet<String>,
    remote_selected: Option<RemoteSelection>,
    local_node_selected: bool,
    node_status: crate::daemon::status::Status,
    remote_active: Option<RemoteSelection>,
    remote_keys_mode: Option<RemoteSelection>,
    remote_key_buffers: VecDeque<RemoteKeyBuffer>,
    // (registry fingerprint, display label, session name, wire name, instance id)
    remote_composer_target: Option<(String, String, String, String, String)>,
    partial_input_confirm_target: Option<(String, String, String, String)>,
    remote_input_enabled: bool,
    last_resize: Option<PaneResize>,
    resize_in_flight: bool,
    remote_input_in_flight: bool,
    remote_control_disabled: HashSet<String>,
    drive: Option<drive::Sidebar>,
    // `render` is &self, so the help mode keeps its state in cells.
    help_open: std::cell::Cell<bool>,
    help_scroll: std::cell::Cell<usize>,
}

struct PaneResize {
    attempt: ResizeAttempt,
    succeeded: bool,
    unsupported: bool,
    /// Failures in a row for this session; any size counts.
    failures: u32,
    retry_at: Duration,
}

/// One ResizeSession: the session it targets and the size it asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResizeAttempt {
    node: Option<String>,
    name: String,
    instance: String,
    size: remuda_core::Size,
}

impl ResizeAttempt {
    fn same_session(&self, other: &Self) -> bool {
        (&self.node, &self.name, &self.instance) == (&other.node, &other.name, &other.instance)
    }
}

const RESIZE_RETRY_BASE: Duration = Duration::from_secs(1);
const RESIZE_RETRY_MAX: Duration = Duration::from_secs(30);

fn resize_retry_delay(failures: u32) -> Duration {
    RESIZE_RETRY_BASE
        .saturating_mul(1 << failures.saturating_sub(1).min(5))
        .min(RESIZE_RETRY_MAX)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingClose {
    remote_target: Option<(String, String)>,
    name: String,
    display_name: String,
    instance_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteCloseTarget {
    registry_key: String,
    label: String,
    wire_name: String,
}

struct RemoteKeyBuffer {
    target: RemoteSelection,
    bytes: Vec<u8>,
    first_input_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RemoteSelection {
    Node(String),
    Session {
        node: String,
        /// Sanitized label for display only.
        name: String,
        /// Exact protocol name; the selection and all actions bind to this.
        wire_name: String,
        instance_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TreeSelection {
    LocalNode,
    LocalSession(usize),
    RemoteNode(String),
    RemoteSession {
        node: String,
        name: String,
        wire_name: String,
        instance_id: String,
    },
}

/// A ready-to-render tree row: prefix carries the selection/expander glyphs.
enum TreeRow {
    /// Today's name-only row, used when no validated local view is available.
    Plain {
        prefix: String,
        label: String,
        status: String,
        detail: Option<String>,
    },
    /// A row painted from the shared local renderer. The first line is the
    /// selectable row; later lines are its details.
    View {
        prefix: String,
        lines: Vec<String>,
        detail: Option<String>,
    },
}

/// One remote node's validated rendered list, with the exact wire identity
/// order the peer's own list used.
struct RemoteNodeView {
    view: SessionView,
    at: Duration,
    order: Vec<(String, String)>,
}

struct RemoteViewReply {
    node: String,
    ticket: RefreshTicket,
    requested_at: Duration,
    result: Option<SessionView>,
    unsupported: bool,
}

#[derive(Default)]
struct RemoteViewRefresh {
    lane: RefreshLane,
    retry_at: Option<Duration>,
    backoff: Option<Duration>,
}

/// One asynchronous `RenderedSessionList` request per expanded remote node.
/// Old peers are backed off instead of being retried every UI tick.
struct RemoteViewLoader {
    transport: Option<Arc<dyn RemoteInputTransport>>,
    replies: mpsc::Receiver<RemoteViewReply>,
    sender: mpsc::Sender<RemoteViewReply>,
    finished: Arc<AtomicU64>,
    refreshes: HashMap<String, RemoteViewRefresh>,
}

impl RemoteViewLoader {
    fn new(transport: Option<Arc<dyn RemoteInputTransport>>) -> Self {
        let (sender, replies) = mpsc::channel();
        Self {
            transport,
            replies,
            sender,
            finished: Arc::new(AtomicU64::new(0)),
            refreshes: HashMap::new(),
        }
    }

    fn finished(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.finished)
    }

    fn request(&mut self, node: &str, now: Duration) -> bool {
        let Some(transport) = self.transport.clone() else {
            return false;
        };
        let refresh = self.refreshes.entry(node.to_owned()).or_default();
        if refresh.retry_at.is_some_and(|at| now < at) {
            return false;
        }
        let Some(ticket) = refresh.lane.start_now() else {
            return false;
        };
        let sender = self.sender.clone();
        let finished = Arc::clone(&self.finished);
        let node_owned = node.to_owned();
        let spawned = std::thread::Builder::new()
            .name("cluster-tui-remote-view".into())
            .spawn(move || {
                let (result, unsupported) =
                    match transport.send_view(&node_owned, REMOTE_VIEW_WIDTH) {
                        Ok(Response::RenderedSessionList(view)) => (Some(view), false),
                        Ok(Response::Error(reason)) => (None, view_unsupported(&reason)),
                        Ok(_) => (None, false),
                        Err(_) => (None, false),
                    };
                let reply = RemoteViewReply {
                    node: node_owned,
                    ticket,
                    requested_at: now,
                    result,
                    unsupported,
                };
                if sender.send(reply).is_ok() {
                    finished.fetch_add(1, Ordering::SeqCst);
                }
            })
            .is_ok();
        if !spawned {
            refresh.lane.complete(ticket);
        }
        spawned
    }

    fn retain_nodes(&mut self, nodes: &[RemoteNodeSnapshot]) {
        self.refreshes
            .retain(|key, _| nodes.iter().any(|node| &node.registry_key == key));
    }

    /// Drain finished requests. The caller must report the outcome through
    /// [`Self::settle`] so an invalid view is throttled like a transport error.
    fn take_replies(&mut self) -> Vec<RemoteViewReply> {
        let mut replies = Vec::new();
        while let Ok(reply) = self.replies.try_recv() {
            if self
                .refreshes
                .get_mut(&reply.node)
                .is_some_and(|refresh| refresh.lane.complete(reply.ticket))
            {
                replies.push(reply);
            }
        }
        replies
    }

    /// Apply the retry policy for one finished request. A peer that keeps
    /// returning a malformed or identity-mismatched view must not be asked
    /// again on every UI tick, so any unaccepted result backs off.
    fn settle(&mut self, reply: &RemoteViewReply, accepted: bool, now: Duration) {
        let Some(refresh) = self.refreshes.get_mut(&reply.node) else {
            return;
        };
        if reply.unsupported {
            refresh.retry_at = Some(now + REMOTE_VIEW_UNSUPPORTED_BACKOFF);
            refresh.backoff = None;
        } else if !accepted {
            let delay = refresh.backoff.unwrap_or(REMOTE_VIEW_RETRY_BASE);
            refresh.retry_at = Some(now + delay);
            refresh.backoff = Some((delay * 2).min(REMOTE_VIEW_RETRY_MAX));
        } else {
            refresh.retry_at = None;
            refresh.backoff = None;
        }
    }
}

fn view_unsupported(reason: &str) -> bool {
    reason.contains(INVALID_REMOTE_REQUEST) || reason.contains("refuses RenderedSessionList")
}

/// The last local `RenderedSessionList` snapshot and the identity order it
/// established. It is untrusted until `validate_for_display` at paint width.
struct LocalView {
    view: SessionView,
    at: Duration,
    order: Vec<(String, String)>,
}

/// One nonblocking local `RenderedSessionList` request at a time. A slow
/// decorator delays only this reply, never key handling or painting.
struct LocalViewLoader {
    replies: mpsc::Receiver<(RefreshTicket, Duration, Option<SessionView>)>,
    sender: mpsc::Sender<(RefreshTicket, Duration, Option<SessionView>)>,
    finished: Arc<AtomicU64>,
    refresh: RefreshLane,
}

impl LocalViewLoader {
    fn new() -> Self {
        let (sender, replies) = mpsc::channel();
        Self {
            replies,
            sender,
            finished: Arc::new(AtomicU64::new(0)),
            refresh: RefreshLane::default(),
        }
    }

    fn finished(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.finished)
    }

    fn idle(&self) -> bool {
        self.refresh.active().is_none()
    }

    fn request(&mut self, endpoint: &Endpoint, at: Duration) -> bool {
        let endpoint = endpoint.clone();
        self.request_with(at, move || local_session_view(&endpoint, LOCAL_VIEW_WIDTH))
    }

    fn request_with<F>(&mut self, at: Duration, fetch: F) -> bool
    where
        F: FnOnce() -> Option<SessionView> + Send + 'static,
    {
        let Some(ticket) = self.refresh.start_now() else {
            return false;
        };
        let sender = self.sender.clone();
        let finished = Arc::clone(&self.finished);
        let spawned = std::thread::Builder::new()
            .name("cluster-tui-local-view".into())
            .spawn(move || {
                let result = fetch();
                if sender.send((ticket, at, result)).is_ok() {
                    finished.fetch_add(1, Ordering::SeqCst);
                }
            })
            .is_ok();
        if !spawned {
            self.refresh.complete(ticket);
        }
        spawned
    }

    fn take_reply(&mut self) -> Option<(Duration, Option<SessionView>)> {
        while let Ok((ticket, at, result)) = self.replies.try_recv() {
            if self.refresh.complete(ticket) {
                return Some((at, result));
            }
        }
        None
    }
}

impl ClusterUi {
    pub fn new(node: &str, sessions: Vec<SessionSummary>, synced_at: Duration) -> Self {
        Self::with_sender(
            node,
            sessions,
            synced_at,
            InputSender::with_client_id([0; 16]),
        )
    }

    fn with_sender(
        node: &str,
        sessions: Vec<SessionSummary>,
        synced_at: Duration,
        input_sender: InputSender,
    ) -> Self {
        Self {
            layout_hints: crate::workspace::presentation_policy::Policy::layout()
                .layout_hints(false),
            node: node.into(),
            local_targets: vec![node.into()],
            local_fingerprint: None,
            sessions: CatalogSnapshot::new(sessions),
            catalog_refresh: RefreshLane::default(),
            local_view: None,
            local_view_requested_at: None,
            selected: 0,
            active: 0,
            expanded: true,
            synced_at,
            snapshot_at: None,
            query: None,
            attention_only: false,
            attention: attention::Attention::default(),
            composer: LineComposer::default(),
            keymap: crate::terminal::keybindings::Snapshot::default(),
            composer_focused: false,
            modes: Default::default(),
            inbox_available: false,
            composer_target: None,
            input_sender,
            input_queue: InputQueue::default(),
            uncertain_visible_since: std::cell::RefCell::new(HashMap::new()),
            file_link_hits: false,
            notice: None,
            input_notice: None,
            input_notice_target: None,
            input_delivery_target: None,
            pending_close: None,
            remote_close_confirmation: None,
            confirmation: Confirmation::default(),
            ended: None,
            last_frame: None,
            remote_snapshot: RemoteSnapshot::default(),
            remote_views: HashMap::new(),
            remote_expanded: HashSet::new(),
            remote_selected: None,
            local_node_selected: false,
            node_status: crate::daemon::status::Status::default(),
            remote_active: None,
            remote_keys_mode: None,
            remote_key_buffers: VecDeque::new(),
            remote_composer_target: None,
            partial_input_confirm_target: None,
            remote_input_enabled: false,
            last_resize: None,
            resize_in_flight: false,
            remote_input_in_flight: false,
            remote_control_disabled: HashSet::new(),
            drive: None,
            help_open: std::cell::Cell::new(false),
            help_scroll: std::cell::Cell::new(0),
        }
    }

    fn is_redraw(&self, event: &crossterm::event::Event) -> bool {
        self.remote_keys_mode.is_none()
            && matches!(event,
            crossterm::event::Event::Key(key) if key.kind == crossterm::event::KeyEventKind::Press
                && self.keymap.resolve("cluster.runtime", *key) == Some("cluster.redraw"))
    }

    pub fn set_keymap(&mut self, keymap: crate::terminal::keybindings::Snapshot) {
        self.keymap = keymap;
    }

    pub fn sync_completed(&mut self, at: Duration) {
        self.synced_at = at;
    }

    fn remote_synced(&mut self, source: &dyn RemoteSource) {
        let selected = self.remote_selected.clone();
        let active = self.remote_active.clone();
        self.remote_snapshot = source.snapshot();
        self.remote_selected = selected.and_then(|selection| match selection {
            RemoteSelection::Node(registry_key) => self
                .remote_snapshot
                .nodes
                .iter()
                .any(|node| node.registry_key == registry_key)
                .then_some(RemoteSelection::Node(registry_key)),
            RemoteSelection::Session {
                node,
                name,
                wire_name,
                instance_id,
            } => {
                if self.has_remote_session(&node, &wire_name, &instance_id) {
                    Some(RemoteSelection::Session {
                        node,
                        name,
                        wire_name,
                        instance_id,
                    })
                } else if self
                    .remote_snapshot
                    .nodes
                    .iter()
                    .any(|snapshot| snapshot.registry_key == node)
                {
                    Some(RemoteSelection::Node(node))
                } else {
                    None
                }
            }
        });
        self.remote_active = active.filter(|selection| match selection {
            RemoteSelection::Session {
                node,
                wire_name,
                instance_id,
                ..
            } => self.has_remote_session(node, wire_name, instance_id),
            RemoteSelection::Node(_) => false,
        });
        self.remote_keys_mode = self.remote_keys_mode.take().filter(|selection| {
            self.remote_session(selection)
                .is_some_and(|(_, session)| session.alive)
        });
        // A composer target is an authorization to send: once the exact
        // session is gone (removal, instance change or retention expiry) the
        // target is stale and must not be reused for a later key.
        let composer_target = self.remote_composer_target.clone();
        if composer_target.is_some_and(|(node, _, _, wire_name, instance_id)| {
            !self.has_remote_session(&node, &wire_name, &instance_id)
        }) {
            self.remote_composer_target = None;
            self.partial_input_confirm_target = None;
            self.sync_composer_history();
            self.composer_focused = false;
        }
        self.retain_remote_views();
    }

    fn remote_view_matches(&self, node_key: &str, view: &SessionView) -> bool {
        let Some(node) = self
            .remote_snapshot
            .nodes
            .iter()
            .find(|node| node.registry_key == node_key)
        else {
            return false;
        };
        if node.sessions.len() != view.entries().len() {
            return false;
        }
        let mut seen = HashSet::new();
        view.entries().iter().all(|entry| {
            node.sessions.iter().any(|session| {
                session.wire_name == entry.name && session.instance_id == entry.instance_id
            }) && seen.insert((entry.name.as_str(), entry.instance_id.as_str()))
        }) && seen.len() == node.sessions.len()
    }

    fn remote_view_synced(&mut self, node_key: &str, view: SessionView, at: Duration) -> bool {
        if view.validate().is_err() || !self.remote_view_matches(node_key, &view) {
            self.remote_views.remove(node_key);
            return false;
        }
        self.remote_views.insert(
            node_key.to_owned(),
            RemoteNodeView {
                at,
                order: view
                    .entries()
                    .iter()
                    .map(|entry| (entry.name.clone(), entry.instance_id.clone()))
                    .collect(),
                view,
            },
        );
        true
    }

    /// Whether the reply produced a usable view; `false` makes the loader back
    /// off. A slow reply that still matches the retained list is accepted, so a
    /// brief outage does not degrade rows to plain text.
    fn remote_view_reply(
        &mut self,
        node_key: &str,
        requested_at: Duration,
        result: Option<SessionView>,
        _now: Duration,
    ) -> bool {
        result.is_some_and(|view| self.remote_view_synced(node_key, view, requested_at))
    }

    fn retain_remote_views(&mut self) {
        let keys: Vec<String> = self.remote_views.keys().cloned().collect();
        for key in keys {
            let stale = self
                .remote_views
                .get(&key)
                .is_some_and(|view| !self.remote_view_matches(&key, &view.view));
            if stale {
                self.remote_views.remove(&key);
            }
        }
    }

    /// The last validated rendered list for a node. Callers still check
    /// `remote_view_matches`, which drops the view as soon as the node's
    /// retained identities change, including at retention expiry.
    fn remote_view(&self, node_key: &str, _now: Duration) -> Option<&RemoteNodeView> {
        self.remote_views.get(node_key)
    }

    fn remote_view_due(&self, node_key: &str, now: Duration) -> bool {
        self.remote_snapshot
            .nodes
            .iter()
            .find(|node| node.registry_key == node_key)
            .is_some_and(|node| node.state == RemoteState::Reachable)
            && self
                .remote_view(node_key, now)
                .is_none_or(|view| now.saturating_sub(view.at) >= REMOTE_VIEW_REFRESH)
    }

    /// Expanded, reachable nodes whose rendered view should be requested now.
    fn remote_view_targets(&self, now: Duration) -> Vec<String> {
        self.remote_expanded
            .iter()
            .filter(|key| self.remote_view_due(key, now))
            .cloned()
            .collect()
    }

    fn remote_sessions_ordered<'a>(
        &self,
        node: &'a RemoteNodeSnapshot,
        now: Duration,
    ) -> Vec<&'a RemoteSessionSnapshot> {
        let mut sessions: Vec<&RemoteSessionSnapshot> = node.sessions.iter().collect();
        if let Some(view) = self.remote_view(&node.registry_key, now) {
            if self.remote_view_matches(&node.registry_key, &view.view) {
                let positions: HashMap<(&str, &str), usize> = view
                    .order
                    .iter()
                    .enumerate()
                    .map(|(position, (wire_name, instance))| {
                        ((wire_name.as_str(), instance.as_str()), position)
                    })
                    .collect();
                sessions.sort_by_key(|session| {
                    positions
                        .get(&(session.wire_name.as_str(), session.instance_id.as_str()))
                        .copied()
                        .unwrap_or(usize::MAX)
                });
            }
        }
        sessions
    }

    fn remote_selected_identity_in(&self, node_key: &str) -> Option<(&str, &str)> {
        match &self.remote_selected {
            Some(RemoteSelection::Session {
                node,
                wire_name,
                instance_id,
                ..
            }) if node == node_key => Some((wire_name.as_str(), instance_id.as_str())),
            _ => None,
        }
    }

    fn remote_selected_is(&self, node: &str, wire_name: &str, instance_id: &str) -> bool {
        matches!(
            &self.remote_selected,
            Some(RemoteSelection::Session {
                node: selected_node,
                wire_name: selected_wire,
                instance_id: selected_instance,
                ..
            }) if selected_node == node
                && selected_wire == wire_name
                && selected_instance == instance_id
        )
    }

    fn has_remote_session(&self, node: &str, wire_name: &str, instance_id: &str) -> bool {
        self.remote_snapshot
            .nodes
            .iter()
            .find(|snapshot| snapshot.registry_key == node)
            .is_some_and(|snapshot| {
                snapshot.sessions.iter().any(|session| {
                    session.wire_name == wire_name && session.instance_id == instance_id
                })
            })
    }

    /// The wall instant this snapshot was built against; fake snapshots built
    /// without one fall back to the current clock.
    fn snapshot_wall(&self) -> SystemTime {
        self.remote_snapshot
            .sampled_at
            .unwrap_or_else(SystemTime::now)
    }

    /// Why an action must not go to this node right now, if it must not.
    /// Retained rows are for reading: only a node whose last collection
    /// succeeded authorizes input or a close, so stale rows cannot act.
    fn forward_candidates(&self) -> Vec<remuda_client_core::inbox::Selection> {
        use remuda_client_core::inbox::Selection;
        let mut candidates = Vec::new();
        if self.sessions.is_current() {
            candidates.extend(super::overview::forward::local_candidates(
                self.sessions.rows(),
                self.local_fingerprint.as_deref(),
            ));
        }
        for node in self
            .remote_snapshot
            .nodes
            .iter()
            .filter(|node| node.catalog_is_current())
        {
            candidates.extend(
                node.sessions
                    .iter()
                    .filter(|row| row.alive && !row.instance_id.is_empty())
                    .map(|row| Selection {
                        name: row.wire_name.clone(),
                        instance: row.instance_id.clone(),
                        peer: Some(node.registry_key.clone()),
                    }),
            );
        }
        candidates.sort_by(|left, right| {
            (&left.peer, &left.name, &left.instance).cmp(&(
                &right.peer,
                &right.name,
                &right.instance,
            ))
        });
        candidates.dedup();
        candidates
    }

    fn catalog_action_refusal(&self, peer: Option<&str>) -> Option<String> {
        match peer {
            Some(key) => self.stale_action_refusal(key),
            None if !self.sessions.is_current() => Some("local session catalog is stale".into()),
            None => None,
        }
    }

    fn stale_action_refusal(&self, node_key: &str) -> Option<String> {
        let Some(node) = self
            .remote_snapshot
            .nodes
            .iter()
            .find(|node| node.registry_key == node_key)
        else {
            return Some("the selected node is no longer connected".to_owned());
        };
        if node.catalog_is_current() {
            return None;
        }
        if node.state == RemoteState::Reachable {
            return Some(format!("{} session catalog is out of date", node.name));
        }
        let state = match (node.expired, last_updated_age(node, self.snapshot_wall())) {
            (true, Some(age)) => format!("unreachable, last updated {}s ago", age.as_secs()),
            (false, Some(age)) => format!("stale, last updated {}s ago", age.as_secs()),
            _ => "not connected".to_owned(),
        };
        Some(format!("{} is {state}", node.name))
    }

    fn remote_session<'a>(
        &'a self,
        selection: &RemoteSelection,
    ) -> Option<(&'a RemoteNodeSnapshot, &'a RemoteSessionSnapshot)> {
        let RemoteSelection::Session {
            node,
            wire_name,
            instance_id,
            ..
        } = selection
        else {
            return None;
        };
        let snapshot = self
            .remote_snapshot
            .nodes
            .iter()
            .find(|snapshot| &snapshot.registry_key == node)?;
        let session = snapshot.sessions.iter().find(|session| {
            &session.wire_name == wire_name && &session.instance_id == instance_id
        })?;
        Some((snapshot, session))
    }

    fn conversation_key(&self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyEventKind};
        key.kind == KeyEventKind::Press
            && key.code == KeyCode::F(7)
            && key.modifiers.is_empty()
            && self.chat_key_available(key)
    }

    fn overview_available(&self) -> bool {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        self.chat_key_available(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE))
    }

    fn chat_key_available(&self, key: crossterm::event::KeyEvent) -> bool {
        self.inbox_available
            && self.ended.is_none()
            && DocumentPreview::terminal_navigation(self)
            && self.drive.as_ref().is_none_or(|sidebar| !sidebar.visible)
            && self.keymap.resolve("cluster.tree", key).is_none()
            && self.keymap.resolve("cluster.runtime", key).is_none()
    }

    fn current_session_target(&self) -> Option<Selection> {
        match self.current_tree_selection() {
            TreeSelection::LocalSession(index) => {
                let row = self.sessions.get(index)?;
                let instance = row.instance_id.as_ref()?;
                if !matches!(
                    self.local_session_state(&row.name, instance),
                    SelectedSession::Current(_)
                ) {
                    return None;
                }
                let target = Selection {
                    peer: None,
                    name: row.name.clone(),
                    instance: instance.clone(),
                };
                Some(target)
            }
            TreeSelection::RemoteSession {
                node,
                name,
                wire_name,
                instance_id,
            } => {
                let preview = RemoteSelection::Session {
                    node,
                    name,
                    wire_name,
                    instance_id,
                };
                let (peer, row) = self.remote_session(&preview)?;
                if !matches!(
                    peer.session_state(&row.wire_name, &row.instance_id),
                    SelectedSession::Current(_)
                ) {
                    return None;
                }
                let target = Selection {
                    peer: Some(peer.registry_key.clone()),
                    name: row.wire_name.clone(),
                    instance: row.instance_id.clone(),
                };
                Some(target)
            }
            TreeSelection::LocalNode | TreeSelection::RemoteNode(_) => None,
        }
    }

    fn conversation_current(&self, target: &Selection) -> bool {
        match &target.peer {
            None => matches!(
                self.local_session_state(&target.name, &target.instance),
                SelectedSession::Current(_)
            ),
            Some(key) => self
                .remote_snapshot
                .nodes
                .iter()
                .find(|peer| &peer.registry_key == key)
                .is_some_and(|peer| {
                    matches!(
                        peer.session_state(&target.name, &target.instance),
                        SelectedSession::Current(_)
                    )
                }),
        }
    }

    fn current_tree_selection(&self) -> TreeSelection {
        match &self.remote_selected {
            Some(RemoteSelection::Node(name)) => TreeSelection::RemoteNode(name.clone()),
            Some(RemoteSelection::Session {
                node,
                name,
                wire_name,
                instance_id,
            }) => TreeSelection::RemoteSession {
                node: node.clone(),
                name: name.clone(),
                wire_name: wire_name.clone(),
                instance_id: instance_id.clone(),
            },
            None if self.local_node_selected || self.sessions.is_empty() => {
                TreeSelection::LocalNode
            }
            None => TreeSelection::LocalSession(self.selected),
        }
    }

    fn set_tree_selection(&mut self, selection: TreeSelection) {
        match selection {
            TreeSelection::LocalNode => {
                self.local_node_selected = true;
                self.remote_selected = None;
            }
            TreeSelection::LocalSession(index) => {
                self.selected = index;
                self.local_node_selected = false;
                self.remote_selected = None;
            }
            TreeSelection::RemoteNode(name) => {
                self.local_node_selected = false;
                self.remote_selected = Some(RemoteSelection::Node(name));
            }
            TreeSelection::RemoteSession {
                node,
                name,
                wire_name,
                instance_id,
            } => {
                self.local_node_selected = false;
                self.remote_selected = Some(RemoteSelection::Session {
                    node,
                    name,
                    wire_name,
                    instance_id,
                });
            }
        }
    }

    fn visible_tree_rows(&self, now: Duration) -> Vec<TreeSelection> {
        let mut rows = vec![TreeSelection::LocalNode];
        if self.expanded {
            rows.extend(
                self.visible_sessions(Some(now))
                    .into_iter()
                    .map(TreeSelection::LocalSession),
            );
        }
        let query = self.query.as_deref().unwrap_or_default();
        for node in &self.remote_snapshot.nodes {
            let node_matches = query.is_empty() || matches_query(query, &node.name);
            let visible_sessions = self
                .remote_sessions_ordered(node, now)
                .into_iter()
                .filter(|session| self.remote_session_visible(node, session, query))
                .collect::<Vec<_>>();
            let node_attention = node.state != RemoteState::Reachable;
            let node_visible =
                (!self.attention_only || node_attention || !visible_sessions.is_empty())
                    && (node_matches || !visible_sessions.is_empty());
            if !node_visible {
                continue;
            }
            rows.push(TreeSelection::RemoteNode(node.registry_key.clone()));
            if self.remote_expanded.contains(&node.registry_key) {
                rows.extend(visible_sessions.into_iter().map(|session| {
                    TreeSelection::RemoteSession {
                        node: node.registry_key.clone(),
                        name: session.name.clone(),
                        wire_name: session.wire_name.clone(),
                        instance_id: session.instance_id.clone(),
                    }
                }));
            }
        }
        rows
    }

    fn remote_session_visible(
        &self,
        node: &RemoteNodeSnapshot,
        session: &RemoteSessionSnapshot,
        query: &str,
    ) -> bool {
        let attention = node.state != RemoteState::Reachable
            || !session.alive
            || session.last_error.is_some()
            || self.remote_pending_count(node, session) > 0
            || session.program_status.as_ref().is_some_and(|status| {
                status.is_fresh_at(std::time::Instant::now())
                    && matches!(
                        status.status.state,
                        remuda_core::session::agent::ProgramState::Blocked
                            | remuda_core::session::agent::ProgramState::Error
                    )
            });
        let name_matches = query.is_empty()
            || matches_query(query, &node.name)
            || matches_query(query, &session.name);
        (!self.attention_only || attention) && name_matches
    }

    fn sessions_synced(&mut self, sessions: Vec<SessionSummary>, at: Duration) {
        let previous = self.sessions.get(self.active).cloned();
        let mut selected = self
            .sessions
            .get(self.selected)
            .map(|session| (session.name.clone(), session.instance_id.clone()));
        let active = self
            .sessions
            .get(self.active)
            .map(|session| (session.name.clone(), session.instance_id.clone()));
        if self.ended.is_none() {
            if let Some(previous) = previous {
                let state = observe_summary_selection(
                    SnapshotFreshness::Fresh,
                    &sessions,
                    &previous.name,
                    previous.instance_id.as_deref(),
                );
                let changed = state == SelectedSession::Replaced
                    || (state == SelectedSession::Unbound
                        && sessions.iter().any(|row| row.name == previous.name)
                        && session_row_index(
                            &sessions,
                            &previous.name,
                            previous.instance_id.as_deref(),
                        )
                        .is_none());
                let missing = state == SelectedSession::Missing
                    || (state == SelectedSession::Unbound
                        && !sessions.iter().any(|row| row.name == previous.name));
                if changed {
                    self.notice = Some((
                        format!("{} restarted; the old session ended", previous.name),
                        at,
                    ));
                    if self
                        .composer_target
                        .as_ref()
                        .is_some_and(|(name, instance_id)| {
                            name == &previous.name
                                && Some(instance_id.as_str()) == previous.instance_id.as_deref()
                        })
                    {
                        self.composer_target = None;
                        self.sync_composer_history();
                    }
                } else if missing {
                    let cached = self.last_frame.as_ref().filter(|frame| {
                        frame.summary.name == previous.name
                            && frame.summary.instance_id == previous.instance_id
                    });
                    if let Some(frame) = cached {
                        self.set_ended(frame.clone());
                        if self.selected != self.active && selected == active {
                            selected = self
                                .sessions
                                .get(self.selected)
                                .map(|s| (s.name.clone(), s.instance_id.clone()));
                        }
                    }
                }
            }
        }
        self.sessions.replace(sessions);
        if let Some(ended) = &self.ended {
            let mut summary = ended.summary.clone();
            summary.alive = false;
            summary.attached = false;
            self.sessions.presentation_rows_mut().push(summary);
            let ended_index = self.sessions.len() - 1;
            self.selected = selected
                .and_then(|(name, instance)| {
                    session_row_index(&self.sessions, &name, instance.as_deref())
                })
                .unwrap_or(ended_index);
            self.active = ended_index;
        } else {
            let selected_index = selected.and_then(|(name, instance)| {
                session_row_index(&self.sessions, &name, instance.as_deref())
            });
            let active_index = active.and_then(|(name, instance)| {
                session_row_index(&self.sessions, &name, instance.as_deref())
            });
            self.selected = selected_index.unwrap_or(self.selected);
            self.active = active_index.unwrap_or(self.active);
            self.clamp_session_cursor();
        }
        self.retain_local_view();
        self.sync_completed(at);
    }

    /// Accept a rendered local list only when it binds exactly the sessions the
    /// tree is showing. The rows stay untrusted until painted at the tree width.
    pub fn local_view_synced(&mut self, view: SessionView, at: Duration) {
        if view.validate().is_err() || !self.sessions_match_view(&view) {
            self.local_view = None;
            return;
        }
        self.local_view = Some(LocalView {
            at,
            order: view
                .entries()
                .iter()
                .map(|entry| (entry.name.clone(), entry.instance_id.clone()))
                .collect(),
            view,
        });
    }

    pub fn local_view_failed(&mut self) {
        self.local_view = None;
    }

    /// Apply a reply that carries the time its request started. A reply left
    /// queued through a long `List` failure must not gain a fresh TTL.
    fn apply_local_view(
        &mut self,
        result: Option<SessionView>,
        requested_at: Duration,
        now: Duration,
    ) {
        if now.saturating_sub(requested_at) >= LOCAL_VIEW_TTL {
            self.local_view_failed();
            return;
        }
        match result {
            Some(view) => self.local_view_synced(view, requested_at),
            None => self.local_view_failed(),
        }
    }

    fn local_view_due(&self, now: Duration) -> bool {
        self.local_view_requested_at
            .is_none_or(|at| now.saturating_sub(at) >= LOCAL_VIEW_REFRESH)
    }

    fn retain_local_view(&mut self) {
        if self
            .local_view
            .as_ref()
            .is_some_and(|local| !self.sessions_match_view(&local.view))
        {
            self.local_view = None;
            // A different session set is a real reason to fetch now rather
            // than wait out the normal refresh interval.
            self.local_view_requested_at = None;
        }
    }

    fn sessions_match_view(&self, view: &SessionView) -> bool {
        // A kept-ended session is shown with the live list but is no longer in
        // the daemon's rendered snapshot; leave that row on the plain path
        // instead of discarding the decorations of every other row.
        let ended = self.ended.as_ref().map(|ended| {
            (
                ended.summary.name.as_str(),
                ended.summary.instance_id.as_deref(),
            )
        });
        remuda_core::workspace::session_view::order_matching_sessions(
            self.sessions.iter().filter(|session| {
                ended != Some((session.name.as_str(), session.instance_id.as_deref()))
            }),
            view.entries(),
        )
        .is_some()
    }

    fn local_identity(&self, index: usize) -> Option<(&str, &str)> {
        let session = self.sessions.get(index)?;
        Some((session.name.as_str(), session.instance_id.as_deref()?))
    }

    fn local_order(&self, now: Option<Duration>) -> Option<&[(String, String)]> {
        let local = self.local_view.as_ref()?;
        // A stale view falls back to registry order together with its plain
        // rows; display and keyboard order must not diverge.
        if now.is_some_and(|now| now.saturating_sub(local.at) >= LOCAL_VIEW_TTL) {
            return None;
        }
        Some(local.order.as_slice())
    }

    fn set_ended(&mut self, ended: EndedState) {
        self.set_ended_with(
            ended,
            &crate::workspace::presentation_policy::Policy::recovery(),
        );
    }

    fn set_ended_with(
        &mut self,
        ended: EndedState,
        policy: &crate::workspace::presentation_policy::Policy,
    ) {
        let summary = ended.ended_summary();
        self.sessions.presentation_rows_mut().retain(|session| {
            session.name != summary.name || session.instance_id != summary.instance_id
        });
        self.sessions.presentation_rows_mut().push(summary);
        self.selected = self.sessions.len() - 1;
        self.active = self.selected;
        if let Some(index) = self
            .sessions
            .iter()
            .position(|row| row.alive && row.instance_id.is_some())
        {
            if policy.select_live_after_exit() {
                self.selected = index;
            }
        }
        self.composer_target = None;
        self.sync_composer_history();
        self.composer_focused = false;
        self.ended = Some(ended);
        self.retain_local_view();
    }

    fn clear_ended(&mut self) {
        if let Some(ended) = self.ended.take() {
            self.sessions.presentation_rows_mut().retain(|session| {
                session.name != ended.summary.name
                    || session.instance_id != ended.summary.instance_id
            });
        }
        self.clamp_session_cursor();
        self.last_frame = None;
        self.retain_local_view();
    }

    #[cfg(test)]
    fn send_close_pending(
        &mut self,
        path: &Path,
        remote_input: Option<&dyn RemoteInputTransport>,
        now: Duration,
    ) {
        let mut port = remote_input.map(remote_calls::InlinePort::new);
        self.send_close_pending_via(
            &Endpoint::daemon(path),
            port.as_mut().map(|port| port as &mut dyn RemotePort),
            now,
        );
    }

    /// Send a confirmed Close. A remote Close goes to `port`; its reply is
    /// applied by [`Self::apply_remote_replies`].
    fn send_close_pending_via(
        &mut self,
        endpoint: &Endpoint,
        port: Option<&mut dyn RemotePort>,
        now: Duration,
    ) {
        let Some(pending) = self.pending_close.take() else {
            return;
        };
        if let Some(refusal) =
            self.catalog_action_refusal(pending.remote_target.as_ref().map(|(key, _)| key.as_str()))
        {
            self.notice = Some((format!("close not sent: {refusal}"), now));
            return;
        }
        let request = confirmed_close(pending.name.clone(), pending.instance_id.clone());
        let remote_node = pending.remote_target.as_ref().map(|(key, _)| key.clone());
        let response = match (remote_node, port) {
            (Some(registry_key), Some(port)) => {
                port.submit(&registry_key, RemoteCall::Close(pending), request);
                self.apply_remote_replies(port, now);
                return;
            }
            (Some(_), None) => Err(io::Error::other("remote Close transport is unavailable")),
            (None, _) => endpoint.request(&request, UI_REQUEST_TIMEOUT),
        };
        self.close_pending_completed(pending, response, now);
    }

    fn close_pending_completed(
        &mut self,
        pending: PendingClose,
        response: io::Result<Response>,
        now: Duration,
    ) {
        self.close_completed(
            pending
                .remote_target
                .as_ref()
                .map(|(_, label)| label.as_str()),
            pending.display_name,
            pending.name,
            pending.instance_id,
            response,
            now,
        );
    }

    /// Apply every remote reply that has arrived.
    fn apply_remote_replies(&mut self, port: &mut dyn RemotePort, now: Duration) {
        for reply in port.take_replies() {
            match reply.call {
                RemoteCall::Input(started) => {
                    self.remote_input_in_flight = false;
                    let event = self.input_sender.finish_remote(
                        &mut self.input_queue,
                        &started,
                        reply.result,
                        Instant::now(),
                    );
                    self.handle_send_event(event, now);
                }
                RemoteCall::Close(pending) => {
                    self.close_pending_completed(pending, reply.result, now);
                }
                RemoteCall::Resize(attempt) => {
                    self.resize_in_flight = false;
                    self.resize_finished(attempt, &reply.request, reply.result, now);
                }
            }
        }
    }

    fn close_completed(
        &mut self,
        remote_label: Option<&str>,
        display_name: String,
        name: String,
        instance_id: String,
        response: io::Result<Response>,
        now: Duration,
    ) {
        match response {
            Ok(Response::Ok) => {
                if remote_label.is_some() {
                    self.notice = Some((format!("Close sent to {display_name}"), now));
                    return;
                }
                if let Some(frame) = self.last_frame.as_ref().filter(|frame| {
                    frame.summary.name == name
                        && frame.summary.instance_id.as_deref() == Some(instance_id.as_str())
                }) {
                    self.set_ended(frame.clone());
                } else {
                    self.notice = Some(("session closed; final frame was unavailable".into(), now));
                }
            }
            Ok(Response::RemoteControlDisabled) => {
                let notice = remote_label.map_or_else(
                    || "remote control disabled".to_owned(),
                    |label| format!("remote control disabled on {label}"),
                );
                self.notice = Some((notice, now));
            }
            Ok(Response::Error(reason)) => self.notice = Some((reason, now)),
            Ok(Response::Uncertain) => {
                self.notice = Some((
                    "Close outcome unconfirmed · check the session before retrying".into(),
                    now,
                ));
            }
            Ok(Response::Busy) => {
                self.notice = Some(("Close busy · try again".into(), now));
            }
            Ok(other) => self.notice = Some((format!("unexpected Close response: {other:?}"), now)),
            Err(error) => self.notice = Some((format!("Close failed: {error}"), now)),
        }
    }

    pub fn capture_completed(&mut self, at: Duration) {
        self.snapshot_at = Some(at);
    }

    fn record_capture(&mut self, summary: &SessionSummary, screen: String, at: Duration) -> bool {
        let Some(instance_id) = summary.instance_id.as_deref() else {
            return false;
        };
        if self
            .sessions
            .iter()
            .find(|session| session.name == summary.name)
            .and_then(|session| session.instance_id.as_deref())
            != Some(instance_id)
        {
            return false;
        }
        self.snapshot_at = Some(at);
        self.last_frame = Some(EndedState::from_capture(summary.clone(), screen, at));
        true
    }

    pub fn render(&self, cols: u16, rows: u16, screen: &str, clock: &dyn Clock) -> String {
        let (cols, rows) = normalized_terminal_size(cols, rows);
        let width = usize::from(cols.max(1));
        let height = usize::from(rows.max(1));
        if self.help_open.get() {
            return self.render_help_mode(width, height);
        }
        if self.remote_keys_mode.is_some() {
            return self.render_remote_keys_mode(width, height);
        }
        let now = clock.now();
        if width >= SPLIT_MIN_COLS {
            return self.render_split(width, height, screen, now);
        }
        let tree_start = 2;
        let (pane_header, pane_body) = self.remote_pane(self.local_pane_header(now), screen);
        let divider = "─".repeat(width);
        let queue_rows: Vec<&PendingBatch> = self.visible_pane_queue(now).rev().take(3).collect();
        let mut notice_lines = self.scoped_notice_lines(now, width, false);
        notice_lines.extend(self.scoped_notice_lines(now, width, true));
        let footer_rows = self.footer_row_count(width);
        let composer = self.composer_lines(width);
        let tree_capacity = height.saturating_sub(
            tree_start
                + 2
                + queue_rows.len()
                + notice_lines.len()
                + footer_rows
                + composer.len()
                + 1,
        );
        let mut frame =
            scroll_tree_to_selection(self.tree_lines(width, now), tree_start + tree_capacity);
        let tree_rows = frame.len().saturating_sub(tree_start);
        if tree_rows > tree_capacity {
            let kept = tree_capacity.saturating_sub(1);
            frame.truncate(tree_start + kept);
            if tree_capacity > 0 {
                frame.push("… more".into());
            }
        }
        frame.push(divider);
        frame.push(pane_header);
        let reserved =
            frame.len() + queue_rows.len() + notice_lines.len() + footer_rows + composer.len();
        let screen_rows = height.saturating_sub(reserved);
        let screen_end = frame.len() + screen_rows;
        frame.extend(
            visible_remote_pane_lines(&pane_body, self.showing_remote_screen(), screen_rows)
                .into_iter()
                .map(str::to_string),
        );
        frame.resize(screen_end, String::new());
        frame.extend(composer);
        frame.extend(notice_lines);
        for batch in queue_rows.into_iter().rev() {
            if frame.len() < height {
                self.mark_uncertain_visible(batch, now);
            }
            frame.push(queue_line(batch));
        }
        self.append_footer(&mut frame, width);
        frame
            .into_iter()
            .map(|line| truncate(&line, width))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Cluster header, local node and remote nodes as one virtual tree (first 2 rows are the header).
    fn tree_lines(&self, width: usize, now: Duration) -> Vec<String> {
        if let Some(sidebar) = self.drive.as_ref().filter(|sidebar| sidebar.visible) {
            return sidebar.lines(width);
        }

        let mut frame = Vec::new();
        let reachable = 1 + self
            .remote_snapshot
            .nodes
            .iter()
            .filter(|node| node.state == RemoteState::Reachable)
            .count();
        frame.push(format!(
            "remuda · cluster ({reachable}/{} ok)",
            self.remote_snapshot.nodes.len() + 1
        ));
        let local_rows = self.local_tree_rows(width, now);
        let remote_rows = self.remote_tree_rows(width, now);
        frame.push(tree_label_line(
            &format!(
                "{}{} ",
                if self.local_node_selected { ">" } else { " " },
                if self.expanded { "▼" } else { "▶" }
            ),
            &self.node,
            "●",
            width,
        ));
        for row in local_rows.iter().chain(remote_rows.iter()) {
            frame.extend(tree_row_lines(row, width));
        }
        if self.expanded && local_rows.is_empty() {
            let hint = if self.attention_only {
                "    no sessions need attention"
            } else {
                "    no matching sessions"
            };
            // Keep the local empty hint between the local node and remote rows.
            let insert_at = 2 + local_rows.len();
            frame.insert(insert_at, hint.into());
            if !cluster_tree_has_sessions(&self.sessions, &self.remote_snapshot) {
                frame.insert(
                    insert_at + 1,
                    "    No sessions yet. Start one on any machine:".into(),
                );
                frame.insert(insert_at + 2, "    remuda run -n NAME COMMAND".into());
            }
        }
        frame
    }

    fn tree_width(&self, width: usize, now: Duration) -> usize {
        if self.drive.as_ref().is_some_and(|sidebar| sidebar.visible) {
            return usize::from(self.layout_hints.drive_sidebar_cols.unwrap_or(28)).min(width / 2);
        }
        if let Some(cols) = self.layout_hints.sidebar_cols {
            return usize::from(cols).min(width / 2);
        }

        let wanted = self
            .tree_lines(48, now)
            .iter()
            .map(|l| visible_width(l.trim_end()))
            .max()
            .unwrap_or(0);
        (wanted + 1).clamp(24, (width / 2).min(48))
    }

    fn pane_size(&self, cols: u16, rows: u16, now: Duration) -> remuda_core::Size {
        let (cols, rows) = normalized_terminal_size(cols, rows);
        let width = usize::from(cols);
        let height = usize::from(rows);
        let footer = self.footer_row_count(width);
        let notices = self.scoped_notice_lines(now, width, false).len()
            + self.scoped_notice_lines(now, width, true).len();
        let queue = self.visible_pane_queue(now).rev().take(3).count();
        let (pane_cols, pane_rows) = if self.remote_keys_mode.is_some() {
            let Some(target @ RemoteSelection::Session { .. }) = self.remote_keys_mode.as_ref()
            else {
                return remuda_core::Size::for_viewport(cols, rows);
            };
            let label = self
                .remote_session(target)
                .map_or("", |(node, _)| node.name.as_str());
            let name = match target {
                RemoteSelection::Session { name, .. } => name.as_str(),
                _ => "",
            };
            let header = remote_keys_hint(
                label,
                name,
                width,
                &self.keymap.display_help("cluster.remote.keys", &[]),
            );
            (width, height.saturating_sub(header.len()))
        } else if width >= SPLIT_MIN_COLS {
            let pane_width = width - self.tree_width(width, now) - 1;
            let notices = self.scoped_notice_lines(now, width, false).len()
                + self.scoped_notice_lines(now, pane_width, true).len();
            let queue: usize = self
                .visible_pane_queue(now)
                .rev()
                .take(3)
                .map(|batch| wrap_to_two_lines(&queue_line(batch), pane_width).len())
                .sum();
            (
                pane_width,
                height
                    .saturating_sub(
                        footer + notices + queue + self.composer_lines(pane_width).len(),
                    )
                    .max(1)
                    .saturating_sub(1),
            )
        } else {
            let composer = self.composer_lines(width).len();
            let capacity = height.saturating_sub(2 + 2 + queue + notices + footer + composer + 1);
            let tree = self.tree_lines(width, now).len();
            let shown_tree = if tree.saturating_sub(2) > capacity {
                2 + capacity
            } else {
                tree
            };
            (
                width,
                height.saturating_sub(shown_tree + 2 + queue + notices + footer + composer),
            )
        };
        remuda_core::Size::for_viewport(pane_cols as u16, pane_rows as u16)
    }

    #[cfg(test)]
    fn resize_pane(
        &mut self,
        cols: u16,
        rows: u16,
        now: Duration,
        mut send: impl FnMut(Option<&str>, &Request) -> io::Result<Response>,
    ) {
        if let Some((attempt, request)) = self.resize_plan(cols, rows, now) {
            let result = send(attempt.node.as_deref(), &request);
            self.resize_finished(attempt, &request, result, now);
        }
    }

    /// Like [`Self::resize_pane`], but a remote resize goes to `port` and is
    /// recorded when its reply is applied.
    #[cfg(test)]
    fn resize_pane_via(
        &mut self,
        cols: u16,
        rows: u16,
        now: Duration,
        port: Option<&mut dyn RemotePort>,
        local: impl FnMut(&Request) -> io::Result<Response>,
    ) {
        self.resize_pane_routed(cols, rows, now, port, None, local);
    }

    fn resize_pane_routed(
        &mut self,
        cols: u16,
        rows: u16,
        now: Duration,
        port: Option<&mut dyn RemotePort>,
        root_route: Option<&str>,
        mut local: impl FnMut(&Request) -> io::Result<Response>,
    ) {
        let Some((attempt, request)) = self.resize_plan(cols, rows, now) else {
            return;
        };
        match (
            attempt
                .node
                .clone()
                .or_else(|| root_route.map(ToOwned::to_owned)),
            port,
        ) {
            (None, _) => {
                let result = local(&request);
                self.resize_finished(attempt, &request, result, now);
            }
            (Some(node), Some(port)) => {
                self.resize_in_flight = true;
                port.submit(&node, RemoteCall::Resize(attempt), request);
            }
            (Some(_), None) => {
                let result = Err(io::Error::other("remote resize unavailable"));
                self.resize_finished(attempt, &request, result, now);
            }
        }
    }

    /// The resize the active pane needs now, if any. Only one is in flight at
    /// a time. After a failure the session waits out its backoff whatever the
    /// size, because the failure notice itself changes the pane size.
    fn resize_plan(
        &mut self,
        cols: u16,
        rows: u16,
        now: Duration,
    ) -> Option<(ResizeAttempt, Request)> {
        if self.resize_in_flight {
            return None;
        }
        let target = if let Some(active) = self.remote_active.as_ref() {
            if !self.remote_input_enabled {
                return None;
            }
            self.remote_session(active)
                .filter(|(node, session)| {
                    matches!(
                        node.session_state(&session.wire_name, &session.instance_id),
                        SelectedSession::Current(_)
                    )
                })
                .map(|(node, session)| {
                    (
                        Some(node.registry_key.clone()),
                        session.wire_name.clone(),
                        session.instance_id.clone(),
                    )
                })
        } else {
            self.sessions.get(self.active).and_then(|session| {
                let id = session.instance_id.as_ref()?;
                matches!(
                    self.local_session_state(&session.name, id),
                    SelectedSession::Current(_)
                )
                .then(|| (None, session.name.clone(), id.clone()))
            })
        };
        let Some((node, name, instance)) = target else {
            self.last_resize = None;
            return None;
        };
        let attempt = ResizeAttempt {
            node,
            name,
            instance,
            size: self.pane_size(cols, rows, now),
        };
        if let Some(old) = &self.last_resize {
            let failed = !old.succeeded && !old.unsupported;
            if old.attempt.same_session(&attempt)
                && ((failed && now < old.retry_at) || (!failed && old.attempt == attempt))
            {
                return None;
            }
        }
        let request = Request::ResizeSession {
            name: attempt.name.clone(),
            instance_id: attempt.instance.clone(),
            size: attempt.size,
        };
        Some((attempt, request))
    }

    fn resize_finished(
        &mut self,
        attempt: ResizeAttempt,
        request: &Request,
        result: io::Result<Response>,
        now: Duration,
    ) {
        let unsupported = result
            .as_ref()
            .ok()
            .and_then(|response| unsupported_request_reason(request, response));
        let succeeded = matches!(&result, Ok(Response::Ok));
        if let Some(reason) = unsupported {
            self.notice = Some((reason.into(), now));
        } else if !succeeded {
            self.notice = Some((format!("pane resize unavailable: {result:?}"), now));
        }
        let failures = match &self.last_resize {
            _ if succeeded || unsupported.is_some() => 0,
            Some(old) if old.attempt.same_session(&attempt) => old.failures.saturating_add(1),
            _ => 1,
        };
        self.last_resize = Some(PaneResize {
            attempt,
            succeeded,
            unsupported: unsupported.is_some(),
            failures,
            retry_at: now + resize_retry_delay(failures),
        });
    }

    /// Wide layout: tree in a left column, selected pane on the right, footer full width.
    fn render_split(&self, width: usize, height: usize, screen: &str, now: Duration) -> String {
        let left_w = self.tree_width(width, now);
        let right_w = width - left_w - 1;
        let (pane_header, pane_body) = self.remote_pane(self.local_pane_header(now), screen);
        let notices = self.scoped_notice_lines(now, right_w, true);
        let global_notices = self.scoped_notice_lines(now, width, false);
        let queue: Vec<&PendingBatch> = self
            .visible_pane_queue(now)
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let queue_lines: usize = queue
            .iter()
            .map(|batch| wrap_to_two_lines(&queue_line(batch), right_w).len())
            .sum();
        let body_rows = height
            .saturating_sub(self.footer_row_count(width) + global_notices.len())
            .max(1);
        let composer = self.composer_lines(right_w);
        let reserved = 1 + composer.len();
        let extra_rows = body_rows.saturating_sub(reserved);
        let screen_rows =
            body_rows.saturating_sub(1 + composer.len() + notices.len() + queue_lines);
        let mut right = vec![ellipsize(&pane_header, right_w)];
        if body_rows <= composer.len() {
            right.clear();
        }
        right.extend(
            visible_remote_pane_lines(&pane_body, self.showing_remote_screen(), screen_rows)
                .into_iter()
                .map(str::to_string),
        );
        right.resize(
            body_rows.saturating_sub(composer.len() + notices.len() + queue_lines),
            String::new(),
        );
        right.extend(notices.into_iter().take(extra_rows));
        for batch in queue {
            if right.len() < body_rows.saturating_sub(composer.len()) {
                self.mark_uncertain_visible(batch, now);
            }
            let available = body_rows.saturating_sub(composer.len() + right.len());
            right.extend(
                wrap_to_two_lines(&queue_line(batch), right_w)
                    .into_iter()
                    .take(available),
            );
        }
        right.extend(composer);
        let mut left = scroll_tree_to_selection(self.tree_lines(left_w, now), body_rows);
        if left.len() > body_rows {
            left.truncate(body_rows - 1);
            left.push("… more".into());
        }
        let mut frame: Vec<String> = (0..body_rows)
            .map(|row| {
                let l = truncate(left.get(row).map_or("", String::as_str), left_w);
                let r = truncate(right.get(row).map_or("", String::as_str), right_w);
                format!("{}│{r}", pad_to(&l, left_w))
            })
            .collect();
        frame.extend(global_notices);
        self.append_footer(&mut frame, width);
        frame
            .into_iter()
            .map(|line| truncate(&line, width))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn handle_help_key(&self, event: crossterm::event::KeyEvent) {
        const PAGE: usize = 10;
        let scroll = self.help_scroll.get();
        match self.keymap.resolve("cluster.help", event) {
            Some("cluster.help.close" | "cluster.help.escape") => {
                self.help_open.set(false);
                self.help_scroll.set(0);
            }
            Some("cluster.help.up") => self.help_scroll.set(scroll.saturating_sub(1)),
            Some("cluster.help.down") => self.help_scroll.set(scroll.saturating_add(1)),
            Some("cluster.help.page_up") => self.help_scroll.set(scroll.saturating_sub(PAGE)),
            Some("cluster.help.page_down") => self.help_scroll.set(scroll.saturating_add(PAGE)),
            Some("cluster.help.home") => self.help_scroll.set(0),
            Some("cluster.help.end") => self.help_scroll.set(usize::MAX / 2),
            _ => {}
        }
    }

    fn render_help_mode(&self, width: usize, height: usize) -> String {
        let lines = help_lines(&self.keymap, width);
        let footer = self
            .keymap
            .display_help("cluster.help", &["cluster.help.close"]);
        let footer = if footer.is_empty() {
            "? closes".to_string()
        } else {
            format!("{footer} · ↑↓ scroll")
        };
        let body_height = height.saturating_sub(1).max(1);
        let (mut frame, _) = help_window(&lines, self.help_scroll.get(), body_height);
        frame.push(footer);
        frame.resize(height, String::new());
        frame
            .into_iter()
            .take(height)
            .map(|line| truncate(&line, width))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_remote_keys_mode(&self, width: usize, height: usize) -> String {
        let Some(target @ RemoteSelection::Session { .. }) = &self.remote_keys_mode else {
            return String::new();
        };
        let (node_label, session_name, body) = self.remote_session(target).map_or_else(
            || {
                let RemoteSelection::Session { node, name, .. } = target else {
                    unreachable!()
                };
                (node.clone(), name.clone(), String::new())
            },
            |(node, session)| {
                (
                    node.name.clone(),
                    session.name.clone(),
                    session
                        .screen
                        .as_ref()
                        .map(|screen| remote_screen_text(screen, self.file_link_hits))
                        .unwrap_or_default(),
                )
            },
        );
        let status_lines = remote_keys_hint(
            &node_label,
            &session_name,
            width,
            &self.keymap.display_help("cluster.remote.keys", &[]),
        );
        let mut frame = status_lines.clone();
        frame.extend(
            visible_remote_pane_lines(&body, true, height.saturating_sub(status_lines.len()))
                .into_iter()
                .map(str::to_string),
        );
        frame.resize(height, String::new());
        frame
            .into_iter()
            .take(height)
            .map(|line| truncate(&line, width))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn active_notice_lines(&self, now: Duration, width: usize) -> Vec<String> {
        self.notice
            .as_ref()
            .filter(|(notice, at)| {
                notice.starts_with("sending input to ")
                    || now.saturating_sub(*at) < Duration::from_secs(5)
            })
            .map_or_else(Vec::new, |(notice, at)| {
                let safe = crate::terminal::text::strip_terminal_controls(notice);
                let notice = if safe.starts_with("sending input to ") {
                    format!("{safe} · {}s", age_seconds(now, *at))
                } else {
                    safe.into_owned()
                };
                wrap_to_two_lines(&notice, width)
            })
    }

    fn scoped_notice_lines(&self, now: Duration, width: usize, input: bool) -> Vec<String> {
        let same_target = self.input_notice_target == self.active_input_target();
        if self.notice.is_some()
            && (self.notice == self.input_notice) == input
            && (!input || same_target)
        {
            self.active_notice_lines(now, width)
        } else {
            Vec::new()
        }
    }

    fn mark_input_notice(&mut self) {
        self.input_notice = self.notice.clone();
        self.input_notice_target = self.active_input_target();
    }

    fn set_input_notice(&mut self, message: String, now: Duration) {
        self.notice = Some((message, now));
        self.mark_input_notice();
    }

    fn append_footer(&self, frame: &mut Vec<String>, width: usize) {
        let confirm_help = self.keymap.display_help("cluster.confirm", &[]);
        if let Some(prompt) = self.confirmation.prompt(width, &confirm_help) {
            frame.extend(wrap_help(&prompt, width));
            return;
        }
        let mut detail = if self.remote_active.is_some() {
            let input = self.remote_active.as_ref().is_some_and(|target| {
                self.remote_input_enabled
                    && self
                        .remote_session(target)
                        .is_some_and(|(_, session)| session.alive)
            });
            let detail = self.remote_active_detail().unwrap_or_default();
            if input {
                detail
            } else {
                format!("{detail} · Read-only")
            }
        } else if self.ended.is_some() {
            "Input disabled".into()
        } else {
            self.footer(width).join(" · ")
        };
        if let Some(diagnostic) = &self.keymap.diagnostic {
            detail = format!("keymap config: {diagnostic}");
        }
        let hint = self.help_hint();
        let room = width.saturating_sub(visible_width(&hint) + 1);
        let left = ellipsize(&detail, room);
        let line = if width > visible_width(&hint) {
            format!("{}{hint}", pad_to(&left, width - visible_width(&hint)))
        } else {
            ellipsize(&hint, width)
        };
        frame.push(format!("\x1b[48;5;236m{line}\x1b[0m"));
    }

    fn composer_lines(&self, width: usize) -> Vec<String> {
        if self.composer_focused {
            self.composer
                .display_lines(&self.composer_prefix(), width, 3)
        } else {
            Vec::new()
        }
    }

    fn footer_row_count(&self, width: usize) -> usize {
        let mut lines = Vec::new();
        self.append_footer(&mut lines, width);
        lines.len()
    }

    fn remote_leader_detail(&self, member_node: &str, claim: &RemoteTeamLeader) -> Option<String> {
        let primary = self.local_fingerprint.as_deref().map(|node| (node, None));
        let peers = self
            .remote_snapshot
            .nodes
            .iter()
            .map(|peer| (peer.registry_key.as_str(), Some(peer)));
        let leader_node = remote_leader_source(
            claim,
            member_node,
            primary.into_iter().chain(peers),
            |peer, name, instance| match peer {
                Some(peer) => peer.session_state(name, instance),
                None => self.local_session_state(name, instance),
            },
        )?;
        let label = leader_node.map_or(self.node.as_str(), |peer| peer.name.as_str());
        Some(format!(
            "Led by {} / {}",
            crate::terminal::text::strip_terminal_controls(label),
            crate::terminal::text::strip_terminal_controls(&claim.leader.name)
        ))
    }

    fn local_leader_detail(&self, row: &SessionSummary) -> Option<String> {
        let member_node = self.local_fingerprint.as_deref()?;
        let team = row.team.as_ref().filter(|team| team.validate().is_ok())?;
        let claim = team.remote_leader.as_ref()?;
        let instance = row.instance_id.as_deref()?;
        matches!(
            self.local_session_state(&row.name, instance),
            SelectedSession::Current(_)
        )
        .then_some(claim)
        .and_then(|claim| self.remote_leader_detail(member_node, claim))
    }

    /// Local session rows, in display order; empty while the local node is collapsed.
    fn local_tree_rows(&self, width: usize, now: Duration) -> Vec<TreeRow> {
        if !self.expanded {
            return Vec::new();
        }
        let selection = self.current_tree_selection();
        let selected = match selection {
            TreeSelection::LocalSession(index) => {
                self.local_identity(index).filter(|identity| {
                    self.local_view.as_ref().is_some_and(|local| {
                        local.view.entries().iter().any(|entry| {
                            entry.name == identity.0 && entry.instance_id == identity.1
                        })
                    })
                })
            }
            _ => None,
        };
        let content_width =
            u16::try_from(width.saturating_sub(LOCAL_ROW_PREFIX_WIDTH)).unwrap_or(u16::MAX);
        let checked = self
            .local_view
            .as_ref()
            .filter(|local| now.saturating_sub(local.at) < LOCAL_VIEW_TTL)
            .and_then(|local| {
                local
                    .view
                    .validate_for_display(selected, content_width)
                    .ok()
            });
        let entries: HashMap<(&str, &str), &ViewEntry> = checked
            .as_ref()
            .map(|view| {
                view.entries()
                    .iter()
                    .map(|entry| ((entry.name.as_str(), entry.instance_id.as_str()), entry))
                    .collect()
            })
            .unwrap_or_default();
        self.visible_sessions(Some(now))
            .into_iter()
            .map(|index| {
                let session = &self.sessions[index];
                let prefix = format!(
                    "{}    ",
                    if selection == TreeSelection::LocalSession(index) {
                        ">"
                    } else {
                        " "
                    }
                );
                let pending = self.pending_count(session);
                let rendered = self
                    .local_identity(index)
                    .and_then(|identity| entries.get(&identity).copied())
                    .filter(|_| pending == 0);
                let detail = self.local_leader_detail(session);
                match rendered {
                    Some(entry) => TreeRow::View {
                        prefix,
                        lines: entry.lines.clone(),
                        detail,
                    },
                    None => TreeRow::Plain {
                        prefix,
                        label: session.name.clone(),
                        status: session_cell(session.alive, !self.sessions.is_current(), pending),
                        detail,
                    },
                }
            })
            .collect()
    }

    /// Remote node and session rows, in the peer's own rendered order when a
    /// validated view exists, otherwise in List order.
    fn remote_tree_rows(&self, width: usize, now: Duration) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        let query = self.query.as_deref().unwrap_or_default();
        for node in &self.remote_snapshot.nodes {
            let node_matches = query.is_empty() || matches_query(query, &node.name);
            let visible_sessions = self
                .remote_sessions_ordered(node, now)
                .into_iter()
                .filter(|session| self.remote_session_visible(node, session, query))
                .collect::<Vec<_>>();
            let node_attention = node.state != RemoteState::Reachable;
            if (self.attention_only && !node_attention && visible_sessions.is_empty())
                || (!node_matches && visible_sessions.is_empty())
            {
                continue;
            }
            let is_expanded = self.remote_expanded.contains(&node.registry_key);
            let is_selected =
                self.remote_selected == Some(RemoteSelection::Node(node.registry_key.clone()));
            rows.push(TreeRow::Plain {
                prefix: format!(
                    "{}{} ",
                    if is_selected { ">" } else { " " },
                    if is_expanded { "▼" } else { "▶" },
                ),
                label: node.name.clone(),
                status: remote_node_status(node, self.snapshot_wall()),
                detail: None,
            });
            if is_expanded {
                let content_width = u16::try_from(width.saturating_sub(REMOTE_ROW_PREFIX_WIDTH))
                    .unwrap_or(u16::MAX);
                let selected = self.remote_selected_identity_in(&node.registry_key);
                let checked = self
                    .remote_view(&node.registry_key, now)
                    .filter(|view| self.remote_view_matches(&node.registry_key, &view.view))
                    .and_then(|view| view.view.validate_for_display(selected, content_width).ok());
                let entries: HashMap<(&str, &str), &ViewEntry> = checked
                    .as_ref()
                    .map(|view| {
                        view.entries()
                            .iter()
                            .map(|entry| ((entry.name.as_str(), entry.instance_id.as_str()), entry))
                            .collect()
                    })
                    .unwrap_or_default();
                for session in visible_sessions {
                    let prefix = format!(
                        "{}    ",
                        if self.remote_selected_is(
                            &node.registry_key,
                            &session.wire_name,
                            &session.instance_id,
                        ) {
                            ">"
                        } else {
                            " "
                        }
                    );
                    let pending = self.remote_pending_count(node, session);
                    let rendered = entries
                        .get(&(session.wire_name.as_str(), session.instance_id.as_str()))
                        .copied()
                        .filter(|_| pending == 0 && session.last_error.is_none());
                    let detail = node
                        .remote_leader(&session.wire_name, &session.instance_id)
                        .and_then(|claim| self.remote_leader_detail(&node.registry_key, claim));
                    match rendered {
                        Some(entry) => rows.push(TreeRow::View {
                            prefix,
                            lines: entry.lines.clone(),
                            detail,
                        }),
                        None => rows.push(TreeRow::Plain {
                            prefix,
                            label: session.name.clone(),
                            status: remote_program_cell(
                                session.alive,
                                session.last_error.is_some(),
                                pending,
                                (node.state == RemoteState::Reachable)
                                    .then_some(session.program_status.as_ref())
                                    .flatten(),
                                std::time::Instant::now(),
                            ),
                            detail,
                        }),
                    }
                }
            }
        }
        rows
    }

    fn clamp_session_cursor(&mut self) {
        let last = self.sessions.len().saturating_sub(1);
        self.selected = self.selected.min(last);
        self.active = self.active.min(last);
    }

    fn update_node_status(&mut self, endpoint: &Endpoint) {
        let (root, peer) = match self.current_tree_selection() {
            TreeSelection::LocalNode => (true, None),
            TreeSelection::RemoteNode(node) => (false, Some(node)),
            _ => (false, None),
        };
        endpoint.update_status(&mut self.node_status, root, peer);
    }

    fn showing_remote_screen(&self) -> bool {
        self.remote_active.is_some()
            && matches!(
                self.current_tree_selection(),
                TreeSelection::LocalSession(_) | TreeSelection::RemoteSession { .. }
            )
    }

    fn remote_pane(&self, local_header: String, local_screen: &str) -> (String, String) {
        let node_name = match self.current_tree_selection() {
            TreeSelection::LocalNode => Some(self.node.as_str()),
            TreeSelection::RemoteNode(ref key) => self
                .remote_snapshot
                .nodes
                .iter()
                .find(|node| &node.registry_key == key)
                .map(|node| node.name.as_str()),
            _ => None,
        };
        if let Some(name) = node_name {
            return (
                if self.sessions.is_empty()
                    && matches!(self.current_tree_selection(), TreeSelection::LocalNode)
                {
                    format!("Node status · {name} · no sessions")
                } else {
                    format!("{name} · Node status")
                },
                self.node_status.lines().join("\n"),
            );
        }

        match &self.remote_active {
            Some(active) => match self.remote_session(active) {
                Some((node, session)) => (
                    self.attention_label().map_or_else(
                        || "Session".into(),
                        |label| format!("{label} · {} / {}", node.name, session.name),
                    ),
                    session
                        .screen
                        .as_ref()
                        .map(|screen| remote_screen_text(screen, self.file_link_hits))
                        .unwrap_or_default(),
                ),
                None => (local_header, local_screen.into()),
            },
            None => (local_header, local_screen.into()),
        }
    }

    fn remote_active_detail(&self) -> Option<String> {
        let (node, session) = self.remote_session(self.remote_active.as_ref()?)?;
        Some(format!(
            "remote {} · {}{} · {} / {}",
            if session.alive { "live" } else { "ended" },
            remote_state_label(
                node.state,
                last_updated_age(node, self.snapshot_wall()),
                node.last_error.as_deref()
            ),
            session_error_suffix(session.last_error.as_deref()),
            node.name,
            session.name
        ))
    }

    fn attention_label(&self) -> Option<&'static str> {
        let target = self.current_session_target()?;
        let (peer, name, instance) = self.active_input_target()?;
        if peer != target.peer || name != target.name || instance != target.instance {
            return None;
        }
        self.attention.label(&target)
    }

    fn local_pane_header(&self, now: Duration) -> String {
        self.ended.as_ref().map_or_else(
            || {
                self.sessions.get(self.active).map_or_else(
                    || format!("{} · no sessions", self.node),
                    |session| {
                        format!(
                            "{}{} / {} · {} · snapshot {}s ago",
                            self.attention_label()
                                .map_or_else(String::new, |label| format!("{label} · ")),
                            self.node,
                            session.name,
                            if !self.sessions.is_current() {
                                "catalog stale"
                            } else if session.alive {
                                "live"
                            } else {
                                "ended"
                            },
                            age_seconds(now, self.snapshot_at.unwrap_or(now))
                        )
                    },
                )
            },
            |ended| {
                format!(
                    "{} / {} · ended · final snapshot {}s ago",
                    self.node,
                    ended.summary.name,
                    age_seconds(now, ended.captured_at)
                )
            },
        )
    }

    #[cfg(test)]
    fn key(&mut self, code: crossterm::event::KeyCode) -> bool {
        self.key_event(
            crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE),
            Duration::ZERO,
        )
    }

    fn handle_event(&mut self, event: crossterm::event::Event, now: Duration) -> bool {
        match event {
            crossterm::event::Event::Key(key)
                if key.kind == crossterm::event::KeyEventKind::Press =>
            {
                self.key_event(key, now)
            }
            crossterm::event::Event::Paste(text) => {
                if self.composer_focused && self.remote_keys_mode.is_none() {
                    if self.composer_target.is_none() && self.remote_composer_target.is_none() {
                        self.bind_composer_target();
                    }
                    self.composer.insert_text(&text);
                    self.partial_input_confirm_target = None;
                } else if let Some(target) = self.remote_keys_mode.clone() {
                    let mut text = text;
                    loop {
                        let stripped = text.replace("\x1b[200~", "").replace("\x1b[201~", "");
                        if stripped == text {
                            break;
                        }
                        text = stripped;
                    }
                    let bracketed_paste = self
                        .remote_session(&target)
                        .is_some_and(|(_, session)| session.bracketed_paste);
                    let bytes = paste_input(&text, bracketed_paste);
                    self.enqueue_remote_key_bytes(&target, bytes, now);
                }
                false
            }
            _ => false,
        }
    }

    fn key_event(&mut self, event: crossterm::event::KeyEvent, now: Duration) -> bool {
        if self.partial_input_confirm_target.is_some()
            && !self
                .notice
                .as_ref()
                .is_some_and(|(notice, _)| notice == REMOTE_PARTIAL_INPUT_NOTICE)
        {
            self.partial_input_confirm_target = None;
        }
        if let Some(decision) = self.confirmation.handle(matches!(
            self.keymap.resolve("cluster.confirm", event),
            Some("cluster.confirm.accept" | "cluster.confirm.accept_upper")
        )) {
            match decision {
                Decision::Confirmed { name, instance_id } => {
                    let remote = self.remote_close_confirmation.take();
                    self.pending_close = Some(PendingClose {
                        remote_target: remote
                            .as_ref()
                            .map(|target| (target.registry_key.clone(), target.label.clone())),
                        name: remote
                            .as_ref()
                            .map_or_else(|| name.clone(), |target| target.wire_name.clone()),
                        display_name: name.clone(),
                        instance_id,
                    });
                    self.notice = Some((format!("closing {name}"), now));
                }
                Decision::Cancelled => {
                    self.remote_close_confirmation = None;
                    self.notice = Some(("close cancelled".into(), now));
                }
            }
            return false;
        }
        if let Some(target) = self.remote_keys_mode.clone() {
            if self.keymap.resolve("cluster.remote.keys", event) == Some("cluster.remote.back") {
                self.remote_keys_mode = None;
                self.notice = None;
                return false;
            }
            if let Some(bytes) = remote_key_bytes(event) {
                self.enqueue_remote_key_bytes(&target, bytes, now);
            }
            return false;
        }
        if self.composer_focused {
            self.handle_composer_event(event, now);
            return false;
        }
        if self.help_open.get() {
            self.handle_help_key(event);
            return false;
        }
        let context = if self.query.is_some() {
            "cluster.search"
        } else {
            "cluster.tree"
        };
        match self.keymap.resolve(context, event) {
            Some("cluster.detach") => return true,
            Some("cluster.help") => {
                self.help_open.set(true);
                self.help_scroll.set(0);
            }
            Some("cluster.close") => self.handle_close_key(now),
            Some("cluster.search") => self.query = Some(String::new()),
            Some("cluster.attention") => {
                self.attention_only = !self.attention_only;
                self.select_first_visible(now);
            }
            Some("cluster.remote.keys") => self.enter_remote_keys_mode(now),
            Some("cluster.search.clear") => {
                self.query = None;
                self.select_first_visible(now);
            }
            Some("cluster.search.delete") => {
                if let Some(query) = self.query.as_mut() {
                    query.pop();
                }
                self.select_first_visible(now);
            }
            Some("cluster.up") => self.move_selection(false, now),
            Some("cluster.down") => self.move_selection(true, now),
            Some("cluster.left") => self.collapse_tree_selection(),
            Some("cluster.right") => self.expand_tree_selection(),
            Some("cluster.select") => self.enter_selected(now),
            _ if !event.modifiers.intersects(
                crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
            ) =>
            {
                if let (Some(query), crossterm::event::KeyCode::Char(ch)) =
                    (self.query.as_mut(), event.code)
                {
                    query.push(ch);
                    self.select_first_visible(now);
                }
            }
            _ => {}
        }
        false
    }

    fn enter_remote_keys_mode(&mut self, now: Duration) {
        let TreeSelection::RemoteSession {
            node,
            name,
            wire_name,
            instance_id,
        } = self.current_tree_selection()
        else {
            return;
        };
        let target = RemoteSelection::Session {
            node,
            name,
            wire_name,
            instance_id,
        };
        let Some((snapshot, session)) = self.remote_session(&target) else {
            self.notice = Some(("remote session is no longer listed".into(), now));
            return;
        };
        if !self.remote_input_enabled || !session.alive {
            self.notice = Some((
                format!(
                    "remote input disabled: {}/{} is unavailable",
                    snapshot.name, session.name
                ),
                now,
            ));
            return;
        }
        if let RemoteSelection::Session { node, .. } = &target {
            if let Some(refusal) = self.stale_action_refusal(node) {
                self.notice = Some((format!("remote input not sent: {refusal}"), now));
                return;
            }
        }
        self.remote_active = Some(target.clone());
        self.remote_keys_mode = Some(target);
        self.composer_focused = false;
        self.set_remote_composer_target(None, now);
        self.notice = None;
    }

    fn enqueue_remote_key_bytes(
        &mut self,
        target: &RemoteSelection,
        bytes: Vec<u8>,
        now: Duration,
    ) {
        let RemoteSelection::Session { node, .. } = target else {
            return;
        };
        if self.remote_control_disabled.contains(node) {
            self.notice = Some(("remote control disabled on this node".into(), now));
            return;
        }
        if let Some(refusal) = self.stale_action_refusal(node) {
            self.remote_keys_mode = None;
            self.notice = Some((format!("remote input stopped: {refusal}"), now));
            return;
        }
        let Some((node_label, session_name, alive)) =
            self.remote_session(target).map(|(snapshot, session)| {
                (snapshot.name.clone(), session.name.clone(), session.alive)
            })
        else {
            self.remote_keys_mode = None;
            self.notice = Some(("remote session is no longer listed".into(), now));
            return;
        };
        if !alive {
            self.remote_keys_mode = None;
            self.notice = Some((format!("{node_label}/{session_name} has ended"), now));
            return;
        }
        let at = Instant::now();
        if let Some(buffer) = self
            .remote_key_buffers
            .back_mut()
            .filter(|buffer| buffer.target == *target)
        {
            buffer.bytes.extend(bytes);
        } else {
            self.remote_key_buffers.push_back(RemoteKeyBuffer {
                target: target.clone(),
                bytes,
                first_input_at: at,
            });
        }
    }

    fn flush_remote_key_buffer(&mut self, now: Instant, ui_now: Duration) {
        if self.input_queue.sending_batch().is_some() {
            return;
        }
        let Some(buffer) = self.remote_key_buffers.front() else {
            return;
        };
        // Measured from the first buffered key, so steady typing still streams.
        if now.saturating_duration_since(buffer.first_input_at) < REMOTE_KEYS_COALESCE_INTERVAL {
            return;
        }
        let buffer = self
            .remote_key_buffers
            .pop_front()
            .expect("remote key buffer exists");
        let RemoteSelection::Session {
            node,
            name,
            wire_name,
            instance_id,
        } = buffer.target
        else {
            return;
        };
        // Keys may have been buffered while the node was Reachable; the flush
        // can land after it turned stale, so re-check before sending.
        if let Some(refusal) = self.stale_action_refusal(&node) {
            self.remote_key_buffers.retain(|buffer| {
                !matches!(
                    &buffer.target,
                    RemoteSelection::Session { node: queued, .. } if queued == &node
                )
            });
            self.remote_keys_mode = None;
            self.notice = Some((format!("remote input stopped: {refusal}"), ui_now));
            return;
        }
        let selection = RemoteSelection::Session {
            node: node.clone(),
            name,
            wire_name,
            instance_id: instance_id.clone(),
        };
        let Some((node_label, session_name, wire_name, alive)) =
            self.remote_session(&selection).map(|(snapshot, session)| {
                (
                    snapshot.name.clone(),
                    session.name.clone(),
                    session.wire_name.clone(),
                    session.alive,
                )
            })
        else {
            self.notice = Some(("remote session is no longer listed".into(), ui_now));
            return;
        };
        if !alive {
            self.notice = Some((format!("{node_label}/{session_name} has ended"), ui_now));
            return;
        }
        if let Err(error) = self.input_sender.enqueue_remote(
            &mut self.input_queue,
            &node,
            &wire_name,
            &instance_id,
            buffer.bytes,
            now,
        ) {
            self.notice = Some((format!("remote key not queued: {error}"), ui_now));
        }
    }

    fn handle_close_key(&mut self, now: Duration) {
        if self.ended.is_some() {
            self.clear_ended();
            return;
        }
        let Some(selection) = self.remote_selected.as_ref() else {
            if !self.local_node_selected {
                self.prepare_local_close(now);
            }
            return;
        };
        let RemoteSelection::Session {
            node,
            name,
            instance_id,
            ..
        } = selection
        else {
            self.remote_close_confirmation = None;
            self.notice = Some(("select a remote session to close".into(), now));
            return;
        };
        let Some((snapshot, session)) = self.remote_session(selection) else {
            self.notice = Some(("remote session is no longer listed".into(), now));
            return;
        };
        if !session.alive {
            self.notice = Some((format!("{}/{} has already ended", snapshot.name, name), now));
            return;
        }
        if let Some(refusal) = self.stale_action_refusal(node) {
            self.notice = Some((format!("close not requested: {refusal}"), now));
            return;
        }
        let label = &snapshot.name;
        let fingerprint = node.strip_prefix("SHA256:").unwrap_or(node);
        let short_fingerprint = fingerprint.chars().take(6).collect::<String>();
        let prompt = format!("{label}({short_fingerprint})/{name}");
        self.remote_close_confirmation = Some(RemoteCloseTarget {
            registry_key: node.clone(),
            label: label.clone(),
            wire_name: session.wire_name.clone(),
        });
        self.confirmation.begin(prompt, instance_id.clone());
    }

    fn prepare_local_close(&mut self, now: Duration) {
        let Some(session) = self.sessions.get(self.selected) else {
            return;
        };
        if !session.alive {
            self.notice = Some((format!("{} has already ended.", session.name), now));
            return;
        }
        if let Some(refusal) = self.catalog_action_refusal(None) {
            self.notice = Some((format!("close not requested: {refusal}"), now));
            return;
        }
        let Some(instance_id) = session.instance_id.clone() else {
            self.notice = Some(("cannot close: session identity is missing".into(), now));
            return;
        };
        self.active = self.selected;
        self.remote_close_confirmation = None;
        self.confirmation.begin(session.name.clone(), instance_id);
    }

    fn enter_selected(&mut self, now: Duration) {
        let selection = self.current_tree_selection();
        if !self.visible_tree_rows(now).contains(&selection) {
            return;
        }
        match selection {
            TreeSelection::LocalNode => {
                self.expanded = true;
            }
            TreeSelection::RemoteNode(name) => {
                self.remote_expanded.insert(name);
            }
            TreeSelection::RemoteSession {
                node,
                name,
                wire_name,
                instance_id,
            } => {
                self.query = None;
                self.composer_target = None;
                let selection = RemoteSelection::Session {
                    node: node.clone(),
                    name: name.clone(),
                    wire_name: wire_name.clone(),
                    instance_id: instance_id.clone(),
                };
                let can_send = self.remote_input_enabled
                    && self.stale_action_refusal(&node).is_none()
                    && self
                        .remote_session(&selection)
                        .is_some_and(|(_, session)| session.alive);
                if self.remote_input_enabled {
                    if let Some(refusal) = self.stale_action_refusal(&node) {
                        self.notice = Some((format!("remote input not sent: {refusal}"), now));
                    }
                }
                self.remote_active = Some(selection.clone());
                self.composer_focused = can_send;
                let display_label = self
                    .remote_session(&selection)
                    .map(|(snapshot, _)| snapshot.name.clone())
                    .unwrap_or_else(|| node.clone());
                self.set_remote_composer_target(
                    can_send.then_some((node, display_label, name, wire_name, instance_id)),
                    now,
                );
            }
            TreeSelection::LocalSession(selected) => {
                if self
                    .sessions
                    .get(selected)
                    .is_some_and(|session| !session.alive)
                {
                    return;
                }
                self.query = None;
                self.expanded = true;
                self.active = selected;
                self.remote_active = None;
                self.set_remote_composer_target(None, now);
                self.composer_focused = true;
                self.bind_composer_target();
            }
        }
    }

    fn handle_composer_event(&mut self, event: crossterm::event::KeyEvent, now: Duration) {
        if self.composer_target.is_none() && self.remote_composer_target.is_none() {
            self.bind_composer_target();
        }
        self.sync_composer_history();
        match self.composer.handle_key(event, &self.keymap) {
            ComposerAction::None => {
                if self
                    .partial_input_confirm_target
                    .as_ref()
                    .is_some_and(|(_, _, _, confirmed_text)| self.composer.text() != confirmed_text)
                {
                    self.partial_input_confirm_target = None;
                }
            }
            ComposerAction::Cleared => {
                self.partial_input_confirm_target = None;
                if self.remote_composer_target.is_none() {
                    self.composer_target = None;
                }
                self.set_input_notice("draft cleared".into(), now);
            }
            ComposerAction::Detach => {
                self.partial_input_confirm_target = None;
                self.composer_focused = false;
            }
            ComposerAction::Submit(bytes) => {
                if let Some((node, _, _, wire_name, instance_id)) =
                    self.remote_composer_target.clone()
                {
                    let draft = bytes.strip_suffix(b"\r").unwrap_or(&bytes);
                    let target = (
                        node.clone(),
                        wire_name.clone(),
                        instance_id.clone(),
                        String::from_utf8_lossy(draft).into_owned(),
                    );
                    if self.partial_input_confirm_target.as_ref() == Some(&target) {
                        self.partial_input_confirm_target = None;
                        self.enqueue_remote_draft(bytes, now);
                    } else if self.remote_target_may_be_partial(&node, &wire_name, &instance_id) {
                        self.restore_draft(&bytes);
                        self.partial_input_confirm_target = Some(target);
                        self.set_input_notice(REMOTE_PARTIAL_INPUT_NOTICE.into(), now);
                    } else {
                        self.enqueue_remote_draft(bytes, now);
                    }
                } else {
                    self.enqueue_draft(bytes, now);
                }
            }
        }
    }

    fn set_remote_composer_target(
        &mut self,
        target: Option<(String, String, String, String, String)>,
        now: Duration,
    ) {
        if self.remote_composer_target == target {
            return;
        }
        self.partial_input_confirm_target = None;
        let retained = self
            .remote_composer_target
            .as_ref()
            .filter(|_| !self.composer.text().is_empty())
            .map(|(_, node_label, name, _, _)| format!("draft for {node_label}/{name} retained"));
        self.remote_composer_target = target;
        self.sync_composer_history();
        if let Some(notice) = retained {
            self.set_input_notice(notice, now);
        }
    }

    fn remote_target_may_be_partial(&self, node: &str, wire_name: &str, instance_id: &str) -> bool {
        self.has_remote_session(node, wire_name, instance_id)
            && self
                .input_sender
                .has_partial_input_warning_for(node, wire_name, instance_id)
    }

    fn sync_composer_history(&mut self) {
        let history_key = match (&self.remote_composer_target, &self.composer_target) {
            (Some((node, _, _, wire_name, instance)), _) => {
                format!("remote\0{node}\0{wire_name}\0{instance}")
            }
            (None, Some((name, instance))) => format!("local\0{name}\0{instance}"),
            (None, None) => String::new(),
        };
        self.composer.set_history_target(&history_key);
    }

    fn bind_composer_target(&mut self) {
        self.composer_target = self.sessions.get(self.active).and_then(|session| {
            session
                .instance_id
                .as_ref()
                .map(|instance_id| (session.name.clone(), instance_id.clone()))
        });
        self.sync_composer_history();
    }

    fn local_session_state(&self, name: &str, instance_id: &str) -> SelectedSession {
        observe_summary_selection(
            self.sessions.freshness(),
            &self.sessions,
            name,
            Some(instance_id),
        )
    }

    fn enqueue_draft(&mut self, bytes: Vec<u8>, now: Duration) {
        let target = self.composer_target.clone();
        let Some((name, instance_id)) = target else {
            self.restore_draft(&bytes);
            self.set_input_notice("input unavailable: session identity is missing".into(), now);
            return;
        };
        let state = self.local_session_state(&name, &instance_id);
        let refusal = match state {
            SelectedSession::Current(_) => None,
            SelectedSession::Stale => Some("input unavailable: local session catalog is stale"),
            SelectedSession::Unavailable(_) => Some("input unavailable: session is unreachable"),
            SelectedSession::Ended(_) => Some("input disabled: session ended"),
            _ => Some("input unavailable: session identity changed"),
        };
        if let Some(refusal) = refusal {
            self.restore_draft(&bytes);
            self.set_input_notice(refusal.into(), now);
            return;
        }
        match self.composer.enqueue(
            &mut self.input_sender,
            &mut self.input_queue,
            queue::InputTarget {
                remote_node: None,
                name: name.clone(),
                instance_id: instance_id.clone(),
            },
            bytes.clone(),
            Instant::now(),
        ) {
            Ok(()) => self.notice = None,
            Err(error) => {
                self.restore_draft(&bytes);
                self.set_input_notice(format!("input not queued: {error}"), now);
            }
        }
    }

    fn enqueue_remote_draft(&mut self, bytes: Vec<u8>, now: Duration) {
        let Some((node_key, node_label, name, wire_name, instance_id)) =
            self.remote_composer_target.clone()
        else {
            return;
        };
        if self.remote_control_disabled.contains(&node_key) {
            self.restore_draft(&bytes);
            self.set_input_notice(format!("remote control disabled on {node_label}"), now);
            return;
        }
        if let Some(refusal) = self.stale_action_refusal(&node_key) {
            self.restore_draft(&bytes);
            self.set_input_notice(format!("remote input not sent: {refusal}"), now);
            return;
        }
        let selection = RemoteSelection::Session {
            node: node_key.clone(),
            name: name.clone(),
            wire_name: wire_name.clone(),
            instance_id: instance_id.clone(),
        };
        let Some((snapshot, session)) = self.remote_session(&selection) else {
            self.restore_draft(&bytes);
            self.set_input_notice(
                format!("remote input unavailable: {node_label}/{name} is no longer listed"),
                now,
            );
            return;
        };
        let state = snapshot.session_state(&wire_name, &instance_id);
        let refusal = match state {
            SelectedSession::Current(_) => None,
            SelectedSession::Ended(_) => Some(format!(
                "remote input disabled: {node_label}/{name} has ended"
            )),
            _ => Some("input unavailable: session identity changed".into()),
        };
        if let Some(refusal) = refusal {
            self.restore_draft(&bytes);
            self.set_input_notice(refusal, now);
            return;
        }
        let wire_name = session.wire_name.clone();
        match self.composer.enqueue(
            &mut self.input_sender,
            &mut self.input_queue,
            queue::InputTarget {
                remote_node: Some(node_key),
                name: wire_name,
                instance_id,
            },
            bytes.clone(),
            Instant::now(),
        ) {
            Ok(()) => self.notice = None,
            Err(error) => {
                self.restore_draft(&bytes);
                self.set_input_notice(format!("remote input not queued: {error}"), now);
            }
        }
    }

    fn restore_draft(&mut self, bytes: &[u8]) {
        let draft = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        if let Ok(text) = std::str::from_utf8(draft) {
            if self.composer.text() != text {
                self.composer.restore_draft(text);
            }
        }
    }

    fn start_pending(&mut self, now: Duration) {
        self.start_pending_at(now, Instant::now());
    }

    fn start_pending_at(&mut self, now: Duration, at: Instant) {
        self.flush_remote_key_buffer(at, now);
        self.input_sender.begin_due(&mut self.input_queue, at);
        if let Some(batch) = self.input_queue.sending_batch() {
            self.input_delivery_target = Some((
                batch.remote_node.clone(),
                batch.name.clone(),
                batch.instance_id.clone(),
            ));
            if self.partial_input_confirm_target.is_none()
                && !self
                    .notice
                    .as_ref()
                    .is_some_and(|(notice, _)| notice == REMOTE_PASTE_FAILURE_NOTICE)
            {
                let notice = format!("sending input to {}", batch.name);
                if !self
                    .notice
                    .as_ref()
                    .is_some_and(|(current, _)| current == &notice)
                {
                    self.set_input_notice(notice, now);
                }
                self.input_notice_target = self.input_delivery_target.clone();
            }
        }
    }

    #[cfg(test)]
    fn send_pending(
        &mut self,
        path: &Path,
        now: Duration,
        remote_input: Option<&dyn RemoteInputTransport>,
    ) {
        let mut port = remote_input.map(remote_calls::InlinePort::new);
        self.send_pending_via(
            &Endpoint::daemon(path),
            now,
            port.as_mut().map(|port| port as &mut dyn RemotePort),
        );
    }

    /// Send the batch now Sending. A local batch waits for the daemon; a
    /// remote one goes to `port`, and its reply is applied when it arrives.
    fn send_pending_via(
        &mut self,
        endpoint: &Endpoint,
        now: Duration,
        port: Option<&mut dyn RemotePort>,
    ) {
        let batch = self.input_queue.sending_batch();
        // An already dispatched request must still settle. A retained catalog
        // cannot authorize a new send or an ambiguous retry.
        if let Some(batch) = batch.as_ref().filter(|_| !self.remote_input_in_flight) {
            if let Some(reason) = self.catalog_action_refusal(batch.remote_node.as_deref()) {
                let event = self.input_sender.refuse_started(
                    &mut self.input_queue,
                    batch,
                    reason,
                    Instant::now(),
                );
                self.handle_send_event(event, now);
                return;
            }
        }
        let event = match (
            batch.map(|batch| batch.remote_node.is_some() || endpoint.route().is_some()),
            port,
        ) {
            (Some(true), Some(port)) => {
                if !self.remote_input_in_flight {
                    match self.input_sender.prepare_remote_via(
                        &mut self.input_queue,
                        Instant::now(),
                        endpoint.route(),
                    ) {
                        Some(Ok(started)) => {
                            self.remote_input_in_flight = true;
                            let node = started.node.clone();
                            let request = started.request.clone();
                            port.submit(&node, RemoteCall::Input(Box::new(started)), request);
                        }
                        Some(Err(event)) => self.handle_send_event(event, now),
                        None => {}
                    }
                }
                self.apply_remote_replies(port, now);
                return;
            }
            (Some(true), None) => self.input_sender.send_remote_started(
                &mut self.input_queue,
                Instant::now(),
                |_, _| Err(io::Error::other("remote input transport is unavailable")),
            ),
            _ => self
                .input_sender
                .send_started(&mut self.input_queue, Instant::now(), |request| {
                    endpoint.request(request, sender::INPUT_SEND_TIMEOUT)
                }),
        };
        self.handle_send_event(event, now);
    }

    /// How long the loop may wait for input before buffered remote keys are
    /// due to be sent.
    fn input_wait(&self, now: Instant) -> Duration {
        // A remote batch that just started is handed off on the next pass. A
        // local one keeps the old order: the frame shows it before the send.
        if !self.remote_input_in_flight
            && self
                .input_queue
                .sending_batch()
                .is_some_and(|batch| batch.remote_node.is_some())
        {
            return Duration::ZERO;
        }
        match self.remote_key_buffers.front() {
            Some(buffer) if self.input_queue.sending_batch().is_none() => (buffer.first_input_at
                + REMOTE_KEYS_COALESCE_INTERVAL)
                .saturating_duration_since(now)
                .min(INPUT_WAIT),
            _ => INPUT_WAIT,
        }
    }

    fn handle_send_event(&mut self, event: Option<QueueEvent>, now: Duration) {
        let line_outcome = self.composer.apply_receipts(&mut self.input_queue);
        self.uncertain_visible_since.borrow_mut().retain(|key, _| {
            self.input_queue
                .items()
                .any(|batch| batch.state == QueueState::Uncertain && queue_identity(batch) == *key)
        });
        let has_event = event.is_some();
        match event {
            Some(QueueEvent::Sent { .. }) => {
                if self.notice.as_ref().is_none_or(|(notice, _)| {
                    notice.starts_with("sending input to ") || notice == "Input sent"
                }) {
                    self.set_input_notice("Input sent".into(), now);
                }
            }
            Some(QueueEvent::Uncertain { .. }) => {
                self.clear_sending_notice();
            }
            Some(QueueEvent::PasteAborted { .. }) => {
                self.set_input_notice(REMOTE_PASTE_FAILURE_NOTICE.into(), now);
            }
            Some(QueueEvent::RemoteTargetFailed { .. }) => {
                self.set_input_notice(REMOTE_PASTE_FAILURE_NOTICE.into(), now);
            }
            Some(QueueEvent::UnsupportedRequest { reason, .. }) => {
                self.set_input_notice(reason, now);
            }
            Some(QueueEvent::Dropped { reason, .. }) | Some(QueueEvent::Failed { reason, .. }) => {
                self.set_input_notice(reason, now);
            }
            Some(QueueEvent::RemoteControlDisabled { node, .. }) => {
                self.remote_control_disabled.insert(node.clone());
                let label = self
                    .remote_snapshot
                    .nodes
                    .iter()
                    .find(|snapshot| snapshot.registry_key == node)
                    .map(|snapshot| snapshot.name.as_str())
                    .unwrap_or(&node);
                self.set_input_notice(format!("remote control disabled on {label}"), now);
            }
            Some(QueueEvent::RetryScheduled { .. }) | None => {}
        }
        if let Some(notice) = line_outcome.and_then(|outcome| {
            crate::workspace::presentation_policy::Policy::recovery().line_notice(outcome)
        }) {
            self.set_input_notice(notice.into(), now);
        }
        if has_event && self.notice == self.input_notice {
            self.input_notice_target = self.input_delivery_target.clone();
        }
    }

    fn active_input_target(&self) -> Option<(Option<String>, String, String)> {
        if let Some(active) = &self.remote_active {
            let (node, session) = self.remote_session(active)?;
            return Some((
                Some(node.registry_key.clone()),
                session.wire_name.clone(),
                session.instance_id.clone(),
            ));
        }
        let session = self.sessions.get(self.active)?;
        Some((None, session.name.clone(), session.instance_id.clone()?))
    }

    fn visible_pane_queue(&self, now: Duration) -> impl DoubleEndedIterator<Item = &PendingBatch> {
        let target = self.active_input_target();
        self.visible_queue(now).filter(move |batch| {
            target.as_ref().is_some_and(|(node, name, instance)| {
                batch.remote_node == *node && batch.name == *name && batch.instance_id == *instance
            })
        })
    }

    fn visible_queue(&self, now: Duration) -> impl DoubleEndedIterator<Item = &PendingBatch> {
        self.input_queue.items().filter(move |batch| {
            batch.state != QueueState::Sent
                && (batch.state != QueueState::Uncertain
                    || self
                        .uncertain_visible_since
                        .borrow()
                        .get(&queue_identity(batch))
                        .is_none_or(|at| now.saturating_sub(*at) < Duration::from_secs(5)))
        })
    }

    fn mark_uncertain_visible(&self, batch: &PendingBatch, now: Duration) {
        if batch.state == QueueState::Uncertain {
            self.uncertain_visible_since
                .borrow_mut()
                .entry(queue_identity(batch))
                .or_insert(now);
        }
    }

    fn clear_sending_notice(&mut self) {
        if self
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.starts_with("sending input to "))
        {
            self.notice = None;
        }
    }

    fn visible_sessions(&self, now: Option<Duration>) -> Vec<usize> {
        let query = self.query.as_deref().unwrap_or_default();
        let node_matches = query.is_empty() || matches_query(query, &self.node);
        let mut visible: Vec<usize> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| {
                let attention = is_attention(AttentionSignals {
                    ended: !session.alive,
                    pending_input: self.pending_count(session) > 0,
                    ..AttentionSignals::default()
                });
                let name_matches = node_matches || matches_query(query, &session.name);
                (!self.attention_only || attention) && name_matches
            })
            .map(|(index, _)| index)
            .collect();
        if let Some(order) = self.local_order(now) {
            let positions: HashMap<(&str, &str), usize> = order
                .iter()
                .enumerate()
                .map(|(position, (name, instance))| ((name.as_str(), instance.as_str()), position))
                .collect();
            visible.sort_by_key(|index| {
                self.local_identity(*index)
                    .and_then(|identity| positions.get(&identity).copied())
                    .unwrap_or(usize::MAX)
            });
        }
        visible
    }

    fn select_first_visible(&mut self, now: Duration) {
        let visible = self.visible_tree_rows(now);
        if !visible.contains(&self.current_tree_selection()) {
            if let Some(selection) = visible
                .iter()
                .find(|s| matches!(s, TreeSelection::LocalSession(_)))
                .or_else(|| visible.first())
                .cloned()
            {
                self.set_tree_selection(selection);
            }
        }
    }

    fn move_selection(&mut self, down: bool, now: Duration) {
        let visible = self.visible_tree_rows(now);
        let current = self.current_tree_selection();
        let Some(position) = visible.iter().position(|selection| *selection == current) else {
            self.select_first_visible(now);
            return;
        };
        let next = if down {
            (position + 1).min(visible.len().saturating_sub(1))
        } else {
            position.saturating_sub(1)
        };
        self.set_tree_selection(visible[next].clone());
    }

    fn collapse_tree_selection(&mut self) {
        match self.current_tree_selection() {
            TreeSelection::LocalNode | TreeSelection::LocalSession(_) => {
                self.expanded = false;
                self.set_tree_selection(TreeSelection::LocalNode);
            }
            TreeSelection::RemoteNode(node) => {
                self.remote_expanded.remove(&node);
            }
            TreeSelection::RemoteSession { node, .. } => {
                self.remote_expanded.remove(&node);
                self.set_tree_selection(TreeSelection::RemoteNode(node));
            }
        }
    }

    fn expand_tree_selection(&mut self) {
        match self.current_tree_selection() {
            TreeSelection::LocalNode => self.expanded = true,
            TreeSelection::LocalSession(_) => self.expanded = true,
            TreeSelection::RemoteNode(node) => {
                self.remote_expanded.insert(node);
            }
            TreeSelection::RemoteSession { node, .. } => {
                self.remote_expanded.insert(node);
            }
        }
    }

    fn pending_count(&self, session: &SessionSummary) -> usize {
        self.input_queue
            .items()
            .filter(|batch| {
                batch.name == session.name
                    && matches!(batch.state, QueueState::Waiting | QueueState::Sending)
            })
            .count()
    }

    fn remote_pending_count(
        &self,
        node: &RemoteNodeSnapshot,
        session: &RemoteSessionSnapshot,
    ) -> usize {
        self.input_queue
            .items()
            .filter(|batch| {
                batch.remote_node.as_deref() == Some(node.registry_key.as_str())
                    && batch.name == session.wire_name
                    && batch.instance_id == session.instance_id
                    && matches!(batch.state, QueueState::Waiting | QueueState::Sending)
            })
            .count()
    }

    fn footer(&self, width: usize) -> Vec<String> {
        if let Some(query) = &self.query {
            return vec![format!(
                "search: {}",
                ellipsize(query, width.saturating_sub(8))
            )];
        }
        let mut lines = Vec::new();
        if let Some(detail) = self.selection_detail() {
            lines.extend(wrap_help(&format!("· {detail}"), width));
        }
        if self.attention_only {
            lines.push("attention".into());
        }
        lines
    }

    /// The bound help key and any available sidebar switch.
    fn help_hint(&self) -> String {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let hint = self.keymap.display_help("cluster.tree", &["cluster.help"]);
        let hint = if hint.is_empty() {
            "? help".into()
        } else {
            hint
        };
        let hint = if self.conversation_key(KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE)) {
            format!("F7 conversation · {hint}")
        } else {
            hint
        };
        let hint = if self.overview_available() {
            format!("F8 Chat · {hint}")
        } else {
            hint
        };
        let drive_key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
        if self.drive.as_ref().is_some_and(|sidebar| !sidebar.visible)
            && self.keymap.resolve("cluster.tree", drive_key).is_none()
            && self.keymap.resolve("cluster.runtime", drive_key).is_none()
        {
            format!("d Drive · {hint}")
        } else {
            hint
        }
    }

    /// The selected remote node or session in words, so the one-cell status
    /// column never hides its reason. Local selection detail stays in the pane
    /// header, where the active session already shows it.
    fn selection_detail(&self) -> Option<String> {
        match self.current_tree_selection() {
            TreeSelection::LocalNode | TreeSelection::LocalSession(_) => None,
            TreeSelection::RemoteNode(registry_key) => {
                let node = self
                    .remote_snapshot
                    .nodes
                    .iter()
                    .find(|node| node.registry_key == registry_key)?;
                Some(format!(
                    "{} · {}",
                    node.name,
                    remote_state_label(
                        node.state,
                        last_updated_age(node, self.snapshot_wall()),
                        node.last_error.as_deref()
                    )
                ))
            }
            TreeSelection::RemoteSession {
                node,
                name,
                wire_name,
                instance_id,
            } => {
                let selection = RemoteSelection::Session {
                    node,
                    name,
                    wire_name,
                    instance_id,
                };
                let (node, session) = self.remote_session(&selection)?;
                Some(format!(
                    "{}/{} · {}{} · {}",
                    node.name,
                    session.name,
                    session_status(
                        if session.alive { "live" } else { "ended" },
                        self.remote_pending_count(node, session),
                    ),
                    session_error_suffix(session.last_error.as_deref()),
                    remote_state_label(
                        node.state,
                        last_updated_age(node, self.snapshot_wall()),
                        node.last_error.as_deref()
                    )
                ))
            }
        }
    }

    fn composer_prefix(&self) -> String {
        "Remuda > ".into()
    }

    #[cfg(test)]
    fn composer_line(&self) -> String {
        crate::terminal::text::strip_terminal_controls(
            &self
                .composer
                .display_lines(&self.composer_prefix(), usize::MAX, 1)
                .join(""),
        )
        .into_owned()
    }

    fn select_target(&mut self, target: Option<&str>) -> io::Result<()> {
        let Some(target) = target else { return Ok(()) };
        if self.is_node_target(target) {
            return self.select_node(target);
        }
        let Some((node, session)) = self.split_target(target) else {
            return Err(io::Error::other("target must be node or node/session"));
        };
        if !self.local_targets.iter().any(|identity| identity == node) {
            let remote = self.resolve_remote_node(node)?;
            let session = remote
                .sessions
                .iter()
                .find(|item| item.name == session)
                .ok_or_else(|| {
                    io::Error::other(format!("session {session} was not found on {node}"))
                })?;
            let selection = RemoteSelection::Session {
                node: remote.registry_key.clone(),
                name: session.name.clone(),
                wire_name: session.wire_name.clone(),
                instance_id: session.instance_id.clone(),
            };
            self.remote_expanded.insert(remote.registry_key.clone());
            self.remote_selected = Some(selection.clone());
            self.remote_active = Some(selection);
            return Ok(());
        }
        self.selected = self
            .sessions
            .iter()
            .position(|item| item.name == session)
            .ok_or_else(|| {
                io::Error::other(format!("session {session} was not found on {node}"))
            })?;
        self.active = self.selected;
        self.remote_selected = None;
        self.local_node_selected = false;
        Ok(())
    }

    /// A whole known identity, or a word without '/', names a node rather
    /// than a session. Fingerprints may contain '/', so check them first.
    fn is_node_target(&self, target: &str) -> bool {
        !target.contains('/')
            || self.local_targets.iter().any(|identity| identity == target)
            || self
                .remote_snapshot
                .nodes
                .iter()
                .any(|node| node.registry_key == target)
    }

    fn resolve_remote_node(&self, node: &str) -> io::Result<&RemoteNodeSnapshot> {
        if let Some(exact) = self
            .remote_snapshot
            .nodes
            .iter()
            .find(|snapshot| snapshot.registry_key == node)
        {
            return Ok(exact);
        }
        let mut matches = self.remote_snapshot.nodes.iter().filter(|snapshot| {
            crate::cluster::membership::addressing::node_label(&snapshot.registry_key) == node
        });
        let remote = matches
            .next()
            .ok_or_else(|| io::Error::other(format!("node {node} was not found")))?;
        if matches.next().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("node label {node} is ambiguous; use the fingerprint"),
            ));
        }
        Ok(remote)
    }

    /// `cluster remote NODE` is that node's session picker, as plain `remuda`
    /// is locally: its group is the one expanded and its first session is
    /// highlighted, but nothing is opened until Enter.
    fn select_node(&mut self, node: &str) -> io::Result<()> {
        if self.local_targets.iter().any(|identity| identity == node) {
            self.expanded = true;
            self.local_node_selected = false;
            self.remote_selected = None;
            return Ok(());
        }
        let remote = self.resolve_remote_node(node)?;
        let registry_key = remote.registry_key.clone();
        let first = remote
            .sessions
            .iter()
            .find(|session| session.alive)
            .or_else(|| remote.sessions.first())
            .map(|session| RemoteSelection::Session {
                node: registry_key.clone(),
                name: session.name.clone(),
                wire_name: session.wire_name.clone(),
                instance_id: session.instance_id.clone(),
            });
        self.expanded = false;
        self.remote_expanded.insert(registry_key.clone());
        self.remote_selected = Some(first.unwrap_or(RemoteSelection::Node(registry_key)));
        Ok(())
    }

    /// True once a node target can be shown: the node is known and its first
    /// session list has arrived (or it has none).
    fn node_target_ready(&self, target: &str) -> bool {
        self.local_targets.iter().any(|identity| identity == target)
            || self
                .resolve_remote_node(target)
                .is_ok_and(|node| !node.sessions.is_empty() || node.last_updated_at.is_some())
    }

    fn split_target<'a>(&self, target: &'a str) -> Option<(&'a str, &'a str)> {
        // Fingerprints can contain '/'; prefer a known identity before the
        // legacy first-slash split, preserving slashes in session names too.
        let identity = self
            .local_targets
            .iter()
            .chain(
                self.remote_snapshot
                    .nodes
                    .iter()
                    .map(|node| &node.registry_key),
            )
            .filter(|identity| {
                target
                    .strip_prefix(identity.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            })
            .max_by_key(|identity| identity.len());
        identity
            .map(|identity| {
                let (node, session) = target.split_at(identity.len());
                (node, &session[1..])
            })
            .or_else(|| target.split_once('/'))
    }

    fn set_local_identity(
        &mut self,
        fingerprint: &str,
        aliases: &std::collections::BTreeMap<String, String>,
    ) {
        let hostname = self.local_targets[0].clone();
        self.local_fingerprint = Some(fingerprint.into());
        self.local_targets = vec![
            hostname.clone(),
            crate::cluster::membership::addressing::node_label(fingerprint),
            fingerprint.into(),
        ];
        self.node = aliases
            .get(fingerprint)
            .cloned()
            .unwrap_or_else(|| crate::cluster::membership::addressing::node_label(fingerprint));
    }
}

fn visible_remote_pane_lines(
    pane_body: &str,
    remote_active: bool,
    screen_rows: usize,
) -> Vec<&str> {
    let mut pane_lines = pane_body.lines().collect::<Vec<_>>();
    if remote_active {
        while pane_lines
            .last()
            .is_some_and(|line| visually_blank_line(line))
        {
            pane_lines.pop();
        }
    }
    let first_visible = if remote_active {
        pane_lines.len().saturating_sub(screen_rows)
    } else {
        0
    };
    pane_lines
        .iter()
        .skip(first_visible)
        .take(screen_rows)
        .copied()
        .collect()
}

fn visually_blank_line(line: &str) -> bool {
    if !line.contains('\x1b') {
        return line.trim().is_empty();
    }
    let mut chars = line.chars();
    let mut parser = vt100::Parser::new(2, 2, 0);
    let mut decorated = false;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            // Only generated SGR is expected here. Unknown controls keep the row.
            let mut sgr = String::from("\x1b[H\x1b");
            if chars.next() != Some('[') {
                return false;
            }
            sgr.push('[');
            loop {
                let Some(code) = chars.next() else {
                    return false;
                };
                sgr.push(code);
                if code == 'm' {
                    break;
                }
                if !code.is_ascii_digit() && code != ';' {
                    return false;
                }
            }
            // Probe the current attributes in one cell without allocating a full row.
            sgr.push(' ');
            parser.process(sgr.as_bytes());
            let cell = parser.screen().cell(0, 0).expect("one-cell style probe");
            decorated =
                cell.bgcolor() != vt100::Color::Default || cell.inverse() || cell.underline();
        } else if !ch.is_whitespace() || decorated {
            return false;
        }
    }
    true
}

/// Raw mode clears OPOST, so a bare `\n` only moves down and every row staircases right.
fn terminal_frame(frame: &str) -> String {
    frame.replace("\r\n", "\n").replace('\n', "\r\n")
}

// vt100 stores one base scalar plus combining marks in each cell; diffs inherit that cell limit.
fn present(prev: Option<&vt100::Screen>, next: &vt100::Screen) -> Vec<u8> {
    let mut output = match prev {
        Some(prev) if prev.size() == next.size() => next.contents_diff(prev),
        _ => {
            let mut output = b"\x1b[2J\x1b[H".to_vec();
            output.extend(next.contents_formatted());
            output
        }
    };
    // vt100's ANSI formatter omits OSC metadata. Repaint linked rows after
    // its normal diff, preserving the cursor and attributes it established.
    let (rows, cols) = next.size();
    let mut linked_rows = (0..rows)
        .filter(|&row| {
            (0..cols).any(|col| {
                next.cell(row, col)
                    .is_some_and(|cell| cell.hyperlink().is_some())
            })
        })
        .peekable();
    if linked_rows.peek().is_some() {
        let cells = crate::session::pty::styled_cells_in(next, rows, cols);
        output.extend_from_slice(b"\x1b7");
        for row in linked_rows {
            output.extend(format!("\x1b[{};1H\x1b[0m", row + 1).bytes());
            output.extend(styled_screen_row(&cells[usize::from(row)]).bytes());
        }
        output.extend_from_slice(b"\x1b8");
    }
    output
}

const FULL_REPAINT_INTERVAL: Duration = Duration::from_secs(5);

fn present_with_recovery(
    prev: Option<&vt100::Screen>,
    next: &vt100::Screen,
    now: Duration,
    last_full: &mut Duration,
) -> Vec<u8> {
    let full = prev.is_none_or(|screen| screen.size() != next.size())
        || now.saturating_sub(*last_full) >= FULL_REPAINT_INTERVAL;
    if full {
        *last_full = now;
    }
    present(if full { None } else { prev }, next)
}

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";

/// Hand one frame to the terminal inside synchronized output (#621), attempting
/// a single write call; a short write is continued. On failure, END is resent.
fn write_frame(out: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(SYNC_BEGIN.len() + frame.len() + SYNC_END.len());
    bytes.extend_from_slice(SYNC_BEGIN);
    bytes.extend_from_slice(frame);
    bytes.extend_from_slice(SYNC_END);
    let result = out.write_all(&bytes).and_then(|()| out.flush());
    if result.is_err() {
        let _ = out.write_all(SYNC_END);
        let _ = out.flush();
    }
    result
}

/// Ends synchronized output when the TUI returns or unwinds, whatever the
/// last frame write did.
struct SyncReset<W: Write>(W);

impl<W: Write> Drop for SyncReset<W> {
    fn drop(&mut self) {
        let _ = self.0.write_all(SYNC_END);
        let _ = self.0.flush();
    }
}

/// Stdout for frames. On Unix a duplicate of fd 1, bypassing the LineWriter
/// that would split a frame at its last line feed; elsewhere buffered stdout.
#[cfg(unix)]
fn frame_writer() -> io::Result<Box<dyn Write>> {
    use std::os::fd::AsFd as _;
    let fd = io::stdout().as_fd().try_clone_to_owned()?;
    Ok(Box::new(std::fs::File::from(fd)))
}

#[cfg(not(unix))]
fn frame_writer() -> io::Result<Box<dyn Write>> {
    Ok(Box::new(io::stdout()))
}

const MAX_TERMINAL_COLS: u16 = 512;
const MAX_TERMINAL_ROWS: u16 = 256;
const MAX_TERMINAL_CELLS: u32 = 131_072;

fn normalized_terminal_size(cols: u16, rows: u16) -> (u16, u16) {
    let cols = cols.clamp(1, MAX_TERMINAL_COLS);
    let max_rows =
        u16::try_from((MAX_TERMINAL_CELLS / u32::from(cols)).min(u32::from(MAX_TERMINAL_ROWS)))
            .expect("maximum terminal rows fit in u16");
    let rows = rows.clamp(1, max_rows);
    (cols, rows)
}

const INPUT_WAIT: Duration = Duration::from_millis(250);
const REMOTE_CHECK: Duration = Duration::from_millis(25);

/// Wait up to `limit` (at most INPUT_WAIT) for input; return false early once
/// the generation differs from `seen`, read before this frame's sync (#622).
/// Input is polled first each slice, so a remote change never starves it.
fn wait_for_input_or_remote(
    clock: &dyn Clock,
    mut poll: impl FnMut(Duration) -> io::Result<bool>,
    generation: impl Fn() -> u64,
    seen: u64,
    limit: Duration,
) -> io::Result<bool> {
    let deadline = clock.now() + limit.min(INPUT_WAIT);
    loop {
        let left = deadline.saturating_sub(clock.now());
        if left.is_zero() {
            return Ok(false);
        }
        if poll(left.min(REMOTE_CHECK))? {
            return Ok(true);
        }
        if generation() != seen {
            return Ok(false);
        }
    }
}

fn resize_requires_full_repaint(event: &crossterm::event::Event) -> bool {
    matches!(event, crossterm::event::Event::Resize(_, _))
}

fn age_seconds(now: Duration, since: Duration) -> u64 {
    now.saturating_sub(since).as_secs()
}

fn remote_state_label(
    state: RemoteState,
    age: Option<Duration>,
    last_error: Option<&str>,
) -> String {
    let reason = last_error.map(|error| {
        if error.contains("supply --addr") {
            "no address known".to_owned()
        } else {
            crate::terminal::text::strip_terminal_controls(error)
                .chars()
                .take(80)
                .collect()
        }
    });
    match state {
        RemoteState::Reachable => "reachable".into(),
        RemoteState::Stale => age.map_or_else(
            || {
                format!(
                    "stale · sync age unknown{}",
                    reason_suffix(reason.as_deref())
                )
            },
            |age| {
                format!(
                    "stale · sync {}s ago{}",
                    age.as_secs(),
                    reason_suffix(reason.as_deref())
                )
            },
        ),
        RemoteState::Reconnecting => age.map_or_else(
            || format!("reconnecting{}", reason_suffix(reason.as_deref())),
            |age| {
                format!(
                    "reconnecting · last sync {}s ago{}",
                    age.as_secs(),
                    reason_suffix(reason.as_deref())
                )
            },
        ),
        RemoteState::Unreachable => age.map_or_else(
            || format!("unreachable{}", reason_suffix(reason.as_deref())),
            |age| {
                format!(
                    "unreachable · no fresh data for {}s{}",
                    age.as_secs(),
                    reason_suffix(reason.as_deref())
                )
            },
        ),
    }
}

fn reason_suffix(reason: Option<&str>) -> String {
    reason.map_or_else(String::new, |reason| format!(" · {reason}"))
}

fn session_error_suffix(error: Option<&str>) -> String {
    error.map_or_else(String::new, |error| {
        let safe: String = crate::terminal::text::strip_terminal_controls(error)
            .chars()
            .take(80)
            .collect();
        format!(" · {safe}")
    })
}

fn remote_screen_text(
    screen: &remuda_core::session::agent::ScreenSnapshot,
    file_links: bool,
) -> String {
    screen
        .cells
        .iter()
        .map(|row| preview_screen_row(row, file_links))
        .collect::<Vec<_>>()
        .join("\n")
}

fn styled_screen_row(row: &[StyledCell]) -> String {
    preview_screen_row(row, false)
}

fn preview_screen_row(row: &[StyledCell], file_links: bool) -> String {
    let safe: Vec<_> = row
        .iter()
        .map(|cell| {
            let mut cell = cell.clone();
            cell.text = crate::terminal::text::strip_terminal_controls(&cell.text).into_owned();
            if file_links
                && cell.hyperlink.as_deref().is_some_and(|uri| {
                    matches!(
                        crate::terminal::links::Target::parse(uri),
                        Some(crate::terminal::links::Target::File(_))
                    )
                })
            {
                cell.underline = true;
            }
            cell
        })
        .collect();
    render_preview_row(&safe, file_links)
}

struct EmptyRemoteSource;

impl RemoteSource for EmptyRemoteSource {
    fn snapshot(&self) -> RemoteSnapshot {
        RemoteSnapshot::default()
    }
}

fn truncate(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    let mut chars = text.chars();
    let mut styled = false;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            styled = true;
            out.push(ch);
            for code in chars.by_ref() {
                out.push(code);
                if code == 'm' {
                    break;
                }
            }
        } else {
            used += UnicodeWidthChar::width(ch).unwrap_or(0);
            if used > width {
                break;
            }
            out.push(ch);
        }
    }
    if styled {
        out.push_str("\x1b[0m");
    }
    out
}

fn pad_to(text: &str, width: usize) -> String {
    let w = visible_width(text);
    format!("{text}{}", " ".repeat(width.saturating_sub(w)))
}

/// Keep the selected tree row visible without redesigning the tree. The two
/// header rows stay pinned; the body scrolls only as far as needed.
fn scroll_tree_to_selection(lines: Vec<String>, rows: usize) -> Vec<String> {
    const HEADER: usize = 2;
    if lines.len() <= rows {
        return lines;
    }
    let Some(selected) = lines.iter().position(|line| line.starts_with('>')) else {
        return lines;
    };
    if rows <= HEADER + 2 {
        // Too short for both headers and a window: keep the selected row and
        // spend any remaining row on an off-screen indicator.
        if rows == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(rows);
        if selected > 0 && rows >= 2 {
            out.push("… earlier".into());
        }
        out.push(lines[selected].clone());
        if selected + 1 < lines.len() && out.len() < rows {
            out.push("… more".into());
        }
        out.truncate(rows);
        return out;
    }
    let body = &lines[HEADER..];
    let capacity = rows - HEADER - 2;
    if capacity == 0 {
        return lines;
    }
    let selected_body = selected.saturating_sub(HEADER);
    let start = selected_body
        .saturating_sub(capacity.saturating_sub(1))
        .min(body.len().saturating_sub(capacity));
    let end = (start + capacity).min(body.len());
    let mut out = Vec::with_capacity(rows);
    out.extend_from_slice(&lines[..HEADER]);
    if start > 0 {
        out.push("… earlier".into());
    }
    out.extend_from_slice(&body[start..end]);
    if end < body.len() {
        out.push("… more".into());
    }
    out
}

fn tree_row_lines(row: &TreeRow, width: usize) -> Vec<String> {
    let (prefix, detail, mut lines) = match row {
        TreeRow::Plain {
            prefix,
            label,
            status,
            detail,
        } => (
            prefix,
            detail,
            vec![tree_label_line(prefix, label, status, width)],
        ),
        TreeRow::View {
            prefix,
            lines,
            detail,
        } => {
            let prefix_width = UnicodeWidthStr::width(prefix.as_str());
            let content_width =
                u16::try_from(width.saturating_sub(prefix_width)).unwrap_or(u16::MAX);
            let continuation = " ".repeat(prefix_width);
            let mut rendered = Vec::with_capacity(lines.len());
            for (index, line) in lines.iter().enumerate() {
                // A stacked view's trailing blank line is spacing for the herd
                // list, not a tree row; keeping it would crowd out selection.
                if index > 0 && line.is_empty() {
                    continue;
                }
                let row_prefix = if rendered.is_empty() {
                    prefix.as_str()
                } else {
                    continuation.as_str()
                };
                rendered.push(format!(
                    "{row_prefix}{}",
                    remuda_core::workspace::session_view::fit_session_row(line, content_width)
                ));
            }
            (prefix, detail, rendered)
        }
    };
    if let Some(detail) = detail {
        let indent = UnicodeWidthStr::width(prefix.as_str());
        lines.push(format!(
            "{}{}",
            " ".repeat(indent),
            ellipsize(detail, width.saturating_sub(indent)),
        ));
    }
    lines
}

fn tree_label_line(prefix: &str, label: &str, status: &str, width: usize) -> String {
    let prefix_width = UnicodeWidthStr::width(prefix);
    let available = width.saturating_sub(prefix_width + 1 + visible_width(status));
    let label = ellipsize(label, available);
    let label = crate::terminal::text::strip_terminal_controls(&label);
    let label_style = if prefix.starts_with('>') {
        "\x1b[1;7;36m"
    } else {
        "\x1b[1m"
    };
    let status = status_style(status).map_or_else(
        || status.to_string(),
        |style| format!("{style}{status}\x1b[0m"),
    );
    format!("{prefix}{status} {label_style}{label}\x1b[0m")
}

/// Green for healthy, yellow for transition, red for stopped or unreachable.
fn status_style(status: &str) -> Option<&'static str> {
    match status.chars().next()? {
        '●' => Some("\x1b[1;32m"),
        '~' | '?' => Some("\x1b[33m"),
        '!' | 'x' | '-' => Some("\x1b[31m"),
        _ => None,
    }
}

/// The status cell: one ASCII glyph, then a pending count that never shifts the column.
fn session_cell(alive: bool, has_error: bool, pending: usize) -> String {
    let glyph = if has_error {
        ERROR_GLYPH
    } else {
        session_glyph(alive)
    };
    if pending == 0 {
        glyph.to_string()
    } else {
        format!("{glyph} +{pending}")
    }
}

fn remote_program_cell(
    alive: bool,
    has_error: bool,
    pending: usize,
    status: Option<&crate::workspace::catalog::remote::RemoteProgramStatus>,
    now: std::time::Instant,
) -> String {
    use remuda_core::session::agent::ProgramState;
    if !alive || has_error {
        return session_cell(alive, has_error, pending);
    }
    let glyph =
        status
            .filter(|value| value.is_fresh_at(now))
            .map(|value| match value.status.state {
                ProgramState::Working => '◉',
                ProgramState::Idle => '○',
                ProgramState::Blocked => '!',
                ProgramState::Done => '✓',
                ProgramState::Error => 'x',
                ProgramState::Unknown => session_glyph(alive),
            });
    match (glyph, pending) {
        (Some(glyph), 0) => glyph.to_string(),
        (Some(glyph), count) => format!("{glyph} +{count}"),
        (None, _) => session_cell(alive, has_error, pending),
    }
}

// Crossterm names the raw Ctrl-backslash byte Ctrl-4. Other command
// equivalences must never enter transport (BS, LF and NUL stay distinct).
fn remote_key_bytes(mut event: crossterm::event::KeyEvent) -> Option<Vec<u8>> {
    if event
        .modifiers
        .contains(crossterm::event::KeyModifiers::CONTROL)
        && event.code == crossterm::event::KeyCode::Char('4')
    {
        event.code = crossterm::event::KeyCode::Char('\\');
    }
    to_bytes(event)
}

fn remote_keys_hint(node: &str, session: &str, width: usize, help: &str) -> Vec<String> {
    let prefix = "KEYS ";
    let suffix = format!(" · {help}");
    let target = format!("{node}/{session}");
    if UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(suffix.as_str()) <= width {
        let available = width.saturating_sub(
            UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(suffix.as_str()),
        );
        vec![format!("{prefix}{}{suffix}", ellipsize(&target, available))]
    } else {
        let mut lines = wrap_help(help, width);
        lines.push(format!(
            "{prefix}{}",
            ellipsize(&target, width.saturating_sub(prefix.len()))
        ));
        lines
    }
}

/// Status legend shared by the help screen, so a glyph is never a guess.
pub fn legend_lines(width: usize) -> Vec<String> {
    wrap_help(
        "● live/reachable · ~ connecting/reconnecting · ! error · \
         x unreachable · - ended · ? stale/unknown",
        width.saturating_sub(2),
    )
    .into_iter()
    .map(|line| format!("  {line}"))
    .collect()
}

/// Every cluster binding plus the status legend, wrapped for `width`.
pub fn help_lines(keymap: &crate::terminal::keybindings::Snapshot, width: usize) -> Vec<String> {
    const CONTEXTS: [&str; 7] = [
        "cluster.tree",
        "cluster.search",
        "cluster.composer",
        "cluster.confirm",
        "cluster.remote.keys",
        "cluster.runtime",
        "cluster.help",
    ];
    let mut lines = vec![
        "remuda · cluster help".to_string(),
        String::new(),
        "keys".into(),
    ];
    for context in CONTEXTS {
        let rows = keymap.help_rows(context);
        if rows.is_empty() {
            continue;
        }
        lines.push(format!("  {context}"));
        for (key, help) in rows {
            for line in wrap_help(&format!("{key} {help}"), width.saturating_sub(4)) {
                lines.push(format!("    {line}"));
            }
        }
    }
    lines.push(String::new());
    lines.push("status".into());
    lines.extend(legend_lines(width));
    lines
}

/// A height-sized window over the help text, with the scroll clamped to its end.
pub fn help_window(lines: &[String], scroll: usize, height: usize) -> (Vec<String>, usize) {
    let height = height.max(1);
    let scroll = scroll.min(lines.len().saturating_sub(height));
    let mut window: Vec<String> = lines.iter().skip(scroll).take(height).cloned().collect();
    window.resize(height, String::new());
    (window, scroll)
}

// Wrap every effective control; wide Unicode and long user keys must not be clipped.
fn wrap_help(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_owned()
        } else {
            format!("{line} {word}")
        };
        if UnicodeWidthStr::width(candidate.as_str()) <= width.max(1) {
            line = candidate;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        let mut used = 0;
        for ch in word.chars() {
            let size = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + size > width.max(1) && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(ch);
            used += size;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn ellipsize(text: &str, width: usize) -> String {
    if UnicodeWidthStr::width(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut result = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + ch_width + 1 > width {
            break;
        }
        result.push(ch);
        used += ch_width;
    }
    result.push('…');
    result
}

fn wrap_to_two_lines(text: &str, width: usize) -> Vec<String> {
    let words = text.split_whitespace().collect::<Vec<_>>();
    let mut first = String::new();
    let mut next_word = 0;
    while let Some(word) = words.get(next_word) {
        let candidate = if first.is_empty() {
            (*word).to_string()
        } else {
            format!("{first} {word}")
        };
        if candidate.chars().count() > width {
            break;
        }
        first = candidate;
        next_word += 1;
    }
    if next_word == words.len() {
        return vec![first];
    }

    let mut second = String::new();
    let mut tail_word = words.len();
    while tail_word > next_word {
        let word = words[tail_word - 1];
        let candidate = if second.is_empty() {
            word.to_string()
        } else {
            format!("{word} {second}")
        };
        if candidate.chars().count() > width {
            break;
        }
        second = candidate;
        tail_word -= 1;
    }
    if tail_word > next_word {
        let candidate = format!("… {second}");
        if candidate.chars().count() <= width {
            second = candidate;
        }
    }
    vec![first, second]
}

fn queue_identity(batch: &PendingBatch) -> QueueIdentity {
    batch.identity()
}

fn queue_line(batch: &PendingBatch) -> String {
    let bytes = batch.bytes.strip_suffix(b"\r").unwrap_or(&batch.bytes);
    let text = String::from_utf8_lossy(bytes);
    let text = crate::terminal::text::strip_terminal_controls(&text);
    let label = match batch.state {
        QueueState::Waiting => "waiting",
        QueueState::Sending => "sending",
        QueueState::Sent => "sent",
        QueueState::Uncertain => "uncertain",
        QueueState::Dropped => "dropped",
        QueueState::Failed => "failed",
    };
    let status = crate::terminal::text::strip_terminal_controls(&batch.status);
    let detail = match batch.state {
        QueueState::Waiting if status == "waiting to send" => "".to_string(),
        QueueState::Sending | QueueState::Sent => "".to_string(),
        _ => format!(" ({status})"),
    };
    format!("{label:<9} · {text}{detail}")
}

fn session_status(status: &str, pending_count: usize) -> String {
    if pending_count == 0 {
        status.into()
    } else {
        format!("{status} · pending input {pending_count}")
    }
}

fn list(endpoint: &Endpoint) -> io::Result<Vec<SessionSummary>> {
    match endpoint
        .request(&Request::List, UI_REQUEST_TIMEOUT)
        .map_err(io::Error::other)?
    {
        Response::Sessions(sessions) => Ok(sessions),
        Response::Error(error) => Err(io::Error::other(error)),
        other => Err(io::Error::other(format!(
            "unexpected List response: {other:?}"
        ))),
    }
}

/// The same rendered list the herd TUI shows, including Butler decorations.
/// Read-only and optional: a missing or unsupported view keeps plain rows.
fn local_session_view(endpoint: &Endpoint, width: u16) -> Option<SessionView> {
    match endpoint.request(&Request::RenderedSessionList { width }, UI_REQUEST_TIMEOUT) {
        Ok(Response::RenderedSessionList(view)) => Some(view),
        _ => None,
    }
}

/// Refresh the local name list and, when expanded, its decorated view. A node
/// that just failed `List` does not spend a second timeout on the view.
fn sync_local_list(
    ui: &mut ClusterUi,
    endpoint: &Endpoint,
    local_views: &mut LocalViewLoader,
    now: Duration,
) {
    let result = ui
        .catalog_refresh
        .collect(|| list(endpoint))
        .expect("synchronous cluster TUI owns the local catalog refresh lane");
    match result {
        Ok(current) => {
            ui.sessions_synced(current, now);
            sync_local_view(ui, endpoint, local_views, now);
        }
        // `List` already waited; do not add a second timeout on a stalled node.
        Err(_) => {
            ui.sessions.mark_stale();
            ui.local_view_failed();
        }
    }
}

fn sync_local_view(
    ui: &mut ClusterUi,
    endpoint: &Endpoint,
    loader: &mut LocalViewLoader,
    now: Duration,
) {
    if !ui.sessions.is_current() {
        return;
    }
    if let Some((requested_at, result)) = loader.take_reply() {
        ui.apply_local_view(result, requested_at, now);
    }
    if ui.expanded && ui.local_view_due(now) && loader.idle() {
        ui.local_view_requested_at = Some(now);
        if !loader.request(endpoint, now) {
            ui.local_view_failed();
        }
    }
}

fn screen(
    endpoint: &Endpoint,
    name: &str,
    instance: Option<&str>,
    clock: &dyn Clock,
) -> io::Result<(String, Duration, Option<String>)> {
    let response = endpoint.capture(name, instance)?;
    let captured_at = clock.now();
    match response {
        Response::StyledScreen {
            rows,
            wrapped,
            instance_id,
            ..
        } => {
            use crate::session::preview::{expand_preview_rows, PreviewOutput};
            let cells = expand_preview_rows(&rows, &wrapped, PreviewOutput::Terminal, false)
                .map_err(|reason| io::Error::new(io::ErrorKind::InvalidData, reason))?;
            Ok((
                cells
                    .iter()
                    .map(|row| styled_screen_row(row))
                    .collect::<Vec<_>>()
                    .join("\n"),
                captured_at,
                instance_id,
            ))
        }
        Response::Error(error) => Err(io::Error::other(error)),
        other => Err(io::Error::other(format!(
            "unexpected CaptureStyled response: {other:?}"
        ))),
    }
}

/// Run the local tree. Call [`run_with_remote_source`] when a transport-backed
/// source is available to show remote nodes as well.
pub fn run(path: &Path, node: &str, target: Option<&str>) -> io::Result<()> {
    run_with_remote_source(path, node, target, &EmptyRemoteSource)
}

/// Run the cluster tree with a remote snapshot source and the cluster Input client.
/// Its snapshot method must return promptly; polling belongs outside the TUI loop.
pub fn run_with_remote_source(
    path: &Path,
    node: &str,
    target: Option<&str>,
    source: &dyn RemoteSource,
) -> io::Result<()> {
    run_with_remote_selection_and_input(
        path,
        node,
        target,
        source,
        &RemotePollSelection::default(),
        system_remote_input(),
    )
}

/// Run the cluster tree with a read-only snapshot source and a separate
/// selection signal for transport-owned polling.
pub fn run_with_remote_selection(
    path: &Path,
    node: &str,
    target: Option<&str>,
    source: &dyn RemoteSource,
    selection: &RemotePollSelection,
) -> io::Result<()> {
    run_with_remote_selection_and_input(
        path,
        node,
        target,
        source,
        selection,
        system_remote_input(),
    )
}

fn system_remote_input() -> Option<Arc<dyn RemoteInputTransport>> {
    crate::cluster::remote::ClusterRemoteInput::system()
        .ok()
        .map(|input| Arc::new(input) as Arc<dyn RemoteInputTransport>)
}

/// Run the cluster tree with remote snapshots and optional remote input.
pub fn run_with_remote_input(
    path: &Path,
    node: &str,
    target: Option<&str>,
    source: &dyn RemoteSource,
    remote_input: Option<Arc<dyn RemoteInputTransport>>,
) -> io::Result<()> {
    run_with_remote_selection_and_input(
        path,
        node,
        target,
        source,
        &RemotePollSelection::default(),
        remote_input,
    )
}

/// Run the cluster tree with separate remote polling and input transports.
pub fn run_with_remote_selection_and_input(
    path: &Path,
    node: &str,
    target: Option<&str>,
    source: &dyn RemoteSource,
    selection: &RemotePollSelection,
    remote_input: Option<Arc<dyn RemoteInputTransport>>,
) -> io::Result<()> {
    let documents = tui_documents::Subscription::new(path, tui_documents::Scope::Cluster);
    run_endpoint(
        Endpoint::daemon(path),
        node,
        target,
        source,
        selection,
        remote_input,
        &documents,
    )
}

pub(crate) fn run_ssh(
    workspace: &crate::connection::ssh::SshWorkspace,
    root: Arc<crate::session::port::RemotePort>,
    documents: &tui_documents::Subscription,
) -> io::Result<()> {
    let (poller, transport) = crate::connection::ssh::catalog_and_input(workspace)?;
    poller.start()?;
    let endpoint = Endpoint::Ssh {
        workspace: workspace.clone(),
        root,
    };
    run_endpoint(
        endpoint,
        workspace.destination(),
        None,
        poller.source().as_ref(),
        &poller.selection(),
        Some(transport),
        documents,
    )
}

fn run_endpoint(
    endpoint: Endpoint,
    node: &str,
    target: Option<&str>,
    source: &dyn RemoteSource,
    selection: &RemotePollSelection,
    remote_input: Option<Arc<dyn RemoteInputTransport>>,
    documents: &tui_documents::Subscription,
) -> io::Result<()> {
    let terminal_mode = RawMode::enable()?;
    let sync_reset = SyncReset(io::stdout());
    let mut paste_capture = BracketedPasteCapture::new(io::stdout());
    let clock = crate::platform::clock::SystemClock::new();
    let result = {
        let mut runtime = ClusterTuiRuntime {
            clock: &clock,
            paste_capture: &mut paste_capture,
            documents,
        };
        run_loop(
            &endpoint,
            node,
            target,
            source,
            selection,
            remote_input,
            &mut runtime,
        )
    };
    drop(paste_capture);
    drop(sync_reset);
    drop(terminal_mode);
    result
}

/// Read one local-only frame through the existing List and CaptureStyled IPC.
pub fn read_frame(
    path: &Path,
    node: &str,
    target: Option<&str>,
    cols: u16,
    rows: u16,
) -> io::Result<String> {
    let clock = crate::platform::clock::SystemClock::new();
    let endpoint = Endpoint::daemon(path);
    let mut ui = ClusterUi::new(node, list(&endpoint)?, clock.now());
    ui.set_keymap(
        crate::terminal::keybindings::fetch(path, Duration::from_secs(3))
            .map_err(io::Error::other)?,
    );
    if let Some(view) = local_session_view(&endpoint, LOCAL_VIEW_WIDTH) {
        ui.local_view_synced(view, clock.now());
    }
    ui.select_target(target)?;
    let body = match ui.sessions.get(ui.active) {
        Some(session) => {
            let (body, captured_at, _) = screen(
                &endpoint,
                &session.name,
                session.instance_id.as_deref(),
                &clock,
            )?;
            ui.capture_completed(captured_at);
            body
        }
        None => String::new(),
    };
    Ok(ui.render(cols, rows, &body, &clock))
}

struct ClusterTuiRuntime<'a> {
    clock: &'a dyn Clock,
    paste_capture: &'a mut BracketedPasteCapture<io::Stdout>,
    documents: &'a tui_documents::Subscription,
}

fn capture_local_pane(
    ui: &mut ClusterUi,
    endpoint: &Endpoint,
    clock: &dyn Clock,
) -> Option<String> {
    if let Some(ended) = &ui.ended {
        return Some(ended.screen.clone());
    }
    if ui.remote_active.is_some() {
        return None;
    }
    let session = ui.sessions.get(ui.active)?.clone();
    let (captured, captured_at, instance_id) = screen(
        endpoint,
        &session.name,
        session.instance_id.as_deref(),
        clock,
    )
    .ok()?;
    if instance_id == session.instance_id
        && ui.record_capture(&session, captured.clone(), captured_at)
    {
        Some(captured)
    } else {
        ui.notice = Some((
            format!("{} restarted; screen was not refreshed", session.name),
            clock.now(),
        ));
        None
    }
}

fn resize_active_pane(
    ui: &mut ClusterUi,
    endpoint: &Endpoint,
    remote_calls: Option<&mut RemoteDispatcher>,
    cols: u16,
    rows: u16,
    now: Duration,
) {
    ui.resize_pane_routed(
        cols,
        rows,
        now,
        remote_calls.map(|port| port as &mut dyn RemotePort),
        endpoint.route(),
        |request| endpoint.request(request, UI_REQUEST_TIMEOUT),
    );
}

#[derive(Default)]
struct FileMouseCapture(bool);

impl FileMouseCapture {
    fn set(&mut self, enable: bool) -> io::Result<()> {
        if enable != self.0 {
            if enable {
                crossterm::execute!(io::stdout(), crossterm::event::EnableMouseCapture)?;
            } else {
                crossterm::execute!(io::stdout(), crossterm::event::DisableMouseCapture)?;
            }
            self.0 = enable;
        }
        Ok(())
    }
}

impl Drop for FileMouseCapture {
    fn drop(&mut self) {
        let _ = self.set(false);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewPane {
    Terminal,
    Document,
}

#[derive(Clone, Copy)]
enum PreviewLayout {
    Split {
        terminal_cols: u16,
        document_cols: u16,
    },
    Terminal,
    Document {
        tree_cols: u16,
        document_cols: u16,
    },
}

impl PreviewLayout {
    fn terminal_cols(self, cols: u16) -> Option<u16> {
        match self {
            Self::Split { terminal_cols, .. } => Some(terminal_cols),
            Self::Terminal => Some(cols),
            Self::Document { .. } => None,
        }
    }
}

use crate::workspace::presentation_policy::DriveIntent;

struct DocumentPreview {
    terminal_percent: Option<u8>,
    sidebar_intent: Option<DriveIntent>,
    result: Option<mpsc::Receiver<Result<String, String>>>,
    presentation: Option<DocumentRequest>,
    content: Option<Result<String, String>>,
    offset: usize,
    focus: PreviewPane,
    maximized: Option<PreviewPane>,
    origin: Option<RemoteSelection>,
    title: String,
}

impl DocumentPreview {
    fn load_link(
        connection: tui_documents::TerminalConnection,
        origin: RemoteSelection,
        uri: String,
        loading: Arc<AtomicBool>,
    ) -> Option<Self> {
        let RemoteSelection::Session {
            node,
            wire_name,
            instance_id,
            ..
        } = origin.clone()
        else {
            return None;
        };
        Self::load("Linked file".into(), Some(origin), loading, move || {
            connection
                .read_peer_file(
                    &node,
                    &wire_name,
                    &instance_id,
                    &uri,
                    crate::cluster::operator::browser::OPEN_DOCUMENT_MAX_BYTES,
                )
                .map_err(|error| error.to_string())
        })
    }

    fn load_sidebar(
        connection: tui_documents::TerminalConnection,
        uri: String,
        size: Option<u64>,
        loading: Arc<AtomicBool>,
    ) -> Option<Self> {
        let link = remuda_client_core::terminal_links::DriveLink {
            document: remuda_core::drive::VfsUri::parse(&uri).ok()?,
            fragment: None,
            evidence: None,
        };
        let mut preview = Self::load_drive(connection, link, size, loading)?;
        preview.sidebar_intent = Some(
            crate::workspace::presentation_policy::Policy::from_variable(
                "REMUDA_BROWSER_DRIVE_OPEN_LUA",
            )
            .drive_open(),
        );
        Some(preview)
    }

    fn load_drive(
        connection: tui_documents::TerminalConnection,
        link: remuda_client_core::terminal_links::DriveLink,
        size: Option<u64>,
        loading: Arc<AtomicBool>,
    ) -> Option<Self> {
        use tui_documents::MAX_TEXT_BYTES;
        let title = tui_documents::filename(&link.document.path);
        Self::load(title, None, loading, move || {
            if size.is_some_and(|size| size > MAX_TEXT_BYTES) {
                return Err("Text preview is limited to 1 MiB.".into());
            }
            connection
                .read_drive(&link)
                .map_err(|error| error.to_string())
        })
    }

    fn load(
        title: String,
        origin: Option<RemoteSelection>,
        loading: Arc<AtomicBool>,
        read: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) -> Option<Self> {
        if loading.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (send, result) = mpsc::sync_channel(1);
        let finished = loading.clone();
        if std::thread::Builder::new()
            .name("cluster-document".into())
            .spawn(move || {
                let content = read().and_then(|bytes| {
                    String::from_utf8(bytes)
                        .map_err(|_| "This file needs a graphical document viewer.".to_owned())
                });
                let _ = send.send(content);
                finished.store(false, Ordering::Release);
            })
            .is_err()
        {
            loading.store(false, Ordering::Release);
            return None;
        }
        Some(Self {
            result: Some(result),
            presentation: None,
            content: None,
            offset: 0,
            terminal_percent: crate::workspace::presentation_policy::Policy::layout()
                .terminal_percent(false),
            sidebar_intent: None,
            focus: PreviewPane::Document,
            maximized: None,
            origin,
            title,
        })
    }

    fn from_delivery(request: DocumentRequest, text: String) -> Self {
        Self {
            title: tui_documents::filename(&request.uri),
            result: None,
            presentation: Some(request),
            content: Some(Ok(text)),
            offset: 0,
            terminal_percent: crate::workspace::presentation_policy::Policy::layout()
                .terminal_percent(false),
            sidebar_intent: None,
            focus: PreviewPane::Document,
            maximized: None,
            origin: None,
        }
    }

    fn layout(&self, ui: &ClusterUi, cols: u16, now: Duration) -> PreviewLayout {
        const MIN_DOCUMENT_COLS: u16 = 28;
        let native = (cols / 3).max(MIN_DOCUMENT_COLS);
        let document_cols = self.terminal_percent.map_or(native, |percent| {
            let preferred = (u32::from(cols) * u32::from(100 - percent) / 100) as u16;
            preferred.clamp(
                MIN_DOCUMENT_COLS,
                cols.saturating_sub(SPLIT_MIN_COLS as u16 + 1)
                    .max(MIN_DOCUMENT_COLS),
            )
        });
        let terminal_cols = cols.saturating_sub(document_cols + 1);
        let can_split = usize::from(terminal_cols) >= SPLIT_MIN_COLS;
        match self
            .maximized
            .or_else(|| (!can_split).then_some(self.focus))
        {
            None => PreviewLayout::Split {
                terminal_cols,
                document_cols,
            },
            Some(PreviewPane::Terminal) => PreviewLayout::Terminal,
            Some(PreviewPane::Document) => {
                let tree_cols = if usize::from(cols) >= SPLIT_MIN_COLS {
                    ui.tree_width(usize::from(cols), now) as u16
                } else {
                    0
                };
                let document_cols = cols - tree_cols - u16::from(tree_cols != 0);
                PreviewLayout::Document {
                    tree_cols,
                    document_cols,
                }
            }
        }
    }

    fn poll_content(&mut self) {
        if self.content.is_none() {
            self.content = self
                .result
                .as_ref()
                .and_then(|result| result.try_recv().ok());
        }
        if let Some(content) = &self.content {
            let intent = self.sidebar_intent.take();
            if content.is_ok()
                && self.focus == PreviewPane::Document
                && intent == Some(DriveIntent::DocumentOnly)
            {
                self.maximized = Some(PreviewPane::Document);
            }
        }
    }

    fn document_lines(&mut self, cols: u16, rows: u16) -> Vec<String> {
        self.poll_content();
        let header = if self.focus == PreviewPane::Document {
            "> "
        } else {
            ""
        };
        let title = format!("{header}{}", self.title);
        let body = match &self.content {
            Some(Ok(body)) => body.as_str(),
            Some(Err(error)) => error,
            None => "Loading from the source node…",
        };
        tui_documents::lines(&title, body, self.offset, cols, rows)
    }

    fn terminal_navigation(ui: &ClusterUi) -> bool {
        ui.remote_keys_mode.is_none()
            && !ui.composer_focused
            && ui.query.is_none()
            && !ui.help_open.get()
            && !ui.confirmation.pending()
    }

    fn frame(
        &mut self,
        layout: PreviewLayout,
        ui: &ClusterUi,
        cols: u16,
        rows: u16,
        screen: &str,
        clock: &dyn Clock,
    ) -> String {
        let body_rows = rows.saturating_sub(1).max(1);
        let now = clock.now();
        let mut lines = match layout {
            PreviewLayout::Split {
                terminal_cols,
                document_cols,
            } => {
                let terminal = ui.render(terminal_cols, body_rows, screen, clock);
                let document = self.document_lines(document_cols, body_rows);
                join_preview_columns(terminal.lines(), terminal_cols, document, body_rows)
            }
            PreviewLayout::Terminal => ui
                .render(cols, body_rows, screen, clock)
                .lines()
                .map(str::to_owned)
                .collect(),
            PreviewLayout::Document {
                tree_cols,
                document_cols,
            } => {
                let document = self.document_lines(document_cols, body_rows);
                if tree_cols == 0 {
                    document
                } else {
                    let tree = scroll_tree_to_selection(
                        ui.tree_lines(usize::from(tree_cols), now),
                        usize::from(body_rows),
                    );
                    join_preview_columns(
                        tree.iter().map(String::as_str),
                        tree_cols,
                        document,
                        body_rows,
                    )
                }
            }
        };
        if rows > 1 {
            lines.resize(usize::from(body_rows), String::new());
            let hint = if self.focus == PreviewPane::Terminal && !Self::terminal_navigation(ui) {
                "Terminal input"
            } else if self.maximized.is_some() {
                "z restore split"
            } else {
                "z maximize pane · Tab switch pane"
            };
            let hint = if self.focus == PreviewPane::Document {
                format!("{hint} · ↑/↓ scroll · Esc back")
            } else {
                hint.to_owned()
            };
            lines.push(truncate(&hint, usize::from(cols)));
        } else {
            lines.truncate(1);
        }
        lines.join("\n")
    }

    /// Returns whether the workspace consumed the event and whether to close the preview.
    fn event(
        &mut self,
        event: &crossterm::event::Event,
        ui: &ClusterUi,
        rows: u16,
    ) -> (bool, bool) {
        use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
        let document_focused = self.focus == PreviewPane::Document;
        let Event::Key(key) = event else {
            return (document_focused, false);
        };
        if key.kind != KeyEventKind::Press {
            return (document_focused, false);
        }
        if !document_focused {
            let terminal_binding = ui.keymap.resolve("cluster.tree", *key).is_some()
                || ui.keymap.resolve("cluster.runtime", *key).is_some();
            if !Self::terminal_navigation(ui) || terminal_binding {
                return (false, false);
            }
        }
        if key.modifiers != KeyModifiers::NONE {
            return (document_focused, false);
        }
        match key.code {
            KeyCode::Char('z') => {
                self.sidebar_intent = None;
                self.maximized = if self.maximized.is_some() {
                    None
                } else {
                    Some(self.focus)
                };
            }
            KeyCode::Tab if self.maximized.is_none() => {
                self.sidebar_intent = None;
                self.focus = if document_focused {
                    PreviewPane::Terminal
                } else {
                    PreviewPane::Document
                };
            }
            _ if !document_focused => return (false, false),
            KeyCode::Esc => return (true, true),
            _ => {
                let body = self
                    .content
                    .as_ref()
                    .and_then(|content| content.as_ref().ok());
                if let Some(body) = body {
                    self.offset =
                        tui_documents::scroll(body, self.offset, key.code, rows.saturating_sub(1));
                }
            }
        }
        (true, false)
    }
}

fn join_preview_columns<'a>(
    mut left: impl Iterator<Item = &'a str>,
    left_cols: u16,
    right: Vec<String>,
    rows: u16,
) -> Vec<String> {
    let left_cols = usize::from(left_cols);
    (0..usize::from(rows))
        .map(|row| {
            let left = truncate(left.next().unwrap_or(""), left_cols);
            let right = right.get(row).map_or("", String::as_str);
            format!("{}│{right}", pad_to(&left, left_cols))
        })
        .collect()
}

fn drive_event(
    ui: &mut ClusterUi,
    event: &crossterm::event::Event,
    terminal_preview_focused: bool,
) -> Option<drive::Action> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    if !DocumentPreview::terminal_navigation(ui) {
        return None;
    }
    let Event::Key(key) = event else { return None };
    if key.kind != KeyEventKind::Press || key.modifiers != KeyModifiers::NONE {
        return None;
    }
    let binding = ui.keymap.resolve("cluster.tree", *key);
    if ui.keymap.resolve("cluster.runtime", *key).is_some() {
        return None;
    }
    let sidebar = ui.drive.as_mut()?;
    if key.code == KeyCode::Char('d') && binding.is_none() {
        sidebar.toggle();
        return Some(drive::Action::Handled);
    }
    if !sidebar.visible || matches!(binding, Some("cluster.help" | "cluster.detach")) {
        return None;
    }
    if terminal_preview_focused && matches!(binding, Some("cluster.select" | "cluster.remote.keys"))
    {
        return None;
    }
    if key.code == KeyCode::Esc {
        sidebar.visible = false;
        return Some(drive::Action::Handled);
    }
    Some(sidebar.key(key.code))
}

enum WorkspaceEvent {
    Quit,
    Ignored,
    Handled,
    PreviewChanged,
}

fn workspace_event(
    ui: &mut ClusterUi,
    file_preview: &mut Option<DocumentPreview>,
    event: &crossterm::event::Event,
    rows: u16,
    file_loading: &Arc<AtomicBool>,
    connection: &tui_documents::TerminalConnection,
) -> WorkspaceEvent {
    if ui
        .drive
        .as_mut()
        .is_some_and(|drive| drive.upload_event(event, &ui.keymap))
    {
        return WorkspaceEvent::Handled;
    }
    if let Some(preview) = file_preview {
        let (handled, close) = preview.event(event, ui, rows);
        if close {
            *file_preview = None;
            return WorkspaceEvent::PreviewChanged;
        }
        if handled {
            return WorkspaceEvent::Handled;
        }
    }
    let terminal_focused = file_preview
        .as_ref()
        .is_some_and(|preview| preview.focus == PreviewPane::Terminal);
    match drive_event(ui, event, terminal_focused) {
        None => WorkspaceEvent::Ignored,
        Some(drive::Action::Handled) => WorkspaceEvent::Handled,
        Some(drive::Action::Open { uri, size }) => {
            let Some(preview) =
                DocumentPreview::load_sidebar(connection.clone(), uri, size, file_loading.clone())
            else {
                return WorkspaceEvent::Handled;
            };
            *file_preview = Some(preview);
            WorkspaceEvent::PreviewChanged
        }
    }
}

fn open_conversation(
    ui: &mut ClusterUi,
    key: crossterm::event::KeyEvent,
    conversations: &mut conversation::Conversations,
    policy: &crate::workspace::presentation_policy::Policy,
    now: Duration,
) -> bool {
    use crate::workspace::presentation_policy::{SessionOpen, SessionOpenIntent};
    use crossterm::event::{KeyCode, KeyEventKind};

    let explicit = ui.conversation_key(key);
    let activate = !explicit
        && policy.configured()
        && ui.inbox_available
        && ui.ended.is_none()
        && DocumentPreview::terminal_navigation(ui)
        && ui.drive.as_ref().is_none_or(|sidebar| !sidebar.visible)
        && key.kind == KeyEventKind::Press
        && key.code == KeyCode::Enter
        && key.modifiers.is_empty()
        && ui.keymap.resolve("cluster.tree", key) == Some("cluster.select")
        && ui.keymap.resolve("cluster.runtime", key).is_none();

    if (!explicit && !activate)
        || !ui
            .visible_tree_rows(now)
            .contains(&ui.current_tree_selection())
    {
        return false;
    }
    let Some(target) = ui
        .current_session_target()
        .filter(|target| conversations.supports(target))
    else {
        if explicit {
            ui.notice = Some((
                "Select an available session to open its conversation".into(),
                now,
            ));
        }
        return explicit;
    };
    if activate
        && policy.reopen(SessionOpen { compact: false }, ui.modes.previous(&target))
            != SessionOpenIntent::Conversation
    {
        ui.modes.remember(&target, false);
        return false;
    }

    // Select the preview without entering terminal input. The native
    // activation handler still owns the terminal route and its key bindings.
    match ui.current_tree_selection() {
        TreeSelection::LocalSession(index) => {
            ui.active = index;
            ui.remote_active = None;
        }
        TreeSelection::RemoteSession { .. } => ui.remote_active = ui.remote_selected.clone(),
        _ => return false,
    }
    ui.modes.remember(&target, true);
    conversations.activate(target);
    true
}

fn render_conversation(
    ui: &ClusterUi,
    conversations: &mut conversation::Conversations,
    cols: u16,
    rows: u16,
    now: Duration,
) -> String {
    if usize::from(cols) < SPLIT_MIN_COLS {
        return conversations.frame(cols, rows).unwrap_or_default();
    }
    let tree_cols = ui.tree_width(usize::from(cols), now) as u16;
    let tree = scroll_tree_to_selection(
        ui.tree_lines(usize::from(tree_cols), now),
        usize::from(rows),
    );
    let chat = conversations
        .frame(cols - tree_cols - 1, rows)
        .unwrap_or_default();
    join_preview_columns(
        tree.iter().map(String::as_str),
        tree_cols,
        chat.lines().map(str::to_owned).collect(),
        rows,
    )
    .join("\n")
}

use crate::workspace::presentation_policy::{
    ReviewExit, ReviewPresentation, ReviewScript, ReviewStart,
};

struct ConversationDocument {
    exit: ReviewPresentation,
    split: Option<(bool, u8)>,
    target: Selection,
    link: Option<conversation::DocumentLink>,
    preview: DocumentPreview,
    presentation: Option<crate::workspace::presentation_policy::ReviewPresentation>,
}

impl ConversationDocument {
    fn split_width(cols: u16) -> bool {
        usize::from(cols.saturating_sub((cols / 3).max(28) + 1)) >= SPLIT_MIN_COLS
    }

    fn poll(&mut self, cols: u16) -> Result<(), String> {
        use crate::workspace::presentation_policy::ReviewLayout;
        self.preview.poll_content();
        match &self.preview.content {
            Some(Err(error)) => return Err(error.clone()),
            Some(Ok(_)) => {}
            None => return Ok(()),
        }
        if let Some(presentation) = self.presentation.take() {
            if Self::split_width(cols) {
                match presentation.ready() {
                    ReviewLayout::DocumentOnly => {
                        self.preview.maximized = Some(PreviewPane::Document)
                    }
                    ReviewLayout::FocusConversation => self.preview.focus = PreviewPane::Terminal,
                    ReviewLayout::FocusDocument => self.preview.focus = PreviewPane::Document,
                    ReviewLayout::Split {
                        vertical,
                        chat_percent,
                        focus_chat,
                    } => {
                        self.split = Some((vertical, chat_percent));
                        self.preview.focus = if focus_chat {
                            PreviewPane::Terminal
                        } else {
                            PreviewPane::Document
                        };
                    }
                    ReviewLayout::AlongsideConversation => {}
                }
            }
        }
        Ok(())
    }

    fn render(
        &mut self,
        ui: Option<&ClusterUi>,
        conversations: &mut conversation::Conversations,
        cols: u16,
        rows: u16,
        now: Duration,
    ) -> String {
        if self.preview.maximized == Some(PreviewPane::Document) || !Self::split_width(cols) {
            let mut document = self.preview.document_lines(cols, rows.saturating_sub(1));
            document.push("Esc back to conversation".into());
            return document.join("\n");
        }
        let mut chat_frame = |width, height| match ui {
            Some(ui) => render_conversation(ui, conversations, width, height, now),
            None => conversations
                .panel_frame(width, height, false)
                .unwrap_or_default(),
        };
        if let Some((true, percent)) = self.split.filter(|_| rows >= 14) {
            let top = ((u32::from(rows) * u32::from(percent) / 100) as u16).clamp(6, rows - 6);
            let mut lines = chat_frame(cols, top)
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            lines.resize(usize::from(top), String::new());
            lines.extend(self.preview.document_lines(cols, rows - top - 1));
            lines.push("Tab focus · Esc back".into());
            return lines.join("\n");
        }
        let document_cols = match self.split {
            Some((false, percent)) => ((u32::from(cols) * u32::from(100 - percent) / 100) as u16)
                .max(28)
                .min(cols - 30),
            _ => (cols / 3).max(28),
        };
        let chat_cols = cols - document_cols - 1;
        let chat = chat_frame(chat_cols, rows);
        let mut document = self
            .preview
            .document_lines(document_cols, rows.saturating_sub(1));
        document.push("Tab focus · Esc back".into());
        join_preview_columns(chat.lines(), chat_cols, document, rows).join("\n")
    }

    fn event(&mut self, event: &crossterm::event::Event, cols: u16, rows: u16) -> (bool, bool) {
        use crossterm::event::{Event, KeyCode, KeyEventKind};
        let focused = self.preview.focus == PreviewPane::Document
            || self.preview.maximized.is_some()
            || !Self::split_width(cols);
        let Event::Key(key) = event else {
            return (focused, false);
        };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return (focused, false);
        }
        if key.code == KeyCode::Tab && self.preview.maximized.is_none() && Self::split_width(cols) {
            self.presentation = None;
            self.preview.focus = if focused {
                PreviewPane::Terminal
            } else {
                PreviewPane::Document
            };
            return (true, false);
        }
        if !focused {
            return (false, false);
        }
        if key.code == KeyCode::Esc {
            return (true, true);
        }
        if let Some(Ok(body)) = self.preview.content.as_ref() {
            self.preview.offset =
                tui_documents::scroll(body, self.preview.offset, key.code, rows.saturating_sub(1));
        }
        (true, false)
    }
}

fn is_file_link(cell: &vt100::Cell) -> bool {
    cell.hyperlink().is_some_and(|uri| {
        matches!(
            crate::terminal::links::Target::parse(uri),
            Some(crate::terminal::links::Target::File(_))
        )
    })
}

pub(super) struct ReviewPane {
    waiting: Option<(conversation::DocumentLink, ReviewScript)>,
    document: Option<ConversationDocument>,
    review_policy: crate::workspace::presentation_policy::Policy,
}
impl ReviewPane {
    pub(super) fn new() -> Self {
        Self {
            waiting: None,
            document: None,
            review_policy: crate::workspace::presentation_policy::Policy::from_variable(
                "REMUDA_BROWSER_REVIEW_LUA",
            ),
        }
    }
    pub(super) fn clear(&mut self) {
        self.waiting = None;
        self.document = None;
    }
    pub(super) fn local_frame(
        &mut self,
        conversations: &mut conversation::Conversations,
        cols: u16,
        rows: u16,
    ) -> Option<String> {
        self.poll(conversations, cols);
        if let Some(doc) = &mut self.document {
            Some(
                doc.render(None, conversations, cols, rows, Duration::ZERO)
                    .replace('\n', "\r\n"),
            )
        } else {
            conversations.panel_frame(cols, rows, false)
        }
    }
    fn poll(&mut self, conversations: &mut conversation::Conversations, cols: u16) {
        if self
            .waiting
            .as_ref()
            .is_some_and(|(link, _)| conversations.document_link().as_ref() != Some(link))
        {
            self.waiting = None;
        }
        if let Some(document) = &mut self.document {
            if conversations.active() != Some(&document.target)
                || document
                    .link
                    .as_ref()
                    .is_some_and(|link| conversations.document_link().as_ref() != Some(link))
            {
                self.document = None;
            } else if let Err(error) = document.poll(cols) {
                conversations.review_exit(&document.exit, ReviewExit::Failed);
                conversations.notice(format!("Could not review the document: {error}"));
                self.document = None;
            }
        }
    }

    pub(super) fn handle(
        &mut self,
        conversations: &mut conversation::Conversations,
        event: &crossterm::event::Event,
        cols: u16,
        rows: u16,
    ) -> bool {
        use crossterm::event::{Event, KeyCode, KeyEventKind};
        if let Event::Key(key) = event {
            if key.kind == KeyEventKind::Press
                && (key.code != KeyCode::Char('d') || !key.modifiers.is_empty())
            {
                if let Some((link, wait)) = self.waiting.take() {
                    conversations.notice(String::new());
                    if key.code == KeyCode::Esc {
                        if conversations.document_link().as_ref() == Some(&link) {
                            conversations.review_exit(&wait.cancel(), ReviewExit::Cancelled);
                        }
                        return true;
                    }
                }
            }
        }
        if let Some(document) = &mut self.document {
            let (handled, close) = document.event(event, cols, rows);
            if close {
                if document.link.is_some() && conversations.document_link() == document.link {
                    conversations.review_exit(
                        &document.exit,
                        if document.preview.content.is_some() {
                            ReviewExit::Closed
                        } else {
                            ReviewExit::Cancelled
                        },
                    );
                }
                self.document = None;
            }
            if handled {
                return true;
            }
        }

        false
    }
    pub(super) fn open_link(
        &mut self,
        conversations: &mut conversation::Conversations,
        event: &crossterm::event::Event,
        cols: u16,
        file_loading: &Arc<AtomicBool>,
        document_connection: &tui_documents::TerminalConnection,
    ) -> bool {
        self.open_with(conversations, event, cols, |uri| {
            use remuda_client_core::terminal_links::Target;
            let Target::Drive(link) = Target::parse(uri)? else {
                return None;
            };
            DocumentPreview::load_drive(
                document_connection.clone(),
                link,
                None,
                file_loading.clone(),
            )
        })
    }

    fn open_with(
        &mut self,
        conversations: &mut conversation::Conversations,
        event: &crossterm::event::Event,
        cols: u16,
        load: impl FnOnce(&str) -> Option<DocumentPreview>,
    ) -> bool {
        use crossterm::event::{Event, KeyCode, KeyEventKind};
        if matches!(event, Event::Key(key)
                    if key.kind == KeyEventKind::Press && key.code == KeyCode::Char('d') && key.modifiers.is_empty())
        {
            if let Some(link) = conversations.document_link() {
                if self
                    .document
                    .as_ref()
                    .is_some_and(|document| document.link.as_ref() == Some(&link))
                {
                    if let Some(document) = &mut self.document {
                        document.preview.focus = PreviewPane::Document;
                    }
                    return true;
                }
                let wide = ConversationDocument::split_width(cols);
                let presentation = if let Some((expected, wait)) = self.waiting.take() {
                    conversations.notice(String::new());
                    if link != expected {
                        return true;
                    }
                    let Some(plan) = wait.confirmed() else {
                        return true;
                    };
                    plan
                } else {
                    match self
                        .review_policy
                        .start_review(conversations.take_review_script(), wide)
                    {
                        ReviewStart::Native => ReviewPresentation::default(),
                        ReviewStart::Read(plan) => plan,
                        ReviewStart::Cancel => return true,
                        ReviewStart::Confirm(wait) => {
                            self.waiting = Some((link, wait));
                            conversations.notice("Open document? d confirm · Esc cancel".into());
                            return true;
                        }
                    }
                };
                if let Some(preview) = load(&link.uri) {
                    self.document = Some(ConversationDocument {
                        exit: presentation.clone(),
                        split: None,
                        target: link.target.clone(),
                        link: Some(link),
                        preview,
                        presentation: Some(presentation),
                    });
                } else {
                    conversations.review_exit(&presentation, ReviewExit::Failed);
                    conversations.notice("Drive is unavailable or busy. Try again.".into());
                }
                return true;
            }
        }

        false
    }
}

struct ClusterChat {
    conversations: conversation::Conversations,
    review: ReviewPane,
    chat_focused: bool,
    session_open_policy: crate::workspace::presentation_policy::Policy,
}

impl ClusterChat {
    fn sync_target(&mut self, ui: &ClusterUi) -> bool {
        if self
            .conversations
            .active()
            .is_some_and(|target| !ui.conversation_current(target))
        {
            self.conversations.deactivate();
        }
        self.conversations.active().is_some()
    }

    fn render(&mut self, ui: &ClusterUi, cols: u16, rows: u16, now: Duration) -> String {
        if let Some(document) = &mut self.review.document {
            document.render(Some(ui), &mut self.conversations, cols, rows, now)
        } else if !self.chat_focused && usize::from(cols) < SPLIT_MIN_COLS {
            let mut tree = scroll_tree_to_selection(
                ui.tree_lines(usize::from(cols), now),
                usize::from(rows.saturating_sub(1)),
            );
            tree.push("Enter open session · F6 conversation · F7 terminal".into());
            tree.join("\n")
        } else {
            render_conversation(ui, &mut self.conversations, cols, rows, now)
        }
    }

    fn input(
        &mut self,
        ui: &mut ClusterUi,
        event: &crossterm::event::Event,
        cols: u16,
        rows: u16,
        file_loading: &Arc<AtomicBool>,
        document_connection: &tui_documents::TerminalConnection,
    ) -> WorkspaceEvent {
        use crossterm::event::{Event, KeyCode, KeyEventKind};
        if self
            .review
            .handle(&mut self.conversations, event, cols, rows)
        {
            return WorkspaceEvent::Handled;
        }
        if ui
            .drive
            .as_mut()
            .is_some_and(|drive| drive.upload_event(event, &ui.keymap))
        {
            return WorkspaceEvent::Handled;
        }
        if matches!(event, Event::Key(key)
                if key.kind == KeyEventKind::Press && key.code == KeyCode::F(6) && key.modifiers.is_empty())
        {
            if let Some(document) = &mut self.review.document {
                document.presentation = None;
            }
            self.chat_focused = !self.chat_focused;
            return WorkspaceEvent::Handled;
        }
        if self.chat_focused {
            if self.review.open_link(
                &mut self.conversations,
                event,
                cols,
                file_loading,
                document_connection,
            ) {
                return WorkspaceEvent::Handled;
            }
            match self.conversations.event(event.clone(), &ui.keymap) {
                Some(conversation::Exit::Terminal) => {
                    self.conversations.deactivate();
                    return WorkspaceEvent::PreviewChanged;
                }
                Some(conversation::Exit::Quit) => return WorkspaceEvent::Quit,
                None => {}
            }
            return WorkspaceEvent::Handled;
        }
        let Some(target) = self.conversations.active().cloned() else {
            return WorkspaceEvent::Ignored;
        };
        match drive_event(ui, event, false) {
            Some(drive::Action::Open { uri, size }) => {
                if let Some(preview) = DocumentPreview::load_sidebar(
                    document_connection.clone(),
                    uri,
                    size,
                    file_loading.clone(),
                ) {
                    self.review.document = Some(ConversationDocument {
                        exit: Default::default(),
                        split: None,
                        target,
                        link: None,
                        preview,
                        presentation: None,
                    });
                }
                WorkspaceEvent::Handled
            }
            Some(drive::Action::Handled) => WorkspaceEvent::Handled,
            None => WorkspaceEvent::Ignored,
        }
    }

    fn session_key(
        &mut self,
        ui: &mut ClusterUi,
        event: &crossterm::event::Event,
        previous: &mut Option<vt100::Parser>,
        now: Duration,
    ) -> bool {
        use crossterm::event::KeyEventKind;
        let showing_chat = self.conversations.active().is_some();
        if let crossterm::event::Event::Key(key) = event {
            if showing_chat && ui.conversation_key(*key) {
                self.conversations.deactivate();
                *previous = None;
                return true;
            }
            if open_conversation(
                ui,
                *key,
                &mut self.conversations,
                &self.session_open_policy,
                now,
            ) {
                self.chat_focused = true;
                *previous = None;
                return true;
            }
            if showing_chat
                && key.kind == KeyEventKind::Press
                && ui.keymap.resolve("cluster.tree", *key) == Some("cluster.select")
                && ui.current_session_target().is_some()
            {
                self.conversations.deactivate();
                *previous = None;
            }
        }

        false
    }
}

fn sync_terminal_preview(
    ui: &ClusterUi,
    showing_chat: bool,
    documents: &tui_documents::Subscription,
    file_preview: &mut Option<DocumentPreview>,
    previous: &mut Option<vt100::Parser>,
) {
    if file_preview
        .as_ref()
        .and_then(|preview| preview.origin.as_ref())
        .is_some_and(|origin| ui.remote_active.as_ref() != Some(origin))
    {
        *file_preview = None;
        *previous = None;
    }
    if !showing_chat
        && DocumentPreview::terminal_navigation(ui)
        && file_preview
            .as_ref()
            .is_none_or(|preview| preview.presentation.is_none())
    {
        if let Some((request, text)) = documents.next() {
            *file_preview = Some(DocumentPreview::from_delivery(request, text));
            *previous = None;
        }
    }
}

type LinkPress = ((u16, u16), String, RemoteSelection);
fn handle_link_mouse(
    mouse: crossterm::event::MouseEvent,
    ui: &ClusterUi,
    previous: &mut Option<vt100::Parser>,
    link_press: &mut Option<LinkPress>,
    file_preview: &mut Option<DocumentPreview>,
    document_connection: &tui_documents::TerminalConnection,
    file_loading: &Arc<AtomicBool>,
) {
    use crossterm::event::{MouseButton, MouseEventKind};
    let point = (mouse.row, mouse.column);
    let link = previous
        .as_ref()
        .and_then(|frame| frame.screen().cell(point.0, point.1))
        .filter(|cell| is_file_link(cell))
        .and_then(vt100::Cell::hyperlink);
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            *link_press = link
                .zip(ui.remote_active.as_ref())
                .map(|(uri, origin)| (point, uri.to_owned(), origin.clone()));
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if let (
                Some((pressed, uri, origin)),
                Some(target),
                Some(current @ RemoteSelection::Session { .. }),
            ) = (link_press.take(), link, &ui.remote_active)
            {
                if pressed == point && uri == target && &origin == current {
                    *file_preview = DocumentPreview::load_link(
                        document_connection.clone(),
                        current.clone(),
                        uri,
                        file_loading.clone(),
                    );
                    if file_preview.is_some() {
                        *previous = None;
                    }
                }
            }
        }
        MouseEventKind::Drag(_) => *link_press = None,
        _ => {}
    }
}
fn record_visible_document(
    documents: &tui_documents::Subscription,
    layout: Option<PreviewLayout>,
    preview: &mut Option<DocumentPreview>,
    rows: u16,
) {
    if let (Some(PreviewLayout::Split { .. } | PreviewLayout::Document { .. }), Some(preview)) =
        (layout, preview)
    {
        documents.presented(&mut preview.presentation, rows.saturating_sub(1));
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "one event loop owns terminal focus, previews, and input routing"
)]
fn run_loop(
    endpoint: &Endpoint,
    node: &str,
    target: Option<&str>,
    remote_source: &dyn RemoteSource,
    remote_selection: &RemotePollSelection,
    remote_input: Option<Arc<dyn RemoteInputTransport>>,
    runtime: &mut ClusterTuiRuntime<'_>,
) -> io::Result<()> {
    let clock = runtime.clock;
    let mut remote_views = RemoteViewLoader::new(remote_input.clone());
    let remote_view_finished = remote_views.finished();
    let mut remote_calls = remote_input.map(RemoteDispatcher::new);
    let replies = remote_calls.as_ref().map(RemoteDispatcher::finished);
    let mut local_views = LocalViewLoader::new();
    let local_view_finished = local_views.finished();
    let file_loading = Arc::new(AtomicBool::new(false));
    // Moves when a remote poll, call, view, or linked-file reply lands.
    let wake = || {
        remote_source
            .generation()
            .wrapping_add(
                replies
                    .as_ref()
                    .map_or(0, |count| count.load(Ordering::SeqCst)),
            )
            .wrapping_add(local_view_finished.load(Ordering::SeqCst))
            .wrapping_add(remote_view_finished.load(Ordering::SeqCst))
            .wrapping_add(u64::from(file_loading.load(Ordering::Acquire)))
    };
    let mut ui = ClusterUi::with_sender(node, list(endpoint)?, clock.now(), InputSender::random()?);
    if let Some(identity) = endpoint.local_identity()? {
        ui.set_local_identity(&identity, &endpoint.node_aliases()?);
    }
    ui.set_keymap(endpoint.keymap().map_err(io::Error::other)?);
    ui.remote_input_enabled = remote_calls.is_some();
    ui.remote_synced(remote_source);
    select_target_with_remote_wait(&mut ui, target, remote_source, Duration::from_secs(5))?;
    focus_initial_remote_composer(&mut ui, clock.now());
    ui.file_link_hits = true;
    let document_connection = endpoint.documents();
    ui.drive = Some(drive::Sidebar::new(document_connection.clone()));
    let inbox = endpoint.inbox();
    let mut overview = super::overview::Overview::new(inbox.clone());
    let conversations = conversation::Conversations::new(inbox);
    ui.inbox_available = conversations.is_available();
    let session_open_policy =
        crate::workspace::presentation_policy::Policy::from_variable("REMUDA_TUI_SESSION_OPEN_LUA");

    let mut chat = ClusterChat {
        conversations,
        review: ReviewPane::new(),
        chat_focused: true,
        session_open_policy,
    };
    let mut previous = None;
    let mut file_mouse = FileMouseCapture::default();
    let mut file_preview: Option<DocumentPreview> = None;
    let documents = runtime.documents;
    let mut link_press = None;
    let mut last_full_repaint = clock.now();
    let mut frames = frame_writer()?;
    let mut local_cadence = RefreshCadence::immediate();
    loop {
        // Sample before draining so a reply arriving mid-frame wakes this wait.
        let seen = wake();
        let now = clock.now();
        if local_cadence.take(now, INPUT_WAIT, false) {
            sync_local_list(&mut ui, endpoint, &mut local_views, now);
        } else {
            sync_local_view(&mut ui, endpoint, &mut local_views, now);
        }
        ui.remote_synced(remote_source);
        if let Some(target) = ui.current_session_target() {
            let endpoint = endpoint.clone();
            ui.attention.poll(&target.peer, move |request| {
                endpoint.request(request, attention::REQUEST_TIMEOUT)
            });
        }
        ui.update_node_status(endpoint);
        sync_remote_views(&mut ui, &mut remote_views, clock.now());
        if let Some(port) = remote_calls.as_mut() {
            ui.apply_remote_replies(port, clock.now());
        }
        let showing_chat = chat.sync_target(&ui);
        let covering_terminal = showing_chat || overview.active();
        runtime.paste_capture.set(
            showing_chat
                || ui.remote_keys_mode.is_some()
                || ui.composer_focused
                || ui
                    .drive
                    .as_ref()
                    .is_some_and(drive::Sidebar::is_editing_upload),
        )?;
        if let Some(RemoteSelection::Session { node, name, .. }) = &ui.remote_active {
            remote_selection.select(node.clone(), name.clone());
        } else {
            remote_selection.clear();
        }
        ui.clamp_session_cursor();
        if let Some(sidebar) = &mut ui.drive {
            sidebar.poll();
        }
        let terminal_size = crossterm::terminal::size().unwrap_or((80, 24));
        let (cols, rows) = normalized_terminal_size(terminal_size.0, terminal_size.1);
        chat.review.poll(&mut chat.conversations, cols);
        sync_terminal_preview(
            &ui,
            covering_terminal,
            documents,
            &mut file_preview,
            &mut previous,
        );
        if let Some(preview) = file_preview.as_mut() {
            preview.poll_content();
        }
        let layout = file_preview
            .as_ref()
            .map(|preview| preview.layout(&ui, cols, clock.now()));
        let resize = match (covering_terminal, layout) {
            (true, _) => None,
            (false, Some(layout)) => layout
                .terminal_cols(cols)
                .map(|cols| (cols, rows.saturating_sub(1).max(1))),
            (false, None) => Some((cols, rows)),
        };
        if let Some((cols, rows)) = resize {
            resize_active_pane(
                &mut ui,
                endpoint,
                remote_calls.as_mut(),
                cols,
                rows,
                clock.now(),
            );
        }
        let captured = resize.and_then(|_| capture_local_pane(&mut ui, endpoint, clock));
        let body = captured.unwrap_or_default();
        let frame = if let Some(frame) = overview.frame(cols, rows) {
            frame
        } else if showing_chat {
            chat.render(&ui, cols, rows, now)
        } else {
            match (layout, &mut file_preview) {
                (Some(layout), Some(preview)) => {
                    preview.frame(layout, &ui, cols, rows, &body, clock)
                }
                _ => ui.render(cols, rows, &body, clock),
            }
        };
        let mut next = vt100::Parser::new(rows, cols, 0);
        next.process(format!("\x1b[H\x1b[2J{}", terminal_frame(&frame)).as_bytes());
        let links_active = !covering_terminal
            && file_preview.is_none()
            && matches!(ui.remote_active, Some(RemoteSelection::Session { .. }))
            && (0..rows).any(|row| {
                (0..cols).any(|col| next.screen().cell(row, col).is_some_and(is_file_link))
            });
        file_mouse.set(links_active)?;
        if !links_active {
            link_press = None;
        }
        let output = present_with_recovery(
            previous.as_ref().map(vt100::Parser::screen),
            next.screen(),
            clock.now(),
            &mut last_full_repaint,
        );
        if !output.is_empty() {
            // Anything another writer left in stdout's buffer goes first.
            io::stdout().flush()?;
            write_frame(&mut frames, &output)?;
            record_visible_document(
                documents,
                layout.filter(|_| !covering_terminal),
                &mut file_preview,
                rows,
            );
        }
        previous = Some(next);
        ui.send_close_pending_via(endpoint, port(&mut remote_calls), clock.now());
        ui.send_pending_via(endpoint, clock.now(), port(&mut remote_calls));
        ui.start_pending(clock.now());
        if wait_for_input_or_remote(
            clock,
            crossterm::event::poll,
            wake,
            seen,
            ui.input_wait(Instant::now()).min(if covering_terminal {
                Duration::from_millis(60)
            } else {
                INPUT_WAIT
            }),
        )? {
            let event = crossterm::event::read()?;
            if overview.handle(
                &event,
                &ui.keymap,
                || !showing_chat && file_preview.is_none() && ui.overview_available(),
                || ui.forward_candidates(),
            ) {
                continue;
            }
            let effect = if showing_chat {
                chat.input(
                    &mut ui,
                    &event,
                    cols,
                    rows,
                    &file_loading,
                    &document_connection,
                )
            } else {
                workspace_event(
                    &mut ui,
                    &mut file_preview,
                    &event,
                    rows,
                    &file_loading,
                    &document_connection,
                )
            };
            match effect {
                WorkspaceEvent::Quit => return Ok(()),
                WorkspaceEvent::Ignored => {}
                WorkspaceEvent::Handled => continue,
                WorkspaceEvent::PreviewChanged => {
                    previous = None;
                    continue;
                }
            }
            if chat.session_key(&mut ui, &event, &mut previous, now) {
                continue;
            }
            if let crossterm::event::Event::Mouse(mouse) = event {
                handle_link_mouse(
                    mouse,
                    &ui,
                    &mut previous,
                    &mut link_press,
                    &mut file_preview,
                    &document_connection,
                    &file_loading,
                );
                continue;
            }
            let redraw = ui.is_redraw(&event);
            if resize_requires_full_repaint(&event) || redraw {
                previous = None;
            }
            if redraw {
                continue;
            }
            if ui.handle_event(event, clock.now()) {
                return Ok(());
            }
            // A tree action can open a native modal or transfer input to the PTY.
            if showing_chat && !DocumentPreview::terminal_navigation(&ui) {
                chat.conversations.deactivate();
                previous = None;
            }
            ui.send_close_pending_via(endpoint, port(&mut remote_calls), clock.now());
        }
    }
}

/// Ask for rendered views of expanded reachable nodes and apply finished ones.
fn sync_remote_views(ui: &mut ClusterUi, loader: &mut RemoteViewLoader, now: Duration) {
    loader.retain_nodes(&ui.remote_snapshot.nodes);
    for node in ui.remote_view_targets(now) {
        loader.request(&node, now);
    }
    for reply in loader.take_replies() {
        let accepted =
            ui.remote_view_reply(&reply.node, reply.requested_at, reply.result.clone(), now);
        loader.settle(&reply, accepted, now);
    }
}

/// A remote session chosen on the command line starts with its composer focused.
fn focus_initial_remote_composer(ui: &mut ClusterUi, now: Duration) {
    if !ui.remote_input_enabled {
        return;
    }
    let Some(RemoteSelection::Session {
        node,
        name,
        wire_name,
        instance_id,
    }) = ui.remote_active.clone()
    else {
        return;
    };
    let display_label = ui
        .remote_session(&RemoteSelection::Session {
            node: node.clone(),
            name: name.clone(),
            wire_name: wire_name.clone(),
            instance_id: instance_id.clone(),
        })
        .map(|(snapshot, _)| snapshot.name.clone())
        .unwrap_or_else(|| node.clone());
    ui.set_remote_composer_target(
        Some((node, display_label, name, wire_name, instance_id)),
        now,
    );
    ui.composer_focused = true;
}

fn port(remote_calls: &mut Option<RemoteDispatcher>) -> Option<&mut dyn RemotePort> {
    remote_calls
        .as_mut()
        .map(|port| port as &mut dyn RemotePort)
}

fn select_target_with_remote_wait(
    ui: &mut ClusterUi,
    target: Option<&str>,
    source: &dyn RemoteSource,
    timeout: Duration,
) -> io::Result<()> {
    let Some(target) = target else { return Ok(()) };
    if ui.is_node_target(target) {
        let deadline = Instant::now() + timeout;
        while !ui.node_target_ready(target) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            ui.remote_synced(source);
        }
        if ui.is_node_target(target) {
            return ui.select_target(Some(target));
        }
    }
    let Some((node, _)) = ui.split_target(target) else {
        return ui.select_target(Some(target));
    };
    match ui.select_target(Some(target)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Err(error),
        Err(error) if !ui.local_targets.iter().any(|identity| identity == node) => {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                ui.remote_synced(source);
                if ui.select_target(Some(target)).is_ok() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "../controllers/scenarios/review.rs"]
mod review_cases;

#[cfg(test)]
mod tests {
    use super::queue::{InputTarget, QueueEvent, QueueState, SendOutcome, MAX_IO_RETRIES};
    use super::{
        help_lines, help_window, is_attention, legend_lines, normalized_terminal_size, present,
        remote_node_status, remote_state_label, render_badge, resize_requires_full_repaint,
        select_target_with_remote_wait, session_cell, session_glyph, status_glyph, status_style,
        sync_remote_views, terminal_frame, AttentionSignals, Badge, ClusterUi, EndedState,
        LocalViewLoader, RemoteInputTransport, RemoteSelection, RemoteSource, RemoteViewLoader,
        TreeSelection, ERROR_GLYPH, LOCAL_VIEW_REFRESH, LOCAL_VIEW_TTL, REMOTE_VIEW_RETRY_BASE,
        REMOTE_VIEW_UNSUPPORTED_BACKOFF,
    };
    use crate::terminal::input::BracketedPasteCapture;
    use crate::terminal::output::visible_width;
    use crate::workspace::catalog::remote::{
        RemoteNodeSnapshot, RemoteSessionSnapshot, RemoteSnapshot, RemoteState,
    };
    use remuda_core::clock::{Clock, ManualClock};
    use remuda_core::protocol::{Request, Response};
    use remuda_core::session::agent::{Color, Cursor, ScreenSnapshot, StyledCell};
    use remuda_core::workspace::session_view::{SessionView, ViewEntry};
    use remuda_core::{SessionSummary, Size};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime};

    fn parsed_frame(frame: &str, cols: u16, rows: u16) -> vt100::Parser {
        let mut parser = vt100::Parser::new(rows, cols, 0);
        parser.process(format!("\x1b[H\x1b[2J{}", terminal_frame(frame)).as_bytes());
        parser
    }

    impl ClusterUi {
        // Content/layout assertions ignore generated SGR, while rejecting any
        // other escape sequence. Color assertions inspect the original frame.
        fn render_text(&self, cols: u16, rows: u16, screen: &str, clock: &dyn Clock) -> String {
            let frame = self.render(cols, rows, screen, clock);
            let mut text = String::new();
            let mut chars = frame.chars();
            while let Some(ch) = chars.next() {
                if ch != '\x1b' {
                    text.push(ch);
                    continue;
                }
                assert_eq!(chars.next(), Some('['), "unexpected terminal control");
                loop {
                    let code = chars.next().expect("unterminated SGR");
                    if code == 'm' {
                        break;
                    }
                    assert!(
                        code.is_ascii_digit() || code == ';',
                        "unexpected terminal control"
                    );
                }
            }
            text
        }
    }

    fn assert_remote_text_is_safe(frame: &str) {
        assert!(
            !frame
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\r')),
            "{frame:?}"
        );
        assert!(
            frame
                .match_indices('\r')
                .all(|(index, _)| { frame.as_bytes().get(index + 1) == Some(&b'\n') }),
            "rendered frame contains a lone carriage return: {frame:?}"
        );
    }

    /// The virtual tree lives left of the split divider; prose rows may repeat names.
    fn tree_side(frame: &str) -> Vec<&str> {
        frame
            .lines()
            .map(|line| line.split('│').next().unwrap_or(line))
            .collect()
    }

    fn make_ui(node: &str, sessions: Vec<SessionSummary>, at: Duration) -> ClusterUi {
        let mut ui = ClusterUi::new(node, sessions, at);
        ui.set_keymap(crate::test_support::keymap(""));
        ui
    }

    #[test]
    fn lua_layout_preserves_terminal_space_and_preview_minimums() {
        let mut ui = make_ui("studio", sessions(), Duration::ZERO);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/layout_fields.lua");
        ui.layout_hints =
            crate::workspace::presentation_policy::Policy::new(Some(path)).layout_hints(false);
        assert_eq!(ui.tree_width(100, Duration::ZERO), 37);
        assert_eq!(ui.tree_width(60, Duration::ZERO), 30);
        let mut drive = super::drive::Sidebar::new(
            super::tui_documents::TerminalConnection::Daemon(Default::default()),
        );
        drive.visible = true;
        ui.drive = Some(drive);
        assert_eq!(ui.tree_width(100, Duration::ZERO), 32);
        let mut preview =
            super::DocumentPreview::load("test".into(), None, Default::default(), || Ok(vec![]))
                .unwrap();
        preview.terminal_percent = ui.layout_hints.terminal_percent;
        assert!(matches!(
            preview.layout(&ui, 200, Duration::ZERO),
            super::PreviewLayout::Split {
                document_cols: 74,
                ..
            }
        ));
        preview.terminal_percent = Some(99);
        assert!(matches!(
            preview.layout(&ui, 200, Duration::ZERO),
            super::PreviewLayout::Split {
                document_cols: 28,
                ..
            }
        ));
    }

    #[test]
    fn sidebar_drive_only_applies_to_successful_foreground_read_once() {
        use super::{DocumentPreview, DriveIntent, PreviewPane};
        let mut preview =
            DocumentPreview::load("test".into(), None, Default::default(), || Ok(vec![])).unwrap();
        let ui = make_ui("studio", sessions(), Duration::ZERO);
        preview.terminal_percent = Some(40);
        assert!(matches!(
            preview.layout(&ui, 200, Duration::ZERO),
            super::PreviewLayout::Split {
                document_cols: 120,
                ..
            }
        ));
        assert!(matches!(
            preview.layout(&ui, 40, Duration::ZERO),
            super::PreviewLayout::Document { .. }
        ));
        preview.sidebar_intent = Some(DriveIntent::DocumentOnly);
        preview.content = Some(Err("refused".into()));
        preview.poll_content();
        assert!(preview.maximized.is_none());
        preview.content = Some(Ok("text".into()));
        preview.poll_content();
        assert!(preview.maximized.is_none());
        preview.sidebar_intent = Some(DriveIntent::DocumentOnly);
        preview.poll_content();
        assert!(preview.maximized == Some(PreviewPane::Document));
        preview.maximized = None;
        preview.poll_content();
        assert!(preview.maximized.is_none());
    }

    #[test]
    fn workspace_session_open_shares_lua_intent_and_renders_conversation_in_the_tree_frame() {
        use crate::workspace::inbox::Inbox;
        use crate::{test_support::TestPolicyFile, workspace::presentation_policy::Policy};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        struct TestInbox;
        impl Inbox for TestInbox {
            fn supports(&self, _: &crate::workspace::inbox::Selection) -> bool {
                true
            }

            fn request(
                &self,
                operation: remuda_core::workspace::inbox::InboxOp,
            ) -> std::io::Result<Response> {
                use remuda_core::workspace::inbox::InboxOp;
                let message = serde_json::json!({
                    "message_id": "review-msg",
                    "thread_id": "review-thread",
                    "from": {"alias": "agent"},
                    "subject": "Review request",
                    "created_at": "2026-12-15",
                    "text": "Review remuda:///proof/notes.md and remuda:///proof/second.md",
                    "is_read": false
                });
                let result = match operation {
                    InboxOp::List { .. } => serde_json::json!({"messages":[message]}),
                    InboxOp::Open { message_id } if message_id == "review-msg" => message,
                    _ => return Ok(Response::Error("unexpected fixture request".into())),
                };
                Ok(Response::Value(result.to_string()))
            }
        }

        let mut rows = sessions();
        rows[0].instance_id = Some("current-instance".into());
        let mut ui = make_ui("studio", rows, Duration::ZERO);
        ui.expanded = true;
        ui.select_target(Some("studio/dev")).unwrap();
        ui.inbox_available = true;
        let mut conversations = super::conversation::Conversations::new(Some(Arc::new(TestInbox)));
        let file = TestPolicyFile::new("cluster-workspace-session");
        let policy = Policy::new(Some(file.0.clone()));
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

        assert!(!super::open_conversation(
            &mut ui,
            enter,
            &mut conversations,
            &policy,
            Duration::ZERO
        ));
        for (source, expected) in include!("../../../tests/fixtures/session_open_cases.inc") {
            std::fs::write(&file.0, source).unwrap();
            assert_eq!(
                super::open_conversation(
                    &mut ui,
                    enter,
                    &mut conversations,
                    &policy,
                    Duration::ZERO
                ),
                expected,
                "{source}"
            );
            conversations.deactivate();
        }
        std::fs::write(
            &file.0,
            "if event.was_chat then return 'session.restore_mode' end",
        )
        .unwrap();
        assert!(super::open_conversation(
            &mut ui,
            enter,
            &mut conversations,
            &policy,
            Duration::ZERO
        ));
        assert_eq!(conversations.active().unwrap().instance, "current-instance");
        let frame = super::render_conversation(&ui, &mut conversations, 100, 24, Duration::ZERO);
        assert!(
            frame.contains("studio") && frame.contains("│Conversation · dev"),
            "{frame}"
        );
        let frame = super::render_conversation(&ui, &mut conversations, 40, 24, Duration::ZERO);
        assert!(
            frame.starts_with("Conversation · dev") && !frame.contains('│'),
            "{frame}"
        );
        assert_conversation_review(&ui, &mut conversations, enter);
        assert!(matches!(
            conversations.event(
                Event::Key(KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE)),
                &ui.keymap
            ),
            Some(super::conversation::Exit::Terminal)
        ));
        let mut replacement = sessions();
        replacement[0].instance_id = Some("replacement".into());
        ui.sessions_synced(replacement, Duration::ZERO);
        assert!(!ui.conversation_current(conversations.active().unwrap()));
    }

    fn assert_conversation_review(
        ui: &ClusterUi,
        conversations: &mut super::conversation::Conversations,
        enter: crossterm::event::KeyEvent,
    ) {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let deadline = Instant::now() + Duration::from_secs(3);
        while !conversations
            .frame(70, 24)
            .unwrap()
            .contains("Review request")
        {
            assert!(Instant::now() < deadline, "Inbox list did not complete");
            std::thread::yield_now();
        }
        conversations.check_deferred_open(&ui.keymap, |conversations| {
            let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
            let mut pane = super::ReviewPane::new();
            assert!(
                pane.open_with(conversations, &key(KeyCode::Char('d')), 132, |_| {
                    super::DocumentPreview::load(
                        "notes.md".into(),
                        None,
                        Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        || Ok(b"CONTROLLER_DOCUMENT".to_vec()),
                    )
                })
            );
            while !pane
                .local_frame(conversations, 132, 24)
                .unwrap()
                .contains("CONTROLLER_DOCUMENT")
            {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(pane.handle(conversations, &key(KeyCode::Esc), 132, 24));
            assert!(pane.document.is_none());
        });
        conversations.event(Event::Key(enter), &ui.keymap);
        let link = loop {
            conversations.frame(70, 24);
            if let Some(link) = conversations.document_link() {
                break link;
            }
            assert!(Instant::now() < deadline, "Inbox message did not open");
            std::thread::yield_now();
        };
        assert_eq!(link.uri, "remuda:///proof/notes.md");
        check_replayed_reviews(conversations);
        check_review_confirmation(conversations);
        let mut review = super::ConversationDocument {
            exit: Default::default(),
            split: None,
            target: link.target.clone(),
            link: Some(link),
            preview: super::DocumentPreview::load(
                "notes.md".into(),
                None,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                || Ok(b"VERIFIED_DOCUMENT".to_vec()),
            )
            .unwrap(),
            presentation: Some(Default::default()),
        };
        while review.presentation.is_some() {
            review.poll(132).unwrap();
            assert!(Instant::now() < deadline, "Drive document did not complete");
            std::thread::yield_now();
        }
        let frame = review.render(Some(ui), conversations, 132, 24, Duration::ZERO);
        assert!(
            frame.contains("Review request") && frame.contains("VERIFIED_DOCUMENT"),
            "{frame}"
        );
        assert_review_composition(&mut review, conversations);
        let mut pane = super::ReviewPane::new();
        pane.document = Some(review);
        let local = pane.local_frame(conversations, 132, 24).unwrap();
        assert!(local.contains("Review request") && local.contains("VERIFIED_DOCUMENT"));
        assert!(!local.contains("F6 tree"));
        let mut review = pane.document.take().unwrap();
        let frame = review.render(Some(ui), conversations, 48, 24, Duration::ZERO);
        assert!(
            !frame.contains("Review request") && frame.contains("VERIFIED_DOCUMENT"),
            "{frame}"
        );
        assert_eq!(
            review.event(
                &Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                48,
                24
            ),
            (true, true)
        );
        review.target.instance = "superseded".into();
        pane.document = Some(review);
        let stale = pane.local_frame(conversations, 132, 24).unwrap();
        assert!(pane.document.is_none());
        assert!(!stale.contains("VERIFIED_DOCUMENT"));
        assert!(conversations
            .frame(70, 24)
            .unwrap()
            .contains("Review request"));
    }

    fn check_replayed_reviews(conversations: &mut super::conversation::Conversations) {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        use std::sync::atomic::{AtomicBool, Ordering};
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let origin = conversations.document_link().unwrap();
        for case in super::review_cases::cases() {
            let mut pane = super::ReviewPane::new();
            pane.review_policy = crate::workspace::presentation_policy::Policy::bundled();
            let loading = Arc::new(AtomicBool::new(false));
            let (send, receive) = std::sync::mpsc::channel();
            let mut reads = 0;
            assert!(
                pane.open_with(conversations, &key(KeyCode::Char('d')), 132, |_| {
                    reads += 1;
                    super::DocumentPreview::load(
                        "notes.md".into(),
                        None,
                        loading.clone(),
                        move || {
                            receive
                                .recv_timeout(Duration::from_secs(3))
                                .map_err(|e| e.to_string())?;
                            Ok(b"REPLAY_RESULT".to_vec())
                        },
                    )
                })
            );
            assert_eq!(reads, case.reads);
            if case.cancelled {
                assert!(pane.handle(conversations, &key(KeyCode::Esc), 132, 24));
                assert!(pane.document.is_none());
            }
            send.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while loading.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            let frame = pane.local_frame(conversations, 132, 24).unwrap();
            assert_eq!(frame.contains("REPLAY_RESULT"), !case.cancelled);
            assert_eq!(
                pane.document
                    .as_ref()
                    .is_some_and(|doc| doc.preview.focus == super::PreviewPane::Document),
                case.document_focus
            );
            if !case.cancelled {
                assert!(pane.handle(conversations, &key(KeyCode::Esc), 132, 24));
            }
            assert!(pane.document.is_none());
            assert!(conversations.document_link().as_ref() == Some(&origin));
        }
    }

    fn check_review_confirmation(conversations: &mut super::conversation::Conversations) {
        use crate::{test_support::TestPolicyFile, workspace::presentation_policy::Policy};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let file = TestPolicyFile::new("review-confirm");
        let mut pane = super::ReviewPane::new();
        pane.review_policy = Policy::new(Some(file.0.clone()));
        conversations.take_review_script();
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let open = key(KeyCode::Char('d'));
        let reads = std::cell::Cell::new(0);
        let load = |_: &str| {
            reads.set(reads.get() + 1);
            None
        };
        std::fs::write(
            &file.0,
            "if confirmed then return 'review.read' end return 'review.confirm'",
        )
        .unwrap();
        for cols in [48, 132] {
            assert!(pane.open_with(conversations, &open, cols, load));
            assert!(pane.waiting.is_some());
            assert!(pane.handle(conversations, &key(KeyCode::Esc), cols, 24));
            assert!(pane.waiting.is_none());
            assert_eq!(reads.get(), 0);
        }
        pane.open_with(conversations, &open, 132, load);
        std::fs::write(&file.0, "return 'review.cancel'").unwrap();
        pane.open_with(conversations, &open, 132, load);
        assert_eq!(reads.get(), 1);
        pane.open_with(conversations, &open, 132, load);
        assert_eq!(reads.get(), 1);
        std::fs::write(&file.0, "return 'review.read'").unwrap();
        pane.open_with(conversations, &open, 132, load);
        assert_eq!(reads.get(), 2);
        conversations.notice(String::new());
    }

    fn assert_review_composition(
        review: &mut super::ConversationDocument,
        conversations: &mut super::conversation::Conversations,
    ) {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let focus = crate::test_support::TestPolicyFile::new("chat-focus");
        std::fs::write(
            &focus.0,
            "if ready then return 'review.focus_chat' end return 'review.compose'",
        )
        .unwrap();
        let policy = crate::workspace::presentation_policy::Policy::new(Some(focus.0.clone()));
        review.presentation = policy.begin_review();
        review.poll(132).unwrap();
        assert!(review.preview.focus == super::PreviewPane::Terminal);
        review.event(
            &Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            132,
            24,
        );
        assert!(review.preview.focus == super::PreviewPane::Document);
        review.split = Some((true, 50));
        let stacked = review.render(None, conversations, 132, 24, Duration::ZERO);
        assert!(stacked
            .lines()
            .take(12)
            .any(|line| line.contains("Review request")));
        assert!(stacked
            .lines()
            .skip(12)
            .any(|line| line.contains("VERIFIED_DOCUMENT")));
    }

    #[test]
    fn node_selection_does_not_leave_a_local_session_cursor() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            None,
        ))));
        for selection in [
            TreeSelection::LocalNode,
            TreeSelection::RemoteNode("fp-laptop".into()),
        ] {
            ui.set_tree_selection(selection);
            let frame = ui.render_text(100, 24, "pane", &clock);
            let selected = tree_side(&frame)
                .into_iter()
                .filter(|line| line.starts_with('>'))
                .count();
            assert_eq!(selected, 1, "{frame}");
        }
    }

    #[test]
    fn active_remote_details_are_in_the_status_bar() {
        let clock = ManualClock::new();
        let ui = selected_remote_ui(&clock, remote_screen("remote-body"));
        let frame = ui.render_text(100, 24, "", &clock);
        let status = frame.lines().last().unwrap();
        assert!(status.contains("remote live"), "{status}");
        assert!(status.contains("reachable"), "{status}");
        assert!(status.ends_with("? help"), "{status}");
        let right = frame.lines().next().unwrap().split_once('│').unwrap().1;
        assert!(!right.contains("reachable"), "{right}");
    }

    #[test]
    fn status_bar_is_one_shaded_row_with_help_on_the_right() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            None,
        ))));
        ui.set_tree_selection(TreeSelection::RemoteNode("fp-laptop".into()));
        assert_eq!(ui.footer_row_count(100), 1);
        let raw = ui.render(100, 24, "pane", &clock);
        let last = raw.lines().last().unwrap();
        assert!(last.contains("\x1b["), "status should be shaded: {last:?}");
        assert!(ui
            .render_text(100, 24, "pane", &clock)
            .lines()
            .last()
            .unwrap()
            .ends_with("? help"));
    }

    #[test]
    fn split_composer_is_inside_content_pane() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.composer_focused = true;
        ui.composer.restore_draft("hello");
        let text = ui.render_text(100, 24, "pane", &clock);
        let line = text.lines().find(|line| line.contains("hello")).unwrap();
        assert!(
            line.split_once('│')
                .is_some_and(|(_, right)| right.contains("Remuda") && right.contains("hello")),
            "{line}"
        );
        assert!(!line.contains("studio/"));
        assert!(text.lines().last().unwrap().ends_with("? help"));
    }

    #[test]
    fn split_input_feedback_is_inside_content_pane() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.set_input_notice("sending input to dev".into(), clock.now());
        let frame = ui.render_text(100, 24, "pane", &clock);
        let line = frame
            .lines()
            .find(|line| line.contains("sending input"))
            .unwrap();
        assert!(
            line.split_once('│')
                .is_some_and(|(_, right)| right.contains("sending input")),
            "{line}"
        );
        ui.set_input_notice("Input sent".into(), clock.now());
        let frame = ui.render_text(100, 24, "pane", &clock);
        let line = frame
            .lines()
            .find(|line| line.contains("Input sent"))
            .unwrap();
        assert!(
            line.split_once('│')
                .is_some_and(|(_, right)| right.contains("Input sent")),
            "{line}"
        );
        ui.notice = None;
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "dev",
                "instance-dev",
                b"input\r".to_vec(),
                Instant::now(),
            )
            .unwrap();
        let frame = ui.render_text(100, 24, "pane", &clock);
        let line = frame.lines().find(|line| line.contains("waiting")).unwrap();
        assert!(
            line.split_once('│')
                .is_some_and(|(_, right)| right.contains("waiting")),
            "{line}"
        );
        ui.notice = Some(("node disconnected".into(), clock.now()));
        let frame = ui.render_text(100, 24, "pane", &clock);
        let line = frame
            .lines()
            .find(|line| line.contains("node disconnected"))
            .unwrap();
        assert!(
            line.starts_with("node disconnected") && !line.contains('│'),
            "{line}"
        );
    }

    #[test]
    fn review_other_session_input_not_in_selected_pane() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("alpha", true), session("bravo", true)],
            clock.now(),
        );
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "alpha",
                "instance-alpha",
                b"private-alpha\r".to_vec(),
                Instant::now(),
            )
            .unwrap();
        ui.selected = 1;
        ui.active = 1;
        ui.start_pending(clock.now());
        let frame = ui.render_text(100, 24, "bravo screen", &clock);
        assert!(
            !frame.contains("private-alpha") && !frame.contains("sending input to alpha"),
            "other session input shown in selected pane: {frame}"
        );
    }

    #[test]
    fn review_small_pane_keeps_composer_visible() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("alpha", true)], clock.now());
        ui.composer_focused = true;
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "alpha",
                "instance-alpha",
                b"first\r".to_vec(),
                Instant::now(),
            )
            .unwrap();
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "alpha",
                "instance-alpha",
                b"second\r".to_vec(),
                Instant::now(),
            )
            .unwrap();
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "alpha",
                "instance-alpha",
                b"third\r".to_vec(),
                Instant::now(),
            )
            .unwrap();
        let frame = ui.render_text(100, 4, "screen", &clock);
        assert!(frame.contains("Remuda >"), "composer disappeared: {frame}");
    }

    #[test]
    fn review_input_result_stays_with_its_session_after_switch() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("alpha", true), session("bravo", true)],
            clock.now(),
        );
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "alpha",
                "instance-alpha",
                b"hello\r".to_vec(),
                Instant::now(),
            )
            .unwrap();
        ui.start_pending(clock.now());
        ui.active = 1;
        ui.handle_send_event(
            Some(QueueEvent::Sent {
                seq: 1,
                duplicate: false,
            }),
            clock.now(),
        );
        assert!(!ui
            .render_text(100, 24, "bravo", &clock)
            .contains("Input sent"));
        ui.active = 0;
        assert!(ui
            .render_text(100, 24, "alpha", &clock)
            .contains("Input sent"));
    }

    #[test]
    fn narrow_composer_stays_at_bottom_of_content_pane() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.composer_focused = true;
        ui.composer.restore_draft("hello");
        let text = ui.render_text(40, 24, "pane", &clock);
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 24);
        assert!(lines[22].contains("Remuda > hello"));
        assert!(lines[23].ends_with("? help"));
    }

    #[test]
    fn composer_paste_inserts_at_cursor_and_queues_a_line_submit() {
        use crossterm::event::{Event, KeyCode};
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.key(KeyCode::Enter);
        ui.handle_event(Event::Paste("한z".into()), clock.now());
        ui.key(KeyCode::Left);
        ui.handle_event(Event::Paste("e\u{301}".into()), clock.now());
        assert_eq!(ui.composer.text(), "한e\u{301}z");
        ui.key(KeyCode::Enter);
        let batch = ui.input_queue.items().next().unwrap();
        assert!(batch.line_submit);
        assert!(matches!(super::sender::input_request(batch),
            Request::InputLine { bytes, .. } if bytes == "한e\u{301}z\r".as_bytes()));
        assert_eq!(ui.composer.text(), "한e\u{301}z");
        ui.key(KeyCode::Enter);
        assert_eq!(ui.input_queue.items().count(), 1);
        let now = Instant::now();
        assert!(ui.input_sender.begin_due(&mut ui.input_queue, now));
        let event = ui.input_sender.send_started(&mut ui.input_queue, now, |_| {
            Ok(Response::Ack { duplicate: false })
        });
        ui.handle_send_event(event, clock.now());
        assert_eq!(ui.composer.text(), "");
        ui.handle_event(Event::Paste("again".into()), clock.now());
        ui.key(KeyCode::Enter);
        assert_eq!(ui.input_queue.items().count(), 2);
        assert_eq!(ui.input_queue.items().last().unwrap().bytes, b"again\r");
    }

    #[test]
    fn composer_frame_keeps_long_draft_cursor_visible_at_forty_columns() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.composer_focused = true;
        ui.composer.restore_draft(&"한글".repeat(120));
        let frame = ui.render(40, 24, "pane", &clock);
        assert!(frame.lines().count() <= 24);
        let parsed = parsed_frame(&frame, 40, 24);
        assert!((0..24).any(|row| (0..40).any(|col| parsed
            .screen()
            .cell(row, col)
            .unwrap()
            .inverse()
            && parsed.screen().cell(row, col).unwrap().contents() == " ")));
        assert!(ui.composer.text().len() > 40);
    }

    #[test]
    fn remote_line_over_cap_preserves_draft_and_queues_nothing() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        ui.enter_selected(clock.now());
        let draft = "x".repeat(crate::connection::gateway::MAX_REMOTE_INPUT_BATCH_BYTES);
        ui.composer.restore_draft(&draft);
        ui.key(crossterm::event::KeyCode::Enter);
        assert_eq!(ui.composer.text(), draft);
        assert!(ui.input_queue.items().next().is_none());
        assert!(ui.notice.as_ref().unwrap().0.contains("line too long"));
    }

    #[test]
    fn pane_resize_dimensions_match_rendered_screen_area_in_both_layouts() {
        let clock = ManualClock::new();
        let ui = selected_remote_ui(&clock, remote_screen_rows(120));
        for (cols, rows) in [(40, 24), (59, 24), (60, 24), (100, 40)] {
            let size = ui.pane_size(cols, rows, clock.now());
            let frame = ui.render_text(cols, rows, "", &clock);
            assert_eq!(
                frame
                    .lines()
                    .filter(|line| line.contains("body-row-"))
                    .count(),
                usize::from(size.rows()),
                "{cols}x{rows}: {frame}"
            );
            if cols >= 60 {
                let (left, right) = frame.lines().next().unwrap().split_once('│').unwrap();
                assert_eq!(
                    usize::from(size.cols()),
                    usize::from(cols) - unicode_width::UnicodeWidthStr::width(left) - 1
                );
                assert!(unicode_width::UnicodeWidthStr::width(right) <= usize::from(size.cols()));
            } else {
                assert_eq!(size.cols(), cols);
            }
        }
    }

    #[test]
    fn pane_resize_propagates_layout_draft_and_instance_changes_once() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen_rows(120));
        let mut sent = Vec::new();
        let mut send = |node: Option<&str>, request: &Request| {
            sent.push((node.map(str::to_owned), request.clone()));
            Ok(Response::Ok)
        };
        ui.resize_pane(100, 24, clock.now(), &mut send);
        ui.resize_pane(100, 24, clock.now(), &mut send);
        ui.composer_focused = true;
        ui.composer.restore_draft(&"한글".repeat(60));
        ui.resize_pane(100, 24, clock.now(), &mut send);
        ui.resize_pane(40, 30, clock.now(), &mut send);
        let node = &mut ui.remote_snapshot.nodes[0];
        node.sessions[0].instance_id = "replacement".into();
        node.record_visible_fixture_sessions();
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.resize_pane(40, 30, clock.now(), &mut send);
        assert_eq!(sent.len(), 4);
        assert!(sent
            .iter()
            .all(|(node, request)| node.as_deref() == Some("fp-laptop")
                && matches!(request, Request::ResizeSession { name, .. } if name == "build")));
        assert!(
            matches!(&sent[3].1, Request::ResizeSession { instance_id, .. } if instance_id == "replacement")
        );
        ui.remote_input_enabled = false;
        ui.resize_pane(90, 30, clock.now(), |_, _| panic!("read-only resize"));
    }

    #[test]
    fn local_pane_resize_retries_failure_with_bounded_frequency_and_skips_ended() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.resize_pane(100, 24, clock.now(), |node, request| {
            assert_eq!(node, None);
            assert!(matches!(request, Request::ResizeSession { instance_id, .. } if instance_id == "instance-dev"));
            Ok(Response::WrongInstance)
        });
        // A resize error notice changes the geometry once; thereafter throttle.
        ui.resize_pane(100, 24, clock.now(), |_, _| Ok(Response::WrongInstance));
        ui.resize_pane(100, 24, clock.now(), |_, _| panic!("unthrottled retry"));
        clock.advance(Duration::from_secs(1));
        ui.resize_pane(100, 24, clock.now(), |_, _| Ok(Response::Ok));
        ui.resize_pane(100, 24, clock.now(), |_, _| {
            panic!("successful resize repeated")
        });
        ui.sessions.presentation_rows_mut()[0].alive = false;
        ui.resize_pane(100, 24, clock.now(), |_, _| panic!("ended resize"));
    }

    #[test]
    fn old_remote_receiver_reports_resize_unsupported_without_repeated_attempts() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen_rows(120));
        let mut calls = 0;
        ui.resize_pane(100, 24, clock.now(), |_, request| {
            calls += 1;
            assert!(matches!(request, Request::ResizeSession { .. }));
            Ok(Response::Error("invalid remote request".into()))
        });
        assert_eq!(
            ui.notice.as_ref().map(|(notice, _)| notice.as_str()),
            Some("remote receiver is too old for ResizeSession; upgrade it; pane was not resized")
        );
        clock.advance(Duration::from_secs(5));
        ui.resize_pane(100, 24, clock.now(), |_, _| {
            calls += 1;
            panic!("unsupported resize was retried")
        });
        assert_eq!(calls, 1);
    }

    #[test]
    fn registry_cluster_rebinds_tree_search_and_composer_without_stealing_text() {
        use crossterm::event::{KeyCode, KeyModifiers};
        let mut ui = make_ui("studio", vec![session("dev", true)], Duration::ZERO);
        ui.set_keymap(crate::test_support::keymap(
            r#"
            remuda.rebind('cluster.tree', 'cluster.detach', 'M-q')
            remuda.rebind('cluster.tree', 'cluster.search', 'z')
            remuda.rebind('cluster.search', 'cluster.search.clear', 'M-e')
            remuda.rebind('cluster.composer', 'cluster.composer.submit', 'M-s')
        "#,
        ));
        assert!(!ui.key_event(
            crossterm::event::KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            Duration::ZERO
        ));
        assert!(ui.key_event(
            crossterm::event::KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT),
            Duration::ZERO
        ));
        ui.key(KeyCode::Char('/'));
        assert!(ui.query.is_none());
        ui.key(KeyCode::Char('z'));
        ui.key(KeyCode::Char('q'));
        ui.key(KeyCode::Esc);
        assert_eq!(ui.query.as_deref(), Some("q"));
        key_event(
            &mut ui,
            KeyCode::Char('e'),
            KeyModifiers::ALT,
            Duration::ZERO,
        );
        assert!(ui.query.is_none());
        ui.composer_focused = true;
        ui.key(KeyCode::Char('q'));
        ui.key(KeyCode::Enter);
        assert_eq!(ui.composer.text(), "q");
        key_event(
            &mut ui,
            KeyCode::Char('s'),
            KeyModifiers::ALT,
            Duration::ZERO,
        );
        assert_eq!(ui.composer.text(), "q");
        assert_eq!(ui.input_queue.items().count(), 1);
        assert!(ui
            .keymap
            .display_help("cluster.tree", &[])
            .contains("Alt-q detach"));
    }

    #[test]
    fn registry_cluster_confirmation_rebind_cancels_every_other_key() {
        use crossterm::event::{KeyCode, KeyModifiers};
        let mut ui = make_ui("studio", sessions(), Duration::ZERO);
        ui.set_keymap(crate::test_support::keymap(
            r#"
            remuda.rebind('cluster.confirm', 'cluster.confirm.accept', 'M-y')
            remuda.unbind('cluster.confirm', 'Y')
        "#,
        ));
        ui.confirmation.begin("dev".into(), "instance".into());
        ui.key(KeyCode::Char('y'));
        assert!(ui.pending_close.is_none());
        ui.confirmation.begin("dev".into(), "instance".into());
        key_event(
            &mut ui,
            KeyCode::Char('y'),
            KeyModifiers::ALT,
            Duration::ZERO,
        );
        assert_eq!(ui.pending_close.as_ref().unwrap().instance_id, "instance");
        let mut footer = Vec::new();
        ui.confirmation.begin("dev".into(), "instance".into());
        ui.append_footer(&mut footer, 40);
        let help = footer.join(" ");
        assert!(help.contains("Alt-y confirm") && help.contains("other key cancels"));
    }

    #[test]
    fn registry_cluster_remote_exit_redraw_and_input_safety_are_contextual() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        ui.set_keymap(crate::test_support::keymap(
            r#"
            remuda.rebind('cluster.remote.keys', 'cluster.remote.back', 'M-e')
            remuda.rebind('cluster.tree', 'cluster.remote.keys', 'M-k')
            remuda.rebind('cluster.runtime', 'cluster.redraw', 'M-r')
        "#,
        ));
        let redraw = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT);
        assert!(ui.is_redraw(&Event::Key(redraw)));
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert!(!ui.is_redraw(&Event::Key(KeyEvent { kind, ..redraw })));
        }
        ui.remote_input_enabled = false;
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::ALT, clock.now());
        assert!(
            ui.remote_keys_mode.is_none(),
            "remapping cannot enable read-only input"
        );
        ui.remote_input_enabled = true;
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        assert!(
            ui.remote_keys_mode.is_none(),
            "old entry binding must disappear"
        );
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::ALT, clock.now());
        assert!(ui.remote_keys_mode.is_some());
        assert!(
            !ui.is_redraw(&Event::Key(redraw)),
            "raw input owns redraw keys"
        );
        key_event(
            &mut ui,
            KeyCode::Char('4'),
            KeyModifiers::CONTROL,
            clock.now(),
        );
        key_event(
            &mut ui,
            KeyCode::Char('l'),
            KeyModifiers::CONTROL,
            clock.now(),
        );
        assert_eq!(ui.remote_key_buffers.front().unwrap().bytes, b"\x1c\x0c");
        let frame = ui.render_text(40, 12, "", &clock);
        assert!(frame.lines().next().unwrap().contains("Alt-e back"));
        key_event(&mut ui, KeyCode::Char('e'), KeyModifiers::ALT, clock.now());
        assert!(ui.remote_keys_mode.is_none());
        assert_eq!(
            ui.remote_key_buffers.front().unwrap().bytes,
            b"\x1c\x0c",
            "exit is not sent"
        );
        ui.remote_snapshot.nodes[0].sessions[0].alive = false;
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::ALT, clock.now());
        assert!(ui.remote_keys_mode.is_none(), "ended target stays disabled");
    }

    #[test]
    fn registry_cluster_raw_control_bytes_preserve_transport_identity() {
        use crossterm::event::{KeyCode, KeyModifiers};
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        ui.set_keymap(crate::test_support::keymap(
            r#"
            remuda.rebind('cluster.remote.keys', 'cluster.remote.back', 'M-e')
        "#,
        ));
        ui.key(KeyCode::Char('k'));
        let mut expected = Vec::new();
        for alt in [false, true] {
            let modifiers = KeyModifiers::CONTROL
                | if alt {
                    KeyModifiers::ALT
                } else {
                    KeyModifiers::NONE
                };
            for (ch, byte) in [('h', 0x08), ('j', 0x0a), ('@', 0x00), (' ', 0x00)] {
                key_event(&mut ui, KeyCode::Char(ch), modifiers, clock.now());
                if alt {
                    expected.push(0x1b);
                }
                expected.push(byte);
            }
        }
        assert_eq!(
            ui.remote_key_buffers.front().unwrap().bytes,
            expected,
            "command aliases must never change forwarded control bytes"
        );
        key_event(
            &mut ui,
            KeyCode::Char('4'),
            KeyModifiers::CONTROL,
            clock.now(),
        );
        expected.push(0x1c);
        assert_eq!(ui.remote_key_buffers.front().unwrap().bytes, expected);
        key_event(&mut ui, KeyCode::Char('e'), KeyModifiers::ALT, clock.now());
        assert!(ui.remote_keys_mode.is_none());
        assert_eq!(
            ui.remote_key_buffers.front().unwrap().bytes,
            expected,
            "exit is intercepted"
        );
    }

    #[test]
    fn registry_cluster_unicode_help_wraps_and_unbinding_removes_dispatch_and_hint() {
        use crossterm::event::{KeyCode, KeyModifiers};
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        ui.set_keymap(crate::test_support::keymap(r#"
            remuda.unbind('cluster.remote.keys', 'C-4')
            remuda.define_key{context='cluster.remote.keys', key='C-M-e', action='cluster.remote.back',
                help='돌아가기 long effective exit description that requires wrapping'}
            remuda.unbind('cluster.tree', 'q')
        "#));
        assert!(!ui.key(KeyCode::Char('q')));
        assert!(!ui
            .keymap
            .display_help("cluster.tree", &[])
            .contains("q detach"));
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        let frame = ui.render_text(40, 12, "", &clock);
        assert!(frame.contains("Ctrl-Alt-E 돌아가기"), "{frame}");
        assert!(frame.contains("requires wrapping"), "{frame}");
        assert!(frame
            .lines()
            .all(|line| unicode_width::UnicodeWidthStr::width(line) <= 40));
        key_event(
            &mut ui,
            KeyCode::Char('e'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
            clock.now(),
        );
        assert!(ui.remote_keys_mode.is_none());
        ui.keymap.diagnostic = Some("bad init.lua".into());
        let mut footer = Vec::new();
        ui.append_footer(&mut footer, 40);
        assert!(footer.join(" ").contains("keymap config: bad init.lua"));
    }

    #[test]
    fn the_input_wait_ends_early_when_the_remote_snapshot_changes() {
        let clock = ManualClock::new();
        let generation = std::cell::Cell::new(7);
        let mut slices = Vec::new();
        let ready = super::wait_for_input_or_remote(
            &clock,
            |slice| {
                slices.push(slice);
                clock.advance(slice);
                if slices.len() == 3 {
                    generation.set(8);
                }
                Ok(false)
            },
            || generation.get(),
            7,
            super::INPUT_WAIT,
        )
        .unwrap();
        assert!(!ready);
        assert_eq!(slices.len(), 3, "{slices:?}");
        assert!(
            clock.now() < Duration::from_millis(100),
            "{:?}",
            clock.now()
        );

        let clock = ManualClock::new();
        let mut waited = Duration::ZERO;
        let ready = super::wait_for_input_or_remote(
            &clock,
            |slice| {
                waited += slice;
                clock.advance(slice);
                Ok(false)
            },
            || 7,
            7,
            super::INPUT_WAIT,
        )
        .unwrap();
        assert!(!ready);
        assert_eq!(
            waited,
            Duration::from_millis(250),
            "a quiet wait keeps its budget"
        );

        let clock = ManualClock::new();
        assert!(
            super::wait_for_input_or_remote(&clock, |_| Ok(true), || 7, 7, super::INPUT_WAIT)
                .unwrap()
        );
    }

    #[test]
    fn an_update_that_landed_before_the_wait_ends_it_after_one_input_slice() {
        // The baseline is read before sync/render; the update landed during them.
        let clock = ManualClock::new();
        let mut slices = Vec::new();
        let ready = super::wait_for_input_or_remote(
            &clock,
            |slice| {
                slices.push(slice);
                clock.advance(slice);
                Ok(false)
            },
            || 8,
            7,
            super::INPUT_WAIT,
        )
        .unwrap();
        assert!(!ready);
        assert_eq!(
            slices,
            vec![Duration::from_millis(25)],
            "input still gets one bounded poll before the remote redraw"
        );
    }

    #[test]
    fn ready_input_wins_over_a_remote_change() {
        // Queued input with an already-moved snapshot is still read first.
        let clock = ManualClock::new();
        let mut slices = Vec::new();
        let ready = super::wait_for_input_or_remote(
            &clock,
            |slice| {
                slices.push(slice);
                Ok(true)
            },
            || 8,
            7,
            super::INPUT_WAIT,
        )
        .unwrap();
        assert!(ready);
        assert_eq!(slices, vec![Duration::from_millis(25)]);

        // Remote changes on every pass never starve input that is ready.
        let clock = ManualClock::new();
        let generation = std::cell::Cell::new(7);
        let mut inputs = 0;
        for pass in 0..20 {
            let seen = generation.get();
            generation.set(seen + 1);
            let ready = super::wait_for_input_or_remote(
                &clock,
                |_| Ok(pass % 2 == 0),
                || generation.get(),
                seen,
                super::INPUT_WAIT,
            )
            .unwrap();
            if ready {
                inputs += 1;
            }
            assert_eq!(ready, pass % 2 == 0, "pass {pass}");
        }
        assert_eq!(inputs, 10);
    }

    #[test]
    fn a_frame_reaches_the_terminal_as_one_synchronized_write() {
        #[derive(Default)]
        struct Writes(Vec<Vec<u8>>);
        impl std::io::Write for Writes {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.push(bytes.to_vec());
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let frame = present(None, parsed_frame("one\r\ntwo\r\nthree", 20, 4).screen());
        assert!(frame.contains(&b'\n'), "a full repaint has line feeds");
        let mut terminal = Writes::default();
        super::write_frame(&mut terminal, &frame).unwrap();

        assert_eq!(terminal.0.len(), 1, "one write call per frame");
        let written = &terminal.0[0];
        assert!(written.starts_with(b"\x1b[?2026h"), "{written:?}");
        assert!(written.ends_with(b"\x1b[?2026l"), "{written:?}");
        assert_eq!(&written[8..written.len() - 8], frame.as_slice());
    }

    /// Fails once in the chosen way, then records every later write.
    struct FailingTerminal {
        failure: Failure,
        failed: bool,
        written: Vec<Vec<u8>>,
    }

    #[derive(Clone, Copy, Debug)]
    enum Failure {
        AfterBegin,
        WriteZero,
        WouldBlock,
        Flush,
    }

    impl std::io::Write for FailingTerminal {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if !self.failed {
                match self.failure {
                    Failure::AfterBegin if bytes.starts_with(super::SYNC_BEGIN) => {
                        self.written.push(super::SYNC_BEGIN.to_vec());
                        return Ok(super::SYNC_BEGIN.len());
                    }
                    Failure::AfterBegin => {
                        self.failed = true;
                        return Err(std::io::Error::other("terminal went away"));
                    }
                    Failure::WriteZero => {
                        self.failed = true;
                        return Ok(0);
                    }
                    Failure::WouldBlock => {
                        self.failed = true;
                        return Err(std::io::ErrorKind::WouldBlock.into());
                    }
                    Failure::Flush => {}
                }
            }
            self.written.push(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            if matches!(self.failure, Failure::Flush) && !self.failed {
                self.failed = true;
                return Err(std::io::Error::other("flush failed"));
            }
            Ok(())
        }
    }

    #[test]
    fn a_failed_frame_write_still_ends_synchronized_output() {
        let frame = present(None, parsed_frame("one\r\ntwo", 20, 4).screen());
        for failure in [
            Failure::AfterBegin,
            Failure::WriteZero,
            Failure::WouldBlock,
            Failure::Flush,
        ] {
            let mut terminal = FailingTerminal {
                failure,
                failed: false,
                written: Vec::new(),
            };
            assert!(
                super::write_frame(&mut terminal, &frame).is_err(),
                "{failure:?}"
            );
            assert_eq!(
                terminal.written.last().map(Vec::as_slice),
                Some(super::SYNC_END),
                "{failure:?}: {:?}",
                terminal.written
            );
        }
    }

    #[test]
    fn leaving_the_tui_ends_synchronized_output_on_return_and_on_panic() {
        #[derive(Clone, Default)]
        struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Shared {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let returned = Shared::default();
        drop(super::SyncReset(returned.clone()));
        assert_eq!(returned.0.lock().unwrap().as_slice(), super::SYNC_END);

        let panicked = Shared::default();
        let guard_output = panicked.clone();
        let result = std::panic::catch_unwind(move || {
            let _reset = super::SyncReset(guard_output);
            panic!("render failed");
        });
        assert!(result.is_err());
        assert_eq!(panicked.0.lock().unwrap().as_slice(), super::SYNC_END);
    }

    #[test]
    fn presenter_emits_nothing_for_an_unchanged_frame() {
        let parser = parsed_frame("hello", 80, 24);

        assert!(present(Some(parser.screen()), parser.screen()).is_empty());
    }

    #[test]
    fn an_unchanged_frame_recovers_terminal_damage_after_the_repaint_interval() {
        let next = parsed_frame("tree\nselected pane\nfooter", 40, 8);
        let mut terminal = parsed_frame("tree\nselected pane\nfooter", 40, 8);
        terminal.process(b"\x1b[Hafterimage\x1b[7;1Hstale input");
        let mut last_full = Duration::ZERO;
        assert!(super::present_with_recovery(
            Some(next.screen()),
            next.screen(),
            Duration::from_secs(4),
            &mut last_full
        )
        .is_empty());
        terminal.process(&super::present_with_recovery(
            Some(next.screen()),
            next.screen(),
            Duration::from_secs(5),
            &mut last_full,
        ));
        assert_eq!(terminal.screen().contents(), next.screen().contents());
        assert_eq!(last_full, Duration::from_secs(5));
        assert!(super::present_with_recovery(
            Some(next.screen()),
            next.screen(),
            Duration::from_secs(6),
            &mut last_full
        )
        .is_empty());
    }

    #[test]
    fn remote_file_hyperlinks_are_retained_for_hit_testing_but_not_sent_to_the_host() {
        let uri = "file:///source/guide.md";
        let row = super::preview_screen_row(
            &[StyledCell {
                text: "guide".into(),
                hyperlink: Some(uri.into()),
                ..Default::default()
            }],
            true,
        );
        let parsed = parsed_frame(&row, 80, 24);
        let cell = parsed.screen().cell(0, 0).unwrap();
        assert!(super::is_file_link(cell));
        assert!(cell.underline());
        let transmitted = present(None, parsed.screen());
        let mut terminal = vt100::Parser::new(24, 80, 0);
        terminal.process(&transmitted);
        assert_eq!(terminal.screen().contents().trim_end(), "guide");
        assert_eq!(terminal.screen().cell(0, 0).unwrap().hyperlink(), None);
        assert!(terminal.screen().cell(0, 0).unwrap().underline());
    }

    #[test]
    fn presenter_emits_only_the_changed_cell() {
        let previous = parsed_frame("hello", 80, 24);
        let next = parsed_frame("hallo", 80, 24);
        let diff = present(Some(previous.screen()), next.screen());

        assert!(!diff.is_empty());
        assert!(diff.len() < 20, "unexpectedly large diff: {diff:?}");
    }

    #[test]
    fn presenter_diff_round_trips_hangul_wide_cells() {
        let previous = parsed_frame("hello", 80, 24);
        let next = parsed_frame("안녕하세요", 80, 24);
        let mut terminal = vt100::Parser::new(24, 80, 0);
        terminal.process(&present(None, previous.screen()));
        terminal.process(&present(Some(previous.screen()), next.screen()));

        assert_eq!(terminal.screen().contents(), next.screen().contents());
    }

    #[test]
    fn presenter_forces_full_repaint_after_resize() {
        let previous = parsed_frame("before", 80, 24);
        let next = parsed_frame("after", 40, 24);
        let repaint = present(Some(previous.screen()), next.screen());

        assert!(repaint.starts_with(b"\x1b[2J\x1b[H"));
        let mut terminal = vt100::Parser::new(24, 40, 0);
        terminal.process(&repaint);
        assert_eq!(terminal.screen().contents(), next.screen().contents());
    }

    #[test]
    fn zero_and_extreme_terminal_dimensions_are_bounded() {
        assert_eq!(normalized_terminal_size(0, 0), (1, 1));
        let (cols, rows) = normalized_terminal_size(u16::MAX, u16::MAX);
        assert_eq!(cols, 512);
        assert_eq!(rows, 256);
        assert!(u32::from(cols) * u32::from(rows) <= 131_072);
        let (cols, rows) = normalized_terminal_size(512, 1000);
        assert_eq!(cols, 512);
        assert_eq!(rows, 256);
    }

    #[test]
    fn presenter_preserves_osc_link_metadata() {
        let uri = "https://github.com/org/project";
        let frame = format!("\x1b]8;;{uri}\x1b\\Link\x1b]8;;\x1b\\!");
        let next = parsed_frame(&frame, 10, 2);
        let rendered = present(None, next.screen());
        let mut terminal = vt100::Parser::new(2, 10, 0);
        terminal.process(&rendered);
        assert_eq!(terminal.screen().cell(0, 0).unwrap().hyperlink(), Some(uri));
        assert_eq!(terminal.screen().cell(0, 4).unwrap().hyperlink(), None);
    }

    #[test]
    fn presenter_preserves_wrap_pending_cursor_state() {
        let previous = parsed_frame("abc", 4, 2);
        let next = parsed_frame("abcd", 4, 2);
        let diff = present(Some(previous.screen()), next.screen());
        let mut terminal = vt100::Parser::new(2, 4, 0);
        terminal.process(&present(None, previous.screen()));
        terminal.process(&diff);
        terminal.process(b"X");
        let expected = parsed_frame("abcdX", 4, 2);

        assert_eq!(terminal.screen().contents(), expected.screen().contents());
        assert_eq!(
            terminal.screen().cursor_position(),
            expected.screen().cursor_position()
        );
    }

    #[test]
    fn resize_invalidates_the_frame_cache_even_when_dimensions_return() {
        let original = parsed_frame("preserved beyond narrow width", 16, 3);
        let next = parsed_frame("preserved beyond narrow width", 16, 3);
        let mut terminal = vt100::Parser::new(3, 16, 0);
        terminal.process(&present(None, original.screen()));
        terminal.screen_mut().set_size(3, 8);
        terminal.screen_mut().set_size(3, 16);
        assert!(!terminal.screen().contents().contains("beyond narrow"));

        let resize = crossterm::event::Event::Resize(8, 3);
        assert!(resize_requires_full_repaint(&resize));
        let repaint = present(None, next.screen());
        terminal.process(&repaint);
        assert_eq!(terminal.screen().contents(), next.screen().contents());
    }

    #[test]
    fn presenter_keeps_combining_marks_in_their_cell() {
        let text = "e\u{301}";
        let next = parsed_frame(text, 8, 2);
        assert_eq!(next.screen().cell(0, 0).unwrap().contents(), text);
        let mut terminal = vt100::Parser::new(2, 8, 0);
        terminal.process(&present(None, next.screen()));
        assert_eq!(terminal.screen().cell(0, 0).unwrap().contents(), text);
    }

    struct FakeRemoteSource(Mutex<RemoteSnapshot>);

    struct FakeRemoteInput {
        response: Mutex<Option<Response>>,
        requests: Mutex<Vec<(String, Request)>>,
    }

    impl FakeRemoteInput {
        fn new(response: Response) -> Self {
            Self {
                response: Mutex::new(Some(response)),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    impl RemoteInputTransport for FakeRemoteInput {
        fn send_input(&self, node: &str, request: &Request) -> std::io::Result<Response> {
            self.requests
                .lock()
                .unwrap()
                .push((node.into(), request.clone()));
            Ok(self.response.lock().unwrap().take().unwrap())
        }
    }

    impl FakeRemoteSource {
        fn replace(&self, snapshot: RemoteSnapshot) {
            *self.0.lock().unwrap() = snapshot;
        }
    }

    impl RemoteSource for FakeRemoteSource {
        fn snapshot(&self) -> RemoteSnapshot {
            let mut snapshot = self.0.lock().unwrap().clone();
            for node in &mut snapshot.nodes {
                node.ensure_visible_fixture_sessions();
            }
            snapshot
        }
    }

    fn remote_screen(text: &str) -> ScreenSnapshot {
        ScreenSnapshot {
            cells: vec![vec![StyledCell {
                hyperlink: None,
                text: text.into(),
                fg: Color::Default,
                bg: Color::Default,
                bold: false,
                dim: false,
                italic: false,
                underline: false,
                inverse: false,
                wide: false,
            }]],
            wrapped: vec![false],
            cursor: Cursor {
                row: 0,
                col: 0,
                visible: true,
            },
            scrollback_len: 0,
            scrollback_total: 0,
        }
    }

    #[test]
    fn colored_remote_cells_survive_both_layouts_without_style_bleed() {
        let clock = ManualClock::new();
        let mut screen = remote_screen("red");
        screen.cells[0][0].fg = Color::Idx(1);
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(screen),
        )));
        let mut ui = make_ui("local", vec![session("local", true)], Duration::ZERO);
        ui.remote_synced(&source);
        ui.select_target(Some("fp-laptop/build")).unwrap();
        for cols in [40, 100] {
            let rendered = ui.render(cols, 20, "", &clock);
            let parsed = parsed_frame(&rendered, cols, 20);
            let mut found = false;
            for row in 0..20 {
                for col in 0..cols {
                    let cell = parsed.screen().cell(row, col).unwrap();
                    if cell.contents() == "r" && cell.fgcolor() == vt100::Color::Idx(1) {
                        found = true;
                    }
                    if cell.contents() == "│" {
                        assert_eq!(cell.fgcolor(), vt100::Color::Default);
                    }
                }
            }
            assert!(found, "red cell lost at {cols} columns: {rendered:?}");
        }
    }

    #[test]
    fn foreground_only_blank_tails_do_not_hide_remote_output() {
        let clock = ManualClock::new();
        for foreground in [Color::Default, Color::Idx(1)] {
            let mut screen = remote_screen("important output");
            screen.cells.extend(vec![
                vec![StyledCell {
                    text: "   ".into(),
                    fg: foreground,
                    ..StyledCell::default()
                }];
                3
            ]);
            screen.wrapped.extend([false; 3]);
            let ui = selected_remote_ui(&clock, screen);
            let frame = parsed_frame(&ui.render(100, 4, "", &clock), 100, 4);
            assert!(
                frame.screen().contents().contains("important output"),
                "foreground-only blanks hid output: {foreground:?}"
            );
        }
    }

    #[test]
    fn meaningful_blank_backgrounds_inverse_and_underlines_remain_in_the_pane() {
        for cell in [
            StyledCell {
                text: "   ".into(),
                bg: Color::Idx(2),
                ..StyledCell::default()
            },
            StyledCell {
                text: "   ".into(),
                inverse: true,
                ..StyledCell::default()
            },
            StyledCell {
                text: "   ".into(),
                underline: true,
                ..StyledCell::default()
            },
        ] {
            let mut screen = remote_screen("important output");
            screen.cells.extend(vec![vec![cell.clone()]; 3]);
            screen.wrapped.extend([false; 3]);
            let body = super::remote_screen_text(&screen, false);
            let visible = super::visible_remote_pane_lines(&body, true, 2);
            assert_eq!(visible.len(), 2);
            assert!(
                !visible.iter().any(|line| line.contains("important output")),
                "meaningful styled blanks were removed: {cell:?}"
            );
        }
    }

    #[test]
    fn local_tree_uses_the_local_list_live_and_ended_colors() {
        let ui = make_ui(
            "local",
            vec![session("live", true), session("dead", false)],
            Duration::ZERO,
        );
        let parsed = parsed_frame(&ui.render(80, 20, "", &ManualClock::new()), 80, 20);
        for (row, color) in [(2, 2), (3, 1)] {
            assert!((0..40)
                .any(|col| parsed.screen().cell(row, col).unwrap().fgcolor()
                    == vt100::Color::Idx(color)));
        }
    }

    fn remote_snapshot(
        state: RemoteState,
        age: Duration,
        screen: Option<ScreenSnapshot>,
    ) -> RemoteSnapshot {
        let mut laptop = RemoteNodeSnapshot::fixture("fp-laptop".into(), "laptop".into(), state);
        laptop.last_sync_age = Some(age);
        laptop.last_updated_at = SystemTime::now().checked_sub(age);
        laptop.sessions = vec![RemoteSessionSnapshot {
            name: "build".into(),
            wire_name: "build".into(),
            instance_id: "remote-instance".into(),
            alive: true,
            output_version: Some(7),
            bracketed_paste: false,
            screen,
            last_error: None,
            program_status: None,
        }];
        RemoteSnapshot {
            nodes: vec![laptop],
            sampled_at: None,
        }
    }

    fn remote_screen_rows(rows: usize) -> ScreenSnapshot {
        ScreenSnapshot {
            cells: (0..rows)
                .map(|row| {
                    vec![StyledCell {
                        hyperlink: None,
                        text: format!("body-row-{row}"),
                        fg: Color::Default,
                        bg: Color::Default,
                        bold: false,
                        dim: false,
                        italic: false,
                        underline: false,
                        inverse: false,
                        wide: false,
                    }]
                })
                .collect(),
            wrapped: vec![false; rows],
            cursor: Cursor {
                row: rows.saturating_sub(1) as u16,
                col: 0,
                visible: true,
            },
            scrollback_len: 0,
            scrollback_total: 0,
        }
    }

    fn selected_remote_ui(clock: &ManualClock, screen: ScreenSnapshot) -> ClusterUi {
        selected_remote_ui_with_bracketed_paste(clock, screen, true)
    }

    #[test]
    fn aliased_remote_node_still_accepts_its_original_id_and_fingerprint() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        let node_id = crate::cluster::membership::addressing::node_label("fp-laptop");
        ui.remote_snapshot.nodes[0].name = format!("macbook ({node_id})");
        ui.select_target(Some(&format!("{node_id}/build"))).unwrap();
        ui.select_target(Some("fp-laptop/build")).unwrap();
        assert!(ui.render(80, 24, "", &clock).contains("macbook"));
        let label = ui.remote_snapshot.nodes[0].name.clone();
        assert!(
            ui.select_target(Some(&format!("{label}/build"))).is_err(),
            "display alias became a command target"
        );
    }

    #[test]
    fn local_targets_stay_stable_when_the_display_alias_changes_or_clears() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let fingerprint = "SHA256:local/identity";
        let node_id = crate::cluster::membership::addressing::node_label(fingerprint);
        for alias in [Some("macbook"), Some("renamed"), None] {
            let aliases = alias
                .map(|label| std::collections::BTreeMap::from([(fingerprint.into(), label.into())]))
                .unwrap_or_default();
            ui.set_local_identity(fingerprint, &aliases);
            assert_eq!(ui.node, alias.unwrap_or(&node_id));
            for target in ["studio", node_id.as_str(), fingerprint] {
                ui.select_target(Some(&format!("{target}/dev"))).unwrap();
                assert!(ui.remote_active.is_none());
            }
            if let Some(alias) = alias {
                assert!(ui.select_target(Some(&format!("{alias}/dev"))).is_err());
                let decorated = format!("{alias} ({node_id})/dev");
                assert!(ui.select_target(Some(&decorated)).is_err());
            }
        }
    }

    #[test]
    fn remote_fingerprint_with_slashes_preserves_the_session_name() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        let node = &mut ui.remote_snapshot.nodes[0];
        node.registry_key = "SHA256:peer/key".into();
        node.name = "friendly (node-peerkey)".into();
        node.sessions[0].name = "build/task".into();
        ui.select_target(Some("SHA256:peer/key/build/task"))
            .unwrap();
        ui.select_target(Some("node-peerkey/build/task")).unwrap();
        assert!(ui
            .select_target(Some("friendly (node-peerkey)/build/task"))
            .is_err());
    }

    fn selected_remote_ui_with_bracketed_paste(
        clock: &ManualClock,
        screen: ScreenSnapshot,
        bracketed_paste: bool,
    ) -> ClusterUi {
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, Some(screen));
        snapshot.nodes[0].sessions[0].bracketed_paste = bracketed_paste;
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui
    }

    fn key_event(
        ui: &mut ClusterUi,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
        now: Duration,
    ) {
        ui.key_event(crossterm::event::KeyEvent::new(code, modifiers), now);
    }

    #[test]
    fn raw_mode_frames_use_carriage_return_line_feed() {
        assert_eq!(terminal_frame("a\nb\r\nc"), "a\r\nb\r\nc");
    }

    #[test]
    fn input_key_controls_cannot_move_the_tree_or_add_status_rows() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.input_queue.enqueue(
            "dev".into(),
            "instance-dev".into(),
            "client".into(),
            1,
            b"command\r\nextra\x1b[HOVERWRITE\x1b[2J".to_vec(),
            Instant::now(),
        );
        let frame = ui.render(80, 24, "pane", &clock);
        assert!(
            !frame.contains("\x1b[H") && !frame.contains("\x1b[2J"),
            "queued input leaked cursor/clear escapes: {frame:?}"
        );
        assert!(!frame.contains('\r'), "queued input leaked carriage return");
        assert_eq!(frame.lines().count(), 24, "queued input added a status row");
        let parsed = parsed_frame(&frame, 80, 24);
        assert!(parsed.screen().contents().starts_with("remuda · cluster"));
    }

    #[test]
    fn acknowledged_input_does_not_keep_three_command_rows_on_screen() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let now = Instant::now();
        for seq in 1..=3 {
            ui.input_queue.enqueue(
                "dev".into(),
                "instance-dev".into(),
                "client".into(),
                seq,
                format!("long command {seq}\r").into_bytes(),
                now,
            );
            let batch = ui.input_queue.begin_due(now).unwrap();
            ui.input_queue.finish(
                batch.seq,
                super::queue::SendOutcome::Ack { duplicate: false },
                now,
            );
        }
        let frame = ui.render(80, 24, "pane", &clock);
        assert!(
            !frame.contains("Input sent"),
            "finished rows remain: {frame}"
        );
        assert!(!frame.contains("long command"));
    }

    #[test]
    fn remote_close_error_text_is_safe_in_the_rendered_frame() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let hostile =
            "close \u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7} \u{1b}]2;title\u{1b}\\ tail\rtext";

        ui.close_completed(
            Some("fp-laptop"),
            "build".into(),
            "build".into(),
            "remote-instance".into(),
            Ok(Response::Error(hostile.into())),
            clock.now(),
        );
        let frame = ui.render_text(80, 24, "", &clock);

        assert_remote_text_is_safe(&frame);
        assert!(frame.contains("tailtext"), "{frame:?}");
        assert!(!frame.contains("tail\rtext"), "{frame:?}");
    }

    #[test]
    fn remote_input_error_status_is_safe_in_the_rendered_frame() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let now = Instant::now();
        let hostile =
            "tail\rtext \u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7} \u{1b}]2;title\u{1b}\\";
        assert!(ui.input_queue.enqueue_target(
            InputTarget {
                remote_node: Some("fp-laptop".into()),
                name: "build".into(),
                instance_id: "remote-instance".into(),
            },
            None,
            "client".into(),
            1,
            b"input".to_vec(),
            now,
        ));
        let batch = ui.input_queue.begin_due(now).unwrap();
        ui.input_queue
            .finish(batch.seq, SendOutcome::IoFailure(hostile.into()), now);

        let frame = ui.render_text(80, 24, "", &clock);

        assert_remote_text_is_safe(&frame);
        assert!(frame.contains("tailtext"), "{frame:?}");
        assert!(!frame.contains("tail\rtext"), "{frame:?}");
    }

    #[test]
    fn remote_cell_text_cannot_inject_terminal_controls_into_the_frame() {
        let clock = ManualClock::new();
        let mut screen = remote_screen_rows(1);
        screen.cells[0][0].text =
            "tail\rtext ordinary \u{1b}[31mred\u{1b}[0m \u{1b}]0;pwn\u{7} \u{1b}]2;title\u{1b}\\"
                .into();
        let ui = selected_remote_ui(&clock, screen);

        let rendered = ui.render_text(80, 24, "", &clock);
        let terminal_input = terminal_frame(&rendered);
        assert!(terminal_input.contains("tailtext ordinary"));
        assert!(rendered.contains("tailtext"), "{rendered:?}");
        assert!(!rendered.contains("tail\rtext"), "{rendered:?}");
        assert!(
            terminal_input
                .match_indices('\r')
                .all(|(index, _)| { terminal_input.as_bytes().get(index + 1) == Some(&b'\n') }),
            "terminal frame contains a lone carriage return: {terminal_input:?}"
        );
        assert!(
            !terminal_input
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\r' | '\n')),
            "{terminal_input:?}"
        );

        let output = present(None, parsed_frame(&rendered, 80, 24).screen());
        assert!(
            output.windows(2).any(|bytes| bytes == b"\x1b["),
            "TUI styling is retained"
        );
    }

    #[test]
    fn remote_keys_mode_uses_terminal_bytes_and_forwards_escape_control_and_navigation_keys() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        for (code, modifiers) in [
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
            (KeyCode::Up, KeyModifiers::NONE),
            (KeyCode::Tab, KeyModifiers::NONE),
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::Char('y'), KeyModifiers::NONE),
        ] {
            key_event(&mut ui, code, modifiers, clock.now());
        }
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        let queued = ui
            .input_queue
            .items()
            .map(|batch| batch.bytes.clone())
            .collect::<Vec<_>>();
        assert_eq!(queued, [b"\x1b\x03\x1b[A\t\ry".to_vec()]);
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let sent = transport.requests.lock().unwrap();
        assert_eq!(sent.len(), 1, "a burst of keys should be one Input");
        assert!(matches!(
            &sent[0].1,
            Request::Input { bytes, .. }
                if bytes == b"\x1b\x03\x1b[A\t\ry"
        ));
    }

    #[test]
    fn ctrl_backslash_leaves_remote_keys_mode_without_sending_the_exit_key() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("KEYS laptop/build · Ctrl-\\ back"));

        key_event(
            &mut ui,
            KeyCode::Char('\\'),
            KeyModifiers::CONTROL,
            clock.now(),
        );

        assert!(!ui
            .render_text(80, 24, "", &clock)
            .contains("KEYS laptop/build"));
        assert_eq!(ui.input_queue.items().count(), 0);
    }

    #[test]
    fn close_prompt_keeps_choices_visible_at_40_columns() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        snapshot.nodes[0].name = "laptop-with-a-very-long-name".into();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        key_event(&mut ui, KeyCode::Char('x'), KeyModifiers::NONE, clock.now());

        let frame = ui.render_text(40, 24, "", &clock);
        let help = frame.lines().collect::<Vec<_>>().join(" ");
        assert!(
            help.contains("y confirm") && help.contains("other key cancels"),
            "{frame}"
        );
        assert!(frame.contains('…'), "long target should be elided: {frame}");
        assert!(frame
            .lines()
            .all(|line| unicode_width::UnicodeWidthStr::width(line) <= 40));
    }

    #[test]
    fn keys_hint_keeps_exit_binding_visible_at_40_columns() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        snapshot.nodes[0].name = "laptop-with-a-very-long-name".into();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());

        let frame = ui.render_text(40, 24, "", &clock);
        let hint = frame.lines().next().expect("keys hint is rendered");
        assert!(
            hint.contains("Ctrl-\\ back"),
            "hint lost exit binding: {hint:?}"
        );
        assert!(hint.contains('…'), "long target should be elided: {hint:?}");
        assert!(hint.chars().count() <= 40, "hint too wide: {hint:?}");
    }

    #[test]
    fn default_footer_is_only_the_help_hint_at_40_columns() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let frame = ui.render_text(40, 24, "", &clock);
        let footer = frame.lines().last().unwrap_or_default();
        assert_eq!(footer.trim(), "? help", "default footer: {footer:?}");

        ui.key(crossterm::event::KeyCode::Char('?'));
        let help = ui.render_text(40, 24, "", &clock);
        for binding in ["Enter", "k", "x", "/", "!", "q"] {
            assert!(help.contains(binding), "help screen lost {binding}: {help}");
        }
    }

    #[test]
    fn status_glyphs_preserve_other_state_markers() {
        assert_eq!(status_glyph(RemoteState::Reachable), '●');
        assert_eq!(status_glyph(RemoteState::Stale), '?');
        assert_eq!(status_glyph(RemoteState::Reconnecting), '~');
        assert_eq!(status_glyph(RemoteState::Unreachable), 'x');
        assert_eq!(session_glyph(true), '●');
        assert_eq!(session_glyph(false), '-');
        assert_eq!(ERROR_GLYPH, '!');
        for glyph in ['?', '~', 'x', '-', '!'] {
            assert!(glyph.is_ascii(), "{glyph} must not be ambiguous-width");
            assert_eq!(visible_width(&glyph.to_string()), 1);
        }
    }

    #[test]
    fn session_cell_keeps_the_glyph_first_and_adds_pending() {
        assert_eq!(session_cell(true, false, 0), "●");
        assert_eq!(session_cell(false, false, 0), "-");
        assert_eq!(session_cell(true, true, 0), "!");
        assert_eq!(session_cell(true, false, 2), "● +2");
        assert_eq!(session_cell(false, true, 12), "! +12");
    }

    #[test]
    fn remote_program_status_icons_expire_and_never_override_transport_error() {
        use remuda_core::session::agent::{ProgramState, ProgramStatus};
        let observed_at = std::time::Instant::now();
        let blocked = crate::workspace::catalog::remote::RemoteProgramStatus {
            status: ProgramStatus {
                state: ProgramState::Blocked,
                app: None,
                kind: None,
                progress: None,
            },
            age_at_observation_ms: 0,
            observed_at,
        };
        assert_eq!(
            super::remote_program_cell(true, false, 0, Some(&blocked), observed_at),
            "!"
        );
        assert_eq!(
            super::remote_program_cell(
                true,
                false,
                0,
                Some(&blocked),
                observed_at + Duration::from_secs(3601)
            ),
            "●"
        );
        assert_eq!(
            super::remote_program_cell(true, true, 0, Some(&blocked), observed_at),
            "!"
        );
    }

    #[test]
    fn attention_filter_includes_fresh_blocked_and_error_only() {
        use remuda_core::session::agent::{ProgramState, ProgramStatus};
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.attention_only = true;
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
        for (state, age, expected) in [
            (ProgramState::Blocked, 0, true),
            (ProgramState::Error, 0, true),
            (ProgramState::Working, 0, false),
            (ProgramState::Blocked, 3_601_000, false),
        ] {
            snapshot.nodes[0].sessions[0].program_status =
                Some(crate::workspace::catalog::remote::RemoteProgramStatus {
                    status: ProgramStatus {
                        state,
                        app: None,
                        kind: None,
                        progress: None,
                    },
                    age_at_observation_ms: age,
                    observed_at: std::time::Instant::now(),
                });
            ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot.clone())));
            ui.remote_expanded.insert("fp-laptop".into());
            let visible = ui.visible_tree_rows(clock.now()).iter().any(
                |row| matches!(row, TreeSelection::RemoteSession { name, .. } if name == "build"),
            );
            assert_eq!(visible, expected, "state={state:?} age={age}");
            let rendered = ui.render_text(80, 24, "", &clock);
            assert_eq!(rendered.contains("build"), expected, "{rendered}");
        }
        snapshot.nodes[0].state = RemoteState::Unreachable;
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        assert!(ui.visible_tree_rows(clock.now()).iter().any(
            |row| matches!(row, TreeSelection::RemoteSession { name, .. } if name == "build")
        ));
    }

    #[test]
    fn status_style_marks_health_transition_and_failure() {
        assert_eq!(status_style("●"), Some("\x1b[1;32m"));
        assert_eq!(status_style("~ +1"), Some("\x1b[33m"));
        assert_eq!(status_style("?"), Some("\x1b[33m"));
        assert_eq!(status_style("x"), Some("\x1b[31m"));
        assert_eq!(status_style("-"), Some("\x1b[31m"));
        assert_eq!(status_style("! +2"), Some("\x1b[31m"));
        assert_eq!(status_style("· words"), None);
    }

    fn glyph_column(line: &str, glyph: char) -> usize {
        let plain = crate::terminal::text::strip_terminal_controls(line);
        let byte = plain
            .find(glyph)
            .unwrap_or_else(|| panic!("{glyph} missing from {plain:?}"));
        visible_width(&plain[..byte])
    }

    #[test]
    fn every_tree_row_starts_its_status_in_the_same_column() {
        for width in [40u16, 59, 60, 80, 100] {
            let clock = ManualClock::new();
            let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
            let source = FakeRemoteSource(Mutex::new(remote_snapshot(
                RemoteState::Reconnecting,
                Duration::from_secs(4),
                None,
            )));
            ui.remote_synced(&source);
            ui.remote_expanded.insert("fp-laptop".into());
            let frame = ui.render_text(width, 24, "", &clock);
            let rows = tree_side(&frame);
            let cases = [
                ("studio", '●'),
                ("dev", '●'),
                ("laptop", '~'),
                ("build", '●'),
            ];
            for (needle, glyph) in cases {
                let line = rows.iter().find(|line| line.contains(needle)).unwrap();
                let plain = crate::terminal::text::strip_terminal_controls(line);
                assert!(plain.find(glyph).unwrap() < plain.find(needle).unwrap());
            }
        }
    }

    #[test]
    fn ambiguous_width_names_do_not_shift_the_status_column() {
        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(RemoteState::Stale, Duration::ZERO, None);
        snapshot.nodes[0].name = "lap●top".into();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_expanded.insert("fp-laptop".into());
        let frame = ui.render_text(80, 24, "", &clock);
        let rows = tree_side(&frame);
        let local = rows.iter().find(|line| line.contains("dev")).unwrap();
        let remote = rows.iter().find(|line| line.contains("lap●top")).unwrap();
        assert!(glyph_column(local, '●') < local.find("dev").unwrap());
        assert!(glyph_column(remote, '?') < remote.find("lap●top").unwrap());
    }

    #[test]
    fn selected_remote_node_and_session_keep_words_and_reason() {
        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(
            RemoteState::Unreachable,
            Duration::from_secs(23),
            Some(remote_screen("last good screen")),
        );
        snapshot.nodes[0].last_error = Some("supply --addr is missing".into());
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_expanded.insert("fp-laptop".into());

        ui.set_tree_selection(TreeSelection::RemoteNode("fp-laptop".into()));
        let node_frame = ui.render_text(100, 24, "", &clock);
        assert!(
            node_frame.contains("laptop · unreachable · no fresh data for 23s · no address known"),
            "node detail missing:\n{node_frame}"
        );

        ui.set_tree_selection(TreeSelection::RemoteSession {
            node: "fp-laptop".into(),
            name: "build".into(),
            wire_name: "build".into(),
            instance_id: "remote-instance".into(),
        });
        let session_frame = ui.render_text(100, 24, "", &clock);
        assert!(
            session_frame.contains(
                "laptop/build · live · unreachable · no fresh data for 23s · no address known"
            ),
            "session detail missing:\n{session_frame}"
        );
    }

    #[test]
    fn question_mark_opens_full_screen_help_and_closes() {
        use crossterm::event::KeyCode;
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.key(KeyCode::Char('?'));
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.starts_with("remuda · cluster help"), "{frame}");
        assert!(frame.contains("cluster.tree"));
        assert!(!frame.contains('│'), "help is full screen: {frame}");
        ui.key(KeyCode::End);
        let bottom = ui.render_text(80, 24, "", &clock);
        assert!(
            bottom.contains("● live/reachable"),
            "legend is reachable by scrolling: {bottom}"
        );
        ui.key(KeyCode::Char('?'));
        assert!(ui
            .render_text(80, 24, "", &clock)
            .starts_with("remuda · cluster ("));
    }

    #[test]
    fn escape_closes_help_and_home_returns_to_the_top() {
        use crossterm::event::KeyCode;
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.key(KeyCode::Char('?'));
        let top = ui.render_text(80, 8, "", &clock);
        ui.key(KeyCode::Down);
        ui.key(KeyCode::Down);
        let scrolled = ui.render_text(80, 8, "", &clock);
        assert_ne!(top, scrolled, "down must move the help window");
        ui.key(KeyCode::Home);
        assert_eq!(top, ui.render_text(80, 8, "", &clock));
        ui.key(KeyCode::Esc);
        assert!(ui
            .render_text(80, 24, "", &clock)
            .starts_with("remuda · cluster ("));
    }

    #[test]
    fn help_lists_every_context_and_the_status_legend_at_narrow_width() {
        let keymap = crate::test_support::keymap("");
        for width in [40usize, 80, 100] {
            let lines = help_lines(&keymap, width);
            for context in [
                "cluster.tree",
                "cluster.search",
                "cluster.composer",
                "cluster.remote.keys",
                "cluster.help",
            ] {
                assert!(
                    lines.iter().any(|line| line.contains(context)),
                    "{context} missing at {width}: {lines:?}"
                );
            }
            assert!(lines.iter().any(|line| line.contains("● live/reachable")));
            for line in &lines {
                assert!(
                    visible_width(line) <= width,
                    "help line wider than {width}: {line:?}"
                );
            }
        }
    }

    #[test]
    fn help_window_clamps_to_the_last_page() {
        let lines: Vec<String> = (0..40).map(|index| format!("line-{index}")).collect();
        let (window, scroll) = help_window(&lines, 5, 10);
        assert_eq!((scroll, window[0].as_str()), (5, "line-5"));
        assert_eq!(window.len(), 10);
        let (window, scroll) = help_window(&lines, usize::MAX, 10);
        assert_eq!(scroll, 30);
        assert_eq!(window[9], "line-39");
        let (window, _) = help_window(&lines[..3], 20, 10);
        assert_eq!(window.len(), 10);
        assert!(window[3..].iter().all(String::is_empty));
    }

    #[test]
    fn legend_is_wrapped_and_names_every_glyph() {
        let words = [
            ('●', "live/reachable"),
            ('~', "connecting"),
            ('!', "error"),
            ('x', "unreachable"),
            ('-', "ended"),
            ('?', "stale"),
        ];
        let wide = legend_lines(120).join(" ");
        for (glyph, word) in words {
            assert!(
                wide.contains(&format!("{glyph} {word}")),
                "{glyph} {word} missing: {wide}"
            );
        }
        let narrow = legend_lines(40);
        let joined = narrow.join(" ");
        for (glyph, word) in words {
            assert!(
                joined.contains(glyph) && joined.contains(word),
                "{glyph}/{word} missing at 40: {joined}"
            );
        }
        for line in narrow {
            assert!(visible_width(&line) <= 40, "{line:?}");
        }
    }

    #[test]
    fn question_mark_stays_a_composer_character() {
        use crossterm::event::KeyCode;
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.key(KeyCode::Enter);
        assert!(ui.composer_focused);
        ui.key(KeyCode::Char('?'));
        assert!(!ui.help_open.get(), "composer must keep '?' as input");
        assert_eq!(ui.composer.text(), "?");
    }

    #[test]
    fn question_mark_is_forwarded_in_remote_keys_mode() {
        use crossterm::event::{KeyCode, KeyModifiers};
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        assert!(ui.remote_keys_mode.is_some());
        key_event(&mut ui, KeyCode::Char('?'), KeyModifiers::NONE, clock.now());
        assert!(!ui.help_open.get(), "keys mode must not open help");
        assert!(ui.remote_keys_mode.is_some(), "keys mode must stay open");
        assert!(
            ui.remote_key_buffers
                .iter()
                .any(|buffer| buffer.bytes == b"?"),
            "'?' must reach the remote input path"
        );
    }

    #[test]
    fn question_mark_in_search_opens_help_and_closing_keeps_the_query() {
        use crossterm::event::KeyCode;
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.key(KeyCode::Char('/'));
        ui.key(KeyCode::Char('?'));
        assert!(ui.help_open.get());
        assert_eq!(ui.query.as_deref(), Some(""));
        ui.key(KeyCode::Esc);
        assert!(!ui.help_open.get());
        assert_eq!(ui.query.as_deref(), Some(""));
    }

    #[test]
    fn a_shorter_footer_gives_the_pane_more_rows() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            None,
        ))));
        assert_eq!(ui.footer_row_count(100), 1);
        let plain = ui.pane_size(100, 40, clock.now());
        ui.set_tree_selection(TreeSelection::RemoteNode("fp-laptop".into()));
        assert_eq!(ui.footer_row_count(100), 1, "detail shares the status row");
        let detailed = ui.pane_size(100, 40, clock.now());
        assert_eq!(
            detailed.rows(),
            plain.rows(),
            "the footer and pane must share the height"
        );
    }

    #[test]
    fn remote_tree_labels_are_ellipsized_at_40_columns() {
        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
        snapshot.nodes[0].name = "laptop-with-a-very-long-node-name-that-needs-clipping".into();
        snapshot.nodes[0].sessions[0].name =
            "build-with-a-very-long-session-name-that-needs-clipping".into();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_expanded.insert("fp-laptop".into());

        let frame = ui.render_text(40, 24, "", &clock);
        let node = frame
            .lines()
            .find(|line| line.contains("laptop"))
            .expect("remote node is rendered");
        assert!(
            node.contains('…'),
            "node label was clipped, not elided: {node:?}"
        );
        assert!(node.chars().count() <= 40, "node row too wide: {node:?}");
        assert!(
            frame
                .lines()
                .any(|line| line.contains("…") && line.contains("build")),
            "session label was not elided: {frame}"
        );
    }

    #[test]
    fn remote_tree_is_capped_to_the_40_by_24_viewport() {
        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
        for index in 1..40 {
            let mut node = snapshot.nodes[0].clone();
            node.registry_key = format!("fp-node-{index}");
            node.name = format!("node-{index}");
            node.sessions.clear();
            snapshot.nodes.push(node);
        }
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));

        let frame = ui.render_text(40, 24, "", &clock);
        assert!(frame.lines().count() <= 24, "tree overflowed viewport");
        assert!(frame.lines().any(|line| line.contains("? help")));
        assert!(!frame.contains("q detach"), "keys belong in help now");
    }

    #[test]
    fn keys_mode_capture_disables_on_ctrl_backslash_and_session_loss() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        let mut output = Vec::new();
        {
            let mut capture = BracketedPasteCapture::new(&mut output);
            capture.set(ui.remote_keys_mode.is_some()).unwrap();
            key_event(
                &mut ui,
                KeyCode::Char('\\'),
                KeyModifiers::CONTROL,
                clock.now(),
            );
            capture.set(ui.remote_keys_mode.is_some()).unwrap();
        }
        assert_eq!(output, b"\x1b[?2004h\x1b[?2004l");

        for ended in [false, true] {
            let clock = ManualClock::new();
            let source = FakeRemoteSource(Mutex::new(remote_snapshot(
                RemoteState::Reachable,
                Duration::ZERO,
                Some(remote_screen("remote")),
            )));
            let mut ui = make_ui("studio", sessions(), clock.now());
            ui.remote_synced(&source);
            ui.remote_input_enabled = true;
            ui.select_target(Some("fp-laptop/build")).unwrap();
            key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());

            let mut output = Vec::new();
            {
                let mut capture = BracketedPasteCapture::new(&mut output);
                capture.set(ui.remote_keys_mode.is_some()).unwrap();
                let mut snapshot = remote_snapshot(
                    RemoteState::Reachable,
                    Duration::ZERO,
                    Some(remote_screen("remote")),
                );
                if ended {
                    snapshot.nodes[0].sessions[0].alive = false;
                } else {
                    snapshot.nodes.clear();
                }
                source.replace(snapshot);
                ui.remote_synced(&source);
                assert!(ui.remote_keys_mode.is_none());
                capture.set(ui.remote_keys_mode.is_some()).unwrap();
            }
            assert_eq!(output, b"\x1b[?2004h\x1b[?2004l");
        }
    }

    #[test]
    fn remote_keys_mode_uses_one_status_row_and_all_other_rows_for_the_pane() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        for (cols, rows) in [(80, 24), (40, 12)] {
            let mut ui = selected_remote_ui(&clock, remote_screen_rows(40));
            key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
            let frame = ui.render_text(cols, rows, "", &clock);
            let lines = frame.lines().collect::<Vec<_>>();

            assert_eq!(lines.len(), usize::from(rows), "{cols}x{rows}: {frame}");
            assert!(lines[0].contains("KEYS laptop/build · Ctrl-\\ back"));
            assert_eq!(lines[1..].len(), usize::from(rows - 1));
            assert!(lines[1].starts_with("body-row-"));
        }
    }

    #[test]
    fn keys_typed_while_a_remote_send_is_in_flight_coalesce_into_one_next_input() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        key_event(&mut ui, KeyCode::Char('a'), KeyModifiers::NONE, clock.now());
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        key_event(&mut ui, KeyCode::Char('b'), KeyModifiers::NONE, clock.now());
        key_event(&mut ui, KeyCode::Char('c'), KeyModifiers::NONE, clock.now());

        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let sent = transport.requests.lock().unwrap();
        assert_eq!(sent.len(), 2, "the in-flight key plus one coalesced burst");
        assert!(matches!(
            &sent[1].1,
            Request::Input { bytes, .. } if bytes == b"bc"
        ));
    }

    #[test]
    fn remote_paste_without_bracketed_mode_is_forwarded_without_markers() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui =
            selected_remote_ui_with_bracketed_paste(&clock, remote_screen("remote"), false);
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(Event::Paste("approval text".into()), clock.now());
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "paste should produce one Input");
        assert!(matches!(
            &requests[0].1,
            Request::Input { bytes, .. } if bytes == b"approval text"
        ));
    }

    #[test]
    fn bracketed_paste_in_remote_keys_mode_gets_exactly_one_marker_pair() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui_with_bracketed_paste(&clock, remote_screen("remote"), true);
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(Event::Paste("approval text".into()), clock.now());
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "paste should produce an Input");
        assert!(matches!(
            &requests[0].1,
            Request::Input { bytes, .. }
                if bytes == b"\x1b[200~approval text\x1b[201~"
        ));
    }

    #[test]
    fn remote_paste_drops_control_bytes_before_wrapping() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(
            Event::Paste("a\x01b\u{009b}c\u{007f}d\t\n\re".into()),
            clock.now(),
        );
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "paste should produce one Input");
        assert!(matches!(
            &requests[0].1,
            Request::Input { bytes, .. }
                if bytes == b"\x1b[200~abcd\t\n\re\x1b[201~"
        ));
    }

    #[test]
    fn bracketed_paste_markers_inside_remote_paste_are_stripped() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(
            Event::Paste("left\x1b[2\x1b[201~01~middle\x1b[200~right".into()),
            clock.now(),
        );
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "paste should produce an Input");
        assert!(matches!(
            &requests[0].1,
            Request::Input { bytes, .. }
                if bytes == b"\x1b[200~leftmiddleright\x1b[201~"
        ));
    }

    #[test]
    fn remote_keys_do_not_queue_when_node_control_is_disabled() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.remote_control_disabled.insert("fp-laptop".into());

        ui.handle_event(Event::Paste("blocked".into()), clock.now());

        assert!(ui.remote_key_buffers.is_empty());
        assert_eq!(ui.input_queue.items().count(), 0);
        assert_eq!(
            ui.notice.as_ref().map(|(notice, _)| notice.as_str()),
            Some("remote control disabled on this node")
        );
    }

    #[test]
    fn remote_keys_drop_buffer_when_session_ends_before_flush() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('y'),
                KeyModifiers::NONE,
            )),
            clock.now(),
        );
        assert_eq!(ui.remote_key_buffers.len(), 1);

        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        snapshot.nodes[0].sessions[0].alive = false;
        source.replace(snapshot);
        ui.remote_synced(&source);
        ui.flush_remote_key_buffer(
            Instant::now() + super::REMOTE_KEYS_COALESCE_INTERVAL,
            clock.now(),
        );

        assert!(ui.remote_key_buffers.is_empty());
        assert_eq!(ui.input_queue.items().count(), 0);
        assert_eq!(
            ui.notice.as_ref().map(|(notice, _)| notice.as_str()),
            Some("laptop/build has ended")
        );
    }

    #[test]
    fn remote_keys_drop_buffer_when_node_goes_stale_before_flush() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('y'),
                KeyModifiers::NONE,
            )),
            clock.now(),
        );
        assert_eq!(ui.remote_key_buffers.len(), 1);
        // A second session on the same node also has buffered keys; an expiry
        // must drop every buffer for that node, not only the front one.
        ui.remote_key_buffers.push_back(super::RemoteKeyBuffer {
            target: RemoteSelection::Session {
                node: "fp-laptop".into(),
                name: "other".into(),
                wire_name: "other".into(),
                instance_id: "other-instance".into(),
            },
            bytes: b"z".to_vec(),
            first_input_at: Instant::now(),
        });

        // The node turns stale while the keys are still coalescing.
        let stale = remote_snapshot(
            RemoteState::Stale,
            Duration::from_secs(9),
            Some(remote_screen("remote")),
        );
        source.replace(stale);
        ui.remote_synced(&source);
        ui.flush_remote_key_buffer(
            Instant::now() + super::REMOTE_KEYS_COALESCE_INTERVAL,
            clock.now(),
        );

        assert!(ui.remote_key_buffers.is_empty());
        assert_eq!(ui.input_queue.items().count(), 0);
        assert!(
            ui.notice.as_ref().is_some_and(|(notice, _)| {
                notice.contains("remote input stopped") && notice.contains("stale")
            }),
            "the flush refusal says why: {:?}",
            ui.notice
        );
    }

    #[test]
    fn remote_keys_drop_buffer_when_session_is_replaced_before_flush() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('y'),
                KeyModifiers::NONE,
            )),
            clock.now(),
        );
        assert_eq!(ui.remote_key_buffers.len(), 1);

        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("replacement")),
        );
        snapshot.nodes[0].sessions[0].instance_id = "replacement-instance".into();
        source.replace(snapshot);
        ui.remote_synced(&source);
        ui.flush_remote_key_buffer(
            Instant::now() + super::REMOTE_KEYS_COALESCE_INTERVAL,
            clock.now(),
        );

        assert!(ui.remote_key_buffers.is_empty());
        assert_eq!(ui.input_queue.items().count(), 0);
        assert_eq!(
            ui.notice.as_ref().map(|(notice, _)| notice.as_str()),
            Some("remote session is no longer listed")
        );
    }

    #[test]
    fn large_remote_paste_is_queued_as_chunked_input_batches() {
        use crossterm::event::{Event, KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let limit = crate::connection::gateway::MAX_REMOTE_INPUT_BATCH_BYTES;
        let text = "x".repeat(limit + 1);
        let transport = FakeRemoteInput::new(Response::Uncertain);
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        ui.handle_event(Event::Paste(text), clock.now());
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let batches = ui.input_queue.items().collect::<Vec<_>>();
        assert_eq!(batches.len(), 2);
        assert_eq!(
            batches
                .iter()
                .map(|batch| batch.bytes.len())
                .collect::<Vec<_>>(),
            [limit, 13]
        );
        assert_eq!(batches[0].paste_id, batches[1].paste_id);
        assert!(batches[0].paste_id.is_some());
        assert_eq!(
            batches.iter().map(|batch| batch.state).collect::<Vec<_>>(),
            [QueueState::Uncertain, QueueState::Dropped]
        );
        assert!(matches!(
            &transport.requests.lock().unwrap()[0].1,
            Request::Input { bytes, .. } if bytes.len() == limit
        ));
    }

    fn sessions() -> Vec<SessionSummary> {
        vec![SessionSummary {
            id: "session-dev".into(),
            name: "dev".into(),
            alive: true,
            idle: Duration::ZERO,
            output_idle: Some(Duration::ZERO),
            size: Size::new(80, 24),
            attached: false,
            human_idle: None,
            mouse_tracking: false,
            unavailable: false,
            remote_input_disabled: false,
            team: None,
            program_status: None,
            program_title: None,
            program_status_age_ms: None,
            instance_id: None,
            output_version: None,
        }]
    }

    fn alive_row(name: &str) -> String {
        format!("\x1b[32m●\x1b[0m  {name}")
    }

    fn view_entry(name: &str, instance: &str, lines: &[&str]) -> ViewEntry {
        ViewEntry {
            name: name.into(),
            instance_id: instance.into(),
            lines: lines.iter().map(|line| (*line).to_string()).collect(),
        }
    }

    #[test]
    fn team_annotations_follow_the_exact_cross_node_leader() {
        use remuda_core::session::registry::{RemoteTeamLeader, SessionTeam, TeamLeader};

        const PRIMARY: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        const PEER: &str = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";
        const OTHER: &str = "SHA256:CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA";
        let clock = ManualClock::new();
        let claim = |node: &str, name: &str, instance: &str| SessionTeam {
            remote_leader: Some(RemoteTeamLeader {
                node_fingerprint: node.into(),
                leader: TeamLeader {
                    name: name.into(),
                    instance_id: instance.into(),
                },
            }),
            ..SessionTeam::default()
        };
        let mut member = session("member", true);
        member.instance_id = Some("member-instance".into());
        member.team = Some(claim(PEER, "build", "remote-instance"));
        let mut studio_lead = session("studio-lead", true);
        studio_lead.instance_id = Some("studio-instance".into());
        let mut ui = make_ui("studio", vec![member, studio_lead], clock.now());
        ui.set_local_identity(PRIMARY, &[(PRIMARY.into(), "studio".into())].into());

        let mut peer_member = session("build", true);
        peer_member.instance_id = Some("remote-instance".into());
        peer_member.team = Some(claim(PRIMARY, "studio-lead", "studio-instance"));
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
        let node = &mut snapshot.nodes[0];
        node.registry_key = PEER.into();
        node.record_fixture_sessions(std::slice::from_ref(&peer_member));
        let mut other = node.clone();
        other.registry_key = OTHER.into();
        other.name = "other-laptop".into();
        snapshot.nodes.push(other);
        ui.remote_expanded.insert(PEER.into());

        let source = FakeRemoteSource(Mutex::new(snapshot.clone()));
        ui.remote_synced(&source);
        let contains = |rows: Vec<super::TreeRow>, expected: &str| {
            rows.iter()
                .flat_map(|row| super::tree_row_lines(row, 80))
                .any(|line| line.trim_start() == expected)
        };
        assert!(contains(
            ui.local_tree_rows(80, clock.now()),
            "Led by laptop / build"
        ));
        assert!(contains(
            ui.remote_tree_rows(80, clock.now()),
            "Led by studio / studio-lead"
        ));
        assert!(!contains(
            ui.local_tree_rows(80, clock.now()),
            "Led by other-laptop / build"
        ));

        // Both the target of the primary member's claim and the source of
        // the peer member's claim must appear exactly once in the peer List.
        let duplicate = session("build", true);
        snapshot.nodes[0].record_fixture_sessions(&[peer_member, duplicate]);
        source.replace(snapshot);
        ui.remote_synced(&source);
        assert!(!contains(
            ui.local_tree_rows(80, clock.now()),
            "Led by laptop / build"
        ));
        assert!(!contains(
            ui.remote_tree_rows(80, clock.now()),
            "Led by studio / studio-lead"
        ));
    }

    #[test]
    fn local_tree_rows_use_shared_renderer_detail_and_depth() {
        let clock = ManualClock::new();
        let sessions = vec![session("parent", true), session("child", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let detail = "\x1b[2midle · codex · gpt-6.1\x1b[0m";
        let view = SessionView::new(
            sessions,
            1,
            vec![
                view_entry(
                    "parent",
                    "instance-parent",
                    &[&format!("\x1b[32m●\x1b[0m  parent  {detail}")],
                ),
                view_entry(
                    "child",
                    "instance-child",
                    &[&format!("  \x1b[32m●\x1b[0m  child  {detail}")],
                ),
            ],
        );
        ui.local_view_synced(view, clock.now());
        let frame = ui.render_text(100, 24, "pane", &clock);
        let side = tree_side(&frame);
        let parent = side.iter().find(|line| line.contains("parent")).unwrap();
        assert!(parent.contains("idle · codex · gpt-6.1"), "{parent:?}");
        let child = side.iter().find(|line| line.contains("child")).unwrap();
        assert!(child.starts_with("       ●  child"), "{child:?}");
        assert!(child.contains("idle · codex · gpt-6.1"), "{child:?}");
    }

    #[test]
    fn local_tree_rows_fall_back_for_missing_mismatched_invalid_or_stale_views() {
        let clock = ManualClock::new();
        let sessions = vec![session("dev", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(!frame.contains("codex"), "{frame}");

        let detail = "\x1b[2mcodex · gpt-6.1\x1b[0m";
        let mismatched = SessionView::new(
            sessions.clone(),
            1,
            vec![view_entry(
                "dev",
                "another-instance",
                &[&format!("\x1b[32m●\x1b[0m  dev  {detail}")],
            )],
        );
        ui.local_view_synced(mismatched, clock.now());
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(!frame.contains("codex"), "{frame}");

        let invalid = SessionView::new(
            sessions.clone(),
            1,
            vec![view_entry("dev", "instance-dev", &["\x1b[31mdev"])],
        );
        ui.local_view_synced(invalid, clock.now());
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(!frame.contains("codex"), "{frame}");

        let stale = SessionView::new(
            sessions,
            1,
            vec![view_entry(
                "dev",
                "instance-dev",
                &[&format!("\x1b[32m●\x1b[0m  dev  {detail}")],
            )],
        );
        ui.local_view_synced(stale, clock.now());
        clock.advance(LOCAL_VIEW_TTL + Duration::from_secs(1));
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(!frame.contains("codex"), "{frame}");
    }

    fn remote_summary(name: &str, instance: &str) -> SessionSummary {
        let mut summary = session(name, true);
        summary.instance_id = Some(instance.into());
        summary
    }

    fn remote_detail_view(entries: &[(&str, &str)]) -> SessionView {
        remote_detail_view_with(entries, "idle · codex · gpt-6.1")
    }

    fn remote_detail_view_with(entries: &[(&str, &str)], detail: &str) -> SessionView {
        SessionView::new(
            entries
                .iter()
                .map(|(name, instance)| remote_summary(name, instance))
                .collect(),
            1,
            entries
                .iter()
                .map(|(name, instance)| {
                    view_entry(
                        name,
                        instance,
                        &[&format!("\x1b[32m●\x1b[0m  {name}  \x1b[2m{detail}\x1b[0m")],
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn remote_tree_paints_the_peers_validated_rows_with_exact_identity() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        ui.remote_snapshot.nodes[0].sessions[0].name = "Build Label".into();
        ui.remote_snapshot.nodes[0].sessions[0].wire_name = "wire-build".into();
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "Build Label".into(),
            wire_name: "wire-build".into(),
            instance_id: "remote-instance".into(),
        });
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("wire-build", "remote-instance")]),
            clock.now(),
        );
        let frame = ui.render_text(100, 24, "pane", &clock);
        let side = tree_side(&frame);
        let row = side
            .iter()
            .find(|line| line.contains("wire-build"))
            .unwrap();
        assert!(row.contains("idle · codex · gpt-6.1"), "{row:?}");
        assert!(
            row.starts_with(">    "),
            "selected row keeps its cursor: {row:?}"
        );
        let styled = ui.tree_lines(100, clock.now());
        let styled = styled
            .iter()
            .find(|line| line.contains("wire-build"))
            .unwrap();
        assert!(
            styled.contains("\x1b[1;7;36mwire-build"),
            "the peer row keeps the local selection highlight: {styled:?}"
        );
    }

    #[test]
    fn remote_tree_falls_back_when_the_view_identity_malformed_or_stale() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        ui.remote_snapshot.nodes[0].sessions[0].wire_name = "wire-build".into();
        ui.remote_snapshot.nodes[0].sessions[0].name = "Build Label".into();
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "Build Label".into(),
            wire_name: "wire-build".into(),
            instance_id: "remote-instance".into(),
        });

        // Display label is not the wire identity: a view keyed by it is refused.
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("Build Label", "remote-instance")]),
            clock.now(),
        );
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(!frame.contains("idle · codex"), "{frame}");

        // Right identity, wrong instance: refused as a whole.
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("wire-build", "other-instance")]),
            clock.now(),
        );
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(!frame.contains("idle · codex"), "{frame}");

        // Accept the exact identity; a gap in refreshes keeps it, because the
        // retained rows are the same identities the view was validated against.
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("wire-build", "remote-instance")]),
            clock.now(),
        );
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(frame.contains("idle · codex"), "{frame}");
        clock.advance(Duration::from_secs(60));
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(
            frame.contains("idle · codex"),
            "a view is not dropped just because a refresh failed: {frame}"
        );

        // Expiry drops the node's rows and the view that described them.
        ui.remote_snapshot.nodes[0].sessions.clear();
        ui.remote_snapshot.nodes[0].expired = true;
        ui.retain_remote_views();
        let frame = ui.render_text(100, 24, "pane", &clock);
        assert!(!frame.contains("idle · codex"), "{frame}");
    }

    #[test]
    fn remote_view_must_match_the_full_identity_set() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        let mut second = ui.remote_snapshot.nodes[0].sessions[0].clone();
        second.name = "shell".into();
        second.wire_name = "shell".into();
        second.instance_id = "shell-instance".into();
        ui.remote_snapshot.nodes[0].sessions.push(second);

        // Partial set: one of the node's two identities is missing.
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("build", "remote-instance")]),
            clock.now(),
        );
        assert!(ui.remote_view("fp-laptop", clock.now()).is_none());

        // Exact set is accepted.
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("build", "remote-instance"), ("shell", "shell-instance")]),
            clock.now(),
        );
        assert!(ui.remote_view("fp-laptop", clock.now()).is_some());

        // The node's list changes: the old view is dropped instead of being
        // reused for a different identity set.
        ui.remote_snapshot.nodes[0].sessions.remove(1);
        ui.retain_remote_views();
        assert!(ui.remote_view("fp-laptop", clock.now()).is_none());

        // Duplicate identity inside the view is rejected as a whole.
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("build", "remote-instance"), ("build", "remote-instance")]),
            clock.now(),
        );
        assert!(ui.remote_view("fp-laptop", clock.now()).is_none());

        // Extra identity not present in the node's List is rejected too.
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("build", "remote-instance"), ("ghost", "ghost-instance")]),
            clock.now(),
        );
        assert!(ui.remote_view("fp-laptop", clock.now()).is_none());
    }

    #[test]
    fn remote_error_indicator_survives_a_fresh_decorated_view() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("build", "remote-instance")]),
            clock.now(),
        );
        assert!(ui
            .render_text(100, 24, "pane", &clock)
            .contains("idle · codex"));

        ui.remote_snapshot.nodes[0].sessions[0].last_error = Some("timed out".into());
        let frame = ui.render_text(100, 24, "pane", &clock);
        let row = tree_side(&frame)
            .into_iter()
            .find(|line| line.contains("build"))
            .unwrap();
        assert!(
            !row.contains("idle · codex"),
            "a peer error must win over the decorated row: {row:?}"
        );
        assert!(row.contains('!'), "the error glyph is kept: {row:?}");
    }

    #[test]
    fn down_moves_off_the_local_node_when_the_local_daemon_has_no_sessions() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", Vec::new(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            None,
        ))));
        assert_eq!(ui.current_tree_selection(), TreeSelection::LocalNode);
        ui.key(crossterm::event::KeyCode::Down);
        assert_eq!(
            ui.current_tree_selection(),
            TreeSelection::RemoteNode("fp-laptop".into())
        );
        ui.key(crossterm::event::KeyCode::Right);
        assert!(ui.remote_expanded.contains("fp-laptop"));
    }

    #[test]
    fn same_session_name_on_two_nodes_binds_selection_and_close_to_one_node() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        let mut other = ui.remote_snapshot.nodes[0].clone();
        other.registry_key = "fp-other".into();
        other.name = "other".into();
        ui.remote_snapshot.nodes.push(other);
        ui.remote_expanded.insert("fp-other".into());
        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view_with(&[("build", "remote-instance")], "NODE-A-DETAIL"),
            clock.now(),
        );
        ui.remote_view_synced(
            "fp-other",
            remote_detail_view_with(&[("build", "remote-instance")], "NODE-B-DETAIL"),
            clock.now(),
        );
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "build".into(),
            wire_name: "build".into(),
            instance_id: "remote-instance".into(),
        });
        assert!(ui.remote_selected_is("fp-laptop", "build", "remote-instance"));
        assert!(!ui.remote_selected_is("fp-other", "build", "remote-instance"));

        let frame = ui.render_text(100, 24, "pane", &clock);
        let side = tree_side(&frame);
        let owned = side
            .iter()
            .find(|line| line.contains("NODE-A-DETAIL"))
            .unwrap();
        let other = side
            .iter()
            .find(|line| line.contains("NODE-B-DETAIL"))
            .unwrap();
        assert!(owned.starts_with(">    "), "{owned:?}");
        assert!(!other.starts_with('>'), "{other:?}");

        ui.key(crossterm::event::KeyCode::Char('x'));
        ui.key(crossterm::event::KeyCode::Char('y'));
        let transport = FakeRemoteInput::new(Response::RemoteControlDisabled);
        ui.send_close_pending(
            std::path::Path::new("unused"),
            Some(&transport),
            clock.now(),
        );
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "fp-laptop");
    }

    #[test]
    fn remote_view_rejects_malformed_and_oversized_rows() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));

        let unclosed_style = SessionView::new(
            vec![remote_summary("build", "remote-instance")],
            1,
            vec![view_entry("build", "remote-instance", &["\x1b[31mbuild"])],
        );
        ui.remote_view_synced("fp-laptop", unclosed_style, clock.now());
        assert!(ui.remote_view("fp-laptop", clock.now()).is_none());

        let long = format!("build {}", "x".repeat(1_100));
        let oversized = SessionView::new(
            vec![remote_summary("build", "remote-instance")],
            1,
            vec![view_entry("build", "remote-instance", &[&long])],
        );
        ui.remote_view_synced("fp-laptop", oversized, clock.now());
        assert!(ui.remote_view("fp-laptop", clock.now()).is_none());
        assert!(!ui.render_text(100, 24, "pane", &clock).contains("xxxx"));
    }

    #[test]
    fn remote_tree_order_follows_the_view_and_pending_rows_stay_plain() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        let mut second = ui.remote_snapshot.nodes[0].sessions[0].clone();
        second.name = "shell".into();
        second.wire_name = "shell".into();
        second.instance_id = "shell-instance".into();
        let node = &mut ui.remote_snapshot.nodes[0];
        node.sessions.push(second.clone());
        node.record_visible_fixture_sessions();

        ui.remote_view_synced(
            "fp-laptop",
            remote_detail_view(&[("shell", "shell-instance"), ("build", "remote-instance")]),
            clock.now(),
        );
        let rows = ui.visible_tree_rows(clock.now());
        assert_eq!(
            rows,
            vec![
                TreeSelection::LocalNode,
                TreeSelection::LocalSession(0),
                TreeSelection::RemoteNode("fp-laptop".into()),
                TreeSelection::RemoteSession {
                    node: "fp-laptop".into(),
                    name: "shell".into(),
                    wire_name: "shell".into(),
                    instance_id: "shell-instance".into(),
                },
                TreeSelection::RemoteSession {
                    node: "fp-laptop".into(),
                    name: "build".into(),
                    wire_name: "build".into(),
                    instance_id: "remote-instance".into(),
                },
            ]
        );

        // A queued batch for the first row suppresses its rendered view only.
        ui.remote_active = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "shell".into(),
            wire_name: "shell".into(),
            instance_id: "shell-instance".into(),
        });
        ui.remote_composer_target = Some((
            "fp-laptop".into(),
            "laptop".into(),
            "shell".into(),
            "shell".into(),
            "shell-instance".into(),
        ));
        ui.enqueue_remote_draft(b"pending".to_vec(), clock.now());
        let frame = ui.render_text(100, 24, "pane", &clock);
        let side = tree_side(&frame);
        let shell = side.iter().find(|line| line.contains("shell")).unwrap();
        assert!(!shell.contains("idle · codex"), "{shell:?}");
        let build = side.iter().find(|line| line.contains("build")).unwrap();
        assert!(build.contains("idle · codex"), "{build:?}");
    }

    #[test]
    fn remote_view_loader_backs_off_unsupported_and_failed_peers() {
        let unsupported = Arc::new(FakeViewTransport::new(Response::Error(
            "invalid remote request".into(),
        )));
        let mut loader = RemoteViewLoader::new(Some(unsupported.clone()));
        assert!(loader.request("fp-laptop", Duration::ZERO));
        let replies = wait_for_view_reply(&mut loader);
        assert_eq!(replies.len(), 1);
        assert!(replies[0].unsupported);
        loader.settle(&replies[0], false, Duration::ZERO);
        assert!(!loader.request("fp-laptop", Duration::from_secs(2)));
        assert!(loader.request("fp-laptop", REMOTE_VIEW_UNSUPPORTED_BACKOFF));

        let failing = Arc::new(FakeViewTransport::new(Response::Sessions(Vec::new())));
        let mut loader = RemoteViewLoader::new(Some(failing));
        assert!(loader.request("fp-laptop", Duration::ZERO));
        let replies = wait_for_view_reply(&mut loader);
        assert_eq!(replies.len(), 1);
        assert!(!replies[0].unsupported);
        loader.settle(&replies[0], false, Duration::ZERO);
        assert!(!loader.request("fp-laptop", Duration::from_millis(500)));
        assert!(loader.request("fp-laptop", Duration::ZERO + REMOTE_VIEW_RETRY_BASE));
    }

    #[test]
    fn invalid_remote_view_replies_are_throttled_instead_of_retried_every_tick() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        ui.remote_expanded.insert("fp-laptop".into());
        // Structurally valid but the identity is absent from the node's List.
        let bad = remote_detail_view(&[("ghost", "ghost-instance")]);
        let transport = Arc::new(FakeViewTransport::new(Response::RenderedSessionList(bad)));
        let mut loader = RemoteViewLoader::new(Some(transport.clone()));
        let mut now = Duration::ZERO;
        for _ in 0..20 {
            sync_remote_views(&mut ui, &mut loader, now);
            std::thread::sleep(Duration::from_millis(5));
            sync_remote_views(&mut ui, &mut loader, now);
            assert!(ui.remote_view("fp-laptop", now).is_none());
            now += Duration::from_millis(100);
        }
        let calls = transport.calls.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            calls <= 2,
            "invalid views were re-requested {calls} times across 2s of ticks"
        );
    }

    /// Poll the loader for the asynchronous reply a fake transport sends.
    fn wait_for_view_reply(loader: &mut RemoteViewLoader) -> Vec<super::RemoteViewReply> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let replies = loader.take_replies();
            if !replies.is_empty() || Instant::now() >= deadline {
                return replies;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    struct FakeViewTransport {
        response: Mutex<Response>,
        calls: std::sync::atomic::AtomicU64,
    }

    impl FakeViewTransport {
        fn new(response: Response) -> Self {
            Self {
                response: Mutex::new(response),
                calls: std::sync::atomic::AtomicU64::new(0),
            }
        }
    }

    impl RemoteInputTransport for FakeViewTransport {
        fn send_input(&self, _node: &str, _request: &Request) -> std::io::Result<Response> {
            Ok(Response::Error("unexpected input".into()))
        }

        fn send_view(&self, _node: &str, _width: u16) -> std::io::Result<Response> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.response.lock().unwrap().clone())
        }
    }

    #[test]
    fn ended_row_stays_plain_without_clearing_live_row_decorations() {
        let clock = ManualClock::new();
        let sessions = vec![session("alpha", true), session("bravo", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let detail = "\x1b[2mcodex · gpt-6.1\x1b[0m";
        ui.set_ended(EndedState::from_capture(
            session("bravo", true),
            "last frame".into(),
            clock.now(),
        ));
        let live = SessionView::new(
            vec![session("alpha", true)],
            1,
            vec![view_entry(
                "alpha",
                "instance-alpha",
                &[&format!("\x1b[32m●\x1b[0m  alpha  {detail}")],
            )],
        );
        ui.local_view_synced(live, clock.now());
        assert!(ui.local_view.is_some());
        assert_eq!(ui.sessions[ui.selected].name, "bravo");
        let frame = ui.render_text(100, 24, "pane", &clock);
        let side = tree_side(&frame);
        let alpha = side.iter().find(|line| line.contains("alpha")).unwrap();
        assert!(alpha.contains("codex · gpt-6.1"), "{alpha:?}");
        let bravo = side.iter().find(|line| line.contains("bravo")).unwrap();
        assert!(!bravo.contains("codex"), "{bravo:?}");
    }

    #[test]
    fn duplicate_or_invalid_view_cannot_change_local_order() {
        let clock = ManualClock::new();
        let sessions = vec![session("alpha", true), session("bravo", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let plain_order = vec![
            TreeSelection::LocalNode,
            TreeSelection::LocalSession(0),
            TreeSelection::LocalSession(1),
        ];
        assert_eq!(ui.visible_tree_rows(clock.now()), plain_order);

        let duplicate = SessionView::new(
            sessions.clone(),
            1,
            vec![
                view_entry("alpha", "instance-alpha", &[&alive_row("alpha")]),
                view_entry("alpha", "instance-alpha", &[&alive_row("alpha")]),
            ],
        );
        ui.local_view_synced(duplicate, clock.now());
        assert!(ui.local_view.is_none());
        assert_eq!(ui.visible_tree_rows(clock.now()), plain_order);

        let invalid = SessionView::new(
            sessions,
            1,
            vec![
                view_entry("alpha", "instance-alpha", &["\x1b[31malpha"]),
                view_entry("bravo", "instance-bravo", &[&alive_row("bravo")]),
            ],
        );
        ui.local_view_synced(invalid, clock.now());
        assert!(ui.local_view.is_none());
        assert_eq!(ui.visible_tree_rows(clock.now()), plain_order);
    }

    #[test]
    fn stale_view_cannot_change_local_order() {
        let clock = ManualClock::new();
        let sessions = vec![session("alpha", true), session("bravo", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let view = SessionView::new(
            sessions,
            1,
            vec![
                view_entry("bravo", "instance-bravo", &[&alive_row("bravo")]),
                view_entry("alpha", "instance-alpha", &[&alive_row("alpha")]),
            ],
        );
        ui.local_view_synced(view, clock.now());
        assert_eq!(
            ui.visible_tree_rows(clock.now()),
            vec![
                TreeSelection::LocalNode,
                TreeSelection::LocalSession(1),
                TreeSelection::LocalSession(0),
            ]
        );
        clock.advance(LOCAL_VIEW_TTL + Duration::from_secs(1));
        assert_eq!(
            ui.visible_tree_rows(clock.now()),
            vec![
                TreeSelection::LocalNode,
                TreeSelection::LocalSession(0),
                TreeSelection::LocalSession(1),
            ]
        );
    }

    #[test]
    fn old_view_reply_after_long_list_failure_does_not_refresh_ttl() {
        let clock = ManualClock::new();
        let sessions = vec![session("alpha", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let view = SessionView::new(
            sessions,
            1,
            vec![view_entry(
                "alpha",
                "instance-alpha",
                &[&alive_row("alpha")],
            )],
        );
        let requested_at = clock.now();
        let recovered_at = requested_at + LOCAL_VIEW_TTL + Duration::from_secs(1);
        ui.apply_local_view(Some(view.clone()), requested_at, recovered_at);
        assert!(ui.local_view.is_none());
        assert_eq!(
            ui.visible_tree_rows(recovered_at),
            vec![TreeSelection::LocalNode, TreeSelection::LocalSession(0)]
        );

        ui.apply_local_view(Some(view), recovered_at, recovered_at);
        assert!(ui.local_view.is_some());
    }

    #[test]
    fn local_view_refresh_is_rate_limited() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        assert!(ui.local_view_due(clock.now()));
        ui.local_view_requested_at = Some(clock.now());
        assert!(!ui.local_view_due(clock.now()));
        clock.advance(LOCAL_VIEW_REFRESH);
        assert!(ui.local_view_due(clock.now()));
    }

    #[test]
    fn local_view_request_does_not_block_the_ui_loop() {
        let mut loader = LocalViewLoader::new();
        let requested_at = Duration::from_secs(5);
        let started = Instant::now();
        assert!(loader.request_with(requested_at, || {
            std::thread::sleep(Duration::from_millis(300));
            None
        }));
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "request blocked for {:?}",
            started.elapsed()
        );
        assert!(loader.take_reply().is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some((at, result)) = loader.take_reply() {
                assert_eq!(at, requested_at);
                assert!(result.is_none());
                break;
            }
            assert!(Instant::now() < deadline, "slow reply never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(loader.idle());
    }

    #[test]
    fn sessions_sync_keeps_selected_and_active_identity_across_reorder() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("alpha", true), session("bravo", true)],
            clock.now(),
        );
        ui.selected = 1;
        ui.active = 0;
        ui.sessions_synced(
            vec![
                session("bravo", true),
                session("alpha", true),
                session("charlie", true),
            ],
            clock.now(),
        );
        assert_eq!(ui.sessions[ui.selected].name, "bravo");
        assert_eq!(
            ui.sessions[ui.selected].instance_id.as_deref(),
            Some("instance-bravo")
        );
        assert_eq!(ui.sessions[ui.active].name, "alpha");
    }

    #[test]
    fn local_view_order_drives_tree_and_keyboard_traversal_by_identity() {
        let clock = ManualClock::new();
        let sessions = vec![session("alpha", true), session("bravo", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let view = SessionView::new(
            sessions,
            1,
            vec![
                view_entry("bravo", "instance-bravo", &[&alive_row("bravo")]),
                view_entry("alpha", "instance-alpha", &[&alive_row("alpha")]),
            ],
        );
        ui.local_view_synced(view, clock.now());
        assert_eq!(ui.sessions[ui.selected].name, "alpha");
        assert_eq!(ui.sessions[ui.active].name, "alpha");
        assert_eq!(
            ui.visible_tree_rows(clock.now()),
            vec![
                TreeSelection::LocalNode,
                TreeSelection::LocalSession(1),
                TreeSelection::LocalSession(0),
            ]
        );
        assert_eq!(ui.current_tree_selection(), TreeSelection::LocalSession(0));
        ui.move_selection(false, clock.now());
        assert_eq!(ui.current_tree_selection(), TreeSelection::LocalSession(1));
        assert_eq!(ui.sessions[ui.selected].name, "bravo");
        assert_eq!(ui.sessions[ui.active].name, "alpha");
        ui.query = Some("alpha".into());
        assert_eq!(
            ui.visible_tree_rows(clock.now()),
            vec![TreeSelection::LocalNode, TreeSelection::LocalSession(0)]
        );
    }

    #[test]
    fn local_pending_indicator_survives_the_shared_view() {
        let clock = ManualClock::new();
        let sessions = vec![session("dev", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let detail = "\x1b[2mcodex · gpt-6.1\x1b[0m";
        let view = SessionView::new(
            sessions,
            1,
            vec![view_entry(
                "dev",
                "instance-dev",
                &[&format!("\x1b[32m●\x1b[0m  dev  {detail}")],
            )],
        );
        ui.local_view_synced(view, clock.now());
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "dev",
                "instance-dev",
                b"hello\r".to_vec(),
                Instant::now(),
            )
            .unwrap();
        let frame = ui.render_text(100, 24, "pane", &clock);
        let line = tree_side(&frame)
            .into_iter()
            .find(|line| line.contains("dev"))
            .unwrap();
        assert!(line.contains("● +1"), "{line:?}");
    }

    #[test]
    fn local_stacked_rows_render_detail_lines_without_extra_selectable_rows() {
        let clock = ManualClock::new();
        let sessions = vec![session("dev", true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let view = SessionView::new(
            sessions,
            3,
            vec![view_entry(
                "dev",
                "instance-dev",
                &[&alive_row("dev"), "\x1b[2mcodex · gpt-6.1\x1b[0m", ""],
            )],
        );
        ui.local_view_synced(view, clock.now());
        assert_eq!(
            ui.visible_tree_rows(clock.now()),
            vec![TreeSelection::LocalNode, TreeSelection::LocalSession(0)]
        );
        let frame = ui.render_text(100, 24, "pane", &clock);
        let side = tree_side(&frame);
        assert!(side.iter().any(|line| line.contains("codex · gpt-6.1")));
        assert_eq!(side.iter().filter(|line| line.starts_with('>')).count(), 1);
    }

    fn stacked_ui(clock: &ManualClock, count: usize) -> ClusterUi {
        let sessions = (0..count)
            .map(|index| session(&format!("s{index:02}"), true))
            .collect::<Vec<_>>();
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let entries = sessions
            .iter()
            .map(|session| ViewEntry {
                name: session.name.clone(),
                instance_id: session.instance_id.clone().unwrap(),
                lines: vec![
                    alive_row(&session.name),
                    "\x1b[2mcodex · gpt-6.1\x1b[0m".into(),
                    String::new(),
                ],
            })
            .collect();
        ui.local_view_synced(SessionView::new(sessions, 3, entries), clock.now());
        ui
    }

    #[test]
    fn stacked_rows_scroll_to_keep_the_selected_tail_row_visible() {
        let clock = ManualClock::new();
        let mut ui = stacked_ui(&clock, 12);
        ui.selected = 11;
        ui.active = 11;
        let tree = ui.tree_lines(ui.tree_width(100, clock.now()), clock.now());
        assert_eq!(tree.len(), 26);
        assert_eq!(tree.iter().position(|line| line.starts_with('>')), Some(24));
        let frame = ui.render_text(100, 24, "pane", &clock);
        let side = tree_side(&frame);
        assert!(side.iter().any(|line| line.contains("s11")), "{frame}");
        assert!(
            side.iter()
                .any(|line| line.starts_with('>') && line.contains("s11")),
            "{frame}"
        );
        assert!(side.iter().any(|line| line.contains("… earlier")));
    }

    #[test]
    fn stacked_rows_scroll_at_narrow_width_and_follow_keyboard_movement() {
        let clock = ManualClock::new();
        let mut ui = stacked_ui(&clock, 12);
        ui.selected = 11;
        ui.active = 11;
        let frame = ui.render_text(40, 24, "pane", &clock);
        assert!(
            tree_side(&frame)
                .iter()
                .any(|line| line.starts_with('>') && line.contains("s11")),
            "{frame}"
        );
        ui.move_selection(false, clock.now());
        assert_eq!(ui.sessions[ui.selected].name, "s10");
        let frame = ui.render_text(40, 24, "pane", &clock);
        assert!(
            tree_side(&frame)
                .iter()
                .any(|line| line.starts_with('>') && line.contains("s10")),
            "{frame}"
        );
    }

    #[test]
    fn stacked_rows_scroll_at_the_viewport_boundary() {
        let clock = ManualClock::new();
        for (count, indicator) in [(10, false), (11, true)] {
            let mut ui = stacked_ui(&clock, count);
            ui.selected = count - 1;
            ui.active = count - 1;
            let tree = ui.tree_lines(ui.tree_width(100, clock.now()), clock.now());
            assert_eq!(tree.len(), 2 + count * 2, "count={count}");
            let frame = ui.render_text(100, 24, "pane", &clock);
            let side = tree_side(&frame);
            let selected = format!("s{:02}", count - 1);
            assert!(
                side.iter()
                    .any(|line| line.starts_with('>') && line.contains(&selected)),
                "count={count}: {frame}"
            );
            assert_eq!(
                side.iter().any(|line| line.contains("… earlier")),
                indicator,
                "count={count}: {frame}"
            );
        }
    }

    #[test]
    fn selected_row_survives_a_four_row_viewport() {
        let clock = ManualClock::new();
        let mut ui = stacked_ui(&clock, 12);
        ui.selected = 11;
        ui.active = 11;
        for rows in [3, 4] {
            let frame = ui.render_text(100, rows, "pane", &clock);
            assert!(
                frame.lines().count() <= usize::from(rows),
                "{rows}: {frame}"
            );
            let side = tree_side(&frame);
            assert!(
                side.iter()
                    .any(|line| line.starts_with('>') && line.contains("s11")),
                "{rows}: {frame}"
            );
        }
    }

    #[test]
    fn remote_stacked_rows_scroll_with_keyboard_movement_at_narrow_width() {
        let clock = ManualClock::new();
        let names = (0..12)
            .map(|index| format!("r{index:02}"))
            .collect::<Vec<_>>();
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
        snapshot.nodes[0].sessions = names
            .iter()
            .map(|name| RemoteSessionSnapshot {
                name: name.clone(),
                wire_name: name.clone(),
                instance_id: format!("inst-{name}"),
                alive: true,
                output_version: Some(1),
                bracketed_paste: false,
                screen: None,
                last_error: None,
                program_status: None,
            })
            .collect();
        let mut ui = make_ui("studio", Vec::new(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_expanded.insert("fp-laptop".into());
        let summaries = names
            .iter()
            .map(|name| remote_summary(name, &format!("inst-{name}")))
            .collect::<Vec<_>>();
        let entries = names
            .iter()
            .map(|name| ViewEntry {
                name: name.clone(),
                instance_id: format!("inst-{name}"),
                lines: vec![
                    alive_row(name),
                    "\x1b[2mcodex · gpt-6.1\x1b[0m".into(),
                    String::new(),
                ],
            })
            .collect();
        ui.remote_view_synced(
            "fp-laptop",
            SessionView::new(summaries, 3, entries),
            clock.now(),
        );
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "r11".into(),
            wire_name: "r11".into(),
            instance_id: "inst-r11".into(),
        });

        let frame = ui.render_text(40, 24, "pane", &clock);
        let side = tree_side(&frame);
        assert!(
            side.iter()
                .any(|line| line.starts_with('>') && line.contains("r11")),
            "{frame}"
        );
        assert!(
            side.iter().any(|line| line.contains("… earlier")),
            "{frame}"
        );

        ui.move_selection(false, clock.now());
        let frame = ui.render_text(40, 24, "pane", &clock);
        assert!(
            tree_side(&frame)
                .iter()
                .any(|line| line.starts_with('>') && line.contains("r10")),
            "{frame}"
        );
    }

    #[test]
    fn resize_keeps_the_selected_stacked_row_visible() {
        let clock = ManualClock::new();
        let mut ui = stacked_ui(&clock, 12);
        ui.selected = 11;
        ui.active = 11;
        for (cols, rows) in [(120, 24), (40, 24), (100, 18), (100, 24)] {
            let frame = ui.render_text(cols, rows, "pane", &clock);
            assert!(frame.lines().count() <= usize::from(rows), "{cols}x{rows}");
            assert!(
                tree_side(&frame)
                    .iter()
                    .any(|line| line.starts_with('>') && line.contains("s11")),
                "{cols}x{rows}: {frame}"
            );
        }
    }

    #[test]
    fn narrow_tree_falls_back_instead_of_clipping_a_name() {
        let clock = ManualClock::new();
        let name = "a-very-long-session-name-that-does-not-fit";
        let sessions = vec![session(name, true)];
        let mut ui = make_ui("studio", sessions.clone(), clock.now());
        let detail = "\x1b[2mcodex · gpt-6.1\x1b[0m";
        let view = SessionView::new(
            sessions,
            1,
            vec![view_entry(
                name,
                &format!("instance-{name}"),
                &[&format!("\x1b[32m●\x1b[0m  {name}  {detail}")],
            )],
        );
        ui.local_view_synced(view, clock.now());
        let frame = ui.render_text(60, 24, "pane", &clock);
        assert!(!frame.contains("codex"), "{frame}");
    }

    fn session(name: &str, alive: bool) -> SessionSummary {
        SessionSummary {
            id: format!("session-{name}"),
            name: name.into(),
            alive,
            idle: Duration::ZERO,
            output_idle: Some(Duration::ZERO),
            size: Size::new(80, 24),
            attached: false,
            human_idle: None,
            mouse_tracking: false,
            unavailable: false,
            remote_input_disabled: false,
            team: None,
            program_status: None,
            program_title: None,
            program_status_age_ms: None,
            instance_id: Some(format!("instance-{name}")),
            output_version: None,
        }
    }

    #[test]
    fn local_node_can_be_selected_and_reopened_after_collapse() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            None,
        ))));
        ui.key(crossterm::event::KeyCode::Left);
        assert!(!ui.expanded);
        ui.key(crossterm::event::KeyCode::Down);
        ui.key(crossterm::event::KeyCode::Up);
        ui.key(crossterm::event::KeyCode::Char('x'));
        assert!(
            ui.confirmation.prompt(80, "").is_none(),
            "node must not close a session"
        );
        ui.key(crossterm::event::KeyCode::Right);
        assert!(
            ui.expanded,
            "the local node must remain selectable after collapse"
        );
    }

    #[test]
    fn nodes_are_peers_and_healthy_marker_precedes_the_name() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            None,
        ))));
        let frame = ui.render(40, 24, "", &clock);
        let local = frame.lines().find(|line| line.contains("studio")).unwrap();
        let remote = frame.lines().find(|line| line.contains("laptop")).unwrap();
        assert_eq!(glyph_column(local, '●'), glyph_column(remote, '●'));
        for (line, label) in [(local, "studio"), (remote, "laptop")] {
            assert!(line.contains("\x1b[1;32m●"));
            let plain = crate::terminal::text::strip_terminal_controls(line);
            assert!(plain.find('●').unwrap() < plain.find(label).unwrap());
        }
    }

    #[test]
    fn local_node_is_expanded_and_tree_header_names_selected_target() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.capture_completed(clock.now());
        let frame = ui.render_text(80, 24, "snapshot", &clock);
        assert!(frame.contains("▼ ● studio"));
        assert!(frame.contains("● studio"));
        let dev_row = tree_side(&frame)
            .into_iter()
            .find(|line| line.contains("dev"))
            .expect("local session row");
        assert!(
            dev_row.contains("● dev"),
            "session status glyph: {dev_row:?}"
        );
        assert!(frame.contains("studio / dev · live · snapshot 0s ago"));
    }

    #[test]
    fn arrows_move_the_tree_cursor_and_enter_selects_the_session() {
        let mut sessions = sessions();
        sessions.push(SessionSummary {
            id: "session-shell".into(),
            name: "shell".into(),
            alive: true,
            idle: Duration::ZERO,
            output_idle: Some(Duration::ZERO),
            size: Size::new(80, 24),
            attached: false,
            human_idle: None,
            mouse_tracking: false,
            unavailable: false,
            remote_input_disabled: false,
            team: None,
            program_status: None,
            program_title: None,
            program_status_age_ms: None,
            instance_id: None,
            output_version: None,
        });
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions, clock.now());
        ui.key(crossterm::event::KeyCode::Down);
        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("studio / dev · live"));
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("studio / shell · live"));
    }

    #[test]
    fn snapshot_and_sync_ages_follow_the_injected_clock() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.capture_completed(clock.now());
        ui.sync_completed(clock.now());
        clock.advance(Duration::from_secs(5));
        let frame = ui.render_text(80, 24, "snapshot", &clock);
        assert!(frame.contains("● studio"));
        assert!(frame.contains("studio / dev · live · snapshot 5s ago"));
    }

    #[test]
    fn search_render_shows_matching_node_and_sessions() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("dev", true), session("shell", true)],
            clock.now(),
        );
        ui.key(crossterm::event::KeyCode::Char('/'));
        ui.key(crossterm::event::KeyCode::Char('s'));
        ui.key(crossterm::event::KeyCode::Char('h'));
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("shell"));
        assert!(!frame.contains("    ● dev"));
        assert!(frame.contains("search: sh"));

        let mut node_search = make_ui(
            "studio",
            vec![session("dev", true), session("shell", true)],
            clock.now(),
        );
        node_search.key(crossterm::event::KeyCode::Char('/'));
        node_search.key(crossterm::event::KeyCode::Char('S'));
        let node_frame = node_search.render_text(80, 24, "", &clock);
        assert!(node_frame.contains("    ● dev"));
        assert!(node_frame.contains("    ● shell"));
    }

    #[test]
    fn search_escape_clears_and_enter_selects_match() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("dev", true), session("shell", true)],
            clock.now(),
        );
        ui.key(crossterm::event::KeyCode::Char('/'));
        ui.key(crossterm::event::KeyCode::Char('s'));
        ui.key(crossterm::event::KeyCode::Char('h'));
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("studio / shell · live"));
        ui.key_event(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('\\'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
            clock.now(),
        );
        ui.key(crossterm::event::KeyCode::Char('/'));
        ui.key(crossterm::event::KeyCode::Char('d'));
        ui.key(crossterm::event::KeyCode::Backspace);
        let edited = ui.render_text(80, 24, "", &clock);
        assert!(edited.contains("    ● dev"));
        assert!(edited.contains("    ● shell"));
        assert!(edited.contains("search: "));
        ui.key(crossterm::event::KeyCode::Char('z'));
        ui.key(crossterm::event::KeyCode::Esc);
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("    ● dev"));
        assert!(frame.contains("    ● shell"));
        assert!(!frame.contains("search:"));
    }

    #[test]
    fn attention_filter_shows_only_attention_sessions() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("dev", true), session("ended", false)],
            clock.now(),
        );
        ui.key(crossterm::event::KeyCode::Char('!'));
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("ended"));
        assert!(!frame.contains("    ● dev"));
        assert!(frame.contains("attention") && frame.contains("? help"));
    }

    #[test]
    fn input_status_prefix_keeps_text_in_the_same_column() {
        let now = Instant::now();
        let mut queue = super::queue::InputQueue::default();
        assert!(queue.enqueue(
            "dev".into(),
            "instance".into(),
            "client".into(),
            1,
            b"draft\r".to_vec(),
            now
        ));
        let waiting = super::queue_line(queue.items().next().unwrap());
        queue.begin_due(now);
        let sending = super::queue_line(queue.items().next().unwrap());
        queue.finish(1, super::queue::SendOutcome::Uncertain, now);
        let uncertain = super::queue_line(queue.items().next().unwrap());
        assert_eq!(waiting.find("draft"), sending.find("draft"));
        assert_eq!(sending.find("draft"), uncertain.find("draft"));
        assert!(uncertain.contains("delivery uncertain"));
        let mut timeout = queue.items().next().unwrap().clone();
        timeout.status = "delivery uncertain after retries: cluster request timed out".into();
        let timeout = super::queue_line(&timeout);
        assert_eq!(sending.find("draft"), timeout.find("draft"));
        assert!(timeout.starts_with("uncertain · draft"));
        assert!(visible_width(&timeout) > 20);
        assert!(super::truncate(&timeout, 20).contains("draft"));
        assert!(timeout.contains("cluster request timed out"));
    }

    #[test]
    fn uncertain_input_is_visible_but_does_not_count_as_pending_attention() {
        let clock = ManualClock::new();
        let now = Instant::now();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.input_sender
            .enqueue(
                &mut ui.input_queue,
                "dev",
                "instance-dev",
                b"line\r".to_vec(),
                now,
            )
            .unwrap();
        ui.input_sender.attempt_due(&mut ui.input_queue, now, |_| {
            Ok(remuda_core::protocol::Response::Uncertain)
        });
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("uncertain ·"));
        assert!(!frame.contains("pending input 1"));
        ui.key(crossterm::event::KeyCode::Char('!'));
        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("no sessions need attention"));
    }

    #[test]
    fn sent_input_clears_the_sending_notice() {
        let mut ui = make_ui("studio", vec![session("dev", true)], Duration::ZERO);
        ui.notice = Some(("sending input to dev".into(), Duration::ZERO));
        ui.handle_send_event(
            Some(QueueEvent::Sent {
                seq: 1,
                duplicate: false,
            }),
            Duration::ZERO,
        );
        assert_eq!(
            ui.notice.as_ref().map(|(notice, _)| notice.as_str()),
            Some("Input sent")
        );
        assert!(ui
            .active_notice_lines(Duration::from_secs(4), 80)
            .iter()
            .any(|line| line == "Input sent"));
        assert!(ui
            .active_notice_lines(Duration::from_secs(5), 80)
            .is_empty());
    }

    #[test]
    fn sending_notice_shows_elapsed_time_while_pending() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.notice = Some(("sending input to dev".into(), clock.now()));

        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("sending input to dev · 0s"));
        clock.advance(Duration::from_secs(2));
        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("sending input to dev · 2s"));
    }

    #[test]
    fn uncertain_input_clears_the_sending_notice() {
        let mut ui = make_ui("studio", vec![session("dev", true)], Duration::ZERO);
        ui.notice = Some(("sending input to dev".into(), Duration::ZERO));
        ui.handle_send_event(
            Some(QueueEvent::Uncertain {
                seq: 1,
                reason: "delivery uncertain".into(),
            }),
            Duration::ZERO,
        );
        assert!(ui.notice.is_none());
    }

    #[test]
    fn remote_composer_distinguishes_refusal_from_unconfirmed_delivery() {
        use crossterm::event::KeyCode;
        const UNSURE: &str = "Input outcome unconfirmed · check the terminal before retrying";
        let refusals = |response, retries| {
            std::iter::repeat_n(Some(response), usize::from(retries) + 1).collect::<Vec<_>>()
        };
        let busy = || refusals(Response::Busy, super::queue::MAX_LINE_BUSY_RETRIES);
        for (replies, notice) in [
            (busy(), "Line was not sent · session input busy"),
            (
                refusals(Response::RateLimited, super::queue::MAX_RATE_LIMIT_RETRIES),
                "Line was not sent · input rate limited",
            ),
            (vec![Some(Response::Uncertain)], UNSURE),
            (std::iter::once(None).chain(busy()).collect(), UNSURE),
        ] {
            let clock = ManualClock::new();
            let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
            ui.enter_selected(clock.now());
            for ch in "keep draft".chars() {
                ui.key(KeyCode::Char(ch));
            }
            ui.key(KeyCode::Enter);
            assert_eq!(ui.input_queue.items().count(), 1);
            let started = Instant::now();
            let mut requests = Vec::new();
            for (attempt, reply) in replies.into_iter().enumerate() {
                let at = started + Duration::from_secs(5 * attempt as u64);
                ui.start_pending_at(clock.now(), at);
                assert!(ui.input_queue.sending_batch().is_some());
                let event = ui.input_sender.send_remote_started(
                    &mut ui.input_queue,
                    at,
                    |node, request| {
                        assert_eq!(node, "fp-laptop");
                        requests.push(request.clone());
                        reply
                            .clone()
                            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::TimedOut))
                    },
                );
                ui.handle_send_event(event, clock.now());
            }
            assert!(matches!(
                &requests[0],
                Request::InputLine { name, instance_id, bytes, .. }
                    if name == "build" && instance_id == "remote-instance" && bytes == b"keep draft\r"
            ));
            assert!(requests.iter().all(|request| request == &requests[0]));
            assert_eq!(ui.composer.text(), "keep draft");
            assert!(ui.render_text(160, 24, "", &clock).contains(notice));
            assert_eq!(
                ui.remote_target_may_be_partial("fp-laptop", "build", "remote-instance"),
                notice == UNSURE
            );
            let item = ui.input_queue.items().next().unwrap();
            assert_eq!(item.state == QueueState::Uncertain, notice == UNSURE);
            assert!(ui
                .input_queue
                .begin_due(started + Duration::from_secs(60))
                .is_none());
        }
    }

    fn ui_with_uncertain_remote_target() -> (ManualClock, ClusterUi, FakeRemoteInput) {
        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        let mut other = snapshot.nodes[0].clone();
        other.registry_key = "fp-tablet".into();
        other.name = "tablet".into();
        other.sessions[0].instance_id = "tablet-instance".into();
        snapshot.nodes.push(other);

        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.enter_selected(clock.now());
        ui.enqueue_remote_draft(b"partial\r".to_vec(), clock.now());
        ui.start_pending(clock.now());
        let transport = FakeRemoteInput::new(Response::Uncertain);
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        (clock, ui, transport)
    }

    fn arm_partial_input_confirmation(ui: &mut ClusterUi) {
        for ch in "draft".chars() {
            ui.key(crossterm::event::KeyCode::Char(ch));
        }
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui.notice.as_ref().is_some_and(|(notice, _)| {
            notice.contains("appended to the leftover fragment and run with it")
                && notice.contains("confirm sending again to send anyway")
        }));
    }

    #[test]
    fn uncertain_status_expires_without_clearing_delivery_safety() {
        let (clock, mut ui, _) = ui_with_uncertain_remote_target();
        assert!(ui.render_text(100, 24, "", &clock).contains("uncertain ·"));
        clock.advance(Duration::from_secs(5));
        assert!(!ui.render_text(100, 24, "", &clock).contains("uncertain ·"));
        assert!(ui
            .input_queue
            .items()
            .any(|item| item.state == QueueState::Uncertain));
        arm_partial_input_confirmation(&mut ui);
    }

    #[test]
    fn uncertain_timer_starts_only_when_help_is_closed() {
        let (clock, ui, _) = ui_with_uncertain_remote_target();
        ui.help_open.set(true);
        clock.advance(Duration::from_secs(10));
        assert!(!ui.render_text(100, 24, "", &clock).contains("uncertain ·"));
        ui.help_open.set(false);
        assert!(ui.render_text(100, 24, "", &clock).contains("uncertain ·"));
        clock.advance(Duration::from_secs(5));
        assert!(!ui.render_text(100, 24, "", &clock).contains("uncertain ·"));
    }

    #[test]
    fn uncertain_rows_wait_for_their_turn_before_expiring() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        for i in 0..4 {
            let now = Instant::now();
            assert!(ui.input_queue.enqueue_target(
                InputTarget {
                    remote_node: Some("fp-laptop".into()),
                    name: "build".into(),
                    instance_id: "remote-instance".into(),
                },
                None,
                "client".into(),
                i,
                format!("item{i}\r").into_bytes(),
                now
            ));
            if i == 0 {
                ui.input_queue.begin_due(now);
                ui.input_queue
                    .finish(i, super::queue::SendOutcome::Uncertain, now);
            }
        }
        let first = ui.render_text(100, 24, "", &clock);
        assert!(!first.contains("item0"));
        assert!(first.contains("item1"));
        clock.advance(Duration::from_secs(10));
        assert!(!ui.render_text(100, 24, "", &clock).contains("item0"));
        let now = Instant::now();
        ui.input_queue.begin_due(now);
        ui.input_queue
            .finish(1, super::queue::SendOutcome::Ack { duplicate: false }, now);
        let second = ui.render_text(100, 24, "", &clock);
        assert!(second.contains("item0"));
        assert!(!second.contains("item1"));
        clock.advance(Duration::from_secs(5));
        assert!(!ui.render_text(100, 24, "", &clock).contains("item0"));
    }

    #[test]
    fn uncertain_remote_target_warns_on_its_next_send_once() {
        let (clock, mut ui, transport) = ui_with_uncertain_remote_target();
        let failure_notice = ui.notice.as_ref().map(|(notice, _)| notice.as_str());
        assert!(failure_notice.is_some());
        assert_eq!(
            ui.render_text(100, 24, "", &clock)
                .matches(failure_notice.unwrap())
                .count(),
            1
        );

        ui.select_target(Some("fp-tablet/build")).unwrap();
        ui.enter_selected(clock.now());
        ui.enqueue_remote_draft(b"tablet line\r".to_vec(), clock.now());
        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert!(!ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("partial input may remain")));

        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.enter_selected(clock.now());
        for ch in "next line".chars() {
            ui.key(crossterm::event::KeyCode::Char(ch));
        }
        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        let request_count = transport.requests.lock().unwrap().len();
        ui.key(crossterm::event::KeyCode::Enter);
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert_eq!(transport.requests.lock().unwrap().len(), request_count);
        assert!(ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("confirm sending again to send anyway")));

        ui.key(crossterm::event::KeyCode::Enter);
        *transport.response.lock().unwrap() = Some(Response::Uncertain);
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert_eq!(transport.requests.lock().unwrap().len(), request_count + 1);

        for ch in "retry line".chars() {
            ui.key(crossterm::event::KeyCode::Char(ch));
        }
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("confirm sending again to send anyway")));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert_eq!(transport.requests.lock().unwrap().len(), request_count + 1);

        ui.key(crossterm::event::KeyCode::Enter);
        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert_eq!(transport.requests.lock().unwrap().len(), request_count + 2);
        assert!(!ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("partial input may remain")));

        for ch in "after success".chars() {
            ui.key(crossterm::event::KeyCode::Char(ch));
        }
        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        ui.key(crossterm::event::KeyCode::Enter);
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert_eq!(transport.requests.lock().unwrap().len(), request_count + 3);
    }

    #[test]
    fn changing_remote_target_cancels_partial_input_confirmation() {
        let (clock, mut ui, transport) = ui_with_uncertain_remote_target();
        let request_count = transport.requests.lock().unwrap().len();

        for ch in "draft".chars() {
            ui.key(crossterm::event::KeyCode::Char(ch));
        }
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("confirm sending again to send anyway")));

        ui.select_target(Some("fp-tablet/build")).unwrap();
        ui.enter_selected(clock.now());
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.enter_selected(clock.now());
        for ch in "fresh draft".chars() {
            ui.key(crossterm::event::KeyCode::Char(ch));
        }
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("confirm sending again to send anyway")));
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert_eq!(transport.requests.lock().unwrap().len(), request_count);
    }

    #[test]
    fn editing_draft_disarms_partial_input_confirmation() {
        let (clock, mut ui, transport) = ui_with_uncertain_remote_target();
        let request_count = transport.requests.lock().unwrap().len();
        arm_partial_input_confirmation(&mut ui);

        ui.key(crossterm::event::KeyCode::Backspace);
        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        ui.key(crossterm::event::KeyCode::Enter);
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        assert_eq!(transport.requests.lock().unwrap().len(), request_count);
        assert!(ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("confirm sending again to send anyway")));
    }

    #[test]
    fn detach_disarms_partial_input_confirmation() {
        let (clock, mut ui, transport) = ui_with_uncertain_remote_target();
        let request_count = transport.requests.lock().unwrap().len();
        arm_partial_input_confirmation(&mut ui);

        ui.key_event(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('\\'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
            clock.now(),
        );
        ui.key(crossterm::event::KeyCode::Enter);
        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        ui.key(crossterm::event::KeyCode::Enter);
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        assert_eq!(transport.requests.lock().unwrap().len(), request_count);
        assert!(ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("confirm sending again to send anyway")));
    }

    #[test]
    fn replacing_partial_warning_disarms_confirmation() {
        let (clock, mut ui, transport) = ui_with_uncertain_remote_target();
        let request_count = transport.requests.lock().unwrap().len();
        arm_partial_input_confirmation(&mut ui);
        ui.notice = Some(("another notice replaced the warning".into(), clock.now()));

        *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
        ui.key(crossterm::event::KeyCode::Enter);
        ui.start_pending(clock.now());
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        assert_eq!(transport.requests.lock().unwrap().len(), request_count);
        assert!(ui
            .notice
            .as_ref()
            .is_some_and(|(notice, _)| notice.contains("confirm sending again to send anyway")));
    }

    #[test]
    fn empty_attention_filter_has_clear_message_and_badges_remain_visible() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.key(crossterm::event::KeyCode::Char('!'));
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("no sessions need attention"));
        assert!(frame.contains("● studio"));
        assert!(frame.contains("attention") && frame.contains("? help"));
    }

    #[test]
    fn empty_cluster_tree_shows_start_hint_only_when_all_nodes_have_no_sessions() {
        let clock = ManualClock::new();
        let mut empty_ui = make_ui("studio", vec![], clock.now());
        let empty_remote = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Unreachable,
            Duration::from_secs(12),
            None,
        )));
        empty_remote.0.lock().unwrap().nodes[0].sessions.clear();
        empty_ui.remote_synced(&empty_remote);

        let frame = empty_ui.render_text(100, 24, "", &clock);

        assert!(frame.contains("No sessions yet. Start one on any machine:"));
        assert!(frame.contains("remuda run -n NAME COMMAND"));

        let mut stale_ui = make_ui("studio", vec![], clock.now());
        let stale_remote = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Unreachable,
            Duration::from_secs(12),
            None,
        )));
        stale_ui.remote_synced(&stale_remote);
        stale_ui.remote_expanded.insert("fp-laptop".into());

        let frame = stale_ui.render_text(100, 24, "", &clock);

        assert!(frame.contains("build"));
        assert!(!frame.contains("No sessions yet."));
    }

    #[test]
    fn badges_show_local_node_and_session_status() {
        let clock = ManualClock::new();
        let ui = make_ui(
            "studio",
            vec![session("dev", true), session("ended", false)],
            clock.now(),
        );
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("● studio"));
        for (row, glyph) in [("dev", '●'), ("ended", '-')] {
            let line = tree_side(&frame)
                .into_iter()
                .find(|line| line.contains(row))
                .unwrap_or_else(|| panic!("{row} row missing from {frame}"));
            assert!(
                line.contains(glyph),
                "{row} row should end with {glyph}: {line:?}"
            );
        }
        assert_eq!(render_badge(Badge::Local), "local");
        assert_eq!(render_badge(Badge::Live), "live");
    }

    #[test]
    fn remote_nodes_start_collapsed_and_render_state_badges() {
        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Stale,
            Duration::from_secs(17),
            Some(remote_screen("kept output")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);

        let frame = ui.render_text(100, 24, "", &clock);

        let node_row = tree_side(&frame)
            .into_iter()
            .find(|line| line.contains("laptop"))
            .unwrap_or_else(|| panic!("node row missing from {frame}"));
        assert!(
            node_row.contains("? 17s laptop"),
            "stale node should show the stale glyph and the data age: {node_row:?}"
        );
        assert!(!frame.contains("build"));
    }

    #[test]
    fn long_notices_keep_the_next_step_visible_at_common_terminal_sizes() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let screen = (0..30)
            .map(|line| format!("body-{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        ui.notice = Some(("short notice".into(), clock.now()));

        for (cols, rows) in [(80, 24), (40, 12)] {
            let one_line = ui.render_text(cols, rows, &screen, &clock);
            let one_line_body_rows = one_line
                .lines()
                .filter(|line| line.contains("body-"))
                .count();
            ui.notice = Some((
                "a human is attached to this session, so remote input is paused; wait for them to detach, then retry"
                    .into(),
                clock.now(),
            ));
            let frame = ui.render_text(cols, rows, &screen, &clock);
            let notice_lines = frame
                .lines()
                .filter(|line| line.contains("a human") || line.contains("then retry"))
                .count();
            let long_notice_body_rows = frame.lines().filter(|line| line.contains("body-")).count();
            assert!(
                frame.contains("then retry"),
                "notice lost its next step at {cols}x{rows}: {frame}"
            );
            assert_eq!(notice_lines, 2, "notice should wrap to two rows: {frame}");
            assert!(
                long_notice_body_rows <= one_line_body_rows,
                "notice must reserve space: {frame}"
            );
            assert!(
                frame.lines().count() <= usize::from(rows),
                "frame exceeds viewport: {frame}"
            );
            ui.notice = Some(("short notice".into(), clock.now()));
        }
    }

    #[test]
    fn narrow_keys_status_keeps_the_back_action_visible() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let node = &mut ui.remote_snapshot.nodes[0];
        node.name = "a-very-long-remote-node-label-for-status-test".into();
        node.sessions[0].name = "a-very-long-session-name-for-status-test".into();
        ui.remote_keys_mode = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "a-very-long-session-name-for-status-test".into(),
            wire_name: "a-very-long-session-name-for-status-test".into(),
            instance_id: "remote-instance".into(),
        });

        let frame = ui.render_text(40, 12, "", &clock);
        let status_lines = frame.lines().take(2).collect::<Vec<_>>();
        assert!(
            status_lines[0].ends_with("Ctrl-\\ back"),
            "keys status lost its back action: {frame}"
        );
        assert!(
            status_lines[0].contains('…'),
            "target was not elided: {frame}"
        );
    }

    #[test]
    fn escape_from_remote_composer_shows_live_action_footer() {
        let make_ui = || {
            let clock = ManualClock::new();
            let source = FakeRemoteSource(Mutex::new(remote_snapshot(
                RemoteState::Reachable,
                Duration::ZERO,
                Some(remote_screen("remote")),
            )));
            let mut ui = make_ui("studio", sessions(), clock.now());
            ui.remote_synced(&source);
            ui.remote_input_enabled = true;
            ui.select_target(Some("fp-laptop/build")).unwrap();
            ui.enter_selected(clock.now());
            assert!(ui.composer_focused);
            let focused = ui.render_text(100, 24, "", &clock);
            ui.key_event(
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Esc,
                    crossterm::event::KeyModifiers::NONE,
                ),
                clock.now(),
            );
            assert!(!ui.composer_focused);
            (ui, clock, focused)
        };

        let (_, clock, focused) = make_ui();
        assert!(
            focused.contains("Remuda >"),
            "composer line missing: {focused}"
        );

        let (ui, _, _) = make_ui();
        let footer = ui.render_text(100, 24, "", &clock);
        assert!(footer.contains("? help"), "footer: {footer}");

        let (mut ui, _, _) = make_ui();
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui.composer_focused, "Enter should focus the line composer");

        let (mut ui, _, _) = make_ui();
        ui.key(crossterm::event::KeyCode::Char('k'));
        assert!(ui.remote_keys_mode.is_some(), "k should enter keys mode");

        let (mut ui, _, _) = make_ui();
        ui.key(crossterm::event::KeyCode::Char('x'));
        assert!(
            ui.confirmation
                .prompt(40, &ui.keymap.display_help("cluster.confirm", &[]))
                .is_some(),
            "x should start close confirmation"
        );

        let (mut ui, _, _) = make_ui();
        assert!(
            ui.key(crossterm::event::KeyCode::Char('q')),
            "q should detach"
        );
    }

    #[test]
    fn remote_session_keeps_its_last_screen_when_unreachable_and_close_can_be_cancelled() {
        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("last good screen")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);
        ui.key(crossterm::event::KeyCode::Down);
        ui.key(crossterm::event::KeyCode::Enter);
        ui.key(crossterm::event::KeyCode::Down);
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(!ui.composer_focused);
        assert!(ui
            .render_text(100, 24, "", &clock)
            .contains("last good screen"));

        source.replace(remote_snapshot(
            RemoteState::Unreachable,
            Duration::from_secs(23),
            Some(remote_screen("last good screen")),
        ));
        ui.remote_synced(&source);
        ui.key(crossterm::event::KeyCode::Char('x'));

        let frame = ui.render_text(100, 24, "", &clock);
        assert!(frame.contains("last good screen"));
        assert!(
            !frame.contains("kill laptop(fp-lap)/build?"),
            "a stale node must not start a close confirmation:\n{frame}"
        );
        assert!(
            frame.contains("close not requested: laptop is "),
            "the refusal names the stale node:\n{frame}"
        );
        assert!(ui
            .render_text(100, 24, "", &clock)
            .contains("remote live · unreachable"));
    }

    #[test]
    fn a_stale_node_keeps_its_rows_and_a_fresh_success_replaces_them() {
        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("first screen")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);
        ui.remote_expanded.insert("fp-laptop".into());
        let fresh = ui.render_text(100, 24, "", &clock);
        assert!(fresh.contains("build"), "the fresh row is shown:\n{fresh}");

        // One failed collection: rows stay, and the node says how old they are.
        source.replace(remote_snapshot(
            RemoteState::Stale,
            Duration::from_secs(20),
            Some(remote_screen("first screen")),
        ));
        ui.remote_synced(&source);
        let stale = ui.render_text(100, 24, "", &clock);
        assert!(
            stale.contains("build"),
            "a transient failure keeps the last rows:\n{stale}"
        );
        assert!(
            stale.contains("? 20s laptop"),
            "the stale row carries its data age:\n{stale}"
        );

        // A fresh success replaces the whole list, not merges into it.
        let mut replaced = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("second screen")),
        );
        let session = &mut replaced.nodes[0].sessions[0];
        session.name = "proof".into();
        session.wire_name = "proof".into();
        session.instance_id = "proof-instance".into();
        source.replace(replaced);
        ui.remote_synced(&source);
        let after = ui.render_text(100, 24, "", &clock);
        assert!(after.contains("proof"), "the fresh list is shown:\n{after}");
        assert!(
            !after.contains("build"),
            "the replaced identity must disappear:\n{after}"
        );
    }

    #[test]
    fn a_stale_node_does_not_authorize_input_and_expiry_clears_the_target() {
        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("body")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_input_enabled = true;
        ui.remote_synced(&source);
        ui.remote_composer_target = Some((
            "fp-laptop".into(),
            "laptop".into(),
            "build".into(),
            "build".into(),
            "remote-instance".into(),
        ));
        ui.composer_focused = true;

        source.replace(remote_snapshot(
            RemoteState::Stale,
            Duration::from_secs(21),
            Some(remote_screen("body")),
        ));
        ui.remote_synced(&source);

        // A composed line is not sent and the draft is restored.
        ui.enqueue_remote_draft(b"ls\r".to_vec(), clock.now());
        assert!(ui.input_queue.sending_batch().is_none());
        assert_eq!(ui.composer.text(), "ls");
        assert!(
            ui.notice
                .as_ref()
                .is_some_and(|(notice, _)| notice.contains("remote input not sent")
                    && notice.contains("stale")),
            "the refusal says why: {:?}",
            ui.notice
        );

        // Keys mode does not accept keystrokes either.
        let selection = RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "build".into(),
            wire_name: "build".into(),
            instance_id: "remote-instance".into(),
        };
        ui.remote_keys_mode = Some(selection.clone());
        ui.enqueue_remote_key_bytes(&selection, b"x".to_vec(), clock.now());
        assert!(ui.remote_keys_mode.is_none());
        assert!(ui.remote_key_buffers.is_empty());

        // A close confirmation cannot even begin from stale rows.
        ui.remote_selected = Some(selection);
        ui.handle_close_key(clock.now());
        assert!(ui.remote_close_confirmation.is_none());
        assert!(!ui
            .render_text(100, 24, "", &clock)
            .contains("kill laptop(fp-lap)/build?"));

        // Expiry drops the rows and the exact identity they authorized.
        let expired = remote_snapshot(RemoteState::Unreachable, Duration::from_secs(200), None);
        let mut expired = expired;
        expired.nodes[0].sessions.clear();
        expired.nodes[0].expired = true;
        expired.nodes[0].last_updated_at = SystemTime::now().checked_sub(Duration::from_secs(200));
        source.replace(expired);
        ui.remote_synced(&source);
        assert!(matches!(
            ui.remote_selected,
            Some(RemoteSelection::Node(ref node)) if node == "fp-laptop"
        ));
        assert!(ui.remote_active.is_none());
        assert!(ui.remote_composer_target.is_none());
        assert!(!ui.composer_focused);
        let frame = ui.render_text(100, 24, "", &clock);
        assert!(!frame.contains("build"), "expired rows are gone:\n{frame}");
        assert!(frame.contains("x 200s laptop"), "{frame}");
    }

    #[test]
    fn failed_local_catalog_retains_rows_without_authorizing_session_writes() {
        let clock = ManualClock::new();
        let previous = vec![session("dev", true)];
        let mut ui = make_ui("studio", previous.clone(), clock.now());
        ui.bind_composer_target();

        let mut local_views = LocalViewLoader::new();
        super::sync_local_list(
            &mut ui,
            &super::Endpoint::daemon(std::path::Path::new("missing-catalog.socket")),
            &mut local_views,
            clock.now(),
        );

        assert_eq!(&ui.sessions[..], &previous);
        ui.enqueue_draft(b"keep this draft\r".to_vec(), clock.now());
        assert!(ui.input_queue.items().next().is_none());
        assert_eq!(ui.composer.text(), "keep this draft");
        assert!(ui.resize_plan(100, 24, clock.now()).is_none());

        ui.sessions_synced(previous, clock.now());
        ui.enqueue_draft(b"keep this draft\r".to_vec(), clock.now());
        assert!(ui.input_queue.items().next().is_some());
    }

    #[test]
    fn stale_peer_catalog_cannot_resize_or_dispatch_queued_input() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        ui.remote_input_enabled = true;
        ui.remote_snapshot.nodes[0].state = RemoteState::Stale;
        assert!(ui.resize_plan(100, 24, clock.now()).is_none());

        ui.remote_snapshot.nodes[0].state = RemoteState::Reachable;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.enter_selected(clock.now());
        ui.enqueue_remote_draft(b"queued before disconnect\r".to_vec(), clock.now());
        assert!(ui.input_queue.begin_due(Instant::now()).is_some());
        ui.remote_snapshot.nodes[0].state = RemoteState::Stale;
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert!(transport.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn stale_node_refuses_keys_mode_and_a_confirmed_close() {
        use crossterm::event::{KeyCode, KeyModifiers};
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));

        // The confirmation was begun while the node was reachable; the send
        // happens after the node went stale and must not reach the peer.
        ui.key(KeyCode::Char('x'));
        ui.key(KeyCode::Char('y'));
        assert!(ui.pending_close.is_some(), "close was confirmed");
        ui.remote_snapshot.nodes[0].state = RemoteState::Stale;
        ui.remote_snapshot.nodes[0].last_sync_age = Some(Duration::from_secs(12));
        ui.remote_snapshot.nodes[0].last_updated_at =
            SystemTime::now().checked_sub(Duration::from_secs(12));
        let transport = FakeRemoteInput::new(Response::Ok);
        ui.send_close_pending(
            std::path::Path::new("unused"),
            Some(&transport),
            clock.now(),
        );
        assert!(
            transport.requests.lock().unwrap().is_empty(),
            "a stale node must not receive a close"
        );
        assert!(
            ui.notice.as_ref().is_some_and(
                |(notice, _)| notice.contains("close not sent") && notice.contains("stale")
            ),
            "the close refusal says why: {:?}",
            ui.notice
        );

        // Keys mode cannot be entered from the same stale rows.
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        assert!(ui.remote_keys_mode.is_none());
        assert!(
            ui.notice
                .as_ref()
                .is_some_and(|(notice, _)| notice.contains("remote input not sent")),
            "the keys refusal says why: {:?}",
            ui.notice
        );
    }

    #[test]
    fn confirmed_close_is_refused_when_the_node_disappears_before_send() {
        use crossterm::event::KeyCode;
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));

        ui.key(KeyCode::Char('x'));
        ui.key(KeyCode::Char('y'));
        assert!(ui.pending_close.is_some(), "close was confirmed");
        // The node vanished from the snapshot between the confirmation and
        // the send; an absent node must refuse, not fall through to a close.
        ui.remote_snapshot.nodes.clear();
        let transport = FakeRemoteInput::new(Response::Ok);
        ui.send_close_pending(
            std::path::Path::new("unused"),
            Some(&transport),
            clock.now(),
        );

        assert!(
            transport.requests.lock().unwrap().is_empty(),
            "a missing node must not receive a close"
        );
        assert!(
            ui.notice.as_ref().is_some_and(|(notice, _)| {
                notice.contains("close not sent") && notice.contains("no longer connected")
            }),
            "the close refusal says why: {:?}",
            ui.notice
        );
    }

    #[test]
    fn remote_target_waits_for_first_session_list() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FirstList(AtomicBool, FakeRemoteSource);

        impl RemoteSource for FirstList {
            fn snapshot(&self) -> RemoteSnapshot {
                if self.0.swap(true, Ordering::Relaxed) {
                    self.1.snapshot()
                } else {
                    RemoteSnapshot::default()
                }
            }
        }

        let source = FirstList(
            AtomicBool::new(false),
            FakeRemoteSource(Mutex::new(remote_snapshot(
                RemoteState::Reachable,
                Duration::ZERO,
                Some(remote_screen("ready")),
            ))),
        );
        let mut ui = make_ui("studio", Vec::new(), Duration::ZERO);
        ui.remote_synced(&source);
        assert!(ui.remote_snapshot.nodes.is_empty());
        select_target_with_remote_wait(
            &mut ui,
            Some("fp-laptop/build"),
            &source,
            Duration::from_millis(250),
        )
        .unwrap();
        assert!(matches!(
            ui.remote_active,
            Some(RemoteSelection::Session { .. })
        ));
    }

    #[test]
    fn bare_remote_node_target_opens_that_nodes_picker_without_attaching() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        let mut ended = snapshot.nodes[0].sessions[0].clone();
        ended.name = "old".into();
        ended.instance_id = "old-instance".into();
        ended.alive = false;
        snapshot.nodes[0].sessions.insert(0, ended);
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;

        ui.select_target(Some("fp-laptop")).unwrap();
        super::focus_initial_remote_composer(&mut ui, clock.now());

        assert_eq!(
            ui.remote_selected,
            Some(RemoteSelection::Session {
                node: "fp-laptop".into(),
                name: "build".into(),
                wire_name: "build".into(),
                instance_id: "remote-instance".into(),
            })
        );
        assert!(ui.remote_expanded.contains("fp-laptop"));
        assert!(!ui.expanded, "only the target node's group is expanded");
        assert_eq!(ui.remote_active, None, "a node target does not attach");
        assert!(!ui.composer_focused);
    }

    #[test]
    fn bare_remote_node_without_sessions_selects_the_node_row() {
        let mut ui = make_ui("studio", Vec::new(), Duration::ZERO);
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
        snapshot.nodes[0].sessions.clear();
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));

        ui.select_target(Some("fp-laptop")).unwrap();

        assert_eq!(
            ui.remote_selected,
            Some(RemoteSelection::Node("fp-laptop".into()))
        );
    }

    #[test]
    fn fingerprint_with_slash_is_a_node_target_not_node_slash_session() {
        let mut ui = make_ui("studio", Vec::new(), Duration::ZERO);
        let mut snapshot = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
        snapshot.nodes[0].registry_key = "SHA256:ab/cd".into();
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));

        ui.select_target(Some("SHA256:ab/cd")).unwrap();
        assert!(matches!(
            &ui.remote_selected,
            Some(RemoteSelection::Session { node, name, .. }) if node == "SHA256:ab/cd" && name == "build"
        ));
        ui.select_target(Some("SHA256:ab/cd/build")).unwrap();
        assert!(ui.remote_active.is_some(), "node/session still attaches");
    }

    #[test]
    fn bare_local_node_target_keeps_the_local_picker() {
        let mut ui = make_ui("studio", sessions(), Duration::ZERO);
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            None,
        ))));

        ui.select_target(Some("studio")).unwrap();

        assert!(ui.expanded);
        assert_eq!(ui.remote_selected, None);
        assert_eq!(ui.remote_active, None);
    }

    #[test]
    fn unknown_bare_node_target_is_refused() {
        let mut ui = make_ui("studio", Vec::new(), Duration::ZERO);
        let error = select_target_with_remote_wait(
            &mut ui,
            Some("nowhere"),
            &FakeRemoteSource(Mutex::new(RemoteSnapshot::default())),
            Duration::from_millis(60),
        )
        .unwrap_err();
        assert!(error.to_string().contains("node nowhere was not found"));
    }

    #[test]
    fn bare_remote_node_target_waits_for_its_first_session_list() {
        let source = std::sync::Arc::new(FakeRemoteSource(Mutex::new(RemoteSnapshot::default())));
        let producer = std::sync::Arc::clone(&source);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let mut listing = remote_snapshot(RemoteState::Reachable, Duration::ZERO, None);
            listing.nodes[0].last_sync_age = None;
            listing.nodes[0].last_updated_at = None;
            let sessions = std::mem::take(&mut listing.nodes[0].sessions);
            producer.replace(listing.clone());
            std::thread::sleep(Duration::from_millis(40));
            listing.nodes[0].sessions = sessions;
            producer.replace(listing);
        });
        let mut ui = make_ui("studio", Vec::new(), Duration::ZERO);
        ui.remote_synced(source.as_ref());
        select_target_with_remote_wait(
            &mut ui,
            Some("fp-laptop"),
            source.as_ref(),
            Duration::from_millis(500),
        )
        .unwrap();
        assert!(matches!(
            &ui.remote_selected,
            Some(RemoteSelection::Session { name, .. }) if name == "build"
        ));
    }

    #[test]
    fn user_target_with_an_ambiguous_original_node_id_is_refused() {
        let mut ui = make_ui("studio", Vec::new(), Duration::ZERO);
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("ready")),
        );
        let mut colliding = snapshot.nodes[0].clone();
        snapshot.nodes[0].registry_key = "SHA256:abcdefghfirst".into();
        colliding.registry_key = "SHA256:abcdefghsecond".into();
        snapshot.nodes.push(colliding);
        ui.remote_snapshot = snapshot;

        let error = ui.select_target(Some("node-abcdefgh/build")).unwrap_err();
        assert!(error.to_string().contains("ambiguous"));
    }

    #[test]
    fn x_on_highlighted_remote_session_opens_the_close_confirmation() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        snapshot.nodes[0].registry_key = "SHA256:RL+gtaJ8...".into();
        snapshot.nodes[0].sessions[0].wire_name = "wire-build".into();
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "SHA256:RL+gtaJ8...".into(),
            name: "build".into(),
            wire_name: "wire-build".into(),
            instance_id: "remote-instance".into(),
        });

        ui.key(crossterm::event::KeyCode::Char('x'));

        assert!(ui
            .render_text(100, 24, "", &clock)
            .contains("kill laptop(RL+gta)/build? y confirm · Y confirm · other key cancels"));

        ui.key(crossterm::event::KeyCode::Char('y'));
        let transport = FakeRemoteInput::new(Response::RemoteControlDisabled);
        ui.send_close_pending(
            std::path::Path::new("unused"),
            Some(&transport),
            clock.now(),
        );

        assert_eq!(
            transport.requests.lock().unwrap().as_slice(),
            &[(
                "SHA256:RL+gtaJ8...".into(),
                Request::Close {
                    name: "wire-build".into(),
                    instance_id: Some("remote-instance".into()),
                    confirm: Some(true),
                }
            )]
        );
        assert_eq!(
            ui.notice.as_ref().unwrap().0,
            "remote control disabled on laptop"
        );
    }

    /// A port whose replies the test supplies, standing in for a peer that
    /// has not answered yet.
    #[derive(Default)]
    struct HeldPort {
        submitted: Vec<(String, super::remote_calls::RemoteCall, Request)>,
        replies: Vec<super::remote_calls::RemoteReply>,
    }

    impl HeldPort {
        fn answer(&mut self, result: std::io::Result<Response>) {
            let (_, call, request) = self.submitted.remove(0);
            self.replies.push(super::remote_calls::RemoteReply {
                call,
                request,
                result,
            });
        }
    }

    impl super::remote_calls::RemotePort for HeldPort {
        fn submit(&mut self, node: &str, call: super::remote_calls::RemoteCall, request: Request) {
            self.submitted.push((node.into(), call, request));
        }

        fn take_replies(&mut self) -> Vec<super::remote_calls::RemoteReply> {
            std::mem::take(&mut self.replies)
        }
    }

    #[test]
    fn remote_input_is_handed_off_and_applied_when_the_peer_answers() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        let mut port = HeldPort::default();
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        key_event(&mut ui, KeyCode::Char('a'), KeyModifiers::NONE, clock.now());
        std::thread::sleep(Duration::from_millis(50));
        ui.start_pending(clock.now());
        let path = std::path::Path::new("unused");

        ui.send_pending_via(&super::Endpoint::daemon(path), clock.now(), Some(&mut port));
        ui.send_pending_via(&super::Endpoint::daemon(path), clock.now(), Some(&mut port));
        assert_eq!(port.submitted.len(), 1, "one call in flight, not resent");
        assert!(matches!(
            &port.submitted[0].2,
            Request::Input { bytes, .. } if bytes == b"a"
        ));
        assert!(ui.input_queue.sending_batch().is_some());

        port.answer(Ok(Response::Ack { duplicate: false }));
        ui.apply_remote_replies(&mut port, clock.now());
        assert!(ui.input_queue.sending_batch().is_none());
        assert_eq!(ui.notice.as_ref().unwrap().0, "Input sent");
    }

    #[test]
    fn remote_close_is_handed_off_and_reported_when_the_peer_answers() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        ui.pending_close = Some(super::PendingClose {
            remote_target: Some(("fp-laptop".into(), "laptop".into())),
            name: "build".into(),
            display_name: "build".into(),
            instance_id: "remote-instance".into(),
        });
        let mut port = HeldPort::default();

        ui.send_close_pending_via(
            &super::Endpoint::daemon(std::path::Path::new("unused")),
            Some(&mut port),
            clock.now(),
        );
        assert_eq!(port.submitted.len(), 1);
        assert_eq!(port.submitted[0].0, "fp-laptop");
        assert!(matches!(&port.submitted[0].2, Request::Close { .. }));
        assert!(ui.notice.is_none());

        port.answer(Ok(Response::Ok));
        ui.apply_remote_replies(&mut port, clock.now());
        assert_eq!(ui.notice.as_ref().unwrap().0, "Close sent to build");
    }

    #[test]
    fn failed_remote_resize_backs_off_even_when_its_notice_changes_the_size() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen_rows(120));
        let mut port = HeldPort::default();
        let resize = |ui: &mut ClusterUi, port: &mut HeldPort, now| {
            ui.resize_pane_via(100, 24, now, Some(port), |_| panic!("local resize"));
        };

        resize(&mut ui, &mut port, clock.now());
        resize(&mut ui, &mut port, clock.now());
        assert_eq!(port.submitted.len(), 1, "one resize in flight at a time");
        let first_size = match &port.submitted[0].2 {
            Request::ResizeSession { size, .. } => *size,
            other => panic!("{other:?}"),
        };

        port.answer(Err(std::io::Error::other("cluster client timeout")));
        ui.apply_remote_replies(&mut port, clock.now());
        assert!(ui
            .notice
            .as_ref()
            .unwrap()
            .0
            .starts_with("pane resize unavailable"));
        assert_ne!(
            ui.pane_size(100, 24, clock.now()),
            first_size,
            "the notice takes a row"
        );

        resize(&mut ui, &mut port, clock.now());
        clock.advance(Duration::from_millis(999));
        resize(&mut ui, &mut port, clock.now());
        assert!(
            port.submitted.is_empty(),
            "a new size must not bypass the backoff"
        );

        clock.advance(Duration::from_millis(1));
        resize(&mut ui, &mut port, clock.now());
        assert_eq!(port.submitted.len(), 1, "retried after 1 s");
        port.answer(Err(std::io::Error::other("cluster client timeout")));
        ui.apply_remote_replies(&mut port, clock.now());

        clock.advance(Duration::from_millis(1999));
        resize(&mut ui, &mut port, clock.now());
        assert!(port.submitted.is_empty(), "second failure waits 2 s");
        clock.advance(Duration::from_millis(1));
        resize(&mut ui, &mut port, clock.now());
        assert_eq!(port.submitted.len(), 1);
        port.answer(Ok(Response::Ok));
        ui.apply_remote_replies(&mut port, clock.now());
        resize(&mut ui, &mut port, clock.now());
        assert!(
            port.submitted.is_empty(),
            "a resize that succeeded is not repeated"
        );
    }

    #[test]
    fn steady_remote_typing_is_sent_while_keys_keep_arriving() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        let started = Instant::now();
        let mut first_send = None;
        // A key every 10 ms for 200 ms, faster than the coalesce interval.
        while started.elapsed() < Duration::from_millis(200) {
            key_event(&mut ui, KeyCode::Char('x'), KeyModifiers::NONE, clock.now());
            ui.start_pending(clock.now());
            if first_send.is_none() && ui.input_queue.sending_batch().is_some() {
                first_send = Some(started.elapsed());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let first_send = first_send.expect("typing was held until it stopped");
        assert!(first_send < Duration::from_millis(150), "{first_send:?}");
    }

    #[test]
    fn the_input_wait_ends_when_buffered_keys_are_due() {
        use crossterm::event::{KeyCode, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        assert_eq!(ui.input_wait(Instant::now()), super::INPUT_WAIT);
        key_event(&mut ui, KeyCode::Char('k'), KeyModifiers::NONE, clock.now());
        key_event(&mut ui, KeyCode::Char('x'), KeyModifiers::NONE, clock.now());
        assert!(ui.input_wait(Instant::now()) <= super::REMOTE_KEYS_COALESCE_INTERVAL);
        assert_eq!(
            ui.input_wait(Instant::now() + Duration::from_secs(1)),
            Duration::ZERO
        );
        std::thread::sleep(super::REMOTE_KEYS_COALESCE_INTERVAL);
        ui.start_pending(clock.now());
        assert!(ui.input_queue.sending_batch().is_some());
        assert_eq!(
            ui.input_wait(Instant::now()),
            Duration::ZERO,
            "a remote batch that started waits for no input before its hand-off"
        );
    }

    #[test]
    fn remote_display_age_comes_from_the_absolute_timestamp_not_the_relative_copy() {
        let now = SystemTime::now();
        let mut snapshot = remote_snapshot(RemoteState::Stale, Duration::from_secs(999), None);
        let node = &mut snapshot.nodes[0];
        node.last_updated_at = now.checked_sub(Duration::from_secs(12));
        assert_eq!(
            remote_node_status(node, SystemTime::now()),
            "? 12s",
            "display must use last_updated_at, not the 999s monotonic copy"
        );

        node.last_updated_at = now.checked_add(Duration::from_secs(60));
        assert_eq!(
            remote_node_status(node, SystemTime::now()),
            "? 0s",
            "future timestamps clamp to zero"
        );

        node.last_updated_at = None;
        assert_eq!(
            remote_node_status(node, SystemTime::now()),
            "?",
            "a missing timestamp stays unknown"
        );
    }

    #[test]
    fn the_rendered_age_and_expiry_read_one_wall_sample_per_snapshot() {
        let sampled = SystemTime::now();
        let mut snapshot = remote_snapshot(RemoteState::Stale, Duration::from_secs(2), None);
        let node = &mut snapshot.nodes[0];
        node.last_updated_at = sampled.checked_sub(Duration::from_secs(179));
        node.expired = false;
        snapshot.sampled_at = Some(sampled);

        // The snapshot was built at 179 s; a later real clock must not push the
        // row over the window while its expiry still says retained.
        assert_eq!(remote_node_status(node, sampled), "? 179s");
        assert!(!node.expired, "the same sample decides both");
    }

    #[test]
    fn unreachable_remote_label_explains_missing_registry_address() {
        assert_eq!(
            remote_state_label(
                RemoteState::Unreachable,
                None,
                Some("supply --addr HOST:PORT"),
            ),
            "unreachable · no address known"
        );
    }

    #[test]
    fn fingerprint_target_sends_input_when_remote_labels_collide() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        let mut colliding = snapshot.nodes[0].clone();
        colliding.registry_key = "fp-other".into();
        colliding.sessions[0].instance_id = "other-instance".into();
        snapshot.nodes.push(colliding);
        snapshot.nodes[0].sessions[0].wire_name = "wire-build".into();
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.enter_selected(clock.now());
        assert!(ui.composer_focused);
        ui.enqueue_remote_draft(b"echo hi\r".to_vec(), clock.now());
        ui.start_pending(clock.now());

        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );

        let sent = transport.requests.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "fp-laptop");
        assert!(matches!(
            &sent[0].1,
            Request::InputLine { name, instance_id, bytes, .. }
                if name == "wire-build" && instance_id == "remote-instance" && bytes == b"echo hi\r"
        ));
        assert_eq!(
            ui.input_queue.items().next().unwrap().state,
            QueueState::Sent
        );
    }

    #[test]
    fn switching_remote_target_retains_unsaved_draft_with_original_target_notice() {
        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        let mut second = snapshot.nodes[0].sessions[0].clone();
        second.name = "shell".into();
        second.wire_name = "shell".into();
        second.instance_id = "shell-instance".into();
        snapshot.nodes[0].sessions.push(second);

        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;
        ui.remote_expanded.insert("fp-laptop".into());
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "build".into(),
            wire_name: "build".into(),
            instance_id: "remote-instance".into(),
        });
        ui.enter_selected(clock.now());
        ui.key(crossterm::event::KeyCode::Char('d'));
        ui.key(crossterm::event::KeyCode::Char('r'));
        ui.key_event(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('\\'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
            clock.now(),
        );
        assert_eq!(ui.composer.text(), "dr");

        ui.set_tree_selection(super::TreeSelection::RemoteSession {
            node: "fp-laptop".into(),
            name: "shell".into(),
            wire_name: "shell".into(),
            instance_id: "shell-instance".into(),
        });
        ui.enter_selected(clock.now());

        assert_eq!(ui.composer.text(), "");
        assert_eq!(
            ui.notice.as_ref().map(|(notice, _)| notice.as_str()),
            Some("draft for laptop/build retained")
        );
        assert_eq!(ui.input_queue.items().count(), 0);
        assert_eq!(ui.remote_composer_target.as_ref().unwrap().2, "shell");
    }

    #[test]
    fn reentering_unavailable_remote_target_retains_draft_before_target_clear() {
        let clock = ManualClock::new();
        let source = FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        )));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);
        ui.remote_input_enabled = true;
        ui.remote_expanded.insert("fp-laptop".into());
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "build".into(),
            wire_name: "build".into(),
            instance_id: "remote-instance".into(),
        });
        ui.enter_selected(clock.now());
        ui.key(crossterm::event::KeyCode::Char('d'));
        ui.key(crossterm::event::KeyCode::Char('r'));
        ui.key_event(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('\\'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
            clock.now(),
        );

        let mut unavailable = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        unavailable.nodes[0].sessions[0].alive = false;
        source.replace(unavailable);
        ui.remote_synced(&source);
        ui.enter_selected(clock.now());

        assert_eq!(ui.composer.text(), "");
        assert_eq!(ui.remote_composer_target, None);
        assert_eq!(
            ui.notice.as_ref().map(|(notice, _)| notice.as_str()),
            Some("draft for laptop/build retained")
        );
        assert_eq!(ui.input_queue.items().count(), 0);
    }

    #[test]
    fn remote_pending_input_marks_rows_and_attention_filter() {
        let clock = ManualClock::new();
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        snapshot.nodes[0].sessions[0].wire_name = "wire-build".into();
        let source = FakeRemoteSource(Mutex::new(snapshot));
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&source);
        ui.remote_expanded.insert("fp-laptop".into());
        ui.input_sender
            .enqueue_remote(
                &mut ui.input_queue,
                "fp-laptop",
                "wire-build",
                "remote-instance",
                b"queued\r".to_vec(),
                Instant::now(),
            )
            .unwrap();

        let frame = ui.render_text(100, 24, "", &clock);
        assert!(
            frame.contains("● +1"),
            "remote pending marker missing from frame:\n{frame}"
        );

        ui.start_pending(clock.now());
        let sending_frame = ui.render_text(100, 24, "", &clock);
        assert!(sending_frame.contains("● +1"));

        ui.key(crossterm::event::KeyCode::Char('!'));
        let attention_frame = ui.render_text(100, 24, "", &clock);
        assert!(attention_frame.contains("build"));
        assert!(attention_frame.contains("● +1"));
    }

    #[test]
    fn remote_control_disabled_is_shown_and_stops_future_target_sends() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.remote_synced(&FakeRemoteSource(Mutex::new(remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        ))));
        ui.remote_input_enabled = true;
        ui.remote_expanded.insert("fp-laptop".into());
        ui.remote_selected = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "build".into(),
            wire_name: "build".into(),
            instance_id: "remote-instance".into(),
        });
        ui.enter_selected(clock.now());
        ui.enqueue_remote_draft(b"first\r".to_vec(), clock.now());
        ui.start_pending(clock.now());
        let transport = FakeRemoteInput::new(Response::RemoteControlDisabled);
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert_eq!(
            ui.notice.as_ref().unwrap().0,
            "remote control disabled on laptop"
        );
        let count = ui.input_queue.items().count();

        ui.enqueue_remote_draft(b"second\r".to_vec(), clock.now());

        assert_eq!(ui.input_queue.items().count(), count);
        assert_eq!(
            ui.notice.as_ref().unwrap().0,
            "remote control disabled on laptop"
        );
        assert!(transport.requests.lock().unwrap().len() == 1);
    }

    #[test]
    fn failed_remote_paste_chunk_drops_later_chunks_with_one_notice() {
        let clock = ManualClock::new();
        let limit = crate::connection::gateway::MAX_REMOTE_INPUT_BATCH_BYTES;
        let oversize = Response::Error(format!("remote Input batch exceeds {limit} bytes"));
        let mut ui = make_ui("studio", sessions(), clock.now());
        let mut snapshot = remote_snapshot(
            RemoteState::Reachable,
            Duration::ZERO,
            Some(remote_screen("remote")),
        );
        let mut other = snapshot.nodes[0].clone();
        other.registry_key = "fp-tablet".into();
        other.name = "tablet".into();
        other.sessions[0].instance_id = "tablet-instance".into();
        snapshot.nodes.push(other);
        ui.remote_synced(&FakeRemoteSource(Mutex::new(snapshot)));
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.enter_selected(clock.now());
        ui.input_sender
            .enqueue_remote(
                &mut ui.input_queue,
                "fp-laptop",
                "build",
                "remote-instance",
                vec![b'x'; limit * 2 + 7],
                Instant::now(),
            )
            .unwrap();
        ui.enqueue_remote_draft(b"later\r".to_vec(), clock.now());
        ui.select_target(Some("fp-tablet/build")).unwrap();
        ui.enter_selected(clock.now());
        ui.enqueue_remote_draft(b"other\r".to_vec(), clock.now());
        let transport = FakeRemoteInput::new(oversize.clone());

        for attempt in 0..=MAX_IO_RETRIES {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(1));
            }
            *transport.response.lock().unwrap() = Some(oversize.clone());
            ui.start_pending(clock.now());
            ui.send_pending(
                std::path::Path::new("unused"),
                clock.now(),
                Some(&transport),
            );
        }

        let requests = transport.requests.lock().unwrap();
        let first_request = requests
            .first()
            .expect("first paste chunk was sent")
            .1
            .clone();
        let Request::Input {
            client_id: first_client,
            bytes: first_bytes,
            ..
        } = &first_request
        else {
            panic!("remote composer sent a non-Input request");
        };
        assert!(
            requests.iter().all(|(_, request)| !matches!(
                request,
                Request::Input { client_id, bytes, .. }
                    if bytes.iter().all(|byte| *byte == b'x')
                        && bytes.len() <= first_bytes.len()
                        && client_id != first_client
            )),
            "a later paste chunk was sent after the first chunk failed"
        );
        drop(requests);

        for _ in 0..2 {
            *transport.response.lock().unwrap() = Some(Response::Ack { duplicate: false });
            ui.start_pending(clock.now());
            ui.send_pending(
                std::path::Path::new("unused"),
                clock.now(),
                Some(&transport),
            );
        }
        let notice = ui.notice.as_ref().map(|(notice, _)| notice.as_str());
        assert!(notice.is_some_and(|notice| notice.contains("remaining lines dropped")));
        let frame = ui.render_text(100, 24, "", &clock);
        assert_eq!(frame.matches(notice.unwrap()).count(), 1);
        let requests = transport.requests.lock().unwrap();
        assert!(!requests.iter().any(|(node, request)| {
            node == "fp-laptop"
                && matches!(request, Request::InputLine { bytes, .. } if bytes == b"later\r")
        }));
        assert!(requests.iter().any(|(node, request)| {
            node == "fp-tablet"
                && matches!(request, Request::InputLine { bytes, .. } if bytes == b"other\r")
        }));
    }

    #[test]
    fn attention_predicate_accepts_each_documented_signal() {
        assert!(is_attention(AttentionSignals {
            stale: true,
            ..AttentionSignals::default()
        }));
        assert!(is_attention(AttentionSignals {
            ended: true,
            ..AttentionSignals::default()
        }));
        assert!(is_attention(AttentionSignals {
            pending_input: true,
            ..AttentionSignals::default()
        }));
        assert!(!is_attention(AttentionSignals::default()));
    }

    #[test]
    fn search_q_does_not_detach_and_control_keys_are_ignored() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        assert!(!ui.key(crossterm::event::KeyCode::Char('/')));
        assert!(!ui.key(crossterm::event::KeyCode::Char('q')));
        ui.key_event(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('c'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
            Duration::ZERO,
        );
        assert_eq!(ui.query.as_deref(), Some("q"));
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("search: q"));
        assert!(!frame.contains("attention:"));
    }

    #[test]
    fn enter_on_an_empty_search_result_does_nothing() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.key(crossterm::event::KeyCode::Char('/'));
        ui.key(crossterm::event::KeyCode::Char('z'));
        ui.key(crossterm::event::KeyCode::Enter);
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("search: z"));
        assert!(frame.contains("no matching sessions"));
        assert_eq!(ui.query.as_deref(), Some("z"));
        assert_eq!(ui.active, 0);
    }

    #[test]
    fn enter_with_a_hidden_selection_does_nothing() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("dev", true), session("shell", true)],
            clock.now(),
        );
        ui.query = Some("dev".into());
        ui.selected = 1;
        ui.active = 1;
        ui.key(crossterm::event::KeyCode::Enter);
        assert_eq!(ui.query.as_deref(), Some("dev"));
        assert_eq!(ui.active, 1);
    }

    #[test]
    fn wide_terminal_puts_tree_left_and_pane_right() {
        let clock = ManualClock::new();
        let ui = selected_remote_ui(&clock, remote_screen("remote-body"));
        let frame = ui.render_text(100, 24, "", &clock);
        let lines: Vec<&str> = frame.lines().collect();
        let first = lines[0];
        assert!(first.starts_with("remuda · cluster"), "{first}");
        let (left, right) = first.split_once('│').expect("divider on header row");
        assert!(left.chars().count() <= 48);
        assert_eq!(right.trim(), "Session", "{first}");
        assert!(lines.last().unwrap().contains("laptop / build"));
        assert!(lines
            .iter()
            .any(|l| l.contains('│') && l.contains("remote-body")));
        assert!(lines.iter().all(|l| l.chars().count() <= 100));
    }

    #[test]
    fn narrow_terminal_keeps_stacked_layout() {
        let clock = ManualClock::new();
        let ui = selected_remote_ui(&clock, remote_screen("remote-body"));
        let frame = ui.render_text(40, 24, "", &clock);
        assert!(!frame.lines().next().unwrap().contains('│'));
    }

    fn cell_width(s: &str) -> usize {
        unicode_width::UnicodeWidthStr::width(s)
    }

    #[test]
    fn split_cells_are_width_aware_for_wide_text() {
        let clock = ManualClock::new();
        let ui = selected_remote_ui(&clock, remote_screen("한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글한글"));
        let frame = ui.render_text(60, 24, "", &clock);
        let cols: Vec<usize> = frame
            .lines()
            .filter(|l| l.contains('│'))
            .map(|l| cell_width(l.split('│').next().unwrap()))
            .collect();
        assert!(cols.len() > 3);
        assert!(cols.iter().all(|c| *c == cols[0]), "{cols:?}\n{frame}");
        assert!(frame.lines().all(|l| cell_width(l) <= 60), "{frame}");
        assert!(frame.contains('한'));
    }

    #[test]
    fn status_bar_keeps_reachability_with_long_names() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote-body"));
        ui.remote_snapshot.nodes[0].name = "a-very-long-remote-node-label".into();
        ui.remote_snapshot.nodes[0].sessions[0].name = "a-very-long-session-name".into();
        ui.remote_snapshot.nodes[0].sessions[0].wire_name = "a-very-long-session-name".into();
        ui.remote_active = Some(RemoteSelection::Session {
            node: "fp-laptop".into(),
            name: "a-very-long-session-name".into(),
            wire_name: "a-very-long-session-name".into(),
            instance_id: "remote-instance".into(),
        });
        for cols in [60, 80] {
            let first = ui.render_text(cols, 24, "", &clock);
            let status = first.lines().last().unwrap();
            assert!(
                status.contains("remote live · reachable"),
                "{cols}: {status}"
            );
            assert!(status.contains('…'), "{status}");
        }
    }

    #[test]
    fn layout_switches_exactly_at_sixty_columns() {
        let clock = ManualClock::new();
        let ui = selected_remote_ui(&clock, remote_screen("remote-body"));
        assert!(!ui
            .render_text(59, 24, "", &clock)
            .lines()
            .next()
            .unwrap()
            .contains('│'));
        assert!(ui
            .render_text(60, 24, "", &clock)
            .lines()
            .next()
            .unwrap()
            .contains('│'));
    }

    #[test]
    fn split_mode_notice_footer_and_keys_mode() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote-body"));
        ui.notice = Some(("heads up".into(), clock.now()));
        let frame = ui.render_text(100, 24, "", &clock);
        let lines: Vec<&str> = frame.lines().collect();
        assert!(lines.last().unwrap().ends_with("? help"));
        assert!(lines
            .iter()
            .any(|l| l.starts_with("heads up") && !l.contains('│')));
        assert!(lines.iter().all(|l| cell_width(l) <= 100));
        ui.remote_keys_mode = ui.remote_active.clone();
        let keys = ui.render_text(100, 24, "", &clock);
        assert!(keys.starts_with("KEYS laptop/build"));
        assert!(!keys.contains('│'));
    }

    #[test]
    fn enter_on_an_empty_attention_filter_does_nothing() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", sessions(), clock.now());
        ui.key(crossterm::event::KeyCode::Char('!'));
        ui.key(crossterm::event::KeyCode::Enter);
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("attention") && frame.contains("? help"));
        assert!(frame.contains("no sessions need attention"));
        assert_eq!(ui.active, 0);
    }

    #[test]
    fn toggling_attention_preserves_a_selection_when_it_remains_visible() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("dev", true), session("shell", true)],
            clock.now(),
        );
        ui.key(crossterm::event::KeyCode::Down);
        ui.key(crossterm::event::KeyCode::Char('!'));
        ui.key(crossterm::event::KeyCode::Char('!'));
        assert_eq!(ui.selected, 1);
        assert_eq!(ui.current_tree_selection(), TreeSelection::LocalNode);
        assert!(ui.render_text(80, 24, "", &clock).contains(">▼ ● studio"));
    }

    #[test]
    fn restored_composer_preview_is_safe_without_changing_delivery_bytes() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.composer_focused = true;
        ui.bind_composer_target();
        let draft = "before\u{009b}2J\u{202e}after\x1b[H\r\n";
        ui.restore_draft(format!("{draft}\r").as_bytes());
        // Put the cursor inside the restored draft, exercising both halves.
        ui.composer
            .handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &ui.keymap);
        for _ in 0..8 {
            ui.composer.handle_key(
                KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
                &ui.keymap,
            );
        }
        let frame = ui.render(80, 24, "pane", &clock);
        assert_remote_text_is_safe(&ui.composer_line());
        assert!(
            !frame.contains('\u{009b}')
                && !frame.contains('\u{202e}')
                && !frame.contains("\x1b[H")
                && !frame.contains('\r')
        );
        assert!(
            ui.render_text(80, 24, "pane", &clock)
                .contains("before2Jafter[H"),
            "{frame:?}"
        );
        assert!(frame.contains("\x1b[7mJ\x1b[27m"), "{frame:?}");
        assert_eq!(ui.composer.text(), draft);
        ui.key_event(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            clock.now(),
        );
        let queued = ui
            .input_queue
            .items()
            .next()
            .expect("restored draft queued");
        assert_eq!(queued.bytes, format!("{draft}\r").as_bytes());
    }

    #[test]
    fn enter_focuses_the_composer_and_submits_to_its_bound_instance() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.key(crossterm::event::KeyCode::Enter);
        assert!(ui.composer_focused);
        ui.key(crossterm::event::KeyCode::Char('q'));
        assert_eq!(ui.composer.text(), "q");
        ui.key_event(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('c'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
            clock.now(),
        );
        assert_eq!(ui.composer.text(), "");
        for character in ['h', 'i'] {
            ui.key(crossterm::event::KeyCode::Char(character));
        }
        ui.key(crossterm::event::KeyCode::Enter);
        let batch = ui.input_queue.items().next().unwrap();
        assert_eq!(batch.name, "dev");
        assert_eq!(batch.instance_id, "instance-dev");
        assert_eq!(batch.seq, 1);
        assert_eq!(batch.bytes, b"hi\r");
        assert_eq!(batch.state, QueueState::Waiting);
        ui.key_event(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('\\'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
            clock.now(),
        );
        ui.key(crossterm::event::KeyCode::Char('!'));
        let frame = ui.render_text(80, 24, "", &clock);
        let dev_row = tree_side(&frame)
            .into_iter()
            .find(|line| line.contains("dev"))
            .expect("local session row");
        assert!(dev_row.contains("● +1"), "pending glyph: {dev_row:?}");
    }

    #[test]
    fn composer_paste_shows_crlf_and_tab_boundaries_and_sends_the_same_text() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("remote"));
        ui.enter_selected(clock.now());
        let pasted = "echo one\r\necho\t two";
        ui.handle_event(Event::Paste(pasted.into()), clock.now());
        let draft = ui.composer.display_lines("$ ", 80, 3).join("");
        assert!(draft.contains("␍↵"), "hidden CRLF in {draft:?}");
        assert!(draft.contains("⇥"), "hidden tab in {draft:?}");

        ui.key_event(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            clock.now(),
        );
        let batch = ui.input_queue.items().next().expect("pasted line queued");
        assert_eq!(batch.bytes, b"echo one\r\necho\t two\r");
        ui.start_pending(clock.now());
        let transport = FakeRemoteInput::new(Response::Ack { duplicate: false });
        ui.send_pending(
            std::path::Path::new("unused"),
            clock.now(),
            Some(&transport),
        );
        assert!(matches!(
            &transport.requests.lock().unwrap()[0].1,
            Request::InputLine { bytes, .. } if bytes == b"echo one\r\necho\t two\r"
        ));
    }

    #[test]
    fn x_opens_close_confirmation_and_any_non_y_key_cancels() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        ui.key(crossterm::event::KeyCode::Char('x'));
        assert!(ui
            .render_text(80, 24, "", &clock)
            .contains("kill dev? y confirm · Y confirm · other key cancels"));
        ui.key(crossterm::event::KeyCode::Char('n'));
        assert!(!ui
            .render_text(80, 24, "", &clock)
            .contains("kill dev? y confirm · Y confirm · other key cancels"));
    }

    #[test]
    fn recovery_moves_only_tree_selection_and_preserves_the_ended_frame() {
        use crate::{test_support::TestPolicyFile, workspace::presentation_policy::Policy};
        let file = TestPolicyFile::new("after-exit");
        std::fs::write(
            &file.0,
            "if event.has_live then return 'session.select_live' end",
        )
        .unwrap();
        let mut ui = make_ui(
            "studio",
            vec![session("dev", true), session("worker", true)],
            Duration::ZERO,
        );
        let frame = EndedState::from_capture(ui.sessions[0].clone(), "last".into(), Duration::ZERO);
        ui.set_ended_with(frame, &Policy::new(Some(file.0.clone())));
        assert_eq!(ui.sessions[ui.selected].name, "worker");
        assert_eq!(ui.sessions[ui.active].name, "dev");
        assert_eq!(ui.ended.as_ref().unwrap().screen, "last");
        assert!(!ui.composer_focused);
    }

    #[test]
    fn x_then_y_closes_the_selected_instance_and_shows_its_ended_frame() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        let summary = ui.sessions[0].clone();
        assert!(ui.record_capture(&summary, "final output".into(), clock.now()));
        ui.key(crossterm::event::KeyCode::Char('x'));
        ui.key(crossterm::event::KeyCode::Char('y'));
        assert!(ui.render_text(80, 24, "", &clock).contains("closing dev"));
        let pending = ui.pending_close.take().unwrap();
        assert_eq!(
            (pending.name.clone(), pending.instance_id.clone()),
            ("dev".into(), "instance-dev".into())
        );
        assert!(pending.remote_target.is_none());
        ui.close_completed(
            None,
            pending.display_name,
            pending.name,
            pending.instance_id,
            Ok(Response::Ok),
            clock.now(),
        );
        let final_frame = ui.ended.as_ref().unwrap().screen.clone();
        let frame = ui.render_text(80, 24, &final_frame, &clock);
        assert!(frame.contains("studio / dev · ended · final snapshot"));
        assert!(frame.contains("final output"));
        assert!(frame.contains("Input disabled"));
    }

    #[test]
    fn sync_keeps_tree_selection_while_showing_an_ended_frame() {
        let clock = ManualClock::new();
        let mut ui = make_ui(
            "studio",
            vec![session("dev", true), session("worker", true)],
            clock.now(),
        );
        let summary = ui.sessions[0].clone();
        assert!(ui.record_capture(&summary, "final output".into(), clock.now()));
        ui.sessions_synced(vec![session("worker", true)], Duration::from_secs(1));
        assert!(ui.ended.is_some());
        assert_eq!(ui.sessions[ui.selected].name, "dev");

        ui.key(crossterm::event::KeyCode::Up);
        assert_eq!(ui.sessions[ui.selected].name, "worker");
        ui.sessions_synced(vec![session("worker", true)], Duration::from_secs(2));

        assert_eq!(ui.sessions[ui.selected].name, "worker");
        assert_eq!(ui.sessions[ui.active].name, "dev");
        assert!(ui.ended.is_some());
    }

    #[test]
    fn x_on_a_dead_session_shows_an_already_ended_notice() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", false)], clock.now());

        ui.key(crossterm::event::KeyCode::Char('x'));

        let frame = ui.render_text(80, 24, "", &clock);
        assert!(frame.contains("dev has already ended."));
        assert!(!frame.contains("kill dev?"));
    }

    #[test]
    fn vanished_instance_keeps_its_last_frame_as_ended_until_x_clears_it() {
        let clock = ManualClock::new();
        let mut ui = make_ui("studio", vec![session("dev", true)], clock.now());
        let summary = ui.sessions[0].clone();
        assert!(ui.record_capture(&summary, "final output".into(), clock.now()));
        ui.sessions_synced(vec![], Duration::from_secs(2));
        let frame = ui.render_text(80, 24, &ui.ended.as_ref().unwrap().screen, &clock);
        assert!(frame.contains("studio / dev · ended · final snapshot"));
        assert!(frame.contains("final output"));
        assert!(frame.contains("Input disabled") && frame.contains("? help"));
        ui.key(crossterm::event::KeyCode::Char('x'));
        let frame = ui.render_text(80, 24, "", &clock);
        assert!(!frame.contains("studio / dev · ended"));
        assert!(frame.contains("studio · no sessions"));
    }

    #[test]
    fn tui_composer_queues_a_remote_line() {
        let clock = ManualClock::new();
        let mut ui = selected_remote_ui(&clock, remote_screen("body"));
        ui.remote_input_enabled = true;
        ui.select_target(Some("fp-laptop/build")).unwrap();
        ui.enter_selected(clock.now());
        assert!(ui.composer_focused);

        ui.enqueue_remote_draft(b"typed line\r".to_vec(), clock.now());
        let batches: Vec<_> = ui.visible_queue(clock.now()).collect();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].remote_node.as_deref(), Some("fp-laptop"));
        assert!(batches[0].line_submit);
    }
}
