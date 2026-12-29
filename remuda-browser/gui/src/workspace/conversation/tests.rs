use super::*;
use crate::terminal::line_input::LineInput;
use crate::workspace::Session;
use gpui::{px, EntityInputHandler, Focusable, Modifiers, TestAppContext, VisualTestContext};
use remuda_core::{
    protocol::{Request as DaemonRequest, Response},
    workspace::inbox::InboxOp,
};
use serde_json::json;
use std::{io, sync::Mutex};

struct Fixture {
    requests: Arc<Mutex<Vec<InboxOp>>>,
    message: serde_json::Value,
}

impl Inbox for Fixture {
    fn supports(&self, selection: &Selection) -> bool {
        selection.peer.is_none()
    }

    fn request(&self, request: InboxOp) -> io::Result<Response> {
        self.requests.lock().unwrap().push(request.clone());
        let response = match request {
            InboxOp::List { .. } | InboxOp::Archive { .. } | InboxOp::History { .. } => {
                json!({ "messages": [self.message.clone()] })
            }
            InboxOp::Open { .. } => {
                let mut message = self.message.clone();
                message["is_read"] = json!(true);
                message
            }
            InboxOp::ReplyEvents { .. } => json!({ "events": [], "after_seq": 0 }),
            InboxOp::Reply { .. } => return Ok(Response::Uncertain),
            InboxOp::ButlerTaskResult { .. } => panic!("unexpected tunnel result lookup"),
            InboxOp::ScheduledMail { .. } => panic!("unexpected schedule request"),
            InboxOp::SessionInbox { .. } => panic!("unexpected session inbox request"),
            InboxOp::DirectReply { .. }
            | InboxOp::GuardedGroupReply { .. }
            | InboxOp::GuardedThreadRemove { .. }
            | InboxOp::ScopedForward { .. }
            | InboxOp::ScopedCompose { .. } => {
                panic!("unexpected guarded inbox request")
            }
            InboxOp::ThreadRoster { .. }
            | InboxOp::ThreadSend { .. }
            | InboxOp::ThreadAdmit { .. }
            | InboxOp::ThreadRemove { .. } => {
                panic!("unexpected managed thread request")
            }
            InboxOp::Send { .. }
            | InboxOp::SendMany { .. }
            | InboxOp::ReplyAll { .. }
            | InboxOp::ReplyMany { .. }
            | InboxOp::Forward { .. } => json!({ "message_id": "sent" }),
        };
        Ok(Response::Value(response.to_string()))
    }
}

fn gui_for(window: &mut Window, cx: &mut Context<LocalGui>, row: Session) -> LocalGui {
    let mut gui = LocalGui::new();
    gui.catalog_state.sessions.replace(vec![row.clone()]);
    gui.preview_refresh.select(&Selection {
        peer: None,
        name: "unused".into(),
        instance: "unused".into(),
    });
    gui.preview_refresh.start_now().unwrap();
    gui.preview_refresh.invalidate();
    gui.select_session(None, row);
    let editor = LineInput::with_history(Default::default(), gui.platform.composer, window, cx);
    editor.insert("terminal draft", window, cx);
    gui.line_input = Some(editor);
    gui
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let button = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(button.center(), Modifiers::none());
}

fn state(gui: &LocalGui) -> &Conversation {
    gui.conversation_state().unwrap()
}

fn wait_for(
    view: &Entity<LocalGui>,
    cx: &mut VisualTestContext,
    ready: impl Fn(&LocalGui) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if view.read_with(cx, |gui, _| ready(gui)) {
            return;
        }
        assert!(Instant::now() < deadline, "conversation action timed out");
        std::thread::sleep(Duration::from_millis(10));
        view.update_in(cx, |gui, window, cx| {
            gui.tick_conversation(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
    }
}

fn set_draft(view: &Entity<LocalGui>, cx: &mut VisualTestContext, value: &str) {
    view.update_in(cx, |gui, window, cx| {
        state(gui)
            .editor
            .update(cx, |editor, cx| editor.set_value(value, window, cx));
        cx.notify();
    });
}

fn open_test_document(view: &Entity<LocalGui>, cx: &mut VisualTestContext) {
    view.update_in(cx, |gui, window, cx| {
        let focus = gui
            .live_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        gui.documents = Some(cx.new(|cx| {
            let mut browser = crate::document::browser::Browser::local(None, focus, cx);
            browser.seed_test_document(window, cx);
            browser
        }));
        cx.notify();
    });
}

#[gpui::test]
fn session_open_policy_routes_sidebar_click_and_enter(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let policy = directory.path().join("open.lua");
    std::fs::write(&policy, "return 'session.open_chat'").unwrap();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("test-instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Default::default(),
            message: json!({}),
        });
        gui.session_open_policy =
            remuda_workspace_policy::Policy::new(Some(policy.clone()));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(620.)));

    for (source, expected) in
        include!("../../../tests/pinned-node/session_open_cases.inc")
    {
        std::fs::write(&policy, source).unwrap();
        click(cx, "session-0");
        assert_eq!(
            cx.debug_bounds("conversation-pane").is_some(),
            expected,
            "{source}"
        );
        assert_eq!(
            cx.debug_bounds("line-composer").is_none(),
            expected,
            "{source}"
        );
    }
    std::fs::write(
        &policy,
        "if event.was_chat then return 'session.restore_mode' end",
    )
    .unwrap();
    click(cx, "session-0");
    assert!(cx.debug_bounds("conversation-pane").is_some());
    assert!(cx.debug_bounds("line-composer").is_none());

    std::fs::write(&policy, "return 'default'").unwrap();
    view.update_in(cx, |gui, window, cx| {
        gui.tree_focus.as_ref().unwrap().focus(window, cx);
    });
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("conversation-pane").is_none());
    assert!(cx.debug_bounds("line-composer").is_some());

    click(cx, "node-local");
    click(cx, "node-detail-session-0");
    assert!(cx.debug_bounds("conversation-pane").is_none());

    std::fs::write(&policy, "return 'session.open_chat'").unwrap();
    click(cx, "node-local");
    click(cx, "node-detail-session-0");
    assert!(cx.debug_bounds("conversation-pane").is_some());

    std::fs::write(
        &policy,
        "if event.kind=='alert.open' and not event.remote then return 'alert.chat' end",
    )
    .unwrap();
    view.update_in(cx, |gui, window, cx| {
        gui.alert_policy =
            remuda_workspace_policy::Policy::new(Some(policy.clone()));
        gui.select_conversation(false, window, cx);
        assert!(gui.open_session_alert(None, "agent", "test-instance", window, cx));
        assert!(gui.showing_conversation(window));
        assert!(gui.restore_notification_workspace(window, cx));
        assert!(!gui.showing_conversation(window));
    });
    std::fs::write(&policy, "return 'session.open_chat'").unwrap();
    view.update(cx, |gui, cx| {
        gui.conversation = WorkspaceConversation::unavailable();
        cx.notify();
    });
    click(cx, "session-0");
    assert!(cx.debug_bounds("conversation-pane").is_none());
    assert!(cx.debug_bounds("line-composer").is_some());
}

#[gpui::test]
fn send_stays_available_during_a_background_history_refresh(cx: &mut TestAppContext) {
    struct SlowInbox {
        history_started: Sender<()>,
        finish_history: Mutex<Receiver<serde_json::Value>>,
        send_started: Sender<String>,
        finish_send: Mutex<Receiver<()>>,
    }

    impl Inbox for SlowInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, request: InboxOp) -> io::Result<Response> {
            let response = match request {
                InboxOp::History {
                    after_seq: None, ..
                } => {
                    json!({"messages": [], "newest_seq": 10})
                }
                InboxOp::History {
                    after_seq: Some(10),
                    ..
                } => {
                    self.history_started.send(()).unwrap();
                    self.finish_history
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(io::Error::other)?
                }
                InboxOp::Send { text, .. } => {
                    self.send_started.send(text).unwrap();
                    self.finish_send
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                    json!({"message_id": "sent"})
                }
                _ => panic!("unexpected conversation request"),
            };
            Ok(Response::Value(response.to_string()))
        }
    }

    let (history_started, history_started_rx) = mpsc::channel();
    let (finish_history, finish_history_rx) = mpsc::channel();
    let (send_started, send_started_rx) = mpsc::channel();
    let (finish_send, finish_send_rx) = mpsc::channel();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("test-instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(SlowInbox {
            history_started,
            finish_history: Mutex::new(finish_history_rx),
            send_started,
            finish_send: Mutex::new(finish_send_rx),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(620.)));
    view.update_in(cx, |gui, window, cx| {
        gui.select_conversation(true, window, cx)
    });
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    set_draft(&view, cx, "Send while reading history");
    view.update_in(cx, |gui, window, cx| {
        gui.conversation_state_mut().unwrap().timeline.next_refresh = Instant::now();
        assert!(!gui.tick_conversation(window, cx));
    });
    history_started_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();

    click(cx, "conversation-send");
    assert_eq!(
        send_started_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
        "Send while reading history"
    );
    set_draft(&view, cx, "Keep this newer draft");
    click(cx, "conversation-send");
    assert!(matches!(
        send_started_rx.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    finish_send.send(()).unwrap();
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    view.read_with(cx, |gui, app| {
        assert_eq!(
            state(gui).editor.read(app).value().as_ref(),
            "Keep this newer draft"
        );
    });
    finish_history
        .send(json!({"messages": [], "newest_seq": 10}))
        .unwrap();
    let follow_up_deadline = Instant::now() + Duration::from_secs(1);
    wait_for(&view, cx, |_| {
        assert!(
            Instant::now() < follow_up_deadline,
            "a stale refresh delayed the sent message"
        );
        history_started_rx.try_recv().is_ok()
    });
    finish_history
        .send(json!({"messages": [{
        "message_id": "sent",
        "thread_id": "sent",
        "from": {"alias": "operator", "kind": "operator"},
        "subject": "Message from operator",
        "created_at": "2026-12-05T01:00:00Z",
        "text": "Send while reading history",
        "is_read": true,
    }], "newest_seq": 11}))
        .unwrap();
    wait_for(&view, cx, |gui| state(gui).timeline.reveal_sent.is_none());
}

#[gpui::test]
fn pasted_conversation_image_is_attached_and_sent_with_its_draft(cx: &mut TestAppContext) {
    struct AttachmentInbox(Fixture);
    impl Inbox for AttachmentInbox {
        fn supports(&self, selection: &Selection) -> bool {
            self.0.supports(selection)
        }
        fn request(&self, request: InboxOp) -> io::Result<Response> {
            self.0.request(request)
        }
        fn supports_attachments(&self) -> bool {
            true
        }
        fn store_attachment(&self, name: &str, bytes: &[u8]) -> Result<String, String> {
            if name == "clipboard-image.png" {
                assert_eq!(bytes, b"\x89PNG\r\n\x1a\nfixture");
                Ok("remuda:///conversation-attachments/hash/clipboard-image.png".into())
            } else {
                assert_eq!(bytes, b"file contents");
                Ok("remuda:///conversation-attachments/hash/notes.txt".into())
            }
        }
    }

    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "worker".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(AttachmentInbox(Fixture {
            requests: requests.clone(),
            message: json!({
                "message_id": "topic", "thread_id": "topic", "from": {"alias":"worker"},
                "created_at": "2026-12-04T12:00:00Z", "subject": "Topic", "text": "History",
                "is_read": true
            }),
        }));
        gui.select_conversation(true, window, cx);
        gui
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.checked_routes
            && !(gui.conversation.mail_pending || gui.conversation.history_pending)
    });
    set_draft(&view, cx, "Here is the screenshot");
    view.update_in(cx, |gui, window, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            b"\x89PNG\r\n\x1a\nfixture".to_vec(),
        )));
        state(gui)
            .editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        window.dispatch_action(Box::new(gpui_kit::base::input::Paste), cx);
    });
    wait_for(&view, cx, |gui| {
        state(gui).attachments.len() == 1
            && !(gui.conversation.mail_pending || gui.conversation.history_pending)
    });
    #[cfg(any(windows, target_os = "macos"))]
    let selected_file = {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, b"file contents").unwrap();
        click(cx, "conversation-attach");
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories);
            Some(vec![path])
        });
        wait_for(&view, cx, |gui| {
            state(gui).attachments.len() == 2
                && !(gui.conversation.mail_pending || gui.conversation.history_pending)
        });
        "\n\n[notes.txt](<remuda:///conversation-attachments/hash/notes.txt>)"
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let selected_file = "";
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).attachments.is_empty()
            && !(gui.conversation.mail_pending || gui.conversation.history_pending)
    });
    assert!(requests.lock().unwrap().iter().any(|request| matches!(
        request,
        InboxOp::Send { text, .. }
            if text == &format!("Here is the screenshot\n\n![clipboard-image.png](<remuda:///conversation-attachments/hash/clipboard-image.png>){selected_file}")
    )));
}

#[gpui::test]
fn selected_remote_inbox_failure_keeps_the_draft_and_recovers_without_local_fallback(
    cx: &mut TestAppContext,
) {
    use crate::workspace::catalog::{CatalogBatch, CatalogNodeObservation};
    use remuda_client_core::ssh_wire::WorkspacePeerInfo;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    #[derive(Default)]
    struct RemoteInboxState {
        discovery_ready: AtomicBool,
        history_denied: AtomicBool,
        local_calls: AtomicUsize,
    }

    struct RemoteInbox(Arc<RemoteInboxState>);

    impl Inbox for RemoteInbox {
        fn supports(&self, selection: &Selection) -> bool {
            selection.peer.as_deref() == Some("m2")
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            if !self.0.discovery_ready.load(Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "M2 inbox grant required.",
                ));
            }
            Ok(inbox::InboxRoutes {
                local_home: Some("home".into()),
                legacy_home: Some("m2".into()),
                destinations: vec!["m2".into()],
                prefer_node_inbox: true,
            })
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            self.0.local_calls.fetch_add(1, Relaxed);
            Ok(Response::Error("Called the local inbox.".into()))
        }

        fn request_at(&self, target: &str, op: InboxOp, _: Option<&str>) -> io::Result<Response> {
            if target == "home" {
                assert!(
                    matches!(op, InboxOp::History { node, .. } if node.as_deref() == Some("m2"))
                );
                return Ok(Response::Value(json!({ "messages": [] }).to_string()));
            }
            assert_eq!(target, "m2");
            assert!(matches!(op, InboxOp::History { node: None, .. }));
            if self.0.history_denied.load(Relaxed) {
                return Ok(Response::Error("M2 inbox access was revoked.".into()));
            }
            Ok(Response::Value(json!({ "messages": [] }).to_string()))
        }
    }

    let inbox = Arc::new(RemoteInboxState::default());
    let (view, cx) = cx.add_window_view(|window, cx| {
        let row = Session {
            recovery_id: None,
            name: "agent".into(),
            instance_id: Some("instance".into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        };
        let mut gui = gui_for(window, cx, row.clone());
        gui.catalog_state.apply_batch(CatalogBatch {
            primary_fingerprint: None,
            nodes: vec![CatalogNodeObservation::Peer {
                peer: WorkspacePeerInfo {
                    fingerprint: "m2".into(),
                    label: "M2".into(),
                    admitted: true,
                },
                rows: Some(vec![row.clone()]),
                unreachable: false,
            }],
        });
        gui.select_session(Some("m2".into()), row);
        gui.conversation = WorkspaceConversation::with_inbox(RemoteInbox(Arc::clone(&inbox)));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).timeline.read_failure.is_some());
    assert_eq!(inbox.local_calls.load(Relaxed), 0);
    let assert_failure = |cx: &mut VisualTestContext, expected: &str| {
        view.read_with(cx, |gui, _| {
            assert_eq!(
                state(gui).timeline.read_failure.as_ref().unwrap().message,
                expected
            );
        });
    };
    assert_failure(cx, "M2 inbox grant required.");
    set_draft(&view, cx, "Keep this draft");
    click(cx, "conversation-send");
    assert_eq!(inbox.local_calls.load(Relaxed), 0);

    inbox.discovery_ready.store(true, Relaxed);
    assert!(cx.debug_bounds("conversation-retry-read").is_none());
    view.update(cx, |gui, _| {
        gui.conversation_state_mut().unwrap().timeline.next_refresh = Instant::now();
    });
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());

    inbox.history_denied.store(true, Relaxed);
    view.update_in(cx, |gui, window, cx| gui.refresh_conversation(window, cx));
    wait_for(&view, cx, |gui| state(gui).timeline.read_failure.is_some());
    assert_failure(
        cx,
        "Some conversation sources are unavailable. Showing available and cached messages.",
    );

    inbox.history_denied.store(false, Relaxed);
    assert!(cx.debug_bounds("conversation-retry-read").is_none());
    view.update(cx, |gui, _| {
        gui.conversation_state_mut().unwrap().timeline.next_refresh = Instant::now();
    });
    wait_for(&view, cx, |gui| state(gui).timeline.read_failure.is_none());
    view.read_with(cx, |gui, app| {
        assert_eq!(
            state(gui).editor.read(app).value().as_ref(),
            "Keep this draft"
        );
    });
    assert_eq!(inbox.local_calls.load(Relaxed), 0);
}

#[derive(Default)]
struct RoutedState {
    calls: Vec<(String, InboxOp, Option<String>)>,
    legacy_down: bool,
    legacy_read: bool,
    lost_reply: bool,
    overview: bool,
}

struct RoutedFixture(Arc<Mutex<RoutedState>>);

impl Inbox for RoutedFixture {
    fn supports(&self, _: &Selection) -> bool {
        true
    }

    fn routes(&self) -> io::Result<inbox::InboxRoutes> {
        Ok(inbox::InboxRoutes {
            local_home: Some("m1".into()),
            legacy_home: Some("m2".into()),
            destinations: vec!["m1".into(), "m2".into()],
            prefer_node_inbox: true,
        })
    }

    fn request(&self, _: InboxOp) -> io::Result<Response> {
        panic!("program used its default Inbox instead of an authorized source")
    }

    fn request_at(
        &self,
        target: &str,
        operation: InboxOp,
        request_id: Option<&str>,
    ) -> io::Result<Response> {
        let mut state = self.0.lock().unwrap();
        state.calls.push((
            target.to_owned(),
            operation.clone(),
            request_id.map(str::to_owned),
        ));
        let is_legacy = target == "m2";
        if is_legacy && state.legacy_down {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "M2 unavailable"));
        }
        let mut message = json!({
            "message_id": "inquiry",
            "thread_id": "inquiry",
            "from": {"alias": "agent", "kind": "agent"},
            "subject": if is_legacy { "Legacy topic" } else { "Local topic" },
            "created_at": "2026-12-05 20:00:00",
            "text": target,
            "is_read": is_legacy && state.legacy_read,
        });
        let expected_peer = is_legacy.then_some("m1");
        let response = match operation {
            InboxOp::History {
                thread_id,
                node,
                before_seq,
                after_seq,
                ..
            } => {
                if let Some(id) = thread_id {
                    assert_eq!(id, "inquiry");
                    assert!(node.is_none());
                } else {
                    assert_eq!(
                        node.as_deref(),
                        if state.overview { None } else { expected_peer }
                    );
                }
                if let Some(before) = before_seq {
                    assert_eq!(before, 8);
                    message["message_id"] = json!("older");
                    json!({"messages": [message], "newest_seq": 7})
                } else {
                    assert!(after_seq.is_none_or(|cursor| cursor == 8));
                    json!({"messages": [message], "newest_seq": 8, "previous_before_seq": 8})
                }
            }
            InboxOp::Open { message_id } => {
                assert!(matches!(message_id.as_str(), "inquiry" | "older"));
                assert!(is_legacy);
                state.legacy_read = true;
                message["message_id"] = json!(message_id);
                message["is_read"] = json!(true);
                message
            }
            InboxOp::Reply {
                node,
                message_id,
                text,
                ..
            } => {
                assert_eq!(node.as_deref(), expected_peer);
                assert_eq!(message_id, "inquiry");
                assert_eq!(text, "legacy follow-up");
                assert!(is_legacy && request_id.is_some());
                if !state.lost_reply {
                    state.lost_reply = true;
                    return Ok(Response::Uncertain);
                }
                json!({"message_id": "legacy-reply"})
            }
            InboxOp::Send { node, text, .. } => {
                assert_eq!(node.as_deref(), expected_peer);
                assert!(!is_legacy && request_id.is_some());
                assert_eq!(text, "new conversation");
                json!({"message_id": "new-message"})
            }
            _ => panic!("unexpected Inbox operation"),
        };
        Ok(Response::Value(response.to_string()))
    }
}

