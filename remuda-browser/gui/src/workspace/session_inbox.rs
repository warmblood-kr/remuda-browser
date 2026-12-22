use super::{
    inbox_timestamp::LocalTimestamp,
    session_tree::{action_button, display_label},
    LocalGui, Selection,
};
use crate::theme::theme;
use gpui::{div, prelude::*, rgb, AnyElement, Context, FocusHandle, Window};
use gpui_kit::base::SelectableText;
use remuda_client_core::inbox::{session_inbox_page, Inbox, Message};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Inspector {
    client: Option<Arc<dyn Inbox>>,
    view: Option<View>,
    generation: u64,
}

struct View {
    target: Selection,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    messages: Vec<Message>,
    older: Option<u64>,
    loading: bool,
    error: Option<String>,
}

impl Inspector {
    pub(super) fn set_client(&mut self, client: Arc<dyn Inbox>) {
        self.view = None;
        self.client = Some(client);
    }

    pub(super) fn active(&self) -> bool {
        self.view.is_some()
    }
}

impl LocalGui {
    pub(super) fn can_open_session_inbox(&self, target: &Selection) -> bool {
        self.session_inbox
            .client
            .as_ref()
            .is_some_and(|client| client.supports(target))
    }

    pub(super) fn open_session_inbox(
        &mut self,
        target: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_session_inbox(&target) {
            return;
        }
        let previous = self.session_inbox.view.take();
        let focus = window.focused(cx);
        let closed_sidebar = self.close_sidebar_overlay(window, cx);
        let return_focus = match previous {
            Some(view) => view.return_focus,
            None if closed_sidebar => self
                .sidebar
                .restore_after_exit
                .as_ref()
                .map(|(_, focus)| focus.clone())
                .or(focus),
            None => focus,
        };
        let focus = cx.focus_handle();
        self.session_inbox.view = Some(View {
            target,
            focus,
            return_focus,
            messages: Vec::new(),
            older: None,
            loading: false,
            error: None,
        });
        self.load_session_inbox(window, cx);
    }

    pub(super) fn close_session_inbox(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self.session_inbox.view.take() else {
            return false;
        };
        if let Some(focus) = view.return_focus {
            focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    fn load_session_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(view), Some(client)) = (
            self.session_inbox.view.as_mut(),
            self.session_inbox.client.clone(),
        ) else {
            return;
        };
        if view.loading {
            return;
        }
        view.focus.focus(window, cx);
        view.loading = true;
        view.error = None;
        let target = view.target.clone();
        let cursor = view.older;
        self.session_inbox.generation = self.session_inbox.generation.wrapping_add(1);
        let generation = self.session_inbox.generation;
        cx.notify();
        cx.spawn(async move |entity, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { session_inbox_page(client.as_ref(), &target, cursor) })
                .await;
            let _ = entity.update(cx, |this, cx| {
                if this.session_inbox.generation != generation {
                    return;
                }
                let Some(view) = this.session_inbox.view.as_mut() else {
                    return;
                };
                view.loading = false;
                match result {
                    Ok(page) => {
                        view.older = page.previous_before_seq;
                        view.messages.extend(page.messages);
                    }
                    Err(error) => {
                        let detail = error.to_string();
                        let summary = detail.split("\nstack traceback:").next().unwrap_or(&detail);
                        view.error = Some(summary.trim_start_matches("runtime error: ").to_owned());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn session_inbox_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.session_inbox.view.as_ref()?;
        let status = match (view.loading, &view.error, view.messages.is_empty()) {
            (true, _, _) => Some("Loading inbox…"),
            (_, Some(error), _) => Some(error.as_str()),
            (_, None, true) => Some("No received mail"),
            _ => None,
        };
        let action = if view.loading {
            None
        } else if view.error.is_some() {
            Some(("session-inbox-retry", "Retry"))
        } else {
            view.older.map(|_| ("session-inbox-older", "Older mail"))
        };
        let node = view.target.peer.as_deref().map_or_else(
            || self.primary_node_label(),
            |peer| self.conversation_node_label(peer),
        );
        Some(
            div()
                .id("session-inbox")
                .debug_selector(|| "session-inbox".into())
                .track_focus(&view.focus)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .px_4()
                .pb_3()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_start()
                        .gap_2()
                        .py_2()
                        .child(
                            div()
                                .min_w_0()
                                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Inbox"))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(theme().muted))
                                        .truncate()
                                        .child(format!(
                                            "{} / {}",
                                            display_label(&node),
                                            display_label(&view.target.name)
                                        )),
                                ),
                        )
                        .child(
                            action_button("session-inbox-close", "Close", false).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.close_session_inbox(window, cx);
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .id("session-inbox-messages")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(view.messages.iter().map(received_message))
                        .children(status.map(|text| inbox_status(text.to_owned())))
                        .children(action.map(|(id, label)| {
                            action_button(id, label, false).on_click(cx.listener(
                                |this, _, window, cx| this.load_session_inbox(window, cx),
                            ))
                        })),
                )
                .into_any_element(),
        )
    }
}

fn inbox_status(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .py_2()
        .text_sm()
        .text_color(rgb(theme().muted))
        .child(text.into())
}

fn received_message(message: &Message) -> impl IntoElement {
    let timestamp = LocalTimestamp::new(&message.created_at);
    div()
        .py_3()
        .border_t_1()
        .border_color(rgb(theme().divider))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .text_xs()
                .text_color(rgb(theme().muted))
                .child(display_label(&message.from.alias))
                .child(timestamp.compact())
                .when(!message.is_read, |row| {
                    row.child(div().text_color(rgb(theme().accent)).child("Unread"))
                }),
        )
        .child(
            div()
                .pb_1()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(display_label(&message.subject)),
        )
        .child(SelectableText::new(
            gpui::SharedString::from(format!("session-inbox-body-{}", message.message_id)),
            message.text.clone(),
        ))
}
