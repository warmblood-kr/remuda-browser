//! The responsive notification list and its settings.

use super::{title, Destination, Event, Kind, LocalGui};
use crate::{
    theme::theme,
    workspace::{browser, session_tree},
};
use gpui::{div, prelude::*, px, rgb, AnyElement, Context};
use gpui_kit::assets::IconName;

const DOCK_WIDTH: f32 = 336.;
const MIN_WORKSPACE_WIDTH: f32 = 580.;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::workspace) enum Placement {
    Full,
    #[default]
    Overlay,
    Docked,
}

impl Placement {
    pub(in crate::workspace) fn for_space(width: f32, workspace_width: f32) -> Self {
        if workspace_width >= MIN_WORKSPACE_WIDTH + DOCK_WIDTH {
            Self::Docked
        } else if super::super::sidebar::SidebarPlacement::for_width(width)
            == super::super::sidebar::SidebarPlacement::Full
        {
            Self::Full
        } else {
            Self::Overlay
        }
    }

    pub(in crate::workspace) fn dock_width(self) -> f32 {
        if self == Self::Docked {
            DOCK_WIDTH
        } else {
            0.
        }
    }
}

impl LocalGui {
    pub(in crate::workspace) fn notification_button(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        #[cfg(any(target_os = "macos", windows))]
        let updates_available = self.notifications.updates_available;
        #[cfg(not(any(target_os = "macos", windows)))]
        let updates_available = false;
        if !self.notifications.connected() && !cfg!(any(target_os = "macos", windows)) {
            return None;
        }
        let focus = self
            .notifications
            .button_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let count = self.notifications.badge_count();
        let mut label: String = if count == 0 {
            "Notifications".into()
        } else {
            format!("Notifications, {count} pending or unread")
        };
        if updates_available {
            label.push_str(", updates available");
        }
        Some(
            browser::icon_button("workspace-notifications", IconName::Bell, "Notifications")
                .track_focus(&focus)
                .accessibility_label(label)
                .when(self.notifications.open, |button| {
                    button.bg(rgb(theme().selected))
                })
                .when(updates_available, |button| {
                    button.child(
                        div()
                            .id("workspace-update-available")
                            .debug_selector(|| "workspace-update-available".into())
                            .size(px(7.))
                            .rounded_full()
                            .bg(rgb(theme().info)),
                    )
                })
                .when(count > 0, |button| {
                    button.child(
                        div()
                            .id("workspace-notification-count")
                            .debug_selector(|| "workspace-notification-count".into())
                            .min_w(px(18.))
                            .px_1()
                            .rounded_full()
                            .bg(rgb(theme().primary))
                            .text_color(rgb(theme().on_primary))
                            .text_xs()
                            .text_center()
                            .child(count.to_string()),
                    )
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.notifications.open {
                        this.close_notifications(window, cx);
                    } else {
                        this.notifications.open = true;
                        cx.notify();
                    }
                }))
                .into_any_element(),
        )
    }

    pub(in crate::workspace) fn notification_center(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.notifications.open {
            return None;
        }
        let focus = self
            .notifications
            .panel_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let placement = self.notifications.placement;
        let mut groups = [Vec::new(), Vec::new(), Vec::new()];
        let mut events: Vec<_> = self.notifications.history.iter().collect();
        events.sort_by_key(|(_, event)| std::cmp::Reverse(event.unix_seconds));
        for (source, event) in events {
            let pending = self.notifications.is_pending(source, &event.id);
            let group = match (source, pending) {
                (Destination::Session(_), true) => 0,
                (Destination::Chat(_), true) => 1,
                _ => 2,
            };
            groups[group].push(self.notification_row(source, event, pending, cx));
        }
        let content = ["Response needed", "New replies", "Recent"]
            .into_iter()
            .zip(groups)
            .filter(|(_, rows)| !rows.is_empty())
            .map(|(label, rows)| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(rgb(theme().muted))
                            .child(label),
                    )
                    .children(rows)
            });

        Some(
            div()
                .id("workspace-notification-center")
                .debug_selector(|| "workspace-notification-center".into())
                .track_focus(&focus)
                .flex_none()
                .min_h_0()
                .h_full()
                .when(placement == Placement::Full, |panel| panel.w_full())
                .when(placement != Placement::Full, |panel| {
                    panel
                        .w(px(DOCK_WIDTH))
                        .border_l_1()
                        .border_color(rgb(theme().border))
                })
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .bg(rgb(theme().surface))
                .occlude()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .px_2()
                        .flex_none()
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Notifications"),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    session_tree::action_button(
                                        "notification-settings",
                                        "Settings",
                                        self.notifications.settings_open,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.notifications.settings_open =
                                                !this.notifications.settings_open;
                                            #[cfg(target_os = "macos")]
                                            if this.notifications.settings_open {
                                                use crate::platform::notifications::macos::Action;
                                                this.macos_notification_action(Action::Check, cx);
                                            }
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    browser::icon_button(
                                        "workspace-notifications-close",
                                        IconName::Close,
                                        "Close notifications",
                                    )
                                    .when(self.platform.mobile, |button| {
                                        button.min_w(px(44.)).min_h(px(44.))
                                    })
                                    .on_click(cx.listener(
                                        |this, _, window, cx| this.close_notifications(window, cx),
                                    )),
                                ),
                        ),
                )
                .children(self.notification_updates())
                .when(self.notifications.settings_open, |panel| {
                    panel.child(self.notification_settings(cx))
                })
                .child(
                    div()
                        .id("workspace-notification-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .when(self.notifications.history.is_empty(), |list| {
                            list.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .text_sm()
                                    .text_color(rgb(theme().muted))
                                    .child("No notifications"),
                            )
                        })
                        .children(content),
                )
                .into_any_element(),
        )
    }

    fn notification_updates(&self) -> Option<AnyElement> {
        #[cfg(any(target_os = "macos", windows))]
        {
            let available = self.notifications.updates_available;
            let label = if available {
                "Updates available"
            } else {
                "View updates"
            };
            Some(
                div()
                    .flex()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(theme().divider))
                    .child(
                        session_tree::action_button("desktop-updates", label, false)
                            .when(available, |button| button.text_color(rgb(theme().info)))
                            .on_click(|_, _, _| crate::platform::tray::open_updates()),
                    )
                    .into_any_element(),
            )
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        None
    }

    fn notification_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::platform::notifications as host;
        use crate::workspace::session_tree::action_button;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(self.system_notification_actions(cx))
                    .child(
                        action_button(
                            "toggle-reply-sound",
                            if host::reply_sound() {
                                "Reply sound on"
                            } else {
                                "Reply sound off"
                            },
                            host::reply_sound(),
                        )
                        .on_click(cx.listener(|_, _, _, cx| {
                            host::toggle_reply_sound();
                            cx.notify();
                        })),
                    ),
            )
            .when_some(self.system_notification_status(), |panel, status| {
                panel.child(div().text_xs().text_color(rgb(theme().muted)).child(status))
            })
    }

    #[cfg(not(target_os = "macos"))]
    fn system_notification_status(&self) -> Option<&'static str> {
        None
    }

    #[cfg(not(target_os = "macos"))]
    fn system_notification_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use session_tree::action_button;
        vec![
            action_button(
                "enable-system-notifications",
                "Enable system notifications",
                false,
            )
            .on_click(cx.listener(|this, _, _, _| this.platform.enable_notifications()))
            .into_any_element(),
            action_button("test-system-notification", "Test notification", false)
                .on_click(cx.listener(|this, _, _, _| this.platform.test_notification()))
                .into_any_element(),
        ]
    }

    #[cfg(target_os = "macos")]
    fn system_notification_status(&self) -> Option<&'static str> {
        if self.notifications.macos_check_running {
            return Some("Checking macOS notifications…");
        }
        self.notifications.macos_status.map(|status| status.label())
    }

    #[cfg(target_os = "macos")]
    fn system_notification_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::platform::notifications::macos::{self, Action, Status};
        use session_tree::action_button;

        let status = self.notifications.macos_status;
        if status == Some(Status::NotBundled) {
            return Vec::new();
        }
        let busy = self.notifications.macos_check_running;
        let mut actions = Vec::new();
        if status == Some(Status::AskPermission) {
            actions.push(
                action_button(
                    "enable-system-notifications",
                    "Enable system notifications",
                    false,
                )
                .disabled(busy)
                .on_click(
                    cx.listener(|this, _, _, cx| {
                        this.macos_notification_action(Action::Enable, cx)
                    }),
                )
                .into_any_element(),
            );
        }
        actions.push(
            action_button("test-system-notification", "Test notification", false)
                .disabled(busy)
                .on_click(
                    cx.listener(|this, _, _, cx| this.macos_notification_action(Action::Test, cx)),
                )
                .into_any_element(),
        );
        actions.push(
            action_button(
                "open-system-notification-settings",
                "Open System Settings",
                false,
            )
            .disabled(busy)
            .on_click(cx.listener(|this, _, _, cx| {
                if !macos::open_settings() {
                    this.notifications.macos_status = Some(Status::SettingsFailed);
                    cx.notify();
                }
            }))
            .into_any_element(),
        );
        actions
    }

    #[cfg(target_os = "macos")]
    fn macos_notification_action(
        &mut self,
        action: crate::platform::notifications::macos::Action,
        cx: &mut Context<Self>,
    ) {
        use crate::platform::notifications::macos::{self, Status};

        if self.notifications.macos_check_running {
            return;
        }
        self.notifications.macos_check_running = true;
        cx.notify();
        let result = macos::run(action);
        cx.spawn(async move |view, cx| {
            let status = result.recv().await.unwrap_or(Status::Failed);
            let _ = view.update(cx, |view, cx| {
                view.notifications.macos_status = Some(status);
                view.notifications.macos_check_running = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn notification_row(
        &self,
        source: &Destination,
        event: &Event,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (detail, preview) = match (source, &event.kind) {
            (
                Destination::Session(node),
                Kind::SessionAttention { session, .. } | Kind::AutoReviewDenied { session, .. },
            ) => (
                format!(
                    "{} / {}",
                    self.notification_node(node.as_deref()),
                    session_tree::display_label(session)
                ),
                None,
            ),
            (
                Destination::Chat(source),
                Kind::ChatReply {
                    subject, preview, ..
                },
            ) => {
                let node = self.notification_node(Some(source.destination()));
                let detail = if subject.is_empty() {
                    node
                } else {
                    format!("{node} / {subject}")
                };
                (detail, (!preview.is_empty()).then_some(preview))
            }
            _ => (String::new(), None),
        };
        let event_id = source.view_id(&event.id).into_owned();
        let unread = self.notifications.unread_notices.contains(&event_id);
        let can_open = pending
            || matches!(
                event.kind,
                Kind::ChatReply { .. } | Kind::AutoReviewDenied { .. }
            );
        let open_id = event_id.clone();
        let heading = div()
            .id(gpui::SharedString::from(format!(
                "workspace-event-{}",
                event_id
            )))
            .debug_selector({
                let id = event_id.clone();
                move || format!("workspace-event-{id}")
            })
            .min_w_0()
            .flex_1()
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .child(match (&event.kind, pending) {
                        (Kind::SessionAttention { .. }, false) => "Response request closed".into(),
                        _ => title(&event.kind),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .truncate()
                    .text_color(rgb(theme().muted))
                    .child(detail),
            )
            .when_some(preview, |row, preview| {
                row.child(div().mt_1().text_sm().line_clamp(3).child(preview.clone()))
            })
            .when(can_open, |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(rgb(theme().selected)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_notification(&open_id, window, cx);
                    }))
            });
        let draft = self
            .notifications
            .reply_open
            .as_deref()
            .filter(|id| *id == event_id)
            .and_then(|id| self.notifications.replies.get(id));
        let can_reply = self.notifications.can_reply(source, event);
        let has_draft = self.notifications.replies.contains_key(&event_id);
        div()
            .id(gpui::SharedString::from(format!(
                "notification-row-{event_id}"
            )))
            .min_h(px(44.))
            .px_3()
            .py_2()
            .rounded_sm()
            .when(pending || unread, |row| row.bg(rgb(theme().selected)))
            .child(div().flex().items_center().gap_2().child(heading).when(
                (can_reply || has_draft) && draft.is_none(),
                |row| {
                    row.child(
                        browser::icon_button(
                            "reply-to-notification",
                            IconName::Reply,
                            "Reply to session",
                        )
                        .debug_selector({
                            let id = event_id.clone();
                            move || format!("reply-{id}")
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.begin_notification_reply(&event_id, window, cx);
                            },
                        )),
                    )
                },
            ))
            .when_some(draft, |row, draft| {
                row.child(self.notification_reply_composer(draft, can_reply, cx))
            })
    }

    fn notification_reply_composer(
        &self,
        draft: &super::reply::Reply,
        can_reply: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use gpui_kit::base::input::{Enter, Escape};

        let submit_on_enter = draft.editor.submit_on_enter();
        let editor = draft.editor.state.clone();
        let status = draft.notice.or_else(|| {
            (!can_reply).then_some("That question is no longer waiting · draft retained")
        });
        div()
            .id("notification-reply-composer")
            .debug_selector(|| "notification-reply-composer".into())
            .flex()
            .flex_col()
            .gap_1()
            .pt_2()
            .capture_action(cx.listener(move |gui, action: &Enter, _, cx| {
                if crate::widgets::editing::consume_enter_during_composition(&editor, cx) {
                    return;
                }
                if submit_on_enter && !action.shift && !action.secondary {
                    gui.send_notification_reply(cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|gui, _: &Escape, window, cx| {
                if gui
                    .notifications
                    .reply_open
                    .as_ref()
                    .and_then(|id| gui.notifications.replies.get(id))
                    .is_some_and(|draft| !draft.editor.is_composing(cx))
                {
                    gui.dismiss_notification_reply(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .items_end()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(crate::widgets::editing::text_area(
                                &draft.editor.state,
                                !submit_on_enter,
                            )),
                    )
                    .child(
                        browser::icon_button(
                            "send-notification-reply",
                            IconName::ArrowUp,
                            "Send reply to terminal",
                        )
                        .debug_selector(|| "send-notification-reply".into())
                        .disabled(!can_reply || !draft.can_send(cx))
                        .on_click(cx.listener(|gui, _, _, cx| {
                            gui.send_notification_reply(cx);
                        })),
                    )
                    .child(
                        browser::icon_button(
                            "hide-notification-reply",
                            IconName::Close,
                            "Hide reply",
                        )
                        .on_click(cx.listener(|gui, _, window, cx| {
                            gui.dismiss_notification_reply(window, cx);
                        })),
                    ),
            )
            .when_some(status, |composer, status| {
                composer.child(div().text_xs().text_color(rgb(theme().muted)).child(status))
            })
    }

    pub(in crate::workspace) fn notification_back_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.notifications.previous.as_ref()?;
        Some(
            session_tree::action_button("return-after-notification", "‹ Previous", false)
                .accessibility_label("Return to previous workspace view")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.restore_notification_workspace(window, cx);
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
#[gpui::test]
fn notification_sidebar_docks_next_to_an_open_document_and_adapts_to_width(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = LocalGui::new();
        gui.notifications.connect(super::Connection::Local);
        let focus = cx.focus_handle();
        gui.documents = Some(cx.new(|cx| {
            let mut docs = browser::Browser::local(None, focus, cx);
            docs.seed_test_document(window, cx);
            docs
        }));
        gui
    });
    let click = |cx: &mut gpui::VisualTestContext, id| {
        let bounds = cx.debug_bounds(id).unwrap();
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    };

    cx.simulate_resize(gpui::size(px(1440.), px(720.)));
    let document = cx.debug_bounds("browser-document-body").unwrap();
    assert!(cx.debug_bounds("workspace-notification-center").is_none());
    assert!(cx.debug_bounds("desktop-updates").is_none());
    click(cx, "workspace-notifications");

    let dock = cx.debug_bounds("workspace-notification-center").unwrap();
    assert_eq!(dock.right(), px(1440.));
    assert_eq!(dock.size.height, px(720.));
    let resized = cx.debug_bounds("browser-document-body").unwrap();
    assert_eq!(resized.right(), dock.left());
    assert_eq!(document.size.width - resized.size.width, dock.size.width);
    assert!(cx.debug_bounds("workspace-notification-overlay").is_none());
    #[cfg(any(target_os = "macos", windows))]
    {
        assert!(dock.contains(&cx.debug_bounds("desktop-updates").unwrap().center()));
        view.update_in(cx, |gui, _, cx| {
            gui.notifications.updates_available = true;
            cx.notify();
        });
        assert!(cx.debug_bounds("workspace-update-available").is_some());
        assert!(cx.debug_bounds("workspace-notification-count").is_none());
    }
    click(cx, "workspace-notifications");
    assert_eq!(cx.debug_bounds("browser-document-body").unwrap(), document);
    assert!(cx.debug_bounds("workspace-notification-center").is_none());
    #[cfg(any(target_os = "macos", windows))]
    assert!(cx.debug_bounds("workspace-update-available").is_some());

    click(cx, "workspace-notifications");
    cx.simulate_resize(gpui::size(px(920.), px(660.)));
    assert!(cx.debug_bounds("workspace-notification-overlay").is_some());
    let panel = cx.debug_bounds("workspace-notification-center").unwrap();
    assert_eq!(panel.right(), px(920.));
    assert!(panel.left() > px(0.));
    cx.simulate_resize(gpui::size(px(414.), px(680.)));
    let panel = cx.debug_bounds("workspace-notification-center").unwrap();
    assert_eq!(panel.size.width, px(414.));
    assert_eq!(panel.size.height, px(680.));
    view.update_in(cx, |gui, window, cx| {
        assert!(gui.navigate_back(window, cx));
        assert!(!gui.notifications.open);
        assert!(gui.documents.as_ref().unwrap().read(cx).showing_document());
    });
    assert!(cx.debug_bounds("workspace-notification-center").is_none());
}

#[cfg(all(test, target_os = "macos"))]
#[gpui::test]
fn notification_settings_report_an_unbundled_browser(cx: &mut gpui::TestAppContext) {
    use crate::platform::notifications::macos::Status;

    let (view, cx) = cx.add_window_view(|_, _| {
        let mut workspace = LocalGui::new();
        workspace.notifications.open = true;
        workspace
    });
    let settings = cx.debug_bounds("notification-settings").unwrap();
    cx.simulate_click(settings.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    view.read_with(cx, |gui, _| {
        assert!(gui.notifications.macos_status == Some(Status::NotBundled));
        assert!(!gui.notifications.macos_check_running);
    });
    assert!(cx.debug_bounds("test-system-notification").is_none());
}
