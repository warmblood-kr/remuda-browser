//! Current thread participants, observed from the authenticated inbox.

use super::{
    action_button, group, inbox, theme, Conversation, ConversationRequest, InboxOp, LocalGui,
    Notice, Request,
};
use gpui::{div, prelude::*, px, rgb, Context, Window};
use inbox::{GroupRecipient, InboxSource, RecipientRole, ThreadMember, ThreadRoster};

#[derive(Default)]
pub(super) struct Participants {
    pub(super) visible: bool,
    pub(super) refresh: bool,
    roster: Option<ThreadRoster>,
    problem: Option<String>,
    confirming: Option<(ThreadMember, u64)>,
}

impl Participants {
    pub(super) fn accept(&mut self, roster: ThreadRoster) {
        if self
            .roster
            .as_ref()
            .is_none_or(|seen| roster.revision >= seen.revision)
        {
            self.roster = Some(roster);
            self.confirming = None;
            self.problem = None;
        }
    }

    pub(super) fn fail(&mut self, error: inbox::Failure) {
        let reason = error.message.lines().next().unwrap_or_default();
        let unsupported = reason == "runtime error: Butler managed threads are unavailable"
            || reason == "Butler managed threads are unavailable"
            || reason.contains("unknown variant `thread_roster`");
        self.problem = Some(if unsupported {
            "Update Remuda and Butler to manage participants.".to_owned()
        } else {
            reason.to_owned()
        });
    }

    pub(super) fn contains(&self, recipient: &GroupRecipient, source: &InboxSource) -> bool {
        self.roster.as_ref().is_some_and(|roster| {
            roster.members.iter().any(|member| {
                member.session == recipient.session
                    && member.instance_id.as_deref() == Some(recipient.instance_id.as_str())
                    && member.node.as_deref().unwrap_or(source.destination())
                        == recipient
                            .node
                            .as_deref()
                            .or(source.default_mailbox())
                            .unwrap_or(source.destination())
            })
        })
    }

    pub(super) fn current_recipients(&self, source: &InboxSource) -> Option<Vec<GroupRecipient>> {
        if self.refresh || self.problem.is_some() {
            return None;
        }
        let recipients = self
            .roster
            .as_ref()?
            .active_group_recipients(source.destination());
        (!recipients.is_empty()).then_some(recipients)
    }

    pub(super) fn removal_saved(&mut self) {
        self.confirming = None;
        self.refresh = true;
    }

    fn can_manage(&self) -> bool {
        self.problem.is_none() && self.roster.as_ref().is_some_and(|roster| roster.can_manage)
    }
}

pub(super) fn anchor(state: &Conversation) -> Option<(&str, &InboxSource)> {
    state.timeline.thread_id.as_ref()?;
    let parent = state.timeline.group_reply_parent.as_ref()?;
    let source = parent.source.as_ref().or(state.timeline.source.as_ref())?;
    Some((&parent.message_id, source))
}

pub(super) fn refresh_request(state: &mut Conversation) -> Option<inbox::ScopedRequest> {
    if !state.roster.visible || !state.roster.refresh || state.unconfirmed {
        return None;
    }
    let (message_id, source) = anchor(state)?;
    let request = Request::Group(InboxOp::ThreadRoster {
        message_id: message_id.to_owned(),
    })
    .scoped(source.clone(), None)
    .ok()?;
    state.roster.refresh = false;
    Some(request)
}

impl LocalGui {
    pub(super) fn open_participants(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self
            .conversation_state_mut()
            .filter(|state| anchor(state).is_some())
        {
            state.roster.visible = true;
            state.roster.refresh = true;
            state.roster.confirming = None;
            cx.notify();
        }
    }

    fn compose_for_participants(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((message_id, source)) = self
            .conversation_state()
            .filter(|state| state.roster.can_manage())
            .and_then(anchor)
        else {
            return;
        };
        self.start_group(
            group::Kind::ThreadRecipients(message_id.to_owned(), source.clone()),
            window,
            cx,
        );
    }

