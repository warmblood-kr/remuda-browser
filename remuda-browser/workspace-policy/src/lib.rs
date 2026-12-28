//! Lua presentation policy shared by the Browser GUI and TUI.

use mlua::chunk::ChunkMode;
use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Value};
use std::{fs::File, io::Read, path::PathBuf};

#[path = "controllers/bundle.rs"]
mod bundle;
#[cfg(test)]
use bundle::BUNDLED;

#[cfg(any(test, not(feature = "workspace-dist")))]
fn builtin() -> &'static str {
    bundle::BUNDLED
}

#[cfg(all(feature = "workspace-dist", not(test)))]
fn builtin() -> &'static str {
    bundle::installed_source().unwrap_or_default()
}

/// Called before either Browser starts. Standalone executables need no resources.
pub fn check_workspace_installation(_build: &str) -> Result<(), String> {
    #[cfg(all(feature = "workspace-dist", not(test)))]
    {
        bundle::load_installed(_build)?;
        if std::env::args_os().nth(1).as_deref()
            == Some(std::ffi::OsStr::new("--internal-workspace-check"))
        {
            let policy = Policy::bundled();
            let route = policy.notification(false, &policy);
            if !route.thread_ready() {
                return Err("workspace failed to open notification".into());
            }
            route.loaded(false, None);
            println!(
                "{} tree_indent_px={:?} back_to_list={}",
                _build,
                policy.layout_hints(false).tree_indent_px,
                route.back_to_list()
            );
            std::process::exit(0);
        }
    }
    Ok(())
}

const MAX_SOURCE_BYTES: u64 = 16 * 1024;
const MAX_LUA_BYTES: usize = 256 * 1024;
const MAX_INSTRUCTIONS: u32 = 10_000;

use remuda_core::workspace::catalog::Selection;

/// Workspace-local, bounded by count and keyed by the complete live identity.
#[derive(Default, Clone, Debug)]
pub struct ModeHistory(Vec<(Selection, bool)>);
impl ModeHistory {
    pub fn remember(&mut self, target: &Selection, chat: bool) {
        self.0
            .retain(|(key, _)| key.peer != target.peer || key.name != target.name);
        self.0.insert(0, (target.clone(), chat));
        self.0.truncate(64);
    }
    pub fn previous(&self, target: &Selection) -> Option<bool> {
        self.0
            .iter()
            .find(|(key, _)| key == target)
            .map(|(_, chat)| *chat)
    }
}

/// Choices only change presentation. No path, node address, draft or recipient
/// is included in the event. Native code supplies the legal destinations.
#[derive(Clone, Copy)]
pub enum Navigation {
    Threads { unread_only: bool },
    ScheduleSaved { all: bool },
    CloseTab { has_next: bool },
    Uploaded { expanded: bool },
    ConnectFailed,
    AttachmentFailed { has_others: bool },
    Reply { group: bool },
    Node { remote: bool },
}

impl Navigation {
    pub fn choose(self) -> bool {
        self.choose_with(&Policy::from_variable("REMUDA_BROWSER_NAVIGATION_LUA"))
    }
    fn choose_with(self, policy: &Policy) -> bool {
        let (event, key, value, yes, no, native) = match self {
            Self::Threads { unread_only } => (
                "threads.open",
                "unread_only",
                unread_only,
                "threads.unread",
                "threads.all",
                unread_only,
            ),
            Self::ScheduleSaved { all } => (
                "schedule.saved",
                "all",
                all,
                "schedule.all",
                "schedule.session",
                all,
            ),
            Self::CloseTab { has_next } => (
                "document.closed",
                "has_next",
                has_next,
                "document.previous",
                "document.next",
                false,
            ),
            Self::Uploaded { expanded } => (
                "drive.uploaded",
                "expanded",
                expanded,
                "drive.expand",
                "drive.keep",
                true,
            ),
            Self::ConnectFailed => (
                "cluster.failed",
                "saved",
                true,
                "cluster.edit",
                "cluster.list",
                false,
            ),
            Self::AttachmentFailed { has_others } => (
                "attachment.failed",
                "has_others",
                has_others,
                "attachment.guide",
                "attachment.error",
                false,
            ),
            Self::Reply { group } => (
                "reply.selected",
                "group",
                group,
                "reply.focus",
                "reply.stay",
                true,
            ),
            Self::Node { remote } => (
                "node.open",
                "remote",
                remote,
                "node.keep_sidebar",
                "node.dismiss_sidebar",
                false,
            ),
        };
        policy
            .choice(event, (key, value), &[], &[(yes, true), (no, false)])
            .unwrap_or(native)
    }
}

/// Decoded once at workspace creation. Painting and typing never evaluate a script.
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub struct ViewPreferences {
    pub available_first: bool,
    pub unread_first: bool,
    pub participants_only: bool,
    pub compact_sidebar: bool,
    pub confirm_web: bool,
    pub dark: Option<bool>,
}

