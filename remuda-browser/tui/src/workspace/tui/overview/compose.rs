//! Compose through the shared operator Inbox, with exact To and CC recipients.

use super::{plain_row, Thread, ThreadTarget};
use crate::terminal::{
    input::composer::{ComposerAction, LineComposer},
    keybindings::Snapshot,
};
use crossterm::event::{Event, KeyCode, KeyEventKind};
use remuda_client_core::inbox::{
    Failure, GroupRecipient, Inbox, RecipientRole, Reply, Request, ScopedRequest, Selection,
    TopicRoster,
};
use remuda_core::{workspace::inbox::InboxOp, SessionSummary};
use std::sync::{mpsc, Arc};

type Result = std::result::Result<Reply, Failure>;

pub(in crate::workspace::tui) fn local_candidates<'a>(
    rows: &'a [SessionSummary],
    node: Option<&str>,
) -> impl Iterator<Item = Selection> + 'a {
    let node = node.map(str::to_owned);
    rows.iter().filter_map(move |row| {
        (row.alive && !row.unavailable)
            .then(|| Selection {
                name: row.name.clone(),
                instance: row.instance_id.clone().unwrap_or_default(),
                peer: node.clone(),
            })
            .filter(|selection| !selection.instance.is_empty())
    })
}

enum Step {
    Message,
    Recipients,
    Subject,
    Note,
    Review(Box<ScopedRequest>),
    Saved(bool),
}

enum Origin {
    Chat,
    Topic(ThreadTarget, TopicRoster),
    Forward(ThreadTarget),
}

enum Answer {
    Prepared(std::result::Result<ScopedRequest, Failure>),
    Submitted(ScopedRequest, Result),
}

pub(super) struct Compose {
    origin: Origin,
    messages: Vec<(String, String)>,
    candidates: Vec<Selection>,
    roles: Vec<Option<RecipientRole>>,
    step: Step,
    selected: usize,
    message: usize,
    subject: LineComposer,
    note: LineComposer,
    notice: Option<String>,
    pending: Option<ScopedRequest>,
    worker: Option<mpsc::Receiver<Answer>>,
    visible: bool,
    lost: bool,
}

impl Compose {
    pub(super) fn forwarding(thread: &Thread, candidates: Vec<Selection>) -> Option<Self> {
        let messages = thread
            .result
            .as_ref()?
            .as_ref()
            .ok()?
            .messages
            .iter()
            .rev()
            .filter(|message| {
                message.receipt_of.is_none()
                    && message.storage_node() == Some(thread.target.source.destination())
            })
            .map(|message| {
                let preview = message.text.lines().next().unwrap_or_default();
                (
                    message.message_id.clone(),
                    format!("{} · {} · {preview}", message.from.alias, message.subject),
                )
            })
            .collect::<Vec<_>>();
        if messages.is_empty() {
            return None;
        }
        Some(Self::new(
            Origin::Forward(thread.target.clone()),
            messages,
            candidates,
            Step::Message,
        ))
    }

    pub(super) fn chat(candidates: Vec<Selection>) -> Self {
        Self::new(Origin::Chat, Vec::new(), candidates, Step::Recipients)
    }

    pub(super) fn topic(
        thread: ThreadTarget,
        roster: TopicRoster,
        candidates: Vec<Selection>,
    ) -> Self {
        let mut candidates = Self::topic_candidates(&thread, candidates);
        for recipient in &roster.active {
            let selection = Selection {
                name: recipient.session.clone(),
                instance: recipient.instance_id.clone(),
                peer: recipient.node.clone(),
            };
            if !candidates.contains(&selection) {
                candidates.push(selection);
            }
        }
        let mut form = Self::new(
            Origin::Topic(thread, roster.clone()),
            Vec::new(),
            candidates,
            Step::Recipients,
        );
        for (candidate, role) in form.candidates.iter().zip(&mut form.roles) {
            *role = roster
                .active
                .iter()
                .find(|recipient| {
                    recipient.session == candidate.name
                        && recipient.instance_id == candidate.instance
                        && recipient.node == candidate.peer
                })
                .map(|recipient| recipient.role);
        }
        form
    }

    fn topic_candidates(thread: &ThreadTarget, candidates: Vec<Selection>) -> Vec<Selection> {
        candidates
            .into_iter()
            .filter_map(|mut candidate| {
                if candidate.peer.is_none() {
                    candidate.peer = Some(thread.source.default_mailbox()?.to_owned());
                }
                Some(candidate)
            })
            .collect()
    }

    fn new(
        origin: Origin,
        messages: Vec<(String, String)>,
        candidates: Vec<Selection>,
        step: Step,
    ) -> Self {
        let roles = vec![None; candidates.len()];
        Self {
            origin,
            messages,
            candidates,
            roles,
            step,
            selected: 0,
            message: 0,
            subject: LineComposer::default(),
            note: LineComposer::default(),
            notice: None,
            pending: None,
            worker: None,
            visible: true,
            lost: false,
        }
    }

