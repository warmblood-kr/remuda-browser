use super::{
    action_button, group, inbox, message_action_button, message_body::MessageBody,
    timestamp::LocalTimestamp, Conversation, LocalGui, ThreadKey,
};
use crate::theme::theme;
use gpui_kit::{assets::IconName, base::ScrollbarMode};
use remuda::document::decisions;

use gpui::{
    div, prelude::*, px, relative, rgb, Context, Div, Entity, FontWeight, SharedString, Stateful,
};

const CONVERSATION_MAX_WIDTH: f32 = 912.;
const MESSAGE_MAX_WIDTH: f32 = 812.;
const MESSAGE_ROW_GAP: f32 = 16.;

pub(super) fn content_column() -> Div {
    div()
        .min_w_0()
        .w_full()
        .max_w(px(CONVERSATION_MAX_WIDTH))
        .mx_auto()
        .px_3()
}

#[derive(Clone, Copy)]
pub(super) struct MessageLayout {
    avatar_size: f32,
    column_gap: f32,
    outbound_inset: f32,
}

impl MessageLayout {
    pub(super) fn for_pane(pane_width: f32) -> Self {
        if pane_width < 600. {
            Self {
                avatar_size: 22.,
                column_gap: 8.,
                outbound_inset: 18.,
            }
        } else {
            Self {
                avatar_size: 24.,
                column_gap: 12.,
                outbound_inset: 24.,
            }
        }
    }

    fn row(self, message: Option<&inbox::Message>, block: impl IntoElement) -> Div {
        div()
            .flex()
            .flex_none()
            .min_w_0()
            .when(message.is_some_and(mine), |row| {
                row.justify_end().pl(px(self.outbound_inset))
            })
            .child(
                div()
                    .flex()
                    .items_start()
                    .min_w_0()
                    .w_full()
                    .max_w(px(MESSAGE_MAX_WIDTH + self.avatar_size + self.column_gap))
                    .gap(px(self.column_gap))
                    .child(self.avatar(message))
                    .child(block),
            )
    }

    fn avatar(self, message: Option<&inbox::Message>) -> Div {
        div()
            .size(px(self.avatar_size))
            .flex_none()
            .when_some(message, |avatar, message| {
                let outbound = mine(message);
                let alias = message.from.alias.as_str();
                let palette_index = if outbound {
                    0
                } else {
                    1 + alias.bytes().fold(0, u8::wrapping_add) as usize % 2
                };
                let (background, foreground) = theme().conversation_avatars[palette_index];
                let initials = if outbound {
                    "Y".into()
                } else {
                    initials(alias)
                };
                let selector = format!("conversation-avatar-{}", message.message_id);
                avatar
                    .debug_selector(move || selector.clone())
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(background))
                    .text_color(rgb(foreground))
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(initials)
            })
    }
}

fn initials(alias: &str) -> String {
    let initials = alias
        .split(|character: char| !character.is_alphanumeric())
        .filter_map(|word| word.chars().next())
        .take(2)
        .filter_map(|letter| letter.to_uppercase().next())
        .collect::<String>();
    if initials.is_empty() {
        "?".into()
    } else {
        initials
    }
}

pub(super) fn meta_label(id: &str, label: String, shown: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(format!("message-time-{id}"))
        .aria_label(label.clone())
        .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(label.clone())).into())
        .text_xs()
        .text_color(rgb(theme().muted))
        .child(shown.into())
}

pub(super) fn unread_dot(id: String, label: String) -> impl IntoElement {
    div()
        .id(id)
        .aria_label(label.clone())
        .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(label.clone())).into())
        .size(px(6.))
        .flex_none()
        .rounded_full()
        .bg(rgb(theme().primary))
}

fn author(gui: &LocalGui, message: &inbox::Message) -> String {
    if mine(message) {
        "You".into()
    } else {
        message
            .from
            .host
            .as_deref()
            .filter(|host| *host != "local")
            .map_or_else(
                || message.from.alias.clone(),
                |host| {
                    format!(
                        "{} @ {}",
                        message.from.alias,
                        gui.conversation_node_label(host)
                    )
                },
            )
    }
}

