//! Chat over the connected daemon's shared Inbox History.

pub(super) mod compose;
mod invite;
mod participants;
mod removal;
mod reply;

use super::conversation::{plain_lines, plain_row};
use crate::cluster::membership::addressing::node_label;
use crate::terminal::keybindings::Snapshot;
use compose::Compose;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind};
use participants::Participants;
use removal::Removal;
use remuda_client_core::inbox::{
    group_reply_parent, topics, Coverage, Failure, HistoryCursor, HistoryDirection, Inbox,
    InboxSource, Message, Page, Reply, Request, Selection, WorkspaceHistory, WorkspaceInboxOp,
};
use reply::{Parent, Reply as ReplyDraft};
use std::{
    collections::{BTreeMap, HashSet},
    io::{self, Write},
    sync::{mpsc, Arc},
};

fn shortcut(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press && key.code == KeyCode::F(8) && key.modifiers.is_empty()
}

pub(super) struct Overview {
    inbox: Option<Arc<dyn Inbox>>,
    view: Option<View>,
    job: Option<Job>,
    thread: Option<Thread>,
    thread_job: Option<ThreadJob>,
    reply: Option<ReplyDraft>,
    removal: Option<Removal>,
    chat: Option<Compose>,
    topic: Option<Compose>,
    forward: Option<Compose>,
}

struct Job {
    answer: mpsc::Receiver<io::Result<WorkspaceHistory>>,
    read: Read,
    discard: bool,
}

#[derive(Clone)]
struct Read {
    direction: HistoryDirection,
    only_sources: Option<Vec<String>>,
}

#[derive(Default)]
struct View {
    page: Page,
    cursors: BTreeMap<String, HistoryCursor>,
    coverage: BTreeMap<String, (Coverage, HistoryDirection)>,
    rows: Vec<Row>,
    next: Option<Read>,
    retry: Option<Read>,
    error: Option<String>,
    unread: bool,
    offset: usize,
    selected: usize,
}

struct Row {
    text: String,
    unread: bool,
    target: Option<ThreadTarget>,
}

#[derive(Clone)]
struct ThreadTarget {
    source: InboxSource,
    id: String,
}

struct ThreadJob {
    answer: mpsc::Receiver<Result<Page, Failure>>,
    before_seq: Option<u64>,
}

struct Thread {
    target: ThreadTarget,
    result: Option<Result<Page, Failure>>,
    older_error: Option<Failure>,
    prepended: usize,
    offset: usize,
    participants: Option<Participants>,
}