#[gpui::test]
fn notification_reveals_the_exact_reply_outside_the_first_history_page(cx: &mut TestAppContext) {
    let routed = Arc::new(Mutex::new(RoutedState {
        overview: true,
        ..RoutedState::default()
    }));
    let inbox = RoutedFixture(Arc::clone(&routed));
    let source = ConversationSources::discover_mailboxes(&inbox, &[])
        .unwrap()
        .unwrap()
        .all
        .into_iter()
        .find(|source| source.destination() == "m2")
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.conversation = WorkspaceConversation::with_inbox(inbox);
        gui
    });
    view.update_in(cx, |gui, window, cx| {
        gui.open_notified_reply("inquiry".into(), "older".into(), source, window, cx);
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.page.as_ref().is_some_and(|page| {
            page.messages.iter().any(|message| {
                message.message_id == "older"
                    && message.storage_node() == Some("m2")
                    && message.is_read
            })
        })
    });
    assert!(cx.debug_bounds("conversation-message-older").is_some());
    let calls = &routed.lock().unwrap().calls;
    assert!(calls.iter().any(|(node, call, _)| {
        node == "m2" && matches!(call, InboxOp::Open { message_id } if message_id == "older")
    }));
}

#[gpui::test]
fn notification_controller_waits_then_focuses_only_an_empty_draft(cx: &mut TestAppContext) {
    let routed = Arc::new(Mutex::new(RoutedState {
        overview: true,
        ..RoutedState::default()
    }));
    let inbox = RoutedFixture(Arc::clone(&routed));
    let source = ConversationSources::discover_mailboxes(&inbox, &[])
        .unwrap()
        .unwrap()
        .all
        .into_iter()
        .find(|source| source.destination() == "m2")
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.conversation = WorkspaceConversation::with_inbox(inbox);
        gui
    });
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("route.lua");
    std::fs::write(
        &file,
        include_str!("../../../tests/pinned-node/deferred.lua"),
    )
    .unwrap();
    // An earlier prompt cannot navigate after a later activation supersedes it.
    view.update_in(cx, |gui, window, cx| {
        gui.conversation.reply_policy =
            remuda_workspace_policy::Policy::new(Some(file.clone()));
        gui.open_notified_reply("inquiry".into(), "older".into(), source.clone(), window, cx);
        gui.conversation.activation += 1;
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Open");
    cx.run_until_parked();
    for answer in ["Cancel", "Open"] {
        view.update_in(cx, |gui, window, cx| {
            gui.conversation.reply_policy =
                remuda_workspace_policy::Policy::new(Some(file.clone()));
            gui.open_notified_reply("inquiry".into(), "older".into(), source.clone(), window, cx);
        });
        cx.run_until_parked();
        assert!(!routed
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(_, call, _)| matches!(call, InboxOp::Open { .. })));
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
    }
    wait_for(&view, cx, |gui| {
        state(gui)
            .reply_to
            .as_ref()
            .is_some_and(|r| r.parent.message_id == "older")
    });
    assert_eq!(
        routed
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(_, call, _)| matches!(call, InboxOp::Open { .. }))
            .count(),
        1
    );
    set_draft(&view, cx, "unfinished");
    let script = include_str!("../../../resume-reply.lua");
    for resume in [false, true] {
        std::fs::write(
            &file,
            if resume {
                script.to_owned()
            } else {
                script.replace(
                    r#"["message.loaded"] = reply"#,
                    r#"["message.loaded"] = wait"#,
                )
            },
        )
        .unwrap();
        view.update_in(cx, |gui, window, cx| {
            let policy = &gui.conversation.reply_policy;
            let route = policy.notification(false, policy);
            assert!(route.thread_ready());
            let state = state(gui);
            let parent = &state.reply_to.as_ref().unwrap().parent;
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            state.resume_with(route.draft_controller().unwrap(), parent, true, window, cx);
            assert_eq!(
                state.editor.read(cx).focus_handle(cx).is_focused(window),
                resume
            );
            assert_eq!(state.editor.read(cx).value().as_ref(), "unfinished");
        });
    }
    std::fs::write(
        &file,
        include_str!("../../../tests/pinned-node/deferred.lua"),
    )
    .unwrap();
    view.update_in(cx, |gui, window, cx| {
        gui.open_notified_reply("inquiry".into(), "inquiry".into(), source, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Open");
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .opened
            .as_ref()
            .is_some_and(|m| m.message_id == "inquiry")
    });
    view.read_with(cx, |gui, cx| {
        assert_eq!(
            state(gui).reply_to.as_ref().unwrap().parent.message_id,
            "older"
        );
        assert_eq!(state(gui).editor.read(cx).value().as_ref(), "unfinished");
    });
}

#[gpui::test]
fn notification_session_policy_reuses_only_the_exact_open_thread(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let policy = directory.path().join("reply.lua");
    std::fs::write(&policy, "return 'notification.session_chat'").unwrap();
    let routed = Arc::new(Mutex::new(RoutedState {
        overview: true,
        ..RoutedState::default()
    }));
    let inbox = RoutedFixture(Arc::clone(&routed));
    let source = ConversationSources::discover_mailboxes(&inbox, &[])
        .unwrap()
        .unwrap()
        .all
        .into_iter()
        .find(|source| source.destination() == "m2")
        .unwrap();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("test-instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(inbox);
        gui.conversation.reply_policy =
            remuda_workspace_policy::Policy::new(Some(policy.clone()));
        gui
    });
    view.update_in(cx, |gui, window, cx| {
        let origin = ThreadOrigin::Session(gui.selection.clone().unwrap());
        gui.conversation
            .show_thread(origin, "inquiry".into(), Some(source.clone()), window, cx);
        gui.open_notified_reply("inquiry".into(), "older".into(), source.clone(), window, cx);
        assert!(matches!(
            gui.conversation_origin(),
            Some(ThreadOrigin::Session(_))
        ));
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.page.as_ref().is_some_and(|page| {
            page.messages.iter().any(|message| {
                message.message_id == "older"
                    && message.storage_node() == Some("m2")
                    && message.is_read
            })
        })
    });
    assert!(cx.debug_bounds("conversation-message-older").is_some());
    assert!(routed.lock().unwrap().calls.iter().any(|(node, call, _)| {
        node == "m2" && matches!(call, InboxOp::Open { message_id } if message_id == "older")
    }));
    view.update_in(cx, |gui, window, cx| {
        let origin = ThreadOrigin::Session(gui.selection.clone().unwrap());
        gui.conversation
            .open_threads
            .get_mut(&origin)
            .unwrap()
            .mailbox = Some("m1".into());
        gui.open_notified_reply("inquiry".into(), "older".into(), source, window, cx);
        assert_eq!(gui.conversation_origin(), Some(ThreadOrigin::Overview));
    });
}

#[gpui::test]
fn review_policy_opens_the_current_threads_document_alongside_chat(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::SideBySide);
}

#[gpui::test]
fn review_policy_composes_document_only_and_returns_to_the_same_draft(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::DocumentOnly);
}

#[path = "../../../tests/pinned-node/scenarios/review.rs"]
mod review_cases;

#[gpui::test]
fn review_cancel_prevents_a_late_read_from_moving_focus(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::CancelPending);
}

#[gpui::test]
fn review_policy_focuses_document_and_returns_to_the_draft(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::FocusDocument);
}

#[gpui::test]
fn review_policy_stacks_the_same_live_panels(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::Stacked);
}

#[gpui::test]
fn review_policy_discards_a_completion_after_switching_session(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::SwitchSession);
}

#[gpui::test]
fn review_policy_waits_for_confirmation_and_cancels_without_reading(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::Confirm);
}

#[gpui::test]
fn review_returns_to_the_bound_draft_then_the_terminal(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::Resume);
}

#[gpui::test]
fn compact_review_uses_the_shared_route_and_keeps_the_current_return(cx: &mut TestAppContext) {
    exercise_review(cx, ReviewCase::Compact);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewCase {
    CancelPending,
    Compact,
    Resume,
    Confirm,
    SideBySide,
    DocumentOnly,
    FocusDocument,
    Stacked,
    SwitchSession,
}

fn exercise_review(cx: &mut TestAppContext, case: ReviewCase) {
    let directory = tempfile::tempdir().unwrap();
    let policy = directory.path().join("review.lua");
    let script = if case == ReviewCase::Resume {
        include_str!("../../../resume-reply.lua")
    } else if case == ReviewCase::Confirm {
        include_str!(
            "../../../tests/pinned-node/presentation_policy/review_confirm.lua"
        )
    } else if case == ReviewCase::Stacked {
        include_str!(
            "../../../tests/pinned-node/presentation_policy/review_stacked.lua"
        )
    } else if case == ReviewCase::DocumentOnly {
        "if ready then return 'review.document_only' end return 'review.compose'"
    } else {
        "return 'review.side_by_side'"
    };
    let bundled = matches!(
        case,
        ReviewCase::FocusDocument | ReviewCase::CancelPending | ReviewCase::Compact
    );
    let review_policy = || {
        use remuda_workspace_policy::Policy;
        if bundled {
            Policy::bundled()
        } else {
            Policy::new(Some(policy.clone()))
        }
    };
    if !bundled {
        std::fs::write(&policy, script).unwrap();
    }
    let routed = Arc::new(Mutex::new(RoutedState {
        overview: true,
        ..RoutedState::default()
    }));
    let inbox = RoutedFixture(routed);
    let source = ConversationSources::discover_mailboxes(&inbox, &[])
        .unwrap()
        .unwrap()
        .all
        .into_iter()
        .find(|source| source.destination() == "m2")
        .unwrap();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "draft-origin".into(),
                instance_id: Some("original".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(inbox);
        gui.conversation.reply_policy = review_policy();
        gui.conversation.review_policy = review_policy();
        let focus = cx.focus_handle();
        gui.documents =
            Some(cx.new(|cx| crate::document::browser::Browser::with_review_fixture(focus, cx)));
        gui
    });
    let width = if case == ReviewCase::Compact {
        580.
    } else {
        1300.
    };
    cx.simulate_resize(gpui::size(px(width), px(720.)));
    view.update_in(cx, |gui, window, cx| {
        gui.open_fixture_reply(source, window, cx);
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.page.as_ref().is_some_and(|page| {
            page.messages
                .iter()
                .any(|message| message.message_id == "older")
        })
    });
    view.update_in(cx, |gui, _, cx| {
        let message = gui
            .conversation_state_mut()
            .unwrap()
            .timeline
            .page
            .as_mut()
            .unwrap()
            .messages
            .iter_mut()
            .find(|message| message.message_id == "older")
            .unwrap();
        message.text = "Read remuda:///fixture/review.md".into();
        if case == ReviewCase::Resume {
            message.text.push_str(" and remuda:///fixture/second.md");
            let parent = message.clone();
            gui.conversation_state_mut().unwrap().reply_to = Some(ReplyTo {
                parent,
                selected_recipient: None,
            });
        }
        cx.notify();
    });
    set_draft(&view, cx, "Keep this Review draft");
    if case == ReviewCase::CancelPending {
        check_cancelled_review(&view, cx);
        return;
    }
    if case == ReviewCase::SwitchSession {
        assert_review_cannot_follow_session_change(&view, cx);
        return;
    }
    let owner = view.read_with(cx, |gui, _| gui.conversation_owner());
    if case == ReviewCase::Stacked {
        // This Review belongs to the original notification, even after a live edit.
        std::fs::write(&policy, "return 'review.side_by_side'").unwrap();
    }
    if case == ReviewCase::Compact {
        view.update_in(cx, |gui, window, cx| {
            let message = state(gui)
                .timeline
                .page
                .as_ref()
                .unwrap()
                .messages
                .iter()
                .find(|message| message.message_id == "older")
                .unwrap();
            let target = gui.review_targets(message).pop().unwrap();
            gui.review_document(target, window, cx);
            assert!(gui.conversation.pending_review.is_some());
        });
    } else {
        click(cx, "conversation-review-0");
    }
    if case == ReviewCase::Confirm {
        for answer in ["Cancel", "Open"] {
            assert!(cx.has_pending_prompt());
            view.read_with(cx, |gui, cx| {
                assert_eq!(
                    gui.documents
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .drive_request_count(),
                    0
                )
            });
            view.read_with(cx, |gui, cx| {
                assert!(!gui.documents.as_ref().unwrap().read(cx).review_pending())
            });
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
            if answer == "Cancel" {
                view.read_with(cx, |gui, cx| {
                    assert!(!gui.documents.as_ref().unwrap().read(cx).review_pending())
                });
                click(cx, "conversation-review-0");
                std::fs::write(&policy, "return 'review.cancel'").unwrap();
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let opened = view.update_in(cx, |gui, window, cx| {
            gui.tick(window, cx);
            let docs = gui.documents.as_ref().unwrap().read(cx);
            if case == ReviewCase::Compact {
                docs.showing_document() && gui.conversation.displayed_review.is_some()
            } else {
                docs.showing_document()
                    && docs.split_requested() != (case == ReviewCase::DocumentOnly)
                    && gui.showing_conversation(window)
            }
        });
        if opened {
            break;
        }
        assert!(Instant::now() < deadline, "review document did not open");
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
    if case == ReviewCase::FocusDocument {
        let expected = review_cases::cases().find(|c| !c.cancelled).unwrap();
        view.update_in(cx, |gui, window, cx| {
            let docs = gui.documents.as_ref().unwrap().read(cx);
            assert_eq!(docs.drive_request_count(), expected.reads);
            assert_eq!(
                docs.owns_document_focus(window, cx),
                expected.document_focus
            );
        });
    }
    if case == ReviewCase::Confirm {
        view.read_with(cx, |gui, cx| {
            assert_eq!(
                gui.documents
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .drive_request_count(),
                1
            )
        });
    }
    if case == ReviewCase::Resume {
        view.update_in(cx, |gui, window, cx| {
            assert!(gui.navigate_back(window, cx));
            assert!(state(gui)
                .editor
                .read(cx)
                .focus_handle(cx)
                .is_focused(window));
        });
        cx.run_until_parked();
        std::fs::write(&policy, "return 'review.cancel'").unwrap();
        click(cx, "conversation-review-1");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if view.update_in(cx, |gui, window, cx| {
                gui.tick(window, cx);
                gui.conversation
                    .displayed_review
                    .as_ref()
                    .is_some_and(|(_, r)| r.target.uri.ends_with("/second.md"))
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "second review did not retain the controller"
            );
            std::thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
    }
    assert_review_return(&view, cx, owner, case);
}

fn assert_review_return(
    view: &Entity<LocalGui>,
    cx: &mut VisualTestContext,
    owner: Option<ConversationOwner>,
    case: ReviewCase,
) {
    if case == ReviewCase::Stacked {
        cx.run_until_parked();
        let chat = cx.debug_bounds("session-pane").unwrap();
        let document = cx.debug_bounds("browser-document-body").unwrap();
        assert!(document.origin.y >= chat.origin.y + chat.size.height - px(1.));
        assert!(document.size.height > px(100.));
    }
    if matches!(
        case,
        ReviewCase::FocusDocument | ReviewCase::Confirm | ReviewCase::Resume
    ) {
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .documents
                .as_ref()
                .unwrap()
                .read(cx)
                .owns_document_focus(window, cx));
            assert!(gui.navigate_back(window, cx));
        });
        cx.run_until_parked();
    }
    if case == ReviewCase::Compact {
        view.update_in(cx, |gui, window, cx| {
            let generation = gui
                .conversation
                .displayed_review
                .as_ref()
                .map(|(id, _)| *id);
            assert!(generation.is_some());
            gui.return_from_review(None, window, cx);
            assert_eq!(
                gui.conversation
                    .displayed_review
                    .as_ref()
                    .map(|(id, _)| *id),
                generation
            );
            assert!(gui.navigate_back(window, cx));
            assert!(gui.conversation.displayed_review.is_none());
        });
        cx.run_until_parked();
    }
    if case == ReviewCase::DocumentOnly {
        assert!(cx.debug_bounds("conversation-message-older").is_none());
        view.update_in(cx, |gui, window, cx| {
            assert!(gui.navigate_back(window, cx));
        });
        cx.run_until_parked();
    }
    assert!(cx.debug_bounds("conversation-message-older").is_some());
    view.read_with(cx, |gui, cx| {
        assert_eq!(gui.conversation_owner(), owner);
        assert_eq!(
            state(gui).editor.read(cx).value().as_ref(),
            "Keep this Review draft"
        );
    });
    view.update_in(cx, |gui, window, cx| {
        if case == ReviewCase::Resume {
            assert!(state(gui)
                .editor
                .read(cx)
                .focus_handle(cx)
                .is_focused(window));
            assert_eq!(
                state(gui).reply_to.as_ref().unwrap().parent.message_id,
                "older"
            );
        }
        if gui.documents.as_ref().unwrap().read(cx).showing_document() {
            assert!(gui.navigate_back(window, cx));
        }
        assert!(gui.navigate_back(window, cx));
        assert_eq!(gui.selection.as_ref().unwrap().instance, "original");
        assert_eq!(
            gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
            b"terminal draft\r"
        );
    });
}

fn check_cancelled_review(view: &Entity<LocalGui>, cx: &mut VisualTestContext) {
    let expected = review_cases::cases().find(|c| c.cancelled).unwrap();
    let owner = view.update_in(cx, |gui, window, cx| {
        let message = state(gui)
            .timeline
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find(|m| m.message_id == "older")
            .unwrap();
        let target = gui.review_targets(message).pop().unwrap();
        gui.review_document(target, window, cx);
        let docs = gui.documents.as_ref().unwrap().read(cx);
        assert!(docs.review_pending());
        assert_eq!(docs.drive_request_count(), expected.reads);
        // Moving focus revokes the pending review before the next worker poll.
        state(gui)
            .editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        gui.conversation_owner()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pending = view.update_in(cx, |gui, window, cx| {
            gui.tick(window, cx);
            let docs = gui.documents.as_ref().unwrap().read(cx);
            assert!(!docs.showing_document());
            assert_eq!(
                docs.owns_document_focus(window, cx),
                expected.document_focus
            );
            assert_eq!(gui.conversation_owner(), owner);
            assert_eq!(
                state(gui).editor.read(cx).value().as_ref(),
                "Keep this Review draft"
            );
            docs.review_pending()
        });
        if !pending {
            break;
        }
        assert!(Instant::now() < deadline);
        cx.run_until_parked();
    }
}

fn assert_review_cannot_follow_session_change(view: &Entity<LocalGui>, cx: &mut VisualTestContext) {
    view.update_in(cx, |gui, window, cx| {
        let message = state(gui)
            .timeline
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find(|m| m.message_id == "older")
            .unwrap();
        let target = gui.review_targets(message).pop().unwrap();
        gui.review_document(target, window, cx);
        assert!(gui.documents.as_ref().unwrap().read(cx).review_pending());
        gui.select_sessions_surface();
        let next = Session {
            recovery_id: None,
            name: "another-session".into(),
            instance_id: Some("next".into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        };
        gui.catalog_state.sessions.replace(vec![next.clone()]);
        gui.select_session(None, next);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pending = view.update_in(cx, |gui, window, cx| {
            gui.tick(window, cx);
            let docs = gui.documents.as_ref().unwrap().read(cx);
            assert_eq!(gui.selection.as_ref().unwrap().instance, "next");
            assert!(!docs.showing_document());
            assert!(!docs.owns_document_focus(window, cx));
            docs.review_pending()
        });
        if !pending {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn routed_conversation_keeps_each_topics_storage_and_retries_the_original_submission(
    cx: &mut TestAppContext,
) {
    let routed = Arc::new(Mutex::new(RoutedState::default()));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("instance-one".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(RoutedFixture(Arc::clone(&routed)));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .page
            .as_ref()
            .is_some_and(|page| page.messages.len() == 2)
    });
    view.update_in(cx, |gui, window, cx| {
        let read = state(gui).timeline.read_history(true);
        gui.dispatch_conversation(ConversationRequest::History(read), window, cx);
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.page.as_ref().unwrap().messages.len() == 4
    });
    assert_eq!(
        routed
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(_, op, _)| matches!(
                op,
                InboxOp::History {
                    before_seq: Some(8),
                    ..
                }
            ))
            .count(),
        2,
    );
    routed.lock().unwrap().legacy_down = true;
    view.update_in(cx, |gui, window, cx| gui.refresh_conversation(window, cx));
    wait_for(&view, cx, |gui| state(gui).timeline.read_failure.is_some());
    view.read_with(cx, |gui, _| {
        assert_eq!(state(gui).timeline.page.as_ref().unwrap().messages.len(), 4);
        assert!(state(gui)
            .timeline
            .read_failure
            .as_ref()
            .unwrap()
            .message
            .contains("cached"));
    });
    {
        let mut state = routed.lock().unwrap();
        state.legacy_down = false;
        // Reading this message in a second client will update an already loaded row.
        state.legacy_read = true;
    }
    view.update_in(cx, |gui, window, cx| gui.refresh_conversation(window, cx));
    wait_for(&view, cx, |gui| {
        state(gui).timeline.read_failure.is_none()
            && state(gui)
                .timeline
                .page
                .as_ref()
                .unwrap()
                .messages
                .iter()
                .any(|message| {
                    message.storage_node() == Some("m2")
                        && message.message_id == "inquiry"
                        && message.is_read
                })
    });
    view.update_in(cx, |gui, window, cx| {
        let source = state(gui)
            .timeline
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.storage_node() == Some("m2"))
            .unwrap()
            .source
            .clone();
        gui.open_conversation_thread("inquiry".into(), source, window, cx);
    });
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    view.update_in(cx, |gui, window, cx| {
        let source = state(gui).timeline.source.clone();
        gui.conversation_action_at(Request::Open("inquiry".into()), source, window, cx);
    });
    wait_for(&view, cx, |gui| state(gui).timeline.opened.is_some());
    set_draft(&view, cx, "legacy follow-up");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| state(gui).pending_write.is_some());
    set_draft(&view, cx, "edited draft");
    click(cx, "conversation-retry-send");
    wait_for(&view, cx, |gui| state(gui).pending_write.is_none());
    view.read_with(cx, |gui, app| {
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "edited draft")
    });
    view.update_in(cx, |gui, window, cx| {
        assert!(gui.close_conversation_thread(window, cx));
    });
    wait_for(&view, cx, |gui| {
        !(gui.conversation.mail_pending || gui.conversation.history_pending)
    });
    set_draft(&view, cx, "new conversation");
    click(cx, "conversation-send");
    wait_for(&view, cx, |_| {
        routed
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(node, op, _)| node == "m1" && matches!(op, InboxOp::Send { .. }))
    });
    let guard = routed.lock().unwrap();
    let replies: Vec<_> = guard
        .calls
        .iter()
        .filter(|(_, op, _)| matches!(op, InboxOp::Reply { .. }))
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0], replies[1]);
    assert!(guard
        .calls
        .iter()
        .any(|(node, op, _)| node == "m2" && matches!(op, InboxOp::Open { .. })));
}

