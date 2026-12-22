//! GPUI presentation for the shared schedule pane.

use super::{Draft, Frequency, View};
use crate::{
    document::browser::icon_button,
    theme::theme,
    widgets::editing,
    workspace::{
        session_tree::{action_button, display_label},
        LocalGui, NodeTarget,
    },
};
use gpui::{div, prelude::*, px, rgb, AnyElement, Context};
use gpui_kit::{assets::IconName, base::Popover};
use remuda_core::workspace::schedule::{ScheduleOp, ScheduledMail};

impl LocalGui {
    pub(in crate::workspace) fn schedule_action(
        &self,
        destination: NodeTarget,
        node: String,
        recipient: Option<String>,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        self.schedules.client.as_ref()?;
        Some(
            icon_button("workspace-schedules", IconName::Clock, "Schedules")
                .when(!compact, |button| {
                    button
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().text_xs().child("Schedules"))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_schedules(
                        destination.clone(),
                        node.clone(),
                        recipient.clone(),
                        window,
                        cx,
                    );
                })),
        )
    }

    pub(in crate::workspace) fn selected_session_schedule_action(
        &self,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let selection = self.selection.as_ref()?;
        let node = self.catalog_state.tree_peer(selection).map_or_else(
            || self.primary_node_label(),
            |fingerprint| {
                self.catalog_state
                    .peers
                    .iter()
                    .find(|peer| peer.fingerprint == fingerprint)
                    .map_or_else(
                        || display_label(fingerprint),
                        |peer| display_label(&peer.label),
                    )
            },
        );
        self.schedule_action(
            NodeTarget::from_peer(selection.peer.as_deref()),
            node,
            Some(selection.name.clone()),
            compact,
            cx,
        )
    }

    pub(in crate::workspace) fn schedule_panel(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let view = self.schedules.view.as_ref()?;
        let editing = view.draft.is_some();
        let body = match &view.draft {
            Some(draft) if !view.busy => self.schedule_form(draft, view, cx).into_any_element(),
            Some(_) => div().child("Creating schedule…").into_any_element(),
            None => self.schedule_list(view, cx).into_any_element(),
        };
        let zone = view
            .list
            .as_ref()
            .map(|list| list.timezone.as_str())
            .filter(|zone| !zone.is_empty());
        Some(
            div()
                .id("schedule-pane")
                .debug_selector(|| "schedule-pane".into())
                .track_focus(&view.focus)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .child(
                            action_button(
                                "schedule-back",
                                if editing { "‹ Schedules" } else { "‹ Back" },
                                false,
                            )
                            .self_start()
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.close_schedules(window, cx);
                                },
                            )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xl()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(if editing { "New schedule" } else { "Schedules" }),
                                )
                                .child(div().text_sm().text_color(rgb(theme().muted)).child(
                                    match zone {
                                        Some(zone) => format!("{} · Node time ({zone})", view.node),
                                        None => format!("{} · Node time", view.node),
                                    },
                                )),
                        )
                        .when_some(view.error.as_ref(), |d, error| {
                            d.child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme().warning))
                                    .child(error.clone()),
                            )
                        })
                        .child(body),
                ),
        )
    }

    fn schedule_list(&self, view: &View, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().flex().flex_col().gap_3();
        let Some(list) = &view.list else {
            return if view.busy {
                body.child("Loading schedules…")
            } else {
                body.child(
                    action_button("schedule-retry", "Retry", false)
                        .self_start()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.request_schedules(ScheduleOp::List, cx)
                        })),
                )
            };
        };
        let count = list.entries.len();
        let can_create = count < list.limit && !view.busy && view.error.is_none();
        let rows: Vec<_> = list
            .entries
            .iter()
            .filter(|row| view.all_recipients || view.recipient.as_ref() == Some(&row.target))
            .map(schedule_row)
            .collect();
        body = body.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when_some(view.recipient.as_ref(), |bar, recipient| {
                    bar.child(
                        action_button(
                            "schedule-this-session",
                            display_label(recipient),
                            !view.all_recipients,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.filter_schedules(false, cx))),
                    )
                    .child(
                        action_button("schedule-all-sessions", "All sessions", view.all_recipients)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.filter_schedules(true, cx)),
                            ),
                    )
                })
                .child(
                    icon_button("schedule-refresh", IconName::RefreshCw, "Refresh schedules")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.request_schedules(ScheduleOp::List, cx)
                        })),
                )
                .child(
                    action_button("schedule-create", "New schedule", can_create)
                        .disabled(!can_create)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.begin_schedule(window, cx)),
                        ),
                ),
        );
        body.when(view.saved, |body| {
            body.child(
                div()
                    .text_sm()
                    .text_color(rgb(theme().success))
                    .child("Schedule saved"),
            )
        })
        .when(count >= list.limit, |body| {
            body.child(
                div()
                    .text_sm()
                    .text_color(rgb(theme().muted))
                    .child(format!(
                        "This node has reached its limit of {} schedules.",
                        list.limit
                    )),
            )
        })
        .when(rows.is_empty(), |body| {
            body.child(div().text_sm().text_color(rgb(theme().muted)).child(
                if view.all_recipients {
                    "No schedules on this node"
                } else {
                    "No schedules for this session"
                },
            ))
        })
        .children(rows)
    }

    fn schedule_recipient(&self, draft: &Draft, view: &View) -> impl IntoElement {
        let catalog = &self.catalog_state;
        let rows = match &view.destination {
            NodeTarget::Peer(peer) if catalog.primary_fingerprint.as_ref() != Some(peer) => catalog
                .remote_sessions
                .get(peer)
                .filter(|state| state.rows_are_current())
                .map_or(&[][..], |state| state.rows.rows()),
            _ => catalog.sessions.rows(),
        };
        let names: Vec<_> = rows
            .iter()
            .filter(|row| row.alive && !row.unavailable)
            .map(|row| row.name.clone())
            .collect();
        let target = draft.target.clone();
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(editing::text_field(&draft.target, self.platform.mobile)),
            )
            .when(!names.is_empty(), |field| {
                field.child(
                    Popover::new("schedule-recipient-picker")
                        .anchor(gpui::Anchor::BottomRight)
                        .trigger(icon_button(
                            "schedule-choose-recipient",
                            IconName::ChevronDown,
                            "Choose a session",
                        ))
                        .content(move |_, _, popover_cx| {
                            div()
                                .id("schedule-recipient-list")
                                .flex()
                                .flex_col()
                                .gap_1()
                                .max_h(px(200.))
                                .overflow_y_scroll()
                                .p_1()
                                .rounded_md()
                                .bg(rgb(theme().panel))
                                .border_1()
                                .border_color(rgb(theme().border))
                                .children(names.iter().enumerate().map(|(index, name)| {
                                    let target = target.clone();
                                    let name = name.clone();
                                    action_button(
                                        format!("schedule-recipient-{index}"),
                                        display_label(&name),
                                        false,
                                    )
                                    .on_click(
                                        popover_cx.listener(move |popover, _, window, cx| {
                                            popover.dismiss(window, cx);
                                            target.update(cx, |input, cx| {
                                                input.set_value(name.clone(), window, cx)
                                            });
                                        }),
                                    )
                                }))
                        }),
                )
            })
    }

    fn schedule_form(
        &self,
        draft: &Draft,
        view: &View,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mobile = self.platform.mobile;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .max_w(px(600.))
            .child(field(
                "Schedule name",
                editing::text_field(&draft.name, mobile),
            ))
            .child(field(
                "Recipient",
                match view.recipient.as_deref().filter(|_| !view.all_recipients) {
                    Some(alias) => div()
                        .text_sm()
                        .child(display_label(alias))
                        .into_any_element(),
                    None => self.schedule_recipient(draft, view).into_any_element(),
                },
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(Frequency::OPTIONS.map(|(frequency, id, label)| {
                        action_button(id, label, draft.frequency == frequency).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if let Some(draft) = this
                                    .schedules
                                    .view
                                    .as_mut()
                                    .and_then(|view| view.draft.as_mut())
                                {
                                    draft.frequency = frequency;
                                    cx.notify();
                                }
                            }),
                        )
                    })),
            )
            .child(field(
                draft.frequency.time_hint(),
                editing::text_field(&draft.time, mobile),
            ))
            .child(field("Message", editing::text_area(&draft.text, mobile)))
            .child(div().text_sm().text_color(rgb(theme().muted)).child(
                if draft.frequency == Frequency::Once {
                    "Delivers once at the next matching time. If delivery is blocked, it retries."
                } else {
                    "Runs until removed. Skips a send while the previous message is unread."
                },
            ))
            .child(
                action_button("schedule-submit", "Create schedule", true)
                    .self_start()
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.dismiss_virtual_keyboard();
                        if let Some(view) = this.schedules.view.as_ref() {
                            view.focus.focus(window, cx);
                        }
                        this.submit_schedule(cx);
                    })),
            )
    }
}