impl Overview {
    pub(super) fn new(inbox: Option<Arc<dyn Inbox>>) -> Self {
        Self {
            inbox,
            view: None,
            job: None,
            thread: None,
            thread_job: None,
            reply: None,
            removal: None,
            chat: None,
            topic: None,
            forward: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.view.is_some()
    }

    fn open(&mut self) {
        self.view = Some(View::recent());
    }

    fn start_thread(&mut self) {
        let target = self
            .view
            .as_ref()
            .and_then(|view| view.visible().nth(view.selected)?.target.clone());
        let Some(target) = target else { return };
        if self.start_thread_read(&target, None) {
            self.thread = Some(Thread::new(target));
        }
    }

    fn start_thread_read(&mut self, target: &ThreadTarget, before_seq: Option<u64>) -> bool {
        let Some(inbox) = self.inbox.clone() else {
            return false;
        };
        let target = target.clone();
        let (sender, answer) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = sender.send(target.read(inbox.as_ref(), before_seq));
        });
        self.thread_job = Some(ThreadJob { answer, before_seq });
        true
    }

    fn reply_event(&mut self, event: &Event, keymap: &Snapshot) -> bool {
        let (Some(thread), Some(inbox)) = (&self.thread, &self.inbox) else {
            return false;
        };
        if let Some(reply) = self
            .reply
            .as_mut()
            .filter(|reply| reply.applies(&thread.target))
        {
            if reply.cancel_on(event) {
                self.reply = None;
                return true;
            }
            if reply.event(event, inbox, keymap) {
                return true;
            }
        }
        if matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press
            && key.modifiers.is_empty() && key.code == KeyCode::Char('r'))
            && inbox.supports_direct_reply()
            && self.thread_job.is_none()
            && !self
                .reply
                .as_ref()
                .is_some_and(ReplyDraft::holds_submission)
        {
            if let Some(parent) = thread.reply_parent() {
                self.reply = Some(ReplyDraft::prepare(parent, inbox));
                return true;
            }
        }
        false
    }

    fn invitation_event(
        &mut self,
        event: &Event,
        candidates: impl FnOnce() -> Vec<Selection>,
    ) -> bool {
        let (Some(thread), Some(inbox)) = (&mut self.thread, &self.inbox) else {
            return false;
        };
        let Some(participants) = &mut thread.participants else {
            return false;
        };
        let Event::Key(key) = event else { return false };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return false;
        }
        if let Some(picker) = participants.invite() {
            match key.code {
                KeyCode::Esc => participants.close_invite(),
                KeyCode::Up => picker.move_selection(false),
                KeyCode::Down => picker.move_selection(true),
                KeyCode::Enter => {
                    if let Some(recipient) = picker.recipient(candidates()) {
                        if let Some(parent) = thread
                            .group_message()
                            .and_then(|message| Parent::group(&thread.target, message))
                            .and_then(|parent| parent.inviting(recipient))
                        {
                            thread.participants = None;
                            self.reply = Some(ReplyDraft::prepare(parent, inbox));
                        }
                    }
                }
                _ => {}
            }
            return true;
        }
        if key.code == KeyCode::Char('i')
            && !self
                .reply
                .as_ref()
                .is_some_and(ReplyDraft::holds_submission)
            && !self.removal.as_ref().is_some_and(Removal::holds_request)
        {
            participants.start_invite(thread.target.source.destination(), candidates());
            return participants.invite().is_some();
        }
        false
    }

    fn removal_event(&mut self, event: &Event) -> bool {
        let (Some(thread), Some(inbox)) = (&mut self.thread, &self.inbox) else {
            return false;
        };
        if thread
            .participants
            .as_ref()
            .is_none_or(Participants::inviting)
            || !inbox.supports_direct_reply()
        {
            return false;
        }
        let Event::Key(key) = event else { return false };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return false;
        }
        if let Some(removal) = self
            .removal
            .as_mut()
            .filter(|draft| draft.applies(&thread.target))
        {
            if removal.visible() {
                if removal.event(key.code, inbox) {
                    if let Some(parent) = thread.group_parent() {
                        thread.participants =
                            Some(Participants::load(inbox.clone(), &thread.target, parent));
                    }
                    self.removal = None;
                }
                return true;
            }
            if key.code == KeyCode::Char('d') {
                removal.show();
                return true;
            }
        }
        if key.code != KeyCode::Char('d')
            || self.removal.as_ref().is_some_and(Removal::holds_request)
        {
            return false;
        }
        self.removal = thread.group_message().and_then(|message| {
            Removal::review(
                &thread.target,
                message,
                thread
                    .participants
                    .as_ref()?
                    .removal_intent(thread.target.source.destination())?,
            )
        });
        self.removal.is_some()
    }

    fn event(&mut self, event: &Event, keymap: &Snapshot) {
        if self
            .thread
            .as_ref()
            .is_none_or(|thread| thread.participants.is_none())
            && self.reply_event(event, keymap)
        {
            return;
        }
        let Event::Key(key) = event else { return };
        let Some(view) = &mut self.view else { return };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return;
        }
        if let Some(thread) = &mut self.thread {
            if matches!(key.code, KeyCode::Esc | KeyCode::F(8))
                && self
                    .reply
                    .as_ref()
                    .is_some_and(|reply| !reply.holds_submission())
            {
                self.reply = None;
            }
            if let Some(participants) = &mut thread.participants {
                match key.code {
                    KeyCode::Esc => thread.participants = None,
                    KeyCode::F(8) => {
                        self.thread = None;
                        self.view = None;
                    }
                    KeyCode::Up => participants.scroll_up(),
                    KeyCode::Down => participants.scroll_down(),
                    KeyCode::Char(' ') => {
                        participants.toggle_recipient(thread.target.source.destination())
                    }
                    KeyCode::Enter
                        if !self
                            .reply
                            .as_ref()
                            .is_some_and(ReplyDraft::holds_submission) =>
                    {
                        let recipients =
                            participants.reply_recipients(thread.target.source.destination());
                        if let (Some(inbox), Some(parent)) = (
                            self.inbox.as_ref(),
                            thread
                                .reply_parent()
                                .and_then(|parent| parent.addressed_to(recipients)),
                        ) {
                            thread.participants = None;
                            self.reply = Some(ReplyDraft::prepare(parent, inbox));
                        }
                    }
                    _ => {}
                }
                return;
            }
            match key.code {
                KeyCode::Char('p') if self.thread_job.is_none() => {
                    if let (Some(inbox), Some(parent)) = (
                        self.inbox
                            .as_ref()
                            .filter(|inbox| inbox.supports_thread_roster()),
                        thread.group_parent(),
                    ) {
                        thread.participants =
                            Some(Participants::load(inbox.clone(), &thread.target, parent));
                    }
                }
                KeyCode::Esc => self.thread = None,
                KeyCode::F(8) => {
                    self.thread = None;
                    self.view = None;
                }
                KeyCode::Up => thread.offset = thread.offset.saturating_sub(1),
                KeyCode::Down => thread.offset = thread.offset.saturating_add(1),
                KeyCode::PageUp if self.thread_job.is_none() => {
                    if let Some(before) = thread.before_seq() {
                        let target = thread.target.clone();
                        self.start_thread_read(&target, Some(before));
                    }
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::F(8) => {
                self.view = None;
                if let Some(job) = &mut self.job {
                    job.discard = true;
                }
            }
            KeyCode::Char('u') => {
                view.unread = !view.unread;
                view.offset = 0;
                view.selected = 0;
            }
            KeyCode::Up => view.selected = view.selected.saturating_sub(1),
            KeyCode::Down => view.selected = view.selected.saturating_add(1),
            KeyCode::Enter if self.job.is_none() && self.thread_job.is_none() => {
                self.start_thread();
            }
            KeyCode::Char('r') if self.job.is_none() => {
                if let Some(retry) = view.retry.take().or_else(|| view.retry_sources()) {
                    view.next = Some(retry);
                } else {
                    *view = View {
                        unread: view.unread,
                        ..View::recent()
                    };
                }
            }
            KeyCode::PageDown if self.job.is_none() && view.has_older() => {
                view.next = Some(Read {
                    direction: HistoryDirection::Older,
                    only_sources: None,
                });
            }
            _ => {}
        }
    }

    fn topic_event(
        &mut self,
        event: &Event,
        keymap: &Snapshot,
        candidates: &mut impl FnMut() -> Vec<Selection>,
    ) -> bool {
        let (Some(inbox), Some(thread)) = (&self.inbox, &mut self.thread) else {
            return false;
        };
        let from_thread = |form: &Compose| form.applies(Some(&thread.target));
        if let Some(form) = self
            .topic
            .as_mut()
            .filter(|form| from_thread(form) && form.visible())
        {
            if form.event(event, inbox, keymap, candidates) {
                self.topic = None;
            }
            return true;
        }
        if !matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() && key.code == KeyCode::Char('n'))
        {
            return false;
        }
        if let Some(form) = self.topic.as_mut().filter(|form| from_thread(form)) {
            form.show();
            thread.participants = None;
            return true;
        }
        if self.topic.as_ref().is_some_and(Compose::in_flight)
            || self
                .forward
                .as_ref()
                .is_some_and(|form| from_thread(form) && form.visible())
            || self
                .removal
                .as_ref()
                .is_some_and(|form| form.visible() && form.applies(&thread.target))
        {
            return false;
        }
        let Some(roster) = thread
            .participants
            .as_ref()
            .filter(|participants| !participants.inviting())
            .and_then(|participants| {
                participants.topic_roster(
                    thread.target.source.destination(),
                    thread.group_parent()?.to_owned(),
                )
            })
        else {
            return false;
        };
        self.topic = Some(Compose::topic(thread.target.clone(), roster, candidates()));
        thread.participants = None;
        true
    }

    fn compose_event(
        &mut self,
        event: &Event,
        keymap: &Snapshot,
        candidates: impl FnOnce() -> Vec<Selection>,
    ) -> bool {
        let Some(inbox) = &self.inbox else {
            return false;
        };
        let target = self.thread.as_ref().map(|thread| &thread.target);
        let slot = if target.is_some() {
            &mut self.forward
        } else {
            &mut self.chat
        };
        if let Some(compose) = slot
            .as_mut()
            .filter(|form| form.visible() && form.applies(target))
        {
            if compose.event(event, inbox, keymap, candidates) {
                let saved_chat = compose.saved_chat();
                *slot = None;
                if saved_chat {
                    self.view = Some(View::recent());
                }
            }
            return true;
        }
        let Event::Key(key) = event else { return false };
        if key.kind != KeyEventKind::Press
            || !key.modifiers.is_empty()
            || !inbox.supports_direct_reply()
        {
            return false;
        }
        match (key.code, &self.thread) {
            (KeyCode::Char('n'), None) => {}
            (KeyCode::Char('f'), Some(thread))
                if self.thread_job.is_none()
                    && thread.participants.is_none()
                    && self
                        .reply
                        .as_ref()
                        .is_none_or(|reply| !reply.applies(&thread.target)) => {}
            _ => return false,
        }
        match slot {
            Some(form) if form.applies(target) => form.show(),
            Some(form) if form.in_flight() => return false,
            slot => {
                *slot = match &self.thread {
                    Some(thread) => Compose::forwarding(thread, candidates()),
                    None => Some(Compose::chat(candidates())),
                }
            }
        }
        true
    }

    pub(super) fn handle(
        &mut self,
        event: &Event,
        keymap: &Snapshot,
        can_open: impl FnOnce() -> bool,
        candidates: impl FnOnce() -> Vec<Selection>,
    ) -> bool {
        if self.active() {
            let mut candidates = Some(candidates);
            let mut current = || {
                candidates
                    .take()
                    .map_or_else(Vec::new, |snapshot| snapshot())
            };
            if !self.topic_event(event, keymap, &mut current)
                && !self.removal_event(event)
                && !self.invitation_event(event, &mut current)
                && !self.compose_event(event, keymap, current)
            {
                self.event(event, keymap);
            }
        } else if matches!(event, Event::Key(key) if shortcut(*key)) && can_open() {
            self.open();
        } else {
            return false;
        }
        true
    }

    pub(super) fn paint(&mut self, painted: &mut String) -> io::Result<bool> {
        if !self.active() {
            self.poll();
            return Ok(false);
        }
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let Some(frame) = self.frame(cols, rows) else {
            return Ok(false);
        };
        if frame != *painted {
            let mut stdout = io::stdout().lock();
            stdout.write_all(b"\x1b[?25l\x1b[H\x1b[2J")?;
            stdout.write_all(frame.as_bytes())?;
            stdout.flush()?;
            *painted = frame;
        }
        Ok(true)
    }

    fn poll(&mut self) {
        for compose in self
            .chat
            .iter_mut()
            .chain(self.forward.iter_mut())
            .chain(self.topic.iter_mut())
        {
            compose.poll();
        }
        if let Some(reply) = &mut self.reply {
            reply.poll();
        }
        if let Some(removal) = &mut self.removal {
            removal.poll();
        }
        self.poll_thread();
        if let Some(job) = &self.job {
            let result = match job.answer.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(io::Error::other("Inbox worker stopped"))
                }
            };
            let job = self.job.take().unwrap();
            if let Some(view) = self.view.as_mut().filter(|_| !job.discard) {
                match result {
                    Ok(history) => view.accept(history, job.read),
                    Err(error) => {
                        view.error = Some(error.to_string());
                        view.retry = Some(job.read);
                    }
                }
            }
        }
        if let Some(view) = self.view.as_mut().filter(|_| self.thread.is_none()) {
            if let (Some(inbox), Some(read)) = (&self.inbox, view.next.take()) {
                let inbox = Arc::clone(inbox);
                let request = WorkspaceInboxOp::History {
                    direction: read.direction,
                    only_sources: read.only_sources.clone(),
                    cursors: view.cursors.clone(),
                };
                let (sender, answer) = mpsc::sync_channel(1);
                std::thread::spawn(move || {
                    let _ = sender.send(WorkspaceHistory::load_partial(inbox.as_ref(), &request));
                });
                view.error = None;
                self.job = Some(Job {
                    answer,
                    read,
                    discard: false,
                });
            }
        }
    }

    fn poll_thread(&mut self) {
        let Some(job) = &self.thread_job else { return };
        let result = match job.answer.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(Failure {
                message: "Inbox worker stopped".into(),
                uncertain: true,
            }),
        };
        let older = job.before_seq.is_some();
        self.thread_job = None;
        if let Some(thread) = &mut self.thread {
            if older {
                thread.accept_older(result);
                return;
            }
            if let (Ok(page), Some(view)) = (&result, &mut self.view) {
                view.confirm_read(&thread.target, page);
            }
            thread.result = Some(result);
        }
    }

    pub(super) fn frame(&mut self, cols: u16, rows: u16) -> Option<String> {
        self.poll();
        let target = self.thread.as_ref().map(|thread| &thread.target);
        let form = self
            .topic
            .iter()
            .chain(&self.forward)
            .chain(&self.chat)
            .find(|form| form.visible() && form.applies(target));
        if let Some(form) = form {
            return Some(form.frame(cols, rows));
        }
        if let Some(thread) = &mut self.thread {
            if let Some(participants) = &mut thread.participants {
                if let Some(removal) = self
                    .removal
                    .as_ref()
                    .filter(|draft| draft.visible() && draft.applies(&thread.target))
                {
                    return Some(removal.frame(cols, rows));
                }
                return Some(participants.frame(
                    thread.target.source.destination(),
                    cols.into(),
                    rows.into(),
                ));
            }
            let reply = self
                .reply
                .as_mut()
                .filter(|reply| reply.applies(&thread.target));
            let show_reply = reply.is_some();
            let mut extra =
                reply.map_or_else(Vec::new, |reply| reply.lines(cols.into(), rows.into()));
            if !show_reply
                && self
                    .inbox
                    .as_ref()
                    .is_some_and(|inbox| inbox.supports_direct_reply())
                && self.thread_job.is_none()
                && !self
                    .reply
                    .as_ref()
                    .is_some_and(ReplyDraft::holds_submission)
                && thread.reply_parent().is_some()
            {
                let label = if thread.group_message().is_some() {
                    "r reply all"
                } else {
                    "r reply"
                };
                extra.push(label.into());
            }
            if !show_reply
                && self.thread_job.is_none()
                && self
                    .inbox
                    .as_ref()
                    .is_some_and(|inbox| inbox.supports_thread_roster())
                && thread.group_parent().is_some()
            {
                extra.push("p participants".into());
            }
            let can_forward = !show_reply
                && self.thread_job.is_none()
                && self
                    .inbox
                    .as_ref()
                    .is_some_and(|inbox| inbox.supports_direct_reply())
                && self
                    .forward
                    .as_ref()
                    .is_none_or(|form| !form.in_flight() || form.applies(Some(&thread.target)))
                && thread
                    .result
                    .as_ref()
                    .and_then(|result| result.as_ref().ok())
                    .is_some_and(|page| {
                        page.messages
                            .iter()
                            .any(|message| message.receipt_of.is_none())
                    });
            return Some(thread.frame(
                cols.into(),
                rows.into(),
                self.thread_job.is_some(),
                extra,
                can_forward,
            ));
        }
        let view = self.view.as_mut()?;
        let can_compose = self
            .inbox
            .as_ref()
            .is_some_and(|inbox| inbox.supports_direct_reply());
        Some(view.frame(cols, rows, self.job.is_some(), can_compose))
    }
}