#[gpui::test]
fn mobile_conversation_pulls_at_the_end_and_keeps_read_failures_out_of_the_draft(
    cx: &mut TestAppContext,
) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "worker".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.platform = crate::platform::WorkspacePlatform::touch(|window| gpui::Bounds {
            origin: gpui::Point::default(),
            size: window.viewport_size(),
        });
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::clone(&requests),
            message: json!({
                "message_id": "latest-topic",
                "thread_id": "latest-topic",
                "from": {"alias": "worker", "kind": "agent"},
                "subject": "Latest topic",
                "created_at": "2026-12-04T12:00:00Z",
                "text": "The saved context",
                "is_read": true
            }),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(402.), px(740.)));
    view.update_in(cx, |gui, window, cx| {
        gui.select_conversation(true, window, cx)
    });
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    assert!(cx.debug_bounds("conversation-refresh").is_none());
    assert!(cx.debug_bounds("conversation-group-message").is_none());
    click(cx, "conversation-more");
    assert!(cx.debug_bounds("conversation-refresh").is_some());
    assert!(cx.debug_bounds("conversation-group-message").is_some());
    click(cx, "conversation-refresh");
    wait_for(&view, cx, |gui| {
        !(gui.conversation.mail_pending || gui.conversation.history_pending)
    });

    let topic_count = requests.lock().unwrap().len();
    let topic_position = view.read_with(cx, |gui, _| state(gui).timeline.scroll.bounds().center());
    let scroll = |cx: &mut VisualTestContext, position, source, touch_phase, delta| {
        cx.simulate_event(ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(delta))),
            modifiers: Modifiers::none(),
            touch_phase,
            source,
        });
    };
    scroll(
        cx,
        topic_position,
        ScrollSource::Touch,
        TouchPhase::Started,
        -60.,
    );
    assert_eq!(requests.lock().unwrap().len(), topic_count);
    scroll(
        cx,
        topic_position,
        ScrollSource::Touch,
        TouchPhase::Ended,
        0.,
    );
    wait_for(&view, cx, |_| requests.lock().unwrap().len() > topic_count);
    wait_for(&view, cx, |gui| {
        !(gui.conversation.mail_pending || gui.conversation.history_pending)
    });

    click(cx, "topic-latest-topic");
    wait_for(&view, cx, |gui| {
        state(gui).timeline.thread_id.as_deref() == Some("latest-topic")
            && state(gui).timeline.page.is_some()
    });
    let position = cx
        .debug_bounds("conversation-thread-timeline")
        .unwrap()
        .center();
    let before = requests.lock().unwrap().len();
    for source in [ScrollSource::Pointer, ScrollSource::Touch] {
        scroll(cx, position, source, TouchPhase::Started, -75.);
        scroll(cx, position, source, TouchPhase::Cancelled, 0.);
        scroll(cx, position, source, TouchPhase::Ended, 0.);
    }
    assert_eq!(requests.lock().unwrap().len(), before);
    scroll(cx, position, ScrollSource::Touch, TouchPhase::Started, -70.);
    scroll(cx, position, ScrollSource::Touch, TouchPhase::Ended, 0.);
    wait_for(&view, cx, |_| requests.lock().unwrap().len() > before);
    wait_for(&view, cx, |gui| {
        !(gui.conversation.mail_pending || gui.conversation.history_pending)
    });

    set_draft(&view, cx, "Keep this draft");
    view.update_in(cx, |gui, window, cx| {
        let owner = gui.conversation_owner().unwrap();
        let state = gui.conversation_state_mut().unwrap();
        state.notice = Some(Notice::delivery(false));
        state.complete(
            ResultPage {
                owner,
                started_at: Instant::now(),
                mailbox_revision: None,
                result: ConversationReply::History(
                    history::Read::recent(),
                    Err(inbox::Failure {
                        message: "Timeline is temporarily unavailable".into(),
                        uncertain: false,
                    }),
                    false,
                    None,
                ),
            },
            window,
            cx,
        );
        cx.notify();
    });
    assert!(cx.debug_bounds("conversation-read-failure").is_some());
    assert!(cx.debug_bounds("conversation-retry-read").is_none());
    view.update(cx, |gui, _| {
        gui.conversation_state_mut().unwrap().timeline.next_refresh = Instant::now();
    });
    wait_for(&view, cx, |gui| state(gui).timeline.read_failure.is_none());
    view.read_with(cx, |gui, app| {
        assert_eq!(
            state(gui).notice.as_ref().map(Notice::text),
            Some("Saved to inbox")
        );
        assert_eq!(
            state(gui).editor.read(app).value().as_ref(),
            "Keep this draft"
        );
        assert_eq!(state(gui).timeline.page.as_ref().unwrap().messages.len(), 1);
    });
}

#[gpui::test]
fn archive_opens_a_message_without_a_live_session(cx: &mut TestAppContext) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::clone(&requests),
            message: json!({
                "message_id": "archived",
                "thread_id": "archived",
                "from": {"alias": "finished-agent", "kind": "agent"},
                "subject": "Finished task",
                "created_at": "2026-12-02T20:00:42+09:00",
                "text": "Saved result",
                "is_read": false,
            }),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "local-threads-tab");
    click(cx, "mailbox-archive");
    wait_for(&view, cx, |gui| {
        gui.conversation
            .origin_state(&super::ThreadOrigin::Archive)
            .is_some_and(|state| state.timeline.page.is_some())
    });
    click(cx, "conversation-open-archived");
    wait_for(&view, cx, |gui| {
        gui.conversation
            .origin_state(&super::ThreadOrigin::Archive)
            .and_then(|state| state.timeline.opened.as_ref())
            .is_some_and(|message| message.is_read)
    });
    assert!(cx.debug_bounds("conversation-draft").is_none());
    assert!(cx.debug_bounds("conversation-reply").is_none());
    click(cx, "conversation-show-thread");
    wait_for(&view, cx, |gui| {
        let timeline = &state(gui).timeline;
        timeline.thread_id.as_deref() == Some("archived") && timeline.page.is_some()
    });
    click(cx, "conversation-back-from-thread");
    assert!(view.read_with(cx, |gui, _| {
        let timeline = &gui
            .conversation
            .origin_state(&super::ThreadOrigin::Archive)
            .unwrap()
            .timeline;
        timeline.thread_id.is_none() && timeline.opened.is_some()
    }));
    click(cx, "archive-back");
    assert!(cx.debug_bounds("conversation-pane").is_none());
    assert!(view.read_with(cx, |gui, _| gui.selection.is_none()));
    assert!(requests.lock().unwrap().iter().any(|request| {
        matches!(request, InboxOp::History { thread_id: Some(id), .. } if id == "archived")
    }));
}

#[gpui::test]
fn archive_can_forward_to_a_current_session_without_selecting_its_terminal(
    cx: &mut TestAppContext,
) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.catalog_state.sessions.replace(vec![Session {
            recovery_id: None,
            name: "butler".into(),
            instance_id: Some("current-butler".into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        }]);
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::clone(&requests),
            message: json!({
                "message_id": "archived", "thread_id": "archived",
                "from": {"alias": "finished-agent", "kind": "agent"},
                "subject": "Finished task", "created_at": "2026-12-02T20:00:42+09:00",
                "text": "Saved result", "is_read": true,
            }),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "local-threads-tab");
    click(cx, "mailbox-archive");
    wait_for(&view, cx, |gui| {
        gui.conversation
            .origin_state(&super::ThreadOrigin::Archive)
            .unwrap()
            .timeline
            .page
            .is_some()
    });
    click(cx, "conversation-open-archived");
    wait_for(&view, cx, |gui| {
        gui.conversation
            .origin_state(&super::ThreadOrigin::Archive)
            .unwrap()
            .timeline
            .opened
            .is_some()
    });
    for (width, touch) in [(402., true), (1100., false)] {
        view.update(cx, |gui, cx| {
            gui.platform.mobile = touch;
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(width), px(700.)));
        let forward = cx.debug_bounds("conversation-forward").unwrap();
        if touch {
            assert_eq!(forward.size, gpui::size(px(40.), px(40.)));
        } else {
            assert!(forward.size.width < px(40.) && forward.size.height < px(40.));
        }
        assert!(cx.debug_bounds("conversation-reply").is_none());
        assert!(cx.debug_bounds("conversation-reply-all").is_none());
    }
    click(cx, "conversation-forward");
    click(cx, "group-recipient-0-To");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        gui.conversation
            .origin_state(&super::ThreadOrigin::Archive)
            .unwrap()
            .group
            .is_none()
    });
    assert!(view.read_with(cx, |gui, _| gui.selection.is_none()));
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .any(|command| matches!(command,
        InboxOp::Forward { message_id, recipients, text: None } if message_id == "archived"
            && recipients.len() == 1 && recipients[0].session == "butler"
            && recipients[0].instance_id == "current-butler")));
}

#[gpui::test]
fn forward_checks_the_saved_copy_at_the_same_source_after_response_loss(cx: &mut TestAppContext) {
    use inbox::WorkspaceInboxOp;
    use remuda_core::workspace::inbox::ForwardAction;

    type Calls = Arc<Mutex<Vec<WorkspaceInboxOp>>>;
    struct ForwardInbox(Fixture, Calls);

    impl Inbox for ForwardInbox {
        fn supports(&self, selection: &Selection) -> bool {
            self.0.supports(selection)
        }

        fn request(&self, op: InboxOp) -> io::Result<Response> {
            assert!(!matches!(op, InboxOp::Forward { .. }), "Forward fell back after submission");
            self.0.request(op)
        }

        fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
            let WorkspaceInboxOp::Scoped {
                operation: InboxOp::ScopedForward { action, .. }, ..
            } = op else {
                return Err(io::ErrorKind::Unsupported.into());
            };
            self.1.lock().unwrap().push(op.clone());
            let value = match action {
                ForwardAction::Prepare => json!({"forward":"ready", "operator_id":"operator-a"}),
                ForwardAction::Submit { .. } => return Ok(Response::Uncertain),
                ForwardAction::Confirm { .. } => json!({"forward":"committed", "message_id":"new-forward", "delivery":"queued"}),
            };
            Ok(Response::Value(json!({"status":"ok", "value":value}).to_string()))
        }
    }

    let calls = Calls::default();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.catalog_state.sessions.replace(["alpha", "beta"].into_iter().map(|name| Session {
            name: name.into(),
            instance_id: Some(format!("{name}-instance")),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
            recovery_id: None,
        }).collect());
        gui.conversation = WorkspaceConversation::with_inbox(ForwardInbox(Fixture {
            requests: Default::default(),
            message: json!({
                "message_id": "archived", "thread_id": "archived",
                "from": {"alias":"original-author", "kind":"agent"},
                "subject":"Example", "created_at":"2026-12-02T20:00:42+09:00",
                "text":"Original", "is_read":true,
            }),
        }, Arc::clone(&calls)));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "local-threads-tab");
    click(cx, "mailbox-archive");
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    click(cx, "conversation-open-archived");
    wait_for(&view, cx, |gui| state(gui).timeline.opened.is_some());
    view.update_in(cx, |gui, window, cx| {
        gui.start_group(group::Kind::Forward("archived".into(),
            Some(InboxSource::local("exact-source".into()))), window, cx);
    });
    wait_for_layout(&view, cx, "group-recipient-0-To");
    click(cx, "group-recipient-0-To");
    click(cx, "group-recipient-1-CC");
    set_draft(&view, cx, "Forward note");
    click(cx, "conversation-send");
    wait_for_layout(&view, cx, "conversation-retry-send");
    assert!(view.read_with(cx, |gui, _| state(gui).pending_write.as_ref().unwrap().uses_forward_confirmation()));
    click(cx, "conversation-retry-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Message queued for delivery")
    });
    let calls = calls.lock().unwrap();
    let envelopes = calls.iter().map(|op| serde_json::to_value(op).unwrap()).collect::<Vec<_>>();
    assert_eq!(envelopes.len(), 3);
    assert!(envelopes.iter().all(|op| op["source"] == "exact-source"
        && op["operation"]["target"]["message_id"] == "archived"));
    assert_eq!(envelopes[0]["operation"]["action"]["mode"], "prepare");
    assert!(envelopes[1]["request_id"].is_string());
    assert_eq!(envelopes[1]["request_id"], envelopes[2]["request_id"]);
    assert_eq!(envelopes[1]["operation"]["action"]["mode"], "submit");
    assert_eq!(envelopes[2]["operation"]["action"]["mode"], "confirm");
    let intent = &envelopes[1]["operation"]["action"]["intent"];
    assert_eq!(intent, &envelopes[2]["operation"]["action"]["intent"]);
    assert_eq!(*intent, json!({
        "operator_id":"operator-a", "text":"Forward note", "recipients":[
            {"session":"alpha","instance_id":"alpha-instance","role":"to"},
            {"session":"beta","instance_id":"beta-instance","role":"cc"}
        ]
    }));
}

#[gpui::test]
fn toggling_conversation_keeps_the_exact_session_and_independent_drafts(cx: &mut TestAppContext) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("instance-one".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::clone(&requests),
            message: json!({
                "message_id": "incoming",
                "thread_id": "original",
                "in_reply_to": "original",
                "from": {"alias": "agent", "kind": "agent"},
                "subject": "Re: Inquiry",
                "created_at": "2026-12-02 20:00:00",
                "text": "Answer\n".repeat(100),
                "is_read": false,
            }),
        });
        #[cfg(unix)]
        {
            gui.live = Some(crate::terminal::live_session::LiveSession::scripted(
                "printf 'remuda-input-v1\n'; while IFS= read -r value; do :; done",
            ));
        }
        gui.line_submission.queued(b"terminal draft\r".to_vec());
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    assert!(cx.debug_bounds("preview").is_some());
    let target = view.read_with(cx, |gui, _| gui.selection.clone().unwrap());
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    assert!(cx.debug_bounds("conversation-newer").is_none());
    assert!(cx.debug_bounds("conversation-older").is_none());
    assert!(cx.debug_bounds("line-composer").is_none());
    click(cx, "topic-original");
    wait_for(&view, cx, |gui| {
        state(gui).timeline.thread_id.as_deref() == Some("original")
            && state(gui).timeline.page.is_some()
    });
    view.update(cx, |gui, cx| {
        state(gui).timeline.scroll.scroll_to_bottom();
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "conversation-open-incoming");
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .opened
            .as_ref()
            .is_some_and(|message| message.is_read)
    });
    click(cx, "thread-reply-incoming");
    set_draft(&view, cx, "답장 draft");
    let position = view.update(cx, |gui, _| {
        let scroll = &state(gui).timeline.scroll;
        scroll.set_offset(gpui::point(px(0.), px(-40.)));
        scroll.offset()
    });
    assert!(position.y < px(0.));
    click(cx, "session-mode-terminal");
    assert!(cx.debug_bounds("line-composer").is_some());
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.selection.as_ref(), Some(&target));
        assert!(gui.live.is_none());
        assert!(gui.live_notice.unwrap().contains("unconfirmed"));
        assert_eq!(
            gui.line_input.as_ref().unwrap().bytes(app).unwrap(),
            b"terminal draft\r"
        );
    });
    click(cx, "session-mode-conversation");
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.selection.as_ref(), Some(&target));
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "답장 draft");
        assert_eq!(state(gui).timeline.scroll.offset(), position);
    });
    cx.simulate_resize(gpui::size(px(1440.), px(700.)));
    open_test_document(&view, cx);
    assert!(cx.debug_bounds("browser-document-body").is_some());
    let mode = cx.debug_bounds("session-mode-conversation").unwrap();
    let layout = cx.debug_bounds("terminal-layout").unwrap();
    assert_eq!(mode.center().y, layout.center().y);
    click(cx, "terminal-layout");
    assert!(cx.debug_bounds("browser-document-body").is_none());
    assert!(cx.debug_bounds("conversation-pane").is_some());
    click(cx, "terminal-layout");
    assert!(cx.debug_bounds("browser-document-body").is_some());
    click(cx, "session-mode-terminal");
    let mode = cx.debug_bounds("session-mode-terminal").unwrap();
    let layout = cx.debug_bounds("terminal-layout").unwrap();
    assert_eq!(mode.center().y, layout.center().y);
    click(cx, "session-mode-conversation");
    view.read_with(cx, |gui, app| {
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "답장 draft");
    });
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| state(gui).unconfirmed);
    click(cx, "conversation-send");
    view.read_with(cx, |gui, app| {
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "답장 draft")
    });
    let requests = requests.lock().unwrap();
    let replies = requests
        .iter()
        .filter(|op| matches!(op, InboxOp::Reply { .. }))
        .collect::<Vec<_>>();
    assert!(matches!(replies.as_slice(), [InboxOp::Reply {
        session, instance_id, message_id, text, node: None
    }] if session == "agent" && instance_id == "instance-one" && message_id == "incoming" && text == "답장 draft"));
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires an isolated default daemon running the Butler mailbox fixture"]
fn real_butler_conversation_sends_reads_and_replies(cx: &mut TestAppContext) {
    assert!(std::env::var_os("REMUDA_GUI_INBOX_ACCEPTANCE").is_some());
    let socket = remuda_client_core::ipc::socket_path("default");
    let request = |request| {
        remuda::connection::local::request_with_timeout(&socket, &request, Duration::from_secs(2))
            .unwrap()
    };
    let Response::Sessions(rows) = request(DaemonRequest::List) else {
        panic!("fixture daemon not available");
    };
    let row = crate::workspace::session::session_rows(rows, None)
        .into_iter()
        .find(|session| session.name == "butler" && session.alive)
        .unwrap();
    let (view, cx) = cx.add_window_view(|window, cx| gui_for(window, cx, row));
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    set_draft(&view, cx, "실제 결재 요청");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .page
            .as_ref()
            .is_some_and(|page| page.messages.len() == 1)
    });
    let original = view.read_with(cx, |gui, _| {
        state(gui).timeline.page.as_ref().unwrap().messages[0]
            .message_id
            .clone()
    });
    assert!(matches!(
        request(DaemonRequest::SendLine {
            name: "butler".into(),
            text: format!("probe {original}")
        }),
        Response::Ok
    ));
    let answer = "registered session answer";
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .any(|message| message.text == answer)
    });
    let reply = view.read_with(cx, |gui, _| {
        let page = state(gui).timeline.page.as_ref().unwrap();
        let topic = page
            .topics
            .iter()
            .find(|topic| topic.thread_id == original)
            .unwrap();
        assert_eq!(topic.reply_count, 1);
        assert_eq!(topic.root.as_ref().unwrap().text, "실제 결재 요청");
        page.messages
            .iter()
            .find(|message| message.text == answer)
            .unwrap()
            .message_id
            .clone()
    });
    click(cx, Box::leak(format!("topic-{original}").into_boxed_str()));
    wait_for(&view, cx, |gui| {
        state(gui).timeline.thread_id.as_deref() == Some(original.as_str())
            && state(gui).timeline.page.is_some()
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.page.as_ref().is_some_and(|page| {
            page.messages.iter().any(|message| {
                message.message_id == reply && message.is_read && message.text == answer
            })
        })
    });
    assert!(cx
        .debug_bounds(Box::leak(
            format!("conversation-open-{reply}").into_boxed_str()
        ))
        .is_none());
    set_draft(&view, cx, "확인했습니다");
    click(cx, "session-mode-terminal");
    assert!(cx.debug_bounds("line-composer").is_some());
    click(cx, "session-mode-conversation");
    view.read_with(cx, |gui, app| {
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "확인했습니다");
        assert_eq!(
            gui.line_input.as_ref().unwrap().bytes(app).unwrap(),
            b"terminal draft\r"
        );
    });
    click(cx, "local-threads-tab");
    let overview_topic = |gui: &LocalGui| {
        let timeline = &gui
            .conversation
            .origin_state(&ThreadOrigin::Overview)?
            .timeline;
        let page = timeline.page.as_ref()?;
        let row = page
            .messages
            .iter()
            .find(|message| message.message_id == reply)?;
        let mailbox = row
            .storage_node()
            .or(timeline.default_mailbox.as_deref())
            .unwrap_or("default");
        Some(format!("overview-thread-{mailbox}-{original}"))
    };
    wait_for(&view, cx, |gui| overview_topic(gui).is_some());
    let row = view.read_with(cx, |gui, _| overview_topic(gui).unwrap());
    click(cx, Box::leak(row.into_boxed_str()));
    wait_for_layout(&view, cx, "conversation-composer-recipient");
    assert!(view.read_with(cx, |gui, app| {
        state(gui).reply_to.is_none()
            && state(gui).editor.read(app).value().as_ref() == "확인했습니다"
    }));
    click(cx, "conversation-send");
    let follow_up = "확인했습니다";
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .any(|message| message.text == follow_up)
    });
    let sent = view.read_with(cx, |gui, _| {
        state(gui)
            .timeline
            .page
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.text == follow_up)
            .unwrap()
            .message_id
            .clone()
    });
    let Response::Value(opened) = request(DaemonRequest::LocalOperatorInbox(InboxOp::Open {
        message_id: sent,
    })) else {
        panic!("typed inbox did not return the follow-up");
    };
    let message: serde_json::Value = serde_json::from_str(&opened).unwrap();
    assert_eq!(message["in_reply_to"], reply);
    assert_eq!(message["thread_id"], original);
    assert_eq!(message["text"], "확인했습니다");
}

