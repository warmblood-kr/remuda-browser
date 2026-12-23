//! Inline replies use the same strict, instance-bound input as the terminal composer.

use super::{AttentionReason, Destination, Event, Kind, LocalGui, Notifications};
use crate::terminal::{connection::WorkspaceTerminal, line_input::LineInput, live_session};
use crate::workspace::session::Selection;
use gpui::{App, Context, Window};
use remuda_core::session::identity::SelectedSession;
use remuda_core::workspace::line_submission::{LineOutcome, LineSubmission};
use std::time::Duration;

pub(super) struct Reply {
    pub(super) editor: LineInput,
    pub(super) notice: Option<&'static str>,
    target: Selection,
    transport: Option<live_session::LiveSession>,
    submission: LineSubmission,
}

impl Reply {
    pub(super) fn pending(&self) -> bool {
        self.submission.is_pending()
    }

    pub(super) fn can_send(&self, cx: &App) -> bool {
        !self.submission.is_pending() && !self.editor.state.read(cx).value().trim().is_empty()
    }

    fn submit(&mut self, transport: live_session::LiveSession, bytes: Vec<u8>) {
        self.notice = Some(match transport.submit_line(&bytes) {
            live_session::Submit::Queued => {
                self.submission.queued(bytes);
                self.transport = Some(transport);
                "Sending reply…"
            }
            _ => "Reply could not be sent · draft retained",
        });
    }

    fn tick(&mut self, window: &mut Window, cx: &mut App) -> Option<LineOutcome> {
        let outcome = match self.transport.as_ref()?.poll()? {
            live_session::Event::Applied => LineOutcome::Written,
            live_session::Event::LineRejected(reason) => LineOutcome::Refused(reason),
            _ => LineOutcome::Unconfirmed,
        };
        self.transport = None;
        if let Some(bytes) = self.submission.settle(outcome) {
            self.editor.acknowledge(&bytes, window, cx);
        }
        self.notice = outcome.failure_notice().or(Some("Reply sent to terminal"));
        Some(outcome)
    }
}

impl Notifications {
    pub(super) fn can_reply(&self, source: &Destination, event: &Event) -> bool {
        matches!(source, Destination::Session(_))
            && match event.kind {
                Kind::AutoReviewDenied { .. } => true,
                Kind::SessionAttention {
                    reason: AttentionReason::Question,
                    ..
                } => self.is_pending(source, &event.id),
                _ => false,
            }
    }
}

impl LocalGui {
    pub(super) fn begin_notification_reply(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((source @ Destination::Session(node), event)) = self
            .notifications
            .history
            .iter()
            .find(|(source, event)| source.view_id(&event.id) == id)
        else {
            return false;
        };
        if !self.notifications.can_reply(source, event)
            && !self.notifications.replies.contains_key(id)
        {
            return false;
        }
        let (session, instance) = match &event.kind {
            Kind::SessionAttention {
                session,
                instance_id,
                ..
            }
            | Kind::AutoReviewDenied {
                session,
                instance_id,
            } => (session, instance_id),
            _ => return false,
        };
        let peer = node
            .clone()
            .filter(|node| self.catalog_state.primary_fingerprint.as_ref() != Some(node));
        let Some(target) =
            self.catalog_state
                .bind_selection(peer, session.clone(), instance.clone())
        else {
            return false;
        };
        let draft = self
            .notifications
            .replies
            .entry(id.to_owned())
            .or_insert_with(|| Reply {
                editor: LineInput::with_history(
                    self.line_history.entry(target.clone()).or_default().clone(),
                    self.platform.composer,
                    window,
                    cx,
                ),
                notice: None,
                target,
                transport: None,
                submission: Default::default(),
            });
        self.notifications.open = true;
        self.notifications.reply_open = Some(id.to_owned());
        draft.editor.focus(window, cx);
        let target = draft.target.clone();
        self.refresh_stale_reply_target(&target);
        self.platform.request_keyboard(window);
        cx.notify();
        true
    }

    pub(in crate::workspace) fn dismiss_notification_reply(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.notifications.reply_open.take().is_none() {
            return false;
        }
        window.dismiss_virtual_keyboard();
        cx.notify();
        true
    }

    pub(super) fn send_notification_reply(&mut self, cx: &mut Context<Self>) {
        self.send_notification_reply_via(cx, |terminal, target| terminal.input(target, true));
    }