impl ThreadTarget {
    fn read(&self, inbox: &dyn Inbox, before_seq: Option<u64>) -> Result<Page, Failure> {
        // A before cursor reads older history without triggering the read
        // projection of an explicit recent thread open.
        let request = Request::History {
            thread_id: Some(self.id.clone()),
            before_seq,
            after_seq: None,
        };
        match request.read_at(inbox, &self.source, None)? {
            Reply::Page(page)
                if page.messages.iter().all(|message| {
                    message.thread_id == self.id
                        && message.storage_node() == Some(self.source.destination())
                }) && before_seq.is_none_or(|before| {
                    page.previous_before_seq
                        .is_none_or(|next| next > 0 && next < before)
                        && page.newest_seq.is_none_or(|newest| newest < before)
                }) =>
            {
                Ok(page)
            }
            _ => Err(Failure {
                message: "Unexpected thread response".into(),
                uncertain: true,
            }),
        }
    }
}

impl Thread {
    fn new(target: ThreadTarget) -> Self {
        Self {
            target,
            result: None,
            older_error: None,
            prepended: 0,
            offset: 0,
            participants: None,
        }
    }

    fn reply_parent(&self) -> Option<Parent> {
        if let Some(message) = self.group_message() {
            return Parent::group(&self.target, message);
        }
        let page = self.result.as_ref()?.as_ref().ok()?;
        page.messages
            .iter()
            .rev()
            .find_map(|message| Parent::new(&self.target, message))
    }

