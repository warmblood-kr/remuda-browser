//! Inline addressing for replies in a scoped conversation.

use super::{theme, InboxSource, LocalGui, Message, ReplyTo, Request, Selection};
use crate::workspace::node_operations::NodeTarget;
use gpui::{
    div, prelude::*, px, rgb, App, Context, Entity, EntityInputHandler, Focusable, KeyDownEvent,
    ScrollHandle, Window,
};
use gpui_kit::base::input::{InlineToken, InputContent, TextareaState};
use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
};

#[derive(PartialEq, Eq)]
struct Query {
    range: Range<usize>,
    needle: String,
}

fn fragment_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':')
}

fn query(text: &str, caret: usize) -> Option<Query> {
    let before = text.get(..caret)?;
    let at = before.rfind('@')?;
    if before[..at]
        .chars()
        .next_back()
        .is_some_and(|ch| !ch.is_whitespace() && !matches!(ch, '(' | '[' | '{'))
        || !before[at + 1..].chars().all(fragment_char)
    {
        return None;
    }
    Some(Query {
        range: at..caret,
        needle: before[at + 1..].to_lowercase(),
    })
}

#[derive(Default)]
pub(super) struct Draft {
    targets: HashMap<String, ReplyTo>,
    admissions: HashSet<String>,
    dismissed: RefCell<Option<Query>>,
    active: usize,
    scroll: ScrollHandle,
}

impl Draft {
    pub(super) fn replies<'a, 'editor>(
        &'a self,
        editor: &'editor TextareaState,
    ) -> impl Iterator<Item = &'a ReplyTo> + use<'a, 'editor> {
        editor
            .tokens()
            .iter()
            .filter_map(move |span| self.targets.get(span.token().id().as_ref()))
    }

    pub(super) fn adding_participants(&self, editor: &TextareaState) -> bool {
        editor
            .tokens()
            .iter()
            .any(|span| self.admissions.contains(span.token().id().as_ref()))
    }

    pub(super) fn routed_reply(
        &self,
        editor: &TextareaState,
        text: &str,
    ) -> Result<Option<(Request, InboxSource)>, &'static str> {
        let admitting = self.adding_participants(editor);
        let mut replies = self.replies(editor).peekable();
        let Some(first) = replies.peek().copied() else {
            return Ok(None);
        };
        if !admitting && self.replies(editor).count() < 2 {
            return Ok(None);
        }
        const WRONG_SCOPE: &str =
            "The selected recipients no longer share this thread. Draft kept.";
        let source = first.parent.source.as_ref().ok_or(WRONG_SCOPE)?;
        let mut seen = HashSet::new();
        let mut recipients = Vec::new();
        for reply in replies {
            if reply.parent.message_id != first.parent.message_id
                || reply.parent.source.as_ref() != Some(source)
            {
                return Err(WRONG_SCOPE);
            }
            let target = reply.selected_recipient.as_ref().ok_or(WRONG_SCOPE)?;
            if seen.insert(target) {
                recipients.push(GroupRecipient {
                    session: target.name.clone(),
                    instance_id: target.instance.clone(),
                    node: target.peer.clone(),
                    role: RecipientRole::To,
                });
            }
        }
        let message_id = first.parent.message_id.clone();
        let text = text.to_owned();
        let operation = if admitting {
            InboxOp::ThreadSend {
                message_id,
                recipients,
                text,
            }
        } else if recipients.len() > 1 {
            InboxOp::ReplyMany {
                message_id,
                recipients,
                text,
            }
        } else {
            return Ok(None);
        };
        Ok(Some((Request::Group(operation), source.clone())))
    }

    pub(super) fn clear(&mut self, editor: &Entity<TextareaState>, cx: &mut App) {
        self.targets.clear();
        self.admissions.clear();
        self.dismissed.take();
        self.active = 0;
        editor.update(cx, |editor, cx| {
            if !editor.tokens().is_empty() {
                // Explicit scope changes leave the visible body available for editing.
                let _ = editor.set_tokens(InputContent::new(editor.value()), cx);
            }
        });
    }
}

struct Candidate {
    label: String,
    mention: String,
    target: Selection,
    admission: bool,
}

struct Picker<'a> {
    parent: &'a Message,
    query: Query,
    candidates: Vec<Candidate>,
    active: usize,
}