fn mine(message: &inbox::Message) -> bool {
    message.from.kind.as_deref() == Some("operator")
}

fn message_byline(
    gui: &LocalGui,
    message: &inbox::Message,
    unread: usize,
    layout: MessageLayout,
) -> impl IntoElement {
    let timestamp = LocalTimestamp::new(&message.created_at);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .min_h(px(layout.avatar_size))
        .gap_2()
        .text_xs()
        .text_color(rgb(theme().muted))
        .child(author(gui, message))
        .child(meta_label(
            &message.message_id,
            timestamp.full(),
            timestamp.compact(),
        ))
        .when(unread > 0, |line| {
            line.child(unread_dot(
                format!("unread-{}", message.message_id),
                format!("{unread} unread"),
            ))
        })
}

fn message_block() -> Div {
    div().flex().flex_col().flex_1().gap_1().min_w_0()
}

pub(super) fn subject(message: &inbox::Message) -> Option<&str> {
    let subject = message.subject.trim_start_matches("Re: ");
    (!subject.is_empty() && subject != "Message from operator").then_some(subject)
}

pub(super) fn topic(page: &inbox::Page, id: &str) -> Option<String> {
    page.messages
        .iter()
        .find(|message| message.message_id == id)
        .or_else(|| {
            page.messages
                .iter()
                .find(|message| message.receipt_of.is_none())
        })
        .and_then(subject)
        .map(str::to_owned)
}

pub(super) fn remove_links(text: &str, links: &[String]) -> String {
    links
        .iter()
        .fold(text.to_owned(), |text, uri| text.replace(uri, ""))
}

pub(super) fn excerpt(message: &inbox::Message) -> String {
    let links = remuda::document::links::in_message(&message.text);
    let text = remove_links(decisions::body(message), &links);
    let snippet = text
        .split_whitespace()
        .take(20)
        .collect::<Vec<_>>()
        .join(" ");
    if snippet.is_empty() {
        links.into_iter().next().unwrap_or_default()
    } else {
        snippet
    }
}