    fn group_parent(&self) -> Option<&str> {
        self.group_message()
            .map(|message| message.message_id.as_str())
    }

    fn group_message(&self) -> Option<&Message> {
        let page = self.result.as_ref()?.as_ref().ok()?;
        group_reply_parent(
            &page.topics,
            &page.messages,
            None,
            &self.target.id,
            Some(&self.target.source),
        )
    }

    fn before_seq(&self) -> Option<u64> {
        self.result
            .as_ref()?
            .as_ref()
            .ok()?
            .previous_before_seq
            .filter(|before| *before > 0)
    }

    fn accept_older(&mut self, result: Result<Page, Failure>) {
        let Some(Ok(page)) = &mut self.result else {
            return;
        };
        let mut older = match result {
            Ok(older) => older,
            Err(error) => {
                self.older_error = Some(error);
                return;
            }
        };
        // The dispatch has already verified that every message belongs to this
        // source and thread. Keep the displayed copy if two pages overlap.
        let mut seen: HashSet<_> = page
            .messages
            .iter()
            .map(|message| message.message_id.clone())
            .collect();
        older
            .messages
            .retain(|message| seen.insert(message.message_id.clone()));
        self.prepended += older.messages.len();
        older.messages.append(&mut page.messages);
        page.messages = older.messages;
        page.previous_before_seq = older.previous_before_seq;
        self.older_error = None;
    }

