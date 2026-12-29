//! A reply from the overview holds one immutable intent until it is confirmed.

use super::{Inbox, Message, ThreadTarget};
use crate::terminal::{
    input::composer::{ComposerAction, LineComposer},
    keybindings::Snapshot,
};
use crossterm::event::{Event, KeyCode, KeyEventKind};
use remuda_client_core::inbox::{new_request_id, WorkspaceInboxOp};
use remuda_core::{
    protocol::Response,
    workspace::inbox::{
        DirectReplyAction, DirectReplyTarget, GroupRecipient, GroupReplyAction,
        GroupReplySubsetIntent, GroupReplyTarget, InboxOp,
    },
};
use serde::Deserialize;
use std::sync::{mpsc, Arc};

#[derive(Clone)]
pub(super) enum Parent {
    Direct {
        target: DirectReplyTarget,
        alias: String,
    },
    Group {
        target: GroupReplyTarget,
        recipients: Vec<GroupRecipient>,
    },
    Admission {
        target: GroupReplyTarget,
        recipient: GroupRecipient,
    },
}

impl Parent {
    pub(super) fn new(thread: &ThreadTarget, message: &Message) -> Option<Self> {
        let source = thread.source.destination();
        let to = message.to.as_ref()?;
        let from = &message.from;
        if message.storage_node()? != source
            || message.thread_id != thread.id
            || from.kind.is_none()
            || from.kind.as_deref() == Some("operator")
            || from.host.as_deref() != Some("local")
            || to.kind.as_deref() != Some("operator")
            || to.host.as_deref() != Some("local")
            || message.receipt_of.is_some()
            || message.forward_of.is_some()
            || !message.recipients.is_empty()
        {
            return None;
        }
        Some(Self::Direct {
            alias: from.alias.clone(),
            target: DirectReplyTarget {
                source: source.into(),
                operator_id: to.id.clone()?,
                thread_id: thread.id.clone(),
                message_id: message.message_id.clone(),
                recipient_id: from.id.clone()?,
                session: from.session.clone()?,
                instance_id: from.instance_id.clone()?,
            },
        })
    }

    pub(super) fn group(thread: &ThreadTarget, message: &Message) -> Option<Self> {
        let from = std::iter::once(&message.from)
            .chain(
                message
                    .recipients
                    .iter()
                    .map(|recipient| &recipient.address),
            )
            .find(|address| {
                address.kind.as_deref() == Some("operator")
                    && address.host.as_deref() == Some("local")
            })?;
        Some(Self::Group {
            target: GroupReplyTarget {
                source: thread.source.destination().into(),
                operator_id: from.id.clone()?,
                thread_id: thread.id.clone(),
                message_id: message.message_id.clone(),
            },
            recipients: Vec::new(),
        })
    }

    fn belongs_to(&self, thread: &ThreadTarget) -> bool {
        let (source, id) = match self {
            Self::Direct { target, .. } => (&target.source, &target.thread_id),
            Self::Group { target, .. } | Self::Admission { target, .. } => {
                (&target.source, &target.thread_id)
            }
        };
        source == thread.source.destination() && id == &thread.id
    }

    pub(super) fn addressed_to(self, recipients: Vec<GroupRecipient>) -> Option<Self> {
        let Self::Group { target, .. } = self else {
            return None;
        };
        (!recipients.is_empty()).then_some(Self::Group { target, recipients })
    }

    pub(super) fn inviting(self, recipient: GroupRecipient) -> Option<Self> {
        let Self::Group { target, .. } = self else {
            return None;
        };
        Some(Self::Admission { target, recipient })
    }

    fn selected_count(&self) -> usize {
        match self {
            Self::Group { recipients, .. } => recipients.len(),
            Self::Direct { .. } | Self::Admission { .. } => 0,
        }
    }

