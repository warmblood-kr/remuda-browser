use super::*;
use std::io;
use std::sync::Mutex;

/// A node that is not a daemon socket: records requests, answers from a script.
struct FakePort {
    sent: Mutex<Vec<Request>>,
    keys: std::sync::Arc<Mutex<Vec<u8>>>,
}

struct FakeKeys(std::sync::Arc<Mutex<Vec<u8>>>);

impl KeyStream for FakeKeys {
    fn keys(&self, bytes: &[u8]) -> io::Result<()> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(())
    }
}

impl SessionPort for FakePort {
    type Keys = FakeKeys;

    fn request(&self, request: &Request) -> io::Result<Response> {
        self.sent.lock().unwrap().push(request.clone());
        Ok(match request {
            Request::List => Response::Sessions(Vec::new()),
            _ => Response::Ok,
        })
    }

    fn hold(&self, _name: &str) -> io::Result<FakeKeys> {
        Ok(FakeKeys(self.keys.clone()))
    }

    fn probe(&self) -> io::Result<()> {
        Ok(())
    }

    fn probe_verdict(&self, _error: &io::Error) -> (bool, bool) {
        (false, false)
    }

    fn label(&self) -> String {
        "fake".into()
    }
}

/// A peer-like node: no Lua, one live session whose screen says "hi".
struct NoLuaPort(Mutex<Vec<Request>>);

impl SessionPort for NoLuaPort {
    type Keys = FakeKeys;

    fn request(&self, request: &Request) -> io::Result<Response> {
        self.0.lock().unwrap().push(request.clone());
        Ok(match request {
            Request::List => Response::Sessions(vec![remuda_core::SessionSummary {
                id: "id".into(),
                name: "build".into(),
                instance_id: Some("i".into()),
                output_version: Some(1),
                alive: true,
                idle: std::time::Duration::ZERO,
                output_idle: None,
                size: remuda_core::Size::new(80, 24),
                attached: false,
                human_idle: None,
                mouse_tracking: false,
                unavailable: false,
                remote_input_disabled: false,
                team: None,
                program_status: None,
                program_title: None,
                program_status_age_ms: None,
            }]),
            Request::CaptureStyled { .. } => Response::StyledScreen {
                rows: vec![remuda_core::protocol::collapse_runs(&[
                    remuda_core::session::agent::StyledCell {
                        text: "hi".into(),
                        ..Default::default()
                    },
                ])],
                instance_id: Some("i".into()),
                output_version: Some(1),
                wrapped: vec![false],
                scrollback_len: 0,
                scrollback_total: 0,
                cursor: remuda_core::session::agent::Cursor {
                    row: 0,
                    col: 0,
                    visible: false,
                },
            },
            other => Response::Error(format!("refused {other:?}")),
        })
    }

    fn hold(&self, _name: &str) -> io::Result<FakeKeys> {
        Err(io::Error::other("no keys"))
    }

    fn probe(&self) -> io::Result<()> {
        Ok(())
    }

    fn probe_verdict(&self, _error: &io::Error) -> (bool, bool) {
        (false, false)
    }

    fn label(&self) -> String {
        "node peer".into()
    }

    fn has_lua(&self) -> bool {
        false
    }

    fn restartable(&self) -> bool {
        false
    }
}

