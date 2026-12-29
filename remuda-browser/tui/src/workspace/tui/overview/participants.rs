//! Read the roster held by the opened group's authenticated mailbox.

use super::{plain_row, source_label, ThreadTarget};
use remuda_client_core::inbox::{
    Failure, Inbox, Reply, Request, Selection, ThreadRoster, TopicRoster,
};
use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole, ThreadRemovalIntent};
use std::{
    collections::BTreeSet,
    sync::{mpsc, Arc},
};

pub(super) struct Participants {
    answer: mpsc::Receiver<Result<ThreadRoster, Failure>>,
    roster: Option<Result<ThreadRoster, Failure>>,
    offset: usize,
    selected: Option<usize>,
    marked: BTreeSet<usize>,
    invite: Option<super::invite::Invite>,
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
            marked: BTreeSet::new(),
            invite: None,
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

    fn recipient(&self, index: usize, origin: &str) -> Option<GroupRecipient> {
        let mut recipient = self
            .roster
            .as_ref()?
            .as_ref()
            .ok()?
            .reply_recipient_at(index, origin)?;
        if recipient.node.as_deref() == Some(origin) {
            recipient.node = None;
        }
        Some(recipient)
    }

    pub(super) fn toggle_recipient(&mut self, origin: &str) {
        if let Some(index) = self
            .selected
            .filter(|index| self.recipient(*index, origin).is_some())
        {
            if !self.marked.remove(&index) {
                self.marked.insert(index);
            }
        }
    }

    pub(super) fn reply_recipients(&self, origin: &str) -> Vec<GroupRecipient> {
        if self.marked.is_empty() {
            return self
                .selected
                .and_then(|index| self.recipient(index, origin))
                .into_iter()
                .collect();
        }
        self.marked
            .iter()
            .filter_map(|index| self.recipient(*index, origin))
            .collect()
    }

    fn topic_recipients(&self, origin: &str) -> Option<(u64, Vec<GroupRecipient>)> {
        let roster = self.roster.as_ref()?.as_ref().ok()?;
        let active = roster.active_group_recipients(origin);
        (self.selected.is_some() && roster.can_manage && !active.is_empty())
            .then_some((roster.revision, active))
    }

    pub(super) fn topic_roster(&self, origin: &str, parent_id: String) -> Option<TopicRoster> {
        let (revision, active) = self.topic_recipients(origin)?;
        Some(TopicRoster {
            parent_id,
            revision,
            active,
        })
    }

    fn can_invite(&self) -> bool {
        self.selected.is_some()
            && self
                .roster
                .as_ref()
                .and_then(|roster| roster.as_ref().ok())
                .is_some_and(|roster| roster.can_manage && roster.revision > 0)
    }

    pub(super) fn start_invite(&mut self, origin: &str, candidates: Vec<Selection>) {
        if !self.can_invite() {
            return;
        }
        let Some(Ok(roster)) = &self.roster else {
            return;
        };
        self.invite = Some(super::invite::Invite::new(
            candidates
                .into_iter()
                .filter(|candidate| {
                    let Some(node) = candidate.peer.as_deref() else {
                        return false;
                    };
                    !roster.members.iter().any(|member| {
                        member.node.as_deref().unwrap_or(origin) == node
                            && member.session == candidate.name
                            && member.instance_id.as_deref() == Some(candidate.instance.as_str())
                    })
                })
                .collect(),
        ));
    }

    pub(super) fn inviting(&self) -> bool {
        self.invite.is_some()
    }

    pub(super) fn invite(&mut self) -> Option<&mut super::invite::Invite> {
        self.invite.as_mut()
    }

    pub(super) fn close_invite(&mut self) {
        self.invite = None;
    }

    pub(super) fn removal_intent(&self, origin: &str) -> Option<ThreadRemovalIntent> {
        let roster = self.roster.as_ref()?.as_ref().ok()?;
        if !roster.can_manage || !self.marked.is_empty() {
            return None;
        }
        let member = roster.members.get(self.selected?)?;
        Some(ThreadRemovalIntent {
            revision: roster.revision,
            pending: member.pending,
            recipient: GroupRecipient {
                node: member.node.clone().filter(|node| node != origin),
                session: member.session.clone(),
                instance_id: member.instance_id.clone()?,
                role: RecipientRole::To,
            },
        })
    }

    pub(super) fn frame(&mut self, origin: &str, width: usize, height: usize) -> String {
        if let Some(invite) = &self.invite {
            return invite.frame(origin, width, height);
        }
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
                    let mark = if self.marked.contains(&index) {
                        "✓ "
                    } else {
                        ""
                    };
                    format!("{cursor}{mark}{} · {node}{status}", member.session)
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
        let footer = match self.reply_recipients(origin).len() {
            0 => "↑↓ scroll · Esc thread".into(),
            1 => "Enter reply to participant · Space select · Esc thread".into(),
            count => format!("Enter reply to {count} participants · Space toggle · Esc thread"),
        };
        let footer = if self.removal_intent(origin).is_some() {
            format!("d remove · {footer}")
        } else {
            footer
        };
        let footer = if self.can_invite() {
            format!("i invite · {footer}")
        } else {
            footer
        };
        let footer = if self.topic_recipients(origin).is_some() {
            format!("n new topic · {footer}")
        } else {
            footer
        };
        let title = format!("Participants · {}", source_label(origin));
        let body = [title]
            .into_iter()
            .chain(rows.into_iter().skip(self.offset).take(room))
            .chain([footer])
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
