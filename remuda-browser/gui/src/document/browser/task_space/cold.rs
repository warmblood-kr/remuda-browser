use super::*;
use remuda_core::protocol::Response;
use std::io::{Error, ErrorKind};

#[test]
fn browse_failures_have_distinct_recovery_actions() {
    for (result, hint) in [
        (Err(Error::from(ErrorKind::TimedOut)), "timed out"),
        (
            Err(Error::from(ErrorKind::PermissionDenied)),
            "Access denied",
        ),
        (
            Ok(Response::Error(
                "This task action requires the local operator".into(),
            )),
            "Access denied",
        ),
        (
            Ok(Response::Error(
                "runtime error: no such package: butler".into(),
            )),
            "not installed",
        ),
    ] {
        let error = Action::Index.response(result).unwrap_err();
        assert!(error.contains(hint), "{error}");
    }
    let error = Action::Create("task".into())
        .response(Err(Error::from(ErrorKind::TimedOut)))
        .unwrap_err();
    assert!(error.contains("check its state"));
}

// Run the actual Browser command in a new image, without changing other tests' homes.
#[test]
#[cfg(unix)]
fn cold_task_browse() {
    use std::{fs, process::Command, sync::Arc};
    const CHILD: &str = "REMUDA_TEST_COLD_TASK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let root = std::env::temp_dir().join(format!("remuda-cold-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["cold_task_browse", "--nocapture"])
            .env(CHILD, "1")
            .env("XDG_DATA_HOME", &root)
            .env("XDG_STATE_HOME", &root)
            .env("HOME", &root)
            .status();
        fs::remove_dir_all(root).unwrap();
        assert!(result.unwrap().success());
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
    let image = remuda::image::Image::spawn(
        &home.join("test.sock"),
        Arc::new(remuda_core::Registry::new()),
        Arc::new(remuda::tick::Counters::default()),
    );
    let read = |action: Action| {
        let result = image.eval(&action.command().unwrap(), None);
        action.response(Ok(match result {
            Ok(s) => Response::Value(s),
            Err(e) => Response::Error(e),
        }))
    };
    assert!(read(Action::Index).unwrap_err().contains("not installed"));
    check_stalled_read(&home);
    let dir = home.join("remuda/mods/butler");
    fs::create_dir_all(dir.join("packages/butler")).unwrap();
    fs::write(
        dir.join("extension.toml"),
        r#"name = "butler"
entry = "packages/butler/init.lua"
api = "remuda-lua-v1"
lifecycle = "remuda-module-v1"
"#,
    )
    .unwrap();
    let entry = dir.join("packages/butler/init.lua");
    // An older lifecycle module must not fall back to its launch hook.
    fs::write(&entry, r#"return {api="remuda-module-v1",state_version=1,start=function() error("unexpected start") end}"#).unwrap();
    let legacy = read(Action::Index).unwrap_err();
    assert!(legacy.contains("without starting"), "{legacy}");
    fs::write(&entry, include_str!("cold.lua")).unwrap();
    for _ in 0..2 {
        let Page::Index { tasks, .. } =
            serde_json::from_str(&read(Action::Index).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(tasks[0].title, "Release");
        let detail = read(tasks[0].destination().1).unwrap();
        assert!(matches!(
            serde_json::from_str::<Page>(&detail),
            Ok(Page::Detail { .. })
        ));
        assert!(detail.contains("Approved time"));
    }
    let denied = read(Action::Inspect("01ARZ3NDEKTSV4RRFFQ69G5FAX".into())).unwrap_err();
    assert!(denied.contains("Access denied"), "{denied}");
    assert_eq!(image.eval("return remuda.cold_reads", None).unwrap(), "4");
    assert_eq!(
        image
            .eval("return tostring(remuda.cold_started)", None)
            .unwrap(),
        "nil"
    );
}

#[cfg(unix)]
fn check_stalled_read(home: &std::path::Path) {
    use std::os::unix::net::UnixListener;
    let path = home.join("stall.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let request = remuda_core::protocol::Request::Eval {
        name: Some("=remuda mod command".into()),
        code: Action::Index.command().unwrap(),
    };
    // Leave the request queued without replying. A retry would queue a second connection.
    let result = remuda_client_core::local::request_with_timeout(
        remuda::distribution::BUILD_VERSION,
        &path,
        &request,
        Duration::from_millis(50),
    );
    assert_eq!(Action::Index.response(result).unwrap_err(), BROWSE_TIMEOUT);
    listener.set_nonblocking(true).unwrap();
    listener.accept().unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}