fn advance_sidebar_motion(cx: &mut VisualTestContext, duration: Duration) {
    let executor = cx.update(|_, app| app.background_executor().clone());
    executor.advance_clock(duration);
    cx.update(|window, app| window.draw(app).clear(app));
}

#[gpui::test]
fn mobile_document_and_session_modes_share_the_header_at_both_widths(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| {
        let platform = crate::platform::WorkspacePlatform::touch(|window| gpui::Bounds {
            origin: gpui::Point::default(),
            size: window.viewport_size(),
        });
        let mut gui = LocalGui::with_platform(platform.inside_usable_viewport());
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::new(Mutex::new(Vec::new())),
            message: json!({
                "message_id": "topic",
                "thread_id": "topic",
                "from": {"alias": "worker", "kind": "agent"},
                "subject": "Design plan",
                "created_at": "2026-12-04T12:00:00Z",
                "text": "A test message",
                "is_read": true,
            }),
        });
        let session = Session {
            recovery_id: None,
            name: "worker".into(),
            instance_id: Some("instance".into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        };
        gui.catalog_state.sessions.replace(vec![session.clone()]);
        gui.select_session(None, session);
        let focus = cx.focus_handle();
        gui.live_focus = Some(focus.clone());
        gui.documents =
            Some(cx.new(|cx| crate::document::browser::Browser::local(None, focus, cx)));
        gui
    });
    for width in [402., 1194.] {
        cx.simulate_resize(gpui::size(px(width), px(800.)));
        let center_y = cx.debug_bounds("session-drawer-toggle").unwrap().center().y;
        for tab in [
            "local-terminal-tab",
            "local-conversation-tab",
            "local-document-tab",
        ] {
            assert_eq!(cx.debug_bounds(tab).unwrap().center().y, center_y);
        }
        assert!(cx.debug_bounds("session-mode-conversation").is_none());
        click(cx, "local-document-tab");
        assert!(view.read_with(cx, |gui, app| {
            gui.documents.as_ref().unwrap().read(app).showing_document()
        }));
        click(cx, "local-conversation-tab");
        assert!(cx.debug_bounds("conversation-pane").is_some());
        assert!(view.read_with(cx, |gui, app| {
            !gui.documents.as_ref().unwrap().read(app).showing_document()
        }));
    }
}

#[gpui::test]
fn direct_mobile_composer_keeps_send_inline_and_scrolls_after_two_rows(cx: &mut TestAppContext) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "worker".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.platform = crate::platform::WorkspacePlatform::touch(|window| gpui::Bounds {
            origin: gpui::Point::default(),
            size: window.viewport_size(),
        });
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::clone(&requests),
            message: json!({
                "message_id": "topic",
                "thread_id": "topic",
                "from": {"alias": "worker", "kind": "agent"},
                "subject": "Design plan",
                "created_at": "2026-12-04T12:00:00Z",
                "text": "A test message",
                "is_read": true,
            }),
        });
        gui
    });
    let draft = "첫 줄
둘째 줄
셋째 줄
넷째 줄";
    cx.simulate_resize(gpui::size(px(402.), px(800.)));
    view.update_in(cx, |gui, window, cx| {
        gui.select_conversation(true, window, cx)
    });
    wait_for(&view, cx, |gui| {
        !(gui.conversation.mail_pending || gui.conversation.history_pending)
            && state(gui).timeline.page.is_some()
    });
    for width in [402., 1194.] {
        cx.simulate_resize(gpui::size(px(width), px(800.)));
        set_draft(&view, cx, "첫 줄");
        let single = cx.debug_bounds("conversation-draft").unwrap();
        set_draft(
            &view,
            cx,
            "첫 줄
둘째 줄",
        );
        let double = cx.debug_bounds("conversation-draft").unwrap();
        assert!(double.size.height > single.size.height);

        set_draft(&view, cx, draft);
        let field = cx.debug_bounds("conversation-draft").unwrap();
        let send = cx.debug_bounds("conversation-send").unwrap();
        assert_eq!(field.size.height, double.size.height);
        assert!(field.right() < send.left());
        assert_eq!(field.bottom(), send.bottom());
        assert!(cx.debug_bounds("conversation-composer-recipient").is_none());

        view.update(cx, |gui, cx| {
            state(gui)
                .editor
                .update(cx, |editor, cx| editor.set_scroll_y_f64(-100., cx));
        });
        cx.update(|window, app| window.draw(app).clear(app));
        assert!(
            view.read_with(cx, |gui, app| state(gui).editor.read(app).scroll_y_f64()
                < 0.)
        );
    }
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .any(|command| matches!(command,
            InboxOp::Send { session, instance_id, text, node: None, .. }
            if session == "worker" && instance_id == "instance" && text == draft
        )));
}

#[gpui::test]
fn thread_rows_anchor_above_composer_and_grow_into_scrollable_history(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "worker".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Arc::default(),
            message: json!({
                "message_id": "topic",
                "thread_id": "topic",
                "from": {"alias": "worker", "kind": "agent"},
                "subject": "Re: Message from operator",
                "created_at": "2026-12-04T12:00:00Z",
                "text": "A short message",
                "is_read": true,
            }),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1250.), px(740.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| {
        !(gui.conversation.mail_pending || gui.conversation.history_pending)
            && state(gui).timeline.page.is_some()
    });
    let topic_avatar = cx.debug_bounds("conversation-avatar-topic").unwrap();
    let topic_body = cx.debug_bounds("conversation-plain-body").unwrap();
    assert_eq!(topic_avatar.size.width, px(24.));
    assert_eq!(topic_body.left() - topic_avatar.right(), px(12.));
    click(cx, "topic-topic");
    wait_for(&view, cx, |gui| {
        let timeline = &state(gui).timeline;
        !(gui.conversation.mail_pending || gui.conversation.history_pending)
            && timeline.thread_id.as_deref() == Some("topic")
            && timeline.page.is_some()
    });
    view.update(cx, |gui, cx| {
        let timeline = &mut gui.conversation_state_mut().unwrap().timeline;
        timeline.next_refresh = Instant::now() + Duration::from_secs(30);
        let page = timeline.page.as_mut().unwrap();
        assert_eq!(presentation::topic(page, "topic"), None);
        page.messages[0].subject = "Re: Release plan".into();
        assert_eq!(
            presentation::topic(page, "topic").as_deref(),
            Some("Release plan")
        );
        let mut outgoing = page.messages[0].clone();
        outgoing.message_id = "outgoing".into();
        outgoing.from.kind = Some("operator".into());
        page.messages.push(outgoing);
        cx.notify();
    });
    for (width, split, avatar_size, gap) in [
        (1440., false, 24., 12.),
        (1250., true, 22., 8.),
        (402., false, 22., 8.),
    ] {
        cx.simulate_resize(gpui::size(px(width), px(740.)));
        if split {
            open_test_document(&view, cx);
            assert!(cx.debug_bounds("browser-document-body").is_some());
        } else {
            view.update(cx, |gui, cx| {
                gui.documents = None;
                cx.notify();
            });
        }
        view.update(cx, |gui, cx| {
            gui.conversation_state_mut().unwrap().notice = Some(Notice::delivery(false));
            cx.notify();
        });
        let timeline = cx.debug_bounds("conversation-thread-timeline").unwrap();
        let notice = cx.debug_bounds("conversation-notice").unwrap();
        let incoming = cx.debug_bounds("conversation-message-topic").unwrap();
        let outgoing = cx.debug_bounds("conversation-message-outgoing").unwrap();
        let incoming_avatar = cx.debug_bounds("conversation-avatar-topic").unwrap();
        let outgoing_avatar = cx.debug_bounds("conversation-avatar-outgoing").unwrap();
        let composer = cx.debug_bounds("conversation-composer").unwrap();
        let draft = cx.debug_bounds("conversation-draft").unwrap();
        assert!(cx.debug_bounds("conversation-related-topics").is_none());
        assert_eq!(outgoing.top() - incoming.bottom(), px(16.));
        assert!(outgoing.bottom() <= timeline.bottom());
        assert!(timeline.bottom() - outgoing.bottom() <= px(16.));
        assert!(timeline.bottom() <= notice.top());
        assert!(notice.bottom() <= draft.top());
        assert_eq!(notice.left(), incoming_avatar.left());
        assert_eq!(
            notice.right(),
            cx.debug_bounds("conversation-send").unwrap().right()
        );
        assert!(outgoing.left() > incoming.left());
        assert!(outgoing.right() <= timeline.right());
        for (avatar, block) in [(incoming_avatar, incoming), (outgoing_avatar, outgoing)] {
            assert_eq!(avatar.size, gpui::size(px(avatar_size), px(avatar_size)));
            assert_eq!(block.left() - avatar.right(), px(gap));
            assert_eq!(block.top(), avatar.top());
        }
        if width == 1440. {
            assert_eq!(outgoing.size.width, px(812.));
            assert_eq!(composer.size.width, px(912.));
        } else {
            assert_eq!(composer.size.width, timeline.size.width);
        }
    }

    view.update(cx, |gui, cx| {
        let state = gui.conversation_state_mut().unwrap();
        let saved_at = Instant::now();
        state.notice = Some(Notice::SavedToInbox(saved_at));
        let starts_fading = saved_at + INBOX_RECEIPT_HOLD;
        assert!(!state.poll_notice(starts_fading));
        let fading = starts_fading + INBOX_RECEIPT_FADE / 2;
        assert!(state.poll_notice(fading));
        assert_eq!(state.notice.as_ref().unwrap().opacity_at(fading), 0.5);
        let expired = starts_fading + INBOX_RECEIPT_FADE;
        assert!(state.poll_notice(expired));
        assert!(state.notice.is_none());

        state.notice = Some(Notice::delivery(true));
        assert!(!state.poll_notice(expired));
        assert_eq!(
            state.notice.as_ref().map(Notice::text),
            Some("Message queued for delivery")
        );
        state.notice = None;

        let timeline = &mut state.timeline;
        let page = timeline.page.as_mut().unwrap();
        page.messages[0].text = "An incoming line of the transcript. ".repeat(170);
        timeline.scroll.scroll_to_bottom();
        cx.notify();
    });
    assert!(cx.debug_bounds("conversation-notice").is_none());
    let timeline = cx.debug_bounds("conversation-thread-timeline").unwrap();
    let outgoing = cx.debug_bounds("conversation-message-outgoing").unwrap();
    assert!(outgoing.bottom() <= timeline.bottom());
    assert!(
        view.read_with(cx, |gui, _| state(gui).timeline.scroll.max_offset().y
            > px(0.))
    );
    view.update(cx, |gui, cx| {
        state(gui)
            .timeline
            .scroll
            .set_offset(gpui::Point::default());
        cx.notify();
    });
    let first = cx.debug_bounds("conversation-message-topic").unwrap();
    assert!(first.top() >= timeline.top());
    assert!(first.top() - timeline.top() <= px(16.));
}

#[gpui::test]
fn edge_swipe_tracks_progress_and_only_commits_when_released(cx: &mut TestAppContext) {
    use gpui::{BackGestureEvent, BackGesturePhase};

    let (_, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "worker".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.platform = crate::platform::WorkspacePlatform::touch(|window| gpui::Bounds {
            origin: gpui::Point::default(),
            size: window.viewport_size(),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(402.), px(874.)));
    let content = cx.debug_bounds("session-pane");
    let swipe = |cx: &mut VisualTestContext, phase, progress| {
        cx.simulate_event(BackGestureEvent {
            phase,
            start_position: gpui::point(px(2.), px(180.)),
            progress,
        });
        advance_sidebar_motion(cx, Duration::ZERO);
    };

    swipe(cx, BackGesturePhase::Started, 0.);
    swipe(cx, BackGesturePhase::Progressed, 0.4);
    let partial = cx
        .debug_bounds("session-sidebar")
        .expect("visible, moving sidebar");
    assert!(partial.left() < px(0.) && partial.right() > px(0.));
    assert_eq!(cx.debug_bounds("session-pane"), content);
    swipe(cx, BackGesturePhase::Cancelled, 0.4);
    assert_eq!(cx.debug_bounds("session-sidebar"), Some(partial));
    advance_sidebar_motion(cx, Duration::from_millis(500));
    assert!(cx.debug_bounds("session-sidebar").is_none());

    swipe(cx, BackGesturePhase::Started, 0.);
    swipe(cx, BackGesturePhase::Progressed, 0.7);
    swipe(cx, BackGesturePhase::Committed, 0.7);
    advance_sidebar_motion(cx, Duration::from_millis(500));
    assert_eq!(cx.debug_bounds("session-sidebar").unwrap().left(), px(0.));
    assert_eq!(cx.debug_bounds("session-pane"), content);

    let grip = cx.debug_bounds("sidebar-dismiss-grip").unwrap().center();
    let drag = |cx: &mut VisualTestContext, id, phase, x, y| {
        cx.simulate_event(gpui::TouchEvent {
            id: gpui::TouchId(id),
            phase,
            position: grip + gpui::point(px(x), px(y)),
            ..Default::default()
        });
        advance_sidebar_motion(cx, Duration::ZERO);
    };
    drag(cx, 1, gpui::TouchPhase::Started, 0., 0.);
    drag(cx, 1, gpui::TouchPhase::Moved, -20., 100.);
    drag(cx, 1, gpui::TouchPhase::Ended, -20., 140.);
    assert_eq!(cx.debug_bounds("session-sidebar").unwrap().left(), px(0.));

    drag(cx, 2, gpui::TouchPhase::Started, 0., 0.);
    drag(cx, 2, gpui::TouchPhase::Moved, -145., 0.);
    assert_eq!(
        cx.debug_bounds("session-sidebar").unwrap().left(),
        px(-145.)
    );
    drag(cx, 2, gpui::TouchPhase::Ended, -145., 0.);
    advance_sidebar_motion(cx, Duration::from_millis(500));
    assert!(cx.debug_bounds("session-sidebar").is_none());
    assert_eq!(cx.debug_bounds("session-pane"), content);

    cx.simulate_resize(gpui::size(px(1080.), px(780.)));
    let undocked_content = cx.debug_bounds("session-pane");
    swipe(cx, BackGesturePhase::Started, 0.);
    swipe(cx, BackGesturePhase::Progressed, 0.12);
    let partial = cx
        .debug_bounds("session-sidebar")
        .expect("moving tablet sidebar");
    assert!(partial.left() < px(0.) && partial.right() > px(0.));
    assert_eq!(cx.debug_bounds("session-pane"), undocked_content);
    assert!(cx.debug_bounds("sidebar-divider").is_none());
    swipe(cx, BackGesturePhase::Committed, 0.2);
    advance_sidebar_motion(cx, Duration::from_millis(500));
    assert!(cx.debug_bounds("sidebar-divider").is_some());
    let docked_content = cx.debug_bounds("session-pane");
    assert_ne!(docked_content, undocked_content);

    let grip = cx.debug_bounds("sidebar-dismiss-grip").unwrap().center();
    for (phase, offset) in [
        (gpui::TouchPhase::Started, 0.),
        (gpui::TouchPhase::Moved, -140.),
        (gpui::TouchPhase::Ended, -140.),
    ] {
        cx.simulate_event(gpui::TouchEvent {
            id: gpui::TouchId(3),
            phase,
            position: grip + gpui::point(px(offset), px(0.)),
            ..Default::default()
        });
        advance_sidebar_motion(cx, Duration::ZERO);
        assert_eq!(cx.debug_bounds("session-pane"), docked_content);
    }
    advance_sidebar_motion(cx, Duration::from_millis(500));
    assert!(cx.debug_bounds("session-sidebar").is_none());
    assert_eq!(cx.debug_bounds("session-pane"), undocked_content);
}

#[gpui::test]
fn mobile_sidebar_starts_closed_and_keeps_the_tablet_terminal_default(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "worker".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.platform = crate::platform::WorkspacePlatform::touch(|window| gpui::Bounds {
            origin: gpui::Point::default(),
            size: window.viewport_size(),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1080.), px(780.)));
    assert!(cx.debug_bounds("session-sidebar").is_none());
    assert!(cx.debug_bounds("session-drawer-toggle").is_some());
    assert!(cx.debug_bounds("preview").is_some());
    view.update_in(cx, |gui, window, app| {
        gui.sidebar_menu_focus.as_ref().unwrap().focus(window, app);
    });
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    assert!(cx.debug_bounds("sidebar-divider").is_none());
    let opening_content = cx.debug_bounds("session-pane");
    advance_sidebar_motion(cx, Duration::from_millis(90));
    assert_eq!(cx.debug_bounds("session-pane"), opening_content);
    advance_sidebar_motion(cx, Duration::from_millis(500));
    assert!(cx.debug_bounds("sidebar-divider").is_some());

    cx.simulate_resize(gpui::size(px(402.), px(874.)));
    let sidebar = cx.debug_bounds("session-sidebar").unwrap();
    assert_eq!(sidebar.size.width, px(402.));
    assert!(cx.debug_bounds("sidebar-divider").is_none());
    let content = cx.debug_bounds("session-pane").unwrap();
    click(cx, "session-drawer-close");
    advance_sidebar_motion(cx, Duration::from_millis(500));
    assert!(cx.debug_bounds("session-sidebar").is_none());
    assert_eq!(cx.debug_bounds("session-pane"), Some(content));
    assert!(cx.debug_bounds("preview").is_none());
    assert!(cx.debug_bounds("conversation-pane").is_some());
    cx.update(|_, app| app.set_reduce_motion(true));
    click(cx, "session-drawer-toggle");
    assert_eq!(cx.debug_bounds("session-sidebar").unwrap().left(), px(0.));
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("session-sidebar").is_none());
    assert_eq!(cx.debug_bounds("session-pane"), Some(content));
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.selection.as_ref().unwrap().name, "worker");
        assert_eq!(
            gui.line_input.as_ref().unwrap().bytes(app).unwrap(),
            b"terminal draft\r"
        );
    });
}

