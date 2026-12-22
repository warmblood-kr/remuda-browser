//! Workspace-wide thread navigation over the same mailbox history as Sessions.

use super::{presentation, timestamp::LocalTimestamp, LocalGui, ThreadKey, ThreadOrigin};
use crate::{theme::theme, widgets::FullName};
use gpui::{div, prelude::*, px, rgb, AnyElement, Context, FocusHandle, Window};
use gpui_kit::base::ScrollbarMode;
use std::{collections::HashMap, time::Instant};

#[derive(Default)]
pub(in crate::workspace) struct ThreadsView {
    pub(super) unread_only: bool,
    focus: HashMap<ThreadKey, FocusHandle>,
    opened: Option<(ThreadKey, usize)>,
    restore_focus: bool,
}

impl LocalGui {
    pub(in crate::workspace) fn restore_threads_focus(&mut self) {
        self.threads_view.restore_focus = true;
    }

    pub(in crate::workspace) fn overview_unread_badge(&self) -> Option<String> {
        let timeline = &self
            .conversation
            .origin_state(&ThreadOrigin::Overview)?
            .timeline;
        let page = timeline.page.as_ref()?;
        let unread = presentation::topics(page)
            .iter()
            .filter(|topic| topic.unread > 0)
            .count();
        let incomplete = timeline.read_failure.is_some()
            || timeline.sources.as_ref().map_or_else(
                || timeline.history.has_older(),
                super::history::Sources::has_older,
            );
        (unread > 0).then(|| {
            if incomplete {
                format!("{unread}+")
            } else {
                unread.to_string()
            }
        })
    }

