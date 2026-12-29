//! Subscribes the workspace independently of the selected session or document.

mod panel;
mod reply;

pub(super) use panel::Placement;

use super::{catalog::CatalogState, session_tree, LocalGui};
use gpui::{Context, Window};
use remuda_client_core::attention::{self, Observations};
use remuda_client_core::inbox::{
    ConversationSources, Coverage, Inbox, InboxSource, ReplyCursor, WorkspaceInboxOp,
    WorkspaceReplyEvents,
};
use remuda_core::{
    protocol::Response,
    workspace::events::{AttentionReason, Event, Kind, Page},
    workspace::inbox::InboxOp,
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io,
    sync::{mpsc, Arc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use unicode_segmentation::UnicodeSegmentation;

const RETAINED: usize = 128;
const MIN_INTERVAL: Duration = Duration::from_secs(3);
const NATIVE_ALERT_MAX_AGE: u64 = 60;

#[derive(Clone)]
pub(super) enum Connection {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    Local,
    #[cfg(any(test, not(target_os = "android")))]
    Ssh(super::SshWorkspace),
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Paired(remuda::cluster::operator::pairing::PairedConnection),
}

impl Connection {
    fn poll(&self, source: Option<&str>, after: Option<&str>) -> Option<Page> {
        #[cfg(not(target_os = "android"))]
        let request = attention::request(source, after);
        let result = match self {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => remuda_client_core::local::request_with_timeout(
                remuda::distribution::BUILD_VERSION,
                &remuda_client_core::ipc::socket_path("default"),
                &request,
                Duration::from_millis(950),
            ),
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(ssh) => ssh.request(&request),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(connection) => connection.workspace_events(source, after),
        };
        attention::decode(result)
    }

    fn sources(&self, catalog: &CatalogState) -> Vec<Option<String>> {
        match self {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => local_and_peers(catalog),
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(_) => local_and_peers(catalog),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(_) => catalog
                .primary_fingerprint
                .iter()
                .chain(
                    catalog
                        .peers
                        .iter()
                        .filter(|peer| peer.admitted)
                        .map(|peer| &peer.fingerprint),
                )
                .map(|id| Some(id.clone()))
                .collect(),
        }
    }
}

#[cfg(any(test, not(target_os = "android")))]
fn local_and_peers(catalog: &CatalogState) -> Vec<Option<String>> {
    std::iter::once(None)
        .chain(
            catalog
                .peers
                .iter()
                .filter(|peer| peer.admitted)
                .map(|peer| Some(peer.fingerprint.clone())),
        )
        .collect()
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Destination {
    Session(Option<String>),
    Chat(InboxSource),
}

impl Destination {
    fn view_id<'a>(&self, wire_id: &'a str) -> Cow<'a, str> {
        match self {
            Self::Session(Some(node)) => {
                Cow::Owned(format!("peer:{}:{node}:{wire_id}", node.len()))
            }
            _ => Cow::Borrowed(wire_id),
        }
    }
}

struct AttentionPage {
    source: Option<String>,
    page: Page,
    requested_at: Instant,
}

fn poll_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= MIN_INTERVAL)
}

enum Update {
    Chat(InboxSource, ReplyPage),
    Mailboxes(Vec<InboxSource>),
    MailContinuation(Vec<String>),
}

#[derive(serde::Deserialize)]
struct ReplyPage {
    events: Vec<ReplyEvent>,
    after_seq: u64,
    #[serde(default)]
    resolved: Vec<String>,
}

#[derive(serde::Deserialize)]
struct ReplyEvent {
    message_id: String,
    thread_id: String,
    created_at: String,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    sender: Option<String>,
    #[serde(default)]
    preview: Option<String>,
}

impl From<ReplyEvent> for Event {
    fn from(reply: ReplyEvent) -> Self {
        Self {
            id: reply.message_id,
            unix_seconds: chrono::DateTime::parse_from_rfc3339(&reply.created_at)
                .map_or(0, |time| time.timestamp().max(0) as u64),
            kind: Kind::ChatReply {
                thread_id: reply.thread_id,
                subject: preview_text(&reply.subject, 120),
                sender: preview_text(reply.sender.as_deref().unwrap_or_default(), 80),
                preview: preview_text(reply.preview.as_deref().unwrap_or_default(), 160),
            },
        }
    }
}

