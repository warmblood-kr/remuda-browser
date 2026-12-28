//! End-to-end coverage for the cluster tree's read-only local IPC path.

#[path = "../../tests/daemon_support/hosts.rs"]
mod hosts;
use crate::workspace::tui::cluster::composer::{ComposerAction, LineComposer};
use crate::workspace::tui::cluster::queue::{InputQueue, QueueEvent, QueueState, MAX_IO_RETRIES};
use crate::workspace::tui::cluster::sender::InputSender;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use remuda_core::protocol::{Request, Response};
use remuda_core::Size;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT_DAEMON: AtomicU64 = AtomicU64::new(0);

fn fixture_cli() -> PathBuf {
    std::env::var_os("REMUDA_TEST_NODE_CLI")
        .map(PathBuf::from)
        .expect("run scripts/check-tui-view.sh to supply the pinned Node CLI")
}

struct PrivateDaemon {
    child: Child,
    root: PathBuf,
    runtime: PathBuf,
    stopped: bool,
}

impl PrivateDaemon {
    fn start() -> Self {
        Self::start_with_init(None)
    }

    fn start_with_init(init: Option<&str>) -> Self {
        let root = std::fs::canonicalize(if cfg!(unix) {
            std::path::PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        })
        .unwrap();
        let runtime = root.join(format!(
            "cluster-tree-{}-{}",
            std::process::id(),
            NEXT_DAEMON.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&runtime);
        std::fs::create_dir_all(&runtime).unwrap();
        if let Some(init) = init {
            let mut config = runtime.join("config").join("remuda");
            if cfg!(windows) {
                config.push("config");
            }
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("init.lua"), init).unwrap();
        }
        let child = Command::new(fixture_cli())
            .args(["-s", "cluster-tree", "daemon"])
            .current_dir(&runtime)
            .env("REMUDA_RUNTIME_DIR", &runtime)
            .env("XDG_CONFIG_HOME", runtime.join("config"))
            .env("XDG_DATA_HOME", runtime.join("data"))
            .env("XDG_CACHE_HOME", runtime.join("cache"))
            .env("XDG_STATE_HOME", runtime.join("state"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        Self {
            child,
            root,
            runtime,
            stopped: false,
        }
    }

    fn path(&self) -> PathBuf {
        remuda::daemon::socket_path_in(&self.runtime, "cluster-tree")
    }

    fn wait_ready(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while remuda::connection::local::request(&self.path(), &Request::List).is_err() {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("private daemon exited before binding: {status}");
            }
            assert!(Instant::now() < deadline, "private daemon did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn stop(&mut self) {
        assert_eq!(
            unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGSTOP) },
            0
        );
        self.stopped = true;
    }

    #[cfg(unix)]
    fn resume(&mut self) {
        assert_eq!(
            unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGCONT) },
            0
        );
        self.stopped = false;
    }
}

impl Drop for PrivateDaemon {
    fn drop(&mut self) {
        assert!(
            self.runtime.starts_with(&self.root),
            "daemon runtime must be scratch"
        );
        if self.stopped {
            #[cfg(unix)]
            unsafe {
                libc::kill(self.child.id() as libc::pid_t, libc::SIGCONT);
            }
            self.stopped = false;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        hosts::stop_hosts_under(&self.runtime);
        let _ = std::fs::remove_dir_all(&self.runtime);
    }
}

// Hosted CI can use a 60-character hostname in the real terminal header.
#[cfg(unix)]
const PTY_COLS: u16 = 180;

#[cfg(unix)]
struct TuiPty {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    pid: u32,
    writer: Box<dyn std::io::Write + Send>,
    output: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl TuiPty {
    fn start(runtime: &std::path::Path) -> Self {
        Self::with_route(runtime, &["cluster", "remote"])
    }

    fn with_route(runtime: &std::path::Path, route: &[&str]) -> Self {
        use std::io::Read;
        let pty = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: PTY_COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = portable_pty::CommandBuilder::new(fixture_cli());
        // A real PTY must not inherit the scratch home of a concurrent fixture.
        command.cwd(runtime);
        command.args(["-s", "cluster-tree"]);
        command.args(route);
        command.env_remove("REMUDA_TUI_SESSION_OPEN_LUA");
        command.env_remove("REMUDA_WORKSPACE_LUA");
        let controller = runtime.join("workspace.lua");
        if controller.is_file() {
            command.env("REMUDA_WORKSPACE_LUA", controller);
        }
        command.env("REMUDA_NO_TUI_INSTALL_PROMPT", "1");
        command.env("REMUDA_RUNTIME_DIR", runtime);
        command.env("XDG_CONFIG_HOME", runtime.join("config"));
        command.env("XDG_DATA_HOME", runtime.join("data"));
        command.env("XDG_CACHE_HOME", runtime.join("cache"));
        command.env("XDG_STATE_HOME", runtime.join("state"));
        let child = pty.slave.spawn_command(command).expect("spawn cluster TUI");
        let pid = child.process_id().expect("cluster TUI child PID");
        drop(pty.slave);
        let writer = pty.master.take_writer().unwrap();
        let mut reader = pty.master.try_clone_reader().unwrap();
        let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let reader_output = output.clone();
        let reader = std::thread::spawn(move || {
            let mut buffer = [0; 2048];
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                reader_output
                    .lock()
                    .unwrap()
                    .extend_from_slice(&buffer[..count]);
            }
        });
        Self {
            child,
            pid,
            writer,
            output,
            reader: Some(reader),
        }
    }

