//! Terminal representation of the shared workspace Inbox.

use crate::document::decisions;
use crate::terminal::{
    input::composer::{ComposerAction, LineComposer},
    keybindings::Snapshot,
    text::strip_terminal_controls,
};
use crate::workspace::inbox::{Failure, Inbox, Message, Page, PageMove, Reply, Request, Selection};
use crate::workspace::presentation_policy::{
    DraftController, DraftFacts, DraftSnapshot, DraftTarget, ReviewExit, ReviewPresentation,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{
    collections::HashMap,
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const REFRESH: Duration = Duration::from_secs(4);

pub(super) struct Conversations {
    inbox: Option<Arc<dyn Inbox>>,
    panels: HashMap<Selection, Conversation>,
    active: Option<(Selection, Instant)>,
}

#[derive(PartialEq, Eq)]
pub(super) struct DocumentLink {
    pub target: Selection,
    message: String,
    thread: String,
    mailbox: Option<String>,
    pub uri: String,
}

impl Conversations {
    pub(super) fn new(inbox: Option<Arc<dyn Inbox>>) -> Self {
        Self {
            inbox,
            panels: HashMap::new(),
            active: None,
        }
    }

    pub(super) fn is_available(&self) -> bool {
        self.inbox.is_some()
    }

    pub(super) fn supports(&self, target: &Selection) -> bool {
        self.inbox
            .as_ref()
            .is_some_and(|inbox| inbox.supports(target))
    }

    pub(super) fn activate_supported(&mut self, target: Selection) {
        if self.supports(&target) {
            self.activate(target);
        }
    }

    pub(super) fn activate(&mut self, target: Selection) {
        self.panels.entry(target.clone()).or_default();
        self.active = Some((target, Instant::now()));
    }

    pub(super) fn active(&self) -> Option<&Selection> {
        self.active.as_ref().map(|(target, _)| target)
    }

    pub(super) fn deactivate(&mut self) {
        if let Some((target, _)) = self.active.take() {
            if let Some(panel) = self.panels.get_mut(&target) {
                panel.confirming = None;
                panel.leave_thread();
                if panel
                    .pending
                    .as_ref()
                    .is_some_and(|p| matches!(p.request, Request::Open(_)))
                {
                    panel.pending = None;
                    panel.route = None;
                }
            }
        }
    }

    pub(super) fn frame(&mut self, width: u16, height: u16) -> Option<String> {
        self.panel_frame(width, height, true)
    }

    pub(super) fn panel_frame(&mut self, width: u16, height: u16, tree: bool) -> Option<String> {
        let (target, refresh_at) = self.active.as_mut()?;
        let inbox = self.inbox.as_ref()?;
        let panel = self.panels.get_mut(target)?;
        panel.tick(target, inbox, refresh_at);
        Some(panel.render(target, width, height, tree))
    }

    pub(super) fn event(&mut self, event: Event, keymap: &Snapshot) -> Option<Exit> {
        let (target, refresh_at) = self.active.as_mut()?;
        let inbox = self.inbox.as_ref()?;
        self.panels
            .get_mut(target)?
            .event(event, target, inbox, keymap, refresh_at)
    }

    pub(super) fn take_review_script(
        &mut self,
    ) -> Option<crate::workspace::presentation_policy::ReviewScript> {
        let target = self.active()?.clone();
        self.panels
            .get_mut(&target)?
            .route
            .as_mut()?
            .review_for_link()
    }

    pub(super) fn document_link(&self) -> Option<DocumentLink> {
        let target = self.active()?;
        let panel = self.panels.get(target)?;
        let message = panel
            .opened
            .as_ref()
            .filter(|_| panel.mode == Mode::Reading)?;
        let uri = decisions::links(message)
            .into_iter()
            .nth(panel.link_index)?;
        Some(DocumentLink {
            target: target.clone(),
            message: message.message_id.clone(),
            thread: message.thread_id.clone(),
            mailbox: message.storage_node().map(str::to_owned),
            uri,
        })
    }

    pub(super) fn review_exit(&mut self, presentation: &ReviewPresentation, exit: ReviewExit) {
        if let Some((target, _)) = &self.active {
            if let Some(panel) = self.panels.get_mut(target) {
                if panel.mode == Mode::Reading {
                    if let Some(controller) = presentation.return_controller(exit) {
                        panel.resume_with(controller);
                    } else if presentation.resume_draft(exit) {
                        panel.start_reply();
                    }
                }
            }
        }
    }

    pub(super) fn notice(&mut self, message: String) {
        if let Some((target, _)) = &self.active {
            if let Some(panel) = self.panels.get_mut(target) {
                panel.notice = message;
            }
        }
    }
}

#[derive(Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Messages,
    Reading,
    Composing,
}

struct Pending {
    request: Request,
    result: mpsc::Receiver<Result<Reply, Failure>>,
}

struct Thread {
    id: String,
    session_page: Option<Page>,
    session_cursors: Vec<Option<u64>>,
    session_selection: usize,
}

#[derive(Default)]
struct Conversation {
    mode: Mode,
    page: Option<Page>,
    cursors: Vec<Option<u64>>,
    selected: usize,
    thread: Option<Thread>,
    opened: Option<Message>,
    scroll: usize,
    link_index: usize,
    draft: LineComposer,
    reply_to: Option<DraftTarget>,
    pending: Option<Pending>,
    notice: String,
    unconfirmed: bool,
    #[cfg(test)]
    test_policy: Option<crate::workspace::presentation_policy::Policy>,
    route: Option<crate::workspace::presentation_policy::NotificationRoute>,
    confirming: Option<(
        Message,
        crate::workspace::presentation_policy::NotificationRoute,
    )>,
}

pub(super) enum Exit {
    Terminal,
    Quit,
}

impl Conversation {
    fn tick(&mut self, target: &Selection, inbox: &Arc<dyn Inbox>, refresh_at: &mut Instant) {
        self.finish_request();
        if self.mode == Mode::Messages && Instant::now() >= *refresh_at && self.pending.is_none() {
            self.start(
                inbox,
                target,
                self.page_request(self.cursor(), PageMove::Current),
            );
            *refresh_at = Instant::now() + REFRESH;
        }
    }

    fn event(
        &mut self,
        event: Event,
        target: &Selection,
        inbox: &Arc<dyn Inbox>,
        keymap: &Snapshot,
        refresh_at: &mut Instant,
    ) -> Option<Exit> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                self.key(key, keymap, inbox, target, refresh_at)
            }
            Event::Paste(text) if self.mode == Mode::Composing && self.pending.is_none() => {
                self.draft.insert_text(&text);
                None
            }
            _ => None,
        }
    }

    fn cursor(&self) -> Option<u64> {
        self.cursors.last().copied().flatten()
    }

    fn message(&self) -> Option<&Message> {
        self.page.as_ref()?.messages.get(self.selected)
    }

    fn page_request(&self, after_seq: Option<u64>, movement: PageMove) -> Request {
        match &self.thread {
            Some(thread) => Request::Thread {
                thread_id: thread.id.clone(),
                after_seq,
                movement,
            },
            None => Request::Page(after_seq, movement),
        }
    }

    fn enter_thread(&mut self) -> Option<Request> {
        let message = self.message()?;
        let id = message.thread_id.clone();
        self.thread = Some(Thread {
            id,
            session_page: self.page.take(),
            session_cursors: std::mem::take(&mut self.cursors),
            session_selection: std::mem::take(&mut self.selected),
        });
        Some(self.page_request(None, PageMove::Current))
    }

    fn leave_thread(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        self.page = thread.session_page;
        self.cursors = thread.session_cursors;
        self.selected = thread.session_selection;
        self.mode = Mode::Messages;
        self.pending = None;
        self.route = None;
        self.notice.clear();
    }

    fn start(&mut self, inbox: &Arc<dyn Inbox>, target: &Selection, request: Request) {
        if self.pending.is_some() {
            return;
        }
        if request.page_movement().is_none() {
            self.notice.clear();
        }
        if let Request::Open(id) = &request {
            use crate::workspace::presentation_policy::Policy;
            let Some(message) = self.message().filter(|m| &m.message_id == id).cloned() else {
                return;
            };
            let route = if let Some((original, mut route)) = self.confirming.take() {
                if !original.same_message(&message)
                    || original.thread_id != message.thread_id
                    || !route.confirm()
                {
                    self.notice = "Message changed. Select it again.".into();
                    return;
                }
                route
            } else {
                let policy = Policy::from_variable("REMUDA_BROWSER_REPLY_OPEN_LUA");
                #[cfg(test)]
                let policy = self.test_policy.as_ref().unwrap_or(&policy);
                let review = &Policy::from_variable("REMUDA_BROWSER_REVIEW_LUA");
                #[cfg(test)]
                let review = self.test_policy.as_ref().unwrap_or(review);
                let route = policy.notification(false, review);
                if route.needs_confirmation() {
                    self.confirming = Some((message, route));
                    self.notice = "Open this message? Enter confirms · Esc cancels".into();
                    return;
                }
                route
            };
            if !route.thread_ready() {
                self.notice = "Message open stopped by workspace controller.".into();
                return;
            }
            self.route = Some(route);
        }
        let (reply, result) = mpsc::channel();
        let job = request.clone();
        let inbox = Arc::clone(inbox);
        let target = target.clone();
        match std::thread::Builder::new().spawn(move || {
            let _ = reply.send(job.execute(&*inbox, &target));
        }) {
            Ok(_) => self.pending = Some(Pending { request, result }),
            Err(error) => self.notice = format!("Could not start inbox request: {error}"),
        }
    }

    fn finish_request(&mut self) {
        let Some(pending) = &self.pending else { return };
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(Failure {
                message: "Inbox request stopped. Check the conversation before retrying.".into(),
                uncertain: matches!(pending.request, Request::Send { .. }),
            }),
        };
        let request = self.pending.take().unwrap().request;
        match result {
            Ok(Reply::Page(page)) => self.set_page(request, page),
            Ok(Reply::Opened(message)) => {
                if !matches!(&request, Request::Open(id) if id == &message.message_id)
                    || !self.page.as_ref().is_some_and(|page| {
                        page.messages.iter().any(|row| {
                            row.message_id == message.message_id
                                && row.thread_id == message.thread_id
                                && row.storage_node() == message.storage_node()
                        })
                    })
                {
                    self.route = None;
                    self.notice = "Inbox changed. Refresh and select the message again.".into();
                    return;
                }
                if let Some(row) = self.page.as_mut().and_then(|page| {
                    page.messages
                        .iter_mut()
                        .find(|row| row.message_id == message.message_id)
                }) {
                    row.is_read = message.is_read;
                }
                self.opened = Some(*message);
                self.scroll = 0;
                self.link_index = 0;
                self.mode = Mode::Reading;
                if self.thread.is_some() {
                    return;
                }
                if let Some(controller) = self.route.as_ref().and_then(|r| r.draft_controller()) {
                    self.resume_with(controller);
                } else {
                    let eligible = !self.unconfirmed
                        && self.opened.as_ref().is_some_and(|m| {
                            m.can_reply()
                                && (self.draft.text().is_empty()
                                    || self.reply_to.as_ref().map(|p| &p.message)
                                        == Some(&m.message_id))
                        });
                    if self
                        .route
                        .as_ref()
                        .is_some_and(|r| r.loaded(eligible, self.draft_facts()))
                    {
                        self.start_reply();
                    }
                }
            }
            Ok(Reply::Sent { queued, .. }) => {
                if matches!(request, Request::Send { text, .. } if self.draft.text() == text) {
                    self.draft.clear();
                }
                self.reply_to = None;
                self.mode = Mode::Messages;
                self.notice = if queued {
                    "Message queued"
                } else {
                    "Message sent"
                }
                .into();
            }
            Ok(Reply::ThreadRoster(_) | Reply::ParticipantRemoved) => {}
            Err(failure) => {
                self.unconfirmed |= failure.uncertain;
                self.notice = failure.message;
            }
        }
    }

    fn set_page(&mut self, request: Request, page: Page) {
        let Some((cursor, movement)) = request.page_movement() else {
            return;
        };
        let selected = match movement {
            PageMove::Current => self.message().and_then(|message| {
                page.messages
                    .iter()
                    .position(|row| row.message_id == message.message_id)
            }),
            PageMove::Older => {
                self.cursors.pop();
                None
            }
            PageMove::Newer => {
                self.cursors.push(cursor);
                None
            }
        };
        self.selected = selected.unwrap_or(0);
        self.page = Some(page);
    }

    fn key(
        &mut self,
        key: KeyEvent,
        keymap: &Snapshot,
        inbox: &Arc<dyn Inbox>,
        target: &Selection,
        refresh_at: &mut Instant,
    ) -> Option<Exit> {
        if key.code != KeyCode::Enter && self.confirming.take().is_some() {
            self.notice.clear();
            if key.code == KeyCode::Esc {
                return None;
            }
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c' | 'C') if ctrl => return Some(Exit::Quit),
            KeyCode::F(7) if key.modifiers.is_empty() => return Some(Exit::Terminal),
            KeyCode::F(5) if key.modifiers.is_empty() && self.mode == Mode::Messages => {
                *refresh_at = Instant::now();
                return None;
            }
            KeyCode::Esc | KeyCode::Char('\\') if key.code == KeyCode::Esc || ctrl => {
                return self.back();
            }
            _ => {}
        }
        match self.mode {
            Mode::Messages => self.list_key(key, inbox, target),
            Mode::Reading => self.reading_key(key, inbox, target),
            Mode::Composing => self.compose_key(key, keymap, inbox, target),
        }
        None
    }

    fn back(&mut self) -> Option<Exit> {
        self.mode = match self.mode {
            Mode::Messages if self.thread.is_some() => {
                self.leave_thread();
                return None;
            }
            Mode::Messages => return Some(Exit::Terminal),
            Mode::Reading => {
                if let Some(route) = self.route.take() {
                    // The list is already the origin of TUI message selection.
                    route.back_to_list();
                }
                Mode::Messages
            }
            Mode::Composing if self.reply_to.is_some() => Mode::Reading,
            Mode::Composing => Mode::Messages,
        };
        None
    }

    fn list_key(&mut self, key: KeyEvent, inbox: &Arc<dyn Inbox>, target: &Selection) {
        let count = self.page.as_ref().map_or(0, |page| page.messages.len());
        let request = match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(count.saturating_sub(1));
                None
            }
            KeyCode::Enter => self
                .message()
                .map(|message| Request::Open(message.message_id.clone())),
            KeyCode::Char('t')
                if self.pending.is_none() && !self.unconfirmed && self.thread.is_none() =>
            {
                self.enter_thread()
            }
            KeyCode::PageDown => self
                .page
                .as_ref()
                .and_then(|page| page.next_after_seq)
                .map(|cursor| self.page_request(Some(cursor), PageMove::Newer)),
            KeyCode::PageUp if !self.cursors.is_empty() => {
                let previous = match self.cursors.as_slice() {
                    [.., previous, _] => *previous,
                    _ => None,
                };
                Some(self.page_request(previous, PageMove::Older))
            }
            KeyCode::Char('m') if self.pending.is_none() && self.thread.is_none() => {
                self.mode = Mode::Composing;
                self.notice.clear();
                None
            }
            KeyCode::Char('c') if self.unconfirmed => {
                self.unconfirmed = false;
                self.notice.clear();
                None
            }
            _ => None,
        };
        if let Some(request) = request {
            self.start(inbox, target, request);
        }
    }

    fn next_action(&self) -> Option<(usize, &Message)> {
        let mut actions =
            decisions::next_actions(self.opened.as_ref()?, &self.page.as_ref()?.messages);
        let action = actions.next()?;
        actions.next().is_none().then_some(action)
    }

    fn reading_key(&mut self, key: KeyEvent, inbox: &Arc<dyn Inbox>, target: &Selection) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
            KeyCode::Char('[') if key.modifiers.is_empty() => {
                self.link_index = self.link_index.saturating_sub(1);
            }
            KeyCode::Char(']') if key.modifiers.is_empty() => {
                let count = self
                    .opened
                    .as_ref()
                    .map_or(0, |message| decisions::links(message).len());
                self.link_index = (self.link_index + 1).min(count.saturating_sub(1));
            }
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
            KeyCode::Char('a') if key.modifiers.is_empty() && self.pending.is_none() => {
                if let Some((index, action)) = self.next_action() {
                    let open = Request::Open(action.message_id.clone());
                    self.selected = index;
                    self.start(inbox, target, open);
                }
            }
            KeyCode::Char('r') => self.start_reply(),
            _ => {}
        }
    }

    fn resume_with(&mut self, controller: DraftController) {
        if self.thread.is_some() {
            return;
        }
        let Some(message) = self.opened.as_ref() else {
            return;
        };
        let Some(facts) = self.draft_facts() else {
            return;
        };
        let Some(resume) = controller.decide(DraftSnapshot {
            target: DraftTarget::new(message),
            facts,
            text: self.draft.text(),
        }) else {
            return;
        };
        let current = self
            .draft_facts()
            .filter(|_| self.mode == Mode::Reading)
            .map(|facts| DraftSnapshot {
                target: DraftTarget::new(message),
                facts,
                text: self.draft.text(),
            });
        resume.apply(current, || self.mode = Mode::Composing);
    }

    fn draft_facts(&self) -> Option<DraftFacts> {
        let m = self.opened.as_ref()?;
        Some(DraftFacts {
            binding: DraftTarget::new(m).panel_binding(self.reply_to.as_ref()),
            has_text: !self.draft.text().is_empty(),
            reply_capable: m.can_reply(),
            unconfirmed: self.unconfirmed,
            pending: self.pending.is_some(),
            group: false,
            attachments: false,
            attachment_pending: false,
        })
    }

    fn start_reply(&mut self) {
        if self.thread.is_some() {
            return;
        }
        if let Some(message) = self.opened.as_ref().filter(|m| m.can_reply()) {
            let parent = &message.message_id;
            if self.draft.text().is_empty()
                || self.reply_to.as_ref().map(|p| &p.message) == Some(parent)
            {
                self.reply_to = Some(DraftTarget::new(message));
                self.mode = Mode::Composing;
                self.notice.clear();
            } else {
                self.notice = "Finish or clear the current draft before replying here.".into();
            }
        }
    }

    fn compose_key(
        &mut self,
        key: KeyEvent,
        keymap: &Snapshot,
        inbox: &Arc<dyn Inbox>,
        target: &Selection,
    ) {
        if self.pending.is_some() {
            return;
        }
        match self.draft.handle_key(key, keymap) {
            ComposerAction::Detach => {
                self.back();
            }
            ComposerAction::Submit(_)
                if !self.unconfirmed && !self.draft.text().trim().is_empty() =>
            {
                self.start(
                    inbox,
                    target,
                    Request::Send {
                        subject: None,
                        text: self.draft.text().into(),
                        reply_to: self.reply_to.as_ref().map(|p| p.message.clone()),
                    },
                );
            }
            _ => {}
        }
    }

    fn render(&mut self, target: &Selection, width: u16, height: u16, workspace: bool) -> String {
        let width = usize::from(width.max(1));
        let body = usize::from(height.saturating_sub(3));
        let mut title = if self.thread.is_some() {
            format!("Thread · {}", target.name)
        } else {
            format!("Conversation · {}", target.name)
        };
        if let Some(peer) = target.peer.as_deref() {
            title.push_str(" · ");
            title.push_str(&crate::cluster::membership::addressing::node_label(peer));
        }
        let help = match self.mode {
            Mode::Messages if self.unconfirmed => {
                "↑↓ select · Enter open · c reviewed delivery · F7 terminal"
            }
            Mode::Messages if self.thread.is_some() => {
                "↑↓ select · Enter open · PgUp/PgDn pages · Esc conversation"
            }
            Mode::Messages => {
                "↑↓ select · Enter open · t thread · m compose · PgUp/PgDn pages · F7 terminal"
            }
            Mode::Reading if self.thread.is_some() => "↑↓ scroll · Esc thread · F7 terminal",
            Mode::Reading if self.opened.as_ref().is_some_and(Message::can_reply) => {
                "↑↓ scroll · r reply · Esc messages · F7 terminal"
            }
            Mode::Reading => "↑↓ scroll · Esc messages · F7 terminal",
            Mode::Composing => "Enter send · Esc back · F7 terminal",
        };
        let mut lines = vec![plain_row(&title, width)];
        if body > 0 {
            lines.extend(match self.mode {
                Mode::Messages => self.render_messages(width, body),
                Mode::Reading => self.render_opened(width, body),
                Mode::Composing => self.draft.display_lines(
                    if self.reply_to.is_some() {
                        "Reply › "
                    } else {
                        "Message › "
                    },
                    width,
                    body,
                ),
            });
        }
        lines.resize(body + 1, String::new());
        let document_help = (self.mode == Mode::Reading)
            .then(|| {
                let message = self.opened.as_ref()?;
                let links = decisions::links(message);
                let uri = links.get(self.link_index)?;
                use remuda_client_core::terminal_links::Target;
                let Target::Drive(link) = Target::parse(uri)? else {
                    return None;
                };
                let kind = if link.evidence.is_some() {
                    "evidence"
                } else {
                    "document (unverified)"
                };
                let next = if self.next_action().is_some() {
                    " · a next action"
                } else {
                    ""
                };
                Some(format!(
                    "d open {kind} {}/{} · [ ] select{next} · {}",
                    self.link_index + 1,
                    links.len(),
                    crate::workspace::tui::documents::filename(&link.document.path),
                ))
            })
            .flatten();
        let status = if self.pending.is_some() {
            "Working…"
        } else if self.notice.is_empty() {
            document_help.as_deref().unwrap_or("")
        } else {
            &self.notice
        };
        lines.push(plain_row(status, width));
        let help = if workspace {
            format!("{help} · F6 tree")
        } else {
            help.to_owned()
        };
        lines.push(plain_row(&help, width));
        lines.truncate(usize::from(height));
        lines.join("\r\n")
    }

    fn render_messages(&self, width: usize, height: usize) -> Vec<String> {
        let Some(page) = &self.page else {
            return Vec::new();
        };
        if page.messages.is_empty() {
            return vec![plain_row(
                if self.thread.is_some() {
                    "No messages in this thread."
                } else {
                    "No messages. Press m to start a conversation."
                },
                width,
            )];
        }
        let start = self.selected.saturating_sub(height.saturating_sub(1));
        page.messages
            .iter()
            .enumerate()
            .skip(start)
            .take(height)
            .map(|(i, message)| {
                plain_row(
                    &format!(
                        "{}{} {} · {}",
                        if i == self.selected { '›' } else { ' ' },
                        if message.is_read { ' ' } else { '•' },
                        message.from.alias,
                        message.subject
                    ),
                    width,
                )
            })
            .collect()
    }

    fn render_opened(&mut self, width: usize, height: usize) -> Vec<String> {
        let Some(message) = &self.opened else {
            return Vec::new();
        };
        let mut rows = vec![
            plain_row(&message.subject, width),
            plain_row(
                &format!("{} · {}", message.from.alias, message.created_at),
                width,
            ),
            String::new(),
        ];
        if decisions::evidence(message).is_some() {
            rows.push(plain_row("Decision · evidence recorded", width));
        }
        for line in decisions::body(message).lines() {
            rows.extend(plain_lines(line, width));
        }
        self.scroll = self.scroll.min(rows.len().saturating_sub(height));
        rows.into_iter().skip(self.scroll).take(height).collect()
    }
}

