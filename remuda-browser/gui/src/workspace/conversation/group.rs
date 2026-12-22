//! Addressing and actions for composed group mail in the workspace.

use super::{
    action_button, action_control, inbox, theme, Conversation, ConversationOwner, LocalGui,
    Message, Request, Selection,
};
use gpui::{div, prelude::*, px, rgb, App, Context, Entity, SharedString, Window};
use gpui_kit::{
    assets::IconName,
    base::{input::InputState, Button, Popover},
};
use remuda_core::workspace::inbox::InboxOp;

use inbox::{GroupRecipient, RecipientRole};

pub(super) fn recipient_button(
    id: impl Into<SharedString>,
    label: String,
    selected: bool,
) -> Button {
    action_control(id, selected)
        .min_w_0()
        .max_w_full()
        .accessibility_label(label.clone())
        .tooltip({
            let label = label.clone();
            move |_, cx| cx.new(|_| crate::widgets::FullName(label.clone())).into()
        })
        .child(div().min_w_0().truncate().child(label))
}

pub(super) enum Kind {
    New(Option<inbox::InboxSource>),
    ReplyAll(String, Option<inbox::InboxSource>),
    ThreadRecipients(String, inbox::InboxSource),
    Forward(String, Option<inbox::InboxSource>),
}

pub(super) struct Composition {
    kind: Kind,
    subject: Option<Entity<InputState>>,
    recipients: Vec<GroupRecipient>,
    filter: Option<Entity<InputState>>,
}

impl Composition {
    pub(super) fn is_new_topic(&self) -> bool {
        matches!(self.kind, Kind::New(Some(_)))
    }

    pub(super) fn allows_empty_body(&self) -> bool {
        matches!(self.kind, Kind::Forward(..))
    }

    pub(super) fn manages_recipients(&self) -> bool {
        matches!(self.kind, Kind::ThreadRecipients(..))
    }

    pub(super) fn ready(&self, cx: &App) -> bool {
        match self.kind {
            Kind::ReplyAll(..) => true,
            Kind::ThreadRecipients(..) => !self.recipients.is_empty(),
            _ => {
                self.recipients
                    .iter()
                    .any(|entry| entry.role == RecipientRole::To)
                    && (!self.is_new_topic() || self.subject(cx).is_some())
            }
        }
    }

    fn subject(&self, cx: &App) -> Option<String> {
        let value = self.subject.as_ref()?.read(cx).value();
        (!value.trim().is_empty()).then(|| value.trim().to_owned())
    }

    pub(super) fn button_label(&self) -> &'static str {
        match self.kind {
            Kind::New(Some(_)) => "Send topic",
            Kind::New(None) => "Send group",
            Kind::ReplyAll(..) => "Reply all",
            Kind::ThreadRecipients(..) => "Send reply",
            Kind::Forward(..) => "Forward",
        }
    }

    pub(super) fn source(&self) -> Option<&inbox::InboxSource> {
        match &self.kind {
            Kind::New(source) | Kind::ReplyAll(_, source) | Kind::Forward(_, source) => {
                source.as_ref()
            }
            Kind::ThreadRecipients(_, source) => Some(source),
        }
    }

    pub(super) fn request(&self, text: &str, cx: &App) -> Option<Request> {
        if !self.ready(cx) {
            return None;
        }
        let body = (!text.trim().is_empty()).then(|| text.to_owned());
        Some(Request::Group(match &self.kind {
            Kind::New(_) => InboxOp::SendMany {
                recipients: self.recipients.clone(),
                subject: self.subject(cx),
                text: body?,
            },
            Kind::ReplyAll(message_id, _) => InboxOp::ReplyAll {
                message_id: message_id.clone(),
                text: body?,
            },
            Kind::ThreadRecipients(message_id, _) => InboxOp::ThreadSend {
                message_id: message_id.clone(),
                text: body?,
                recipients: self.recipients.clone(),
            },
            Kind::Forward(message_id, _) => InboxOp::Forward {
                message_id: message_id.clone(),
                recipients: self.recipients.clone(),
                text: body,
            },
        }))
    }

    fn role(&self, recipient: &GroupRecipient) -> Option<RecipientRole> {
        self.recipients
            .iter()
            .find(|entry| same_address(entry, recipient))
            .map(|entry| entry.role)
    }

    fn toggle(&mut self, recipient: GroupRecipient) {
        let existing = self
            .recipients
            .iter()
            .position(|entry| same_address(entry, &recipient));
        match existing {
            Some(at) if self.recipients[at].role == recipient.role => {
                self.recipients.remove(at);
            }
            Some(at) => self.recipients[at].role = recipient.role,
            None if self.recipients.len() < 64 => self.recipients.push(recipient),
            None => {}
        }
    }
}