/// The inbox connection is a stand-in. VFS reading and the shared Browser are real.
#[gpui::test]
#[ignore = "requires an isolated VFS cluster state"]
fn phone_conversation_opens_vfs_and_returns_to_the_same_draft(cx: &mut TestAppContext) {
    use crate::{
        platform::WorkspacePlatform,
        workspace::{
            catalog::{DisconnectedCatalog, PeerSessions},
            node_operations::{NodeOperations, NodeTarget},
            Peer,
        },
    };
    use remuda_core::protocol::NodeMetrics;

    struct PhoneInbox(Arc<Mutex<Vec<InboxOp>>>);

    impl Inbox for PhoneInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, request: InboxOp) -> io::Result<Response> {
            let mut requests = self.0.lock().unwrap();
            let sent = requests.iter().any(|op| matches!(op, InboxOp::Send { .. }));
            let mut message = json!({
                "message_id": "peer-answer",
                "thread_id": "thread-root",
                "in_reply_to": "thread-root",
                "from": {"alias": "worker", "kind": "agent"},
                "subject": "Re: Design",
                "created_at": "2026-12-02 20:00:00",
                "text": format!("See [the plan](remuda:///phone/plan.md).\n{}", "Detail\n".repeat(100)),
                "is_read": false,
            });
            let reply = match &request {
                InboxOp::History { .. } => {
                    return Ok(Response::Error("unknown operator mail request".into()))
                }
                InboxOp::List { .. } if sent => json!({ "messages": [message] }),
                InboxOp::List { .. } => json!({ "messages": [] }),
                InboxOp::Open { .. } => {
                    message["is_read"] = json!(true);
                    message
                }
                _ => json!({ "message_id": "thread-root" }),
            };
            requests.push(request);
            Ok(Response::Value(reply.to_string()))
        }
    }

    struct NodeSample;
    impl NodeOperations for NodeSample {
        fn can_force_close(&self, _: &NodeTarget) -> bool {
            false
        }
        fn force_close(&self, _: NodeTarget, _: String, _: String) -> io::Result<Response> {
            unreachable!("acceptance fixture only reads node status")
        }
        fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>> {
            assert!(target == NodeTarget::Peer("peer-node".into()));
            Ok(Some(NodeMetrics {
                age_ms: 0,
                cpu_percent: Some(17),
                memory: None,
                system_disk: None,
                daemon_version: Some("test-paired-daemon".into()),
                cli_version: Some("test-cli".into()),
                host_inventory_in_temp: None,
                host_sockets_in_temp: None,
            }))
        }
    }

    assert!(std::env::var_os("REMUDA_GUI_PHONE_ACCEPTANCE").is_some());
    remuda::drive::store::VfsStore::open_default()
        .unwrap()
        .put(
            "phone/plan.md",
            b"# Shared plan\n\nDecisions for the next run.",
            1,
            "fixture",
        )
        .unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut gui = LocalGui::with_platform(WorkspacePlatform::touch(|window| gpui::Bounds {
            origin: gpui::Point::default(),
            size: window.viewport_size(),
        }));
        gui.catalog = Box::new(DisconnectedCatalog);
        gui.node_operations = Some(Arc::new(NodeSample));
        gui.conversation = WorkspaceConversation::with_inbox(PhoneInbox(Arc::clone(&requests)));
        let focus = cx.focus_handle();
        gui.live_focus = Some(focus.clone());
        gui.documents =
            Some(cx.new(|cx| crate::document::browser::Browser::local(None, focus, cx)));
        let session = |id: &str| Session {
            recovery_id: None,
            name: "worker".into(),
            instance_id: Some(id.into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        };
        gui.catalog_state
            .sessions
            .replace(vec![session("local-instance")]);
        gui.catalog_state.peers = vec![Peer {
            fingerprint: "peer-node".into(),
            label: "Peer node".into(),
            admitted: true,
        }];
        let mut peer = PeerSessions::default();
        peer.observe_rows(Ok::<_, ()>(vec![session("remote-instance")]))
            .unwrap();
        peer.status.state = crate::workspace::cluster_status::Reachability::Reachable;
        gui.catalog_state
            .remote_sessions
            .insert("peer-node".into(), peer);
        gui.catalog_state.pause_peer_worker();
        gui.preview_refresh.select(&Selection {
            peer: None,
            name: "unused".into(),
            instance: "unused".into(),
        });
        gui.preview_refresh.start_now().unwrap();
        gui.preview_refresh.invalidate();
        gui
    });
    cx.simulate_resize(gpui::size(px(402.), px(874.)));
    assert!(cx.debug_bounds("session-sidebar").is_none());
    click(cx, "session-drawer-toggle");
    click(cx, "node-peer-0");
    assert!(cx.debug_bounds("session-sidebar").is_none());
    assert!(cx.debug_bounds("selected-node-status").is_some());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !view.read_with(cx, |gui, _| {
        gui.selected_node_status
            .details_for(&NodeTarget::Peer("peer-node".into()))
            .version_lines()
            .iter()
            .any(|line| line.contains("test-paired-daemon"))
    }) {
        assert!(Instant::now() < deadline, "node sample did not arrive");
        view.update_in(cx, |gui, window, cx| gui.tick(window, cx));
        std::thread::sleep(Duration::from_millis(10));
    }

    click(cx, "session-drawer-toggle");
    assert!(cx.debug_bounds("session-0").is_some());
    click(cx, "peer-session-0-0");
    assert!(cx.debug_bounds("session-sidebar").is_none());
    assert!(cx.debug_bounds("conversation-pane").is_some());
    assert!(cx.debug_bounds("preview").is_none());
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    set_draft(&view, cx, "Create a plan");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .page
            .as_ref()
            .is_some_and(|page| !page.messages.is_empty())
    });
    click(cx, "conversation-open-peer-answer");
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .opened
            .as_ref()
            .is_some_and(|message| message.is_read)
    });
    click(cx, "conversation-reply");
    set_draft(&view, cx, "Proceed with the plan");
    let position = view.update(cx, |gui, _| {
        state(gui)
            .timeline
            .scroll
            .set_offset(gpui::point(px(0.), px(-12.)));
        state(gui).timeline.scroll.offset()
    });
    assert!(position.y < px(0.));
    click(cx, "conversation-document-0");
    wait_for_layout(&view, cx, "browser-document-body");
    click(cx, "local-conversation-tab");
    view.read_with(cx, |gui, app| {
        assert_eq!(
            state(gui).editor.read(app).value().as_ref(),
            "Proceed with the plan"
        );
        assert_eq!(state(gui).timeline.scroll.offset(), position);
        assert_eq!(
            state(gui).timeline.opened.as_ref().unwrap().message_id,
            "peer-answer"
        );
    });

    click(cx, "session-drawer-toggle");
    click(cx, "local-drive-tab");
    wait_for_layout(&view, cx, "drive:remuda:///phone");
    click(cx, "drive:remuda:///phone");
    wait_for_layout(&view, cx, "drive:remuda:///phone/plan.md");
    click(cx, "drive:remuda:///phone/plan.md");
    wait_for_layout(&view, cx, "browser-document-body");
    assert!(cx.debug_bounds("session-sidebar").is_none());
    click(cx, "local-conversation-tab");

    click(cx, "local-terminal-tab");
    assert!(cx.debug_bounds("preview").is_some());
    click(cx, "local-conversation-tab");
    assert!(cx.debug_bounds("conversation-pane").is_some());
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    let requests = requests.lock().unwrap();
    assert!(requests.iter().any(|command| matches!(command, InboxOp::List {
        session, instance_id, node, ..
    } if node.as_deref() == Some("peer-node") && session == "worker" && instance_id == "remote-instance")));
    assert!(requests.iter().any(|command| matches!(command, InboxOp::Reply {
        instance_id, message_id, text, node, ..
    } if node.as_deref() == Some("peer-node") && instance_id == "remote-instance" && message_id == "peer-answer" && text == "Proceed with the plan")));
}

fn wait_for_layout(view: &Entity<LocalGui>, cx: &mut VisualTestContext, selector: &'static str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while cx.debug_bounds(selector).is_none() {
        assert!(Instant::now() < deadline, "missing {selector}");
        view.update_in(cx, |gui, window, cx| {
            gui.tick(window, cx);
            cx.notify();
        });
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn conversation_scrolls_from_recent_topics_and_replies_in_the_open_thread(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;

    struct HistoryInbox(Arc<Mutex<Vec<InboxOp>>>);
    impl Inbox for HistoryInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, request: InboxOp) -> io::Result<Response> {
            let message = |id: &str, thread: &str, body: &str| {
                json!({
                    "message_id": id,
                    "thread_id": thread,
                    "from": {"alias": "agent", "kind": "session", "host": "local", "session": "agent", "instance_id": "test-instance"},
                    "subject": id,
                    "created_at": "2026-12-04T12:00:00Z",
                    "text": body,
                    "is_read": true,
                })
            };
            let response = match &request {
                InboxOp::History {
                    thread_id: None,
                    before_seq: Some(20),
                    ..
                } => {
                    json!({"messages":[message("earlier", "earlier", "Earlier topic")], "newest_seq":19})
                }
                InboxOp::History {
                    thread_id: None,
                    after_seq: None,
                    ..
                } => json!({"messages":[message("recent-reply", "recent", "Most recent reply")],
                           "topics":[{
                               "thread_id":"recent",
                               "root":message("recent", "recent", "Original message\n\n**Second paragraph**"),
                               "reply_count":12,
                               "last_reply_at":"2026-12-04T13:30:00Z"
                           }],
                           "previous_before_seq":20, "newest_seq":20}),
                InboxOp::History {
                    thread_id: Some(thread),
                    after_seq: None,
                    ..
                } => {
                    let mut original = message("recent", thread, "Recent topic");
                    original["is_read"] = json!(false);
                    original["recipients"] = json!([
                        {"role":"to", "address":{"alias":"operator","kind":"operator"}},
                        {"role":"cc", "address":{"alias":"reviewer","kind":"agent"}}
                    ]);
                    json!({"messages":[original], "newest_seq":20})
                }
                InboxOp::History {
                    thread_id: Some(thread),
                    after_seq: Some(20),
                    ..
                } => {
                    json!({"messages":[message("sent-in-thread", thread, "In this thread")], "newest_seq":21})
                }
                InboxOp::History { .. } => json!({"messages":[]}),
                InboxOp::ReplyAll { .. } => json!({"message_id":"sent-in-thread"}),
                _ => return Ok(Response::Error("unexpected request".into())),
            };
            self.0.lock().unwrap().push(request);
            Ok(Response::Value(response.to_string()))
        }
    }

    let requests = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("test-instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(HistoryInbox(requests.clone()));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(600.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| {
        state(gui)
            .timeline
            .page
            .as_ref()
            .is_some_and(|page| page.messages.len() == 2)
    });
    view.read_with(cx, |gui, _| {
        let page = state(gui).timeline.page.as_ref().unwrap();
        assert_eq!(page.messages[0].message_id, "earlier");
        assert_eq!(page.messages[1].message_id, "recent-reply");
        let summary = &page.topics[0];
        assert_eq!(
            summary.root.as_ref().unwrap().text,
            "Original message\n\n**Second paragraph**"
        );
        assert_eq!(summary.reply_count, 12);
    });
    assert!(cx.debug_bounds("conversation-older").is_none());
    let replies = cx.debug_bounds("topic-recent-replies").unwrap();
    let root = cx.debug_bounds("conversation-markdown-body").unwrap();
    assert!(root.bottom() <= replies.top());
    assert!(cx.debug_bounds("conversation-last-reply").is_some());
    click(cx, "topic-recent");
    wait_for(&view, cx, |gui| {
        state(gui).timeline.thread_id.as_deref() == Some("recent")
            && state(gui).timeline.page.is_some()
    });
    for (width, touch) in [(402., true), (1100., false)] {
        view.update(cx, |gui, cx| {
            gui.platform.mobile = touch;
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(width), px(600.)));
        let mark_read = cx.debug_bounds("conversation-open-recent").unwrap().size;
        if touch {
            assert_eq!(mark_read, gpui::size(px(40.), px(40.)));
        } else {
            assert!(mark_read.width < px(40.) && mark_read.height < px(40.));
        }
        for action in [
            "thread-reply-recent",
            "conversation-forward",
            "conversation-reply-all",
        ] {
            let button = cx
                .debug_bounds(action)
                .unwrap_or_else(|| panic!("missing {action}"));
            assert_eq!(button.size, mark_read);
        }
    }
    set_draft(&view, cx, "");
    click(cx, "conversation-draft");
    cx.simulate_keystrokes("shift-enter");
    view.read_with(cx, |gui, app| {
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "\n")
    });
    assert!(!requests.lock().unwrap().iter().any(|op| op.is_write()));

    set_draft(&view, cx, "In this thread");
    view.update_in(cx, |gui, window, cx| {
        state(gui).editor.update(cx, |editor, cx| {
            let end = "In this thread".len();
            editor.set_selected_range(end..end, cx);
            editor.replace_and_mark_text_in_range(None, "ㅎ", Some(1..1), window, cx);
        })
    });
    cx.simulate_keystrokes("enter shift-enter");
    assert!(!requests.lock().unwrap().iter().any(|op| op.is_write()));
    view.update_in(cx, |gui, window, cx| {
        state(gui).editor.update(cx, |editor, cx| {
            assert!(editor.is_composing());
            assert_eq!(editor.value().as_ref(), "In this threadㅎ");
            editor.replace_text_in_range(None, "한", window, cx);
        })
    });
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |gui| {
        state(gui).timeline.page.as_ref().is_some_and(|page| {
            page.messages
                .last()
                .is_some_and(|message| message.message_id == "sent-in-thread")
        })
    });
    assert!(matches!(
        requests.lock().unwrap().iter().filter(|op| op.is_write()).collect::<Vec<_>>().as_slice(),
        [InboxOp::ReplyAll { message_id, text }] if message_id == "recent" && text == "In this thread한"
    ));
    set_draft(&view, cx, "Keep this draft");
    let position = cx.debug_bounds("conversation-pane").unwrap().center();
    let back = gpui::MouseButton::Navigate(gpui::NavigationDirection::Back);
    cx.simulate_mouse_down(position, back, Modifiers::none());
    cx.simulate_mouse_up(position, back, Modifiers::none());
    view.read_with(cx, |gui, app| {
        assert!(state(gui).timeline.thread_id.is_none());
        assert!(state(gui).editor.read(app).value().is_empty());
    });
    click(cx, "topic-recent");
    view.read_with(cx, |gui, app| {
        assert_eq!(
            state(gui).editor.read(app).value().as_ref(),
            "Keep this draft"
        );
    });

    // Both paths share the draft, but their Back buttons belong to their own list.
    cx.simulate_resize(gpui::size(px(1440.), px(700.)));
    open_test_document(&view, cx);
    assert!(cx.debug_bounds("browser-document-body").is_some());
    let local_owner = view.read_with(cx, |gui, _| gui.conversation_owner().unwrap());
    view.update_in(cx, |gui, window, cx| {
        gui.select_threads(window, cx);
        gui.open_thread_from_overview("recent".into(), None, window, cx);
        assert_eq!(gui.conversation_owner().unwrap(), local_owner);
        assert_eq!(gui.thread_back_label().as_deref(), Some("‹ Chat"));
        assert_eq!(
            state(gui).editor.read(cx).value().as_ref(),
            "Keep this draft"
        );
    });
    assert!(cx.debug_bounds("browser-document-body").is_some());
    click(cx, "conversation-back-from-thread");
    view.read_with(cx, |gui, _| {
        assert_eq!(gui.conversation_origin(), Some(ThreadOrigin::Overview));
        assert!(!gui.conversation.overview_thread_open());
    });
    view.update_in(cx, |gui, window, cx| {
        gui.select_conversation(true, window, cx);
        assert_eq!(gui.conversation_owner().unwrap(), local_owner);
        assert_eq!(
            gui.thread_back_label().as_deref(),
            Some("‹ agent Conversation")
        );
        gui.documents
            .as_ref()
            .unwrap()
            .update(cx, |docs, cx| docs.select_document(window, cx));
    });
    assert!(cx.debug_bounds("browser-document-body").is_some());
    click(cx, "conversation-back-from-thread");
    assert!(cx.debug_bounds("browser-document-body").is_some());
    view.read_with(cx, |gui, _| {
        assert!(matches!(
            gui.conversation_owner(),
            Some(ConversationOwner::List(ThreadOrigin::Session(_)))
        ))
    });
    click(cx, "topic-recent");
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.conversation_owner().unwrap(), local_owner);
        assert_eq!(
            state(gui).editor.read(app).value().as_ref(),
            "Keep this draft"
        );
    });
}

#[gpui::test]
fn compact_threads_return_to_both_origins_with_one_draft(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct NavigationInbox(AtomicBool);

    impl Inbox for NavigationInbox {
        fn supports(&self, selection: &Selection) -> bool {
            selection.peer.is_none()
        }

        fn request(&self, request: InboxOp) -> io::Result<Response> {
            let InboxOp::History {
                thread_id,
                after_seq,
                ..
            } = request
            else {
                panic!("unexpected navigation request: {request:?}");
            };
            let message = |id: &str, time: &str, read: bool| {
                json!({
                    "message_id": id, "thread_id": id,
                    "from": {"alias": "design-review", "kind": "agent", "host": "local",
                             "session": "design-review", "instance_id": "exact-session"},
                    "subject": id, "created_at": time,
                    "text": "Shared thread", "is_read": read,
                })
            };
            let response = if let Some(thread) = thread_id {
                if thread == "design" {
                    self.0.store(true, Ordering::SeqCst);
                } else {
                    assert_eq!(thread, "next");
                }
                json!({
                    "messages": [message(&thread, "2026-12-06T14:00:00Z", true)],
                    "newest_seq": 14,
                    "thread_unread_count": 0,
                })
            } else if after_seq.is_some() {
                json!({"messages": [], "newest_seq": 14})
            } else {
                let read = self.0.load(Ordering::SeqCst);
                let design = message("design", "2026-12-06T14:00:00Z", read);
                json!({
                    "messages": [message("next", "2026-12-06T13:00:00Z", false), design.clone()],
                    "newest_seq": 14,
                    "topics": [{
                        "thread_id": "design", "root": design,
                        "reply_count": 12, "unread_count": if read { 0 } else { 13 },
                    }],
                })
            };
            Ok(Response::Value(response.to_string()))
        }
    }

    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "design-review".into(),
                instance_id: Some("exact-session".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.platform.mobile = true;
        let focus = cx.focus_handle();
        gui.documents =
            Some(cx.new(|cx| crate::document::browser::Browser::local(None, focus, cx)));
        gui.conversation =
            WorkspaceConversation::with_inbox(NavigationInbox(AtomicBool::new(false)));
        gui
    });
    cx.simulate_resize(gpui::size(px(402.), px(874.)));
    click(cx, "session-drawer-toggle");
    advance_sidebar_motion(cx, Duration::from_millis(250));
    click(cx, "local-threads-tab");
    advance_sidebar_motion(cx, Duration::from_millis(250));
    wait_for_layout(&view, cx, "overview-thread-default-design");
    click(cx, "threads-unread");
    view.read_with(cx, |gui, _| {
        let overview = gui
            .conversation
            .origin_state(&ThreadOrigin::Overview)
            .unwrap();
        assert_eq!(
            overview.timeline.page.as_ref().unwrap().topics[0].unread_count,
            Some(13)
        );
    });
    click(cx, "overview-thread-default-design");
    wait_for_layout(&view, cx, "overview-view-session");
    let initial = view.read_with(cx, |gui, _| gui.conversation_owner().unwrap());

    click(cx, "conversation-draft");
    cx.simulate_keystrokes("d r a f t");
    assert!(
        view.read_with(cx, |gui, app| state(gui).editor.read(app).value().as_ref()
            == "draft")
    );

    view.update_in(cx, |gui, window, cx| {
        gui.documents
            .as_ref()
            .unwrap()
            .update(cx, |docs, cx| docs.seed_test_document(window, cx));
        cx.notify();
    });
    assert!(cx.debug_bounds("browser-document-body").is_some());
    click(cx, "workspace-document-back");
    assert!(cx.debug_bounds("browser-document-body").is_none());
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.thread_back_label().as_deref(), Some("‹ Chat"));
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "draft");
    });

    click(cx, "overview-view-session");
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.conversation_owner().unwrap(), initial);
        assert_eq!(
            gui.thread_back_label().as_deref(),
            Some("‹ design-review Conversation")
        );
        assert_eq!(gui.selection.as_ref().unwrap().instance, "exact-session");
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "draft");
        assert!(gui.live.is_none());
    });
    click(cx, "conversation-back-from-thread");
    wait_for_layout(&view, cx, "topic-design");
    assert!(view.read_with(cx, |gui, _| state(gui).timeline.thread_id.is_none()));

    click(cx, "session-drawer-toggle");
    advance_sidebar_motion(cx, Duration::from_millis(250));
    click(cx, "local-threads-tab");
    advance_sidebar_motion(cx, Duration::from_millis(250));
    assert!(view.read_with(cx, |gui, _| gui.conversation_owner().unwrap() == initial));
    // This is the same action the Android system Back adapter invokes.
    view.update_in(cx, |gui, window, cx| assert!(gui.navigate_back(window, cx)));
    wait_for_layout(&view, cx, "overview-thread-default-next");
    assert!(cx.debug_bounds("overview-thread-default-design").is_none());
    assert_eq!(
        view.read_with(cx, |gui, _| gui.overview_unread_badge())
            .as_deref(),
        Some("1")
    );
    cx.update(|window, app| {
        window.simulate_next_frame(app);
        window.draw(app).clear(app);
    });
    let keystroke = cx
        .update(|_, app| gpui::Keystroke::parse_with_os("enter", app.platform_info().os).unwrap());
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    assert!(view.read_with(cx, |gui, _| {
        matches!(gui.conversation_owner(), Some(ConversationOwner::Thread(key)) if key.id == "next")
    }));
    view.update_in(cx, |gui, window, cx| assert!(gui.navigate_back(window, cx)));
    click(cx, "threads-all");
    click(cx, "overview-thread-default-design");
    view.read_with(cx, |gui, app| {
        assert_eq!(gui.conversation_owner().unwrap(), initial);
        assert_eq!(state(gui).editor.read(app).value().as_ref(), "draft");
    });
}