fn preview_text(text: &str, limit: usize) -> String {
    let text: String = text
        .chars()
        .filter(|ch| {
            (!ch.is_control() || ch.is_whitespace())
                && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = text.grapheme_indices(true).nth(limit) {
        text.truncate(end);
        text.push('…');
    }
    text
}

struct ReturnToWorkspace {
    selection: Option<super::Selection>,
    conversation: super::conversation::AttentionReturn,
    document: bool,
    drive: bool,
    focus: Option<gpui::FocusHandle>,
    input: Option<super::line_input::LineInput>,
    submission: remuda_core::workspace::line_submission::LineSubmission,
}

#[derive(Default)]
pub(super) struct Notifications {
    pub(super) open: bool,
    pub(super) placement: Placement,
    pub(super) button_focus: Option<gpui::FocusHandle>,
    pub(super) panel_focus: Option<gpui::FocusHandle>,
    #[cfg(any(target_os = "macos", windows))]
    pub(super) updates_available: bool,
    settings_open: bool,
    #[cfg(target_os = "macos")]
    macos_status: Option<crate::platform::notifications::macos::Status>,
    #[cfg(target_os = "macos")]
    macos_check_running: bool,
    opening: Option<(String, Instant)>,
    previous: Option<ReturnToWorkspace>,
    connection: Option<Connection>,
    inbox: Option<Arc<dyn Inbox>>,
    active: Option<mpsc::Receiver<Update>>,
    last_poll: Option<Instant>,
    attention: Observations,
    attention_reads: Option<mpsc::Receiver<AttentionPage>>,
    last_attention_poll: Option<Instant>,
    mailboxes: Vec<InboxSource>,
    next_discovery: Option<Instant>,
    mail_cursors: HashMap<String, u64>,
    mail_deferred: Vec<String>,
    history: VecDeque<(Destination, Event)>,
    unread: HashSet<(String, String)>,
    unread_notices: HashSet<String>,
    reply_open: Option<String>,
    replies: HashMap<String, reply::Reply>,
}

impl Notifications {
    pub(super) fn connected(&self) -> bool {
        self.connection.is_some()
    }

    pub(super) fn connect(&mut self, connection: Connection) {
        self.connection = Some(connection);
    }

    pub(super) fn set_inbox(&mut self, inbox: Arc<dyn Inbox>) {
        self.inbox = Some(inbox);
    }

    pub(super) fn tick(
        &mut self,
        catalog: &CatalogState,
        platform: crate::platform::WorkspacePlatform,
    ) -> bool {
        let mut changed = self.tick_attention(catalog, platform);
        while let Some(active) = &self.active {
            match active.try_recv() {
                Ok(Update::Chat(source, page)) => {
                    let live = self
                        .mail_cursors
                        .insert(source.destination().into(), page.after_seq)
                        .is_some();
                    for id in page.resolved {
                        changed |= self.unread.remove(&(source.destination().into(), id));
                    }
                    changed |= self.accept(
                        Destination::Chat(source),
                        page.events.into_iter().map(Event::from),
                        live,
                        platform,
                    );
                }
                Ok(Update::Mailboxes(mailboxes)) => self.mailboxes = mailboxes,
                Ok(Update::MailContinuation(deferred)) => self.mail_deferred = deferred,
                Err(mpsc::TryRecvError::Empty) => return changed,
                Err(mpsc::TryRecvError::Disconnected) => self.active = None,
            }
        }
        self.poll(catalog);
        changed
    }

    fn tick_attention(
        &mut self,
        catalog: &CatalogState,
        platform: crate::platform::WorkspacePlatform,
    ) -> bool {
        let Some(connection) = &self.connection else {
            return false;
        };
        let sources = connection.sources(catalog);
        let mut changed = self
            .attention
            .hide_unlisted(|source| sources.contains(source));
        while let Some(active) = &self.attention_reads {
            match active.try_recv() {
                Ok(update) if sources.contains(&update.source) => {
                    changed |= self.accept_attention(update, platform);
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return changed,
                Err(mpsc::TryRecvError::Disconnected) => self.attention_reads = None,
            }
        }
        self.poll_attention(sources);
        changed
    }

    #[cfg(test)]
    fn reconcile_waits(
        &mut self,
        source: Option<String>,
        page: Page,
        platform: crate::platform::WorkspacePlatform,
    ) -> bool {
        self.accept_attention(
            AttentionPage {
                source,
                page,
                requested_at: Instant::now(),
            },
            platform,
        )
    }

    fn accept_attention(
        &mut self,
        update: AttentionPage,
        platform: crate::platform::WorkspacePlatform,
    ) -> bool {
        let AttentionPage {
            source,
            page,
            requested_at,
        } = update;
        let Some(changed) = self.attention.accept(source.clone(), &page, requested_at) else {
            return false;
        };
        let destination = Destination::Session(source);
        let active = self.accept(
            destination.clone(),
            page.active.into_iter().chain(page.sign_in),
            page.continuous,
            platform,
        );
        let history = self.accept(destination.clone(), page.recent, false, platform);
        let notices = self.accept(destination, page.notices, page.continuous, platform);
        changed || active || history || notices
    }

    fn poll_attention(&mut self, sources: Vec<Option<String>>) {
        let now = Instant::now();
        if sources.is_empty() || !poll_due(self.last_attention_poll, now) {
            return;
        }
        let Some(connection) = self.connection.clone() else {
            return;
        };
        let requests: Vec<_> = sources
            .into_iter()
            .map(|source| {
                let after = self.attention.cursor(&source).map(str::to_owned);
                (source, after)
            })
            .collect();
        let (sender, receiver) = mpsc::channel();
        self.last_attention_poll = Some(now);
        self.attention_reads = Some(receiver);
        std::thread::spawn(move || {
            for batch in requests.chunks(4) {
                std::thread::scope(|workers| {
                    for (source, after) in batch {
                        let connection = &connection;
                        let sender = &sender;
                        workers.spawn(move || {
                            let requested_at = Instant::now();
                            if let Some(page) = connection.poll(source.as_deref(), after.as_deref())
                            {
                                let _ = sender.send(AttentionPage {
                                    source: source.clone(),
                                    page,
                                    requested_at,
                                });
                            }
                        });
                    }
                });
            }
        });
    }

    fn is_pending(&self, source: &Destination, id: &str) -> bool {
        match source {
            Destination::Session(node) => self.attention.pending(node, id),
            Destination::Chat(source) => self
                .unread
                .contains(&(source.destination().into(), id.into())),
        }
    }

    fn badge_count(&self) -> usize {
        self.attention.pending_count() + self.unread.len() + self.unread_notices.len()
    }

    fn accept(
        &mut self,
        source: Destination,
        events: impl IntoIterator<Item = Event>,
        live: bool,
        platform: crate::platform::WorkspacePlatform,
    ) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut changed = false;
        for event in events {
            if let Some((origin, _)) = self.history.iter_mut().find(|(origin, seen)| {
                seen.id == event.id
                    && match (origin, &source) {
                        (Destination::Chat(a), Destination::Chat(b)) => {
                            a.destination() == b.destination()
                        }
                        (a, b) => a == b,
                    }
            }) {
                *origin = source.clone();
                continue;
            }
            if live && now.saturating_sub(event.unix_seconds) <= NATIVE_ALERT_MAX_AGE {
                let view_id = source.view_id(&event.id);
                platform.notify(&event, &view_id);
                if matches!(event.kind, Kind::AutoReviewDenied { .. }) {
                    self.unread_notices.insert(view_id.into_owned());
                }
            }
            if let Destination::Chat(source) = &source {
                self.unread
                    .insert((source.destination().into(), event.id.clone()));
            }
            self.history.push_back((source.clone(), event));
            changed = true;
        }
        while self.history.len() > RETAINED {
            let Some(index) = self.history.iter().position(|(origin, event)| {
                let view_id = origin.view_id(&event.id);
                self.reply_open.as_deref() != Some(view_id.as_ref())
                    && self
                        .replies
                        .get(view_id.as_ref())
                        .is_none_or(|draft| !draft.pending())
                    && (!matches!(origin, Destination::Session(_))
                        || !self.is_pending(origin, &event.id))
            }) else {
                break;
            };
            if let Some((source, event)) = self.history.remove(index) {
                match source {
                    Destination::Chat(source) => {
                        self.unread.remove(&(source.destination().into(), event.id));
                    }
                    Destination::Session(_) => {
                        let view_id = source.view_id(&event.id);
                        self.unread_notices.remove(view_id.as_ref());
                        self.replies.remove(view_id.as_ref());
                    }
                }
            }
        }
        changed
    }

    fn poll(&mut self, catalog: &CatalogState) {
        let now = Instant::now();
        if self.connection.is_none() || !poll_due(self.last_poll, now) {
            return;
        }
        let inbox = self.inbox.clone();
        let discover = self.next_discovery.is_none_or(|at| now >= at).then(|| {
            self.next_discovery = Some(now + Duration::from_secs(30));
            catalog
                .peers
                .iter()
                .map(|peer| peer.fingerprint.clone())
                .collect::<Vec<_>>()
        });
        let mailboxes_from_previous_poll = self.mailboxes.clone();
        let mail_cursors = self.mail_cursors.clone();
        let deferred = self.mail_deferred.clone();
        let unread = self.unread.clone();
        let (sender, receiver) = mpsc::channel();
        self.last_poll = Some(now);
        self.active = Some(receiver);
        std::thread::spawn(move || {
            let Some(inbox) = inbox else { return };
            let cursors = reply_cursors(&mail_cursors, &unread);
            if poll_workspace_chat(inbox.as_ref(), &cursors, deferred, &sender) {
                return;
            }
            let mailboxes = discover.and_then(|peers| {
                ConversationSources::discover_mailboxes(inbox.as_ref(), &peers)
                    .ok()
                    .map(|sources| sources.map_or_else(Vec::new, |sources| sources.all))
            });
            if let Some(sources) = &mailboxes {
                if sender.send(Update::Mailboxes(sources.clone())).is_err() {
                    return;
                }
            }
            read_legacy_reply_events(
                inbox.as_ref(),
                mailboxes.unwrap_or(mailboxes_from_previous_poll),
                &cursors,
                &sender,
            );
        });
    }
}

fn reply_cursors(
    after: &HashMap<String, u64>,
    unread: &HashSet<(String, String)>,
) -> BTreeMap<String, ReplyCursor> {
    let mut cursors: BTreeMap<_, _> = after
        .iter()
        .map(|(source, seq)| {
            (
                source.clone(),
                ReplyCursor {
                    after_seq: Some(*seq),
                    watched: Vec::new(),
                },
            )
        })
        .collect();
    for (source, message) in unread {
        let watched = &mut cursors.entry(source.clone()).or_default().watched;
        if watched.len() < RETAINED {
            watched.push(message.clone());
        }
    }
    cursors
}

fn read_legacy_reply_events(
    inbox: &dyn Inbox,
    sources: impl IntoIterator<Item = InboxSource>,
    cursors: &BTreeMap<String, ReplyCursor>,
    sender: &mpsc::Sender<Update>,
) {
    for source in sources {
        let cursor = cursors
            .get(source.destination())
            .cloned()
            .unwrap_or_default();
        let operation = InboxOp::ReplyEvents {
            after_seq: cursor.after_seq,
            watched: cursor.watched,
        };
        if let Ok(Response::Value(json)) = inbox.request_at(source.destination(), operation, None) {
            if let Ok(page) = serde_json::from_str(&json) {
                if sender.send(Update::Chat(source, page)).is_err() {
                    break;
                }
            }
        }
    }
}

fn poll_workspace_chat(
    inbox: &dyn Inbox,
    cursors: &BTreeMap<String, ReplyCursor>,
    deferred: Vec<String>,
    sender: &mpsc::Sender<Update>,
) -> bool {
    let resuming = !deferred.is_empty();
    let operation = WorkspaceInboxOp::ReplyEvents {
        cursors: cursors.clone(),
        only_sources: resuming.then_some(deferred),
    };
    let response = match WorkspaceReplyEvents::<ReplyPage>::load_partial(inbox, &operation) {
        Ok(response) => response,
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            let _ = sender.send(Update::MailContinuation(Vec::new()));
            return false;
        }
        Err(_) => return true,
    };
    let sources = response.sources();
    if !resuming && sender.send(Update::Mailboxes(sources.clone())).is_err() {
        return true;
    }
    let deferred = response
        .coverage
        .iter()
        .filter(|(_, status)| **status == Coverage::Deferred)
        .map(|(source, _)| source.clone())
        .collect();
    let legacy = sources
        .into_iter()
        .filter(|source| response.coverage.get(source.destination()) == Some(&Coverage::Legacy))
        .collect::<Vec<_>>();
    if sender.send(Update::MailContinuation(deferred)).is_ok() {
        for (source, page) in response.into_pages() {
            if sender.send(Update::Chat(source, page)).is_err() {
                return true;
            }
        }
        read_legacy_reply_events(inbox, legacy, cursors, sender);
    }
    true
}

impl LocalGui {
    pub(super) fn notification_panel_has_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        [
            &self.notifications.panel_focus,
            &self.notifications.button_focus,
        ]
        .into_iter()
        .flatten()
        .any(|focus| focus.contains_focused(window, cx))
    }

    pub(super) fn notification_panel_handles_back(&self, window: &Window, cx: &gpui::App) -> bool {
        self.notifications.open
            && (self.notifications.placement != Placement::Docked
                || self.notification_panel_has_focus(window, cx))
    }

    pub(super) fn notifications_can_go_back(&self, window: &Window, cx: &gpui::App) -> bool {
        self.notification_panel_handles_back(window, cx) || self.notifications.previous.is_some()
    }

    pub(super) fn close_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel_focused = self
            .notifications
            .panel_focus
            .as_ref()
            .is_some_and(|panel| panel.contains_focused(window, cx));
        self.dismiss_notification_reply(window, cx);
        self.notifications.open = false;
        if panel_focused {
            if let Some(focus) = &self.notifications.button_focus {
                focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn leave_notification_for_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.notifications.placement == Placement::Docked {
            self.dismiss_notification_reply(window, cx);
        } else {
            self.close_notifications(window, cx);
        }
    }

    pub(super) fn route_system_notification(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let activated = crate::platform::notifications::take_activation_for(|id| {
            self.notifications
                .history
                .iter()
                .any(|(source, event)| source.view_id(&event.id) == id)
        });
        if let Some(id) = activated {
            cx.activate(true);
            window.activate_window();
            if let Some(id) = id {
                if !self.begin_notification_reply(&id, window, cx) {
                    self.open_notification(&id, window, cx);
                }
            } else {
                self.notifications.open = true;
                cx.notify();
            }
        }
        if let Some((id, deadline)) = self.notifications.opening.take() {
            if Instant::now() < deadline {
                if !self.try_open_notification(&id, window, cx) {
                    self.notifications.opening = Some((id, deadline));
                }
            } else {
                self.notifications.unread_notices.remove(&id);
                self.workspace_notice =
                    Some("The session could not be confirmed on its node".into());
                cx.notify();
            }
        }
    }

    pub(super) fn remember_workspace(&mut self, window: &Window, cx: &Context<Self>) {
        if self.notifications.previous.is_some() {
            return;
        }
        self.suspend_input();
        self.notifications.previous = Some(ReturnToWorkspace {
            selection: self.selection.clone(),
            conversation: self.conversation.attention_return(),
            document: self
                .documents
                .as_ref()
                .is_some_and(|docs| docs.read(cx).showing_document()),
            drive: self.drive_selected,
            focus: window.focused(cx),
            input: self.line_input.take(),
            submission: std::mem::take(&mut self.line_submission),
        });
    }

    pub(super) fn restore_notification_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(previous) = self.notifications.previous.take() else {
            return false;
        };
        self.clear_preview();
        self.selection = previous.selection;
        self.conversation
            .restore_after_attention(previous.conversation);
        self.drive_selected = previous.drive;
        self.line_input = previous.input;
        self.line_submission = previous.submission;
        self.schedule_preview();
        if previous.document {
            if let Some(docs) = &self.documents {
                docs.update(cx, |docs, cx| docs.select_document(window, cx));
            }
        }
        if self
            .selection
            .as_ref()
            .is_some_and(|s| !self.selection_current(s))
        {
            self.suspend_input();
            self.workspace_notice =
                Some("The original session is unavailable. Its draft has been retained.".into());
        } else if let Some(focus) = previous.focus {
            focus.focus(window, cx);
        }
        self.tick_conversation(window, cx);
        cx.notify();
        true
    }

    fn open_notification(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.try_open_notification(id, window, cx) {
            self.notifications.opening =
                Some((id.to_owned(), Instant::now() + Duration::from_secs(8)));
            self.workspace_notice = Some("Checking the session…".into());
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn open_fixture_reply(
        &mut self,
        source: InboxSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notifications.history.push_front((
            Destination::Chat(source),
            Event {
                id: "older".into(),
                unix_seconds: 1,
                kind: Kind::ChatReply {
                    thread_id: "inquiry".into(),
                    subject: "Review".into(),
                    sender: "agent".into(),
                    preview: String::new(),
                },
            },
        ));
        assert!(self.try_open_notification("older", window, cx));
    }

    fn try_open_notification(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((source, event)) = self
            .notifications
            .history
            .iter()
            .find(|(source, event)| source.view_id(&event.id) == id)
            .cloned()
        else {
            return true;
        };
        let wire_id = event.id;
        match (source, event.kind) {
            (
                Destination::Session(node),
                Kind::SessionAttention {
                    session,
                    instance_id,
                    ..
                },
            ) => {
                if self
                    .notifications
                    .is_pending(&Destination::Session(node.clone()), &wire_id)
                {
                    if !self.notifications.attention.is_fresh(&node, Instant::now()) {
                        return false;
                    }
                    return self.open_session_alert(
                        node.as_ref(),
                        &session,
                        &instance_id,
                        window,
                        cx,
                    );
                } else {
                    self.workspace_notice = Some("That request is no longer waiting".into());
                    cx.notify();
                }
            }
            (
                Destination::Session(node),
                Kind::AutoReviewDenied {
                    session,
                    instance_id,
                },
            ) => {
                let opened =
                    self.open_session_alert(node.as_ref(), &session, &instance_id, window, cx);
                if opened {
                    self.notifications.unread_notices.remove(id);
                }
                return opened;
            }
            (Destination::Chat(source), Kind::ChatReply { thread_id, .. }) => {
                self.open_notified_reply(thread_id, id.into(), source, window, cx);
            }
            _ => {}
        }
        true
    }
}

pub(crate) fn title(kind: &Kind) -> String {
    match kind {
        Kind::SessionAttention {
            reason: AttentionReason::Permission,
            ..
        } => "Approval needed",
        Kind::SessionAttention {
            reason: AttentionReason::Question,
            ..
        } => "Response needed",
        Kind::SessionAttention {
            reason: AttentionReason::CodexSignIn,
            ..
        } => "Codex sign-in expired · Sign in again",
        Kind::AutoReviewDenied { .. } => "Automatic approval denied",
        Kind::ChatReply { sender, .. } if !sender.is_empty() => {
            return format!("New chat reply · {sender}");
        }
        Kind::ChatReply { .. } => "New chat reply",
    }
    .into()
}

impl LocalGui {
    fn notification_node(&self, node: Option<&str>) -> String {
        let primary = self.catalog_state.primary_fingerprint.as_deref();
        let Some(node) = node.filter(|node| Some(*node) != primary) else {
            return self.primary_node_label();
        };
        self.catalog_state
            .peers
            .iter()
            .find(|peer| peer.fingerprint == node)
            .map_or_else(
                || session_tree::display_label(node),
                |peer| session_tree::display_label(&peer.label),
            )
    }

    pub(super) fn open_session_alert(
        &mut self,
        node: Option<&String>,
        session: &str,
        instance: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let peer =
            node.filter(|node| Some(*node) != self.catalog_state.primary_fingerprint.as_ref());
        let row =
            match self
                .catalog_state
                .observed_session(peer.map(String::as_str), session, instance)
            {
                super::SelectedSession::Current(row) => row,
                super::SelectedSession::Stale => {
                    if let Some(peer) = peer {
                        self.expanded_peers.insert(peer.clone());
                        self.refresh_peer(peer.clone());
                    } else {
                        self.refresh();
                    }
                    return false;
                }
                _ => {
                    self.workspace_notice = Some("That session is unavailable".into());
                    cx.notify();
                    return true;
                }
            };
        let item = match peer {
            Some(peer) => self
                .catalog_state
                .remote_sessions
                .get(peer)
                .and_then(|sessions| sessions.rows.get(row)),
            None => self.catalog_state.sessions.get(row),
        };
        let Some(item) = item.cloned() else {
            return true;
        };
        self.remember_workspace(window, cx);
        self.workspace_notice = None;
        self.leave_notification_for_workspace(window, cx);
        self.drive_selected = false;
        if !self.select_session(peer.cloned(), item) {
            self.restore_notification_workspace(window, cx);
            return true;
        }
        let chat = self.alert_policy.alert_chat(
            self.platform.defaults_to_conversation(window),
            self.conversation.supports(self.selection.as_ref()),
            peer.is_some(),
        );
        self.select_conversation(chat, window, cx);
        if let Some(docs) = &self.documents {
            docs.update(cx, |docs, cx| docs.select_terminal(cx));
        }
        self.close_sidebar_overlay(window, cx);
        cx.notify();
        true
    }
}

#[cfg(test)]
#[test]
fn reply_events_accept_legacy_pages_and_bound_plain_text() {
    let legacy = serde_json::json!({
        "message_id": "legacy",
        "thread_id": "thread",
        "created_at": "2026-12-14T01:00:00Z",
        "subject": "Re: topic",
    });
    let mut enriched = legacy.clone();
    enriched["sender"] = serde_json::json!(" builder ");
    enriched["preview"] = serde_json::json!(" 준비됐습니다.\n\t<check> & results\0 ");
    let to_event = |json| Event::from(serde_json::from_value::<ReplyEvent>(json).unwrap());
    let event = to_event(enriched);
    assert_eq!(title(&event.kind), "New chat reply · builder");
    assert!(
        matches!(&event.kind, Kind::ChatReply { thread_id, preview, .. }
        if thread_id == "thread" && preview == "준비됐습니다. <check> & results")
    );
    let old = to_event(legacy);
    assert_eq!(title(&old.kind), "New chat reply");
    assert!(matches!(&old.kind, Kind::ChatReply { preview, .. } if preview.is_empty()));
    assert_eq!(preview_text("한👩‍💻글", 2), "한👩‍💻…");
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::workspace::session::Session;

    #[gpui::test]
    fn review_notice_is_unread_once_and_opens_the_session(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut workspace = LocalGui::new();
            workspace.notifications.connect(Connection::Local);
            workspace.catalog_state.sessions.replace(vec![Session {
                recovery_id: None,
                name: "review-work".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            }]);
            let event = Event {
                id: "review-notice".into(),
                unix_seconds: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
                kind: Kind::AutoReviewDenied {
                    session: "review-work".into(),
                    instance_id: "instance".into(),
                },
            };
            for _ in 0..2 {
                workspace.notifications.reconcile_waits(
                    None,
                    Page {
                        notices: vec![event.clone()],
                        continuous: true,
                        ..Page::default()
                    },
                    workspace.platform,
                );
            }
            assert_eq!(workspace.notifications.attention.pending_count(), 0);
            assert_eq!(workspace.notifications.badge_count(), 1);
            assert_eq!(workspace.notifications.history.len(), 1);
            workspace.notifications.open = true;
            cx.notify();
            workspace
        });
        cx.simulate_resize(gpui::size(gpui::px(920.), gpui::px(660.)));
        assert!(cx.debug_bounds("workspace-notification-count").is_some());
        let item = cx.debug_bounds("workspace-event-review-notice").unwrap();
        cx.simulate_click(item.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("workspace-notification-center").is_none());
        assert!(cx.debug_bounds("workspace-notification-count").is_none());
        view.read_with(cx, |gui, _| {
            assert_eq!(gui.notifications.badge_count(), 0);
            assert_eq!(gui.selection.as_ref().unwrap().instance, "instance");
        });
    }

    #[gpui::test]
    fn peer_notifications_keep_colliding_event_ids_on_their_original_source(
        cx: &mut gpui::TestAppContext,
    ) {
        let (blocked_chat, chat_receiver) = mpsc::channel();
        let (attention_sender, attention_receiver) = mpsc::channel();
        let (view, cx) = cx.add_window_view(move |_, _| {
            let mut gui = LocalGui::new();
            gui.notifications.connect(Connection::Local);
            gui.notifications.active = Some(chat_receiver);
            gui.notifications.attention_reads = Some(attention_receiver);
            let name = "review";
            let instance = "same-name-instance";
            let row = Session {
                recovery_id: None,
                name: name.into(),
                instance_id: Some(instance.into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            };
            let event = Event {
                id: "same-id".into(),
                unix_seconds: 1,
                kind: Kind::SessionAttention {
                    session: name.into(),
                    instance_id: instance.into(),
                    reason: AttentionReason::Permission,
                },
            };
            for peer in ["alpha", "beta"] {
                gui.catalog_state
                    .peers
                    .push(remuda_client_core::ssh_wire::WorkspacePeerInfo {
                        fingerprint: peer.into(),
                        label: peer.into(),
                        admitted: true,
                    });
                gui.catalog_state
                    .remote_sessions
                    .entry(peer.into())
                    .or_default()
                    .observe_rows(Ok::<_, ()>(vec![row.clone()]))
                    .unwrap();
            }
            for peer in ["alpha", "beta", "alpha"] {
                attention_sender
                    .send(AttentionPage {
                        source: Some(peer.into()),
                        page: Page {
                            active: vec![event.clone()],
                            recent: vec![event.clone()],
                            ..Page::default()
                        },
                        requested_at: Instant::now(),
                    })
                    .unwrap();
            }
            assert!(gui.notifications.tick(&gui.catalog_state, gui.platform));
            gui.notifications.open = true;
            gui
        });
        cx.simulate_resize(gpui::size(gpui::px(920.), gpui::px(660.)));
        view.read_with(cx, |gui, _| {
            let mut rows = gui.notifications.history.iter();
            let (first, a) = rows.next().unwrap();
            let (second, b) = rows.next().unwrap();
            assert!(matches!(first, Destination::Session(Some(node)) if node == "alpha"));
            assert!(matches!(second, Destination::Session(Some(node)) if node == "beta"));
            assert_ne!(
                first.view_id(&a.id),
                second.view_id(&b.id),
                "a click must distinguish the node that produced the event"
            );
            assert!(rows.next().is_none(), "the replay creates no extra row");
            assert_eq!(gui.notifications.badge_count(), 2);
        });
        let item = cx
            .debug_bounds("workspace-event-peer:4:beta:same-id")
            .unwrap();
        cx.simulate_click(item.center(), gpui::Modifiers::none());
        view.read_with(cx, |gui, _| {
            let selected = gui.selection.as_ref().unwrap();
            assert_eq!(selected.peer.as_deref(), Some("beta"));
            assert_eq!(selected.instance, "same-name-instance");
        });
        drop(blocked_chat);
    }

    #[gpui::test]
    fn attention_center_opens_the_exact_session_once(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut workspace = LocalGui::new();
            workspace.catalog_state.sessions.replace(vec![Session {
                recovery_id: None,
                name: "needs-review".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            }]);
            let input = super::super::line_input::LineInput::with_history(
                Default::default(),
                workspace.platform.composer,
                window,
                cx,
            );
            input.insert("unfinished terminal input", window, cx);
            workspace.line_input = Some(input);
            let event = Event {
                id: "fixture".into(),
                unix_seconds: 1,
                kind: Kind::SessionAttention {
                    session: "needs-review".into(),
                    instance_id: "instance".into(),
                    reason: AttentionReason::Permission,
                },
            };
            for _ in 0..2 {
                workspace.notifications.reconcile_waits(
                    None,
                    Page {
                        active: vec![event.clone()],
                        recent: vec![event.clone()],
                        ..Page::default()
                    },
                    workspace.platform,
                );
            }
            workspace.notifications.open = true;
            workspace
        });
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(720.)));
        assert_eq!(
            view.read_with(cx, |gui, _| gui.notifications.history.len()),
            1
        );
        assert!(cx.debug_bounds("workspace-notification-center").is_some());
        let item = cx.debug_bounds("workspace-event-fixture").unwrap();
        cx.simulate_click(item.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("workspace-notification-center").is_some());
        assert_eq!(
            view.read_with(cx, |gui, _| gui
                .selection
                .as_ref()
                .unwrap()
                .instance
                .clone()),
            "instance"
        );
        assert_eq!(
            view.read_with(cx, |gui, _| gui.notifications.badge_count()),
            1
        );
        view.update_in(cx, |gui, window, cx| {
            assert!(gui.restore_notification_workspace(window, cx));
            assert!(gui.selection.is_none());
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"unfinished terminal input\r"
            );
            crate::platform::notifications::activate("fixture".into());
            gui.route_system_notification(window, cx);
            assert_eq!(
                gui.selection
                    .as_ref()
                    .map(|selection| selection.instance.as_str()),
                Some("instance")
            );

            gui.notifications
                .reconcile_waits(None, Page::default(), gui.platform);
            assert_eq!(gui.notifications.badge_count(), 0);
            assert!(gui.restore_notification_workspace(window, cx));
            gui.open_notification("fixture", window, cx);
            assert!(
                gui.selection.is_none(),
                "a resolved request cannot reopen a terminal"
            );
        });
    }
}