    fn send_notification_reply_via(
        &mut self,
        cx: &mut Context<Self>,
        input: impl FnOnce(&WorkspaceTerminal, &Selection) -> std::io::Result<live_session::LiveSession>,
    ) {
        let Some(id) = self.notifications.reply_open.as_ref() else {
            return;
        };
        let Some(draft) = self.notifications.replies.get(id) else {
            return;
        };
        if !draft.can_send(cx) || draft.editor.is_composing(cx) {
            return;
        }

        let target = draft.target.clone();
        let bytes = self.notification_reply_bytes(id, draft, cx);
        let draft = self
            .notifications
            .replies
            .get_mut(id)
            .expect("active reply");
        match bytes {
            Ok(bytes) => match input(&self.terminal, &draft.target) {
                Ok(transport) => draft.submit(transport, bytes),
                Err(_) => draft.notice = Some("Could not connect to session · draft retained"),
            },
            Err(notice) => draft.notice = Some(notice),
        }
        self.refresh_stale_reply_target(&target);
        cx.notify();
    }

    fn refresh_stale_reply_target(&mut self, target: &Selection) {
        if !matches!(self.selection_state(target), SelectedSession::Stale) {
            return;
        }
        match self.catalog_state.tree_peer(target) {
            Some(peer) => self.refresh_peer(peer.to_owned()),
            None => self.refresh(),
        }
    }