    fn operation(self, action: DirectReplyAction, audience: Option<String>) -> Option<InboxOp> {
        Some(match self {
            Self::Direct { target, .. } => InboxOp::DirectReply { target, action },
            Self::Admission { target, recipient } => InboxOp::GuardedGroupReply {
                target,
                action: GroupReplyAction::Admit {
                    recipient,
                    intent: group_intent(action, audience)?,
                },
            },
            Self::Group { target, recipients } => InboxOp::GuardedGroupReply {
                target,
                action: match (action, recipients.as_slice()) {
                    (DirectReplyAction::Prepare, []) => GroupReplyAction::Prepare,
                    (DirectReplyAction::Submit { text }, []) => GroupReplyAction::Submit {
                        text,
                        audience: audience?,
                    },
                    (DirectReplyAction::Confirm { text }, []) => GroupReplyAction::Confirm {
                        text,
                        audience: audience?,
                    },
                    (DirectReplyAction::Prepare, [recipient]) => {
                        GroupReplyAction::PrepareSelected {
                            recipient: recipient.clone(),
                        }
                    }
                    (DirectReplyAction::Submit { text }, [recipient]) => {
                        GroupReplyAction::SubmitSelected {
                            recipient: recipient.clone(),
                            text,
                            audience: audience?,
                        }
                    }
                    (DirectReplyAction::Confirm { text }, [recipient]) => {
                        GroupReplyAction::ConfirmSelected {
                            recipient: recipient.clone(),
                            text,
                            audience: audience?,
                        }
                    }
                    (action, _) => GroupReplyAction::SelectedSubset {
                        recipients,
                        intent: group_intent(action, audience)?,
                    },
                },
            },
        })
    }
}