#[test]
fn a_node_without_lua_gets_plain_names_and_its_selected_screen() {
    let port = NoLuaPort(Mutex::new(Vec::new()));
    let mut ui = super::Ui::new(Vec::new(), "sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    super::refresh(
        &port,
        "peer",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(ui.sessions.len(), 1);
    // A peer without Lua still renders its plain names through the text
    // column; only the rendered-view request is unavailable.
    assert_eq!(ui.sessions_text.len(), 1);
    assert!(ui.sessions_text[0].contains("build"), "plain name row");
    assert!(matches!(&shown, Some(super::ShownTarget::Session(name)) if name == "build"));
    assert!(painted.contains("build"));
    assert!(painted.contains("hi"));
    let sent = port.0.lock().unwrap();
    assert!(
        !sent
            .iter()
            .any(|request| matches!(request, Request::Eval { .. })),
        "a peer refuses Eval, so the screen must not ask: {sent:?}"
    );
}

/// A peer whose lines are answered from `replies` once submitted.
struct PeerPort {
    sent: Mutex<Vec<Request>>,
    replies: Mutex<Vec<io::Result<Response>>>,
}

impl SessionPort for PeerPort {
    type Keys = FakeKeys;

    fn request(&self, request: &Request) -> io::Result<Response> {
        self.sent.lock().unwrap().push(request.clone());
        Ok(Response::Ok)
    }

    fn hold(&self, _name: &str) -> io::Result<FakeKeys> {
        Err(io::Error::other("no keys"))
    }

    fn probe(&self) -> io::Result<()> {
        Ok(())
    }

    fn probe_verdict(&self, _error: &io::Error) -> (bool, bool) {
        (false, false)
    }

    fn label(&self) -> String {
        "node peer".into()
    }

    fn remote_node(&self) -> Option<String> {
        Some("peer".into())
    }

    fn submit(&self, request: Request) -> io::Result<()> {
        self.sent.lock().unwrap().push(request);
        Ok(())
    }

    fn take_replies(&self) -> Vec<io::Result<Response>> {
        std::mem::take(&mut *self.replies.lock().unwrap())
    }
}

#[test]
fn a_peer_close_is_confirmed_and_bound_to_the_instance() {
    let port = PeerPort {
        sent: Mutex::new(Vec::new()),
        replies: Mutex::new(Vec::new()),
    };
    super::kill(&port, "build", Some("inst".into())).unwrap();
    assert!(matches!(
        &port.sent.lock().unwrap()[0],
        Request::Close { name, instance_id: Some(id), confirm: Some(true) }
            if name == "build" && id == "inst"
    ));
}

#[test]
fn a_peer_line_is_submitted_once_and_finished_by_its_reply() {
    use crate::terminal::input::queue::{InputQueue, InputTarget, QueueEvent};
    use crate::terminal::input::sender::InputSender;
    let port = PeerPort {
        sent: Mutex::new(Vec::new()),
        replies: Mutex::new(Vec::new()),
    };
    let mut sender = InputSender::with_client_id([3; 16]);
    let mut queue = InputQueue::default();
    let mut in_flight = None;
    let target = InputTarget {
        remote_node: port.remote_node(),
        name: "build".into(),
        instance_id: "inst".into(),
    };
    sender
        .enqueue_line(
            &mut queue,
            target,
            b"make\r".to_vec(),
            std::time::Instant::now(),
        )
        .unwrap();
    let pump = |sender: &mut InputSender, queue: &mut InputQueue, in_flight: &mut _| {
        super::pump_lines(&port, sender, queue, in_flight)
    };
    assert_eq!(pump(&mut sender, &mut queue, &mut in_flight), None);
    assert!(in_flight.is_some(), "handed to the background sender");
    assert_eq!(
        pump(&mut sender, &mut queue, &mut in_flight),
        None,
        "no reply yet"
    );
    assert_eq!(port.sent.lock().unwrap().len(), 1, "sent once, not again");
    port.replies
        .lock()
        .unwrap()
        .push(Ok(Response::Ack { duplicate: false }));
    assert!(matches!(
        pump(&mut sender, &mut queue, &mut in_flight),
        Some(QueueEvent::Sent { .. })
    ));
    assert!(matches!(
        &port.sent.lock().unwrap()[0],
        Request::InputLine { name, bytes, .. } if name == "build" && bytes == b"make\r"
    ));
}

#[test]
fn session_screen_helpers_run_over_any_port() {
    let port = FakePort {
        sent: Mutex::new(Vec::new()),
        keys: Default::default(),
    };
    assert_eq!(super::list(&port).unwrap(), Vec::new());
    super::kill(&port, "dev", Some("i".into())).unwrap();
    super::resize(&port, "dev", None, remuda_core::Size::new(80, 24)).unwrap();
    let sent = port.sent.lock().unwrap();
    assert!(matches!(sent[0], Request::List));
    assert!(matches!(
        &sent[1],
        Request::Close { name, instance_id: None, confirm: None } if name == "dev"
    ));
    assert!(matches!(&sent[2], Request::Resize { name, .. } if name == "dev"));
    drop(sent);
    port.hold("dev").unwrap().keys(b"ls\r").unwrap();
    assert_eq!(*port.keys.lock().unwrap(), b"ls\r");
}