pub(super) fn thread_messages(
    gui: &LocalGui,
    state: &Conversation,
    disabled: bool,
    can_reply: impl Fn(&inbox::Message) -> bool,
    layout: MessageLayout,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let reader = gui.documents.as_ref().map(Entity::downgrade);
    let timeline = &state.timeline;
    let scroll = &timeline.scroll;
    let colors = theme();
    let list = div()
        .id("conversation-thread-timeline")
        .debug_selector(|| "conversation-thread-timeline".into())
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .when_some(timeline.page.as_ref(), |list, page| {
            let messages = &page.messages;
            list.child(
                content_column()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .justify_end()
                    .min_h(relative(1.))
                    .pt_2()
                    .pb_3()
                    .gap(px(MESSAGE_ROW_GAP))
                    .children(
                        messages
                            .iter()
                            .filter(|message| message.receipt_of.is_none())
                            .map(|message| {
                                let outbound = mine(message);
                                let quote = message
                                    .in_reply_to_id()
                                    .and_then(|parent| {
                                        messages.iter().find(|entry| entry.message_id == parent)
                                    })
                                    .map(|parent| {
                                        decisions::body(parent)
                                            .chars()
                                            .take(100)
                                            .collect::<String>()
                                    });
                                let received = messages.iter().find(|item| {
                                    item.receipt_of.as_deref() == Some(message.message_id.as_str())
                                });
                                let open_id = message.message_id.clone();
                                let source = message.source.clone();
                                let selector = format!("conversation-message-{open_id}");
                                let same_source = message.storage_node()
                                    == timeline.source.as_ref().map(|source| source.destination());
                                let reveal = if same_source
                                    && timeline.notification_message.as_ref() == Some(&open_id)
                                {
                                    Some(timeline.notification_scroll.clone())
                                } else {
                                    timeline
                                        .review_anchor
                                        .as_ref()
                                        .filter(|(id, _)| same_source && id == &open_id)
                                        .map(|(_, reveal)| reveal.clone())
                                };
                                let review_targets = gui.review_targets(message);
                                let decision = decisions::evidence(message).is_some();
                                let text = if decision && review_targets.is_empty() {
                                    &message.text
                                } else {
                                    decisions::body(message)
                                };
                                let block = message_block()
                                    .id(selector.clone())
                                    .relative()
                                    .when_some(reveal, |block, reveal| {
                                        let scroll = scroll.clone();
                                        block.bg(rgb(colors.selected)).child(
                                            gpui::canvas(
                                                |bounds, _, _| bounds,
                                                move |_, bounds, window, _| {
                                                    if reveal.replace(false) {
                                                        let mut offset = scroll.offset();
                                                        offset.y -= bounds.top()
                                                            - scroll.bounds().top()
                                                            - px(12.);
                                                        offset.y = offset
                                                            .y
                                                            .clamp(-scroll.max_offset().y, px(0.));
                                                        let scroll = scroll.clone();
                                                        window.on_next_frame(move |window, _| {
                                                            scroll.set_offset(offset);
                                                            window.refresh();
                                                        });
                                                    }
                                                },
                                            )
                                            .absolute()
                                            .size_full(),
                                        )
                                    })
                                    .debug_selector(move || selector.clone())
                                    .child(message_byline(
                                        gui,
                                        message,
                                        usize::from(!outbound && !message.is_read),
                                        layout,
                                    ))
                                    .when_some(quote, |block, quote| {
                                        block.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(colors.muted))
                                                .pl_2()
                                                .border_l_2()
                                                .border_color(rgb(colors.handle))
                                                .truncate()
                                                .child(quote),
                                        )
                                    })
                                    .when(decision, |block| {
                                        block.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(colors.muted))
                                                .child("Decision"),
                                        )
                                    })
                                    .when(!text.is_empty(), |block| {
                                        block.child(MessageBody {
                                            key: format!(
                                                "thread-{}-{}",
                                                message.storage_node().unwrap_or_default(),
                                                message.message_id
                                            ),
                                            text: text.to_owned(),
                                            reader: reader.clone(),
                                        })
                                    })
                                    .children(review_targets.into_iter().enumerate().filter_map(
                                        |(index, target)| {
                                            use remuda_client_core::terminal_links::Target;
                                            let Target::Drive(link) = Target::parse(&target.uri)?
                                            else {
                                                return None;
                                            };
                                            let name = link
                                                .document
                                                .path
                                                .rsplit('/')
                                                .next()
                                                .unwrap_or("document");
                                            let kind = if link.evidence.is_some() {
                                                "Review evidence"
                                            } else {
                                                "Open current"
                                            };
                                            Some(
                                                action_button(
                                                    format!("conversation-review-{index}"),
                                                    format!("{kind} · {name}"),
                                                    false,
                                                )
                                                .on_click(cx.listener(
                                                    move |gui, _, window, cx| {
                                                        gui.review_document(
                                                            target.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                            )
                                        },
                                    ))
                                    .children(
                                        remuda::document::decisions::next_actions(
                                            message, messages,
                                        )
                                        .map(
                                            |(index, action)| {
                                                let decision = open_id.clone();
                                                let action_id = action.message_id.clone();
                                                let owner = ThreadKey {
                                                    mailbox: action
                                                        .storage_node()
                                                        .map(str::to_owned),
                                                    id: action.thread_id.clone(),
                                                };
                                                let label = decisions::body(action)
                                                    .lines()
                                                    .map(str::trim)
                                                    .find(|line| !line.is_empty())
                                                    .unwrap_or("Open reply");
                                                let label: String =
                                                    label.chars().take(60).collect();
                                                action_button(
                                                    format!("review-action-{index}"),
                                                    format!("Next action · {label}"),
                                                    false,
                                                )
                                                .on_click(cx.listener(move |gui, _, window, cx| {
                                                    gui.open_review_action(
                                                        &owner, &decision, &action_id, window, cx,
                                                    );
                                                }))
                                            },
                                        ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap_2()
                                            .items_center()
                                            .when(outbound, |bar| bar.justify_end())
                                            .when_some(received, |bar, receipt| {
                                                bar.child(meta_label(
                                                    &receipt.message_id,
                                                    format!("Read by {}", receipt.from.alias),
                                                    "✓✓",
                                                ))
                                            })
                                            .when(!outbound && !message.is_read, |bar| {
                                                bar.child(
                                                    message_action_button(
                                                        format!(
                                                            "conversation-open-{}",
                                                            message.message_id
                                                        ),
                                                        IconName::Check,
                                                        "Mark read",
                                                        gui.platform.mobile,
                                                    )
                                                    .disabled(disabled)
                                                    .on_click(cx.listener(
                                                        move |gui, _, window, cx| {
                                                            gui.conversation_action_at(
                                                                inbox::Request::Open(
                                                                    open_id.clone(),
                                                                ),
                                                                source.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                                )
                                            })
                                            .child(group::message_actions(
                                                gui,
                                                message,
                                                can_reply(message).then(|| {
                                                    format!("thread-reply-{}", message.message_id)
                                                        .into()
                                                }),
                                                disabled,
                                                state.unconfirmed,
                                                cx,
                                            )),
                                    );
                                layout.row(Some(message), block)
                            }),
                    ),
            )
        });
    state.timeline.keep_scroll_position(
        crate::widgets::scroll_area(scroll, ScrollbarMode::Scrolling, colors, list),
        cx,
    )
}

pub(super) struct Topic<'a> {
    pub(super) id: &'a str,
    root: Option<&'a inbox::Message>,
    first_visible: Option<&'a inbox::Message>,
    pub(super) latest: &'a inbox::Message,
    pub(super) unread: usize,
    pub(super) reply_count: usize,
    pub(super) last_reply_at: Option<&'a str>,
    last_index: usize,
}

impl<'a> Topic<'a> {
    pub(super) fn preview(&self) -> Option<&'a inbox::Message> {
        self.root.or(self.first_visible)
    }
}

pub(super) fn topics(page: &inbox::Page) -> Vec<Topic<'_>> {
    let mut topics: Vec<Topic<'_>> = Vec::new();
    for (index, message) in page
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.receipt_of.is_none())
    {
        let root = (message.message_id == message.thread_id).then_some(message);
        let unread = usize::from(!mine(message) && !message.is_read);
        let reply = usize::from(root.is_none());
        let reply_at = root.is_none().then_some(message.created_at.as_str());
        if let Some(topic) = topics
            .iter_mut()
            .find(|topic| topic.latest.same_thread(message))
        {
            topic.root = root.or(topic.root);
            topic.latest = message;
            topic.unread += unread;
            topic.reply_count += reply;
            topic.last_reply_at = reply_at.or(topic.last_reply_at);
            topic.last_index = index;
        } else {
            topics.push(Topic {
                id: &message.thread_id,
                root,
                first_visible: None,
                latest: message,
                unread,
                reply_count: reply,
                last_reply_at: reply_at,
                last_index: index,
            });
        }
    }
    for topic in &mut topics {
        if let Some(summary) = page
            .topics
            .iter()
            .find(|summary| summary.matches(topic.latest))
        {
            topic.root = summary
                .root
                .as_ref()
                .filter(|root| root.message_id == topic.id && root.same_thread(topic.latest))
                .or(topic.root);
            topic.first_visible = summary.first_visible.as_ref().filter(|message| {
                message.receipt_of.is_none() && message.same_thread(topic.latest)
            });
            topic.unread = summary.unread_count.unwrap_or(topic.unread);
            topic.reply_count = summary.reply_count;
            topic.last_reply_at = summary.last_reply_at.as_deref().or(topic.last_reply_at);
        }
    }
    topics.sort_by_key(|topic| topic.last_index);
    topics
}

pub(super) fn topic_list(
    gui: &LocalGui,
    state: &Conversation,
    disabled: bool,
    layout: MessageLayout,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let reader = gui.documents.as_ref().map(Entity::downgrade);
    let colors = theme();
    let scroll = &state.timeline.scroll;
    let list = div()
        .id("conversation-topic-list")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .when_some(state.timeline.page.as_ref(), |list, page| {
            let topics = topics(page);
            list.child(
                content_column()
                    .flex()
                    .flex_col()
                    .gap(px(MESSAGE_ROW_GAP))
                    .pt_2()
                    .pb_3()
                    .when(
                        topics.is_empty() && state.timeline.read_failure.is_none(),
                        |list| {
                            list.child(
                                div()
                                    .text_color(rgb(colors.muted))
                                    .child("No conversations yet"),
                            )
                        },
                    )
                    .children(topics.into_iter().map(|topic| {
                        let thread = topic.id.to_owned();
                        let source = topic.latest.source.clone();
                        let key = ThreadKey {
                            mailbox: topic
                                .latest
                                .storage_node()
                                .map(str::to_owned)
                                .or_else(|| state.timeline.default_mailbox.clone()),
                            id: thread.clone(),
                        };
                        let focus = state
                            .row_focus
                            .borrow_mut()
                            .entry(key)
                            .or_insert_with(|| cx.focus_handle())
                            .clone();
                        let reply_focus = focus.clone();
                        let selector = format!("topic-{thread}");
                        let element = source.as_ref().map_or_else(
                            || selector.clone(),
                            |source| format!("{selector}-{}", source.destination()),
                        );
                        let count = match topic.reply_count {
                            1 => "1 reply".to_owned(),
                            count => format!("{count} replies"),
                        };
                        let reply_selector = format!("{element}-replies");
                        let open_thread = thread.clone();
                        let open_source = source.clone();
                        let block = message_block()
                            .when_some(topic.preview(), |block, message| {
                                block
                                    .child(message_byline(gui, message, topic.unread, layout))
                                    .child(MessageBody {
                                        key: format!("{element}-root"),
                                        text: message.text.clone(),
                                        reader: reader.clone(),
                                    })
                            })
                            .when(topic.preview().is_none(), |block| {
                                block.child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(colors.muted))
                                        .child("Original message unavailable"),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        action_button(reply_selector.clone(), count, false)
                                            .debug_selector(move || reply_selector.clone())
                                            .track_focus(&reply_focus)
                                            .self_start()
                                            .text_xs()
                                            .text_color(rgb(colors.link))
                                            .disabled(disabled)
                                            .on_click(cx.listener(move |gui, _, window, cx| {
                                                cx.stop_propagation();
                                                reply_focus.focus(window, cx);
                                                gui.open_conversation_thread(
                                                    thread.clone(),
                                                    source.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .when_some(topic.last_reply_at, |footer, timestamp| {
                                        let timestamp = LocalTimestamp::new(timestamp);
                                        footer.child(
                                            meta_label(
                                                &format!("{element}-last-reply"),
                                                format!("Last reply {}", timestamp.full()),
                                                format!("Last reply {}", timestamp.compact()),
                                            )
                                            .debug_selector(|| "conversation-last-reply".into()),
                                        )
                                    }),
                            );
                        layout
                            .row(topic.preview(), block)
                            .id(element)
                            .debug_selector(move || selector.clone())
                            .when(!disabled, |row| {
                                row.on_click(cx.listener(move |gui, _, window, cx| {
                                    if gpui_kit::base::TextSelection::has_selection(window, cx) {
                                        return;
                                    }
                                    focus.focus(window, cx);
                                    gui.open_conversation_thread(
                                        open_thread.clone(),
                                        open_source.clone(),
                                        window,
                                        cx,
                                    );
                                }))
                            })
                    })),
            )
        });
    state.timeline.keep_scroll_position(
        crate::widgets::scroll_area(scroll, ScrollbarMode::Scrolling, colors, list),
        cx,
    )
}