/// The native caller has resolved a session eligible for Conversation.
pub struct SessionOpen {
    pub compact: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveIntent {
    Native,
    Focus,
    DocumentOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOpenIntent {
    Native,
    Terminal,
    Conversation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewLayout {
    AlongsideConversation,
    DocumentOnly,
    FocusDocument,
    FocusConversation,
    Split {
        vertical: bool,
        chat_percent: u8,
        focus_chat: bool,
    },
}

/// Native identity is retained by the editor and never serialized to Lua.
#[derive(Clone, PartialEq, Eq)]
pub struct DraftTarget {
    pub message: String,
    thread: String,
    mailbox: Option<String>,
}

impl DraftTarget {
    pub fn new(m: &remuda_client_core::inbox::Message) -> Self {
        Self {
            message: m.message_id.clone(),
            thread: m.thread_id.clone(),
            mailbox: m.storage_node().map(str::to_owned),
        }
    }

    // The TUI keeps a distinct panel per Selection (peer, session, instance).
    // Unrouted messages within that panel belong to its single Inbox endpoint.
    pub fn panel_binding(&self, parent: Option<&Self>) -> Binding {
        if self.mailbox.is_none() && parent.is_some_and(|p| p.mailbox.is_none()) {
            return if parent == Some(self) {
                Binding::Same
            } else {
                Binding::Other
            };
        }
        self.binding(parent)
    }

    pub fn binding(&self, parent: Option<&Self>) -> Binding {
        match parent {
            None => Binding::None,
            Some(p) if self.mailbox.is_none() || p.mailbox.is_none() => Binding::Unknown,
            Some(p) if p == self => Binding::Same,
            Some(_) => Binding::Other,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    None,
    Same,
    Other,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DraftFacts {
    pub binding: Binding,
    pub has_text: bool,
    pub reply_capable: bool,
    pub unconfirmed: bool,
    pub pending: bool,
    pub group: bool,
    pub attachments: bool,
    pub attachment_pending: bool,
}

impl DraftFacts {
    fn expose(self, event: &mlua::Table) -> mlua::Result<()> {
        event.set(
            "binding",
            match self.binding {
                Binding::None => "none",
                Binding::Same => "same",
                Binding::Other => "other",
                Binding::Unknown => "unknown",
            },
        )?;
        event.set(
            "delivery",
            if self.unconfirmed {
                "uncertain"
            } else if self.pending {
                "pending"
            } else {
                "settled"
            },
        )?;
        event.set("has_text", self.has_text)?;
        event.set("reply_capable", self.reply_capable)?;
        event.set("group", self.group)?;
        event.set("attachments", self.attachments)?;
        event.set("attachment_pending", self.attachment_pending)
    }
}

/// Clones share the continuation, even when a native view holds the read
/// and its owner handles Back. Each transition still gets an isolated VM.
#[derive(Clone)]
struct Flow {
    // A new explicit review or dropping the route revokes earlier continuations.
    review_owner: Option<std::sync::Weak<()>>,
    parent: Option<Box<Flow>>,
    source: std::sync::Arc<[u8]>,
    state: std::sync::Arc<std::sync::Mutex<String>>,
}

impl Flow {
    fn new(source: Vec<u8>) -> Self {
        Self {
            review_owner: None,
            parent: None,
            source: source.into(),
            state: std::sync::Arc::new(std::sync::Mutex::new("idle".into())),
        }
    }

    fn current(&self) -> bool {
        self.review_owner
            .as_ref()
            .is_none_or(|owner| owner.upgrade().is_some())
    }

    fn controlled(&self) -> bool {
        matches!(self.header(), Some(b"-- controller:1" | b"-- controller:2"))
    }

    fn header(&self) -> Option<&[u8]> {
        self.source
            .split(|b| *b == b'\n')
            .nth(1)
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
    }

    // No autonomous loop. One native event admits at most one command.
    fn step(&self, kind: &str, key: &str, value: bool, allowed: &[&str]) -> Option<String> {
        self.transition(kind, key, value, None, allowed)
    }

    fn transition(
        &self,
        kind: &str,
        key: &str,
        value: bool,
        facts: Option<DraftFacts>,
        allowed: &[&str],
    ) -> Option<String> {
        if !self.current() {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        if *state == "stopped" {
            return None;
        }
        let decision = run(
            &self.source,
            kind,
            key,
            value,
            facts.map(Facts::Draft),
            &state,
            |result| {
                let Value::Table(table) = result else {
                    return None;
                };
                let Value::String(next) = table.raw_get::<Value>("state").ok()? else {
                    return None;
                };
                let Value::String(command) = table.raw_get::<Value>("command").ok()? else {
                    return None;
                };
                let next = next.to_str().ok()?;
                let command = command.to_str().ok()?;
                if !(1..=48).contains(&next.len())
                    || !next.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                    || !allowed.contains(&command.as_ref())
                {
                    return None;
                }
                Some((next.to_string(), command.to_string()))
            },
        )
        .flatten();
        let Some((next, command)) = decision else {
            *state = "stopped".into();
            return None;
        };
        // Cloned presentation handles may observe the same completion.
        *state = if self.header() == Some(b"-- controller:2")
            && matches!(kind, "review.closed" | "review.failed" | "review.cancelled")
        {
            "stopped".into()
        } else {
            next
        };
        #[cfg(test)]
        replay::record(&self.source, kind, &command, &state);
        Some(command)
    }
}

/// A synchronous view of one editor. Only facts reach Lua. The borrowed text
/// lets us compare revisions without copying draft contents into a continuation.
pub struct DraftSnapshot<'a> {
    pub target: DraftTarget,
    pub facts: DraftFacts,
    pub text: &'a str,
}

pub struct DraftController(Flow, Option<ReviewExit>);
#[must_use]
pub struct Resume<'a>(Flow, DraftSnapshot<'a>);

impl DraftController {
    pub fn decide(self, snapshot: DraftSnapshot<'_>) -> Option<Resume<'_>> {
        match self.1 {
            None => self.request("message.loaded", "loaded", snapshot),
            Some(exit) => self.request("review.returned", exit.key(), snapshot),
        }
    }

    fn request<'a>(
        &self,
        kind: &str,
        key: &str,
        snapshot: DraftSnapshot<'a>,
    ) -> Option<Resume<'a>> {
        let command = self.0.transition(
            kind,
            key,
            true,
            Some(snapshot.facts),
            &["resume_draft", "wait"],
        )?;
        (command == "resume_draft").then(|| Resume(self.0.clone(), snapshot))
    }
}

impl Resume<'_> {
    /// Called in the same UI turn. Focus never creates or readdresses a reply.
    /// The outcome can advance Lua state but cannot request another effect.
    pub fn apply(self, current: Option<DraftSnapshot<'_>>, focus: impl FnOnce()) {
        if !self.0.current() {
            return;
        }
        let result = match current {
            Some(now)
                if now.target == self.1.target
                    && now.text == self.1.text
                    && now.facts.binding == self.1.facts.binding =>
            {
                let f = now.facts;
                if f.binding != Binding::Same
                    || !f.reply_capable
                    || f.unconfirmed
                    || f.pending
                    || f.attachment_pending
                {
                    "draft.denied"
                } else {
                    focus();
                    "draft.applied"
                }
            }
            _ => "draft.stale",
        };
        self.0
            .step(result, "applied", result == "draft.applied", &["wait"]);
    }
}

/// Valid for one scoped Review read. A composing script is captured at click time.
#[derive(Default, Clone)]
pub struct ReviewPresentation(Option<Flow>);

/// Only a native, still-current target can satisfy a read command.
pub enum ReviewStart {
    Native,
    Read(ReviewPresentation),
    Confirm(ReviewScript),
    Cancel,
}

#[derive(Clone, Copy)]
pub enum ReviewExit {
    Failed,
    Closed,
    Cancelled,
}

impl ReviewExit {
    fn key(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    fn kind(self) -> &'static str {
        match self {
            ReviewExit::Failed => "review.failed",
            ReviewExit::Closed => "review.closed",
            ReviewExit::Cancelled => "review.cancelled",
        }
    }
}

impl ReviewPresentation {
    pub fn return_controller(&self, exit: ReviewExit) -> Option<DraftController> {
        let flow = self.0.as_ref()?;
        if flow.header() != Some(b"-- controller:2") {
            return None;
        }
        flow.step(exit.kind(), "finished", true, &["review.restore_origin"])?;
        let parent = flow.parent.as_deref()?;
        Some(DraftController(parent.clone(), Some(exit)))
    }

    pub fn resume_draft(&self, exit: ReviewExit) -> bool {
        let kind = exit.kind();
        self.0
            .as_ref()
            .filter(|source| source.header() != Some(b"-- controller:2"))
            .and_then(|source| {
                if source.controlled() {
                    let resume = source.step(
                        kind,
                        "finished",
                        true,
                        &["review.resume_draft", "review.restore_origin"],
                    )? == "review.resume_draft";
                    return match &source.parent {
                        Some(parent) => Some(
                            parent.step(
                                "review.returned",
                                "resume",
                                resume,
                                &["focus_draft", "wait"],
                            )? == "focus_draft",
                        ),
                        None => Some(resume),
                    };
                }
                evaluate(&source.source, kind, "finished", true, |a| {
                    a == b"review.resume_draft"
                })
            })
            .unwrap_or(false)
    }

    pub fn ready(&self) -> ReviewLayout {
        let Some(source) = self.0.as_ref() else {
            return ReviewLayout::AlongsideConversation;
        };
        if source.controlled() {
            return match source
                .step(
                    "review.ready",
                    "ready",
                    true,
                    &[
                        "review.document_only",
                        "review.focus_document",
                        "review.focus_chat",
                        "review.side_by_side",
                    ],
                )
                .as_deref()
            {
                Some("review.document_only") => ReviewLayout::DocumentOnly,
                Some("review.focus_document") => ReviewLayout::FocusDocument,
                Some("review.focus_chat") => ReviewLayout::FocusConversation,
                _ => ReviewLayout::AlongsideConversation,
            };
        }
        execute(
            &source.source,
            "review.ready",
            "ready",
            true,
            |result| match result {
                Value::Table(plan) => {
                    split_plan(&plan).unwrap_or(ReviewLayout::AlongsideConversation)
                }
                Value::String(action) => match action.as_bytes().as_ref() {
                    b"review.document_only" => ReviewLayout::DocumentOnly,
                    b"review.focus_document" => ReviewLayout::FocusDocument,
                    b"review.focus_chat" => ReviewLayout::FocusConversation,
                    _ => ReviewLayout::AlongsideConversation,
                },
                _ => ReviewLayout::AlongsideConversation,
            },
        )
        .unwrap_or(ReviewLayout::AlongsideConversation)
    }
}

// A bounded two-leaf grammar. No traversal of user-provided graphs.
fn split_plan(plan: &mlua::Table) -> Option<ReviewLayout> {
    let field = |table: &mlua::Table, key: &str| match table.raw_get::<Value>(key).ok()? {
        Value::String(s) => Some(s.to_str().ok()?.to_string()),
        _ => None,
    };
    if !matches!(plan.raw_get::<Value>("version").ok()?, Value::Integer(1))
        || field(plan, "back")? != "restore_origin"
    {
        return None;
    }
    let focus_chat = match field(plan, "focus")?.as_str() {
        "chat" => true,
        "document" => false,
        _ => return None,
    };
    let layout = plan.raw_get::<mlua::Table>("layout").ok()?;
    let vertical = match field(&layout, "split")?.as_str() {
        "vertical" => true,
        "horizontal" => false,
        _ => return None,
    };
    let children = layout.raw_get::<mlua::Table>("children").ok()?;
    if children.raw_len() != 2
        || children.raw_get::<String>(1).ok()? != "chat"
        || children.raw_get::<String>(2).ok()? != "document"
    {
        return None;
    }
    let chat_percent = match layout.raw_get::<Value>("chat_percent").ok()? {
        Value::Nil => 50,
        Value::Integer(n @ 30..=70) => u8::try_from(n).ok()?,
        _ => return None,
    };
    Some(ReviewLayout::Split {
        vertical,
        chat_percent,
        focus_chat,
    })
}

/// A notification may keep its review controller until explicit link selection.
#[derive(Default)]
pub struct NotificationRoute {
    active_review: Option<std::sync::Arc<()>>,
    pub session_chat: bool,
    pub review: Option<ReviewScript>,
    flow: Option<Flow>,
    confirm: bool,
}

impl NotificationRoute {
    pub fn draft_controller(&self) -> Option<DraftController> {
        let flow = self.flow.as_ref()?;
        (flow.header() == Some(b"-- controller:2")).then(|| DraftController(flow.clone(), None))
    }

    /// A matching v2 pair keeps the pinned source across explicit links.
    /// Never share child phase, and preserve one-shot behavior for older policies.
    pub fn review_for_link(&mut self) -> Option<ReviewScript> {
        if let Some(flow) = self.flow.as_ref().filter(|flow| {
            flow.header() == Some(b"-- controller:2")
                && self
                    .review
                    .as_ref()
                    .is_some_and(|review| review.0.source == flow.source)
        }) {
            let owner = std::sync::Arc::new(());
            let mut parent = flow.clone();
            parent.review_owner = Some(std::sync::Arc::downgrade(&owner));
            let mut child = Flow::new(flow.source.to_vec());
            child.review_owner = parent.review_owner.clone();
            child.parent = Some(Box::new(parent));
            self.active_review = Some(owner);
            return Some(ReviewScript(child));
        }
        let mut script = self.review.take()?;
        if let Some(flow) = &self.flow {
            if flow.source == script.0.source {
                script.0.parent = Some(Box::new(flow.clone()));
            }
        }
        Some(script)
    }

    /// Consuming the route keeps Back available even if the script fails.
    pub fn back_to_list(self) -> bool {
        self.flow.is_some_and(|flow| {
            flow.step(
                "message.back",
                "back",
                true,
                &["restore_origin", "show_list"],
            )
            .as_deref()
                == Some("show_list")
        })
    }

    pub fn needs_confirmation(&self) -> bool {
        self.confirm
    }

    pub fn confirm(&mut self) -> bool {
        std::mem::take(&mut self.confirm)
            && self.flow.as_ref().is_some_and(|flow| {
                flow.step(
                    "notification.confirmed",
                    "confirmed",
                    true,
                    &["open_thread"],
                )
                .is_some()
            })
    }

    pub fn thread_ready(&self) -> bool {
        !self.confirm
            && self.flow.as_ref().is_none_or(|flow| {
                flow.step("thread.ready", "ready", true, &["load_message", "wait"])
                    .as_deref()
                    == Some("load_message")
            })
    }

    pub fn focus_draft(&self, eligible: bool) -> bool {
        self.loaded(eligible, None)
    }

    pub fn loaded(&self, eligible: bool, facts: Option<DraftFacts>) -> bool {
        self.flow.as_ref().is_some_and(|flow| {
            flow.transition(
                "message.loaded",
                "can_reply",
                eligible,
                facts,
                &["wait", "focus_draft"],
            )
            .as_deref()
                == Some("focus_draft")
        }) && eligible
    }
}

pub struct ReviewScript(Flow);

impl ReviewScript {
    fn new(source: Vec<u8>) -> Self {
        Self(Flow::new(source))
    }

    pub fn start(self, wide: bool) -> ReviewStart {
        if self.0.controlled() {
            return match self
                .0
                .step(
                    "review.begin",
                    "wide",
                    wide,
                    &["review.read", "review.confirm", "review.cancel", "native"],
                )
                .as_deref()
            {
                Some("review.read") => ReviewStart::Read(ReviewPresentation(Some(self.0))),
                Some("review.confirm") => ReviewStart::Confirm(self),
                Some("native") => ReviewStart::Native,
                Some(_) => ReviewStart::Cancel,
                None if self.0.source.as_ref() != builtin().as_bytes() => {
                    Self::new(builtin().as_bytes().to_vec()).start(wide)
                }
                None => ReviewStart::Cancel,
            };
        }
        let action = evaluate(&self.0.source, "review.begin", "wide", wide, |a| match a {
            b"review.confirm" => ReviewStart::Confirm(Self(self.0.clone())),
            b"review.cancel" => ReviewStart::Cancel,
            b"review.read" => ReviewStart::Read(ReviewPresentation(Some(self.0.clone()))),
            b"review.compose" if wide => {
                ReviewStart::Read(ReviewPresentation(Some(self.0.clone())))
            }
            b"review.side_by_side" if wide => ReviewStart::Read(ReviewPresentation::default()),
            _ => ReviewStart::Native,
        });
        action.unwrap_or(ReviewStart::Native)
    }

    // Consume the pinned decision. An invalid continuation cannot start I/O.
    pub fn confirmed(self) -> Option<ReviewPresentation> {
        if self.0.controlled() {
            self.0
                .step("review.confirmed", "confirmed", true, &["review.read"])?;
            return Some(ReviewPresentation(Some(self.0)));
        }
        evaluate(&self.0.source, "review.confirmed", "confirmed", true, |a| {
            a == b"review.read"
        })?
        .then_some(ReviewPresentation(Some(self.0)))
    }

    pub fn cancel(self) -> ReviewPresentation {
        ReviewPresentation(Some(self.0))
    }

    pub fn cancelled(self) -> bool {
        self.cancel().resume_draft(ReviewExit::Cancelled)
    }

    pub fn begin(&self) -> Option<ReviewPresentation> {
        match Self(self.0.clone()).start(true) {
            ReviewStart::Read(plan) => Some(plan),
            _ => None,
        }
    }
}

/// Initial geometry only. Views still enforce viewport and interaction limits.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LayoutHints {
    pub terminal_percent: Option<u8>,
    pub sidebar_px: Option<u16>,
    pub tree_indent_px: Option<u8>,
    pub divider_px: Option<u8>,
    pub sidebar_divider_px: Option<u8>,
    pub sidebar_cols: Option<u8>,
    pub drive_sidebar_cols: Option<u8>,
}

impl LayoutHints {
    fn decode(value: Value, touch: bool) -> Self {
        let table = match value {
            Value::Table(table) => table,
            Value::String(preset) => {
                return Self {
                    terminal_percent: match preset.as_bytes().as_ref() {
                        b"layout.equal" => Some(50),
                        b"layout.read" => Some(40),
                        b"layout.work" => Some(60),
                        _ => None,
                    },
                    ..Self::default()
                }
            }
            _ => return Self::default(),
        };
        fn integer<T: TryFrom<i64>>(
            table: &mlua::Table,
            key: &str,
            min: i64,
            max: i64,
        ) -> Option<T> {
            match table.raw_get::<Value>(key).ok()? {
                Value::Integer(n) if (min..=max).contains(&n) => T::try_from(n).ok(),
                _ => None,
            }
        }
        Self {
            terminal_percent: integer(&table, "terminal_percent", 1, 99),
            sidebar_px: integer(&table, "sidebar_px", 208, 4096),
            tree_indent_px: integer(&table, "tree_indent_px", 0, 24),
            divider_px: integer(&table, "divider_px", if touch { 20 } else { 5 }, 48),
            sidebar_divider_px: integer(
                &table,
                "sidebar_divider_px",
                if touch { 20 } else { 5 },
                48,
            ),
            sidebar_cols: integer(&table, "sidebar_cols", 24, 255),
            drive_sidebar_cols: integer(&table, "drive_sidebar_cols", 24, 255),
        }
    }
}

/// A process-local Lua choice for an explicit workspace presentation action.
#[derive(PartialEq, Eq)]
pub struct Policy(PolicySource);

#[derive(PartialEq, Eq)]
enum PolicySource {
    Disabled,
    Bundled,
    File(PathBuf),
    Directory(PathBuf),
}

impl Policy {
    /// Use the built-in controller regardless of process-local overrides.
    pub fn bundled() -> Self {
        Self(PolicySource::Bundled)
    }

    pub fn new(path: Option<PathBuf>) -> Self {
        Self(
            path.filter(|path| path.is_absolute())
                .map_or(PolicySource::Disabled, PolicySource::File),
        )
    }

    pub fn from_variable(name: &str) -> Self {
        let policy = Self::resolve(std::env::var_os(name).map(PathBuf::from), || {
            std::env::var_os("REMUDA_WORKSPACE_LUA").map(PathBuf::from)
        });
        if policy == Self::bundled() {
            if let Some(dir) = std::env::var_os("REMUDA_WORKSPACE_LUA_DIR")
                .map(PathBuf::from)
                .filter(|d| d.is_absolute())
            {
                return Self(PolicySource::Directory(dir));
            }
        }
        policy
    }

    fn resolve(specific: Option<PathBuf>, shared: impl FnOnce() -> Option<PathBuf>) -> Self {
        // Explicit per-action overrides retain their old fallback even when invalid.
        match specific.or_else(shared) {
            Some(path) => Self::new(Some(path)),
            None => Self::bundled(),
        }
    }

    pub fn configured(&self) -> bool {
        self.0 != PolicySource::Disabled
    }

    pub fn session_open(&self, event: SessionOpen) -> SessionOpenIntent {
        self.reopen(event, None)
    }

    pub fn reopen(&self, event: SessionOpen, previous: Option<bool>) -> SessionOpenIntent {
        self.choice(
            "session.open",
            ("compact", event.compact),
            &[
                ("has_previous_mode", previous.is_some()),
                ("was_chat", previous == Some(true)),
            ],
            &[
                ("session.open_chat", SessionOpenIntent::Conversation),
                (
                    "session.restore_mode",
                    match previous {
                        Some(true) => SessionOpenIntent::Conversation,
                        Some(false) => SessionOpenIntent::Terminal,
                        None => SessionOpenIntent::Native,
                    },
                ),
            ],
        )
        .unwrap_or(SessionOpenIntent::Native)
    }

    pub fn view_preferences(&self, touch: bool) -> ViewPreferences {
        self.source()
            .and_then(|source| {
                execute(&source, "workspace.open", "touch", touch, |result| {
                    let Value::Table(table) = result else {
                        return None;
                    };
                    let flag =
                        |key: &str| matches!(table.raw_get::<Value>(key), Ok(Value::Boolean(true)));
                    Some(ViewPreferences {
                        available_first: flag("available_first"),
                        unread_first: flag("unread_first"),
                        participants_only: flag("participants_only"),
                        compact_sidebar: flag("compact_sidebar"),
                        confirm_web: flag("confirm_web"),
                        dark: match table.raw_get::<Value>("dark") {
                            Ok(Value::Boolean(v)) => Some(v),
                            _ => None,
                        },
                    })
                })
            })
            .flatten()
            .unwrap_or_default()
    }

    pub fn layout() -> Self {
        Self::from_variable("REMUDA_BROWSER_LAYOUT_LUA")
    }

    pub fn layout_hints(&self, touch: bool) -> LayoutHints {
        self.source()
            .and_then(|source| {
                execute(&source, "layout.open", "touch", touch, |value| {
                    LayoutHints::decode(value, touch)
                })
            })
            .unwrap_or_default()
    }

    pub fn terminal_percent(&self, touch: bool) -> Option<u8> {
        self.layout_hints(touch).terminal_percent
    }

    pub fn startup_hint(&self, missing: bool, stopped: bool) -> Option<&'static str> {
        self.choice(
            "startup.options",
            ("missing", missing),
            &[("stopped", stopped)],
            &[
                (
                    "startup.connect",
                    "Tip: choose 2 to connect without starting a local daemon.",
                ),
                (
                    "startup.versions",
                    "Tip: choose 3 to inspect installed versions before setup.",
                ),
            ],
        )
    }

    pub fn recovery() -> Self {
        Self::from_variable("REMUDA_BROWSER_RECOVERY_LUA")
    }

    pub fn line_notice(
        &self,
        outcome: remuda_core::workspace::line_submission::LineOutcome,
    ) -> Option<&'static str> {
        use remuda_core::workspace::line_submission::{LineOutcome, LineRejection};
        let native = outcome.failure_notice()?;
        let guided = self
            .choice(
                "line.failed",
                ("uncertain", outcome == LineOutcome::Unconfirmed),
                &[
                    ("busy", outcome == LineOutcome::Refused(LineRejection::Busy)),
                    (
                        "limited",
                        outcome == LineOutcome::Refused(LineRejection::RateLimited),
                    ),
                ],
                &[("line.guide", true), ("line.native", false)],
            )
            .unwrap_or(false);
        Some(if guided {
            match outcome {
                LineOutcome::Unconfirmed => {
                    "Input outcome unconfirmed · inspect the terminal before sending again"
                }
                LineOutcome::Refused(LineRejection::Busy) => {
                    "Line was not sent · session input busy · wait for input to finish"
                }
                LineOutcome::Refused(LineRejection::RateLimited) => {
                    "Line was not sent · input rate limited · wait before retrying"
                }
                LineOutcome::Written => return None,
            }
        } else {
            native
        })
    }

