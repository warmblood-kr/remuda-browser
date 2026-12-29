//! Review one exact participant and distinguish an outcome from a roster read.

use super::{plain_row, reply::Parent, source_label, Inbox, Message, ThreadTarget};
use crossterm::event::KeyCode;
use remuda_client_core::inbox::{GroupRemoval, RemovalOutcome};
use remuda_core::workspace::inbox::ThreadRemovalIntent;
use std::sync::{mpsc, Arc};

enum State {
    Review,
    Working(mpsc::Receiver<RemovalOutcome>),
    Outcome(RemovalOutcome),
}

pub(super) struct Removal {
    thread: ThreadTarget,
    command: GroupRemoval,
    member: String,
    state: State,
    visible: bool,
}

impl Removal {
    pub(super) fn review(
        thread: &ThreadTarget,
        message: &Message,
        intent: ThreadRemovalIntent,
    ) -> Option<Self> {
        let Parent::Group { target, .. } = Parent::group(thread, message)? else {
            return None;
        };
        let source = source_label(
            intent
                .recipient
                .node
                .as_deref()
                .unwrap_or(thread.source.destination()),
        );
        let status = if intent.pending {
            " · pending"
        } else {
            " · active"
        };
        let member = format!("{} · {source}{status}", intent.recipient.session);
        Some(Self {
            thread: thread.clone(),
            command: GroupRemoval::review(target, intent).ok()?,
            member,
            state: State::Review,
            visible: true,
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

    pub(super) fn holds_request(&self) -> bool {
        matches!(
            self.state,
            State::Working(_) | State::Outcome(RemovalOutcome::Unconfirmed)
        )
    }

    pub(super) fn event(&mut self, key: KeyCode, inbox: &Arc<dyn Inbox>) -> bool {
        match (key, &self.state) {
            (KeyCode::Esc, _) if self.holds_request() => self.visible = false,
            (KeyCode::Esc, _) => return true,
            (KeyCode::Char('x'), State::Outcome(RemovalOutcome::Unconfirmed)) => return true,
            (KeyCode::Enter, State::Review) => self.run(inbox, false),
            (KeyCode::Char('c'), State::Outcome(RemovalOutcome::Unconfirmed)) => {
                self.run(inbox, true);
            }
            _ => {}
        }
        false
    }

    fn run(&mut self, inbox: &Arc<dyn Inbox>, verify: bool) {
        let (sender, answer) = mpsc::sync_channel(1);
        let command = self.command.clone();
        let inbox = Arc::clone(inbox);
        std::thread::spawn(move || {
            let outcome = if verify {
                match command.confirm(inbox.as_ref()) {
                    record @ RemovalOutcome::Committed { .. } => record,
                    _ => RemovalOutcome::Unconfirmed,
                }
            } else {
                command.submit(inbox.as_ref())
            };
            let _ = sender.send(outcome);
        });
        self.state = State::Working(answer);
    }

    pub(super) fn poll(&mut self) {
        let State::Working(answer) = &self.state else {
            return;
        };
        self.state = match answer.try_recv() {
            Ok(outcome) => State::Outcome(outcome),
            Err(mpsc::TryRecvError::Disconnected) => State::Outcome(RemovalOutcome::Unconfirmed),
            Err(mpsc::TryRecvError::Empty) => return,
        };
    }

    pub(super) fn frame(&self, cols: u16, rows: u16) -> String {
        let header = format!(
            "Remove participant · {}",
            source_label(self.thread.source.destination())
        );
        let (notice, keys) = match self.state {
            State::Review => (
                "Remove this exact participant from the group?",
                "Enter remove · Esc cancel",
            ),
            State::Working(_) => ("Checking removal…", "Esc hide"),
            State::Outcome(RemovalOutcome::Committed { .. }) => {
                ("Removal committed", "Esc participants")
            }
            State::Outcome(RemovalOutcome::Stale) => (
                "Participant changed. Review the current roster.",
                "Esc refresh",
            ),
            State::Outcome(RemovalOutcome::ReadOnly) => {
                ("Removal is unavailable for this Inbox.", "Esc participants")
            }
            State::Outcome(RemovalOutcome::Unconfirmed) => (
                "Removal unconfirmed",
                "c check the same request · Esc hide · x close",
            ),
        };
        [header.as_str(), &self.member, notice, keys]
            .into_iter()
            .take(usize::from(rows))
            .map(|line| plain_row(line, usize::from(cols)))
            .collect::<Vec<_>>()
            .join("\r\n")
    }
}