    fn frame(
        &mut self,
        width: usize,
        height: usize,
        loading: bool,
        extra: Vec<String>,
        can_forward: bool,
    ) -> String {
        let title = format!(
            "Thread · {}",
            source_label(self.target.source.destination())
        );
        let content = match &self.result {
            None => vec!["Opening thread…".into()],
            Some(Err(error)) => plain_lines(&error.message, width),
            Some(Ok(page)) if page.messages.is_empty() => {
                vec!["No messages in this thread.".into()]
            }
            Some(Ok(page)) => page
                .messages
                .iter()
                .enumerate()
                .flat_map(|(index, message)| {
                    let lines = message_lines(message, width);
                    if index < self.prepended {
                        self.offset = self.offset.saturating_add(lines.len());
                    }
                    lines
                })
                .collect(),
        };
        self.prepended = 0;
        let room = height.saturating_sub(2 + extra.len());
        self.offset = self.offset.min(content.len().saturating_sub(room));
        let mut lines = vec![plain_row(&title, width)];
        lines.extend(content.into_iter().skip(self.offset).take(room));
        let control = if can_forward {
            "↑↓ scroll · Esc Chat list · f forward"
        } else {
            "↑↓ scroll · Esc Chat list"
        };
        let footer = match (self.before_seq(), loading, &self.older_error) {
            (Some(_), true, _) => format!("{control} · Loading older…"),
            (Some(_), false, Some(error)) => {
                format!("{control} · PgUp retry · {}", error.message)
            }
            (Some(_), false, None) => format!("{control} · PgUp older"),
            _ => control.to_owned(),
        };
        lines.extend(extra.iter().map(|line| plain_row(line, width)));
        lines.push(plain_row(&footer, width));
        lines.truncate(height);
        format!("\x1b[?25l{}", lines.join("\r\n"))
    }
}

fn message_lines(message: &Message, width: usize) -> Vec<String> {
    let mut lines = vec![plain_row(
        &format!("{} · {}", message.from.alias, message.created_at),
        width,
    )];
    for line in crate::document::decisions::body(message).lines() {
        lines.extend(plain_lines(line, width));
    }
    lines.push(String::new());
    lines
}

impl View {
    fn recent() -> Self {
        Self {
            next: Some(Read {
                direction: HistoryDirection::Recent,
                only_sources: None,
            }),
            ..Self::default()
        }
    }

    fn has_older(&self) -> bool {
        self.cursors
            .values()
            .any(|cursor| cursor.before_seq.is_some())
    }

    fn retry_sources(&self) -> Option<Read> {
        let mut failed = self.coverage.iter().filter(|(_, (status, _))| {
            matches!(status, Coverage::Deferred | Coverage::Unavailable)
        });
        let (origin, (_, direction)) = failed.next()?;
        let mut only_sources = vec![origin.clone()];
        only_sources.extend(
            failed
                .filter(|(_, (_, attempted))| attempted == direction)
                .map(|(origin, _)| origin.clone()),
        );
        Some(Read {
            direction: *direction,
            only_sources: Some(only_sources),
        })
    }

