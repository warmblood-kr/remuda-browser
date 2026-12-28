//! Forward one exact message through the shared operator Inbox.

use super::{plain_row, Thread, ThreadTarget};
use crate::terminal::{
    input::composer::{ComposerAction, LineComposer},
    keybindings::Snapshot,
};
use crossterm::event::{Event, KeyCode, KeyEventKind};
use remuda_client_core::inbox::{
    Failure, GroupRecipient, Inbox, RecipientRole, Reply, Request, ScopedRequest, Selection,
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
    Note,
    Saved(bool),
}

pub(super) struct Forward {
    thread: ThreadTarget,
    messages: Vec<(String, String)>,
    candidates: Vec<Selection>,
    roles: Vec<Option<RecipientRole>>,
    step: Step,
    selected: usize,
    message: usize,
    note: LineComposer,
    notice: Option<String>,
    pending: Option<ScopedRequest>,
    worker: Option<mpsc::Receiver<(ScopedRequest, Result)>>,
    visible: bool,
    lost: bool,
}

impl Forward {
    pub(super) fn new(thread: &Thread, candidates: Vec<Selection>) -> Option<Self> {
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
        let roles = vec![None; candidates.len()];
        Some(Self {
            thread: thread.target.clone(),
            messages,
            candidates,
            roles,
            step: Step::Message,
            selected: 0,
            message: 0,
            note: LineComposer::default(),
            notice: None,
            pending: None,
            worker: None,
            visible: true,
            lost: false,
        })
    }

    pub(super) fn applies(&self, thread: &ThreadTarget) -> bool {
        self.thread.id == thread.id
            && self.thread.source.destination() == thread.source.destination()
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
        let (request, result) = match job.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                self.lost = true;
                self.notice = Some("Forward worker stopped. Check the source Inbox.".into());
                return;
            }
        };
        self.worker = None;
        self.notice = None;
        match result {
            Ok(Reply::Sent { queued, .. }) => {
                self.pending = None;
                self.step = Step::Saved(queued);
            }
            Err(error) => {
                self.notice = Some(error.message);
                self.pending = error.uncertain.then_some(request);
            }
            Ok(_) => self.pending = Some(request),
        }
    }

    fn run(&mut self, inbox: &Arc<dyn Inbox>, mut request: ScopedRequest) {
        let inbox = Arc::clone(inbox);
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = request.submit_forward(inbox.as_ref(), false);
            let _ = send.send((request, result));
        });
        self.worker = Some(receive);
    }

    fn ready(&self) -> bool {
        self.roles.contains(&Some(RecipientRole::To))
    }

    fn submit(&mut self, inbox: &Arc<dyn Inbox>, current: Vec<Selection>) {
        let mut recipients = Vec::new();
        for (candidate, role) in self.candidates.iter().zip(&self.roles) {
            let Some(role) = role else {
                continue;
            };
            if !current.contains(candidate) {
                self.notice =
                    Some("A recipient is no longer available. Review the recipients.".into());
                return;
            }
            recipients.push(GroupRecipient {
                node: candidate.peer.clone(),
                session: candidate.name.clone(),
                instance_id: candidate.instance.clone(),
                role: *role,
            });
        }
        let text = self.note.text();
        let request = Request::Group(InboxOp::Forward {
            message_id: self.messages[self.message].0.clone(),
            recipients,
            text: (!text.trim().is_empty()).then(|| text.to_owned()),
        });
        match request.scoped(self.thread.source.clone(), None) {
            Ok(request) => self.run(inbox, request),
            Err(error) => self.notice = Some(error.message),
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
            if matches!(self.step, Step::Note) && !self.in_flight() {
                self.note.insert_text(text);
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
            if matches!(self.step, Step::Note) {
                self.step = Step::Recipients;
                return false;
            }
            return true;
        }
        if self.worker.is_some() || self.lost {
            return false;
        }
        if let Some(request) = &self.pending {
            if key.modifiers.is_empty() && key.code == KeyCode::Char('c') {
                self.run(inbox, request.clone());
            }
            return false;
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
                KeyCode::Enter if self.ready() => self.step = Step::Note,
                _ => {}
            },
            Step::Note => {
                if matches!(
                    self.note.handle_key(*key, keymap),
                    ComposerAction::Submit(_)
                ) {
                    self.submit(inbox, candidates());
                }
            }
            _ => {}
        }
        false
    }

    pub(super) fn frame(&self, cols: u16, rows: u16) -> String {
        let width = usize::from(cols);
        let room = usize::from(rows).saturating_sub(4);
        let mut lines = vec![format!(
            "Forward · {}",
            super::source_label(self.thread.source.destination())
        )];
        let controls = if self.worker.is_some() {
            lines.push("Checking Forward…".into());
            "Esc hide"
        } else if self.lost {
            "Esc hide"
        } else if self.pending.is_some() {
            lines.extend(self.note.display_lines("Note: ", width, 3));
            "c check saved copy · Esc hide"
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
                        "↑↓ select · t To · c CC · Enter note · Esc cancel"
                    } else {
                        "↑↓ select · t To · c CC · Choose at least one To · Esc cancel"
                    }
                }
                Step::Note => {
                    lines.push(self.messages[self.message].1.clone());
                    lines.extend(self.note.display_lines("Optional note: ", width, 3));
                    "Enter forward · Esc recipients"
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