fn same_address(left: &GroupRecipient, right: &GroupRecipient) -> bool {
    left.node == right.node
        && left.session == right.session
        && left.instance_id == right.instance_id
}

impl LocalGui {
    pub(super) fn new_topic_seed(&self) -> Option<(inbox::InboxSource, Vec<GroupRecipient>)> {
        let state = self.conversation_state()?;
        let (_, source) = super::roster::anchor(state)?;
        Some((source.clone(), state.roster.current_recipients(source)?))
    }

    pub(super) fn start_new_topic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ConversationOwner::Thread(key)) = self.conversation_owner() else {
            return;
        };
        let Some((source, recipients)) = self.new_topic_seed() else {
            return;
        };
        let owner = ConversationOwner::NewTopic(key.clone());
        self.open_composer(owner, Kind::New(Some(source)), recipients, window, cx);
        self.conversation.new_topic = Some(key);
        cx.notify();
    }

    pub(super) fn start_new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_composer(
            ConversationOwner::NewChat,
            Kind::New(None),
            Vec::new(),
            window,
            cx,
        );
        self.conversation.composing_chat = true;
        cx.notify();
    }

    fn open_composer(
        &mut self,
        owner: ConversationOwner,
        kind: Kind,
        recipients: Vec<GroupRecipient>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.conversation.states.contains_key(&owner) {
            let mut state = Conversation::new(window, cx);
            let placeholder = if matches!(kind, Kind::New(Some(_))) {
                "Topic subject (required)"
            } else {
                "Subject (optional)"
            };
            let filter =
                cx.new(|cx| InputState::new(window, cx).placeholder("Find a session or node…"));
            cx.observe(&filter, |_, _, cx| cx.notify()).detach();
            state.group = Some(Composition {
                kind,
                subject: Some(cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))),
                recipients,
                filter: Some(filter),
            });
            self.conversation.states.insert(owner.clone(), state);
        }
        if let Some(state) = self.conversation.states.get_mut(&owner) {
            state.return_focus = window.focused(cx);
        }
    }

    pub(super) fn close_new_topic(
        &mut self,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(owner) = self
            .conversation_owner()
            .filter(ConversationOwner::is_new_conversation)
        else {
            return false;
        };
        let focus = if let Some(state) = self.conversation.states.get_mut(&owner) {
            if discard
                && (state.unconfirmed || state.attachment_pending || self.conversation.mail_pending)
            {
                return true;
            }
            let focus = state.return_focus.take();
            if discard || state.group.is_none() {
                self.conversation.states.remove(&owner);
            }
            focus
        } else {
            None
        };
        match owner {
            ConversationOwner::NewChat => self.conversation.composing_chat = false,
            _ => self.conversation.new_topic = None,
        }
        window.dismiss_virtual_keyboard();
        if let Some(focus) = focus {
            window.on_next_frame(move |window, cx| focus.focus(window, cx));
        }
        cx.notify();
        true
    }

    pub(super) fn start_group(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self
            .conversation_state_mut()
            .filter(|state| !state.unconfirmed)
        else {
            return;
        };
        let subject = matches!(kind, Kind::New(_))
            .then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Subject")));
        state.clear_reply(cx);
        state.notice = None;
        state.group = Some(Composition {
            kind,
            subject,
            recipients: Vec::new(),
            filter: None,
        });
        cx.notify();
    }

    pub(super) fn choose_reply_all(
        &mut self,
        message_id: String,
        source: Option<inbox::InboxSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self
            .conversation_state_mut()
            .filter(|state| !state.unconfirmed)
        else {
            return;
        };
        let source = source.or_else(|| state.timeline.source.clone());
        let editor = state.editor.clone();
        if state.timeline.group_reply_parent.is_some() {
            state.clear_reply(cx);
            state.group = None;
            state.notice = None;
        } else {
            self.start_group(Kind::ReplyAll(message_id, source), window, cx);
        }
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        self.platform.request_keyboard(window);
        cx.notify();
    }

    pub(super) fn group_reply_targets(
        &self,
        state: &Conversation,
        parent: &Message,
    ) -> Vec<(String, Selection)> {
        let mut targets = Vec::new();
        for sender in std::iter::once(&parent.from)
            .chain(parent.to.iter().filter(|_| parent.recipients.is_empty()))
            .chain(parent.recipients.iter().map(|recipient| &recipient.address))
        {
            let Some(target) = self.message_recipient(state, parent, sender) else {
                continue;
            };
            if targets.iter().any(|(_, previous)| previous == &target) {
                continue;
            }
            let name = match target.peer.as_deref() {
                Some(peer) => format!("{} · {}", sender.alias, self.conversation_node_label(peer)),
                None => sender.alias.clone(),
            };
            targets.push((name, target));
        }
        targets
    }

    pub(super) fn group_reply_controls(
        &self,
        state: &Conversation,
        parent: &Message,
        disabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let viewport = self.platform.viewport(window);
        let picker_width = (viewport.size.width - px(24.)).min(px(360.)).max(px(0.));
        let disabled = disabled || state.unconfirmed;
        let addressed = state.reply_context(cx);
        let selected = addressed.and_then(|(_, recipient)| recipient).cloned();
        let mention_count = state.mentions.replies(state.editor.read(cx)).count();
        let targets = self.group_reply_targets(state, parent);
        let parent = parent.clone();
        let view = cx.weak_entity();
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                action_button("group-reply-all", "Reply all", addressed.is_none())
                    .disabled(disabled)
                    .on_click(cx.listener(|gui, _, _, cx| {
                        if let Some(state) = gui.conversation_state_mut() {
                            state.clear_reply(cx);
                            state.notice = None;
                            cx.notify();
                        }
                    })),
            )
            .when(!targets.is_empty(), |row| {
                let label = if mention_count > 1 {
                    format!("Reply to {mention_count} participants")
                } else {
                    selected.as_ref().map_or_else(
                        || "Reply to…".to_owned(),
                        |target| format!("Reply to {}", target.name),
                    )
                };
                row.child(
                    Popover::new("group-reply-recipient-picker")
                        .min_w_0()
                        .max_w_full()
                        .anchor(gpui::Anchor::BottomLeft)
                        .boundary(viewport)
                        .trigger(
                            recipient_button("group-reply-to", label, addressed.is_some())
                                .disabled(disabled),
                        )
                        .content(move |_, _, popover_cx| {
                            div()
                                .id("group-reply-recipient-list")
                                .debug_selector(|| "group-reply-recipient-list".into())
                                .w(picker_width)
                                .flex()
                                .flex_col()
                                .gap_1()
                                .max_h(px(200.))
                                .overflow_y_scroll()
                                .p_1()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(theme().border))
                                .bg(rgb(theme().panel))
                                .children(targets.iter().enumerate().map(
                                    |(index, (name, target))| {
                                        let button = recipient_button(
                                            format!("group-reply-recipient-{index}"),
                                            name.clone(),
                                            selected.as_ref() == Some(target),
                                        );
                                        let view = view.clone();
                                        let parent = parent.clone();
                                        let target = target.clone();
                                        button.on_click(popover_cx.listener(
                                            move |popover, _, window, cx| {
                                                popover.dismiss(window, cx);
                                                let _ = view.update(cx, |gui, cx| {
                                                    gui.choose_reply_recipient(
                                                        &parent,
                                                        Some(target.clone()),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ))
                                    },
                                ))
                        }),
                )
            })
    }

    pub(super) fn group_candidates(&self) -> Vec<(String, GroupRecipient)> {
        let Some(inbox) = self.conversation.inbox.as_ref() else {
            return Vec::new();
        };
        let local = self
            .catalog_state
            .sessions
            .rows()
            .iter()
            .map(|row| (None, row));
        let peers = self
            .catalog_state
            .remote_sessions
            .iter()
            .flat_map(|(node, snapshot)| {
                snapshot
                    .rows
                    .rows()
                    .iter()
                    .map(move |row| (Some(node), row))
            });
        let mut candidates = local
            .chain(peers)
            .filter_map(|(tree_peer, row)| {
                let selection: Selection = self.catalog_state.bind_selection(
                    tree_peer.cloned(),
                    row.name.clone(),
                    row.instance_id.clone()?,
                )?;
                if !self.selection_current(&selection) || !inbox.supports(&selection) {
                    return None;
                }
                let node = inbox.remote_node(&selection).map(str::to_owned);
                let label = tree_peer.map_or_else(
                    || row.name.clone(),
                    |peer| format!("{} / {}", self.conversation_node_label(peer), row.name),
                );
                Some((
                    label,
                    GroupRecipient {
                        session: selection.name,
                        instance_id: selection.instance,
                        node,
                        role: RecipientRole::To,
                    },
                ))
            })
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| left.0.cmp(&right.0));
        candidates
    }

    fn group_fields_candidates(&self, composition: &Composition) -> Vec<(String, GroupRecipient)> {
        let mut candidates = self.group_candidates();
        let source = match &composition.kind {
            Kind::New(Some(source)) | Kind::ThreadRecipients(_, source) => Some(source),
            Kind::New(None) => None,
            _ => return candidates,
        };
        if let Some(source) = source {
            candidates.retain_mut(|(_, recipient)| {
                if recipient.node.is_none() {
                    recipient.node = source.default_mailbox().map(str::to_owned);
                }
                recipient.node.is_some()
            });
        }
        for recipient in &composition.recipients {
            if candidates
                .iter()
                .any(|(_, target)| same_address(target, recipient))
            {
                continue;
            }
            let node = recipient
                .node
                .as_deref()
                .or_else(|| source.map(inbox::InboxSource::destination));
            let label = node.map_or_else(
                || recipient.session.clone(),
                |node| {
                    let name = self.conversation_node_label(node);
                    format!("{name} / {}", recipient.session)
                },
            );
            candidates.push((format!("{label} (unavailable)"), recipient.clone()));
        }
        candidates.sort_by(|left, right| left.0.cmp(&right.0));
        candidates
    }

    pub(super) fn group_fields(
        &self,
        composition: &Composition,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .when(
                        !matches!(self.conversation_owner(), Some(ConversationOwner::NewChat)),
                        |row| {
                            row.child(if composition.is_new_topic() {
                                "New topic"
                            } else if composition.manages_recipients() {
                                "Reply recipients"
                            } else {
                                composition.button_label()
                            })
                        },
                    )
                    .child(
                        action_button("conversation-cancel-group", "Cancel", false)
                            .disabled(disabled)
                            .on_click(cx.listener(|gui, _, window, cx| {
                                if gui.close_new_topic(true, window, cx) {
                                    return;
                                }
                                if let Some(state) = gui.conversation_state_mut() {
                                    state.group = None;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when_some(composition.subject.as_ref(), |pane, subject| {
                pane.child(
                    div()
                        .id("conversation-subject")
                        .debug_selector(|| "conversation-subject".into())
                        .on_click(cx.listener(|gui, _, window, _| {
                            gui.platform.request_keyboard(window);
                        }))
                        .child(crate::widgets::editing::text_field(
                            subject,
                            self.platform.mobile,
                        )),
                )
            })
            .when(composition.manages_recipients(), |pane| {
                pane.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme().muted))
                        .child("To adds new participants when sent. CC shares this message only."),
                )
            })
            .when(composition.filter.is_some(), |pane| {
                let count = composition
                    .recipients
                    .iter()
                    .filter(|entry| entry.role == RecipientRole::To)
                    .count();
                pane.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme().muted))
                        .child(format!(
                            "To · {count} selected   •   Cc receives this message only"
                        )),
                )
            })
            .when(!matches!(composition.kind, Kind::ReplyAll(..)), |pane| {
                let mut candidates = self.group_fields_candidates(composition);
                if let Some(filter) = &composition.filter {
                    let query = filter.read(cx).value().trim().to_lowercase();
                    candidates.retain(|(label, recipient)| {
                        composition.role(recipient).is_some()
                            || label.to_lowercase().contains(&query)
                    });
                    candidates.sort_by_key(|(_, recipient)| composition.role(recipient).is_none());
                }
                pane.when_some(composition.filter.as_ref(), |pane, filter| {
                    pane.child(
                        div()
                            .id("chat-recipient-filter")
                            .debug_selector(|| "chat-recipient-filter".into())
                            .on_click(cx.listener(|gui, _, window, _| {
                                gui.platform.request_keyboard(window)
                            }))
                            .child(crate::widgets::editing::text_field(
                                filter,
                                self.platform.mobile,
                            )),
                    )
                })
                .child(
                    div()
                        .id("conversation-recipients")
                        .max_h(px(132.))
                        .overflow_y_scroll()
                        .children(candidates.into_iter().enumerate().map(
                            |(index, (label, target))| {
                                let current = composition.role(&target);
                                let adds_member = current == Some(RecipientRole::To)
                                    && composition.manages_recipients()
                                    && !self
                                        .conversation_state()
                                        .zip(composition.source())
                                        .is_some_and(|(state, source)| {
                                            state.roster.contains(&target, source)
                                        });
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .pb_1()
                                    .child(div().flex_1().min_w_0().truncate().text_sm().child(
                                        if adds_member {
                                            format!("{label} · joins on send")
                                        } else {
                                            label
                                        },
                                    ))
                                    .children(
                                        [(RecipientRole::To, "To"), (RecipientRole::Cc, "CC")]
                                            .into_iter()
                                            .map(|(role, label)| {
                                                let recipient = GroupRecipient {
                                                    role,
                                                    ..target.clone()
                                                };
                                                action_button(
                                                    format!("group-recipient-{index}-{label}"),
                                                    label,
                                                    current == Some(role),
                                                )
                                                .disabled(disabled)
                                                .on_click(cx.listener(move |gui, _, _, cx| {
                                                    if let Some(group) = gui
                                                        .conversation_state_mut()
                                                        .and_then(|state| state.group.as_mut())
                                                    {
                                                        group.toggle(recipient.clone());
                                                        cx.notify();
                                                    }
                                                }))
                                            }),
                                    )
                            },
                        )),
                )
            })
    }
}

