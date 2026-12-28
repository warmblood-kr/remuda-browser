//! Read the roster held by the opened group's authenticated mailbox.

use super::{plain_row, source_label, ThreadTarget};
use remuda_client_core::inbox::{Failure, Inbox, Reply, Request, ThreadRoster};
use remuda_core::workspace::inbox::InboxOp;
use std::sync::{mpsc, Arc};

pub(super) struct Participants {
    answer: mpsc::Receiver<Result<ThreadRoster, Failure>>,
    roster: Option<Result<ThreadRoster, Failure>>,
    offset: usize,
}

impl Participants {
    pub(super) fn load(inbox: Arc<dyn Inbox>, thread: &ThreadTarget, parent: &str) -> Self {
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
        }
    }

    pub(super) fn scroll_up(&mut self) {
        self.offset = self.offset.saturating_sub(1);
    }

    pub(super) fn scroll_down(&mut self) {
        self.offset = self.offset.saturating_add(1);
    }

    pub(super) fn frame(&mut self, origin: &str, width: usize, height: usize) -> String {
        if self.roster.is_none() {
            self.roster = match self.answer.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(unavailable())),
                Err(mpsc::TryRecvError::Empty) => None,
            };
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
                .map(|member| {
                    let node = source_label(member.node.as_deref().unwrap_or(origin));
                    let status = if member.pending { " · pending" } else { "" };
                    format!("{} · {node}{status}", member.session)
                })
                .collect(),
        };
        let room = height.saturating_sub(2);
        self.offset = self.offset.min(rows.len().saturating_sub(room));
        let title = format!("Participants · {}", source_label(origin));
        let body = [title]
            .into_iter()
            .chain(rows.into_iter().skip(self.offset).take(room))
            .chain(["↑↓ scroll · Esc thread".into()])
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