    fn screen_text(&self) -> String {
        let output = self.output.lock().unwrap();
        let mut parser = vt100::Parser::new(24, PTY_COLS, 0);
        parser.process(&output);
        parser.screen().contents()
    }

    fn wait_for(&self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let output = self.screen_text();
            if output.contains(needle) {
                return output;
            }
            assert!(
                Instant::now() < deadline,
                "TUI did not render {needle:?}: {output}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(unix)]
impl Drop for TuiPty {
    fn drop(&mut self) {
        assert_eq!(self.child.process_id(), Some(self.pid));
        unsafe {
            libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[cfg(unix)]
#[test]
fn cluster_tui_observes_attention_on_the_live_terminal_session() {
    let mut daemon = PrivateDaemon::start();
    daemon.wait_ready();
    let response = remuda::connection::local::request(
        &daemon.path(),
        &Request::New {
            name: Some("approval-work".into()),
            command: vec![
                "sh".into(),
                "-c".into(),
                r#""$1" -s cluster-tree -e "assert(remuda._workspace_attention('permission'))" && printf APPROVAL_PTY && sleep 30"#.into(),
                "fixture".into(),
                fixture_cli().to_string_lossy().into_owned(),
            ],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap();
    assert!(matches!(response, Response::Value(name) if name == "approval-work"));
    let tui = TuiPty::start(&daemon.runtime);
    tui.wait_for("APPROVAL_PTY", Duration::from_secs(6));
    let frame = tui.wait_for("Approval needed", Duration::from_secs(6));
    assert!(frame.contains("approval-work"), "{frame}");
}

#[cfg(unix)]
#[test]
fn conversation_switches_inside_the_live_cluster_workspace() {
    use std::io::Write;

    let mut daemon = PrivateDaemon::start();
    daemon.wait_ready();
    let response = remuda::connection::local::request(
        &daemon.path(),
        &Request::New {
            name: Some("workspace-agent".into()),
            command: vec![
                "sh".into(),
                "-c".into(),
                "printf WORKSPACE_PTY; sleep 30".into(),
            ],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap();
    assert!(matches!(response, Response::Value(name) if name == "workspace-agent"));
    let controller = daemon.runtime.join("workspace.lua");
    let open = "if event.kind=='session.open' then return 'session.open_chat' end";
    std::fs::write(&controller, "return 'default'").unwrap();
    let mut local = TuiPty::with_route(&daemon.runtime, &[]);
    local.wait_for("workspace-agent", Duration::from_secs(5));
    std::fs::write(&controller, open).unwrap();
    local.writer.write_all(b"\r").unwrap();
    local.wait_for("Conversation · workspace-agent", Duration::from_secs(5));
    local.writer.write_all(b"\x1b[18~").unwrap();
    local.wait_for("WORKSPACE_PTY", Duration::from_secs(5));
    drop(local);
    std::fs::write(&controller, "return 'default'").unwrap();
    let mut tui = TuiPty::start(&daemon.runtime);
    tui.wait_for("WORKSPACE_PTY", Duration::from_secs(5));
    std::fs::write(&controller, open).unwrap();
    tui.writer.write_all(b"\r").unwrap(); // live controller edit

    let screen = tui.wait_for("Conversation · workspace-agent", Duration::from_secs(5));
    assert!(screen.contains('│'), "{screen}");
    assert!(!screen.contains("WORKSPACE_PTY"), "{screen}");

    tui.writer.write_all(b"\x1b[18~").unwrap();
    let screen = tui.wait_for("WORKSPACE_PTY", Duration::from_secs(5));
    assert!(
        !screen.contains("Conversation · workspace-agent"),
        "{screen}"
    );
}

#[cfg(unix)]
#[test]
fn stale_local_catalog_keeps_the_draft_until_the_daemon_recovers() {
    use std::io::Write;

    let mut daemon = PrivateDaemon::start();
    daemon.wait_ready();
    let response = remuda::connection::local::request(
        &daemon.path(),
        &Request::New {
            name: Some("tui-session".into()),
            command: vec![
                "sh".into(),
                "-c".into(),
                "stty -echo; while IFS= read -r line; do printf 'got:%s\\n' \"$line\"; done".into(),
            ],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap();
    assert!(matches!(response, Response::Value(name) if name == "tui-session"));
    let instance_id =
        match remuda::connection::local::request(&daemon.path(), &Request::List).unwrap() {
            Response::Sessions(sessions) => sessions
                .into_iter()
                .find(|session| session.name == "tui-session")
                .and_then(|session| session.instance_id)
                .expect("the session instance id is listed"),
            other => panic!("unexpected List response: {other:?}"),
        };

    let mut tui = TuiPty::start(&daemon.runtime);
    tui.wait_for("tui-session", Duration::from_secs(5));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("Remuda >", Duration::from_secs(3));
    tui.writer.write_all(b"first line").unwrap();
    tui.wait_for("first line", Duration::from_secs(5));

    daemon.stop();
    tui.wait_for("catalog stale", Duration::from_secs(10));
    tui.writer.write_all(b"\r").unwrap();
    let screen = tui.wait_for("local session catalog is stale", Duration::from_secs(3));
    assert!(screen.contains("Remuda > first line"), "{screen}");

    daemon.resume();
    tui.wait_for("tui-session · live", Duration::from_secs(15));
    tui.writer.write_all(b"\r").unwrap();
    tui.wait_for("got:first line", Duration::from_secs(5));
    tui.wait_for("Remuda >  ", Duration::from_secs(5));
    tui.writer.write_all(b"second line\r").unwrap();
    tui.wait_for("got:second line", Duration::from_secs(15));
    let close = remuda::connection::local::request(
        &daemon.path(),
        &Request::Close {
            name: "tui-session".into(),
            instance_id: Some(instance_id),
            confirm: Some(true),
        },
    )
    .unwrap();
    assert!(matches!(close, Response::Ok));
}

#[cfg(unix)]
#[test]
fn empty_cluster_tree_shows_live_local_node_status() {
    let mut daemon = PrivateDaemon::start();
    daemon.wait_ready();
    let tui = TuiPty::start(&daemon.runtime);
    let screen = tui.wait_for("updated", Duration::from_secs(12));
    assert!(screen.contains("Node status"), "{screen}");
    assert!(screen.contains("Daemon reachable"), "{screen}");
    assert!(
        screen.contains("CPU") && screen.contains("Memory") && screen.contains("System disk"),
        "{screen}"
    );
}

#[test]
fn local_tree_lists_and_captures_a_session_from_a_private_daemon() {
    let mut daemon = PrivateDaemon::start();
    daemon.wait_ready();
    let response = remuda::connection::local::request(
        &daemon.path(),
        &Request::New {
            name: Some("tree-session".into()),
            command: vec!["sh".into(), "-c".into(), "sleep 30".into()],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap();
    assert!(matches!(response, Response::Value(name) if name == "tree-session"));

    let frame = remuda::workspace::tui::cluster::read_frame(
        &daemon.path(),
        "studio",
        Some("studio/tree-session"),
        90,
        24,
    )
    .unwrap();
    assert!(frame.contains("studio / tree-session · live · snapshot 0s ago"));
    assert!(frame.contains("tree-session"));
}

#[test]
fn local_tree_frame_uses_daemon_registered_decorations_and_depth() {
    let mut daemon = PrivateDaemon::start_with_init(Some(include_str!(
        "../../tests/fixtures/cluster_tui/local_tree_frame_uses_daemon_registered_decorations_and_depth.lua"
    )));
    daemon.wait_ready();
    for name in ["tree-parent", "tree-child"] {
        let response = remuda::connection::local::request(
            &daemon.path(),
            &Request::New {
                name: Some(name.into()),
                command: Vec::new(),
                size: Size::new(80, 24),
                cwd: None,
                env: None,
            },
        )
        .unwrap();
        assert!(matches!(response, Response::Value(got) if got == name));
    }

    let frame = remuda::workspace::tui::cluster::read_frame(
        &daemon.path(),
        "studio",
        Some("studio/tree-parent"),
        100,
        24,
    )
    .unwrap();
    let plain = strip_sgr(&frame);
    assert_eq!(plain.matches("codex · gpt-6.1-terra").count(), 2, "{plain}");
    let child = plain
        .lines()
        .find(|line| line.contains("tree-child"))
        .unwrap();
    assert!(child.starts_with("       ●  tree-child"), "{child:?}");
    assert!(
        plain.find("tree-parent").unwrap() < plain.find("tree-child").unwrap(),
        "{plain}"
    );
}

#[cfg(unix)]
#[test]
fn typing_stays_responsive_while_the_local_view_decorator_is_slow() {
    let mut daemon = PrivateDaemon::start_with_init(Some(
        r#"
        remuda.session_list_decorate = function()
            os.execute("sleep 1")
            return { agent_kind = "codex", description = "slow" }
        end
        "#,
    ));
    daemon.wait_ready();
    let response = remuda::connection::local::request(
        &daemon.path(),
        &Request::New {
            name: Some("slow-session".into()),
            command: vec!["sh".into(), "-c".into(), "sleep 30".into()],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap();
    assert!(matches!(response, Response::Value(name) if name == "slow-session"));
    let mut tui = TuiPty::start(&daemon.runtime);
    tui.wait_for("slow-session", Duration::from_secs(5));
    // The 250 ms view timeout is now in flight; a synchronous renderer call
    // would hold this key for that long.
    std::thread::sleep(Duration::from_millis(60));
    let started = Instant::now();
    tui.writer.write_all(b"?").unwrap();
    tui.wait_for("remuda · cluster help", Duration::from_secs(2));
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(200),
        "typing latency {elapsed:?}"
    );
}

fn strip_sgr(text: &str) -> String {
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            for escape in chars.by_ref() {
                if escape == 'm' {
                    break;
                }
            }
        } else {
            plain.push(ch);
        }
    }
    plain
}

#[test]
fn local_daemon_composer_input_appears_once_in_capture() {
    let mut daemon = PrivateDaemon::start();
    daemon.wait_ready();
    let response = remuda::connection::local::request(
        &daemon.path(),
        &Request::New {
            name: Some("composer-session".into()),
            command: vec![
                "sh".into(),
                "-c".into(),
                r#"stty -echo; IFS= read -r line; printf 'line:%s\n' "$line"; sleep 30"#.into(),
            ],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap();
    assert!(matches!(response, Response::Value(name) if name == "composer-session"));
    let instance_id =
        match remuda::connection::local::request(&daemon.path(), &Request::List).unwrap() {
            Response::Sessions(sessions) => sessions
                .into_iter()
                .find(|session| session.name == "composer-session")
                .and_then(|session| session.instance_id)
                .expect("List must expose the running session instance id"),
            other => panic!("unexpected List response: {other:?}"),
        };

    let keymap =
        remuda::terminal::keybindings::fetch(&daemon.path(), Duration::from_secs(3)).unwrap();
    let mut composer = LineComposer::default();
    for character in "once only".chars() {
        composer.handle_key(
            KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
            &keymap,
        );
    }
    let bytes =
        match composer.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &keymap) {
            ComposerAction::Submit(bytes) => bytes,
            other => panic!("expected composer submission, got {other:?}"),
        };
    let now = Instant::now();
    let mut sender = InputSender::with_client_id([0x72; 16]);
    let mut queue = InputQueue::default();
    sender
        .enqueue(&mut queue, "composer-session", &instance_id, bytes, now)
        .unwrap();
    let result = sender.attempt_due(&mut queue, now, |request| {
        remuda::connection::local::request(&daemon.path(), request)
    });
    assert!(matches!(result, Some(QueueEvent::Sent { seq: 1, .. })));
    assert_eq!(queue.items().next().unwrap().state, QueueState::Sent);

    let deadline = Instant::now() + Duration::from_secs(5);
    let screen = loop {
        let screen = match remuda::connection::local::request(
            &daemon.path(),
            &Request::Capture {
                name: "composer-session".into(),
            },
        )
        .unwrap()
        {
            Response::Screen(screen) => screen,
            other => panic!("unexpected Capture response: {other:?}"),
        };
        if screen.contains("line:once only") {
            break screen;
        }
        assert!(
            Instant::now() < deadline,
            "typed line never appeared in capture"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(screen.matches("line:once only").count(), 1);
}

#[test]
fn lost_sequence_rotates_client_before_the_next_line() {
    let mut daemon = PrivateDaemon::start();
    daemon.wait_ready();
    let response = remuda::connection::local::request(
        &daemon.path(),
        &Request::New {
            name: Some("recovery-session".into()),
            command: vec![
                "sh".into(),
                "-c".into(),
                r#"stty -echo; IFS= read -r line; printf 'line:%s\n' "$line"; sleep 30"#.into(),
            ],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .unwrap();
    assert!(matches!(response, Response::Value(name) if name == "recovery-session"));
    let instance_id =
        match remuda::connection::local::request(&daemon.path(), &Request::List).unwrap() {
            Response::Sessions(sessions) => sessions
                .into_iter()
                .find(|session| session.name == "recovery-session")
                .and_then(|session| session.instance_id)
                .expect("List must expose the running session instance id"),
            other => panic!("unexpected List response: {other:?}"),
        };

    let now = Instant::now();
    let mut sender = InputSender::with_client_id([0x31; 16]);
    let mut queue = InputQueue::default();
    sender
        .enqueue(
            &mut queue,
            "recovery-session",
            &instance_id,
            b"lost\r".to_vec(),
            now,
        )
        .unwrap();
    let first_client = queue.items().next().unwrap().client_id.clone();
    sender
        .enqueue(
            &mut queue,
            "recovery-session",
            &instance_id,
            b"after loss\r".to_vec(),
            now,
        )
        .unwrap();
    for attempt in 0..=MAX_IO_RETRIES {
        let at = now + Duration::from_secs(u64::from(attempt) + 1);
        let result = sender.attempt_due(&mut queue, at, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "simulated lost sequence",
            ))
        });
        if attempt == MAX_IO_RETRIES {
            assert!(matches!(result, Some(QueueEvent::Uncertain { seq: 1, .. })));
        } else {
            assert!(matches!(
                result,
                Some(QueueEvent::RetryScheduled { seq: 1, .. })
            ));
        }
    }

    let next = queue.items().next_back().unwrap();
    assert_eq!(next.seq, 1);
    assert_ne!(next.client_id, first_client);
    let result = sender.attempt_due(&mut queue, now + Duration::from_secs(11), |request| {
        remuda::connection::local::request(&daemon.path(), request)
    });
    assert!(matches!(result, Some(QueueEvent::Sent { seq: 1, .. })));

    let deadline = Instant::now() + Duration::from_secs(5);
    let screen = loop {
        let screen = match remuda::connection::local::request(
            &daemon.path(),
            &Request::Capture {
                name: "recovery-session".into(),
            },
        )
        .unwrap()
        {
            Response::Screen(screen) => screen,
            other => panic!("unexpected Capture response: {other:?}"),
        };
        if screen.contains("line:after loss") {
            break screen;
        }
        assert!(Instant::now() < deadline, "recovered input never appeared");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(screen.matches("line:after loss").count(), 1);
    assert!(!screen.contains("line:lost"));
}