fn group_intent(
    action: DirectReplyAction,
    audience: Option<String>,
) -> Option<GroupReplySubsetIntent> {
    Some(match action {
        DirectReplyAction::Prepare => GroupReplySubsetIntent::Prepare,
        DirectReplyAction::Submit { text } => GroupReplySubsetIntent::Submit {
            text,
            audience: audience?,
        },
        DirectReplyAction::Confirm { text } => GroupReplySubsetIntent::Confirm {
            text,
            audience: audience?,
        },
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ready,
    ReadOnly,
    Stale,
    Unconfirmed,
    Confirmed,
}

#[derive(Deserialize)]
struct Evidence {
    direct: Option<Status>,
    group: Option<Status>,
    selected_group: Option<Status>,
    admission: Option<Status>,
    message_id: Option<String>,
    audience: Option<String>,
}

#[derive(Deserialize)]
struct ReplyOutcome {
    value: Evidence,
}

fn call(inbox: &dyn Inbox, operation: InboxOp, request_id: Option<String>) -> Option<Evidence> {
    let command = WorkspaceInboxOp::Scoped {
        source: operation.native_reply_source().map(str::to_owned),
        operation,
        request_id,
    };
    let Response::Value(value) = inbox.workspace_inbox(&command).ok()? else {
        return None;
    };
    serde_json::from_str::<ReplyOutcome>(&value)
        .ok()
        .map(|reply| reply.value)
}

struct Audience {
    token: String,
    labels: Vec<String>,
}

impl Audience {
    fn decode(token: String) -> Option<Self> {
        let (_, _, pins): (String, u64, Vec<[String; 6]>) = serde_json::from_str(&token).ok()?;
        let labels = pins
            .into_iter()
            .map(|[node, kind, session, instance, _id, role]| {
                format!("{role} · {session} ({kind}) · {node} · {instance}")
            })
            .collect::<Vec<_>>();
        (!labels.is_empty()).then_some(Self { token, labels })
    }
}

enum State {
    Preparing(Option<String>),
    Review {
        draft: Option<String>,
        offset: usize,
        at_end: bool,
    },
    Stale(String),
    ReadOnly(Option<String>),
    Draft(LineComposer),
    Pending {
        request_id: String,
        text: String,
    },
    Confirmed,
}

pub(super) struct Reply {
    parent: Parent,
    state: State,
    job: Option<Job>,
    audience: Option<Audience>,
}

struct Job {
    answer: mpsc::Receiver<Option<Evidence>>,
    submitting: bool,
}

impl Reply {
    pub(super) fn prepare(parent: Parent, inbox: &Arc<dyn Inbox>) -> Self {
        let mut reply = Self {
            parent,
            state: State::Preparing(None),
            job: None,
            audience: None,
        };
        reply.run(inbox, DirectReplyAction::Prepare, None);
        reply
    }

    fn run(&mut self, inbox: &Arc<dyn Inbox>, action: DirectReplyAction, id: Option<String>) {
        let inbox = Arc::clone(inbox);
        let submitting = matches!(action, DirectReplyAction::Submit { .. });
        let Some(operation) = self.parent.clone().operation(
            action,
            self.audience
                .as_ref()
                .map(|audience| audience.token.clone()),
        ) else {
            return;
        };
        let (sender, answer) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = sender.send(call(inbox.as_ref(), operation, id));
        });
        self.job = Some(Job { answer, submitting });
    }

    pub(super) fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let reply = match job.answer.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let submitting = job.submitting;
        self.job = None;
        let group = !matches!(self.parent, Parent::Direct { .. });
        let selected = self.parent.selected_count();
        let (status, message_id, audience) = reply.map_or((None, None, None), |reply| {
            let status = match &self.parent {
                Parent::Direct { .. } => reply.direct,
                Parent::Group { recipients, .. } if recipients.is_empty() => reply.group,
                Parent::Group { .. } => reply.selected_group,
                Parent::Admission { .. } => reply.admission,
            };
            (status, reply.message_id, reply.audience)
        });
        match (&self.state, status) {
            (State::Preparing(draft), Some(Status::Ready)) if group => {
                self.audience = audience
                    .and_then(Audience::decode)
                    .filter(|audience| selected == 0 || audience.labels.len() == selected);
                self.state = if self.audience.is_some() {
                    State::Review {
                        draft: draft.clone(),
                        offset: 0,
                        at_end: false,
                    }
                } else {
                    State::ReadOnly(draft.clone())
                };
            }
            (State::Preparing(_), Some(Status::Ready)) => {
                self.state = State::Draft(LineComposer::default());
            }
            (State::Preparing(draft), _) => self.state = State::ReadOnly(draft.clone()),
            (State::Pending { .. }, Some(Status::Confirmed))
                if message_id.is_some_and(|id| !id.is_empty()) =>
            {
                self.state = State::Confirmed;
            }
            (State::Pending { text, .. }, Some(Status::ReadOnly)) if submitting && !group => {
                self.state = State::ReadOnly(Some(text.clone()));
            }
            (State::Pending { text, .. }, Some(Status::Stale)) if submitting && group => {
                self.state = State::Stale(text.clone());
            }
            // Ambiguous outcomes can only be checked against the same stored intent.
            _ => {}
        }
    }

    pub(super) fn holds_submission(&self) -> bool {
        matches!(self.state, State::Pending { .. })
    }

    pub(super) fn applies(&self, thread: &ThreadTarget) -> bool {
        self.parent.belongs_to(thread)
    }

    pub(super) fn cancel_on(&self, event: &Event) -> bool {
        matches!(
            self.state,
            State::Draft(_)
                | State::ReadOnly(_)
                | State::Preparing(_)
                | State::Review { .. }
                | State::Stale(_)
        ) && matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc)
    }

    pub(super) fn event(
        &mut self,
        event: &Event,
        inbox: &Arc<dyn Inbox>,
        keymap: &Snapshot,
    ) -> bool {
        if let State::Draft(input) = &mut self.state {
            match event {
                Event::Paste(text) => input.insert_text(text),
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && matches!(input.handle_key(*key, keymap), ComposerAction::Submit(_))
                        && !input.text().trim().is_empty()
                        && input.text().len() <= 65536 =>
                {
                    let text = input.text().to_owned();
                    match new_request_id() {
                        Ok(id) => {
                            self.state = State::Pending {
                                request_id: id.clone(),
                                text: text.clone(),
                            };
                            self.run(inbox, DirectReplyAction::Submit { text }, Some(id));
                        }
                        Err(_) => self.state = State::ReadOnly(Some(text)),
                    }
                }
                _ => {}
            }
            return true;
        }
        let Event::Key(key) = event else { return false };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return false;
        }
        if let State::Review {
            draft,
            offset,
            at_end,
        } = &mut self.state
        {
            match key.code {
                KeyCode::Up => *offset = offset.saturating_sub(1),
                KeyCode::Down if !*at_end => *offset += 1,
                KeyCode::Enter if *at_end => {
                    let mut input = LineComposer::default();
                    if let Some(text) = draft {
                        input.insert_text(text);
                    }
                    self.state = State::Draft(input);
                }
                _ => {}
            }
            return true;
        }
        if let State::Stale(text) = &self.state {
            if key.code == KeyCode::Char('r') && self.job.is_none() {
                self.state = State::Preparing(Some(text.clone()));
                self.run(inbox, DirectReplyAction::Prepare, None);
            }
            return true;
        }
        if let State::Pending { request_id, text } = &self.state {
            if key.code == KeyCode::Char('c') && self.job.is_none() {
                self.run(
                    inbox,
                    DirectReplyAction::Confirm { text: text.clone() },
                    Some(request_id.clone()),
                );
                return true;
            }
            return matches!(key.code, KeyCode::Enter | KeyCode::Char('r' | 'c'));
        }
        false
    }

    pub(super) fn lines(&mut self, width: usize, height: usize) -> Vec<String> {
        match &mut self.state {
            State::Preparing(_) => vec!["Checking reply recipient…".into()],
            State::Review { offset, at_end, .. } => {
                let Some(audience) = &self.audience else {
                    return Vec::new();
                };
                let rows: Vec<_> = audience
                    .labels
                    .iter()
                    .flat_map(|label| super::plain_lines(label, width))
                    .collect();
                let room = height.saturating_sub(5).min(rows.len());
                *at_end = room > 0 && offset.saturating_add(room) >= rows.len();
                let count = audience.labels.len();
                let noun = if count == 1 {
                    "recipient"
                } else {
                    "recipients"
                };
                let title = match &self.parent {
                    Parent::Admission { recipient, .. } => {
                        format!("Invite {} · sends to {count} {noun}", recipient.session)
                    }
                    _ => match self.parent.selected_count() {
                        0 => format!("Reply All to {count} {noun}"),
                        1 => "Reply to selected participant".into(),
                        _ => format!("Reply to {count} selected participants"),
                    },
                };
                let mut lines = vec![title];
                lines.extend(rows.into_iter().skip(*offset).take(room));
                lines.push(
                    if *at_end {
                        "Enter accepts audience · Esc cancels"
                    } else {
                        "↓ more recipients · Esc cancels"
                    }
                    .into(),
                );
                lines
            }
            State::Stale(text) => {
                let mut lines = super::plain_lines(text, width);
                lines.truncate(3);
                lines.push("Audience changed · r review again · draft kept".into());
                lines
            }
            State::ReadOnly(draft) => {
                let reason = match &self.parent {
                    Parent::Group { recipients, .. } if !recipients.is_empty() => {
                        "Selected participant reply unavailable · read only"
                    }
                    Parent::Group { target, .. }
                        if target.source
                            == remuda_core::workspace::cluster_inbox::STANDALONE_INBOX =>
                    {
                        "Managed Reply All requires cluster membership"
                    }
                    Parent::Group { .. } => "Managed Reply All unavailable · read only",
                    Parent::Direct { .. } => "Reply unavailable · read only",
                    Parent::Admission { .. } => "Invitation unavailable · read only",
                };
                draft.iter().cloned().chain([reason.into()]).collect()
            }
            State::Draft(input) => {
                let target = match &self.parent {
                    Parent::Direct { alias, .. } => format!("Reply to {alias}"),
                    Parent::Admission { recipient, .. } => format!(
                        "Invite {} and notify reviewed recipients",
                        recipient.session
                    ),
                    Parent::Group { recipients, .. } => match recipients.as_slice() {
                        [] => "Reply All to reviewed recipients".into(),
                        [recipient] => format!("Reply to {}", recipient.session),
                        _ => format!("Reply to {} selected participants", recipients.len()),
                    },
                };
                let mut lines = vec![format!("{target} · Enter sends · Esc cancels")];
                lines.extend(input.display_lines("> ", width, 3));
                if input.text().len() > 65536 {
                    lines.push("Reply exceeds 64 KiB".into());
                }
                lines
            }
            State::Pending { text, .. } => {
                let status = if self.job.is_some() {
                    "Checking submission…"
                } else if matches!(self.parent, Parent::Admission { .. }) {
                    "Invitation unconfirmed · c check status · draft kept"
                } else {
                    "Reply unconfirmed · c check status · draft kept"
                };
                let mut lines = super::plain_lines(text, width);
                lines.truncate(3);
                lines.push(status.into());
                lines
            }
            State::Confirmed if matches!(self.parent, Parent::Admission { .. }) => {
                vec!["Invitation saved to Inbox".into()]
            }
            State::Confirmed => vec!["Reply saved to Inbox".into()],
        }
    }
}