    fn starts_root(&self) -> bool {
        !matches!(self.origin, Origin::Forward(_))
    }

    fn is_topic(&self) -> bool {
        matches!(self.origin, Origin::Topic(..))
    }

    pub(super) fn saved_chat(&self) -> bool {
        matches!(self.origin, Origin::Chat) && matches!(self.step, Step::Saved(_))
    }

    pub(super) fn applies(&self, thread: Option<&ThreadTarget>) -> bool {
        match (&self.origin, thread) {
            (Origin::Chat, None) => true,
            (Origin::Forward(original) | Origin::Topic(original, _), Some(thread)) => {
                original.id == thread.id
                    && original.source.destination() == thread.source.destination()
            }
            _ => false,
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.visible
    }

    pub(super) fn show(&mut self) {
        self.visible = true;
    }

    pub(super) fn in_flight(&self) -> bool {
        self.worker.is_some() || self.pending.is_some() || self.lost
    }

    pub(super) fn poll(&mut self) {
        let Some(job) = &self.worker else {
            return;
        };
        let answer = match job.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                self.lost = true;
                self.notice = Some("Inbox worker stopped. Check the source Inbox.".into());
                return;
            }
        };
        self.worker = None;
        self.notice = None;
        match answer {
            Answer::Prepared(Ok(request)) => self.step = Step::Review(Box::new(request)),
            Answer::Prepared(Err(error)) => self.notice = Some(error.message),
            Answer::Submitted(_, Ok(Reply::Sent { queued, .. })) => {
                self.pending = None;
                self.step = Step::Saved(queued);
            }
            Answer::Submitted(request, result) if self.starts_root() => {
                let detail = result.err();
                if !request.supports_compose_confirmation() {
                    self.lost = true;
                } else if detail.as_ref().is_none_or(|error| error.uncertain) {
                    self.pending = Some(request);
                } else {
                    self.step = Step::Note;
                }
                self.notice = Some(detail.map_or_else(
                    || "Send unconfirmed. Draft kept. Check the source Inbox.".into(),
                    |error| error.message,
                ));
            }
            Answer::Submitted(request, Err(error)) => {
                self.notice = Some(error.message);
                self.pending = error.uncertain.then_some(request);
            }
            Answer::Submitted(request, Ok(_)) => self.pending = Some(request),
        }
    }

    fn run(&mut self, inbox: &Arc<dyn Inbox>, mut request: ScopedRequest, confirm: bool) {
        let inbox = Arc::clone(inbox);
        let root = self.starts_root();
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = match (root, confirm) {
                (true, true) => request.confirm_composition(inbox.as_ref()),
                (true, false) => request.submit_composition(inbox.as_ref()),
                (false, _) => request.submit_forward(inbox.as_ref(), false),
            };
            let _ = send.send(Answer::Submitted(request, result));
        });
        self.worker = Some(receive);
    }

    fn prepare_root(&mut self, inbox: &Arc<dyn Inbox>, request: Request) {
        let scope = match &self.origin {
            Origin::Topic(thread, roster) => Some((thread.source.clone(), roster.clone())),
            _ => None,
        };
        let inbox = Arc::clone(inbox);
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let prepared = match scope {
                Some((source, roster)) => request
                    .scoped(source, None)
                    .and_then(|request| request.prepare_composition(inbox.as_ref(), Some(roster))),
                None => request
                    .prepare_chat(inbox.as_ref())
                    .and_then(|request| request.prepare_composition(inbox.as_ref(), None)),
            };
            let _ = send.send(Answer::Prepared(prepared));
        });
        self.worker = Some(receive);
    }

    fn ready(&self) -> bool {
        self.roles.contains(&Some(RecipientRole::To))
    }

    fn recipients(&mut self, current: Vec<Selection>) -> Option<Vec<GroupRecipient>> {
        let current = match &self.origin {
            Origin::Topic(thread, _) => Self::topic_candidates(thread, current),
            _ => current,
        };
        let mut recipients = Vec::new();
        for (candidate, role) in self.candidates.iter().zip(&self.roles) {
            let Some(role) = role else {
                continue;
            };
            if !current.contains(candidate) {
                self.notice =
                    Some("A recipient is no longer available. Review the recipients.".into());
                return None;
            }
            recipients.push(GroupRecipient {
                node: candidate.peer.clone(),
                session: candidate.name.clone(),
                instance_id: candidate.instance.clone(),
                role: *role,
            });
        }
        Some(recipients)
    }

    fn submit(&mut self, inbox: &Arc<dyn Inbox>, current: Vec<Selection>) {
        let Some(recipients) = self.recipients(current) else {
            return;
        };
        let text = self.note.text();
        match &self.origin {
            Origin::Forward(thread) => {
                let request = Request::Group(InboxOp::Forward {
                    message_id: self.messages[self.message].0.clone(),
                    recipients,
                    text: (!text.trim().is_empty()).then(|| text.to_owned()),
                });
                match request.scoped(thread.source.clone(), None) {
                    Ok(request) => self.run(inbox, request, false),
                    Err(error) => self.notice = Some(error.message),
                }
            }
            Origin::Chat | Origin::Topic(..) => {
                if text.trim().is_empty() || text.len() > 64 * 1024 {
                    self.notice = Some("Write a message of up to 64 KiB.".into());
                    return;
                }
                let title = self.subject.text().trim();
                self.prepare_root(
                    inbox,
                    Request::Group(InboxOp::SendMany {
                        recipients,
                        subject: (!title.is_empty()).then(|| title.to_owned()),
                        text: text.to_owned(),
                    }),
                );
            }
        }
    }

    pub(super) fn event(
        &mut self,
        event: &Event,
        inbox: &Arc<dyn Inbox>,
        keymap: &Snapshot,
        candidates: impl FnOnce() -> Vec<Selection>,
    ) -> bool {
        if let Event::Paste(text) = event {
            if !self.in_flight() {
                match self.step {
                    Step::Subject => self.subject.insert_text(text),
                    Step::Note => self.note.insert_text(text),
                    _ => {}
                }
            }
            return false;
        }
        let Event::Key(key) = event else {
            return false;
        };
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if key.modifiers.is_empty() && key.code == KeyCode::Esc {
            if self.in_flight() {
                self.visible = false;
                return false;
            }
            self.step = match self.step {
                Step::Note if self.starts_root() => Step::Subject,
                Step::Note | Step::Subject => Step::Recipients,
                Step::Review(_) => Step::Note,
                _ => return true,
            };
            self.notice = None;
            return false;
        }
        if self.worker.is_some() {
            return false;
        }
        if self.lost {
            return self.starts_root()
                && key.modifiers.is_empty()
                && key.code == KeyCode::Char('x');
        }
        if let Some(request) = &self.pending {
            if key.modifiers.is_empty() && key.code == KeyCode::Char('c') {
                self.run(inbox, request.clone(), true);
            }
            return self.starts_root()
                && key.modifiers.is_empty()
                && key.code == KeyCode::Char('x');
        }
        match self.step {
            Step::Message if key.modifiers.is_empty() => match key.code {
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down => self.selected = (self.selected + 1).min(self.messages.len() - 1),
                KeyCode::Enter => {
                    self.message = self.selected;
                    self.selected = 0;
                    self.step = Step::Recipients;
                }
                _ => {}
            },
            Step::Recipients if key.modifiers.is_empty() => match key.code {
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(self.roles.len().saturating_sub(1))
                }
                KeyCode::Char('t' | 'c') => {
                    let full = self.roles.iter().flatten().count() == 64;
                    if let Some(role) = self
                        .roles
                        .get_mut(self.selected)
                        .filter(|role| !full || role.is_some())
                    {
                        let chosen = if key.code == KeyCode::Char('t') {
                            RecipientRole::To
                        } else {
                            RecipientRole::Cc
                        };
                        *role = (*role != Some(chosen)).then_some(chosen);
                    }
                }
                KeyCode::Enter if self.ready() => {
                    self.step = if self.starts_root() {
                        Step::Subject
                    } else {
                        Step::Note
                    };
                }
                _ => {}
            },
            Step::Subject => {
                if matches!(
                    self.subject.handle_key(*key, keymap),
                    ComposerAction::Submit(_)
                ) {
                    let title = self.subject.text().trim();
                    if self.is_topic() && title.is_empty() {
                        self.notice = Some("Enter a title for this topic.".into());
                    } else if title.len() > 512 || title.chars().any(char::is_control) {
                        self.notice = Some("Enter a title of up to 512 bytes.".into());
                    } else {
                        self.notice = None;
                        self.step = Step::Note;
                    }
                }
            }
            Step::Note => {
                if matches!(
                    self.note.handle_key(*key, keymap),
                    ComposerAction::Submit(_)
                ) {
                    self.submit(inbox, candidates());
                }
            }
            Step::Review(ref request) if key.modifiers.is_empty() && key.code == KeyCode::Enter => {
                let request = (**request).clone();
                if self.recipients(candidates()).is_some() {
                    self.run(inbox, request, false);
                }
            }
            _ => {}
        }
        false
    }

    pub(super) fn frame(&self, cols: u16, rows: u16) -> String {
        let width = usize::from(cols);
        let room = usize::from(rows).saturating_sub(4);
        let mut lines = vec![match (&self.origin, &self.step) {
            (Origin::Chat, Step::Review(request)) => {
                format!(
                    "New Chat · {}",
                    super::source_label(request.source().destination())
                )
            }
            (Origin::Chat, _) => "New Chat".into(),
            (Origin::Topic(thread, _), _) => format!(
                "New Topic · {}",
                super::source_label(thread.source.destination())
            ),
            (Origin::Forward(thread), _) => {
                format!(
                    "Forward · {}",
                    super::source_label(thread.source.destination())
                )
            }
        }];
        let controls = if self.worker.is_some() {
            lines.push(
                if self.starts_root() {
                    "Checking Inbox…"
                } else {
                    "Checking Forward…"
                }
                .into(),
            );
            "Esc hide"
        } else if self.lost {
            if self.starts_root() {
                lines.extend(self.note.display_lines("Message: ", width, 3));
                "Esc hide · x close draft after checking Inbox"
            } else {
                "Esc hide"
            }
        } else if self.pending.is_some() {
            if self.starts_root() {
                lines.extend(self.note.display_lines("Message: ", width, 3));
                "c check saved copy · Esc hide · x close draft"
            } else {
                lines.extend(self.note.display_lines("Note: ", width, 3));
                "c check saved copy · Esc hide"
            }
        } else {
            match self.step {
                Step::Message => {
                    lines.extend(
                        self.messages
                            .iter()
                            .enumerate()
                            .skip(self.selected.saturating_sub(room.saturating_sub(1)))
                            .take(room)
                            .map(|(at, (_, label))| row(at == self.selected, label)),
                    );
                    "↑↓ select original · Enter recipients · Esc cancel"
                }
                Step::Recipients => {
                    lines.extend(
                        self.candidates
                            .iter()
                            .enumerate()
                            .skip(self.selected.saturating_sub(room.saturating_sub(1)))
                            .take(room)
                            .map(|(at, candidate)| {
                                let role = match self.roles[at] {
                                    Some(RecipientRole::To) => "To",
                                    Some(RecipientRole::Cc) => "CC",
                                    None => "  ",
                                };
                                let node = candidate
                                    .peer
                                    .as_deref()
                                    .map_or_else(|| "local".into(), super::source_label);
                                row(
                                    at == self.selected,
                                    &format!("{role}  {} · {node}", candidate.name),
                                )
                            }),
                    );
                    if self.ready() {
                        if self.starts_root() {
                            "↑↓ select · t To · c CC · Enter title · Esc cancel"
                        } else {
                            "↑↓ select · t To · c CC · Enter note · Esc cancel"
                        }
                    } else {
                        "↑↓ select · t To · c CC · Choose at least one To · Esc cancel"
                    }
                }
                Step::Subject => {
                    let title = if self.is_topic() {
                        "Title: "
                    } else {
                        "Title (optional): "
                    };
                    lines.extend(self.subject.display_lines(title, width, 2));
                    "Enter message · Esc recipients"
                }
                Step::Note if self.starts_root() => {
                    lines.extend(self.note.display_lines("Message: ", width, 3));
                    "Enter review · Esc title"
                }
                Step::Note => {
                    lines.push(self.messages[self.message].1.clone());
                    lines.extend(self.note.display_lines("Optional note: ", width, 3));
                    "Enter forward · Esc recipients"
                }
                Step::Review(_) => {
                    let to = self
                        .roles
                        .iter()
                        .filter(|role| **role == Some(RecipientRole::To))
                        .count();
                    let cc = self
                        .roles
                        .iter()
                        .filter(|role| **role == Some(RecipientRole::Cc))
                        .count();
                    lines.push(format!(
                        "{} · {to} To · {cc} CC",
                        self.subject.text().trim()
                    ));
                    lines.extend(self.note.display_lines("Message: ", width, 3));
                    "Enter send · Esc edit"
                }
                Step::Saved(queued) if self.starts_root() => {
                    let kind = if self.is_topic() { "Topic" } else { "Chat" };
                    let destination = if queued {
                        " · remote delivery queued"
                    } else {
                        " to Inbox"
                    };
                    lines.push(format!("{kind} saved{destination}"));
                    if self.is_topic() {
                        "Esc thread"
                    } else {
                        "Esc Chat"
                    }
                }
                Step::Saved(queued) => {
                    lines.push(
                        if queued {
                            "Forward saved · remote delivery queued"
                        } else {
                            "Forward saved to Inbox"
                        }
                        .into(),
                    );
                    "Esc thread"
                }
            }
        };
        lines.extend(self.notice.iter().cloned());
        lines.push(controls.into());
        lines
            .into_iter()
            .map(|line| plain_row(&line, width))
            .collect::<Vec<_>>()
            .join("\r\n")
    }
}

fn row(selected: bool, label: &str) -> String {
    format!("{} {label}", if selected { '›' } else { ' ' })
}
