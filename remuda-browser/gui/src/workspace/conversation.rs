//! The conversation view of the current workspace selection.

pub(super) use remuda_client_core::inbox;
mod attachments;
mod diagram;
mod group;
mod history;
mod mentions;
mod message_body;
pub(super) mod overview;
mod presentation;
mod roster;
#[cfg(test)]
mod tests;

use super::{
    inbox_timestamp as timestamp,
    session_tree::{action_button, action_control},
    LocalGui, Selection,
};
use crate::{theme::theme, widgets::editing};
use gpui::{
    div, prelude::*, px, rgb, App, Context, Entity, FocusHandle, KeyBinding, Pixels, ScrollEvent,
    ScrollHandle, ScrollSource, SharedString, TouchPhase, Window,
};
use gpui_kit::{
    assets::IconName,
    base::{
        input::{Enter, TextareaState},
        Button, Popover, ScrollbarMode,
    },
};
use inbox::{ConversationSources, Inbox, InboxSource, Message, Page, Request, ScopedRequest};
use remuda_core::workspace::inbox::InboxOp;
use remuda_workspace_policy::{
    DraftController, DraftFacts, DraftSnapshot, DraftTarget, ReviewExit, ReviewPresentation,
    ReviewStart,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ThreadKey {
    mailbox: Option<String>,
    id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ThreadOrigin {
    Session(Selection),
    Archive,
    Overview,
}

#[derive(Clone)]
struct ReviewTarget {
    origin: ThreadOrigin,
    thread: ThreadKey,
    mailbox: String,
    message: String,
    uri: String,
}

struct PendingReview {
    wide: bool,
    origin_focus: Option<FocusHandle>,
    target: ReviewTarget,
    presentation: ReviewPresentation,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ConversationOwner {
    List(ThreadOrigin),
    Thread(ThreadKey),
    NewTopic(ThreadKey),
    NewChat,
}

impl ConversationOwner {
    fn is_new_conversation(&self) -> bool {
        matches!(self, Self::NewTopic(_) | Self::NewChat)
    }
}

pub(super) struct WorkspaceConversation {
    inbox: Option<Arc<dyn Inbox>>,
    activation: u64,
    reply_policy: remuda_workspace_policy::Policy,
    review_policy: remuda_workspace_policy::Policy,
    pending_review: Option<PendingReview>,
    displayed_review: Option<(u64, PendingReview)>,
    preference: Option<bool>,
    pub(super) modes: remuda_workspace_policy::ModeHistory,
    pub(super) policy_mode: Option<bool>,
    states: HashMap<ConversationOwner, Conversation>,
    open_threads: HashMap<ThreadOrigin, ThreadKey>,
    new_topic: Option<ThreadKey>,
    composing_chat: bool,
    pub(super) archive_visible: bool,
    threads_visible: bool,
    archive_from_threads: bool,
    mailbox_peers: Vec<String>,
    mailbox_revision: u64,
    mail_pending: bool,
    history_pending: bool,
    overview_history_pending: bool,
    replies: (Sender<ResultPage>, Receiver<ResultPage>),
    pub(super) controls: Option<FocusHandle>,
}

pub(super) struct AttentionReturn {
    preference: Option<bool>,
    policy_mode: Option<bool>,
    archive: bool,
    threads: bool,
    composing_chat: bool,
    overview_thread: Option<ThreadKey>,
}

struct ResultPage {
    owner: ConversationOwner,
    result: ConversationReply,
    started_at: Instant,
    mailbox_revision: Option<u64>,
}

struct ComposerKeymap;
impl gpui::Global for ComposerKeymap {}

#[derive(Clone)]
enum ConversationRequest {
    Mail(Request),
    NewThread(Request, InboxSource),
    NewChat(Request),
    ScopedMail(ScopedRequest),
    History(history::Read),
}

enum ConversationReply {
    Mail(
        Request,
        Option<Box<ScopedRequest>>,
        Result<inbox::Reply, inbox::Failure>,
    ),
    History(
        history::Read,
        Result<history::Batch, inbox::Failure>,
        bool,
        Option<String>,
    ),
    Sources(history::Sources, Option<history::Batch>),
}

struct ReadFailure {
    message: String,
    retry: ConversationRequest,
}

impl ReadFailure {
    fn is_history(&self) -> bool {
        matches!(self.retry, ConversationRequest::History(_))
    }
}

const PREPARATION_RETRY_INTERVAL: Duration = Duration::from_millis(600);
const PREPARATION_RETRY_WINDOW: Duration = Duration::from_secs(10);
const PREPARATION_EXPIRED: &str = "Thread preparation is taking longer than expected. Draft kept.";
const INBOX_RECEIPT_HOLD: Duration = Duration::from_secs(3);
const INBOX_RECEIPT_FADE: Duration = Duration::from_millis(600);

enum Notice {
    Status(String),
    SavedToInbox(Instant),
}

impl Notice {
    fn delivery(queued: bool) -> Self {
        if queued {
            Self::Status("Message queued for delivery".into())
        } else {
            Self::SavedToInbox(Instant::now())
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::Status(text) => text,
            Self::SavedToInbox(_) => "Saved to inbox",
        }
    }

    fn opacity_at(&self, now: Instant) -> f32 {
        match self {
            Self::Status(_) => 1.,
            Self::SavedToInbox(saved_at) => {
                let fade_elapsed = now
                    .saturating_duration_since(*saved_at)
                    .saturating_sub(INBOX_RECEIPT_HOLD);
                1. - (fade_elapsed.as_secs_f32() / INBOX_RECEIPT_FADE.as_secs_f32()).min(1.)
            }
        }
    }
}

struct PreparingSend {
    request: ScopedRequest,
    retry_at: Option<Instant>,
    deadline: Instant,
}

fn is_thread_preparation(error: &inbox::Failure) -> bool {
    let reason = error.message.lines().next().unwrap_or_default();
    !error.uncertain
        && reason.strip_prefix("runtime error: ").unwrap_or(reason)
            == "thread participation is being prepared; try again shortly"
}

fn preparation_retry_at(now: Instant, deadline: Instant) -> Option<Instant> {
    let retry_at = now + PREPARATION_RETRY_INTERVAL;
    (retry_at < deadline).then_some(retry_at)
}

struct Conversation {
    editor: Entity<TextareaState>,
    timeline: Timeline,
    row_focus: RefCell<HashMap<ThreadKey, FocusHandle>>,
    return_focus: Option<FocusHandle>,
    reply_to: Option<ReplyTo>,
    mentions: mentions::Draft,
    group: Option<group::Composition>,
    roster: roster::Participants,
    notice: Option<Notice>,
    unconfirmed: bool,
    pending_write: Option<ScopedRequest>,
    preparing_send: Option<PreparingSend>,
    attachments: Vec<attachments::Attachment>,
    attachment_pending: bool,
}

impl Conversation {
    fn resume_with(
        &self,
        controller: DraftController,
        message: &Message,
        selected: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let text = self.editor.read(cx).value();
        let snapshot = DraftSnapshot {
            target: DraftTarget::new(message),
            facts: self.draft_facts(message, cx),
            text: text.as_ref(),
        };
        if let Some(resume) = controller.decide(snapshot) {
            let value = self.editor.read(cx).value();
            let current = selected.then(|| DraftSnapshot {
                target: DraftTarget::new(message),
                facts: self.draft_facts(message, cx),
                text: value.as_ref(),
            });
            resume.apply(current, || {
                self.editor
                    .update(cx, |editor, cx| editor.focus(window, cx))
            });
        }
    }

    fn draft_facts(&self, m: &Message, cx: &App) -> DraftFacts {
        DraftFacts {
            binding: DraftTarget::new(m).binding(
                self.reply_to
                    .as_ref()
                    .map(|r| DraftTarget::new(&r.parent))
                    .as_ref(),
            ),
            has_text: !self.editor.read(cx).value().is_empty(),
            reply_capable: m.can_reply(),
            unconfirmed: self.unconfirmed,
            pending: self.pending_write.is_some() || self.preparing_send.is_some(),
            group: self.group.is_some(),
            attachments: !self.attachments.is_empty(),
            attachment_pending: self.attachment_pending,
        }
    }
}

struct ReplyTo {
    parent: Message,
    selected_recipient: Option<Selection>,
}

struct SentMessage {
    id: String,
    acknowledged_at: Instant,
}

#[derive(Clone)]
struct ThreadReadReceipt {
    request_started: Instant,
    acknowledged: HashSet<String>,
    remaining: Option<usize>,
}

struct Timeline {
    latest_history_started: Option<Instant>,
    confirmed_reads: Option<ThreadReadReceipt>,
    newest_first: bool,
    thread_id: Option<String>,
    group_reply_parent: Option<Message>,
    default_mailbox: Option<String>,
    source: Option<InboxSource>,
    sources: Option<history::Sources>,
    checked_routes: bool,
    route_unavailable: bool,
    scroll: ScrollHandle,
    page: Option<Page>,
    history: history::Cursor,
    anchor_extent: Rc<Cell<Option<Pixels>>>,
    next_older: Instant,
    opened: Option<Message>,
    read_failure: Option<ReadFailure>,
    latest_pull: Option<Pixels>,
    reveal_sent: Option<SentMessage>,
    notification_message: Option<String>,
    notification_route: Option<remuda_workspace_policy::NotificationRoute>,
    activated_at: Option<Instant>,
    notification_request: Option<ScopedRequest>,
    notification_scroll: Rc<Cell<bool>>,
    review_anchor: Option<(String, Rc<Cell<bool>>)>,
    next_refresh: Instant,
    next_recent_refresh: Instant,
}

impl WorkspaceConversation {
    pub(super) fn attention_return(&self) -> AttentionReturn {
        AttentionReturn {
            preference: self.preference,
            policy_mode: self.policy_mode,
            archive: self.archive_visible,
            threads: self.threads_visible,
            composing_chat: self.composing_chat,
            overview_thread: self.open_threads.get(&ThreadOrigin::Overview).cloned(),
        }
    }

    pub(super) fn restore_after_attention(&mut self, previous: AttentionReturn) {
        self.preference = previous.preference;
        self.policy_mode = previous.policy_mode;
        self.archive_visible = previous.archive;
        self.threads_visible = previous.threads;
        self.composing_chat = previous.composing_chat;
        match previous.overview_thread {
            Some(thread) => {
                self.open_threads.insert(ThreadOrigin::Overview, thread);
            }
            None => {
                self.open_threads.remove(&ThreadOrigin::Overview);
            }
        }
    }

    pub(super) fn unavailable() -> Self {
        Self {
            inbox: None,
            activation: 0,
            reply_policy: remuda_workspace_policy::Policy::from_variable(
                "REMUDA_BROWSER_REPLY_OPEN_LUA",
            ),
            review_policy: remuda_workspace_policy::Policy::from_variable(
                "REMUDA_BROWSER_REVIEW_LUA",
            ),
            pending_review: None,
            displayed_review: None,
            preference: None,
            modes: Default::default(),
            policy_mode: None,
            states: HashMap::new(),
            open_threads: HashMap::new(),
            new_topic: None,
            composing_chat: false,
            archive_visible: false,
            threads_visible: false,
            archive_from_threads: false,
            mailbox_peers: Vec::new(),
            mailbox_revision: 0,
            mail_pending: false,
            history_pending: false,
            overview_history_pending: false,
            replies: mpsc::channel(),
            controls: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_inbox(inbox: impl Inbox + 'static) -> Self {
        Self::with_client(Arc::new(inbox))
    }

    fn with_client(inbox: Arc<dyn Inbox>) -> Self {
        Self {
            inbox: Some(inbox),
            ..Self::unavailable()
        }
    }

    pub(super) fn supports(&self, selection: Option<&Selection>) -> bool {
        selection
            .zip(self.inbox.as_ref())
            .is_some_and(|(selection, inbox)| inbox.supports(selection))
    }

    pub(super) fn has_inbox(&self) -> bool {
        self.inbox.is_some()
    }

    fn is_visible(&self, selection: Option<&Selection>, compact: bool) -> bool {
        self.threads_visible
            || self.archive_visible
            || self.entry_mode(compact) && self.supports(selection)
    }

    pub(super) fn entry_mode(&self, compact: bool) -> bool {
        self.policy_mode.or(self.preference).unwrap_or(compact)
    }

    pub(super) fn threads_visible(&self) -> bool {
        self.threads_visible
    }

    pub(super) fn overview_thread_open(&self) -> bool {
        self.composing_chat || self.open_threads.contains_key(&ThreadOrigin::Overview)
    }

    pub(super) fn chat_draft_open(&self) -> bool {
        self.composing_chat
    }

    fn origin(&self, selection: Option<&Selection>) -> Option<ThreadOrigin> {
        if self.threads_visible {
            Some(ThreadOrigin::Overview)
        } else if self.archive_visible {
            Some(ThreadOrigin::Archive)
        } else {
            selection.cloned().map(ThreadOrigin::Session)
        }
    }

    fn active_owner(&self, origin: &ThreadOrigin) -> ConversationOwner {
        self.open_threads.get(origin).cloned().map_or_else(
            || ConversationOwner::List(origin.clone()),
            ConversationOwner::Thread,
        )
    }

    fn visible_owner(&self, origin: &ThreadOrigin) -> ConversationOwner {
        if *origin == ThreadOrigin::Overview && self.composing_chat {
            return ConversationOwner::NewChat;
        }
        match self.active_owner(origin) {
            ConversationOwner::Thread(key) if self.new_topic.as_ref() == Some(&key) => {
                ConversationOwner::NewTopic(key)
            }
            owner => owner,
        }
    }

    fn origin_state(&self, origin: &ThreadOrigin) -> Option<&Conversation> {
        self.states.get(&ConversationOwner::List(origin.clone()))
    }

    fn show_thread(
        &mut self,
        origin: ThreadOrigin,
        id: String,
        source: Option<InboxSource>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let mailbox = source
            .as_ref()
            .map(|source| source.destination().to_owned())
            .or_else(|| self.origin_state(&origin)?.timeline.default_mailbox.clone());
        let key = ThreadKey { mailbox, id };
        if self.open_threads.get(&origin) == Some(&key) {
            if let Some(state) = self.states.get_mut(&ConversationOwner::Thread(key)) {
                if state.timeline.source.is_none() {
                    state.timeline.source = source;
                }
            }
            return false;
        }
        let group_parent = self
            .origin_state(&origin)
            .and_then(|state| state.timeline.page.as_ref())
            .and_then(|page| {
                group::reply_parent(&page.topics, &page.messages, None, &key.id, source.as_ref())
            })
            .cloned();
        let state = self
            .states
            .entry(ConversationOwner::Thread(key.clone()))
            .or_insert_with(|| {
                let mut state = Conversation::new(window, cx);
                state.timeline.thread_id = Some(key.id.clone());
                state.timeline.default_mailbox = key.mailbox.clone();
                state
            });
        // A stable route survives entry from a list served by the default inbox.
        if state.timeline.source.is_none() {
            state.timeline.source = source;
        }
        if state.timeline.group_reply_parent.is_none() {
            state.timeline.group_reply_parent = group_parent;
        }
        self.open_threads.insert(origin, key);
        true
    }

    fn dispatch(
        &mut self,
        owner: ConversationOwner,
        selection: Option<&Selection>,
        request: ConversationRequest,
    ) {
        let Some(timeline) = self.states.get_mut(&owner).map(|state| &mut state.timeline) else {
            return;
        };
        let overview_history = owner == ConversationOwner::List(ThreadOrigin::Overview)
            && matches!(request, ConversationRequest::History(_));
        let pending = match &request {
            ConversationRequest::History(_) if overview_history => {
                &mut self.overview_history_pending
            }
            ConversationRequest::History(_) => &mut self.history_pending,
            _ => &mut self.mail_pending,
        };
        if *pending {
            return;
        }
        let Some(inbox) = self
            .inbox
            .as_ref()
            .filter(|inbox| selection.is_none_or(|selection| inbox.supports(selection)))
        else {
            return;
        };
        let inbox = inbox.clone();
        *pending = true;
        if matches!(&request, ConversationRequest::History(read) if read.is_refresh_recent()) {
            timeline.next_recent_refresh = Instant::now() + Duration::from_secs(16);
        }
        let thread = timeline.thread_id.clone();
        let source = timeline.source.clone();
        let sources = timeline.sources.clone();
        let discover = thread.is_none() && !timeline.checked_routes;
        let mailbox_peers = (discover && overview_history).then(|| self.mailbox_peers.clone());
        let mailbox_revision = overview_history.then_some(self.mailbox_revision);
        let default = timeline.default_mailbox.clone();
        let selection = selection.cloned();
        let reply = self.replies.0.clone();
        let started_at = Instant::now();
        std::thread::spawn(move || {
            let result = match request {
                ConversationRequest::Mail(request) => {
                    let result = match &selection {
                        Some(selection) => request.execute(&*inbox, selection),
                        None => request.execute_archive(&*inbox),
                    };
                    ConversationReply::Mail(request, None, result)
                }
                ConversationRequest::NewThread(request, observed) => {
                    let prepared = selection
                        .as_ref()
                        .ok_or_else(|| inbox::Failure {
                            message: "Choose a session to send a message.".into(),
                            uncertain: false,
                        })
                        .and_then(|selection| {
                            request
                                .clone()
                                .prepare_new_thread(&*inbox, selection, &observed)
                        });
                    match prepared {
                        Ok(scoped) => {
                            let result = scoped.execute(&*inbox);
                            ConversationReply::Mail(request, Some(Box::new(scoped)), result)
                        }
                        Err(error) => ConversationReply::Mail(request, None, Err(error)),
                    }
                }
                ConversationRequest::NewChat(request) => {
                    match request.clone().prepare_chat(&*inbox) {
                        Ok(scoped) => {
                            let result = scoped.execute(&*inbox);
                            ConversationReply::Mail(request, Some(Box::new(scoped)), result)
                        }
                        Err(error) => ConversationReply::Mail(request, None, Err(error)),
                    }
                }
                ConversationRequest::ScopedMail(mut request) => {
                    let result = request
                        .submit_gui_removal(&*inbox)
                        .or_else(|| request.submit_explicit_reply(&*inbox))
                        .unwrap_or_else(|| request.submit_forward(&*inbox, true));
                    ConversationReply::Mail(
                        request.request().clone(),
                        Some(Box::new(request)),
                        result,
                    )
                }
                ConversationRequest::History(request) => {
                    let request = if mailbox_peers.is_some() {
                        history::Read::recent()
                    } else {
                        request
                    };
                    let workspace = overview_history.then(|| {
                        history::Sources::fetch_workspace(
                            if discover { None } else { sources.clone() },
                            request,
                            &*inbox,
                            None,
                        )
                    });
                    match workspace {
                        Some(Ok((sources, batch))) => ConversationReply::Sources(sources, batch),
                        Some(Err(error)) if error.kind() != std::io::ErrorKind::Unsupported => {
                            ConversationReply::History(
                                request,
                                Err(inbox::Failure {
                                    message: error.to_string(),
                                    uncertain: false,
                                }),
                                true,
                                default,
                            )
                        }
                        _ => {
                            let discovery =
                                match (selection.as_ref().filter(|_| discover), mailbox_peers) {
                                    (Some(selection), _) => {
                                        ConversationSources::discover_session_history(
                                            &*inbox, selection,
                                        )
                                        .map(
                                            |(sources, default)| {
                                                (sources.map(history::Sources::new), default)
                                            },
                                        )
                                    }
                                    (None, Some(peers)) => {
                                        ConversationSources::discover_mailboxes(&*inbox, &peers)
                                            .map(|sources| {
                                                (
                                                    sources.map(history::Sources::new),
                                                    default.clone(),
                                                )
                                            })
                                    }
                                    (None, None) => Ok((sources, default.clone())),
                                };
                            let discovery = match discovery {
                                Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                                    Ok((None, default))
                                }
                                result => result,
                            };
                            match discovery {
                                Err(error) => ConversationReply::History(
                                    request,
                                    Err(inbox::Failure {
                                        message: error.to_string(),
                                        uncertain: false,
                                    }),
                                    true,
                                    None,
                                ),
                                Ok((Some(mut sources), default)) => {
                                    let composed = selection.as_ref().map(|selection| {
                                        history::Sources::fetch_workspace(
                                            Some(sources.clone()),
                                            request,
                                            &*inbox,
                                            Some(selection),
                                        )
                                    });
                                    match composed {
                                        Some(Ok((sources, batch))) => {
                                            ConversationReply::Sources(sources, batch)
                                        }
                                        Some(Err(error))
                                            if error.kind() != std::io::ErrorKind::Unsupported =>
                                        {
                                            ConversationReply::History(
                                                request,
                                                Err(inbox::Failure {
                                                    message: error.to_string(),
                                                    uncertain: false,
                                                }),
                                                false,
                                                default,
                                            )
                                        }
                                        _ => {
                                            let batch =
                                                sources.fetch(request, &*inbox, selection.as_ref());
                                            ConversationReply::Sources(sources, batch)
                                        }
                                    }
                                }
                                Ok((None, default)) => ConversationReply::History(
                                    request,
                                    request.execute_at(
                                        &*inbox,
                                        selection.as_ref(),
                                        thread.as_deref(),
                                        source.as_ref(),
                                    ),
                                    false,
                                    default,
                                ),
                            }
                        }
                    }
                }
            };
            let _ = reply.send(ResultPage {
                owner,
                result,
                started_at,
                mailbox_revision,
            });
        });
    }

    fn update_list_reads(&mut self, key: &ThreadKey, receipt: &ThreadReadReceipt) -> bool {
        let mut changed = false;
        for (owner, state) in &mut self.states {
            if !matches!(owner, ConversationOwner::List(_)) {
                continue;
            }
            let timeline = &mut state.timeline;
            let default = timeline.default_mailbox.as_deref();
            let Some(page) = &mut timeline.page else {
                continue;
            };
            let projected_after_request = timeline
                .latest_history_started
                .is_some_and(|started| started > receipt.request_started);
            let remaining = receipt.remaining.filter(|_| !projected_after_request);
            let mark_read = |message: &Message| {
                !message.is_read
                    && (remaining == Some(0) || receipt.acknowledged.contains(&message.message_id))
            };
            let mut updated = 0usize;
            for message in &mut page.messages {
                if message.thread_id == key.id
                    && message.storage_node().or(default) == key.mailbox.as_deref()
                    && mark_read(message)
                {
                    message.is_read = true;
                    updated += 1;
                }
            }
            for summary in &mut page.topics {
                if summary.thread_id != key.id
                    || summary.storage_node().or(default) != key.mailbox.as_deref()
                {
                    continue;
                }
                let root = summary.root.as_mut().filter(|message| mark_read(message));
                let root_updated = root.is_some();
                if let Some(root) = root {
                    root.is_read = true;
                }
                let unread = remaining.or_else(|| {
                    summary
                        .unread_count
                        .map(|count| count.saturating_sub(updated.max(usize::from(root_updated))))
                });
                changed |= unread != summary.unread_count || root_updated;
                summary.unread_count = unread;
            }
            changed |= updated > 0;
        }
        changed
    }

    fn tick(
        &mut self,
        selection: Option<&Selection>,
        visible: bool,
        overview_docked: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let origin = self.origin(selection).filter(|_| visible);
        let active = origin.as_ref().map(|origin| self.active_owner(origin));
        let mut changed = false;
        while let Ok(response) = self.replies.1.try_recv() {
            match &response.result {
                ConversationReply::Mail(..) => {
                    self.mail_pending = false;
                    changed |= visible;
                }
                ConversationReply::History(..) | ConversationReply::Sources(..) => {
                    if response.owner == ConversationOwner::List(ThreadOrigin::Overview) {
                        self.overview_history_pending = false;
                    } else {
                        self.history_pending = false;
                    }
                }
            }
            // A completed request against the old catalog cannot validate the new routes.
            if response
                .mailbox_revision
                .is_some_and(|revision| revision != self.mailbox_revision)
            {
                continue;
            }
            let read_back = match (&response.owner, &response.result) {
                (ConversationOwner::Thread(key), ConversationReply::History(_, Ok(batch), ..)) => {
                    Some((
                        key.clone(),
                        ThreadReadReceipt {
                            request_started: response.started_at,
                            acknowledged: batch
                                .messages
                                .iter()
                                .filter(|message| {
                                    message.is_read
                                        && message.receipt_of.is_none()
                                        && message.from.kind.as_deref() != Some("operator")
                                })
                                .map(|message| message.message_id.clone())
                                .collect(),
                            remaining: batch.thread_unread_count,
                        },
                    ))
                }
                (
                    ConversationOwner::Thread(key),
                    ConversationReply::Mail(_, _, Ok(inbox::Reply::Opened(message))),
                ) if message.is_read => Some((
                    key.clone(),
                    ThreadReadReceipt {
                        request_started: response.started_at,
                        acknowledged: HashSet::from([message.message_id.clone()]),
                        remaining: None,
                    },
                )),
                _ => None,
            };
            let refresh_after = matches!(
                (&response.owner, &response.result),
                (
                    ConversationOwner::List(_),
                    ConversationReply::History(_, Ok(_), ..)
                        | ConversationReply::Sources(_, Some(_))
                )
            )
            .then_some(response.started_at);
            if response.owner.is_new_conversation()
                && matches!(
                    &response.result,
                    ConversationReply::Mail(_, _, Ok(inbox::Reply::Sent { .. }))
                )
            {
                let now = Instant::now();
                for (owner, state) in &mut self.states {
                    if matches!(owner, ConversationOwner::List(_)) {
                        state.timeline.next_refresh = now;
                        state.timeline.next_recent_refresh = now;
                    }
                }
            }
            if let (
                ConversationOwner::NewChat,
                ConversationReply::Mail(
                    _,
                    Some(scoped),
                    Ok(inbox::Reply::Sent { message_id, queued }),
                ),
            ) = (&response.owner, &response.result)
            {
                self.states.remove(&ConversationOwner::NewChat);
                if std::mem::take(&mut self.composing_chat) {
                    if origin == Some(ThreadOrigin::Overview) {
                        window.dismiss_virtual_keyboard();
                    }
                    self.show_thread(
                        ThreadOrigin::Overview,
                        message_id.clone(),
                        Some(scoped.source().clone()),
                        window,
                        cx,
                    );
                    let owner = self.active_owner(&ThreadOrigin::Overview);
                    if let Some(state) = self.states.get_mut(&owner) {
                        state.notice = Some(Notice::delivery(*queued));
                    }
                }
            }
            if let Some(conversation) = self.states.get_mut(&response.owner) {
                let selected = active.as_ref() == Some(&response.owner);
                if let ConversationReply::Mail(
                    Request::Open(id),
                    _,
                    Ok(inbox::Reply::Opened(message)),
                ) = &response.result
                {
                    let timeline = &mut conversation.timeline;
                    if timeline.notification_message.as_ref() == Some(id)
                        && id == &message.message_id
                        && timeline.thread_id.as_ref() == Some(&message.thread_id)
                        && timeline.source.as_ref().map(InboxSource::destination)
                            == message.storage_node()
                        && timeline
                            .activated_at
                            .is_some_and(|at| at <= response.started_at)
                    {
                        timeline.activated_at = None;
                        if let Some(controller) = conversation
                            .timeline
                            .notification_route
                            .as_ref()
                            .and_then(|r| r.draft_controller())
                        {
                            conversation.resume_with(controller, message, selected, window, cx);
                        } else {
                            let safe = selected
                                && message.can_reply()
                                && !conversation.unconfirmed
                                && conversation.pending_write.is_none()
                                && conversation.preparing_send.is_none()
                                && conversation.group.is_none()
                                && conversation.attachments.is_empty()
                                && !conversation.attachment_pending
                                && conversation.reply_to.is_none()
                                && conversation.editor.read(cx).value().is_empty();
                            if conversation
                                .timeline
                                .notification_route
                                .as_ref()
                                .is_some_and(|route| {
                                    route.loaded(safe, Some(conversation.draft_facts(message, cx)))
                                })
                            {
                                conversation.reply_to = Some(ReplyTo {
                                    parent: *message.clone(),
                                    selected_recipient: None,
                                });
                                conversation
                                    .editor
                                    .update(cx, |editor, cx| editor.focus(window, cx));
                            }
                        }
                    }
                }
                let affects_badge =
                    response.owner == ConversationOwner::List(ThreadOrigin::Overview);
                changed |=
                    conversation.complete(response, window, cx) && (selected || affects_badge);
                if let Some((_, receipt)) = &read_back {
                    if receipt.remaining.is_some() {
                        conversation.timeline.confirmed_reads = Some(receipt.clone());
                    }
                }
            }
            if let Some((key, receipt)) = read_back.filter(|(_, receipt)| {
                receipt.remaining.is_some() || !receipt.acknowledged.is_empty()
            }) {
                changed |= self.update_list_reads(&key, &receipt);
            }
            if let Some(started) = refresh_after {
                // A list request that was already running when the thread was
                // read can return the previous unread projection.
                let receipts: Vec<_> = self
                    .states
                    .iter()
                    .filter_map(|(owner, state)| {
                        let ConversationOwner::Thread(key) = owner else {
                            return None;
                        };
                        let receipt = state.timeline.confirmed_reads.as_ref()?;
                        (receipt.request_started >= started).then(|| (key.clone(), receipt.clone()))
                    })
                    .collect();
                for (key, receipt) in receipts {
                    changed |= self.update_list_reads(&key, &receipt);
                }
            }
        }
        let overview = ConversationOwner::List(ThreadOrigin::Overview);
        let overview_in_background = active.as_ref() != Some(&overview);
        if let (Some(origin), Some(owner)) = (origin, active) {
            changed |= !self.states.contains_key(&owner);
            let state = self.states.entry(owner.clone()).or_insert_with(|| {
                let mut state = Conversation::new(window, cx);
                state.timeline.newest_first =
                    owner == ConversationOwner::List(ThreadOrigin::Overview);
                state
            });
            let now = Instant::now();
            changed |= state.poll_notice(now);
            let (prepared, expired) = if self.mail_pending {
                (None, false)
            } else {
                state.poll_preparing_send(now)
            };
            changed |= expired;
            let notification_open = (!self.mail_pending && prepared.is_none())
                .then(|| state.timeline.notification_request.take())
                .flatten();
            let roster = (!self.mail_pending
                && notification_open.is_none()
                && state.preparing_send.is_none())
            .then(|| roster::refresh_request(state))
            .flatten();
            let history = state.timeline.poll();
            let selection = match &origin {
                ThreadOrigin::Session(selection) => Some(selection),
                ThreadOrigin::Archive | ThreadOrigin::Overview => None,
            };
            if let Some(request) = prepared.or(notification_open).or(roster) {
                self.dispatch(
                    owner.clone(),
                    selection,
                    ConversationRequest::ScopedMail(request),
                );
            }
            if let Some(request) = history {
                self.dispatch(owner, selection, ConversationRequest::History(request));
            }
        }
        if overview_in_background {
            if let Some(state) = self.states.get(&overview) {
                let timeline = &state.timeline;
                let request = if overview_docked {
                    timeline.poll()
                } else {
                    let pause = if self.threads_visible {
                        Duration::ZERO
                    } else {
                        Duration::from_secs(8)
                    };
                    (Instant::now() >= timeline.next_refresh + pause)
                        .then(|| timeline.read_latest())
                };
                if let Some(request) = request {
                    self.dispatch(overview, None, ConversationRequest::History(request));
                }
            }
        }
        changed
    }
}

impl Conversation {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        crate::widgets::init_kit(cx);
        if !cx.has_global::<ComposerKeymap>() {
            cx.bind_keys([KeyBinding::new(
                "ctrl-enter",
                Enter {
                    secondary: true,
                    shift: false,
                },
                Some("ConversationComposer > Input"),
            )]);
            cx.set_global(ComposerKeymap);
        }
        Self {
            editor: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(1, 2)
                    .placeholder("Write a message")
                    .submit_on_enter(true)
                    .input_action(gpui::TextInputAction::Send)
            }),
            timeline: Timeline::new(None),
            row_focus: RefCell::new(HashMap::new()),
            return_focus: None,
            reply_to: None,
            mentions: mentions::Draft::default(),
            group: None,
            roster: roster::Participants::default(),
            notice: None,
            unconfirmed: false,
            pending_write: None,
            preparing_send: None,
            attachments: Vec::new(),
            attachment_pending: false,
        }
    }

    fn reply_context(&self, cx: &App) -> Option<(&Message, Option<&Selection>)> {
        self.mentions
            .replies(self.editor.read(cx))
            .next()
            .or(self.reply_to.as_ref())
            .map(|reply| (&reply.parent, reply.selected_recipient.as_ref()))
    }

    fn clear_reply(&mut self, cx: &mut App) {
        self.reply_to = None;
        self.mentions.clear(&self.editor, cx);
    }

    fn poll_notice(&mut self, now: Instant) -> bool {
        let Some(notice @ Notice::SavedToInbox(_)) = &self.notice else {
            return false;
        };
        let opacity = notice.opacity_at(now);
        if opacity == 0. {
            self.notice = None;
        }
        opacity < 1.
    }

    fn poll_preparing_send(&mut self, now: Instant) -> (Option<ScopedRequest>, bool) {
        let Some(preparing) = self.preparing_send.as_mut() else {
            return (None, false);
        };
        if now >= preparing.deadline {
            self.preparing_send = None;
            self.notice = Some(Notice::Status(PREPARATION_EXPIRED.into()));
            return (None, true);
        }
        if preparing.retry_at.is_some_and(|due| now >= due) {
            preparing.retry_at = None;
            return (Some(preparing.request.clone()), false);
        }
        (None, false)
    }

    fn complete(&mut self, response: ResultPage, window: &mut Window, cx: &mut App) -> bool {
        let new_topic = response.owner.is_new_conversation();
        let (request, scoped, result) = match response.result {
            ConversationReply::Mail(request, scoped, result) => {
                (request, scoped.map(|request| *request), result)
            }
            ConversationReply::History(request, result, route_unavailable, default_mailbox) => {
                self.timeline.default_mailbox = default_mailbox;
                let route_changed = self.timeline.route_unavailable != route_unavailable;
                self.timeline.checked_routes = !route_unavailable;
                self.timeline.route_unavailable = route_unavailable;
                return match result {
                    Ok(batch) => {
                        let recovered = self
                            .timeline
                            .read_failure
                            .as_ref()
                            .is_some_and(ReadFailure::is_history);
                        if recovered {
                            self.timeline.read_failure = None;
                        }
                        self.timeline.accept_history(batch, response.started_at)
                            || recovered
                            || route_changed
                    }
                    Err(error) => {
                        self.timeline.next_refresh = Instant::now() + Duration::from_secs(4);
                        self.timeline.next_older = self.timeline.next_refresh;
                        let changed = self
                            .timeline
                            .read_failure
                            .as_ref()
                            .is_none_or(|failure| failure.message != error.message);
                        self.timeline.read_failure = Some(ReadFailure {
                            message: error.message,
                            retry: ConversationRequest::History(request),
                        });
                        changed || route_changed
                    }
                };
            }
            ConversationReply::Sources(sources, batch) => {
                let mut changed = !self.timeline.checked_routes || self.timeline.route_unavailable;
                self.timeline.checked_routes = true;
                self.timeline.route_unavailable = false;
                let failure = sources.failure_status();
                self.timeline.sources = Some(sources);
                if let Some(batch) = batch {
                    changed |= self.timeline.accept_history(batch, response.started_at);
                } else {
                    self.timeline.next_refresh = Instant::now() + Duration::from_secs(4);
                    self.timeline.next_older = self.timeline.next_refresh;
                }
                if self
                    .timeline
                    .read_failure
                    .as_ref()
                    .is_none_or(ReadFailure::is_history)
                {
                    changed |= self
                        .timeline
                        .read_failure
                        .as_ref()
                        .map(|error| &error.message)
                        != failure.as_ref();
                    self.timeline.read_failure = failure.map(|message| ReadFailure {
                        message,
                        retry: ConversationRequest::History(history::Read::recent()),
                    });
                }
                return changed;
            }
        };
        if matches!(
            request,
            Request::Group(
                InboxOp::ThreadSend { .. }
                    | InboxOp::ThreadAdmit { .. }
                    | InboxOp::ReplyMany { .. }
            )
        ) {
            let preparing = self.preparing_send.take();
            if let (Err(error), Some(scoped)) = (&result, scoped.as_ref()) {
                if !self.unconfirmed && is_thread_preparation(error) {
                    let deadline = preparing.map_or(
                        response.started_at + PREPARATION_RETRY_WINDOW,
                        |preparing| preparing.deadline,
                    );
                    if let Some(retry_at) = preparation_retry_at(Instant::now(), deadline) {
                        self.preparing_send = Some(PreparingSend {
                            request: scoped.clone(),
                            retry_at: Some(retry_at),
                            deadline,
                        });
                        self.notice = Some(Notice::Status("Preparing thread participants…".into()));
                    } else {
                        self.notice = Some(Notice::Status(PREPARATION_EXPIRED.into()));
                    }
                    return true;
                }
            }
        }
        match result {
            Ok(inbox::Reply::Page(_)) => return false,
            Ok(inbox::Reply::ParticipantRemoved) => {
                self.pending_write = None;
                self.unconfirmed = false;
                self.roster.removal_saved();
                self.notice = Some(Notice::Status("Participant removed".into()));
            }
            Ok(inbox::Reply::ThreadRoster(roster)) => {
                if request.is_write() {
                    self.pending_write = None;
                    self.unconfirmed = false;
                    self.notice = None;
                }
                self.roster.accept(roster);
            }
            Ok(inbox::Reply::Opened(message)) => {
                if self.timeline.read_failure.as_ref().is_some_and(|failure| {
                    matches!(
                        &failure.retry,
                        ConversationRequest::Mail(_) | ConversationRequest::ScopedMail(_)
                    )
                }) {
                    self.timeline.read_failure = None;
                }
                if let Some(row) = self.timeline.page.as_mut().and_then(|page| {
                    page.messages
                        .iter_mut()
                        .find(|row| row.same_message(&message))
                }) {
                    row.is_read = message.is_read;
                }
                if self.timeline.notification_message.as_deref() == Some(&message.message_id)
                    && self.timeline.thread_id.as_deref() == Some(&message.thread_id)
                {
                    self.timeline.insert_notification_message(&message);
                }
                self.timeline.opened = Some(*message);
            }
            Ok(inbox::Reply::Sent { message_id, queued }) => {
                self.pending_write = None;
                self.unconfirmed = false;
                if let Some(text) = request.sent_text() {
                    let cleared = self.editor.update(cx, |editor, cx| {
                        if attachments::message_text(editor.value().as_ref(), &self.attachments)
                            == text
                            && !editor.is_composing()
                        {
                            editor.set_value("", window, cx);
                            self.attachments.clear();
                            return true;
                        }
                        false
                    });
                    if cleared {
                        self.mentions.clear(&self.editor, cx);
                    }
                }
                self.reply_to = None;
                self.group = None;
                if matches!(
                    request,
                    Request::Group(InboxOp::ThreadSend { .. } | InboxOp::ThreadAdmit { .. })
                ) {
                    self.roster.refresh = true;
                }
                self.notice = Some(Notice::delivery(queued));
                if !new_topic {
                    let now = Instant::now();
                    self.timeline.reveal_sent = Some(SentMessage {
                        id: message_id,
                        acknowledged_at: now,
                    });
                    self.timeline.next_refresh = now;
                }
            }
            Err(error) if matches!(request, Request::Group(InboxOp::ThreadRoster { .. })) => {
                self.roster.fail(error);
            }
            Err(error) if request.is_write() => {
                let rejected_removal =
                    matches!(request, Request::Group(InboxOp::ThreadRemove { .. }))
                        && !error.uncertain;
                if !self.unconfirmed || rejected_removal {
                    self.notice = Some(Notice::Status(error.message));
                }
                self.unconfirmed |= error.uncertain;
                if error.uncertain {
                    self.pending_write = scoped;
                } else if rejected_removal {
                    self.pending_write = None;
                    self.unconfirmed = false;
                    self.roster.refresh = true;
                }
            }
            Err(error) => {
                self.timeline.read_failure = Some(ReadFailure {
                    message: error.message,
                    retry: scoped.map_or(
                        ConversationRequest::Mail(request),
                        ConversationRequest::ScopedMail,
                    ),
                });
            }
        }
        true
    }
}

impl Timeline {
    fn new(thread_id: Option<String>) -> Self {
        Self {
            latest_history_started: None,
            confirmed_reads: None,
            newest_first: false,
            thread_id,
            group_reply_parent: None,
            default_mailbox: None,
            source: None,
            sources: None,
            checked_routes: false,
            route_unavailable: false,
            scroll: ScrollHandle::new(),
            page: None,
            history: history::Cursor::Unloaded,
            anchor_extent: Rc::new(Cell::new(None)),
            next_older: Instant::now(),
            opened: None,
            read_failure: None,
            latest_pull: None,
            reveal_sent: None,
            notification_message: None,
            notification_route: None,
            activated_at: None,
            notification_request: None,
            notification_scroll: Rc::new(Cell::new(false)),
            review_anchor: None,
            next_refresh: Instant::now(),
            next_recent_refresh: Instant::now() + Duration::from_secs(16),
        }
    }

    fn reveal_review_message(&mut self, id: String) {
        self.review_anchor = Some((id, Rc::new(Cell::new(true))));
    }

    fn insert_notification_message(&mut self, message: &Message) {
        let page = self.page.get_or_insert_with(|| Page {
            messages: Vec::new(),
            topics: Vec::new(),
            next_after_seq: None,
            previous_before_seq: None,
            newest_seq: None,
            thread_unread_count: None,
        });
        if !page.messages.iter().any(|row| row.same_message(message)) {
            let index = page.messages.partition_point(|row| {
                (row.created_at.as_str(), row.message_id.as_str())
                    <= (message.created_at.as_str(), message.message_id.as_str())
            });
            page.messages.insert(index, message.clone());
        }
        self.notification_scroll.set(true);
    }

    fn poll(&self) -> Option<history::Read> {
        let now = Instant::now();
        let has_older = self
            .sources
            .as_ref()
            .map_or_else(|| self.history.has_older(), history::Sources::has_older);
        let distance_to_older = if self.newest_first {
            self.scroll.max_offset().y + self.scroll.offset().y
        } else {
            -self.scroll.offset().y
        };
        let near_older = has_older
            && self.scroll.bounds().size.height > px(0.)
            && distance_to_older < px(24.)
            && now >= self.next_older;
        // Locate a just-sent message before fetching older history.
        if near_older && self.reveal_sent.is_none() {
            return Some(self.read_history(true));
        }
        (now >= self.next_refresh).then(|| self.read_latest())
    }

    fn read_latest(&self) -> history::Read {
        if self.newest_first && self.checked_routes && Instant::now() >= self.next_recent_refresh {
            let recent = self.sources.as_ref().map_or_else(
                || self.history.refresh_recent(),
                history::Sources::refresh_recent,
            );
            if let Some(recent) = recent {
                return recent;
            }
        }
        self.read_history(false)
    }

    fn read_history(&self, near_top: bool) -> history::Read {
        self.sources.as_ref().map_or_else(
            || self.history.read(near_top),
            |sources| sources.read(near_top),
        )
    }

    fn pull_for_latest(&mut self, event: &ScrollEvent, line_height: Pixels) -> bool {
        if event.source != ScrollSource::Touch {
            return false;
        }
        let upward = -event.delta.pixel_delta(line_height).y;
        match event.touch_phase {
            TouchPhase::Started => {
                let distance_to_end =
                    (self.scroll.max_offset().y + self.scroll.offset().y).max(px(0.));
                self.latest_pull = (self.page.is_some()
                    && self.scroll.bounds().contains(&event.position)
                    && distance_to_end <= px(24.)
                    && upward >= px(0.))
                .then_some(upward - distance_to_end);
                false
            }
            TouchPhase::Moved => {
                if let Some(distance) = &mut self.latest_pull {
                    *distance += upward;
                }
                false
            }
            TouchPhase::Ended => self
                .latest_pull
                .take()
                .is_some_and(|distance| distance + upward >= px(56.)),
            TouchPhase::Cancelled => {
                self.latest_pull = None;
                false
            }
        }
    }

    fn accept_history(&mut self, batch: history::Batch, started_at: Instant) -> bool {
        self.latest_history_started = Some(started_at);
        let changed = self.accept(batch);
        // History requested before acknowledgment may not contain the sent message.
        if self
            .reveal_sent
            .as_ref()
            .is_some_and(|sent| sent.acknowledged_at > started_at)
        {
            self.next_refresh = Instant::now();
        }
        changed
    }

    fn accept(&mut self, mut batch: history::Batch) -> bool {
        use history::Direction;
        let now = Instant::now();
        self.next_older = now + Duration::from_millis(120);
        let follow = self.scroll.max_offset().y + self.scroll.offset().y < px(24.);
        let more_newer = if self.sources.is_some() {
            batch.more_newer()
        } else {
            self.history.accept(&mut batch)
        };
        self.next_refresh = if more_newer {
            now
        } else {
            now + Duration::from_secs(4)
        };
        let mut changed = self.page.is_none();
        if let Some(thread) = self.thread_id.as_deref() {
            let parent = group::reply_parent(
                &batch.topics,
                &batch.messages,
                self.group_reply_parent.as_ref(),
                thread,
                self.source.as_ref(),
            );
            if parent != self.group_reply_parent.as_ref() {
                self.group_reply_parent = parent.cloned();
                changed = true;
            }
        }
        let page = self.page.get_or_insert_with(|| Page {
            messages: Vec::new(),
            topics: Vec::new(),
            next_after_seq: None,
            previous_before_seq: None,
            newest_seq: None,
            thread_unread_count: None,
        });
        if self.sources.is_some() {
            // A provisional read before discovery can only identify the
            // default mailbox. Replace those rows with scoped results.
            let prior_len = (page.messages.len(), page.topics.len());
            page.messages.retain(|message| message.source.is_some());
            page.topics.retain(|topic| topic.source.is_some());
            changed |= prior_len != (page.messages.len(), page.topics.len());
        }
        for topic in batch.topics {
            if let Some(current) = page.topics.iter_mut().find(|current| {
                current.thread_id == topic.thread_id
                    && current.storage_node() == topic.storage_node()
            }) {
                changed |= *current != topic;
                *current = topic;
            } else {
                page.topics.push(topic);
                changed = true;
            }
        }
        let mut known: HashMap<_, _> = page
            .messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                (
                    (
                        message.storage_node().map(str::to_owned),
                        message.message_id.clone(),
                    ),
                    index,
                )
            })
            .collect();
        let mut added_messages = Vec::new();
        for message in batch.messages {
            let key = (
                message.storage_node().map(str::to_owned),
                message.message_id.clone(),
            );
            if let Some(&index) = known.get(&key) {
                if let Some(previous) = page.messages.get_mut(index) {
                    changed |= *previous != message;
                    *previous = message;
                }
            } else {
                known.insert(key, page.messages.len() + added_messages.len());
                added_messages.push(message);
            }
        }
        let added = !added_messages.is_empty();
        match batch.direction {
            Direction::Older if added => {
                if !self.newest_first {
                    self.anchor_extent.set(Some(self.scroll.max_offset().y));
                }
                page.messages.splice(..0, added_messages);
            }
            _ => page.messages.extend(added_messages),
        }
        if self.sources.is_some() || self.newest_first {
            page.messages.sort_by(|left, right| {
                (
                    left.created_at.as_str(),
                    left.storage_node(),
                    left.message_id.as_str(),
                )
                    .cmp(&(
                        right.created_at.as_str(),
                        right.storage_node(),
                        right.message_id.as_str(),
                    ))
            });
        }
        let sent_visible = self.reveal_sent.as_ref().is_some_and(|sent| {
            page.messages
                .iter()
                .any(|message| message.message_id == sent.id)
        });
        if sent_visible {
            self.reveal_sent = None;
        }
        if !self.newest_first
            && (sent_visible
                || matches!(batch.direction, Direction::Recent)
                || (added && follow && matches!(batch.direction, Direction::Newer)))
        {
            self.scroll.scroll_to_bottom();
        }
        changed || added || sent_visible
    }

    fn keep_scroll_position(
        &self,
        content: impl IntoElement,
        cx: &Context<LocalGui>,
    ) -> impl IntoElement {
        let extent = self.anchor_extent.clone();
        let scroll = self.scroll.clone();
        let viewport_height = scroll.bounds().size.height;
        let followed_end = scroll.max_offset().y + scroll.offset().y < px(24.);
        let view = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .relative()
            .child(content)
            .child(
                gpui::canvas(
                    |bounds, _, _| bounds,
                    move |_, bounds, window, _| {
                        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                            if phase.capture()
                                && event.source == ScrollSource::Touch
                                && bounds.contains(&event.position)
                            {
                                let _ = view.update(cx, |gui, cx| {
                                    gui.conversation_pull(event, window, cx);
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .on_children_prepainted(move |_, window, _| {
                if let Some(previous) = extent.take() {
                    let delta = (scroll.max_offset().y - previous).max(px(0.));
                    let mut offset = scroll.offset();
                    offset.y -= delta;
                    let scroll = scroll.clone();
                    window.on_next_frame(move |window, _| {
                        scroll.set_offset(offset);
                        window.refresh();
                    });
                } else if followed_end
                    && viewport_height > px(0.)
                    && scroll.bounds().size.height != viewport_height
                {
                    let scroll = scroll.clone();
                    window.on_next_frame(move |window, _| {
                        scroll.scroll_to_bottom();
                        window.refresh();
                    });
                }
            })
    }
}

impl LocalGui {
    pub(super) fn conversation_node_label(&self, node: &str) -> String {
        let node = node.strip_prefix("cluster:").unwrap_or(node);
        let catalog = &self.catalog_state;
        if catalog.primary_fingerprint.as_deref() == Some(node) {
            return self.primary_node_label();
        }
        if let Some(peer) = catalog.peers.iter().find(|peer| peer.fingerprint == node) {
            return peer.label.clone();
        }
        if node.starts_with("node-") {
            let mut labels = catalog
                .primary_fingerprint
                .iter()
                .filter(|fingerprint| remuda::cluster::node_label(fingerprint) == node)
                .map(|_| self.primary_node_label())
                .chain(
                    catalog
                        .peers
                        .iter()
                        .filter(|peer| remuda::cluster::node_label(&peer.fingerprint) == node)
                        .map(|peer| peer.label.clone()),
                );
            if let Some(label) = labels.next().filter(|_| labels.next().is_none()) {
                return label;
            }
        }
        node.to_owned()
    }

    pub(super) fn configure_operator_inbox(&mut self, inbox: impl Inbox + 'static) {
        let client: Arc<dyn Inbox> = Arc::new(inbox);
        self.schedules.set_client(client.clone());
        self.notifications.set_inbox(client.clone());
        self.session_inbox.set_client(client.clone());
        self.conversation = WorkspaceConversation::with_client(client);
    }

    fn conversation_origin(&self) -> Option<ThreadOrigin> {
        self.conversation.origin(self.selection.as_ref())
    }

    fn conversation_owner(&self) -> Option<ConversationOwner> {
        self.conversation_origin()
            .map(|origin| self.conversation.visible_owner(&origin))
    }

    fn open_conversation_thread(
        &mut self,
        thread_id: String,
        source: Option<InboxSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(origin) = self.conversation_origin() else {
            return;
        };
        if origin != ThreadOrigin::Overview {
            if let Some(state) = self
                .conversation
                .states
                .get_mut(&ConversationOwner::List(origin.clone()))
            {
                state.return_focus = window.focused(cx);
            }
        }
        if self
            .conversation
            .show_thread(origin, thread_id, source, window, cx)
        {
            self.finish_review();
            self.tick_conversation(window, cx);
            cx.notify();
        }
    }

    pub(super) fn close_conversation_thread(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.close_new_topic(false, window, cx) {
            return true;
        }
        let Some(origin) = self.conversation_origin() else {
            return false;
        };
        if self.conversation.open_threads.remove(&origin).is_none() {
            return false;
        }
        self.finish_review();
        if origin == ThreadOrigin::Overview {
            self.restore_threads_focus();
        }
        if let Some(state) = self
            .conversation
            .states
            .get_mut(&ConversationOwner::List(origin))
        {
            state.timeline.next_refresh = Instant::now();
            if let Some(focus) = state.return_focus.take() {
                window.on_next_frame(move |window, cx| focus.focus(window, cx));
            }
        }
        window.dismiss_virtual_keyboard();
        cx.notify();
        true
    }

    fn open_review_action(
        &mut self,
        owner: &ThreadKey,
        decision_id: &str,
        action_id: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.conversation_owner().as_ref() != Some(&ConversationOwner::Thread(owner.clone())) {
            return;
        }
        let Some(state) = self.conversation_state_mut() else {
            return;
        };
        let Some(page) = &state.timeline.page else {
            return;
        };
        let Some(decision) = page
            .messages
            .iter()
            .find(|row| row.message_id == decision_id)
        else {
            return;
        };
        let Some(source) = remuda::document::decisions::next_actions(decision, &page.messages)
            .find(|(_, message)| message.message_id == action_id)
            .and_then(|(_, message)| message.source.clone())
        else {
            return;
        };
        state.timeline.reveal_review_message(action_id.to_owned());
        self.conversation_action_at(
            Request::Open(action_id.to_owned()),
            Some(source),
            window,
            cx,
        );
        cx.notify();
    }

    fn review_targets(&self, message: &inbox::Message) -> Vec<ReviewTarget> {
        if !self.conversation.review_policy.configured() || self.documents.is_none() {
            return Vec::new();
        }
        let (Some(origin), Some(ConversationOwner::Thread(thread)), Some(mailbox)) = (
            self.conversation_origin(),
            self.conversation_owner(),
            message.storage_node(),
        ) else {
            return Vec::new();
        };
        remuda::document::decisions::links(message)
            .into_iter()
            .map(|uri| ReviewTarget {
                origin: origin.clone(),
                thread: thread.clone(),
                mailbox: mailbox.to_owned(),
                message: message.message_id.clone(),
                uri,
            })
            .collect()
    }

    fn review_target_current(&self, target: &ReviewTarget, window: &Window) -> bool {
        self.showing_conversation(window)
            && !self.drive_selected
            && match &target.origin {
                ThreadOrigin::Session(selection) => self.selection_current(selection),
                _ => true,
            }
            && self.conversation_origin().as_ref() == Some(&target.origin)
            && self.conversation.open_threads.get(&target.origin) == Some(&target.thread)
            && self.conversation_state().is_some_and(|state| {
                state.timeline.page.as_ref().is_some_and(|page| {
                    page.messages.iter().any(|message| {
                        message.message_id == target.message
                            && message.storage_node() == Some(target.mailbox.as_str())
                            && remuda::document::decisions::links(message).contains(&target.uri)
                    })
                })
            })
    }

    fn review_exit(
        &mut self,
        target: &ReviewTarget,
        presentation: &ReviewPresentation,
        exit: ReviewExit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.review_target_current(target, window) {
            return;
        }
        if let Some(state) = self.conversation_state_mut() {
            state.timeline.reveal_review_message(target.message.clone());
        }
        if let Some(controller) = presentation.return_controller(exit) {
            let Some(state) = self.conversation_state() else {
                return;
            };
            if let Some(message) = state.timeline.page.as_ref().and_then(|page| {
                page.messages.iter().find(|m| {
                    m.message_id == target.message
                        && m.storage_node() == Some(&target.mailbox)
                        && m.thread_id == target.thread.id
                })
            }) {
                state.resume_with(controller, message, true, window, cx);
            }
        } else if presentation.resume_draft(exit) {
            self.focus_review_draft(window, cx);
        }
    }

    pub(super) fn focus_review_draft(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.conversation_state().filter(|state| !state.unconfirmed) {
            state
                .editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    pub(super) fn finish_review(&mut self) {
        self.conversation.pending_review = None;
        self.conversation.displayed_review = None;
    }

    pub(super) fn review_current(
        &mut self,
        window: &Window,
        cx: &App,
    ) -> Option<&ReviewPresentation> {
        let current = self
            .conversation
            .pending_review
            .as_ref()
            .is_some_and(|review| {
                (!review.wide || crate::document::browser::Browser::wide(window))
                    && review.origin_focus.as_ref().map_or_else(
                        || window.focused(cx).is_none(),
                        |focus| focus.is_focused(window),
                    )
                    && self.review_target_current(&review.target, window)
            });
        if !current {
            self.conversation.pending_review = None;
        }
        self.conversation
            .pending_review
            .as_ref()
            .map(|review| &review.presentation)
    }

    fn review_document(
        &mut self,
        target: ReviewTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.review_target_current(&target, window) {
            return;
        }
        let Some(reader) = self.documents.clone() else {
            return;
        };
        let wide = crate::document::browser::Browser::wide(window);
        let pinned = self.conversation_state_mut().and_then(|state| {
            let timeline = &mut state.timeline;
            if timeline.notification_message.as_ref() == Some(&target.message)
                && timeline
                    .source
                    .as_ref()
                    .is_some_and(|source| source.destination() == target.mailbox)
            {
                timeline.notification_route.as_mut()?.review_for_link()
            } else {
                None
            }
        });
        match self.conversation.review_policy.start_review(pinned, wide) {
            ReviewStart::Native => {
                reader.update(cx, |reader, _| reader.open_drive_link(&target.uri));
                cx.notify();
            }
            ReviewStart::Cancel => {}
            ReviewStart::Read(plan) => self.read_review(target, plan, window, cx),
            ReviewStart::Confirm(wait) => {
                let activation = self.conversation.activation;
                let answer = window.prompt(
                    gpui::PromptLevel::Info,
                    "Open this Drive document?",
                    Some(&target.uri),
                    &[
                        gpui::PromptButton::cancel("Cancel"),
                        gpui::PromptButton::ok("Open"),
                    ],
                    cx,
                );
                cx.spawn_in(window, async move |view, cx| {
                    let confirmed = answer.await.ok() == Some(1);
                    let _ = view.update_in(cx, |gui, window, cx| {
                        if gui.conversation.activation != activation
                            || !gui.review_target_current(&target, window)
                        {
                            return;
                        }
                        if confirmed {
                            if let Some(plan) = wait.confirmed() {
                                gui.read_review(target, plan, window, cx);
                            }
                        } else {
                            gui.review_exit(
                                &target,
                                &wait.cancel(),
                                ReviewExit::Cancelled,
                                window,
                                cx,
                            );
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn read_review(
        &mut self,
        target: ReviewTarget,
        presentation: ReviewPresentation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = self.documents.clone() else {
            return;
        };
        if reader.update(cx, |reader, _| reader.open_review_link(&target.uri)) {
            self.conversation.pending_review = Some(PendingReview {
                wide: crate::document::browser::Browser::wide(window),
                origin_focus: window.focused(cx),
                target,
                presentation,
            });
        } else {
            self.review_exit(&target, &presentation, ReviewExit::Failed, window, cx);
            self.workspace_notice = Some("Drive is unavailable or busy. Try again.".into());
        }
        cx.notify();
    }

    pub(super) fn complete_review(
        &mut self,
        result: &crate::document::browser::DriveOpen,
        generation: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::document::browser::DriveOpen;
        let Some(review) = self.conversation.pending_review.take() else {
            return;
        };
        match result {
            DriveOpen::Review | DriveOpen::ReviewChat => {
                self.conversation.displayed_review = generation.map(|id| (id, review))
            }
            DriveOpen::ReviewFailed(_) => self.review_exit(
                &review.target,
                &review.presentation,
                ReviewExit::Failed,
                window,
                cx,
            ),
            _ => {}
        }
    }

    pub(super) fn return_from_review(
        &mut self,
        generation: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, review)) = self
            .conversation
            .displayed_review
            .take_if(|(id, _)| Some(*id) == generation)
        {
            self.review_exit(
                &review.target,
                &review.presentation,
                ReviewExit::Closed,
                window,
                cx,
            );
        }
    }

    fn conversation_state(&self) -> Option<&Conversation> {
        self.conversation.states.get(&self.conversation_owner()?)
    }

    fn conversation_state_mut(&mut self) -> Option<&mut Conversation> {
        let owner = self.conversation_owner()?;
        self.conversation.states.get_mut(&owner)
    }

    pub(super) fn thread_back_label(&self) -> Option<String> {
        let origin = self.conversation_origin()?;
        self.conversation.open_threads.get(&origin)?;
        Some(match origin {
            ThreadOrigin::Session(selection) => format!("‹ {} Conversation", selection.name),
            ThreadOrigin::Archive => "‹ Archive".into(),
            ThreadOrigin::Overview => "‹ Chat".into(),
        })
    }

    pub(super) fn select_sessions_surface(&mut self) {
        self.finish_review();
        self.schedules.clear();
        self.conversation.threads_visible = false;
        self.conversation.archive_visible = false;
    }

    pub(super) fn select_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_review();
        self.schedules.clear();
        self.threads_view.unread_only = remuda_workspace_policy::Navigation::Threads {
            unread_only: self.threads_view.unread_only,
        }
        .choose();
        self.conversation.threads_visible = true;
        self.conversation.archive_visible = false;
        self.node_details_requested = false;
        self.stop_terminal_for_conversation();
        self.close_sidebar_overlay(window, cx);
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.select_terminal(cx));
        }
        self.tick_conversation(window, cx);
        cx.notify();
    }

    pub(super) fn open_thread_from_overview(
        &mut self,
        thread_id: String,
        source: Option<InboxSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conversation.threads_visible {
            self.conversation.composing_chat = false;
            self.open_conversation_thread(thread_id, source, window, cx);
            cx.notify();
        }
    }

    pub(super) fn leave_notified_message(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.conversation.activation += 1;
        let Some(state) = self.conversation_state_mut() else {
            return false;
        };
        state.timeline.notification_request = None;
        state.timeline.activated_at = None;
        state
            .timeline
            .notification_route
            .take()
            .is_some_and(|route| route.back_to_list())
            && self.close_conversation_thread(window, cx)
    }

    pub(super) fn open_notified_reply(
        &mut self,
        thread_id: String,
        message_id: String,
        source: InboxSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut route = self.conversation.reply_policy.notification(
            self.platform.defaults_to_conversation(window),
            &self.conversation.review_policy,
        );
        self.conversation.activation += 1;
        let activation = self.conversation.activation;
        let origin = self.conversation_owner();
        let selection = self.selection.clone();
        let revision = self.conversation.mailbox_revision;
        let confirm = route.needs_confirmation();
        let open = move |gui: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if gui.conversation.activation != activation
                || gui.conversation_owner() != origin
                || gui.selection != selection
                || gui.conversation.mailbox_revision != revision
            {
                return;
            }
            if route.needs_confirmation() && !route.confirm() {
                return;
            }
            gui.enter_notified_thread(thread_id, message_id, source, route, window, cx);
        };
        if confirm {
            let answer = window.prompt(
                gpui::PromptLevel::Info,
                "Open this conversation?",
                None,
                &[
                    gpui::PromptButton::cancel("Cancel"),
                    gpui::PromptButton::ok("Open"),
                ],
                cx,
            );
            cx.spawn_in(window, async move |view, cx| {
                if answer.await.ok() == Some(1) {
                    let _ = view.update_in(cx, open);
                }
            })
            .detach();
        } else {
            open(self, window, cx);
        }
    }

    fn enter_notified_thread(
        &mut self,
        thread_id: String,
        message_id: String,
        source: InboxSource,
        route: remuda_workspace_policy::NotificationRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_review();
        self.remember_workspace(window, cx);
        self.leave_notification_for_workspace(window, cx);
        self.drive_selected = false;
        for state in self.conversation.states.values_mut() {
            state.timeline.notification_route = None;
            state.timeline.notification_request = None;
            state.timeline.activated_at = None;
        }
        let existing_session_thread = self.selection.as_ref().is_some_and(|selection| {
            self.selection_current(selection)
                && self.conversation.supports(Some(selection))
                && self
                    .conversation
                    .open_threads
                    .get(&ThreadOrigin::Session(selection.clone()))
                    .is_some_and(|key| {
                        key.id == thread_id && key.mailbox.as_deref() == Some(source.destination())
                    })
        });
        if existing_session_thread && route.session_chat {
            self.select_sessions_surface();
            self.conversation.policy_mode = Some(true);
            self.node_details_requested = false;
            self.close_sidebar_overlay(window, cx);
            self.stop_terminal_for_conversation();
            self.open_session_composer(window, cx);
        } else {
            self.select_threads(window, cx);
            self.open_thread_from_overview(thread_id.clone(), Some(source.clone()), window, cx);
        }
        let Some(state) = self.conversation_state_mut().filter(|state| {
            state.timeline.thread_id.as_deref() == Some(thread_id.as_str())
                && state
                    .timeline
                    .source
                    .as_ref()
                    .is_some_and(|current| current.destination() == source.destination())
        }) else {
            return;
        };
        if let Ok(request) = Request::Open(message_id.clone()).scoped(source, None) {
            if !route.thread_ready() {
                state.timeline.notification_route = Some(route);
                cx.notify();
                return;
            }
            state.timeline.activated_at = Some(Instant::now());
            state.timeline.notification_route = Some(route);
            state.timeline.notification_message = Some(message_id);
            state.timeline.notification_request = Some(request);
            self.tick_conversation(window, cx);
            cx.notify();
        }
    }

    fn show_thread_in_session(
        &mut self,
        selection: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ConversationOwner::Thread(key)) = self.conversation_owner() else {
            return;
        };
        if !self.selection_current(&selection) || !self.conversation.supports(Some(&selection)) {
            return;
        }
        self.select_sessions_surface();
        if self.selection.as_ref() != Some(&selection) {
            self.clear_preview();
            self.selection = Some(selection.clone());
        }
        self.conversation
            .open_threads
            .insert(ThreadOrigin::Session(selection), key);
        self.select_conversation(true, window, cx);
    }

    pub(super) fn select_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_review();
        self.conversation.archive_from_threads = self.conversation.threads_visible;
        self.conversation.threads_visible = false;
        self.conversation.archive_visible = true;
        self.node_details_requested = false;
        self.stop_terminal_for_conversation();
        self.close_sidebar_overlay(window, cx);
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.focus_terminal_for_input(window, cx));
        }
        self.tick_conversation(window, cx);
        cx.notify();
    }

    pub(super) fn close_archive(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.conversation.archive_visible {
            return false;
        }
        self.conversation.archive_visible = false;
        self.conversation.threads_visible = self.conversation.archive_from_threads;
        cx.notify();
        true
    }

    pub(super) fn showing_conversation(&self, window: &Window) -> bool {
        self.conversation.is_visible(
            self.selection.as_ref(),
            self.platform.defaults_to_conversation(window),
        )
    }

    pub(super) fn stop_terminal_for_conversation(&mut self) {
        let unconfirmed = self.line_submission.interrupt();
        self.stop_input_transport();
        self.live_notice =
            unconfirmed.then_some("Input outcome unconfirmed · check the terminal before retrying");
    }

    pub(super) fn select_conversation(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_sessions_surface();
        let Some(selection) = self.selection.as_ref().cloned() else {
            return;
        };
        if !self.conversation.supports(Some(&selection)) {
            return;
        }
        if enabled {
            self.stop_terminal_for_conversation();
        }
        self.conversation.policy_mode = None;
        self.conversation.modes.remember(&selection, enabled);
        self.conversation.preference = Some(enabled);
        self.node_details_requested = false;
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.focus_terminal_for_input(window, cx));
        }
        self.tick_conversation(window, cx);
        cx.notify();
    }

    pub(super) fn tick_conversation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let selection = self
            .selection
            .as_ref()
            .filter(|selection| !self.showing_node_details() && self.selection_current(selection));
        if self.conversation.threads_visible {
            let mut peers: Vec<_> = self
                .catalog_state
                .peers
                .iter()
                .filter(|peer| peer.admitted)
                .map(|peer| peer.fingerprint.clone())
                .collect();
            peers.sort_unstable();
            peers.dedup();
            if peers != self.conversation.mailbox_peers {
                self.conversation.mailbox_peers = peers;
                self.conversation.mailbox_revision += 1;
                if let Some(state) = self
                    .conversation
                    .states
                    .get_mut(&ConversationOwner::List(ThreadOrigin::Overview))
                {
                    state.timeline.checked_routes = false;
                    state.timeline.next_refresh = Instant::now();
                }
            }
        }
        let visible = self.showing_conversation(window);
        let placement = super::sidebar::SidebarPlacement::for_width(f32::from(
            self.platform.viewport(window).size.width,
        ));
        let overview_docked = self.conversation.threads_visible
            && placement == super::sidebar::SidebarPlacement::Docked
            && self.sidebar.visible(placement, self.platform.mobile);
        self.conversation
            .tick(selection, visible, overview_docked, window, cx)
    }

    fn thread_session_selection(
        &self,
        sender: &inbox::Sender,
        mailbox: Option<&str>,
    ) -> Option<Selection> {
        let selection = sender.session_selection(mailbox)?;
        if selection.peer.is_none() || selection.peer == self.catalog_state.primary_fingerprint {
            self.catalog_state
                .bind_selection(None, selection.name, selection.instance)
        } else {
            Some(selection)
        }
    }

    fn message_reply_recipient(
        &self,
        state: &Conversation,
        message: &Message,
    ) -> Option<Selection> {
        let sender = if message.can_reply() {
            &message.from
        } else if message.from.kind.as_deref() == Some("operator")
            && message.receipt_of.is_none()
            && message.recipients.is_empty()
        {
            message.to.as_ref()?
        } else {
            return None;
        };
        self.message_recipient(state, message, sender)
    }

    fn message_recipient(
        &self,
        state: &Conversation,
        message: &Message,
        sender: &inbox::Sender,
    ) -> Option<Selection> {
        let mailbox = message
            .storage_node()
            .or_else(|| state.timeline.source.as_ref().map(InboxSource::destination))
            .or(state.timeline.default_mailbox.as_deref());
        let selection = self.thread_session_selection(sender, mailbox)?;
        // The inbox validates the recorded instance. The session tree may not
        // have polled the sender's node yet.
        self.conversation
            .supports(Some(&selection))
            .then_some(selection)
    }

    fn addressed_thread_reply<'a>(
        &self,
        state: &'a Conversation,
        cx: &App,
    ) -> Option<(&'a Message, Selection)> {
        if let Some((parent, selected)) = state.reply_context(cx) {
            let target = selected
                .cloned()
                .or_else(|| self.message_reply_recipient(state, parent))?;
            return Some((parent, target));
        }
        let page = state.timeline.page.as_ref()?;
        let thread = state.timeline.thread_id.as_deref()?;
        let messages = || {
            page.messages
                .iter()
                .filter(|message| message.thread_id == thread && message.receipt_of.is_none())
        };
        if messages().any(group::can_reply_all) {
            return None;
        }
        let parent = messages()
            .rev()
            .find(|message| message.can_reply())
            .or_else(|| messages().next_back())?;
        let selection = self.message_reply_recipient(state, parent)?;
        messages()
            .all(|message| {
                self.message_reply_recipient(state, message).as_ref() == Some(&selection)
            })
            .then_some((parent, selection))
    }

    fn conversation_action_at(
        &mut self,
        mut request: Request,
        mut source: Option<InboxSource>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if request.is_write() {
            if self
                .conversation_state()
                .is_some_and(|state| state.preparing_send.is_some())
            {
                return;
            }
            if let Some(state) = self
                .conversation_state_mut()
                .filter(|state| !state.unconfirmed)
            {
                state.notice = None;
            }
        }
        let overview = self.conversation.threads_visible;
        let new_topic = self
            .conversation_owner()
            .is_some_and(|owner| owner.is_new_conversation());
        let explicit_recipient = self
            .conversation_state()
            .and_then(|state| state.reply_context(cx))
            .is_some_and(|(_, recipient)| recipient.is_some());
        let addressed_reply = overview || explicit_recipient;
        let target = if let (
            true,
            Request::Send {
                reply_to: Some(reply_to),
                ..
            },
        ) = (addressed_reply, &mut request)
        {
            let reply = self.conversation_state().and_then(|state| {
                let (parent, selection) = self.addressed_thread_reply(state, cx)?;
                Some((parent, selection, state.timeline.source.clone()))
            });
            let Some((parent, selection, thread_source)) = reply else {
                if let Some(state) = self.conversation_state_mut() {
                    state.notice = Some(Notice::Status(
                        "A reply recipient is required. Draft kept.".into(),
                    ));
                    cx.notify();
                }
                return;
            };
            reply_to.clone_from(&parent.message_id);
            source = parent.source.clone().or(thread_source);
            Some(selection)
        } else {
            self.selection
                .clone()
                .filter(|_| !overview && !self.conversation.archive_visible && !new_topic)
        };
        let explicit_reply = self.explicit_reply_target(&request, source.as_ref(), cx);
        let request = match source {
            Some(source) if request.starts_thread() => {
                ConversationRequest::NewThread(request, source)
            }
            Some(source) => match request.scoped(source, target.as_ref()).and_then(|request| {
                match explicit_reply {
                    Some(target) => request.guard_explicit_reply(target),
                    None => Ok(request),
                }
            }) {
                Ok(request) => ConversationRequest::ScopedMail(request),
                Err(error) => {
                    if let Some(state) = self.conversation_state_mut() {
                        state.notice = Some(Notice::Status(error.message));
                        cx.notify();
                    }
                    return;
                }
            },
            None => ConversationRequest::Mail(request),
        };
        if addressed_reply && target.is_some() {
            if let Some(origin) = self.conversation_origin() {
                let owner = self.conversation.active_owner(&origin);
                self.conversation.dispatch(owner, target.as_ref(), request);
                cx.notify();
            }
        } else {
            self.dispatch_conversation(request, window, cx);
        }
    }

    fn explicit_reply_target(
        &self,
        request: &Request,
        source: Option<&InboxSource>,
        cx: &App,
    ) -> Option<remuda_core::workspace::inbox::GroupReplyTarget> {
        let Request::Group(InboxOp::ThreadSend { message_id, .. }) = request else {
            return None;
        };
        if !self.conversation.inbox.as_ref()?.supports_direct_reply() {
            return None;
        }
        let source = source?;
        let state = self.conversation_state()?;
        let thread = state.timeline.thread_id.as_deref()?;
        let parent = state
            .reply_context(cx)
            .map(|(parent, _)| parent)
            .filter(|parent| parent.message_id == *message_id)
            .or_else(|| {
                state
                    .timeline
                    .group_reply_parent
                    .as_ref()
                    .filter(|parent| parent.message_id == *message_id)
            })?;
        parent.group_target_at(source, thread)
    }

    fn dispatch_conversation(
        &mut self,
        request: ConversationRequest,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(origin) = self
            .conversation_origin()
            .filter(|_| self.showing_conversation(window))
        {
            let owner = self.conversation.visible_owner(&origin);
            if owner.is_new_conversation() {
                if matches!(
                    request,
                    ConversationRequest::ScopedMail(_) | ConversationRequest::NewChat(_)
                ) {
                    self.conversation.dispatch(owner, None, request);
                }
                cx.notify();
                return;
            }
            let selection = match &origin {
                ThreadOrigin::Session(selection) if self.selection_current(selection) => {
                    Some(selection)
                }
                ThreadOrigin::Session(_) => return,
                ThreadOrigin::Archive | ThreadOrigin::Overview => None,
            };
            let owner = self.conversation.active_owner(&origin);
            self.conversation.dispatch(owner, selection, request);
        }
        cx.notify();
    }

    fn refresh_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.conversation_state_mut() {
            state.roster.refresh = state.roster.visible;
            let timeline = &mut state.timeline;
            let request = if timeline.source.is_some() || timeline.sources.is_some() {
                history::Read::recent()
            } else {
                timeline.checked_routes = false;
                timeline.read_history(false)
            };
            self.dispatch_conversation(ConversationRequest::History(request), window, cx);
        }
    }

    fn retry_conversation_read(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(request) = self
            .conversation_state_mut()
            .and_then(|state| state.timeline.read_failure.as_ref())
            .map(|failure| failure.retry.clone())
        {
            self.dispatch_conversation(request, window, cx);
        }
    }

    fn conversation_pull(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::sidebar::SidebarPlacement;

        if !self.platform.mobile {
            return;
        }
        let placement =
            SidebarPlacement::for_width(f32::from(self.platform.viewport(window).size.width));
        let obscured = (placement != SidebarPlacement::Docked
            && self.sidebar.visible(placement, true))
            || gpui_kit::base::GlobalState::is_in_deferred_context(cx);
        let refresh = self.conversation_state_mut().is_some_and(|state| {
            if obscured {
                state.timeline.latest_pull = None;
                false
            } else {
                state.timeline.pull_for_latest(event, window.line_height())
            }
        });
        if refresh {
            self.refresh_conversation(window, cx);
        }
    }

    fn send_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new_topic = self
            .conversation_owner()
            .is_some_and(|owner| owner.is_new_conversation());
        let Some(state) = self.conversation_state_mut() else {
            return;
        };
        if state.editor.read(cx).is_composing() {
            return;
        }
        let text =
            attachments::message_text(state.editor.read(cx).value().as_ref(), &state.attachments);
        if state.unconfirmed
            || state.preparing_send.is_some()
            || state.attachment_pending
            || (new_topic && state.group.is_none())
            || (state.timeline.thread_id.is_some()
                && state.timeline.page.is_none()
                && state.group.is_none()
                && state.reply_to.is_none())
            || text.len() > 64 * 1024
        {
            return;
        }
        let has_body = !text.trim().is_empty();
        if has_body && state.group.is_none() {
            match state.mentions.routed_reply(state.editor.read(cx), &text) {
                Ok(Some((request, source))) => {
                    self.conversation_action_at(request, Some(source), window, cx);
                    return;
                }
                Ok(None) => {}
                Err(notice) => {
                    state.notice = Some(Notice::Status(notice.into()));
                    cx.notify();
                    return;
                }
            }
        }
        let addressed = state.reply_context(cx);
        let reply_all = state
            .timeline
            .group_reply_parent
            .as_ref()
            .filter(|_| addressed.is_none() && has_body);
        let (request, source) = if let Some(composition) = &state.group {
            (
                composition.request(&text, cx),
                composition.source().cloned(),
            )
        } else if let Some(parent) = reply_all {
            (
                Some(Request::Group(
                    remuda_core::workspace::inbox::InboxOp::ReplyAll {
                        message_id: parent.message_id.clone(),
                        text,
                    },
                )),
                parent
                    .source
                    .clone()
                    .or_else(|| state.timeline.source.clone()),
            )
        } else if has_body {
            let reply_to = addressed
                .map(|(parent, _)| parent.message_id.clone())
                .or_else(|| state.timeline.thread_id.clone());
            let source = if reply_to.is_some() {
                addressed
                    .and_then(|(parent, _)| parent.source.clone())
                    .or_else(|| state.timeline.source.clone())
            } else {
                if state.timeline.route_unavailable || !state.timeline.checked_routes {
                    state.notice = Some(Notice::Status(
                        "Inbox routing unavailable. Draft kept.".into(),
                    ));
                    cx.notify();
                    return;
                }
                match state
                    .timeline
                    .sources
                    .as_ref()
                    .and_then(|sources| sources.preferred().or_else(|| sources.legacy()))
                {
                    Some((source, true)) => Some(source.clone()),
                    Some((_, false)) => {
                        state.notice = Some(Notice::Status(
                            "Session inbox unavailable. Draft kept.".into(),
                        ));
                        cx.notify();
                        return;
                    }
                    None => None,
                }
            };
            (
                Some(Request::Send {
                    text,
                    subject: None,
                    reply_to,
                }),
                source,
            )
        } else {
            (None, None)
        };
        if let Some(request) = request {
            if self.conversation_owner() == Some(ConversationOwner::NewChat) {
                if let Some(state) = self.conversation_state_mut() {
                    state.notice = None;
                }
                self.dispatch_conversation(ConversationRequest::NewChat(request), window, cx);
            } else {
                self.conversation_action_at(request, source, window, cx);
            }
        }
    }

    pub(super) fn active_thread_subject(&self) -> Option<String> {
        let timeline = &self.conversation_state()?.timeline;
        presentation::topic(timeline.page.as_ref()?, timeline.thread_id.as_deref()?)
    }

    fn choose_reply(&mut self, message: &Message, window: &mut Window, cx: &mut Context<Self>) {
        let recipient = self
            .conversation_state()
            .filter(|_| group::can_reply_all(message))
            .and_then(|state| self.message_recipient(state, message, &message.from));
        self.choose_reply_recipient(message, recipient, window, cx);
    }

    fn choose_reply_recipient(
        &mut self,
        message: &Message,
        selected_recipient: Option<Selection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self
            .conversation_state_mut()
            .filter(|state| !state.unconfirmed)
        {
            state.mentions.clear(&state.editor, cx);
            state.reply_to = Some(ReplyTo {
                parent: message.clone(),
                selected_recipient,
            });
            state.group = None;
            state.notice = None;
            if (remuda_workspace_policy::Navigation::Reply {
                group: group::can_reply_all(message),
            })
            .choose()
            {
                state
                    .editor
                    .update(cx, |editor, cx| editor.focus(window, cx));
                self.platform.request_keyboard(window);
            }
            cx.notify();
        }
    }

    pub(super) fn keep_latest_reply_visible(&mut self) {
        if let Some(state) = self.conversation_state_mut() {
            let latest = state.timeline.page.as_ref().and_then(|page| {
                page.messages
                    .iter()
                    .rev()
                    .find(|message| message.receipt_of.is_none())
            });
            if state
                .reply_to
                .as_ref()
                .zip(latest)
                .is_some_and(|(reply, latest)| reply.parent.message_id == latest.message_id)
            {
                state.timeline.scroll.scroll_to_bottom();
            }
        }
    }

    pub(super) fn conversation_pane(
        &self,
        header: impl IntoElement,
        pane_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let origin = self.conversation_origin();
        let archive = self.conversation.archive_visible;
        let overview = self.conversation.threads_visible;
        let new_topic = self
            .conversation_owner()
            .is_some_and(|owner| owner.is_new_conversation());
        let new_chat = self.conversation_owner() == Some(ConversationOwner::NewChat);
        let state = self.conversation_state();
        let layout = presentation::MessageLayout::for_pane(pane_width);
        let exact_session = match &origin {
            Some(ThreadOrigin::Session(selection)) => Some(selection.name.as_str()),
            _ => None,
        };
        let busy = self.conversation.mail_pending
            || state.is_some_and(|state| state.preparing_send.is_some());
        let loading_history = !new_topic && self.conversation.history_pending;
        let current = archive
            || overview
            || new_topic
            || self
                .selection
                .as_ref()
                .is_some_and(|selection| self.selection_current(selection));
        let toolbar = state.filter(|_| !new_topic).map(|state| {
            conversation_toolbar(state, self.thread_back_label(), busy || !current, cx)
                .into_any_element()
        });
        div()
            .id("conversation-pane")
            .debug_selector(|| "conversation-pane".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .children(toolbar)
            .when(new_chat, |pane| {
                pane.child(
                    action_button("chat-draft-back", "‹ Chat", false).on_click(cx.listener(
                        |gui, _, window, cx| {
                            gui.close_new_topic(false, window, cx);
                        },
                    )),
                )
            })
            .child(header)
            .when_some(
                state.filter(|state| state.roster.visible && state.group.is_none()),
                |pane, state| {
                    pane.child(roster::panel(
                        state,
                        busy || !current || state.unconfirmed,
                        |node| self.conversation_node_label(node),
                        cx,
                    ))
                },
            )
            .when(state.is_none(), |pane| {
                pane.child(if current {
                    if archive {
                        "Loading archive…"
                    } else {
                        "Loading conversation…"
                    }
                } else {
                    "Session unavailable"
                })
            })
            .when_some(state, |pane, state| {
                let in_thread = state.timeline.thread_id.is_some();
                let main = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap_2()
                    .when(state.timeline.page.is_none() && loading_history, |pane| {
                        pane.child(
                            div()
                                .text_sm()
                                .text_color(rgb(theme().muted))
                                .child("Loading conversation…"),
                        )
                    })
                    .when(in_thread, |pane| {
                        pane.child(presentation::thread_messages(
                            self,
                            state,
                            busy || !current,
                            |message| {
                                !archive
                                    && if overview || group::can_reply_all(message) {
                                        self.message_reply_recipient(state, message).is_some()
                                    } else {
                                        exact_session.is_none_or(|name| name == message.from.alias)
                                    }
                            },
                            layout,
                            cx,
                        ))
                    })
                    .when(
                        !new_topic && !in_thread && state.timeline.opened.is_none() && !archive,
                        |pane| {
                            pane.child(presentation::topic_list(
                                self,
                                state,
                                busy || !current,
                                layout,
                                cx,
                            ))
                        },
                    )
                    .when(
                        !new_topic && !in_thread && (state.timeline.opened.is_some() || archive),
                        |pane| {
                            pane.child(conversation_messages(
                                self,
                                state,
                                busy || !current,
                                !archive,
                                cx,
                            ))
                        },
                    )
                    .when_some(state.timeline.read_failure.as_ref(), |pane, failure| {
                        pane.child(
                            presentation::content_column()
                                .id("conversation-read-failure")
                                .debug_selector(|| "conversation-read-failure".into())
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(theme().muted))
                                        .child(failure.message.clone()),
                                )
                                .when(!failure.is_history(), |row| {
                                    row.child(
                                        action_button("conversation-retry-read", "Retry", false)
                                            .disabled(busy || !current)
                                            .on_click(cx.listener(|gui, _, window, cx| {
                                                gui.retry_conversation_read(window, cx);
                                            })),
                                    )
                                }),
                        )
                    })
                    .when_some(state.group.as_ref(), |pane, composition| {
                        pane.child(presentation::content_column().child(self.group_fields(
                            composition,
                            busy || state.unconfirmed,
                            cx,
                        )))
                    })
                    .when_some(state.reply_to.as_ref(), |pane, reply| {
                        let parent = &reply.parent;
                        let recipient = reply
                            .selected_recipient
                            .as_ref()
                            .map_or(parent.from.alias.as_str(), |target| target.name.as_str());
                        pane.child(
                            presentation::content_column()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().min_w_0().truncate().text_sm().child(
                                    format!(
                                        "Replying to {} · {}",
                                        recipient,
                                        parent.text.chars().take(110).collect::<String>()
                                    ),
                                ))
                                .child(
                                    action_button("conversation-new-message", "Clear reply", false)
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(state) = this.conversation_state_mut() {
                                                state.clear_reply(cx);
                                                cx.notify();
                                            }
                                        })),
                                ),
                        )
                    })
                    .children(state.notice.iter().filter_map(|notice| {
                        let opacity = notice.opacity_at(Instant::now());
                        (opacity > 0.).then(|| {
                            presentation::content_column().child(
                                div()
                                    .debug_selector(|| "conversation-notice".into())
                                    .text_xs()
                                    .text_color(rgb(theme().muted).opacity(opacity))
                                    .child(notice.text().to_owned()),
                            )
                        })
                    }))
                    .when_some(state.pending_write.as_ref(), |pane, pending| {
                        let pending = pending.clone();
                        let label = if pending.uses_removal_confirmation() {
                            "Check removal status"
                        } else if pending.uses_explicit_reply_confirmation() {
                            "Check delivery status"
                        } else if pending.uses_forward_confirmation() {
                            "Check Forward status"
                        } else {
                            "Retry original message"
                        };
                        pane.child(
                            action_button("conversation-retry-send", label, false)
                                .disabled(busy || !current)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.dispatch_conversation(
                                        ConversationRequest::ScopedMail(pending.clone()),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(state.unconfirmed && state.pending_write.is_none(), |pane| {
                        pane.child(
                            action_button(
                                "conversation-acknowledge",
                                "I checked the conversation",
                                false,
                            )
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(state) = this.conversation_state_mut() {
                                    state.unconfirmed = false;
                                    state.notice = None;
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .when(new_topic && state.group.is_none(), |pane| {
                        pane.child(
                            action_button("conversation-topic-done", "Done", false).on_click(
                                cx.listener(|gui, _, window, cx| {
                                    gui.close_new_topic(true, window, cx);
                                }),
                            ),
                        )
                    })
                    .when((!archive && !new_topic) || state.group.is_some(), |pane| {
                        pane.child(self.conversation_composer(state, busy || !current, window, cx))
                    });
                pane.child(main)
            })
    }

    fn conversation_composer(
        &self,
        state: &Conversation,
        disabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let group = state.group.as_ref();
        let overview = self.conversation.threads_visible;
        let group_parent = state
            .timeline
            .group_reply_parent
            .as_ref()
            .filter(|_| group.is_none());
        let target = if overview && group.is_none() && group_parent.is_none() {
            self.addressed_thread_reply(state, cx)
        } else {
            None
        };
        let adding_participants = state.mentions.adding_participants(state.editor.read(cx));
        let has_target = adding_participants
            || group.is_some()
            || target.is_some()
            || (state.timeline.page.is_some() && (group_parent.is_some() || !overview))
            || (!overview && state.timeline.thread_id.is_none());
        let recipient_label = if adding_participants {
            Some("To · Mentioned sessions".to_owned())
        } else if overview && group.is_none() && group_parent.is_none() {
            target
                .as_ref()
                .map(|(_, target)| format!("To · {}", target.name))
        } else {
            None
        };
        let may_send = has_target
            && (state
                .editor
                .read(cx)
                .text()
                .chars()
                .any(|c| !c.is_whitespace())
                || !state.attachments.is_empty()
                || group.is_some_and(group::Composition::allows_empty_body));
        let send = if let Some(group) = group {
            action_button("conversation-send", group.button_label(), true)
        } else {
            let label = if state.timeline.thread_id.is_some() || state.reply_to.is_some() {
                "Send reply"
            } else {
                "Send"
            };
            crate::document::browser::icon_button(
                "conversation-send",
                gpui_kit::assets::IconName::ArrowUp,
                label,
            )
            .w(px(40.))
            .rounded_md()
        };
        let send = send
            .h(px(36.))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(if may_send {
                theme().primary
            } else {
                theme().surface
            }))
            .text_color(rgb(if may_send {
                theme().on_primary
            } else {
                theme().muted
            }))
            .disabled(
                !may_send
                    || disabled
                    || state.unconfirmed
                    || state.attachment_pending
                    || group.is_some_and(|group| !group.ready(cx)),
            )
            .on_click(cx.listener(|this, _, window, cx| this.send_conversation(window, cx)));

        let editor = state.editor.clone();
        presentation::content_column()
            .debug_selector(|| "conversation-composer".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(rgb(theme().border))
            .when(
                overview
                    && group.is_none()
                    && group_parent.is_none()
                    && target.is_none()
                    && !adding_participants,
                |composer| composer.child(self.overview_reply_control(state, disabled, cx)),
            )
            .when_some(
                group_parent.filter(|_| !adding_participants),
                |composer, parent| {
                    composer.child(self.group_reply_controls(state, parent, disabled, window, cx))
                },
            )
            .when_some(recipient_label, |composer, label| {
                composer.child(
                    div()
                        .id("conversation-composer-recipient")
                        .debug_selector(|| "conversation-composer-recipient".into())
                        .text_xs()
                        .truncate()
                        .text_color(rgb(theme().muted))
                        .child(label),
                )
            })
            .when(!state.attachments.is_empty(), |composer| {
                composer.child(self.conversation_attachments(state, cx))
            })
            .children(self.mention_menu(disabled, window, cx))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .min_w_0()
                    .when(self.conversation.can_attach_files(), |row| {
                        row.child(self.conversation_attachment_button(
                            disabled || state.attachment_pending || state.unconfirmed,
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .id("conversation-draft")
                            .key_context("ConversationComposer")
                            .debug_selector(|| "conversation-draft".into())
                            .flex_1()
                            .min_w_0()
                            .min_h(px(36.))
                            .bg(rgb(theme().input))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(theme().border))
                            .on_click(cx.listener(|gui, _, window, _| {
                                gui.platform.request_keyboard(window);
                            }))
                            .capture_key_down(cx.listener(Self::mention_key_down))
                            .capture_action(cx.listener(move |gui, enter: &Enter, window, cx| {
                                if editing::consume_enter_during_composition(&editor, cx)
                                    || enter.shift
                                {
                                    return;
                                }
                                if !disabled && !gui.accept_mention(None, window, cx) {
                                    gui.send_conversation(window, cx);
                                }
                                cx.stop_propagation();
                            }))
                            .capture_action(cx.listener(
                                |gui, _: &gpui_kit::base::input::Paste, window, cx| {
                                    if gui.paste_conversation_image(window, cx) {
                                        cx.stop_propagation();
                                    } else {
                                        cx.defer_in(window, |gui, _, cx| {
                                            gui.dismiss_pasted_mention(cx)
                                        });
                                    }
                                },
                            ))
                            .child(editing::text_area(&state.editor, self.platform.mobile)),
                    )
                    .child(send),
            )
    }

    fn overview_reply_control(
        &self,
        state: &Conversation,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let reply = state
            .timeline
            .page
            .as_ref()
            .and_then(|page| {
                page.messages.iter().rev().find(|message| {
                    Some(message.thread_id.as_str()) == state.timeline.thread_id.as_deref()
                        && message.can_reply()
                        && self.message_reply_recipient(state, message).is_some()
                })
            })
            .cloned();
        div()
            .when(reply.is_none() && state.timeline.page.is_some(), |row| {
                row.text_xs()
                    .text_color(rgb(theme().muted))
                    .child("No reply recipient is available for this thread.")
            })
            .when_some(reply, |row, message| {
                row.child(
                    group::recipient_button(
                        "overview-reply-to-sender",
                        format!("Reply to {}", message.from.alias),
                        false,
                    )
                    .disabled(disabled || state.unconfirmed)
                    .on_click(
                        cx.listener(move |gui, _, window, cx| {
                            gui.choose_reply(&message, window, cx)
                        }),
                    ),
                )
            })
    }
}

fn message_action_button(
    id: impl Into<SharedString>,
    icon: IconName,
    label: &'static str,
    touch: bool,
) -> Button {
    action_control(id, false)
        .bg(rgb(theme().bg))
        .text_color(rgb(theme().link))
        .when(touch, |button| button.size(px(40.)))
        .accessibility_label(label)
        .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(label.into())).into())
        .child(icon)
}

fn conversation_toolbar(
    state: &Conversation,
    back_label: Option<String>,
    disabled: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let add_recipients = state.group.is_none() && state.timeline.thread_id.is_none();
    let can_add_recipients = add_recipients && !disabled && !state.unconfirmed;
    let can_start_topic = !disabled && !state.unconfirmed;
    let can_view_participants = state.group.is_none() && roster::anchor(state).is_some();
    let view = cx.weak_entity();
    div()
        .flex()
        .gap_2()
        .justify_between()
        .when_some(back_label, |toolbar, label| {
            toolbar.child(
                action_button("conversation-back-from-thread", label, false)
                    .bg(rgb(theme().bg))
                    .text_color(rgb(theme().link))
                    .on_click(cx.listener(|gui, _, window, cx| {
                        gui.close_conversation_thread(window, cx);
                    })),
            )
        })
        .child(
            Popover::new("conversation-actions")
                .anchor(gpui::Anchor::TopRight)
                .ml_auto()
                .trigger(
                    action_button("conversation-more", "", false)
                        .accessibility_label("More conversation actions")
                        .child(gpui_kit::assets::IconName::Ellipsis),
                )
                .content(move |_, _, popover_cx| {
                    let refresh_view = view.clone();
                    let participants_view = view.clone();
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(theme().border))
                        .bg(rgb(theme().panel))
                        .child(
                            action_button("conversation-refresh", "Refresh", false)
                                .disabled(disabled)
                                .on_click(popover_cx.listener(move |popover, _, window, cx| {
                                    popover.dismiss(window, cx);
                                    let _ = refresh_view.update(cx, |gui, cx| {
                                        gui.refresh_conversation(window, cx);
                                    });
                                })),
                        )
                        .when(add_recipients, |menu| {
                            menu.child(
                                action_button(
                                    "conversation-group-message",
                                    "Add recipients…",
                                    false,
                                )
                                .disabled(!can_add_recipients)
                                .on_click(popover_cx.listener(move |popover, _, window, cx| {
                                    popover.dismiss(window, cx);
                                    let _ = view.update(cx, |gui, cx| {
                                        gui.start_group(group::Kind::New(None), window, cx);
                                    });
                                })),
                            )
                        })
                        .when(can_view_participants, |menu| {
                            menu.child(
                                action_button("conversation-participants", "Participants…", false)
                                    .disabled(!can_start_topic)
                                    .on_click(popover_cx.listener(
                                        move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            let _ = participants_view.update(cx, |gui, cx| {
                                                gui.open_participants(cx);
                                            });
                                        },
                                    )),
                            )
                        })
                }),
        )
}

fn conversation_messages(
    gui: &LocalGui,
    state: &Conversation,
    disabled: bool,
    can_reply: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let reader = gui.documents.as_ref().map(gpui::Entity::downgrade);
    let timeline = &state.timeline;
    let content = div()
        .id("conversation-messages")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&timeline.scroll)
        .when_some(timeline.page.as_ref(), |list, page| {
            list.when(page.messages.is_empty(), |list| {
                list.child(
                    div()
                        .text_sm()
                        .text_color(rgb(theme().muted))
                        .child("No messages yet"),
                )
            })
            .children(page.messages.iter().map(|message| {
                let id = message.message_id.clone();
                let source = message.source.clone();
                let timestamp = timestamp::LocalTimestamp::new(&message.created_at);
                let opened = timeline
                    .opened
                    .as_ref()
                    .filter(|opened| opened.same_message(message));
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_1()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(theme().divider))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div().text_sm().truncate().child(message.subject.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .text_xs()
                                            .text_color(rgb(theme().muted))
                                            .child(
                                                div().truncate().child(message.from.alias.clone()),
                                            )
                                            .child(presentation::meta_label(
                                                &message.message_id,
                                                timestamp.full(),
                                                timestamp.minute(),
                                            ))
                                            .when(!message.is_read, |metadata| {
                                                metadata.child(presentation::unread_dot(
                                                    format!(
                                                        "archive-unread-{}",
                                                        message.message_id
                                                    ),
                                                    "Unread message".into(),
                                                ))
                                            }),
                                    ),
                            )
                            .child(
                                action_button(format!("conversation-open-{id}"), "Open", false)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |gui, _, window, cx| {
                                        gui.conversation_action_at(
                                            Request::Open(id.clone()),
                                            source.clone(),
                                            window,
                                            cx,
                                        )
                                    })),
                            ),
                    )
                    .when_some(opened, |row, message| {
                        let thread = message.thread_id.clone();
                        let source = message.source.clone();
                        row.when(timeline.thread_id.is_none(), |row| {
                            row.child(
                                action_button("conversation-show-thread", "Open thread", false)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |gui, _, window, cx| {
                                        gui.open_conversation_thread(
                                            thread.clone(),
                                            source.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(group::message_actions(
                            gui,
                            message,
                            can_reply.then_some("conversation-reply".into()),
                            disabled,
                            state.unconfirmed,
                            cx,
                        ))
                        .child(message_body::MessageBody {
                            key: format!(
                                "opened-{}-{}",
                                message.storage_node().unwrap_or_default(),
                                message.message_id
                            ),
                            text: message.text.clone(),
                            reader: reader.clone(),
                        })
                    })
            }))
        });
    timeline.keep_scroll_position(
        crate::widgets::scroll_area(&timeline.scroll, ScrollbarMode::Scrolling, theme(), content),
        cx,
    )
}
