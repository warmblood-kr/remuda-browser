//! Read the roster held by the opened group's authenticated mailbox.

use super::{plain_row, source_label, ThreadTarget};
use remuda_client_core::inbox::{Failure, Inbox, Reply, Request, ThreadRoster};
use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole};
use std::sync::{mpsc, Arc};

pub(super) struct Participants {
    answer: mpsc::Receiver<Result<ThreadRoster, Failure>>,
    roster: Option<Result<ThreadRoster, Failure>>,
    offset: usize,
    selected: Option<usize>,
}

impl Participants {
    pub(super) fn load(inbox: Arc<dyn Inbox>, thread: &ThreadTarget, parent: &str) -> Self {
        let selected = inbox.supports_direct_reply().then_some(0);
        let request = Request::Group(InboxOp::ThreadRoster {
            message_id: parent.into(),
        });
        let source = thread.source.clone();
        let (sender, answer) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result =
                request
                    .read_at(inbox.as_ref(), &source, None)
                    .and_then(|reply| match reply {
                        Reply::ThreadRoster(roster) => Ok(roster),
                        _ => Err(unavailable()),
                    });
            let _ = sender.send(result);
        });
        Self {
            answer,
            roster: None,
            offset: 0,
            selected,
        }
    }

    pub(super) fn scroll_up(&mut self) {
        let position = self.selected.as_mut().unwrap_or(&mut self.offset);
        *position = position.saturating_sub(1);
    }

    pub(super) fn scroll_down(&mut self) {
        let position = self.selected.as_mut().unwrap_or(&mut self.offset);
        *position = position.saturating_add(1);
    }

    pub(super) fn reply_recipient(&self, origin: &str) -> Option<GroupRecipient> {
        let member = self
            .roster
            .as_ref()?
            .as_ref()
            .ok()?
            .members
            .get(self.selected?)?;
        if member.pending {
            return None;
        }
        Some(GroupRecipient {
            session: member.session.clone(),
            instance_id: member.instance_id.clone()?,
            node: member
                .node
                .as_ref()
                .filter(|node| node.as_str() != origin)
                .cloned(),
            role: RecipientRole::To,
        })
    }

    pub(super) fn frame(&mut self, origin: &str, width: usize, height: usize) -> String {
        if self.roster.is_none() {
            self.roster = match self.answer.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(unavailable())),
                Err(mpsc::TryRecvError::Empty) => None,
            };
        }
        if let (Some(selected), Some(Ok(roster))) = (&mut self.selected, &self.roster) {
            *selected = (*selected).min(roster.members.len().saturating_sub(1));
        }
        let rows = match &self.roster {
            None => vec!["Loading participants…".into()],
            Some(Err(error)) => vec![format!(
                "Participants unavailable · {}",
                error.message.lines().next().unwrap_or_default(),
            )],
            Some(Ok(roster)) if roster.members.is_empty() => vec!["No participants.".into()],
            Some(Ok(roster)) => roster
                .members
                .iter()
                .enumerate()
                .map(|(index, member)| {
                    let node = source_label(member.node.as_deref().unwrap_or(origin));
                    let status = if member.pending { " · pending" } else { "" };
                    let cursor = if self.selected == Some(index) {
                        "› "
                    } else {
                        ""
                    };
                    format!("{cursor}{} · {node}{status}", member.session)
                })
                .collect(),
        };
        let room = height.saturating_sub(2);
        if let Some(selected) = self.selected {
            if selected < self.offset {
                self.offset = selected;
            } else if let Some(first) = (selected + 1).checked_sub(room) {
                self.offset = self.offset.max(first);
            }
        }
        self.offset = self.offset.min(rows.len().saturating_sub(room));
        let footer = if self.reply_recipient(origin).is_some() {
            "Enter reply to participant · Esc thread"
        } else {
            "↑↓ scroll · Esc thread"
        };
        let title = format!("Participants · {}", source_label(origin));
        let body = [title]
            .into_iter()
            .chain(rows.into_iter().skip(self.offset).take(room))
            .chain([footer.into()])
            .take(height)
            .map(|line| plain_row(&line, width))
            .collect::<Vec<_>>()
            .join("\r\n");
        format!("\x1b[?25l{body}")
    }
}

fn unavailable() -> Failure {
    Failure {
        message: "Could not read the roster.".into(),
        uncertain: false,
    }
}