    fn remove_thread_participant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self
            .conversation_state()
            .filter(|state| state.roster.can_manage())
        else {
            return;
        };
        let Some((message_id, source)) = anchor(state) else {
            return;
        };
        let Some((member, revision)) = &state.roster.confirming else {
            return;
        };
        let Some(instance_id) = member.instance_id.clone() else {
            return;
        };
        let recipient = GroupRecipient {
            session: member.session.clone(),
            instance_id,
            node: Some(
                member
                    .node
                    .as_deref()
                    .unwrap_or(source.destination())
                    .to_owned(),
            ),
            role: RecipientRole::To,
        };
        let request = Request::Group(InboxOp::ThreadRemove {
            message_id: message_id.to_owned(),
            recipient,
            revision: *revision,
        });
        let guarded = state
            .roster
            .roster
            .as_ref()
            .is_some_and(|roster| roster.guarded_membership)
            && self
                .conversation
                .inbox
                .as_ref()
                .is_some_and(|inbox| inbox.supports_direct_reply());
        if !guarded {
            self.conversation_action_at(request, Some(source.clone()), window, cx);
            return;
        }
        let target = state
            .timeline
            .group_reply_parent
            .as_ref()
            .zip(state.timeline.thread_id.as_deref())
            .and_then(|(parent, thread_id)| parent.group_target_at(source, thread_id));
        let result = match target {
            Some(target) => request
                .scoped(source.clone(), None)
                .and_then(|request| request.guard_removal(target, member.pending)),
            None => Err(inbox::Failure {
                message: "Could not verify the current Inbox for removal.".into(),
                uncertain: false,
            }),
        };
        match result {
            Ok(request) => {
                self.dispatch_conversation(ConversationRequest::ScopedMail(request), window, cx)
            }
            Err(error) => {
                if let Some(state) = self.conversation_state_mut() {
                    state.notice = Some(Notice::Status(error.message));
                    cx.notify();
                }
            }
        }
    }
}

pub(super) fn panel(
    state: &Conversation,
    disabled: bool,
    node_label: impl Fn(&str) -> String,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let participants = &state.roster;
    let can_manage = participants.can_manage() && !disabled;
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .p_2()
        .bg(rgb(theme().panel))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().text_sm().child("Participants"))
                .child(
                    action_button("thread-participants-refresh", "Refresh", false)
                        .disabled(disabled)
                        .on_click(cx.listener(|gui, _, _, cx| gui.open_participants(cx))),
                )
                .child(
                    action_button("thread-participants-close", "Close", false).on_click(
                        cx.listener(|gui, _, _, cx| {
                            if let Some(state) = gui.conversation_state_mut() {
                                state.roster.visible = false;
                                state.roster.confirming = None;
                                cx.notify();
                            }
                        }),
                    ),
                ),
        )
        .when_some(participants.problem.as_ref(), |panel, problem| {
            panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme().muted))
                    .child(problem.clone()),
            )
        })
        .when(
            participants.roster.is_none() && participants.problem.is_none(),
            |panel| panel.child(div().text_xs().child("Loading participants…")),
        )
        .when_some(participants.roster.as_ref(), |panel, roster| {
            panel.child(
                div()
                    .id("thread-participant-list")
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .children(roster.members.iter().enumerate().map(|(index, member)| {
                        let member = member.clone();
                        let revision = roster.revision;
                        let mut label = member.node.as_ref().map_or_else(
                            || member.session.clone(),
                            |node| format!("{} · {}", member.session, node_label(node)),
                        );
                        if member.pending {
                            label.push_str(" · Joining…");
                        }
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().truncate().text_sm().child(label))
                            .when(can_manage && member.instance_id.is_some(), |row| {
                                row.child(
                                    action_button(
                                        format!("thread-remove-participant-{index}"),
                                        "Remove…",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |gui, _, _, cx| {
                                            if let Some(state) = gui.conversation_state_mut() {
                                                state.roster.confirming =
                                                    Some((member.clone(), revision));
                                                cx.notify();
                                            }
                                        },
                                    )),
                                )
                            })
                    })),
            )
        })
        .when_some(participants.confirming.as_ref(), |panel, (member, _)| {
            panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(format!("Remove {} from future replies?", member.session))
                    .child(
                        action_button("thread-remove-cancel", "Cancel", false).on_click(
                            cx.listener(|gui, _, _, cx| {
                                if let Some(state) = gui.conversation_state_mut() {
                                    state.roster.confirming = None;
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                    .child(
                        action_button("thread-remove-confirm", "Remove", false)
                            .disabled(!can_manage)
                            .on_click(cx.listener(|gui, _, window, cx| {
                                gui.remove_thread_participant(window, cx)
                            })),
                    ),
            )
        })
        .when(
            anchor(state)
                .is_some_and(|(_, source)| participants.current_recipients(source).is_some()),
            |panel| {
                panel.child(
                    action_button(
                        "conversation-new-topic",
                        "New chat with participants…",
                        false,
                    )
                    .disabled(disabled)
                    .on_click(cx.listener(|gui, _, window, cx| gui.start_new_topic(window, cx))),
                )
            },
        )
        .when(
            participants
                .roster
                .as_ref()
                .is_some_and(|roster| roster.can_manage),
            |panel| {
                panel.child(
                    action_button(
                        "thread-choose-recipients",
                        "Choose reply recipients…",
                        false,
                    )
                    .disabled(!can_manage)
                    .on_click(
                        cx.listener(|gui, _, window, cx| gui.compose_for_participants(window, cx)),
                    ),
                )
            },
        )
}