    fn notification_reply_bytes(
        &self,
        id: &str,
        draft: &Reply,
        cx: &App,
    ) -> Result<Vec<u8>, &'static str> {
        let (source, event) = self
            .notifications
            .history
            .iter()
            .find(|(source, event)| source.view_id(&event.id) == id)
            .ok_or("Notification expired · draft retained")?;
        if !self.notifications.can_reply(source, event) {
            return Err("That question is no longer waiting · draft retained");
        }
        if let (Destination::Session(node), Kind::SessionAttention { .. }) = (source, &event.kind) {
            if !self
                .notifications
                .attention
                .is_fresh(node, std::time::Instant::now())
            {
                return Err("Could not confirm the question · draft retained");
            }
        }
        if !self.selection_current(&draft.target) {
            return Err("Session unavailable or replaced · draft retained");
        }
        if (self.selection.as_ref() == Some(&draft.target) && self.line_submission.is_pending())
            || self
                .notifications
                .replies
                .values()
                .any(|reply| reply.target == draft.target && reply.pending())
        {
            return Err("Previous line pending · draft retained");
        }
        draft.editor.bytes(cx)
    }

    pub(in crate::workspace) fn tick_notification_replies(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut changed = false;
        for (id, draft) in &mut self.notifications.replies {
            if let Some(result) = draft.tick(window, cx) {
                if result == LineOutcome::Written {
                    self.notifications.unread_notices.remove(id);
                }
                changed = true;
            }
        }
        changed
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::terminal::input_worker::InputHelper;
    use crate::workspace::session::Session;
    use gpui::EntityInputHandler;
    use remuda_core::protocol::{Request, Response};
    use remuda_core::workspace::events::Page;
    use std::{io, sync::mpsc, time::Instant};

    fn row(name: &str, instance: &str) -> Session {
        Session {
            recovery_id: None,
            name: name.into(),
            instance_id: Some(instance.into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        }
    }

    fn denied() -> Event {
        Event {
            id: "denial".into(),
            unix_seconds: 1,
            kind: Kind::AutoReviewDenied {
                session: "recipient".into(),
                instance_id: "original".into(),
            },
        }
    }

    struct TerminalReceipt {
        requests: mpsc::Sender<Request>,
        response: Option<Response>,
    }

    impl remuda_client_core::input::InputTransport for TerminalReceipt {
        fn send(&mut self, request: &Request) -> io::Result<Response> {
            self.requests.send(request.clone()).unwrap();
            Ok(self.response.take().expect("one write per explicit reply"))
        }
    }

    #[gpui::test]
    fn inline_reply_keeps_the_workspace_and_uses_the_alerts_terminal(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state
                .sessions
                .replace(vec![row("current", "other"), row("recipient", "original")]);
            gui.selection =
                gui.catalog_state
                    .bind_selection(None, "current".into(), "other".into());
            let editor =
                LineInput::with_history(Default::default(), gui.platform.composer, window, cx);
            assert!(editor.insert("Our existing draft", window, cx));
            gui.line_input = Some(editor);
            gui.notifications.reconcile_waits(
                None,
                Page {
                    notices: vec![denied()],
                    ..Page::default()
                },
                gui.platform,
            );
            gui.notifications.open = true;
            gui
        });
        let button = cx.debug_bounds("reply-denial").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("notification-reply-composer").is_some());
        assert!(cx.debug_bounds("send-notification-reply").is_some());
        view.update_in(cx, |gui, window, cx| {
            gui.notifications.replies["denial"]
                .editor
                .state
                .update(cx, |editor, cx| {
                    editor.replace_and_mark_text_in_range(None, "한", Some(1..1), window, cx);
                });
        });
        cx.simulate_keystrokes("enter shift-enter");
        view.update_in(cx, |gui, window, cx| {
            let draft = &gui.notifications.replies["denial"];
            assert_eq!(draft.editor.bytes(cx).unwrap(), "한\r".as_bytes());
            draft.editor.state.update(cx, |editor, cx| {
                assert!(editor.is_composing());
                editor.unmark_text(window, cx);
                editor.set_value("", window, cx);
            });
        });

        view.update_in(cx, |gui, window, cx| {
            let body = "PR #113 머지 승인합니다.";
            let draft = gui.notifications.replies.get("denial").unwrap();
            assert!(draft.editor.insert(body, window, cx));
            assert!(gui.navigate_back(window, cx));
            assert!(gui.notifications.open && gui.notifications.reply_open.is_none());
            assert!(gui.begin_notification_reply("denial", window, cx));
            assert_eq!(
                gui.notifications.replies["denial"]
                    .editor
                    .bytes(cx)
                    .unwrap(),
                format!("{body}\r").as_bytes()
            );
            for (response, confirmed) in [
                (Response::Uncertain, false),
                (Response::Ack { duplicate: false }, true),
            ] {
                let (requests, received) = mpsc::channel();
                gui.send_notification_reply_via(cx, |_, target| {
                    assert_eq!(target.name, "recipient");
                    assert_eq!(target.instance, "original");
                    let helper = InputHelper::with_input_transport(
                        TerminalReceipt {
                            requests,
                            response: Some(response),
                        },
                        Default::default(),
                        target.name.clone(),
                        target.instance.clone(),
                        true,
                    )?;
                    Ok(live_session::LiveSession::from_input_helper(helper))
                });
                let deadline = Instant::now() + Duration::from_secs(3);
                while !gui.tick_notification_replies(window, cx) {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }

                assert!(matches!(
                    received.try_iter().collect::<Vec<_>>().as_slice(),
                    [Request::RemoteInputLine { name, instance_id, bytes, .. }]
                        if name == "recipient" && instance_id == "original"
                            && bytes == format!("{body}\r").as_bytes()
                ));
                let draft = gui.notifications.replies.get("denial").unwrap();
                if confirmed {
                    assert_eq!(draft.notice, Some("Reply sent to terminal"));
                    assert_eq!(draft.editor.bytes(cx).unwrap(), b"\r");
                } else {
                    assert!(draft.notice.unwrap().contains("unconfirmed"));
                    assert_eq!(
                        draft.editor.bytes(cx).unwrap(),
                        format!("{body}\r").as_bytes()
                    );
                }
                assert!(gui.notifications.open);
                assert_eq!(gui.selection.as_ref().unwrap().name, "current");
                assert_eq!(
                    gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                    b"Our existing draft\r"
                );
            }
        });
    }

    #[gpui::test]
    fn reply_to_a_closed_question_or_replaced_session_keeps_the_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state
                .sessions
                .replace(vec![row("recipient", "original")]);
            let question = Event {
                id: "question".into(),
                unix_seconds: 1,
                kind: Kind::SessionAttention {
                    session: "recipient".into(),
                    instance_id: "original".into(),
                    reason: AttentionReason::Question,
                },
            };
            gui.notifications.reconcile_waits(
                None,
                Page {
                    active: vec![question.clone()],
                    recent: vec![question],
                    ..Page::default()
                },
                gui.platform,
            );
            assert!(gui.begin_notification_reply("question", window, cx));
            let text = "Use the default setting.";
            assert!(gui.notifications.replies["question"]
                .editor
                .insert(text, window, cx));
            assert_eq!(
                gui.notification_reply_bytes(
                    "question",
                    &gui.notifications.replies["question"],
                    cx
                )
                .unwrap(),
                format!("{text}\r").as_bytes()
            );

            gui.notifications.reconcile_waits(
                None,
                Page {
                    notices: vec![denied()],
                    ..Page::default()
                },
                gui.platform,
            );
            gui.send_notification_reply_via(cx, |_, _| panic!("closed question cannot be sent"));
            assert_eq!(
                gui.notifications.replies["question"]
                    .editor
                    .bytes(cx)
                    .unwrap(),
                format!("{text}\r").as_bytes()
            );
            assert!(gui.notifications.replies["question"]
                .notice
                .unwrap()
                .contains("no longer waiting"));

            assert!(gui.begin_notification_reply("denial", window, cx));
            assert!(gui.notifications.replies["denial"]
                .editor
                .insert(text, window, cx));
            gui.catalog_state
                .sessions
                .replace(vec![row("recipient", "new-instance")]);
            gui.send_notification_reply_via(cx, |_, _| {
                panic!("replacement session cannot receive the reply")
            });
            assert!(gui.notifications.replies["denial"]
                .notice
                .unwrap()
                .contains("replaced"));
            gui
        });
        assert!(cx.debug_bounds("notification-reply-composer").is_some());
    }
}