impl LocalGui {
    pub(super) fn dismiss_pasted_mention(&self, cx: &mut Context<Self>) {
        let Some(state) = self.conversation_state() else {
            return;
        };
        let editor = state.editor.read(cx);
        let selection = editor.selected_range();
        let pasted = query(editor.value().as_ref(), selection.start);
        state.mentions.dismissed.replace(pasted);
        cx.notify();
    }

    fn mention_picker(&self, cx: &App) -> Option<Picker<'_>> {
        let state = self.conversation_state()?;
        let editor = state.editor.read(cx);
        let selection = editor.selected_range();
        if editor.is_composing()
            || state.group.is_some()
            || state.unconfirmed
            || self.conversation.mail_pending
            || !selection.is_empty()
        {
            return None;
        }
        let parent = state
            .mentions
            .replies(editor)
            .next()
            .map(|reply| &reply.parent)
            .or(state.timeline.group_reply_parent.as_ref())
            .or_else(|| {
                self.addressed_thread_reply(state, cx)
                    .map(|(message, _)| message)
            })
            .or_else(|| {
                let thread = state.timeline.thread_id.as_deref()?;
                state
                    .timeline
                    .page
                    .as_ref()?
                    .messages
                    .iter()
                    .rev()
                    .find(|message| {
                        message.thread_id == thread
                            && message.receipt_of.is_none()
                            && message.source.is_some()
                    })
            })?;
        let query = query(editor.value().as_ref(), selection.start);
        if query.is_some() && *state.mentions.dismissed.borrow() == query {
            return None;
        }
        state.mentions.dismissed.take();
        let query = query?;
        let selected: HashSet<_> = state
            .mentions
            .replies(editor)
            .filter_map(|reply| reply.selected_recipient.as_ref())
            .collect();
        let source = parent.source.as_ref().or(state.timeline.source.as_ref());
        let mut participants = self.group_reply_targets(state, parent);
        if let Some(source) = source {
            if let Some(roster) = state.roster.current_recipients(source) {
                participants = roster
                    .into_iter()
                    .map(|recipient| {
                        let target = self.mention_selection(recipient);
                        (self.mention_label(&target), target)
                    })
                    .collect();
            }
        }
        let current: HashSet<_> = participants
            .iter()
            .map(|(_, target)| target.clone())
            .collect();
        let mailbox = source.map(InboxSource::destination);
        let mut others = if source.is_some() && !self.view_preferences.participants_only {
            self.group_candidates()
                .into_iter()
                .map(|(label, recipient)| (label, self.mention_selection(recipient)))
                .filter(|(_, target)| !current.contains(target))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        others.sort_by_key(|(_, target)| self.mention_node(target) != mailbox);
        let candidates: Vec<_> = participants
            .into_iter()
            .map(|(label, target)| (label, target, false))
            .chain(
                others
                    .into_iter()
                    .map(|(label, target)| (label, target, true)),
            )
            .filter(|(_, target, _)| !selected.contains(target))
            .filter_map(|(label, target, admission)| {
                let mention = match self
                    .mention_node(&target)
                    .filter(|node| Some(*node) != mailbox)
                {
                    Some(node) => {
                        format!("@{}:{}", target.name, self.conversation_node_label(node))
                    }
                    None => format!("@{}", target.name),
                };
                (mention.to_lowercase().contains(&query.needle)
                    || label.to_lowercase().contains(&query.needle))
                .then(|| Candidate {
                    label: if admission {
                        format!("Add {label}")
                    } else {
                        label
                    },
                    mention,
                    target,
                    admission,
                })
            })
            .collect();
        let active = state
            .mentions
            .active
            .min(candidates.len().saturating_sub(1));
        Some(Picker {
            parent,
            query,
            candidates,
            active,
        })
    }

    fn mention_selection(&self, recipient: GroupRecipient) -> Selection {
        Selection {
            peer: recipient.node.filter(|node| {
                !matches!(
                    self.catalog_state.bind_node(None),
                    Some(NodeTarget::Primary)
                ) || Some(node) != self.catalog_state.primary_fingerprint.as_ref()
            }),
            name: recipient.session,
            instance: recipient.instance_id,
        }
    }