fn field(label: &'static str, input: AnyElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_sm().child(label))
        .child(
            div()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(theme().border))
                .bg(rgb(theme().input))
                .child(input),
        )
}

fn schedule_row(row: &ScheduledMail) -> impl IntoElement {
    let status = if row.completed {
        "Completed"
    } else if !row.enabled {
        "Disabled"
    } else if row.once {
        "Pending"
    } else {
        "Active"
    };
    let text = describe(&row.spec, row.once).unwrap_or_else(|| row.spec.clone());
    let id = format!("schedule-row-{}", row.name);
    div()
        .id(gpui::SharedString::from(id.clone()))
        .debug_selector(move || id)
        .flex()
        .flex_col()
        .gap_1()
        .border_b_1()
        .border_color(rgb(theme().border))
        .pb_3()
        .child(
            div()
                .flex()
                .gap_2()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .truncate()
                        .child(row.name.clone()),
                )
                .child(div().text_xs().text_color(rgb(theme().muted)).child(status)),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(theme().muted))
                .child(format!("{} · {text}", display_label(&row.target))),
        )
        .child(div().text_sm().child(row.preview.clone()))
}

fn describe(spec: &str, once: bool) -> Option<String> {
    let mut fields = spec.split(' ');
    let minute = fields.next()?;
    let hour = fields.next()?;
    let rule = match (minute.strip_prefix("*/"), hour.parse::<u8>()) {
        (Some(step), Ok(hour)) => format!("Every {step} min during the {hour:02}:00 hour"),
        (Some(step), Err(_)) => format!("Every {step} min"),
        (None, Ok(hour)) => format!("Daily at {hour:02}:{:02}", minute.parse::<u8>().ok()?),
        (None, Err(_)) => format!("Hourly at :{:02}", minute.parse::<u8>().ok()?),
    };
    Some(if once {
        format!("Once · {rule}")
    } else {
        rule
    })
}