#[gpui::test]
fn threads_overview_sends_to_the_recorded_reply_target(cx: &mut TestAppContext) {
    struct ReplyInbox {
        writes: Arc<Mutex<Vec<InboxOp>>>,
        scoped_replies: Arc<Mutex<Vec<(String, InboxOp)>>>,
        admissions: Arc<Mutex<Vec<InboxOp>>>,
    }

    impl Inbox for ReplyInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("the thread operations must stay pinned to their mailbox");
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            Ok(inbox::InboxRoutes {
                local_home: Some("mailbox".into()),
                ..Default::default()
            })
        }

        fn request_at(
            &self,
            target: &str,
            op: InboxOp,
            request_id: Option<&str>,
        ) -> io::Result<Response> {
            assert_eq!(target, "mailbox");
            let operator = json!({"alias": "operator", "kind": "operator", "host": "local"});
            let remote = json!({"alias": "remote-agent-with-a-long-display-name-".repeat(12), "kind": "session",
                "host": "cluster:peer", "session": "remote-agent", "instance_id": "original-instance"});
            let local = json!({"alias": "local-agent", "kind": "session",
                "host": "local", "session": "local-agent", "instance_id": "local-instance"});
            let message = |id: &str, thread: &str, from: &_, to: &_, time: &str| {
                json!({"message_id": id, "thread_id": thread, "from": from, "to": to,
                    "subject": thread, "created_at": time, "text": id, "is_read": true})
            };
            let root = message(
                "direct",
                "direct",
                &operator,
                &remote,
                "2026-12-07T00:00:01Z",
            );
            let answer = message(
                "answer",
                "direct",
                &remote,
                &operator,
                "2026-12-07T00:00:02Z",
            );
            let mut group = message(
                "first-visible",
                "group",
                &local,
                &operator,
                "2026-12-07T00:00:03Z",
            );
            group["in_reply_to"] = json!("group");
            group["recipients"] = json!([
                {"role": "to", "address": operator},
                {"role": "cc", "address": remote}
            ]);
            let mut local_reply =
                message("narrow", "group", &local, &operator, "2026-12-07T00:00:04Z");
            local_reply["in_reply_to"] = json!("first-visible");
            let mut remote_reply = message(
                "other-narrow",
                "group",
                &remote,
                &operator,
                "2026-12-07T00:00:05Z",
            );
            remote_reply["in_reply_to"] = json!("first-visible");
            let response = match op {
                InboxOp::History {
                    thread_id,
                    after_seq,
                    ..
                } => {
                    if thread_id.is_none() && after_seq.is_none() {
                        json!({"messages": [root, answer, local_reply, remote_reply], "newest_seq": 5,
                            "topics": [{"thread_id": "group", "root": null, "first_visible": local_reply, "reply_count": 2}]})
                    } else {
                        let messages = match thread_id.as_deref() {
                            _ if after_seq.is_some() => vec![],
                            Some("direct") => vec![root, answer],
                            Some("group") => vec![local_reply, remote_reply],
                            _ => panic!("unexpected thread"),
                        };
                        let topics = if thread_id.as_deref() == Some("group") && after_seq.is_none()
                        {
                            let mut anchor = group;
                            anchor["text"] = json!("");
                            json!([{"thread_id": "group", "reply_anchor": anchor, "reply_count": 2}])
                        } else {
                            json!([])
                        };
                        json!({"messages": messages, "newest_seq": 5, "topics": topics})
                    }
                }
                InboxOp::Reply { .. } | InboxOp::ReplyAll { .. } => {
                    assert!(request_id.is_some());
                    self.writes.lock().unwrap().push(op);
                    json!({"message_id": "sent"})
                }
                InboxOp::ThreadSend { .. } => {
                    assert!(request_id.is_some());
                    self.admissions.lock().unwrap().push(op);
                    json!({"message_id": "admitted"})
                }
                InboxOp::ReplyMany { .. } => {
                    let mut replies = self.scoped_replies.lock().unwrap();
                    replies.push((request_id.unwrap().to_owned(), op));
                    match replies.len() {
                        1 => {
                            return Ok(Response::error(
                                "Upgrade Butler to reply to multiple recipients",
                            ))
                        }
                        2 => return Ok(Response::Uncertain),
                        _ => json!({"message_id": "sent"}),
                    }
                }
                _ => panic!("unexpected overview request: {op:?}"),
            };
            Ok(Response::Value(response.to_string()))
        }
    }

    let writes = Arc::new(Mutex::new(Vec::new()));
    let scoped_replies = Arc::new(Mutex::new(Vec::new()));
    let admissions = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.conversation = WorkspaceConversation::with_inbox(ReplyInbox {
            writes: writes.clone(),
            scoped_replies: scoped_replies.clone(),
            admissions: admissions.clone(),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(780.)));
    click(cx, "local-threads-tab");
    wait_for_layout(&view, cx, "overview-thread-mailbox-direct");
    click(cx, "overview-thread-mailbox-direct");
    wait_for_layout(&view, cx, "conversation-composer-recipient");
    assert!(cx.debug_bounds("overview-reply-to-sender").is_none());
    set_draft(&view, cx, "direct reply");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    assert_eq!(
        writes.lock().unwrap().as_slice(),
        &[InboxOp::Reply {
            session: "remote-agent".into(),
            instance_id: "original-instance".into(),
            node: Some("peer".into()),
            message_id: "answer".into(),
            text: "direct reply".into(),
        }]
    );

    click(cx, "conversation-back-from-thread");
    click(cx, "overview-thread-mailbox-group");
    wait_for_layout(&view, cx, "group-reply-all");
    assert!(cx.debug_bounds("overview-reply-to-sender").is_none());
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    set_draft(&view, cx, "group reply");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    assert_eq!(
        writes.lock().unwrap()[1],
        InboxOp::ReplyAll {
            message_id: "first-visible".into(),
            text: "group reply".into(),
        }
    );

    set_draft(&view, cx, "private reply");
    cx.simulate_resize(gpui::size(px(360.), px(780.)));
    advance_sidebar_motion(cx, Duration::from_millis(200));
    click(cx, "group-reply-to");
    wait_for_layout(&view, cx, "group-reply-recipient-1");
    let picker = cx.debug_bounds("group-reply-recipient-list").unwrap();
    let candidate = cx.debug_bounds("group-reply-recipient-1").unwrap();
    assert!(picker.left() >= px(0.));
    assert!(picker.right() <= px(360.));
    assert!(candidate.left() >= picker.left());
    assert!(candidate.right() <= picker.right());
    click(cx, "group-reply-recipient-1");
    cx.simulate_resize(gpui::size(px(1100.), px(780.)));
    advance_sidebar_motion(cx, Duration::from_millis(200));
    view.read_with(cx, |gui, app| {
        let conversation = state(gui);
        assert_eq!(
            conversation.editor.read(app).value().as_ref(),
            "private reply"
        );
        let recipient = conversation
            .reply_to
            .as_ref()
            .unwrap()
            .selected_recipient
            .as_ref()
            .unwrap();
        assert_eq!(recipient.name, "remote-agent");
    });

    click(cx, "group-reply-all");
    assert!(view.read_with(cx, |gui, app| {
        state(gui).reply_to.is_none()
            && state(gui).editor.read(app).value().as_ref() == "private reply"
    }));
    click(cx, "group-reply-to");
    wait_for_layout(&view, cx, "group-reply-recipient-1");
    click(cx, "group-reply-recipient-1");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    assert_eq!(
        writes.lock().unwrap()[2],
        InboxOp::Reply {
            session: "remote-agent".into(),
            instance_id: "original-instance".into(),
            node: Some("peer".into()),
            message_id: "first-visible".into(),
            text: "private reply".into(),
        }
    );

    let prefix = "한🙂 ";
    set_draft(&view, cx, "한🙂 끝");
    click(cx, "conversation-draft");
    view.update_in(cx, |gui, _, cx| {
        state(gui).editor.update(cx, |editor, cx| {
            editor.set_selected_range(prefix.len()..prefix.len(), cx);
        });
    });
    cx.simulate_input("@rem");
    wait_for_layout(&view, cx, "mention-recipient-0");
    assert!(cx.debug_bounds("mention-recipient-1").is_none());
    view.update_in(cx, |gui, window, cx| {
        state(gui).editor.update(cx, |editor, cx| {
            editor.replace_and_mark_text_in_range(None, "o", Some(1..1), window, cx);
        });
    });
    assert!(cx.debug_bounds("mention-menu").is_none());
    cx.simulate_keystrokes("enter");
    view.update_in(cx, |gui, window, cx| {
        state(gui).editor.update(cx, |editor, cx| {
            assert!(editor.tokens().is_empty());
            assert!(editor.is_composing());
            editor.unmark_text(window, cx);
        });
    });
    wait_for_layout(&view, cx, "mention-recipient-0");
    click(cx, "mention-recipient-0");
    view.read_with(cx, |gui, app| {
        let draft = state(gui).editor.read(app);
        assert_eq!(draft.value().as_ref(), "한🙂 @remote-agent:peer 끝");
        assert_eq!(draft.tokens().len(), 1);
    });
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    assert_eq!(
        writes.lock().unwrap()[3],
        InboxOp::Reply {
            session: "remote-agent".into(),
            instance_id: "original-instance".into(),
            node: Some("peer".into()),
            message_id: "first-visible".into(),
            text: "한🙂 @remote-agent:peer 끝".into(),
        }
    );

    cx.simulate_input("To all @");
    wait_for_layout(&view, cx, "mention-recipient-1");
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("mention-menu").is_none());
    cx.simulate_keystrokes("backspace");
    cx.simulate_input("@");
    cx.simulate_keystrokes("down enter");
    view.update_in(cx, |gui, _, cx| {
        state(gui).editor.update(cx, |editor, cx| {
            let end = editor.tokens()[0].range().end;
            editor.set_selected_range(end..end, cx);
        });
    });
    assert_eq!(writes.lock().unwrap().len(), 4);
    cx.simulate_keystrokes("backspace");
    let shortcut = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.simulate_keystrokes(&format!("{shortcut}-z"));
    assert!(view.read_with(cx, |gui, app| state(gui).reply_context(app).is_some()));
    cx.simulate_keystrokes("backspace");
    view.update_in(cx, |_, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("@remote-agent:peer".into()));
    });
    cx.simulate_keystrokes(&format!("{shortcut}-v"));
    view.read_with(cx, |gui, app| {
        let draft = state(gui).editor.read(app);
        assert!(draft.tokens().is_empty());
        assert!(state(gui).reply_context(app).is_none());
    });
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    assert!(
        matches!(&writes.lock().unwrap()[4], InboxOp::ReplyAll { message_id, text }
        if message_id == "first-visible" && text.trim() == "To all @remote-agent:peer")
    );

    click(cx, "conversation-draft");
    cx.simulate_input("Both @loc");
    wait_for_layout(&view, cx, "mention-recipient-0");
    click(cx, "mention-recipient-0");
    cx.simulate_input("@");
    wait_for_layout(&view, cx, "mention-recipient-0");
    assert!(cx.debug_bounds("mention-recipient-1").is_none());
    cx.simulate_input("rem");
    cx.simulate_keystrokes("enter");
    view.update_in(cx, |gui, _, cx| {
        state(gui).editor.update(cx, |editor, cx| {
            let end = editor.tokens()[1].range().end;
            editor.set_selected_range(end..end, cx);
        });
    });
    cx.simulate_keystrokes("backspace");
    view.read_with(cx, |gui, app| {
        let (_, target) = state(gui).reply_context(app).unwrap();
        assert_eq!(target.unwrap().name, "local-agent");
        assert_eq!(state(gui).editor.read(app).tokens().len(), 1);
    });
    cx.simulate_keystrokes("end");
    cx.simulate_input("@rem");
    cx.simulate_keystrokes("enter");
    view.update_in(cx, |_, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            "copy @other-agent:peer-b".into(),
        ));
    });
    cx.simulate_keystrokes(&format!("{shortcut}-v"));
    let draft = view.read_with(cx, |gui, app| state(gui).editor.read(app).value());
    assert!(draft.contains("@local-agent") && draft.contains("@remote-agent:peer"));
    assert!(draft.ends_with("copy @other-agent:peer-b"));
    assert!(cx.debug_bounds("mention-menu").is_none());
    cx.simulate_keystrokes("enter");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text)
            == Some("Upgrade Butler to reply to multiple recipients")
    });
    assert_eq!(
        view.read_with(cx, |gui, app| state(gui).editor.read(app).value()),
        draft
    );
    click(cx, "conversation-send");
    wait_for_layout(&view, cx, "conversation-retry-send");
    click(cx, "conversation-retry-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
    assert_eq!(writes.lock().unwrap().len(), 5);
    let replies = scoped_replies.lock().unwrap();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[1], replies[2]);
    use inbox::{GroupRecipient, RecipientRole};
    assert_eq!(
        replies[2].1,
        InboxOp::ReplyMany {
            message_id: "first-visible".into(),
            text: draft.to_string(),
            recipients: vec![
                GroupRecipient {
                    session: "local-agent".into(),
                    instance_id: "local-instance".into(),
                    node: None,
                    role: RecipientRole::To
                },
                GroupRecipient {
                    session: "remote-agent".into(),
                    instance_id: "original-instance".into(),
                    node: Some("peer".into()),
                    role: RecipientRole::To
                },
            ],
        }
    );
    drop(replies);

    view.update_in(cx, |gui, _, _| {
        gui.catalog_state.sessions.replace(vec![Session {
            recovery_id: None,
            name: "new-agent".into(),
            instance_id: Some("new-instance".into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: Default::default(),
            leader: None,
            remote_leader: None,
        }]);
    });
    for (thread, parent) in [("group", "first-visible"), ("direct", "answer")] {
        if thread == "direct" {
            click(cx, "conversation-back-from-thread");
            click(cx, "overview-thread-mailbox-direct");
            wait_for_layout(&view, cx, "conversation-composer-recipient");
        }
        click(cx, "conversation-draft");
        cx.simulate_input("Please join @new");
        wait_for_layout(&view, cx, "mention-recipient-0");
        click(cx, "mention-recipient-0");
        assert_eq!(
            view.read_with(cx, |gui, app| {
                state(gui)
                    .editor
                    .read(app)
                    .value()
                    .as_ref()
                    .trim()
                    .to_owned()
            }),
            "Please join @new-agent"
        );
        click(cx, "conversation-send");
        wait_for(&view, cx, |gui| {
            state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
        });
        let writes = admissions.lock().unwrap();
        let Some(InboxOp::ThreadSend {
            message_id,
            text,
            recipients,
        }) = writes.last()
        else {
            panic!("typed mention did not submit an admission");
        };
        assert_eq!(message_id, parent);
        assert_eq!(text.trim(), "Please join @new-agent");
        assert_eq!(recipients.len(), 1);
        assert_eq!(recipients[0].instance_id, "new-instance");
    }
    assert_eq!(admissions.lock().unwrap().len(), 2);
}

#[gpui::test]
fn compact_chat_starts_without_a_selection_and_retries_the_same_delivery(cx: &mut TestAppContext) {
    type Writes = Arc<Mutex<Vec<(String, String, InboxOp)>>>;
    struct ChatInbox(Writes);

    impl Inbox for ChatInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("Chat must use the authenticated operator mailbox");
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            Ok(inbox::InboxRoutes {
                local_home: Some("owner-home".into()),
                destinations: vec!["another-node".into()],
                ..Default::default()
            })
        }

        fn request_at(
            &self,
            target: &str,
            operation: InboxOp,
            request_id: Option<&str>,
        ) -> io::Result<Response> {
            let payload = match operation {
                InboxOp::History { .. } => json!({"messages": []}),
                InboxOp::SendMany { .. } => {
                    let mut writes = self.0.lock().unwrap();
                    writes.push((target.into(), request_id.unwrap().into(), operation));
                    if writes.len() == 1 {
                        return Ok(Response::Uncertain);
                    }
                    json!({"message_id": "new-chat", "delivery": "queued"})
                }
                _ => panic!("unexpected Chat request: {operation:?}"),
            };
            Ok(Response::Value(payload.to_string()))
        }
    }

    let writes = Writes::default();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.platform.mobile = true;
        gui.conversation = WorkspaceConversation::with_inbox(ChatInbox(writes.clone()));
        gui.catalog_state.sessions.replace(
            ["alpha", "beta"]
                .into_iter()
                .map(|name| Session {
                    recovery_id: None,
                    name: name.into(),
                    instance_id: Some(format!("{name}-instance")),
                    alive: true,
                    unavailable: false,
                    mouse_tracking: false,
                    decoration: Default::default(),
                    leader: None,
                    remote_leader: None,
                })
                .collect(),
        );
        gui
    });
    cx.simulate_resize(gpui::size(px(402.), px(874.)));
    click(cx, "session-drawer-toggle");
    advance_sidebar_motion(cx, Duration::from_millis(250));
    click(cx, "local-threads-tab");
    advance_sidebar_motion(cx, Duration::from_millis(250));
    wait_for_layout(&view, cx, "chat-new");
    click(cx, "chat-new");
    assert!(view.read_with(cx, |gui, _| gui.conversation.composing_chat));
    wait_for_layout(&view, cx, "chat-recipient-filter");
    click(cx, "chat-recipient-filter");
    cx.simulate_keystrokes("a l p h a");
    assert!(cx.debug_bounds("group-recipient-1-To").is_none());
    click(cx, "group-recipient-0-To");
    click(cx, "chat-recipient-filter");
    cx.simulate_keystrokes("backspace backspace backspace backspace backspace");
    click(cx, "group-recipient-1-CC");
    set_draft(&view, cx, "check the recipients");
    view.update_in(cx, |gui, window, cx| assert!(gui.navigate_back(window, cx)));
    wait_for_layout(&view, cx, "chat-new");
    click(cx, "chat-new");
    wait_for_layout(&view, cx, "conversation-send");
    assert!(view.read_with(cx, |gui, app| {
        gui.selection.is_none()
            && state(gui).editor.read(app).value().as_ref() == "check the recipients"
    }));
    click(cx, "conversation-send");
    wait_for_layout(&view, cx, "conversation-retry-send");
    click(cx, "conversation-retry-send");
    wait_for(&view, cx, |gui| {
        state(gui).timeline.thread_id.as_deref() == Some("new-chat")
            && state(gui).notice.as_ref().map(Notice::text) == Some("Message queued for delivery")
            && !gui.conversation.composing_chat
    });
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0], writes[1]);
    assert_eq!(writes[0].0, "owner-home");
    assert_eq!(
        serde_json::to_value(&writes[0].2).unwrap(),
        json!({"kind": "send_many", "text": "check the recipients", "recipients": [
            {"session": "alpha", "instance_id": "alpha-instance", "role": "to"},
            {"session": "beta", "instance_id": "beta-instance", "role": "cc"}
        ]})
    );
}