    fn accept(&mut self, mut history: WorkspaceHistory, read: Read) {
        let allowed = |origin: &str| {
            if history
                .coverage
                .get(origin)
                .is_some_and(|status| matches!(status, Coverage::Denied | Coverage::Rejected))
            {
                return false;
            }
            history.coverage.contains_key(origin)
                || read
                    .only_sources
                    .as_ref()
                    .is_some_and(|only| !only.iter().any(|s| s == origin))
        };
        self.cursors.retain(|origin, _| allowed(origin));
        self.coverage.retain(|origin, _| allowed(origin));
        self.page
            .messages
            .retain(|message| message.storage_node().is_some_and(allowed));
        self.page
            .topics
            .retain(|topic| topic.storage_node().is_some_and(allowed));

        let mut deferred = Vec::new();
        for (origin, status) in &history.coverage {
            match status {
                Coverage::Ok => {
                    if let Some(cursor) = history.cursors.remove(origin) {
                        self.cursors.insert(origin.clone(), cursor);
                    } else {
                        self.cursors.remove(origin);
                    }
                }
                Coverage::Unchanged => continue,
                Coverage::Deferred => deferred.push(origin.clone()),
                Coverage::Legacy => {
                    self.cursors.remove(origin);
                }
                _ => {}
            }
            self.coverage
                .insert(origin.clone(), (*status, read.direction));
        }
        // Reuse the direction and the individual cursor already supplied for
        // each deferred source. A pass that makes no progress ends the retry.
        if !deferred.is_empty() && read.only_sources.as_ref() != Some(&deferred) {
            self.next = Some(Read {
                direction: read.direction,
                only_sources: Some(deferred),
            });
        }

        self.retry = None;
        let page = history.into_page();
        self.page
            .messages
            .extend(page.messages.into_iter().filter(|message| {
                message.storage_node().is_some_and(|source| {
                    self.coverage
                        .get(source)
                        .is_some_and(|(status, _)| *status == Coverage::Ok)
                })
            }));
        self.page.messages.sort_by(|a, b| {
            (&a.created_at, a.storage_node(), &a.message_id).cmp(&(
                &b.created_at,
                b.storage_node(),
                &b.message_id,
            ))
        });
        self.page.messages.dedup_by(|a, b| a.same_message(b));
        for summary in page.topics {
            if let Some(existing) = self.page.topics.iter_mut().find(|existing| {
                existing.storage_node() == summary.storage_node()
                    && existing.thread_id == summary.thread_id
            }) {
                *existing = summary;
            } else {
                self.page.topics.push(summary);
            }
        }
        self.project_rows();
    }

    fn visible(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|row| !self.unread || row.unread)
    }

    fn confirm_read(&mut self, target: &ThreadTarget, page: &Page) {
        let Some(unread) = page.thread_unread_count else {
            return;
        };
        let origin = Some(target.source.destination());
        for message in &mut self.page.messages {
            if message.thread_id == target.id
                && message.storage_node() == origin
                && (unread == 0
                    || page
                        .messages
                        .iter()
                        .any(|seen| seen.is_read && seen.same_message(message)))
            {
                message.is_read = true;
            }
        }
        for summary in &mut self.page.topics {
            if summary.thread_id == target.id && summary.storage_node() == origin {
                summary.unread_count = Some(unread);
            }
        }
        self.project_rows();
    }

    fn project_rows(&mut self) {
        self.rows = topics(&self.page)
            .into_iter()
            .rev()
            .map(|topic| {
                let message = topic.preview().unwrap_or(topic.latest);
                let origin = message.storage_node().unwrap_or("unknown");
                let preview = message
                    .text
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or(&message.subject);
                Row {
                    text: format!(
                        "{} · {} · {preview}",
                        source_label(origin),
                        message.from.alias
                    ),
                    unread: topic.unread != 0,
                    target: message.source.clone().map(|source| ThreadTarget {
                        source,
                        id: topic.id.to_owned(),
                    }),
                }
            })
            .collect();
    }

    fn frame(&mut self, cols: u16, rows: u16, loading: bool, can_compose: bool) -> String {
        let title = if self.unread {
            "Chat · Unread"
        } else {
            "Chat · All conversations"
        };
        let available = self
            .coverage
            .values()
            .any(|(status, _)| *status == Coverage::Ok);
        let sources = self
            .coverage
            .iter()
            .filter_map(|(origin, (status, _))| {
                let reason = match status {
                    Coverage::Ok | Coverage::Unchanged => return None,
                    Coverage::Deferred => "deferred",
                    Coverage::Legacy => "unsupported",
                    Coverage::Denied => "denied",
                    Coverage::Unavailable => "unavailable",
                    Coverage::Rejected => "rejected",
                };
                Some(format!("{} · {reason}", source_label(origin)))
            })
            .collect::<Vec<_>>();
        let count = self.visible().count();
        self.selected = self.selected.min(count.saturating_sub(1));
        let mut visible: Vec<_> = self
            .visible()
            .enumerate()
            .map(|(index, row)| {
                let pointer = if index == self.selected { '›' } else { ' ' };
                let unread = if row.unread { '●' } else { ' ' };
                format!("{pointer}{unread} {}", row.text)
            })
            .collect();
        let status = if let Some(error) = &self.error {
            format!("Could not load Chat · {error}")
        } else if loading {
            "Loading Chat…".into()
        } else if !available {
            "No Inbox source answered".into()
        } else if !sources.is_empty() {
            "Partial Inbox results".into()
        } else if visible.is_empty() {
            if self.unread {
                "No unread conversations in loaded history".into()
            } else {
                "No conversations yet".into()
            }
        } else {
            String::new()
        };
        visible.extend(sources);
        let mut frame = vec![title.to_owned()];
        if !status.is_empty() {
            frame.push(status);
        }
        let room = usize::from(rows).saturating_sub(frame.len() + 1);
        self.offset = self.offset.min(self.selected);
        self.offset = self
            .offset
            .max(self.selected.saturating_sub(room.saturating_sub(1)));
        self.offset = self.offset.min(visible.len().saturating_sub(room));
        frame.extend(visible.into_iter().skip(self.offset).take(room));
        let older = if self.has_older() {
            " · PgDn older"
        } else {
            ""
        };
        let reload = if self.retry.is_some() || self.retry_sources().is_some() {
            "retry"
        } else {
            "refresh"
        };
        let compose = if can_compose { "n new chat · " } else { "" };
        frame.push(format!(
            "{compose}Esc back · ↑↓ select · Enter open · u unread · r {reload}{older}"
        ));
        let body = frame
            .into_iter()
            .take(rows.into())
            .map(|line| plain_row(&line, cols.into()))
            .collect::<Vec<_>>()
            .join("\r\n");
        format!("\x1b[?25l{body}")
    }
}