#[cfg(test)]
mod workspace_reply_tests {
    use super::*;
    use remuda_client_core::inbox::Selection;
    use serde_json::json;

    struct Mailboxes;
    impl Inbox for Mailboxes {
        fn supports(&self, _: &Selection) -> bool {
            true
        }
        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("legacy route used")
        }
        fn workspace_inbox(&self, operation: &WorkspaceInboxOp) -> io::Result<Response> {
            let WorkspaceInboxOp::ReplyEvents {
                cursors,
                only_sources: None,
            } = operation
            else {
                panic!("wrong workspace operation")
            };
            assert_eq!(cursors["a"].after_seq, Some(9));
            assert_eq!(cursors["a"].watched, ["one"]);
            assert_eq!(cursors["b"].watched, ["two"]);
            Ok(Response::Value(
                json!({"coverage":{"a":"ok","b":"deferred"}, "default_home":"a",
                    "pages":[{"source":"a","value":{"events":[],"after_seq":12,"resolved":["one"]}}]
                })
                .to_string(),
            ))
        }
    }

    #[test]
    fn composed_reply_poll_keeps_receipts_and_continuations_with_their_source() {
        let (sender, receiver) = mpsc::channel();
        assert!(poll_workspace_chat(
            &Mailboxes,
            &reply_cursors(
                &HashMap::from([("a".into(), 9)]),
                &HashSet::from([("a".into(), "one".into()), ("b".into(), "two".into())]),
            ),
            Vec::new(),
            &sender
        ));
        assert!(
            matches!(receiver.recv().unwrap(), Update::Mailboxes(sources) if sources.len() == 2)
        );
        assert!(
            matches!(receiver.recv().unwrap(), Update::MailContinuation(sources) if sources == ["b"])
        );
        assert!(
            matches!(receiver.recv().unwrap(), Update::Chat(source, page)
            if source.destination() == "a" && page.after_seq == 12 && page.resolved == ["one"])
        );
        assert!(receiver.try_recv().is_err());
    }
}