#[gpui::test]
fn new_topic_reuses_current_participants_without_consuming_the_reply_draft(
    cx: &mut TestAppContext,
) {
    type Writes = Arc<Mutex<Vec<(String, InboxOp)>>>;
    struct TopicInbox(Writes);
    impl Inbox for TopicInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("the topic needs an authenticated mailbox")
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            Ok(inbox::InboxRoutes {
                local_home: Some("home".into()),
                destinations: vec!["origin".into()],
                ..Default::default()
            })
        }

        fn supports_attachments(&self) -> bool {
            true
        }

        fn store_attachment(&self, _: &str, _: &[u8]) -> Result<String, String> {
            Ok("remuda:///conversation-attachments/hash/retained.png".into())
        }

        fn request_at(
            &self,
            target: &str,
            request: InboxOp,
            request_id: Option<&str>,
        ) -> io::Result<Response> {
            let sender = json!({"alias": "butler", "kind": "session", "host": "local",
                "session": "butler", "instance_id": "origin-butler"});
            let peer = json!({"alias": "butler", "kind": "session", "host": "cluster:peer",
                "session": "butler", "instance_id": "peer-butler"});
            let operator = json!({"alias": "operator", "kind": "operator", "host": "local"});
            let root = json!({"message_id": "original", "thread_id": "original", "from": sender,
                "subject": "Original topic", "created_at": "2026-12-07T00:00:01Z", "text": "root",
                "is_read": true, "recipients": [{"role": "to", "address": operator},
                {"role": "cc", "address": peer}]});
            let narrow = json!({"message_id": "narrow", "thread_id": "original", "from": operator,
                "in_reply_to": "original", "subject": "Original topic", "created_at": "2026-12-07T00:00:02Z",
                "text": "private", "is_read": true, "recipients": [{"role": "to", "address": sender}]});
            let body = match request {
                InboxOp::History { .. } if target == "home" => json!({"messages": []}),
                InboxOp::History {
                    thread_id: None, ..
                } if self.0.lock().unwrap().len() == 2 => {
                    let next = json!({"message_id": "new-topic", "thread_id": "new-topic", "from": operator,
                        "subject": "second", "created_at": "2026-12-07T00:00:03Z",
                        "text": "separate discussion", "is_read": true});
                    json!({"messages": [next], "newest_seq": 3})
                }
                InboxOp::History {
                    after_seq: Some(_), ..
                } => json!({"messages": []}),
                InboxOp::History {
                    thread_id: None, ..
                } => json!({"messages": [narrow],
                    "topics": [{"thread_id": "original", "root": root, "reply_count": 1}], "newest_seq": 2}),
                InboxOp::History { .. } => json!({"messages": [narrow], "newest_seq": 2}),
                InboxOp::ThreadRoster { message_id } => {
                    assert_eq!(target, "origin");
                    assert_eq!(message_id, "original");
                    json!({"revision": 3, "can_manage": true, "members": [
                        {"session": "operator", "node": "origin"},
                        {"session": "butler", "node": "origin", "instance_id": "origin-butler"},
                        {"session": "new-butler", "node": "new-node", "instance_id": "new-butler-instance"},
                        {"session": "pending", "node": "other", "instance_id": "pending-instance", "pending": true}
                    ]})
                }
                InboxOp::SendMany { .. } => {
                    assert_eq!(target, "origin");
                    let mut writes = self.0.lock().unwrap();
                    writes.push((request_id.unwrap().into(), request));
                    if writes.len() == 1 {
                        return Ok(Response::Uncertain);
                    }
                    json!({"message_id": "new-topic"})
                }
                _ => panic!("unexpected group topic request: {request:?}"),
            };
            Ok(Response::Value(body.to_string()))
        }
    }

    let writes = Writes::default();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.conversation = WorkspaceConversation::with_inbox(TopicInbox(writes.clone()));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(780.)));
    click(cx, "local-threads-tab");
    wait_for_layout(&view, cx, "overview-thread-origin-original");
    click(cx, "overview-thread-origin-original");
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    set_draft(&view, cx, "keep this reply");
    view.update_in(cx, |gui, window, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            b"\x89PNG\r\n\x1a\nfixture".to_vec(),
        )));
        assert!(gui.paste_conversation_image(window, cx));
    });
    wait_for(&view, cx, |gui| state(gui).attachments.len() == 1);

    let open_topic = |cx: &mut VisualTestContext| {
        if cx.debug_bounds("conversation-new-topic").is_none() {
            click(cx, "conversation-more");
            wait_for_layout(&view, cx, "conversation-participants");
            click(cx, "conversation-participants");
        }
        wait_for_layout(&view, cx, "conversation-new-topic");
        click(cx, "conversation-new-topic");
        wait_for_layout(&view, cx, "conversation-subject");
    };
    let verify_original_draft = |cx: &mut VisualTestContext| {
        view.read_with(cx, |gui, app| {
            let original = state(gui);
            assert_eq!(original.timeline.thread_id.as_deref(), Some("original"));
            assert_eq!(
                original.editor.read(app).value().as_ref(),
                "keep this reply"
            );
            assert_eq!(original.attachments.len(), 1);
            assert!(original.timeline.reveal_sent.is_none() && !original.unconfirmed);
            assert!(original.group.is_none());
        });
    };
    open_topic(cx);
    assert!(view.read_with(cx, |gui, app| {
        state(gui).editor.read(app).value().is_empty() && state(gui).attachments.is_empty()
    }));
    click(cx, "conversation-cancel-group");
    verify_original_draft(cx);

    open_topic(cx);
    set_draft(&view, cx, "separate discussion");
    click(cx, "conversation-send");
    assert!(!view.read_with(cx, |gui, _| gui.conversation.mail_pending));
    click(cx, "conversation-subject");
    cx.simulate_keystrokes("s e c o n d");
    click(cx, "conversation-send");
    wait_for_layout(&view, cx, "conversation-retry-send");
    view.update_in(cx, |gui, window, cx| assert!(gui.navigate_back(window, cx)));
    verify_original_draft(cx);
    open_topic(cx);
    click(cx, "conversation-retry-send");
    wait_for_layout(&view, cx, "conversation-topic-done");
    click(cx, "conversation-topic-done");
    verify_original_draft(cx);
    click(cx, "conversation-back-from-thread");
    wait_for_layout(&view, cx, "overview-thread-origin-new-topic");
    wait_for_layout(&view, cx, "overview-thread-origin-original");

    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0], writes[1]);
    assert_eq!(
        serde_json::to_value(&writes[0].1).unwrap(),
        json!({"kind": "send_many",
            "recipients": [
                {"session": "butler", "instance_id": "origin-butler", "role": "to"},
                {"session": "new-butler", "instance_id": "new-butler-instance", "node": "new-node", "role": "to"},
            ],
            "text": "separate discussion", "subject": "second"})
    );
}

#[gpui::test]
fn reading_thread_participants_keeps_the_existing_reply_draft(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RosterInbox(Arc<AtomicUsize>);

    impl Inbox for RosterInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            Ok(inbox::InboxRoutes {
                local_home: Some("home".into()),
                destinations: vec!["writer".into()],
                ..Default::default()
            })
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("thread must use its recorded mailbox")
        }

        fn request_at(
            &self,
            target: &str,
            operation: InboxOp,
            request_id: Option<&str>,
        ) -> io::Result<Response> {
            let body = match operation {
                InboxOp::History { .. } if target == "home" => json!({"messages": []}),
                InboxOp::History { .. } => json!({"newest_seq": 1, "messages": [{
                    "message_id": "root", "thread_id": "root", "subject": "Managed topic",
                    "created_at": "2026-12-07T00:01:00Z", "text": "first message", "is_read": true,
                    "from": {"alias": "operator", "kind": "operator", "host": "local"},
                    "recipients": [{"role": "to", "address": {"alias": "agent", "kind": "session",
                        "host": "cluster:home", "session": "agent", "instance_id": "current"}}],
                }]}),
                InboxOp::ThreadRoster { message_id } => {
                    assert_eq!(
                        (target, message_id.as_str(), request_id),
                        ("writer", "root", None)
                    );
                    if self.0.fetch_add(1, Ordering::SeqCst) == 1 {
                        return Ok(Response::error("Butler managed threads are unavailable"));
                    }
                    json!({"revision": 1, "can_manage": false, "members": [{"session": "operator"}]})
                }
                _ => panic!("opening participants must not write: {operation:?}"),
            };
            Ok(Response::Value(body.to_string()))
        }
    }

    let reads = Arc::new(AtomicUsize::new(0));
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.conversation = WorkspaceConversation::with_inbox(RosterInbox(reads.clone()));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(820.)));
    click(cx, "local-threads-tab");
    wait_for_layout(&view, cx, "overview-thread-writer-root");
    click(cx, "overview-thread-writer-root");
    wait_for_layout(&view, cx, "group-reply-all");
    set_draft(&view, cx, "keep this draft");
    click(cx, "conversation-more");
    wait_for_layout(&view, cx, "conversation-participants");
    click(cx, "conversation-participants");
    for count in 1..=3 {
        wait_for(&view, cx, |gui| {
            !gui.conversation.mail_pending && reads.load(Ordering::SeqCst) == count
        });
        assert!(
            view.read_with(cx, |gui, app| state(gui).editor.read(app).value().as_ref()
                == "keep this draft")
        );
        if count < 3 {
            click(cx, "thread-participants-refresh");
        }
    }
    click(cx, "thread-participants-close");
    assert!(cx.debug_bounds("group-reply-all").is_some());
}

#[gpui::test]
fn thread_roster_routes_to_and_cc_then_removes_without_consuming_the_draft(
    cx: &mut TestAppContext,
) {
    type Writes = Arc<Mutex<Vec<(String, InboxOp)>>>;
    struct ManagedInbox(Writes);

    impl Inbox for ManagedInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            Ok(inbox::InboxRoutes {
                local_home: Some("home".into()),
                destinations: vec!["writer".into()],
                ..Default::default()
            })
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("thread must use its recorded mailbox")
        }

        fn request_at(
            &self,
            target: &str,
            op: InboxOp,
            request_id: Option<&str>,
        ) -> io::Result<Response> {
            let root = json!({"message_id": "root", "thread_id": "root", "subject": "Managed topic",
                "created_at": "2026-12-07T00:01:00Z", "text": "first message", "is_read": true,
                "from": {"alias": "operator", "kind": "operator", "host": "local"},
                "recipients": [{"role": "to", "address": {"alias": "active", "kind": "session",
                    "host": "cluster:home", "session": "active", "instance_id": "active-instance"}}]});
            let roster = |revision| {
                let mut members = vec![
                    json!({"session": "operator"}),
                    json!({"session": "active", "node": "home", "instance_id": "active-instance"}),
                ];
                if revision == 2 {
                    members.push(json!({"session": "invite", "node": "home", "instance_id": "invite-instance"}));
                }
                json!({"revision": revision, "can_manage": true, "members": members})
            };
            let body = match &op {
                InboxOp::History { .. } if target == "home" => json!({"messages": []}),
                InboxOp::History { .. } => json!({"messages": [root], "newest_seq": 1}),
                InboxOp::ThreadRoster { message_id } => {
                    assert_eq!(
                        (target, message_id.as_str(), request_id),
                        ("writer", "root", None)
                    );
                    roster(if self.0.lock().unwrap().is_empty() {
                        1
                    } else {
                        2
                    })
                }
                InboxOp::ThreadSend { .. }
                | InboxOp::ThreadRemove { .. }
                | InboxOp::ReplyAll { .. } => {
                    assert_eq!(target, "writer");
                    let mut writes = self.0.lock().unwrap();
                    writes.push((request_id.unwrap().to_owned(), op.clone()));
                    if writes.len() == 1 {
                        return Ok(Response::error(
                            "runtime error: thread participation is being prepared; try again shortly\nstack traceback:",
                        ));
                    }
                    if writes.len() == 2 {
                        return Ok(Response::Uncertain);
                    }
                    if matches!(op, InboxOp::ThreadRemove { .. }) {
                        roster(3)
                    } else {
                        json!({"message_id": "sent"})
                    }
                }
                _ => panic!("unexpected managed inbox operation: {op:?}"),
            };
            Ok(Response::Value(body.to_string()))
        }
    }

    let writes = Writes::default();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.catalog_state.sessions.replace(
            ["active", "invite", "observer"]
                .into_iter()
                .map(|name| Session {
                    recovery_id: None,
                    name: name.into(),
                    instance_id: Some(format!("{name}-instance")),
                    alive: true,
                    unavailable: false,
                    mouse_tracking: false,
                    decoration: None,
                    leader: None,
                    remote_leader: None,
                })
                .collect(),
        );
        gui.conversation = WorkspaceConversation::with_inbox(ManagedInbox(writes.clone()));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(820.)));
    click(cx, "local-threads-tab");
    wait_for_layout(&view, cx, "overview-thread-writer-root");
    click(cx, "overview-thread-writer-root");
    wait_for_layout(&view, cx, "group-reply-all");
    set_draft(&view, cx, "start sharing here");
    click(cx, "conversation-more");
    wait_for_layout(&view, cx, "conversation-participants");
    click(cx, "conversation-participants");
    wait_for_layout(&view, cx, "thread-choose-recipients");
    click(cx, "thread-choose-recipients");
    wait_for_layout(&view, cx, "group-recipient-1-To");
    click(cx, "group-recipient-1-To");
    click(cx, "group-recipient-2-CC");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Preparing thread participants…")
    });
    assert!(
        view.read_with(cx, |gui, app| state(gui).editor.read(app).value().as_ref()
            == "start sharing here")
    );
    assert_eq!(writes.lock().unwrap().len(), 1);
    view.update_in(cx, |gui, window, cx| {
        gui.conversation_state_mut()
            .unwrap()
            .preparing_send
            .as_mut()
            .unwrap()
            .retry_at = Some(Instant::now());
        gui.tick_conversation(window, cx);
    });
    wait_for_layout(&view, cx, "conversation-retry-send");
    assert!(view.read_with(cx, |gui, _| state(gui).preparing_send.is_none()));
    assert_eq!(writes.lock().unwrap().len(), 2);
    click(cx, "conversation-retry-send");
    wait_for_layout(&view, cx, "thread-remove-participant-2");

    set_draft(&view, cx, "keep this reply");
    click(cx, "thread-remove-participant-2");
    wait_for_layout(&view, cx, "thread-remove-confirm");
    assert_eq!(writes.lock().unwrap().len(), 3);
    click(cx, "thread-remove-confirm");
    wait_for(&view, cx, |gui| {
        !gui.conversation.mail_pending && writes.lock().unwrap().len() == 4
    });
    assert!(
        view.read_with(cx, |gui, app| state(gui).editor.read(app).value().as_ref()
            == "keep this reply")
    );
    click(cx, "thread-participants-close");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        !gui.conversation.mail_pending && writes.lock().unwrap().len() == 5
    });

    let writes = writes.lock().unwrap();
    assert_eq!(writes[0], writes[1]);
    assert_eq!(writes[1], writes[2]);
    assert_eq!(
        serde_json::to_value(&writes[0].1).unwrap(),
        json!({"kind": "thread_send", "message_id": "root",
        "text": "start sharing here", "recipients": [
            {"session": "invite", "instance_id": "invite-instance", "node": "home", "role": "to"},
            {"session": "observer", "instance_id": "observer-instance", "node": "home", "role": "cc"},
        ]})
    );
    assert_eq!(
        serde_json::to_value(&writes[3].1).unwrap(),
        json!({"kind": "thread_remove", "message_id": "root", "revision": 2,
        "recipient": {"session": "invite", "instance_id": "invite-instance", "node": "home", "role": "to"}})
    );
    assert_eq!(
        writes[4].1,
        InboxOp::ReplyAll {
            message_id: "root".into(),
            text: "keep this reply".into()
        }
    );
}

#[test]
fn thread_preparation_retry_has_an_exact_reason_and_deadline() {
    let failure = |reason: &str, uncertain| inbox::Failure {
        message: reason.into(),
        uncertain,
    };
    let preparation = "thread participation is being prepared; try again shortly";
    assert!(is_thread_preparation(&failure(preparation, false)));
    assert!(!is_thread_preparation(&failure(preparation, true)));
    assert!(!is_thread_preparation(&failure(
        "thread participant change requires supported peers",
        false
    )));
    assert!(!is_thread_preparation(&failure(
        "access denied: thread participation is being prepared; try again shortly",
        false,
    )));

    let now = Instant::now();
    let deadline = now + PREPARATION_RETRY_WINDOW;
    assert_eq!(
        preparation_retry_at(now, deadline),
        Some(now + PREPARATION_RETRY_INTERVAL)
    );
    assert_eq!(
        preparation_retry_at(deadline - PREPARATION_RETRY_INTERVAL, deadline),
        None
    );
    assert_eq!(preparation_retry_at(deadline, deadline), None);
}

#[test]
fn a_thread_with_no_delivered_root_previews_the_first_visible_message() {
    let message = |message_id, text| {
        json!({
            "message_id": message_id, "thread_id": "origin/root", "subject": "Managed topic",
            "created_at": "2026-12-07T00:01:00Z", "text": text, "is_read": true,
            "from": {"alias": "operator", "kind": "operator", "host": "local"},
        })
    };
    let page: Page = serde_json::from_value(json!({
        "messages": [message("later", "later reply")],
        "topics": [{"thread_id": "origin/root", "root": null,
            "first_visible": message("first-visible", "your first message"), "reply_count": 2}],
    }))
    .unwrap();
    let topics = presentation::topics(&page);
    assert_eq!(topics[0].preview().unwrap().text, "your first message");
    assert!(page.topics[0].root.is_none());
}