fn source_label(origin: &str) -> String {
    if origin.starts_with("SHA256:") {
        node_label(origin)
    } else {
        origin.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::{protocol::Response, workspace::inbox::InboxOp};

    #[test]
    fn new_chat_is_an_action_in_the_overview_only() {
        struct Native;
        impl Inbox for Native {
            fn supports(&self, _: &Selection) -> bool {
                true
            }
            fn request(&self, _: InboxOp) -> io::Result<Response> {
                panic!("opening a draft cannot send");
            }
            fn supports_direct_reply(&self) -> bool {
                true
            }
        }
        let mut overview = Overview::new(Some(Arc::new(Native)));
        overview.view = Some(View::default());
        let keymap = Snapshot::default();
        let event = |key| Event::Key(KeyEvent::from(key));
        assert!(overview.frame(100, 24).unwrap().contains("n new chat"));
        overview.handle(
            &event(KeyCode::Char('n')),
            &keymap,
            || true,
            || {
                vec![Selection {
                    name: "recipient".into(),
                    instance: "current".into(),
                    peer: Some("other".into()),
                }]
            },
        );
        let frame = overview.frame(100, 24).unwrap();
        assert!(frame.contains("New Chat") && frame.contains("recipient"));
        overview.handle(&event(KeyCode::Esc), &keymap, || true, Vec::new);
        assert!(overview.frame(100, 24).unwrap().contains("n new chat"));
    }

    #[test]
    fn leaving_a_pending_older_page_preserves_the_overview() {
        let (sender, answer) = mpsc::sync_channel(1);
        let mut overview = Overview::new(None);
        overview.view = Some(View {
            unread: true,
            offset: 3,
            selected: 5,
            ..View::default()
        });
        overview.thread = Some(Thread::new(ThreadTarget {
            source: InboxSource::local("node".into()),
            id: "thread".into(),
        }));
        overview.thread_job = Some(ThreadJob {
            answer,
            before_seq: Some(20),
        });

        overview.event(
            &Event::Key(KeyEvent::from(KeyCode::Esc)),
            &Snapshot::default(),
        );
        sender.send(Ok(Page::default())).unwrap();
        overview.poll_thread();

        let view = overview.view.unwrap();
        assert!(overview.thread.is_none());
        assert!(overview.thread_job.is_none());
        assert_eq!((view.unread, view.offset, view.selected), (true, 3, 5));
    }

    struct RosterConnection(mpsc::Sender<(WorkspaceInboxOp, mpsc::Sender<Response>)>);
    impl Inbox for RosterConnection {
        fn supports(&self, _: &remuda_client_core::inbox::Selection) -> bool {
            true
        }

        fn supports_direct_reply(&self) -> bool {
            true
        }

        fn supports_thread_roster(&self) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("participants must not use an implicit mailbox");
        }

        fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
            let (sender, answer) = mpsc::channel();
            self.0.send((op.clone(), sender)).unwrap();
            Ok(answer.recv().unwrap())
        }
    }

    fn group_message(id: &str, source: &str) -> Message {
        let mut message: Message = serde_json::from_value(serde_json::json!({
            "message_id": id, "thread_id": "thread", "subject": "Hello",
            "from": {"alias": "agent"}, "created_at": "2026-12-28T00:00:00Z",
            "text": "", "is_read": false,
            "recipients": [{"role": "to", "address": {"alias": "operator"}}]
        }))
        .unwrap();
        message.source = Some(InboxSource::local(source.to_owned()));
        message
    }

    #[test]
    fn new_topic_uses_the_open_inbox_and_excludes_pending_participants() {
        let (requests, call) = mpsc::channel();
        let mut overview = Overview::new(Some(Arc::new(RosterConnection(requests))));
        overview.view = Some(View::default());
        let target = ThreadTarget {
            source: InboxSource::local("origin-b".into()),
            id: "thread".into(),
        };
        let mut thread = Thread::new(target);
        thread.result = Some(Ok(Page {
            messages: vec![
                group_message("thread", "origin-a"),
                group_message("reply", "origin-b"),
            ],
            ..Page::default()
        }));
        overview.thread = Some(thread);
        let keymap = Snapshot::default();
        let active = Selection {
            name: "member".into(),
            instance: "live".into(),
            peer: Some("origin-b".into()),
        };
        let key = |overview: &mut Overview, code| {
            overview.handle(
                &Event::Key(KeyEvent::from(code)),
                &keymap,
                || true,
                || vec![active.clone()],
            );
        };
        key(&mut overview, KeyCode::Char('p'));
        let (_, roster) = call
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        roster.send(Response::Value(serde_json::json!({"status":"ok","value":{
            "revision":9,"can_manage":true,"members":[
                {"session":"member","node":"origin-b","instance_id":"live"},
                {"session":"pending","node":"origin-a","instance_id":"waiting","pending":true}
            ]}
        }).to_string())).unwrap();
        let started = std::time::Instant::now();
        while !overview.frame(100, 24).unwrap().contains("pending") {
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
            std::thread::yield_now();
        }
        key(&mut overview, KeyCode::Char('n'));
        let preview = overview.frame(100, 24).unwrap();
        assert!(preview.contains("New Topic · origin-b"), "{preview}");
        assert!(
            preview.contains("To  member") && !preview.contains("pending"),
            "{preview}"
        );
        key(&mut overview, KeyCode::Esc);
        assert_eq!(overview.thread.as_ref().unwrap().target.id, "thread");
    }

    #[test]
    fn participants_reuses_the_exact_source_and_keeps_the_thread_on_back() {
        let (requests, call) = mpsc::channel();
        let mut overview = Overview::new(Some(Arc::new(RosterConnection(requests))));
        overview.view = Some(View::default());
        let mut thread = Thread::new(ThreadTarget {
            source: InboxSource::local("origin-b".into()),
            id: "thread".into(),
        });
        thread.result = Some(Ok(Page {
            messages: vec![
                group_message("thread", "origin-a"),
                group_message("reply", "origin-b"),
            ],
            ..Page::default()
        }));
        overview.thread = Some(thread);

        let keymap = Snapshot::default();
        let event = |code| Event::Key(KeyEvent::from(code));
        assert!(overview.frame(80, 24).unwrap().contains("p participants"));
        overview.event(&event(KeyCode::Char('p')), &keymap);
        let (op, response) = call
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(matches!(op, WorkspaceInboxOp::Scoped {
            source: Some(source),
            operation: InboxOp::ThreadRoster { message_id },
            request_id: None,
        } if source == "origin-b" && message_id == "reply"));
        response
            .send(Response::Value(
                serde_json::json!({
                    "status": "ok", "value": {"revision": 9, "can_manage": true, "members": [
                        {"session": "member-a", "node": "origin-a"},
                        {"session": "member-b", "node": "origin-b", "pending": true}
                    ]}
                })
                .to_string(),
            ))
            .unwrap();
        let started = std::time::Instant::now();
        loop {
            let frame = overview.frame(80, 24).unwrap();
            if frame.contains("member-b") {
                assert!(frame.contains("member-a") && frame.contains("pending"));
                break;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
            std::thread::yield_now();
        }
        overview.event(&event(KeyCode::Esc), &keymap);
        assert!(overview
            .frame(80, 24)
            .unwrap()
            .contains("Thread · origin-b"));
        let page = overview
            .thread
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .as_ref()
            .ok()
            .unwrap();
        assert!(page.messages.iter().all(|message| !message.is_read));
        assert!(call.try_recv().is_err());

        overview.event(&event(KeyCode::Char('p')), &keymap);
        let (_, response) = call
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        response
            .send(Response::Value(r#"{"status":"denied"}"#.into()))
            .unwrap();
        let started = std::time::Instant::now();
        loop {
            let frame = overview.frame(80, 24).unwrap();
            assert!(!frame.contains("member-a") && !frame.contains("member-b"));
            if frame.contains("Participants unavailable") {
                break;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
            std::thread::yield_now();
        }
        assert!(call.try_recv().is_err());
    }

    #[test]
    fn accepting_an_empty_older_page_ends_pagination() {
        let mut thread = Thread::new(ThreadTarget {
            source: InboxSource::local("node".into()),
            id: "thread".into(),
        });
        thread.result = Some(Ok(Page {
            previous_before_seq: Some(20),
            ..Page::default()
        }));

        thread.accept_older(Ok(Page::default()));

        assert_eq!(thread.before_seq(), None);
        assert!(thread.older_error.is_none());
    }
}