#[cfg(test)]
mod mixed_reply_poll_tests {
    use super::*;
    use remuda_client_core::inbox::Selection;
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mixed(Mutex<Vec<String>>);

    impl Inbox for Mixed {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("a ReplyEvents read requires a source");
        }

        fn request_at(&self, source: &str, op: InboxOp, id: Option<&str>) -> io::Result<Response> {
            self.0.lock().unwrap().push(source.to_owned());
            assert_eq!(source, "old");
            assert_eq!(id, None);
            assert!(matches!(
                op,
                InboxOp::ReplyEvents { after_seq: Some(7), watched } if watched == ["shared"]
            ));
            Ok(Response::Value(
                json!({"events": [], "after_seq": 8, "resolved": ["shared"]}).to_string(),
            ))
        }

        fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
            assert!(matches!(
                op, WorkspaceInboxOp::ReplyEvents { cursors, .. }
                    if cursors["old"].after_seq == Some(7) && cursors["current"].after_seq == Some(2)
            ));
            Ok(Response::Value(
                json!({"coverage":{"old":"legacy","current":"ok","slow":"deferred","denied":"denied"},
                    "default_home":"current",
                    "pages":[{"source":"current","value":{"events":[],"after_seq":3,"resolved":["shared"]}}]
                }).to_string(),
            ))
        }
    }

    #[test]
    fn mixed_reply_poll_keeps_modern_results_and_only_reads_the_legacy_source_directly() {
        let inbox = Mixed::default();
        let (sender, receiver) = mpsc::channel();
        assert!(poll_workspace_chat(
            &inbox,
            &reply_cursors(
                &HashMap::from([("old".into(), 7), ("current".into(), 2)]),
                &HashSet::from([
                    ("old".into(), "shared".into()),
                    ("current".into(), "shared".into()),
                ]),
            ),
            Vec::new(),
            &sender
        ));
        assert_eq!(*inbox.0.lock().unwrap(), ["old"]);
        assert!(matches!(receiver.recv().unwrap(), Update::Mailboxes(_)));
        assert!(
            matches!(receiver.recv().unwrap(), Update::MailContinuation(sources) if sources == ["slow"])
        );
        for (destination, sequence) in [("current", 3), ("old", 8)] {
            assert!(matches!(
                receiver.recv().unwrap(), Update::Chat(source, page)
                if source.destination() == destination && page.after_seq == sequence && page.resolved == ["shared"]
            ));
        }
        assert!(receiver.try_recv().is_err());
    }
}