    fn mention_node<'a>(&'a self, target: &'a Selection) -> Option<&'a str> {
        target
            .peer
            .as_deref()
            .or(self.catalog_state.primary_fingerprint.as_deref())
    }

    fn mention_label(&self, target: &Selection) -> String {
        target.peer.as_deref().map_or_else(
            || target.name.clone(),
            |node| format!("{} / {}", self.conversation_node_label(node), target.name),
        )
    }

    pub(super) fn mention_menu(
        &self,
        disabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let state = self.conversation_state()?;
        if disabled || !state.editor.read(cx).focus_handle(cx).is_focused(window) {
            return None;
        }
        let picker = self.mention_picker(cx)?;
        let active = picker.active;
        let empty = picker.candidates.is_empty();
        Some(
            div()
                .id("mention-menu")
                .debug_selector(|| "mention-menu".into())
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(150.))
                .overflow_y_scroll()
                .track_scroll(&state.mentions.scroll)
                .rounded_md()
                .border_1()
                .border_color(rgb(theme().border))
                .bg(rgb(theme().panel))
                .p_1()
                .when(empty, |menu| menu.child("No matching participants"))
                .children(
                    picker
                        .candidates
                        .into_iter()
                        .enumerate()
                        .map(|(index, candidate)| {
                            super::group::recipient_button(
                                format!("mention-recipient-{index}"),
                                candidate.label,
                                index == active,
                            )
                            .focusable(false)
                            .on_click(cx.listener(
                                move |gui, _, window, cx| {
                                    gui.accept_mention(Some(&candidate.target), window, cx);
                                },
                            ))
                        }),
                ),
        )
    }

    pub(super) fn mention_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified() || !matches!(key, "up" | "down" | "escape") {
            return;
        }
        let Some(picker) = self.mention_picker(cx) else {
            return;
        };
        let Picker {
            query,
            active,
            candidates,
            ..
        } = picker;
        let state = self
            .conversation_state_mut()
            .expect("a mention picker has a draft");
        let last = candidates.len().saturating_sub(1);
        match key {
            "escape" => {
                state.mentions.dismissed.replace(Some(query));
            }
            "up" => state.mentions.active = active.saturating_sub(1),
            "down" => state.mentions.active = (active + 1).min(last),
            _ => unreachable!(),
        }
        if key != "escape" {
            state.mentions.scroll.scroll_to_item(state.mentions.active);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// True when a visible query handled Enter, including a query with no match.
    pub(super) fn accept_mention(
        &mut self,
        clicked: Option<&Selection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(picker) = self.mention_picker(cx) else {
            return false;
        };
        let Picker {
            parent,
            query,
            active,
            candidates,
        } = picker;
        let candidate = match clicked {
            Some(target) => candidates
                .into_iter()
                .find(|candidate| &candidate.target == target),
            None => candidates.into_iter().nth(active),
        };
        let mut parent = parent.clone();
        if parent.source.is_none() {
            parent.source = self
                .conversation_state()
                .and_then(|state| state.timeline.source.clone());
        }
        let state = self
            .conversation_state_mut()
            .expect("a mention picker has a draft");
        let Some(candidate) = candidate else {
            state.mentions.dismissed.replace(Some(query));
            cx.notify();
            return true;
        };
        let target = candidate.target;
        let id = format!("remuda-mention:{target:?}");
        let token = InlineToken::new(id.clone(), candidate.mention);
        let inserted = state.editor.update(cx, |editor, cx| {
            let next = editor.value()[query.range.end..].chars().next();
            let append_space = next.is_none_or(char::is_alphanumeric);
            if editor
                .replace_range_with_token(query.range, token, window, cx)
                .is_err()
            {
                return false;
            }
            if append_space {
                editor.replace_text_in_range(None, " ", window, cx);
            }
            editor.focus(window, cx);
            true
        });
        if inserted {
            if candidate.admission {
                state.mentions.admissions.insert(id.clone());
            } else {
                state.mentions.admissions.remove(&id);
            }
            state.mentions.targets.insert(
                id,
                ReplyTo {
                    parent,
                    selected_recipient: Some(target),
                },
            );
            state.mentions.dismissed.take();
            state.mentions.active = 0;
            state.reply_to = None;
            state.notice = None;
            self.platform.request_keyboard(window);
            cx.notify();
        }
        true
    }
}