    pub fn select_live_after_exit(&self) -> bool {
        self.choice(
            "session.ended",
            ("has_live", true),
            &[],
            &[
                ("session.select_live", true),
                ("session.keep_snapshot", false),
            ],
        )
        .unwrap_or(false)
    }

    pub fn drive_open(&self) -> DriveIntent {
        self.choice(
            "drive.open",
            ("from_sidebar", true),
            &[],
            &[
                ("document.focus", DriveIntent::Focus),
                ("document.only", DriveIntent::DocumentOnly),
            ],
        )
        .unwrap_or(DriveIntent::Native)
    }

    pub fn alert_chat(&self, compact: bool, available: bool, remote: bool) -> bool {
        available
            && self
                .choice(
                    "alert.open",
                    ("compact", compact),
                    &[("chat_available", available), ("remote", remote)],
                    &[("alert.chat", true), ("alert.terminal", false)],
                )
                .unwrap_or(false)
    }

    fn choice<T: Copy>(
        &self,
        kind: &str,
        first: (&str, bool),
        flags: &[(&'static str, bool)],
        allowed: &[(&str, T)],
    ) -> Option<T> {
        run(
            &self.source()?,
            kind,
            first.0,
            first.1,
            Some(Facts::Flags(flags)),
            "",
            |value| {
                let Value::String(value) = value else {
                    return None;
                };
                allowed
                    .iter()
                    .find(|(key, _)| key.as_bytes() == value.as_bytes().as_ref())
                    .map(|(_, v)| *v)
            },
        )?
    }

    pub fn select(&self, key: &str, value: bool, action: &[u8]) -> bool {
        let kind = match action {
            b"session.open_chat" => "session.open",
            b"document.focus" => "drive.open",
            b"notification.session_chat" => "notification.open",
            _ => return false,
        };
        self.source()
            .and_then(|source| evaluate(&source, kind, key, value, |result| result == action))
            .unwrap_or(false)
    }

    pub fn notification(&self, compact: bool, review: &Self) -> NotificationRoute {
        let Some(source) = self.source() else {
            return NotificationRoute::default();
        };
        let flow = Flow::new(source.clone());
        if flow.controlled() {
            let command = flow.step(
                "notification.open",
                "compact",
                compact,
                &["open_thread", "confirm_thread", "open_overview"],
            );
            let Some(command) = command else {
                if source != builtin().as_bytes() {
                    let bundled = Self::bundled();
                    return bundled
                        .notification(compact, if self == review { &bundled } else { review });
                }
                return NotificationRoute::default();
            };
            return NotificationRoute {
                session_chat: command != "open_overview",
                review: if self == review {
                    Some(ReviewScript::new(source))
                } else {
                    review.source().map(ReviewScript::new)
                },
                flow: Some(flow),
                active_review: None,
                confirm: command == "confirm_thread",
            };
        }
        evaluate(&source, "notification.open", "compact", compact, |action| {
            NotificationRoute {
                session_chat: matches!(
                    action,
                    b"notification.session_chat" | b"notification.review"
                ),
                review: (action == b"notification.review")
                    .then(|| {
                        if self == review {
                            Some(ReviewScript::new(source.clone()))
                        } else {
                            review.source().map(ReviewScript::new)
                        }
                    })
                    .flatten(),
                ..NotificationRoute::default()
            }
        })
        .unwrap_or_default()
    }

    pub fn start_review(&self, pinned: Option<ReviewScript>, wide: bool) -> ReviewStart {
        pinned
            .or_else(|| self.source().map(ReviewScript::new))
            .map_or(ReviewStart::Native, |script| script.start(wide))
    }

    pub fn begin_review(&self) -> Option<ReviewPresentation> {
        ReviewScript::new(self.source()?).begin()
    }

    fn source(&self) -> Option<Vec<u8>> {
        let path = match &self.0 {
            PolicySource::Directory(dir) => {
                return Some(
                    bundle::external(dir)
                        .map(String::into_bytes)
                        .unwrap_or_else(|_| builtin().as_bytes().to_vec()),
                )
            }
            PolicySource::File(path) => path,
            PolicySource::Disabled => return None,
            PolicySource::Bundled => return Some(builtin().as_bytes().to_vec()),
        };
        if !path.metadata().ok()?.is_file() {
            return None;
        }
        let mut source = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_SOURCE_BYTES + 1)
            .read_to_end(&mut source)
            .ok()?;
        let line = source.split(|byte| *byte == b'\n').next()?;
        let header = line.strip_suffix(b"\r").unwrap_or(line);
        if header.starts_with(b"-- remuda-workspace:") && header != b"-- remuda-workspace:1" {
            return None;
        }
        (source.len() as u64 <= MAX_SOURCE_BYTES).then_some(source)
    }
}

fn evaluate<T>(
    source: &[u8],
    kind: &str,
    key: &str,
    value: bool,
    decode: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    execute(source, kind, key, value, |result| match result {
        Value::String(value) => Some(decode(value.as_bytes().as_ref())),
        _ => None,
    })
    .flatten()
}

fn execute<T>(
    source: &[u8],
    kind: &str,
    key: &str,
    value: bool,
    decode: impl FnOnce(Value) -> T,
) -> Option<T> {
    run(source, kind, key, value, None, "", decode)
}

enum Facts<'a> {
    Draft(DraftFacts),
    Flags(&'a [(&'static str, bool)]),
}