enum MessageAction {
    Reply,
    ReplyAll,
    Forward,
}

impl MessageAction {
    fn button(self, id: impl Into<SharedString>, touch: bool) -> Button {
        let (icon, label) = match self {
            Self::Reply => (IconName::Reply, "Reply"),
            Self::ReplyAll => (IconName::ReplyAll, "Reply all"),
            Self::Forward => (IconName::Forward, "Forward"),
        };
        super::message_action_button(id, icon, label, touch)
    }
}

pub(super) fn message_actions(
    gui: &LocalGui,
    message: &Message,
    reply_control_id: Option<SharedString>,
    disabled: bool,
    delivery_unconfirmed: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let touch = gui.platform.mobile;
    let reply = message.clone();
    let reply_all_id = message.message_id.clone();
    let reply_all_source = message.source.clone();
    let forward = message.message_id.clone();
    let forward_source = message.source.clone();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .when_some(message.forward_of.as_ref(), |actions, original| {
            actions.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme().muted))
                    .child(format!("Forwarded from {original}")),
            )
        })
        .when(!message.recipients.is_empty(), |actions| {
            actions.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(theme().muted))
                    .children(message.recipients.iter().map(|recipient| {
                        let role = match recipient.role {
                            RecipientRole::To => "To",
                            RecipientRole::Cc => "CC",
                        };
                        let read = match recipient.is_read {
                            Some(true) => " · read",
                            Some(false) => " · unread",
                            None => "",
                        };
                        let delivery = match recipient.delivery.as_deref() {
                            Some("queued") => " · queued",
                            Some("accepted") => " · delivered",
                            Some("rejected") => " · rejected",
                            _ => "",
                        };
                        let address = &recipient.address;
                        let address = address
                            .host
                            .as_deref()
                            .filter(|host| *host != "local")
                            .map_or_else(
                                || address.alias.clone(),
                                |host| {
                                    format!(
                                        "{}/{}",
                                        gui.conversation_node_label(host),
                                        address.alias
                                    )
                                },
                            );
                        div().child(format!("{role} {address}{delivery}{read}"))
                    })),
            )
        })
        .when(message.receipt_of.is_none(), |actions| {
            actions.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when_some(
                        reply_control_id.filter(|_| message.can_reply()),
                        |row, id| {
                            row.child(
                                MessageAction::Reply
                                    .button(id, touch)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |gui, _, window, cx| {
                                        gui.choose_reply(&reply, window, cx);
                                    })),
                            )
                        },
                    )
                    .child(
                        MessageAction::Forward
                            .button("conversation-forward", touch)
                            .disabled(disabled || delivery_unconfirmed)
                            .on_click(cx.listener(move |gui, _, window, cx| {
                                gui.start_group(
                                    Kind::Forward(forward.clone(), forward_source.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .when(can_reply_all(message), |row| {
                        row.child(
                            MessageAction::ReplyAll
                                .button("conversation-reply-all", touch)
                                .disabled(disabled || delivery_unconfirmed)
                                .on_click(cx.listener(move |gui, _, window, cx| {
                                    gui.choose_reply_all(
                                        reply_all_id.clone(),
                                        reply_all_source.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    }),
            )
        })
}

pub(super) fn can_reply_all(message: &Message) -> bool {
    message.receipt_of.is_none() && !message.recipients.is_empty()
}

/// Prefer the canonical group envelope. A participant's mailbox may only
/// contain replies, so use its first visible group envelope or loaded history.
pub(super) fn reply_parent<'a>(
    topics: &'a [inbox::TopicSummary],
    messages: &'a [Message],
    previous: Option<&'a Message>,
    thread: &str,
    source: Option<&inbox::InboxSource>,
) -> Option<&'a Message> {
    previous
        .into_iter()
        .chain(topics.iter().flat_map(|topic| {
            topic
                .reply_anchor
                .iter()
                .chain(&topic.root)
                .chain(&topic.first_visible)
        }))
        .chain(messages)
        .filter(|message| {
            message.thread_id == thread
                && message.storage_node() == source.map(inbox::InboxSource::destination)
                && can_reply_all(message)
        })
        // Keep the same envelope unless history provides a more complete audience.
        .min_by_key(|message| {
            (
                message.message_id != thread || message.in_reply_to_id().is_some(),
                std::cmp::Reverse(message.recipients.len()),
            )
        })
}