pub(super) fn plain_row(text: &str, width: usize) -> String {
    plain_lines(text, width)
        .into_iter()
        .next()
        .unwrap_or_default()
}

pub(super) fn plain_lines(text: &str, width: usize) -> Vec<String> {
    let mut result = vec![String::new()];
    let mut used = 0;
    for cluster in strip_terminal_controls(text).graphemes(true) {
        let cells = UnicodeWidthStr::width(cluster);
        if cells > width {
            continue;
        }
        if used + cells > width {
            result.push(String::new());
            used = 0;
        }
        result.last_mut().unwrap().push_str(cluster);
        used += cells;
    }
    result
}

#[cfg(test)]
impl Conversations {
    pub(super) fn check_deferred_open(&mut self, keymap: &Snapshot, review: impl Fn(&mut Self)) {
        use crate::{test_support::TestPolicyFile, workspace::presentation_policy::Policy};
        let target = self.active().unwrap().clone();
        let file = TestPolicyFile::new("deferred-message");
        std::fs::write(
            &file.0,
            include_str!("../../../tests/fixtures/deferred.lua"),
        )
        .unwrap();
        self.panels.get_mut(&target).unwrap().test_policy = Some(Policy::new(Some(file.0.clone())));
        let press = |this: &mut Self, key| {
            this.event(Event::Key(KeyEvent::new(key, KeyModifiers::NONE)), keymap);
        };
        press(self, KeyCode::Enter);
        assert!(self.panels[&target].pending.is_none());
        press(self, KeyCode::Esc);
        assert!(self.panels[&target].confirming.is_none());
        press(self, KeyCode::Enter);
        std::fs::write(&file.0, "return 'default'").unwrap();
        press(self, KeyCode::Enter);
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.panels[&target].mode != Mode::Composing {
            self.frame(70, 24);
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(
            self.panels[&target]
                .reply_to
                .as_ref()
                .map(|p| p.message.as_str()),
            Some("review-msg")
        );
        press(self, KeyCode::Esc);
        press(self, KeyCode::Esc);
        self.panels
            .get_mut(&target)
            .unwrap()
            .draft
            .insert_text("unfinished");
        let script = include_str!("../../../../gui/resume-reply.lua");

        for resume in [false, true] {
            std::fs::write(
                &file.0,
                if resume {
                    script.to_owned()
                } else {
                    script.replace(
                        r#"["message.loaded"] = reply"#,
                        r#"["message.loaded"] = wait"#,
                    )
                },
            )
            .unwrap();
            press(self, KeyCode::Enter);
            while self.panels[&target].pending.is_some() {
                self.frame(70, 24);
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert_eq!(self.panels[&target].mode == Mode::Composing, resume);
            assert_eq!(self.panels[&target].draft.text(), "unfinished");
            if resume {
                for link in ["notes.md", "second.md"] {
                    press(self, KeyCode::Esc);
                    if link == "second.md" {
                        press(self, KeyCode::Char(']'));
                    }
                    assert!(self.document_link().unwrap().uri.ends_with(link));
                    review(self);
                    assert!(self.panels[&target].mode == Mode::Composing);
                    assert_eq!(self.panels[&target].draft.text(), "unfinished");
                }
                press(self, KeyCode::Esc);
            }
            press(self, KeyCode::Esc);
        }
        self.panels.get_mut(&target).unwrap().draft.clear();
        self.panels.get_mut(&target).unwrap().test_policy = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(thread: &str, message: &str, cursor: Option<u64>) -> Page {
        serde_json::from_value(serde_json::json!({
            "messages": [{
                "message_id": message, "thread_id": thread, "subject": "Review",
                "created_at": "2026-01-01", "text": "Reply",
                "from": {"id": "alice", "host": "local", "alias": "alice", "session": "alice"},
                "to": {"id": "operator", "host": "local", "alias": "operator", "session": "operator"},
                "is_read": false
            }],
            "next_after_seq": cursor
        }))
        .unwrap()
    }

    #[test]
    fn thread_navigation_uses_its_own_pages_and_restores_the_session_list() {
        let mut panel = Conversation {
            page: Some(page("original", "reply-from-a", Some(9))),
            cursors: vec![Some(6)],
            ..Conversation::default()
        };
        let request = panel.enter_thread().unwrap();
        assert!(
            matches!(&request, Request::Thread { thread_id, after_seq: None, .. }
            if thread_id == "original")
        );
        panel.set_page(request, page("original", "handoff-to-b", Some(18)));
        let newer = panel.page_request(Some(18), PageMove::Newer);
        assert!(
            matches!(&newer, Request::Thread { thread_id, after_seq: Some(18), .. }
            if thread_id == "original")
        );
        panel.set_page(newer, page("original", "result-from-b", None));
        assert_eq!(panel.message().unwrap().message_id, "result-from-b");
        assert_eq!(panel.cursor(), Some(18));
        assert!(panel.back().is_none());
        let restored = panel.message().unwrap();
        assert_eq!(restored.message_id, "reply-from-a");
        assert!(!restored.is_read);
        assert_eq!(panel.cursor(), Some(6));
        assert!(matches!(panel.back(), Some(Exit::Terminal)));
    }
}