fn run<T>(
    source: &[u8],
    kind: &str,
    key: &str,
    value: bool,
    facts: Option<Facts<'_>>,
    state: &str,
    decode: impl FnOnce(Value) -> T,
) -> Option<T> {
    let lua = Lua::new_with(StdLib::NONE, LuaOptions::default()).ok()?;
    lua.set_memory_limit(MAX_LUA_BYTES).ok()?;
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(MAX_INSTRUCTIONS),
        |_, _| {
            Err(mlua::Error::RuntimeError(
                "presentation policy instruction limit".into(),
            ))
        },
    )
    .ok()?;
    let env = lua.create_table().ok()?;
    let event = lua.create_table().ok()?;
    event.set("kind", kind).ok()?;
    event.set(key, value).ok()?;
    match facts {
        Some(Facts::Draft(facts)) => facts.expose(&event).ok()?,
        Some(Facts::Flags(flags)) => {
            for &(name, flag) in flags {
                event.set(name, flag).ok()?;
            }
        }
        None => {}
    }
    if !state.is_empty() {
        env.set("state", state).ok()?;
    }
    env.set("event", event).ok()?;
    if kind == "review.ready" {
        let panes = lua.create_table().ok()?;
        panes.set("chat", "chat").ok()?;
        panes.set("document", "document").ok()?;
        env.set("panes", panes).ok()?;
        let caps = lua.create_table().ok()?;
        caps.set("split", true).ok()?;
        env.set("caps", caps).ok()?;
    }
    env.set(key, value).ok()?;
    let result: Value = lua
        .load(source)
        .set_mode(ChunkMode::Text)
        .set_environment(env)
        .eval()
        .ok()?;
    Some(decode(result))
}

