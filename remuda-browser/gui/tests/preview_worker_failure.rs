#![cfg(unix)]
use remuda_core::protocol::{Request, Response};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

fn request_worker(abi: Option<&str>, response: Response) -> Output {
    let root = tempfile::Builder::new()
        .prefix("rpv")
        .tempdir_in("/tmp")
        .unwrap();
    let runtime = root.path().join("remuda");
    std::fs::create_dir(&runtime).unwrap();
    let listener = UnixListener::bind(runtime.join("default.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_remuda-gui"));
    command.args(["--internal-preview-worker", "local", "", "proof", "launch"]);
    if let Some(abi) = abi {
        if abi.starts_with("--remuda-gui-preview-abi-") {
            command.arg("");
        }
        command.arg(abi);
    }
    let mut child = command
        .env("REMUDA_RUNTIME_DIR", root.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A successful local capture also queries the child's mouse mode.
    let mouse = matches!(&response, Response::StyledScreen { .. }).then(|| {
        (
            Request::MouseState {
                name: "proof".into(),
            },
            Response::MouseState(Default::default()),
        )
    });
    let capture = (
        Request::CaptureStyled {
            name: "proof".into(),
            scrollback: 0,
        },
        response,
    );
    for (request, response) in std::iter::once(capture).chain(mouse) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if child.try_wait().unwrap().is_some() {
                        return child.wait_with_output().unwrap();
                    }
                    assert!(Instant::now() < deadline, "preview worker did not connect");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept preview request: {error}"),
            }
        };
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(&mut socket).read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), request);
        serde_json::to_writer(&mut socket, &response).unwrap();
        writeln!(socket).unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn tagged_preview_worker_preserves_busy_failure() {
    let abi = "--remuda-gui-preview-abi-3";
    let output = request_worker(Some(abi), Response::Busy);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({"abi": abi, "payload": {"Err": "Busy"}})
    );
}

#[test]
fn the_previous_workers_retain_their_payload_shapes() {
    let response = Response::StyledScreen {
        rows: vec![],
        instance_id: Some("launch".into()),
        output_version: None,
        wrapped: vec![],
        scrollback_len: 0,
        scrollback_total: 0,
        cursor: remuda_core::agent::Cursor {
            row: 0,
            col: 0,
            visible: false,
        },
    };
    let expected = [
        (None, serde_json::json!("")),
        (
            Some("--remuda-gui-worker-abi-1"),
            serde_json::json!({
                "abi": "--remuda-gui-worker-abi-1", "payload": ""
            }),
        ),
        (
            Some("--remuda-gui-preview-abi-2"),
            serde_json::json!({
                "abi": "--remuda-gui-preview-abi-2",
                "payload": {"text":"", "resize_refused":false,"scrollback_len":0,"mouse_reporting":false,"rows":[],"wrapped":[]}
            }),
        ),
    ];
    for (abi, expected) in expected {
        let output = request_worker(abi, response.clone());
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
            expected
        );
    }
    let previous_failure = request_worker(Some("--remuda-gui-preview-abi-2"), Response::Busy);
    assert!(!previous_failure.status.success());
    assert!(previous_failure.stdout.is_empty());
}