#[gpui::test]
fn session_history_includes_threads_stored_in_the_operator_default_mailbox(
    cx: &mut TestAppContext,
) {
    use crate::workspace::catalog::{CatalogBatch, CatalogNodeObservation};
    use remuda_client_core::ssh_wire::WorkspacePeerInfo;

    struct CrossMailbox;

    impl Inbox for CrossMailbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            Ok(inbox::InboxRoutes {
                local_home: Some("gateway".into()),
                legacy_home: Some("gateway".into()),
                destinations: vec!["x600".into()],
                prefer_node_inbox: true,
            })
        }

        fn routes_for(&self, selection: &Selection) -> io::Result<inbox::InboxRoutes> {
            assert_eq!(selection.peer.as_deref(), Some("x600"));
            let mut routes = self.routes()?;
            routes.legacy_home = Some("x600".into());
            Ok(routes)
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("test threads are read from their recorded mailbox");
        }

        fn request_at(
            &self,
            mailbox: &str,
            op: InboxOp,
            request_id: Option<&str>,
        ) -> io::Result<Response> {
            if let InboxOp::Send {
                session,
                instance_id,
                node,
                ..
            } = &op
            {
                assert_eq!(mailbox, "x600");
                assert_eq!(session, "security-codex");
                assert_eq!(instance_id, "original-instance");
                assert!(node.is_none() && request_id.is_some());
                return Ok(Response::Value(json!({"message_id": "sent"}).to_string()));
            }
            let InboxOp::History {
                session,
                instance_id,
                node,
                thread_id,
                ..
            } = op
            else {
                panic!("unexpected inbox operation: {op:?}");
            };
            if session.is_some() {
                assert_eq!(session.as_deref(), Some("security-codex"));
                assert_eq!(instance_id.as_deref(), Some("original-instance"));
                assert_eq!(node.as_deref(), (mailbox == "gateway").then_some("x600"));
            }
            let message = json!({
                "message_id": "stored", "thread_id": "stored",
                "from": {"alias": "operator", "kind": "operator", "host": "local"},
                "to": {"alias": "security-codex", "kind": "session", "host": "cluster:x600",
                       "session": "security-codex", "instance_id": "original-instance"},
                "subject": "Message from operator", "created_at": "2026-12-07T00:00:01Z",
                "text": "Review the design", "is_read": true,
            });
            let messages = if mailbox == "gateway" {
                assert!(thread_id.as_deref().is_none_or(|id| id == "stored"));
                vec![message]
            } else {
                assert_eq!(mailbox, "x600");
                vec![]
            };
            Ok(Response::Value(
                json!({"messages": messages, "newest_seq": 1}).to_string(),
            ))
        }
    }

    let row = Session {
        recovery_id: None,
        name: "security-codex".into(),
        instance_id: Some("original-instance".into()),
        alive: true,
        unavailable: false,
        mouse_tracking: false,
        decoration: None,
        leader: None,
        remote_leader: None,
    };
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.conversation = WorkspaceConversation::with_inbox(CrossMailbox);
        gui.catalog_state.apply_batch(CatalogBatch {
            primary_fingerprint: None,
            nodes: vec![CatalogNodeObservation::Peer {
                peer: WorkspacePeerInfo {
                    fingerprint: "x600".into(),
                    label: "x600".into(),
                    admitted: true,
                },
                rows: Some(vec![row.clone()]),
                unreachable: false,
            }],
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(780.)));
    click(cx, "local-threads-tab");
    wait_for_layout(&view, cx, "overview-thread-gateway-stored");
    assert!(cx.debug_bounds("overview-thread-subject").is_none());

    click(cx, "local-sessions-tab");
    view.update_in(cx, |gui, window, cx| {
        gui.select_session(Some("x600".into()), row);
        gui.select_conversation(true, window, cx);
    });
    wait_for_layout(&view, cx, "topic-stored");
    click(cx, "topic-stored");
    assert_eq!(
        view.read_with(cx, |gui, _| gui.conversation_owner()),
        Some(ConversationOwner::Thread(ThreadKey {
            mailbox: Some("gateway".into()),
            id: "stored".into(),
        }))
    );
    click(cx, "conversation-back-from-thread");
    set_draft(&view, cx, "new conversation");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        state(gui).notice.as_ref().map(Notice::text) == Some("Saved to inbox")
    });
}

#[gpui::test]
fn conversation_renders_markdown_in_the_thread(cx: &mut TestAppContext) {
    let message = json!({
        "message_id": "rich-message",
        "thread_id": "rich-message",
        "from": {"alias": "agent", "kind": "session"},
        "subject": "Rich message",
        "created_at": "2026-12-04T12:00:00Z",
        "text": "**Ready**\n\n| Result | Count |\n| --- | ---: |\n| Pass | 4 |\n\n[Design](remuda:///plan.md)",
        "is_read": true,
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("test-instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Default::default(),
            message,
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    view.update_in(cx, |gui, window, cx| {
        gui.open_conversation_thread("rich-message".into(), None, window, cx);
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.thread_id.as_deref() == Some("rich-message")
            && state(gui).timeline.page.is_some()
    });
    assert!(cx.debug_bounds("conversation-markdown-body").is_some());
}

#[cfg(any(target_os = "macos", windows))]
#[gpui::test]
fn conversation_toggles_a_mermaid_block_in_place(cx: &mut TestAppContext) {
    cx.update(|app| {
        app.set_global(crate::document::diagram::Fixture(|source| {
            assert_eq!(
                source,
                "flowchart LR\n  A[\"Build & test\"] --> B[Deploy]\n"
            );
            Ok(std::sync::Arc::new(gpui::RenderImage::new(
                smallvec::smallvec![image::Frame::new(image::RgbaImage::new(400, 200))],
            )))
        }));
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("test-instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Default::default(),
            message: json!({
                "message_id": "diagram",
                "thread_id": "diagram",
                "from": {"alias": "agent", "kind": "session"},
                "subject": "Build pipeline",
                "created_at": "2026-12-04T12:00:00Z",
                "text": concat!(
                    "~~~text\nAn ordinary code block\n~~~\n\n",
                    "~~~mermaid\nflowchart LR\n  A[\"Build & test\"] --> B[Deploy]\n~~~",
                ),
                "is_read": true,
            }),
        });
        let focus = gui
            .live_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        gui.documents =
            Some(cx.new(|cx| crate::document::browser::Browser::local(None, focus, cx)));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(760.)));
    click(cx, "local-conversation-tab");
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    view.update_in(cx, |gui, window, cx| {
        gui.open_conversation_thread("diagram".into(), None, window, cx);
    });
    wait_for(&view, cx, |gui| {
        state(gui).timeline.thread_id.as_deref() == Some("diagram")
            && state(gui).timeline.page.is_some()
    });

    assert!(cx.debug_bounds("conversation-mermaid-source").is_some());
    click(cx, "mermaid-display-mode");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("conversation-mermaid-image").is_some());
    click(cx, "mermaid-display-mode");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("conversation-mermaid-source").is_some());
    // The cached image returns without starting another WebView.
    cx.update(|_, app| {
        app.set_global(crate::document::diagram::Fixture(|_| {
            panic!("switching back should reuse the diagram");
        }))
    });
    click(cx, "mermaid-display-mode");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("conversation-mermaid-image").is_some());
    assert!(cx.debug_bounds("browser-document-body").is_none());
    view.read_with(cx, |gui, _| {
        assert_eq!(state(gui).timeline.thread_id.as_deref(), Some("diagram"));
    });
}

#[gpui::test]
fn conversation_selects_plain_topic_text_and_pastes_it_into_the_draft(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("test-instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        gui.conversation = WorkspaceConversation::with_inbox(Fixture {
            requests: Default::default(),
            message: json!({
                "message_id": "plain",
                "thread_id": "plain",
                "from": {"alias": "agent", "kind": "agent"},
                "subject": "Clipboard test",
                "created_at": "2026-12-04T12:00:00Z",
                "text": "Copy this text",
                "is_read": true,
            }),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    click(cx, "session-mode-conversation");
    wait_for(&view, cx, |gui| state(gui).timeline.page.is_some());
    let bounds = cx.debug_bounds("conversation-plain-body").unwrap();
    let start = gpui::point(bounds.left() + px(1.), bounds.center().y);
    let end = gpui::point(bounds.left() + px(120.), bounds.center().y);
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, gpui::MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, gpui::MouseButton::Left, Modifiers::none());
    let (copy, paste) = if cfg!(target_os = "macos") {
        ("cmd-c", "cmd-v")
    } else {
        ("ctrl-c", "ctrl-v")
    };
    cx.simulate_keystrokes(copy);
    cx.update(|_, app| {
        assert_eq!(
            app.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("Copy this text")
        );
    });
    click(cx, "conversation-draft");
    cx.simulate_keystrokes(paste);
    view.read_with(cx, |gui, app| {
        assert!(state(gui).timeline.thread_id.is_none());
        assert_eq!(
            state(gui).editor.read(app).value().as_ref(),
            "Copy this text"
        );
    });
}

#[test]
fn conversation_icons_are_included_in_the_workspace_assets() {
    use gpui::AssetSource as _;
    use gpui_kit::assets::IconName;
    for icon in [
        IconName::Check,
        IconName::Reply,
        IconName::ReplyAll,
        IconName::Forward,
        IconName::Paperclip,
    ] {
        let path = icon.path();
        let bytes = crate::workspace::WorkspaceIcons.load(&path).unwrap();
        assert!(bytes.is_some(), "missing {path}");
    }
}

#[gpui::test]
fn docked_chat_loads_older_threads_while_a_thread_is_open(cx: &mut TestAppContext) {
    struct ChatPages;
    impl Inbox for ChatPages {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, op: InboxOp) -> io::Result<Response> {
            let InboxOp::History {
                thread_id,
                before_seq,
                after_seq,
                ..
            } = op
            else {
                panic!("unexpected request: {op:?}");
            };
            let message = |id: &str, second: usize| {
                json!({
                    "message_id": id, "thread_id": id,
                    "from": {"alias":"agent", "kind":"agent"},
                    "subject":"Conversation", "text":"A visible row", "is_read":true,
                    "created_at": format!("2026-12-08T12:00:{second:02}Z"),
                })
            };
            let body = match (thread_id, before_seq, after_seq) {
                (Some(thread), _, _) => {
                    json!({"messages":[message(&thread, 24)], "newest_seq": 64})
                }
                (None, Some(41), None) => {
                    json!({"messages":[message("older-chat", 0)], "newest_seq": 40})
                }
                (None, None, Some(64)) => json!({"messages":[], "newest_seq": 64}),
                (None, None, None) => json!({
                    "messages": (0..24).map(|i| message(&format!("recent-{i}"), i + 1)).collect::<Vec<_>>(),
                    "newest_seq":64, "previous_before_seq":41,
                }),
                other => panic!("unexpected page below the known cursor: {other:?}"),
            };
            Ok(Response::Value(body.to_string()))
        }
    }

    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut gui = gui_for(
            window,
            cx,
            Session {
                recovery_id: None,
                name: "agent".into(),
                instance_id: Some("exact".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            },
        );
        let focus = cx.focus_handle();
        gui.documents =
            Some(cx.new(|cx| crate::document::browser::Browser::local(None, focus, cx)));
        gui.conversation = WorkspaceConversation::with_inbox(ChatPages);
        gui
    });
    cx.simulate_resize(gpui::size(px(1150.), px(620.)));
    click(cx, "local-threads-tab");
    wait_for_layout(&view, cx, "overview-thread-default-recent-23");
    click(cx, "overview-thread-default-recent-23");
    wait_for_layout(&view, cx, "conversation-draft");
    assert!(cx.debug_bounds("workspace-thread-list").is_some());
    view.update_in(cx, |gui, _, cx| {
        let list = gui
            .conversation
            .states
            .get_mut(&ConversationOwner::List(ThreadOrigin::Overview))
            .unwrap();
        let scroll = &list.timeline.scroll;
        assert!(scroll.max_offset().y > px(24.));
        scroll.set_offset(gpui::point(px(0.), -scroll.max_offset().y));
        list.timeline.next_older = Instant::now();
        cx.notify();
    });
    wait_for(&view, cx, |gui| {
        gui.conversation
            .origin_state(&ThreadOrigin::Overview)
            .and_then(|state| state.timeline.page.as_ref())
            .is_some_and(|page| {
                page.messages
                    .iter()
                    .any(|message| message.thread_id == "older-chat")
            })
    });
    assert!(view.read_with(cx, |gui, _| {
        matches!(gui.conversation_owner(), Some(ConversationOwner::Thread(key)) if key.id == "recent-23")
    }));
}

#[gpui::test]
fn chat_discovers_admitted_mailboxes_while_the_first_page_is_loading(cx: &mut TestAppContext) {
    struct StartingInbox {
        started: Sender<()>,
        resume: Mutex<Receiver<()>>,
    }

    impl Inbox for StartingInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("expected a scoped mailbox read");
        }

        fn mailbox_routes(&self, peers: &[String]) -> io::Result<inbox::InboxRoutes> {
            if peers.is_empty() {
                self.started.send(()).unwrap();
                self.resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            Ok(inbox::InboxRoutes {
                local_home: Some("primary".into()),
                destinations: peers.to_vec(),
                prefer_node_inbox: true,
                ..Default::default()
            })
        }

        fn request_at(&self, mailbox: &str, op: InboxOp, _: Option<&str>) -> io::Result<Response> {
            let InboxOp::History {
                before_seq,
                after_seq,
                ..
            } = op
            else {
                panic!("unexpected inbox operation: {op:?}");
            };
            let (id, previous, newest) = match (mailbox, before_seq, after_seq) {
                ("primary", None, None) => ("local-root", None, 1),
                ("peer", None, None) => ("peer-recent", Some(2), 2),
                ("peer", Some(2), None) => ("peer-older", None, 1),
                (_, None, Some(newest)) => {
                    return Ok(Response::Value(
                        json!({"messages": [], "newest_seq": newest}).to_string(),
                    ));
                }
                other => panic!("unexpected page: {other:?}"),
            };
            Ok(Response::Value(
                json!({
                    "messages": [{
                        "message_id": id, "thread_id": id,
                        "from": {"alias": "agent", "kind": "agent"},
                        "subject": id, "text": id, "is_read": true,
                        "created_at": "2026-12-08T12:00:00Z"
                    }],
                    "newest_seq": newest, "previous_before_seq": previous,
                })
                .to_string(),
            ))
        }
    }

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.catalog_state.pause_peer_worker();
        gui.conversation = WorkspaceConversation::with_inbox(StartingInbox {
            started: started_tx,
            resume: Mutex::new(resume_rx),
        });
        gui
    });
    cx.simulate_resize(gpui::size(px(1150.), px(620.)));
    click(cx, "local-threads-tab");
    wait_for(&view, cx, |_| started_rx.try_recv().is_ok());
    view.update_in(cx, |gui, window, cx| {
        gui.catalog_state.peers = vec![crate::workspace::Peer {
            fingerprint: "peer".into(),
            label: "Peer node".into(),
            admitted: true,
        }];
        gui.tick_conversation(window, cx);
    });
    resume_tx.send(()).unwrap();

    wait_for(&view, cx, |gui| {
        gui.conversation
            .origin_state(&ThreadOrigin::Overview)
            .and_then(|state| state.timeline.page.as_ref())
            .is_some_and(|page| {
                ["local-root", "peer-recent", "peer-older"]
                    .iter()
                    .all(|id| page.messages.iter().any(|message| message.thread_id == *id))
            })
    });
    view.read_with(cx, |gui, _| {
        let timeline = &gui
            .conversation
            .origin_state(&ThreadOrigin::Overview)
            .unwrap()
            .timeline;
        assert!(timeline.scroll.bounds().size.height > px(0.));
        assert_eq!(timeline.scroll.max_offset().y, px(0.));
    });
}
#[gpui::test]
fn conversation_labels_use_known_node_aliases_without_guessing_collisions(cx: &mut TestAppContext) {
    use remuda_client_core::ssh_wire::WorkspacePeerInfo;

    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.catalog_state.peers = vec![
            WorkspacePeerInfo {
                fingerprint: "SHA256:ABCDEFGHfirst".into(),
                label: "office-mac".into(),
                admitted: true,
            },
            WorkspacePeerInfo {
                fingerprint: "SHA256:BCDEFGHIsecond".into(),
                label: "home-pc".into(),
                admitted: true,
            },
            WorkspacePeerInfo {
                fingerprint: "SHA256:BCDEFGHIthird".into(),
                label: "home-spare".into(),
                admitted: true,
            },
        ];
        gui
    });
    view.read_with(cx, |gui, _| {
        assert_eq!(
            gui.conversation_node_label("cluster:SHA256:ABCDEFGHfirst"),
            "office-mac"
        );
        assert_eq!(gui.conversation_node_label("node-abcdefgh"), "office-mac");
        assert_eq!(
            gui.conversation_node_label("node-bcdefghi"),
            "node-bcdefghi"
        );
        assert_eq!(gui.conversation_node_label("node-unknown"), "node-unknown");
    });
}


#[gpui::test]
fn chosen_thread_recipients_and_mentions_keep_exact_roles_through_guard(cx: &mut TestAppContext) {
    use remuda_core::workspace::inbox::{GroupRecipient, GroupReplyAction, GroupReplySubsetIntent, RecipientRole};

    struct ExplicitInbox(Arc<Mutex<Vec<Vec<GroupRecipient>>>>);

    impl Inbox for ExplicitInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn supports_direct_reply(&self) -> bool {
            true
        }

        fn routes(&self) -> io::Result<inbox::InboxRoutes> {
            Ok(inbox::InboxRoutes {
                local_home: Some("home".into()),
                ..Default::default()
            })
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("expected a pinned Inbox");
        }

        fn request_at(&self, source: &str, op: InboxOp, _: Option<&str>) -> io::Result<Response> {
            assert_eq!(source, "home");
            let value = match op {
                InboxOp::History { .. } => json!({
                    "messages":[{"message_id":"root","thread_id":"root","subject":"Topic",
                        "created_at":"2026-12-07T00:01:00Z","text":"first","is_read":true,
                        "from":{"alias":"operator","kind":"operator","host":"local","id":"operator-id"},
                        "recipients":[{"role":"to","address":{"alias":"active","kind":"session",
                            "host":"local","session":"active","instance_id":"active-instance"}}]}],
                    "newest_seq":1
                }),
                InboxOp::ThreadRoster { .. } => json!({"revision":1,"can_manage":true,"members":[
                    {"session":"active","instance_id":"active-instance"}]}),
                _ => panic!("unexpected direct Inbox request {op:?}"),
            };
            Ok(Response::Value(value.to_string()))
        }

        fn workspace_inbox(&self, op: &inbox::WorkspaceInboxOp) -> io::Result<Response> {
            let inbox::WorkspaceInboxOp::Scoped {
                source,
                operation:
                    InboxOp::GuardedGroupReply {
                        target,
                        action: GroupReplyAction::ExplicitRecipients { recipients, intent },
                    },
                request_id,
            } = op
            else {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "legacy read fixture",
                ));
            };
            assert_eq!(source.as_deref(), Some("home"));
            assert_eq!(
                (
                    &*target.thread_id,
                    &*target.message_id,
                    &*target.operator_id
                ),
                ("root", "root", "operator-id")
            );
            let value = match intent {
                GroupReplySubsetIntent::Prepare => {
                    assert!(request_id.is_none());
                    json!({"explicit_group":"ready","audience":"reviewed"})
                }
                GroupReplySubsetIntent::Submit { audience, .. } => {
                    assert!(request_id.is_some());
                    assert_eq!(audience, "reviewed");
                    self.0.lock().unwrap().push(recipients.clone());
                    json!({"explicit_group":"confirmed","message_id":"saved"})
                }
                _ => panic!("unexpected confirmation"),
            };
            Ok(Response::Value(
                json!({"status":"ok","value":value}).to_string(),
            ))
        }
    }

    let writes = Arc::new(Mutex::new(Vec::new()));
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.catalog_state.sessions.replace(
            ["active", "invite", "observer"]
                .into_iter()
                .map(|name| Session {
                    name: name.into(),
                    instance_id: Some(format!("{name}-instance")),
                    recovery_id: None,
                    alive: true,
                    unavailable: false,
                    mouse_tracking: false,
                    decoration: None,
                    leader: None,
                    remote_leader: None,
                })
                .collect(),
        );
        gui.conversation = WorkspaceConversation::with_inbox(ExplicitInbox(writes.clone()));
        gui
    });
    cx.simulate_resize(gpui::size(px(1100.), px(820.)));
    click(cx, "local-threads-tab");
    wait_for_layout(&view, cx, "overview-thread-home-root");
    click(cx, "overview-thread-home-root");
    wait_for_layout(&view, cx, "group-reply-all");
    set_draft(&view, cx, "Selected To and CC");
    click(cx, "conversation-more");
    wait_for_layout(&view, cx, "conversation-participants");
    click(cx, "conversation-participants");
    wait_for_layout(&view, cx, "thread-choose-recipients");
    click(cx, "thread-choose-recipients");
    wait_for_layout(&view, cx, "group-recipient-1-To");
    click(cx, "group-recipient-1-To");
    click(cx, "group-recipient-2-CC");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        !gui.conversation.mail_pending && writes.lock().unwrap().len() == 1
    });
    click(cx, "thread-participants-close");
    click(cx, "conversation-draft");
    cx.simulate_input("Please join @obs");
    wait_for_layout(&view, cx, "mention-recipient-0");
    click(cx, "mention-recipient-0");
    click(cx, "conversation-send");
    wait_for(&view, cx, |gui| {
        !gui.conversation.mail_pending && writes.lock().unwrap().len() == 2
    });

    let addresses = writes.lock().unwrap();
    let roles = |index: usize| {
        addresses[index]
            .iter()
            .map(|entry| (entry.session.as_str(), entry.role))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        roles(0),
        [
            ("invite", RecipientRole::To),
            ("observer", RecipientRole::Cc)
        ]
    );
    assert_eq!(roles(1), [("observer", RecipientRole::To)]);
}