#[cfg(test)]
pub(crate) struct TestPolicyFile(pub PathBuf);

#[cfg(test)]
impl TestPolicyFile {
    pub fn new(name: &str) -> Self {
        let suffix = getrandom::u64().unwrap();
        Self(std::env::temp_dir().join(format!("remuda-{name}-{suffix}.lua")))
    }
}

#[cfg(test)]
impl Drop for TestPolicyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_preferences_are_typed_and_captured_per_view() {
        let file = TestPolicyFile::new("view");
        let policy = Policy::new(Some(file.0.clone()));
        std::fs::write(&file.0,"if event.kind=='workspace.open' then return {available_first=true,unread_first=true,participants_only=event.touch,compact_sidebar=true,confirm_web=true,dark=false} end").unwrap();
        let first = policy.view_preferences(true);
        assert!(!policy.view_preferences(false).participants_only);
        std::fs::write(
            &file.0,
            "return {dark=1,available_first='true',confirm_web={}}",
        )
        .unwrap();
        assert_eq!(policy.view_preferences(true), ViewPreferences::default());
        assert_eq!(
            first,
            ViewPreferences {
                available_first: true,
                unread_first: true,
                participants_only: true,
                compact_sidebar: true,
                confirm_web: true,
                dark: Some(false)
            }
        );
        assert_eq!(
            Policy(PolicySource::Bundled).view_preferences(false),
            ViewPreferences::default()
        );
    }

    #[test]
    fn navigation_decisions_are_scoped_and_keep_native_fallbacks() {
        use Navigation::*;
        let file = TestPolicyFile::new("navigation");
        let policy = Policy::new(Some(file.0.clone()));
        for (decision, command, native) in [
            (Threads { unread_only: false }, "threads.unread", false),
            (ScheduleSaved { all: true }, "schedule.session", true),
            (CloseTab { has_next: true }, "document.previous", false),
            (Uploaded { expanded: false }, "drive.keep", true),
            (ConnectFailed, "cluster.edit", false),
            (
                AttachmentFailed { has_others: true },
                "attachment.guide",
                false,
            ),
            (Reply { group: true }, "reply.stay", true),
            (Node { remote: true }, "node.keep_sidebar", false),
        ] {
            assert_eq!(decision.choose_with(&Policy(PolicySource::Bundled)), native);
            std::fs::write(&file.0, format!("return '{command}'")).unwrap();
            assert_ne!(decision.choose_with(&policy), native);
            std::fs::write(&file.0, "return 'session.open_chat'").unwrap();
            assert_eq!(decision.choose_with(&policy), native);
        }
    }

    #[test]
    fn layout_fields_are_independent_bounded_integers() {
        let file = TestPolicyFile::new("layout-fields");
        let policy = Policy::new(Some(file.0.clone()));
        std::fs::write(
            &file.0,
            include_str!("../tests/fixtures/layout_fields.lua"),
        )
        .unwrap();
        assert_eq!(
            policy.layout_hints(false),
            LayoutHints {
                terminal_percent: Some(63),
                sidebar_px: Some(310),
                tree_indent_px: Some(0),
                divider_px: Some(11),
                sidebar_divider_px: Some(24),
                sidebar_cols: Some(37),
                drive_sidebar_cols: Some(32),
            }
        );
        let touch = policy.layout_hints(true);
        assert_eq!(touch.terminal_percent, Some(55));
        assert_eq!(touch.divider_px, None);
        assert_eq!(touch.sidebar_divider_px, Some(24));
        std::fs::write(&file.0, "return {terminal_percent=99, sidebar_px='310', tree_indent_px=-1, divider_px=49, sidebar_cols=256, drive_sidebar_cols=24.5}").unwrap();
        assert_eq!(
            policy.layout_hints(false),
            LayoutHints {
                terminal_percent: Some(99),
                ..LayoutHints::default()
            }
        );
        for bad in ["0", "100", "-1", "55.5", "'55'", "true", "0/0", "1/0", "{}"] {
            std::fs::write(&file.0, format!("return {{terminal_percent={bad}}}")).unwrap();
            assert_eq!(policy.terminal_percent(false), None);
        }
        assert_eq!(Policy::bundled().layout_hints(true).divider_px, Some(20));
        assert_eq!(Policy::bundled().terminal_percent(false), None);
    }

    #[test]
    fn layout_and_setup_accept_only_their_own_choices() {
        let file = TestPolicyFile::new("layout-options");
        let policy = Policy::new(Some(file.0.clone()));
        std::fs::write(&file.0,"if event.kind=='layout.open' and event.touch then return 'layout.read' end if event.missing then return 'startup.connect' end return 'layout.work'").unwrap();
        assert_eq!(policy.terminal_percent(true), Some(40));
        assert_eq!(policy.terminal_percent(false), Some(60));
        assert!(policy
            .startup_hint(true, false)
            .unwrap()
            .contains("choose 2"));
        assert_eq!(policy.startup_hint(false, true), None);
        std::fs::write(&file.0, "return 'startup.install'").unwrap();
        assert_eq!(policy.startup_hint(true, false), None);
        assert_eq!(policy.terminal_percent(true), None);
    }

    #[test]
    fn recovery_can_explain_but_not_replay_or_hide_input() {
        use remuda_core::workspace::line_submission::{LineOutcome::*, LineRejection::*};
        let file = TestPolicyFile::new("recovery");
        let policy = Policy::new(Some(file.0.clone()));
        std::fs::write(&file.0,"if event.kind=='line.failed' and (event.uncertain or event.limited or event.busy) then return 'line.guide' end").unwrap();
        assert_eq!(policy.line_notice(Written), None);
        for outcome in [Refused(Busy), Refused(RateLimited), Unconfirmed] {
            assert_ne!(policy.line_notice(outcome), outcome.failure_notice());
        }
        std::fs::write(&file.0, "return 'line.send'").unwrap();
        assert_eq!(
            policy.line_notice(Unconfirmed),
            Unconfirmed.failure_notice()
        );
    }

    #[test]
    fn restore_requires_the_exact_session_and_a_known_mode() {
        let mut modes = ModeHistory::default();
        let mut target = Selection {
            peer: None,
            name: "agent".into(),
            instance: "a".into(),
        };
        let file = TestPolicyFile::new("restore");
        std::fs::write(&file.0, "return 'session.restore_mode'").unwrap();
        let policy = Policy::new(Some(file.0.clone()));
        let decide = |m: &ModeHistory, key: &Selection| {
            policy.reopen(SessionOpen { compact: true }, m.previous(key))
        };
        assert_eq!(decide(&modes, &target), SessionOpenIntent::Native);
        modes.remember(&target, true);
        assert_eq!(decide(&modes, &target), SessionOpenIntent::Conversation);
        target.peer = Some("peer".into());
        assert_eq!(decide(&modes, &target), SessionOpenIntent::Native);
        target.peer = None;
        target.instance = "b".into();
        assert_eq!(decide(&modes, &target), SessionOpenIntent::Native);
        modes.remember(&target, false);
        assert_eq!(decide(&modes, &target), SessionOpenIntent::Terminal);
        target.instance = "a".into();
        assert_eq!(decide(&modes, &target), SessionOpenIntent::Native);
    }

    #[test]
    fn shared_controller_dispatches_only_the_current_event_and_respects_overrides() {
        let file = TestPolicyFile::new("shared");
        std::fs::write(&file.0, include_str!("../tests/fixtures/presentation_policy/shared_controller_dispatches_only_the_current_event_and_respects_overrides.lua")).unwrap();
        let policy = Policy::resolve(None, || Some(file.0.clone()));
        assert_eq!(
            policy.session_open(SessionOpen { compact: false }),
            SessionOpenIntent::Conversation
        );
        assert!(policy.select("from_sidebar", true, b"document.focus"));
        assert!(policy.select("compact", true, b"notification.session_chat"));
        assert_eq!(
            policy.begin_review().unwrap().ready(),
            ReviewLayout::DocumentOnly
        );
        let disabled = Policy::resolve(Some("relative".into()), || panic!("override ignored"));
        assert!(!disabled.configured());
    }

    #[test]
    fn review_split_accepts_only_the_registered_pair_and_bounded_size() {
        let script = "return {version=1,layout={split='vertical',children={panes.chat,panes.document},chat_percent=40},focus=panes.chat,back='restore_origin'}";
        let run = |s: &str| ReviewPresentation(Some(Flow::new(s.as_bytes().to_vec()))).ready();
        assert_eq!(
            run(script),
            ReviewLayout::Split {
                vertical: true,
                chat_percent: 40,
                focus_chat: true
            }
        );
        for invalid in [
            "version=2",
            "chat_percent=99",
            "panes.chat,panes.chat",
            "focus='removed'",
        ] {
            let key = invalid.split('=').next().unwrap();
            let replaced = match key {
                "version" => script.replace("version=1", invalid),
                "chat_percent" => script.replace("chat_percent=40", invalid),
                "focus" => script.replace("focus=panes.chat", invalid),
                _ => script.replace("panes.chat,panes.document", invalid),
            };
            assert_eq!(run(&replaced), ReviewLayout::AlongsideConversation);
        }
    }

    #[test]
    fn bundled_workspace_defaults_and_live_rollback_preserve_native_session_selection() {
        let bundled = Policy::resolve(None, || None);
        assert_eq!(
            bundled.session_open(SessionOpen { compact: false }),
            SessionOpenIntent::Native
        );
        assert_eq!(
            bundled
                .notification(false, &bundled)
                .review
                .unwrap()
                .begin()
                .unwrap()
                .ready(),
            ReviewLayout::FocusDocument
        );
        let file = TestPolicyFile::new("versioned");
        let user = Policy::resolve(None, || Some(file.0.clone()));
        for bad in [
            "-- remuda-workspace:2\nreturn 'session.open_chat'",
            "if ?",
            "while true do end",
        ] {
            std::fs::write(&file.0, bad).unwrap();
            assert_eq!(
                user.session_open(SessionOpen { compact: false }),
                SessionOpenIntent::Native
            );
        }
        std::fs::write(
            &file.0,
            "-- remuda-workspace:1\r\nreturn 'session.open_chat'",
        )
        .unwrap();
        assert_eq!(
            user.session_open(SessionOpen { compact: false }),
            SessionOpenIntent::Conversation
        );
        std::fs::write(&file.0, BUNDLED.as_bytes()).unwrap();
        assert_eq!(
            user.session_open(SessionOpen { compact: false }),
            SessionOpenIntent::Native
        );
    }

    #[test]
    fn notification_review_keeps_one_script_until_the_next_activation() {
        let file = TestPolicyFile::new("notification-review");
        let policy = Policy::new(Some(file.0.clone()));
        std::fs::write(
            &file.0,
            include_str!("../tests/fixtures/presentation_policy/review_document_only.lua"),
        )
        .unwrap();
        let route = policy.notification(false, &policy);
        std::fs::write(&file.0, "return 'default'").unwrap();
        assert_eq!(
            route.review.unwrap().begin().unwrap().ready(),
            ReviewLayout::DocumentOnly
        );
        assert!(policy.notification(false, &policy).review.is_none());
    }

    #[test]
    fn review_completion_uses_the_captured_script_and_native_split_fallback() {
        let fixture = TestPolicyFile::new("review-composition");
        let policy = Policy::new(Some(fixture.0.clone()));
        std::fs::write(
            &fixture.0,
            "if ready then return 'review.document_only' end return 'review.compose'",
        )
        .unwrap();
        let review = policy.begin_review().unwrap();
        std::fs::write(&fixture.0, "return 'review.side_by_side'").unwrap();
        assert_eq!(review.ready(), ReviewLayout::DocumentOnly);
        assert_eq!(
            policy.begin_review().unwrap().ready(),
            ReviewLayout::AlongsideConversation
        );
        std::fs::write(
            &fixture.0,
            "if ready then error('unavailable') end return 'review.compose'",
        )
        .unwrap();
        assert_eq!(
            policy.begin_review().unwrap().ready(),
            ReviewLayout::AlongsideConversation
        );
        std::fs::write(&fixture.0, "return 'review.document_only'").unwrap();
        assert!(policy.begin_review().is_none());
    }

    #[test]
    fn session_open_policy_accepts_only_the_typed_result_and_reads_each_edit() {
        let fixture = TestPolicyFile::new("policy");
        let file = &fixture.0;
        let policy = Policy::new(Some(file.clone()));
        assert_eq!(
            policy.session_open(SessionOpen { compact: true }),
            SessionOpenIntent::Native
        );
        std::fs::write(
            file,
            "if compact then return 'session.open_chat' end return 'default'",
        )
        .unwrap();
        assert_eq!(
            policy.session_open(SessionOpen { compact: true }),
            SessionOpenIntent::Conversation
        );
        assert_eq!(
            policy.session_open(SessionOpen { compact: false }),
            SessionOpenIntent::Native
        );

        for source in [
            "return true",
            "return 'session.open_terminal'",
            "return io.open('anything')",
            "while true do end",
            "local s = 'a'; while true do s = s .. s end",
            "syntax!",
        ] {
            std::fs::write(file, source).unwrap();
            assert_eq!(
                policy.session_open(SessionOpen { compact: true }),
                SessionOpenIntent::Native,
                "{source}"
            );
        }
        std::fs::write(file, vec![b' '; MAX_SOURCE_BYTES as usize + 1]).unwrap();
        assert_eq!(
            policy.session_open(SessionOpen { compact: true }),
            SessionOpenIntent::Native
        );
    }
}

