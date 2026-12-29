//! Select a current catalog instance before reviewing the authority's audience.

use super::{plain_row, source_label, Selection};
use remuda_core::workspace::inbox::{GroupRecipient, RecipientRole};

pub(super) struct Invite {
    candidates: Vec<Selection>,
    selected: usize,
    stale: bool,
}

impl Invite {
    pub(super) fn new(candidates: Vec<Selection>) -> Self {
        Self {
            candidates,
            selected: 0,
            stale: false,
        }
    }

    pub(super) fn move_selection(&mut self, down: bool) {
        self.selected = if down {
            (self.selected + 1).min(self.candidates.len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
        self.stale = false;
    }

    pub(super) fn recipient(&mut self, current: Vec<Selection>) -> Option<GroupRecipient> {
        let candidate = self.candidates.get(self.selected)?;
        self.stale = !current.contains(candidate);
        (!self.stale).then(|| GroupRecipient {
            node: candidate.peer.clone(),
            session: candidate.name.clone(),
            instance_id: candidate.instance.clone(),
            role: RecipientRole::To,
        })
    }

    pub(super) fn frame(&self, origin: &str, width: usize, height: usize) -> String {
        let title = format!("Invite participant · {}", source_label(origin));
        let available = if self.candidates.is_empty() {
            "No other current sessions · Esc participants"
        } else if self.stale {
            "Session changed · choose another or reopen"
        } else {
            "↑↓ select · Enter review audience · Esc participants"
        };
        let room = height.saturating_sub(2);
        let candidates = self
            .candidates
            .iter()
            .enumerate()
            .skip(self.selected.saturating_sub(room.saturating_sub(1)))
            .take(room)
            .map(|(index, candidate)| {
                let pointer = if index == self.selected { '›' } else { ' ' };
                let node = candidate
                    .peer
                    .as_deref()
                    .map_or_else(String::new, source_label);
                format!("{pointer} {} · {node}", candidate.name)
            });
        std::iter::once(title)
            .chain(candidates)
            .chain([available.to_owned()])
            .take(height)
            .map(|line| plain_row(&line, width))
            .collect::<Vec<_>>()
            .join("\r\n")
    }
}