    pub(in crate::workspace) fn thread_session_action(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = self.conversation_owner();
        let Some(timeline) = owner
            .as_ref()
            .and_then(|owner| self.conversation.states.get(owner))
            .map(|conversation| &conversation.timeline)
        else {
            return gpui::Empty.into_any_element();
        };
        let Some(page) = &timeline.page else {
            return gpui::Empty.into_any_element();
        };
        let mailbox = timeline
            .source
            .as_ref()
            .map(super::InboxSource::destination)
            .or(timeline.default_mailbox.as_deref());
        let mut participants = Vec::new();
        for sender in page
            .messages
            .iter()
            .filter(|message| message.receipt_of.is_none())
            .flat_map(|message| {
                std::iter::once(&message.from)
                    .chain(message.to.iter())
                    .chain(
                        message
                            .recipients
                            .iter()
                            .map(|recipient| &recipient.address),
                    )
            })
        {
            if let Some(selection) =
                self.thread_session_selection(sender, mailbox)
                    .filter(|selection| {
                        self.selection_current(selection) && !participants.contains(selection)
                    })
            {
                participants.push(selection);
            }
        }
        let participant_label = |selection: &super::Selection| {
            let node = selection.peer.as_deref().map_or_else(
                || self.primary_node_label(),
                |node| self.conversation_node_label(node),
            );
            (selection.name.clone(), node)
        };
        let labels: Vec<_> = participants.iter().map(participant_label).collect();
        let context = labels
            .iter()
            .map(|(name, node)| format!("{name} · {node}"))
            .collect::<Vec<_>>()
            .join(", ");
        let button = super::action_button("overview-view-session", "View session", false);
        let action = match participants.as_slice() {
            [] => return gpui::Empty.into_any_element(),
            [target] => {
                let target = target.clone();
                button
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_thread_in_session(target.clone(), window, cx);
                    }))
                    .into_any_element()
            }
            _ => {
                let view = cx.weak_entity();
                let choices: Vec<_> = participants.into_iter().zip(labels).collect();
                gpui_kit::base::Popover::new("overview-session-choices")
                    .anchor(gpui::Anchor::TopRight)
                    .trigger(button)
                    .content(move |_, _, cx| {
                        div().p_2().rounded_md().bg(rgb(theme().panel)).children(
                            choices
                                .iter()
                                .enumerate()
                                .map(|(index, (selection, (name, node)))| {
                                    let selection = selection.clone();
                                    let view = view.clone();
                                    super::action_button(
                                        format!("overview-session-{index}"),
                                        format!("{name} · {node}"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            let _ = view.update(cx, |this, cx| {
                                                this.show_thread_in_session(
                                                    selection.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ))
                                }),
                        )
                    })
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .child(action)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme().muted))
                    .truncate()
                    .max_w(px(190.))
                    .child(context),
            )
            .into_any_element()
    }

    pub(in crate::workspace) fn threads_overview(
        &mut self,
        docked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(state) = self.conversation.origin_state(&ThreadOrigin::Overview) else {
            return div()
                .p_3()
                .child("Loading conversations…")
                .into_any_element();
        };
        let timeline = &state.timeline;
        let scroll = timeline.scroll.clone();
        let active = self.conversation.open_threads.get(&ThreadOrigin::Overview);
        let unread_only = self.threads_view.unread_only;
        let mut topics: Vec<_> = timeline
            .page
            .as_ref()
            .into_iter()
            .flat_map(presentation::topics)
            .rev()
            .filter(|topic| !unread_only || topic.unread > 0)
            .collect();
        if self.view_preferences.unread_first {
            topics.sort_by_key(|topic| topic.unread == 0);
        }
        let selected = self.threads_view.opened.as_ref();
        let mut list = div()
            .id("workspace-thread-list")
            .debug_selector(|| "workspace-thread-list".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .when(topics.is_empty(), |list| {
                let label = if timeline.page.is_none() {
                    if timeline.read_failure.is_some() {
                        "Conversations unavailable"
                    } else {
                        "Loading conversations…"
                    }
                } else if unread_only {
                    "No unread conversations in loaded history"
                } else {
                    "No conversations yet"
                };
                list.child(
                    div()
                        .p_3()
                        .text_sm()
                        .text_color(rgb(theme().muted))
                        .child(label),
                )
            });
        let mut row_focus = Vec::with_capacity(topics.len());
        for (index, topic) in topics.into_iter().enumerate() {
            let mailbox = topic
                .latest
                .storage_node()
                .or(timeline.default_mailbox.as_deref());
            let key = ThreadKey {
                mailbox: mailbox.map(str::to_owned),
                id: topic.id.to_owned(),
            };
            let source = topic.latest.source.clone();
            let focus = self
                .threads_view
                .focus
                .entry(key.clone())
                .or_insert_with(|| cx.focus_handle())
                .clone();
            row_focus.push((key.clone(), focus.clone()));
            let id = format!(
                "overview-thread-{}-{}",
                key.mailbox.as_deref().unwrap_or("default"),
                key.id
            );
            let is_active = active == Some(&key);
            let message = topic.preview().unwrap_or(topic.latest);
            let subject = message.subject.trim();
            let show_subject =
                !subject.is_empty() && subject != format!("Message from {}", message.from.alias);
            let author = if message.from.kind.as_deref() == Some("operator") {
                message
                    .to
                    .as_ref()
                    .or_else(|| message.recipients.first().map(|entry| &entry.address))
            } else {
                Some(&message.from)
            };
            let node = author
                .and_then(|address| address.host.as_deref()?.strip_prefix("cluster:"))
                .filter(|node| !node.is_empty())
                .or(mailbox);
            let node = node.map(|node| {
                let label = self.conversation_node_label(node);
                if label == node && node.starts_with("SHA256:") {
                    node.chars().take(10).collect()
                } else {
                    label
                }
            });
            let people = author.map_or("Conversation", |address| {
                address
                    .session
                    .as_deref()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(&address.alias)
            });
            let context =
                node.map_or_else(|| people.to_owned(), |node| format!("{people} · {node}"));
            let preview: String = presentation::excerpt(message).chars().take(180).collect();
            let timestamp =
                LocalTimestamp::new(topic.last_reply_at.unwrap_or(&topic.latest.created_at));
            let tooltip = format!(
                "{context}\n{subject}\n{}\n{} unread messages",
                timestamp.full(),
                topic.unread,
            );
            let badge = (topic.unread > 0).then(|| unread_badge(topic.unread.to_string(), false));
            list = list.child(
                super::action_control(id, is_active)
                    .track_focus(&focus)
                    .w_full()
                    .min_w_0()
                    .py_2()
                    .mb_1()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .tooltip(move |_, cx| cx.new(|_| FullName(tooltip.clone())).into())
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(context),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(rgb(theme().muted))
                                    .child(timestamp.compact()),
                            )
                            .children(badge),
                    )
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_color(rgb(theme().muted))
                            .child(preview),
                    )
                    .when(show_subject, |row| {
                        row.child(
                            div()
                                .id("overview-thread-subject")
                                .debug_selector(|| "overview-thread-subject".into())
                                .w_full()
                                .truncate()
                                .text_color(rgb(theme().muted))
                                .child(subject.to_owned()),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.threads_view.opened = Some((key.clone(), index));
                        this.open_thread_from_overview(key.id.clone(), source.clone(), window, cx);
                    })),
            );
        }
        let remembered = selected.and_then(|(key, old_index)| {
            row_focus
                .iter()
                .position(|(candidate, _)| candidate == key)
                .or_else(|| {
                    row_focus
                        .len()
                        .checked_sub(1)
                        .map(|last| (*old_index).min(last))
                })
        });
        let returned = std::mem::take(&mut self.threads_view.restore_focus);
        let removed_focused = selected.is_some_and(|(key, _)| {
            !row_focus.iter().any(|(candidate, _)| candidate == key)
                && self
                    .threads_view
                    .focus
                    .get(key)
                    .is_some_and(|focus| focus.is_focused(window))
        });
        if returned || removed_focused {
            let focus = remembered
                .and_then(|index| row_focus.get(index))
                .map(|(_, focus)| focus.clone())
                .or_else(|| {
                    if docked {
                        self.sidebar_tabs_focus.clone()
                    } else {
                        self.sidebar_menu_focus.clone()
                    }
                });
            if let Some(focus) = focus {
                window.on_next_frame(move |window, cx| focus.focus(window, cx));
            }
        }
        let palette = theme();
        let failure = timeline
            .read_failure
            .as_ref()
            .map(|failure| failure.message.clone());
        div()
            .id("workspace-threads")
            .debug_selector(|| "workspace-threads".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(!docked, |pane| pane.px_3().pb_3())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pb_2()
                    .when(!docked, |header| {
                        header.child(
                            div()
                                .text_lg()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Chat"),
                        )
                    })
                    .child(
                        super::action_button(
                            "chat-new",
                            if self
                                .conversation
                                .states
                                .contains_key(&super::ConversationOwner::NewChat)
                            {
                                "Resume draft"
                            } else {
                                "New conversation"
                            },
                            false,
                        )
                        .disabled(self.conversation.composing_chat)
                        .child(gpui_kit::assets::IconName::Plus)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.start_new_chat(window, cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pb_2()
                    .child(
                        super::action_button("threads-all", "All", !unread_only).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.threads_view.unread_only = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        super::action_button("threads-unread", "Unread", unread_only).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.threads_view.unread_only = true;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(div().flex_1())
                    .child(
                        super::action_button("mailbox-archive", "Archive", false).on_click(
                            cx.listener(|this, _, window, cx| this.select_archive(window, cx)),
                        ),
                    ),
            )
            .when_some(failure, |pane, failure| {
                pane.child(
                    div()
                        .pb_2()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgb(theme().muted))
                                .child(failure),
                        )
                        .child(
                            super::action_button("threads-retry", "Retry", false).on_click(
                                cx.listener(|this, _, window, cx| {
                                    if let Some(state) = this.conversation.states.get_mut(
                                        &super::ConversationOwner::List(ThreadOrigin::Overview),
                                    ) {
                                        state.timeline.next_refresh = Instant::now();
                                        state.timeline.checked_routes = false;
                                    }
                                    this.tick_conversation(window, cx);
                                }),
                            ),
                        ),
                )
            })
            .child(crate::widgets::scroll_area(
                &scroll,
                ScrollbarMode::Scrolling,
                palette,
                list,
            ))
            .into_any_element()
    }
}

pub(in crate::workspace) fn unread_badge(label: String, primary: bool) -> gpui::Div {
    let colors = theme();
    let (background, foreground) = if primary {
        (colors.primary, colors.on_primary)
    } else {
        (colors.selected, colors.fg)
    };
    div()
        .px_1()
        .rounded_sm()
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_xs()
        .child(label)
}