#[test]
fn review_sequence_is_pinned_and_rejects_invalid_continuations() {
    let file = TestPolicyFile::new("flow");
    let policy = Policy::new(Some(file.0.clone()));
    std::fs::write(
        &file.0,
        include_str!("../tests/fixtures/presentation_policy/review_failed.lua"),
    )
    .unwrap();
    let ReviewStart::Confirm(wait) = policy.start_review(None, false) else {
        panic!()
    };
    std::fs::write(&file.0, "return 'review.confirm'").unwrap();
    let plan = wait.confirmed().unwrap();
    assert!(plan.resume_draft(ReviewExit::Failed));
    assert!(!plan.resume_draft(ReviewExit::Closed));
    let ReviewStart::Confirm(wait) = policy.start_review(None, true) else {
        panic!()
    };
    assert!(wait.confirmed().is_none());
    std::fs::write(&file.0, "return 'review.cancel'").unwrap();
    assert!(matches!(
        policy.start_review(None, true),
        ReviewStart::Cancel
    ));
}

#[test]
fn bundled_review_exits_are_scoped_to_their_phases() {
    for (state, accepted) in [
        ("idle", [false, false, false]),
        ("confirming", [false, false, true]),
        ("fetching", [true, true, true]),
        ("viewing", [true, false, false]),
        ("reading", [false, false, false]),
    ] {
        for (kind, allowed) in ["review.closed", "review.failed", "review.cancelled"]
            .into_iter()
            .zip(accepted)
        {
            let flow = Flow::new(BUNDLED.as_bytes().to_vec());
            *flow.state.lock().unwrap() = state.into();
            assert_eq!(
                flow.step(kind, "finished", true, &["review.restore_origin"])
                    .is_some(),
                allowed,
                "{state} / {kind}"
            );
        }
    }
}

#[cfg(test)]
use bundle::with_rules;

#[test]
fn bundled_domains_return_explicit_choices_before_native_fallback() {
    assert!(BUNDLED.len() as u64 <= MAX_SOURCE_BYTES);
    for (kind, key, yes, no) in [
        (
            "threads.open",
            "unread_only",
            "threads.unread",
            "threads.all",
        ),
        ("schedule.saved", "all", "schedule.all", "schedule.session"),
        (
            "document.closed",
            "has_next",
            "document.next",
            "document.previous",
        ),
        ("drive.uploaded", "expanded", "drive.expand", "drive.expand"),
        ("cluster.failed", "saved", "cluster.list", "cluster.list"),
        (
            "node.open",
            "remote",
            "node.dismiss_sidebar",
            "node.dismiss_sidebar",
        ),
        (
            "attachment.failed",
            "has_others",
            "attachment.error",
            "attachment.error",
        ),
        ("reply.selected", "group", "reply.focus", "reply.focus"),
        ("alert.open", "compact", "alert.terminal", "alert.terminal"),
        ("line.failed", "busy", "line.native", "line.native"),
        (
            "session.ended",
            "remote",
            "session.keep_snapshot",
            "session.keep_snapshot",
        ),
        ("unknown", "compact", "default", "default"),
    ] {
        for (flag, expected) in [(true, yes), (false, no)] {
            assert_eq!(
                evaluate(BUNDLED.as_bytes(), kind, key, flag, |action| action
                    == expected.as_bytes()),
                Some(true),
                "{kind} with {key}={flag}"
            );
        }
    }
}

#[cfg(test)]
#[path = "controllers/replay.rs"]
mod replay;

#[test]
fn invalid_workspace_sequences_stop_without_effects() {
    for script in [
        BUNDLED,
        "return {state='go',command='send'}",
        "while true do end",
    ] {
        let flow = Flow::new(script.as_bytes().to_vec());
        assert!(flow
            .step("message.loaded", "compact", false, &["focus_draft"])
            .is_none());
        assert!(flow
            .step("notification.open", "compact", false, &["open_thread"])
            .is_none());
    }
}

#[test]
fn controller_shares_review_state_with_back_and_never_replays_a_read() {
    let script = with_rules(
        include_str!("../tests/fixtures/presentation_policy/controller_shares_review_state_with_back_and_never_replays_a_read.lua"),
    );
    let start = || ReviewScript::new(script.as_bytes().to_vec()).start(true);
    let ReviewStart::Confirm(wait) = start() else {
        panic!()
    };
    assert!(wait.cancelled());
    let ReviewStart::Confirm(wait) = start() else {
        panic!()
    };
    let plan = wait.confirmed().unwrap();
    let exit = plan.clone();
    assert_eq!(plan.ready(), ReviewLayout::FocusDocument);
    assert!(exit.resume_draft(ReviewExit::Closed));
    assert!(!exit.resume_draft(ReviewExit::Closed));
    let ReviewStart::Confirm(wait) = start() else {
        panic!()
    };
    assert!(wait.confirmed().unwrap().resume_draft(ReviewExit::Failed));
}

#[test]
fn parent_resumes_after_review_and_selects_back_destination() {
    let file = TestPolicyFile::new("nested-return");
    let policy = Policy::new(Some(file.0.clone()));
    let script = with_rules(
        r#"
        transitions.reading["review.returned"] = move("returned", "focus_draft")
        transitions.returned = {["message.back"] = move("done", "show_list")}
    "#,
    );
    for exit in [
        ReviewExit::Closed,
        ReviewExit::Failed,
        ReviewExit::Cancelled,
    ] {
        std::fs::write(&file.0, &script).unwrap();
        let mut route = policy.notification(false, &policy);
        assert!(route.thread_ready());
        assert!(!route.focus_draft(true));
        std::fs::write(&file.0, "return 'default'").unwrap();
        let ReviewStart::Read(plan) = route.review_for_link().unwrap().start(true) else {
            panic!()
        };
        if matches!(exit, ReviewExit::Closed) {
            assert_eq!(plan.ready(), ReviewLayout::FocusDocument);
        }
        assert!(plan.resume_draft(exit));
        assert!(!plan.resume_draft(exit));
        assert!(route.back_to_list());
    }
}

#[test]
fn draft_scope_and_delivery_are_facts_not_legacy_permission() {
    let mut target = DraftTarget {
        message: "m".into(),
        thread: "t".into(),
        mailbox: None,
    };
    assert!(target.binding(Some(&target)) == Binding::Unknown);
    assert!(target.panel_binding(Some(&target)) == Binding::Same);
    target.mailbox = Some("one".into());
    let mut other = target.clone();
    other.mailbox = Some("two".into());
    assert!(target.binding(Some(&other)) == Binding::Other);
    let facts = DraftFacts {
        binding: Binding::Same,
        has_text: true,
        reply_capable: true,
        unconfirmed: true,
        pending: false,
        group: false,
        attachments: false,
        attachment_pending: false,
    };
    let flow=Flow::new(br#"if event.binding=='same' and event.has_text and event.delivery=='uncertain' and not event.can_reply and event.text==nil and event.message_id==nil then return {state='ok',command='focus_draft'} end"#.to_vec());
    let route = NotificationRoute {
        flow: Some(flow.clone()),
        ..Default::default()
    };
    assert!(!route.loaded(false, Some(facts)));
    assert_eq!(&*flow.state.lock().unwrap(), "ok");
}

#[test]
fn resume_is_bound_to_the_editor_and_reports_exactly_one_result() {
    for (change, expected) in [
        ("same", "applied"),
        ("edited", "stale"),
        ("switched", "stale"),
        ("closed", "stale"),
        ("revoked", "denied"),
        ("pending", "denied"),
        ("other", "denied"),
        ("uncertain", "denied"),
    ] {
        let flow = Flow::new(
            include_bytes!("../tests/fixtures/presentation_policy/resume_is_bound_to_the_editor_and_reports_exactly_one_result.lua")
                .to_vec(),
        );
        let snapshot = || DraftSnapshot {
            target: DraftTarget {
                message: "m".into(),
                thread: "t".into(),
                mailbox: Some("one".into()),
            },
            facts: DraftFacts {
                binding: if change == "other" {
                    Binding::Other
                } else {
                    Binding::Same
                },
                has_text: true,
                reply_capable: true,
                unconfirmed: false,
                pending: false,
                group: false,
                attachments: false,
                attachment_pending: false,
            },
            text: "existing",
        };
        let request = DraftController(flow.clone(), None)
            .decide(snapshot())
            .unwrap();
        let mut now = snapshot();
        match change {
            "edited" => now.text = "changed",
            "switched" => now.target.mailbox = Some("two".into()),
            "revoked" => now.facts.reply_capable = false,
            "pending" => now.facts.pending = true,
            "uncertain" => now.facts.unconfirmed = true,
            _ => {}
        }
        let mut focused = false;
        request.apply((change != "closed").then_some(now), || focused = true);
        assert_eq!(focused, change == "same");
        assert_eq!(&*flow.state.lock().unwrap(), expected);
    }
}

#[test]
fn review_returns_once_with_fresh_facts_to_the_pinned_controller() {
    let file = TestPolicyFile::new("resume-review");
    let policy = Policy::new(Some(file.0.clone()));
    let script = include_str!("../../gui/resume-reply.lua");
    for (exit, binding, focus) in [
        (ReviewExit::Closed, Binding::Same, true),
        (ReviewExit::Closed, Binding::Other, false),
        (ReviewExit::Closed, Binding::Unknown, false),
        (ReviewExit::Failed, Binding::Same, false),
        (ReviewExit::Cancelled, Binding::Same, false),
    ] {
        let snapshot = |binding| DraftSnapshot {
            target: DraftTarget {
                message: "m".into(),
                thread: "t".into(),
                mailbox: Some("one".into()),
            },
            facts: DraftFacts {
                binding,
                has_text: true,
                reply_capable: true,
                unconfirmed: false,
                pending: false,
                group: false,
                attachments: false,
                attachment_pending: false,
            },
            text: "existing",
        };
        std::fs::write(&file.0, script).unwrap();
        let mut route = policy.notification(false, &policy);
        assert!(route.thread_ready());
        assert!(route
            .draft_controller()
            .unwrap()
            .decide(snapshot(Binding::None))
            .is_none());
        std::fs::write(&file.0, "return 'default'").unwrap();
        let ReviewStart::Read(review) = route.review_for_link().unwrap().start(true) else {
            panic!()
        };
        if matches!(exit, ReviewExit::Closed) {
            assert_eq!(review.ready(), ReviewLayout::FocusDocument);
        }
        let controller = review.return_controller(exit).unwrap();
        assert!(review.clone().return_controller(exit).is_none());
        let mut focused = false;
        if let Some(resume) = controller.decide(snapshot(binding)) {
            resume.apply(Some(snapshot(binding)), || focused = true);
        }
        assert_eq!(focused, focus);
        // The policy on disk changed. B fails and a fresh explicit retry still
        // belongs to the original message. A late result cannot drive the parent.
        let start = |route: &mut NotificationRoute| {
            let ReviewStart::Read(plan) = route.review_for_link().unwrap().start(true) else {
                panic!()
            };
            plan
        };
        let late = start(&mut route);
        let failed = start(&mut route);
        assert!(late.return_controller(ReviewExit::Closed).is_none());
        assert!(failed
            .return_controller(ReviewExit::Failed)
            .unwrap()
            .decide(snapshot(Binding::Same))
            .is_none());
        let retry = start(&mut route);
        assert_eq!(retry.ready(), ReviewLayout::FocusDocument);
        let request = retry
            .return_controller(ReviewExit::Closed)
            .unwrap()
            .decide(snapshot(Binding::Same))
            .unwrap();
        let mut resumed = false;
        request.apply(Some(snapshot(Binding::Same)), || resumed = true);
        assert!(resumed);
        let orphan = start(&mut route);
        assert_eq!(
            &*route.flow.as_ref().unwrap().state.lock().unwrap(),
            "reading"
        );
        drop(route);
        assert!(orphan.return_controller(ReviewExit::Closed).is_none());
    }
}

#[test]
fn legacy_review_is_still_one_shot() {
    let policy = Policy(PolicySource::Bundled);
    let mut route = policy.notification(false, &policy);
    assert!(route.review_for_link().is_some());
    assert!(route.review_for_link().is_none());
}
