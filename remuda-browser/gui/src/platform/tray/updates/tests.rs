use super::*;
use gpui::{point, Modifiers, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase};

fn report() -> UpdateStatus {
    serde_json::from_value(serde_json::json!({
        "server": "default",
        "running_daemon": "0.2.0",
        "installed_daemon": "0.2.0",
        "running_butler": "0.9.3",
        "components": [
            {"component": "app browser", "status": "upgrade available", "installed": "0.2.0", "available": "0.2.1", "source": "stable"},
            {"component": "app tui", "status": "upgrade available", "installed": "0.2.0", "available": "0.2.1", "source": "stable"},
            {"component": "daemon", "status": "up to date", "installed": "0.2.0+gha.21.1.96ddfce500f3c162a3d80782ad27023e84e7503d", "available": "0.2.0", "source": "stable"},
            {"component": "mod butler", "status": "not installed", "installed": "-", "available": "0.9.3", "source": "warmblood-kr/remuda-butler"}
        ]
    })).unwrap()
}

#[cfg(unix)]
#[gpui::test]
fn update_list_scrolls_while_a_real_process_is_waiting(cx: &mut gpui::TestAppContext) {
    use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

    // This test intentionally waits for a real child instead of a simulated executor.
    cx.background_executor.allow_parking();

    let directory = tempfile::tempdir().unwrap();
    let cli = directory.path().join("remuda");
    fs::write(
        directory.path().join("status.json"),
        serde_json::to_vec(&report()).unwrap(),
    )
    .unwrap();
    fs::write(
        &cli,
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
wait_for_gate() {
  for attempt in $(seq 1 250); do
    [ ! -d "$PWD" ] && exit 3
    if [ -f "$1" ]; then return 0; fi
    sleep 0.02
  done
  exit 3
}
case "$*" in
  'upgrade --status-json') cat status.json ;;
  'app browser upgrade')
    test "$REMUDA_UPDATE_PROGRESS" = 1
    printf 'browser\n' >> invoked
    printf 'remuda-update-v1 download 1024 4096\n' >&2
    wait_for_gate continue-browser
    printf 'remuda-update-v1 verifying\nremuda-update-v1 installing\n' >&2
    ;;
  'app tui upgrade')
    printf 'tui\n' >> invoked
    printf 'remuda-update-v1 download 512 ?\n' >&2
    wait_for_gate continue-tui
    printf 'remuda-update-v1 verifying\ninvalid package checksum\n' >&2
    exit 1
    ;;
  *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let updating = Rc::new(Cell::new(false));
    cx.update(|app| keep_alive_during_update(app, updating.clone()));
    let (updates, cx) = cx.add_window_view(|window, cx| {
        crate::widgets::init_kit(cx);
        crate::workspace::apply_theme(window, cx);
        window.set_window_title("Remuda Updates");
        let mut view = Updates::new(Some(cli.clone()), updating.clone());
        view.refresh(cx);
        view
    });
    cx.simulate_resize(size(px(340.), px(305.)));

    let wait =
        |cx: &mut gpui::VisualTestContext, checkpoint: &str, ready: &dyn Fn(&Updates) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                if updates.read_with(cx, |view, _| ready(view)) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{checkpoint} timed out; outcomes: {:?}, error: {:?}",
                    updates.read_with(cx, |view, _| view.outcomes.clone()),
                    updates.read_with(cx, |view, _| view.status_error.clone())
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        };
    let click = |cx: &mut gpui::VisualTestContext, label| {
        let bounds = cx
            .debug_bounds(label)
            .unwrap_or_else(|| panic!("missing {label}"));
        cx.simulate_click(bounds.center(), Modifiers::none());
    };
    let scroll = |cx: &mut gpui::VisualTestContext, delta| {
        cx.simulate_event(ScrollEvent {
            position: point(px(170.), px(215.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
    };
    wait(cx, "inventory", &|view| view.status.is_some());
    click(cx, "update-app browser");
    wait(cx, "Browser download", &|view| {
        matches!(
            view.outcomes.get("app browser"),
            Some(Outcome::Running(Phase::Downloading {
                received: 1024,
                total: Some(4096)
            }))
        )
    });
    assert_eq!(
        remuda_tray::update_lock(&cli).unwrap_err(),
        "An update is already running for this installation."
    );
    click(cx, "update-app browser");
    scroll(cx, -125.);
    assert!(updates.read_with(cx, |view, _| view.list_scroll.offset().y) < px(0.));
    assert!(cx.debug_bounds("update-status-app tui").is_some());
    scroll(cx, 125.);
    fs::write(directory.path().join("continue-browser"), []).unwrap();
    wait(cx, "Browser completion", &|view| {
        view.can_update() && matches!(view.outcomes.get("app browser"), Some(Outcome::Completed))
    });

    scroll(cx, -100.);
    click(cx, "update-app tui");
    wait(cx, "TUI download", &|view| {
        matches!(
            view.outcomes.get("app tui"),
            Some(Outcome::Running(Phase::Downloading {
                received: 512,
                total: None
            }))
        )
    });
    fs::write(directory.path().join("continue-tui"), []).unwrap();
    wait(cx, "TUI verify error", &|view| {
        view.can_update()
            && matches!(
                view.outcomes.get("app tui"),
                Some(Outcome::Failed(Phase::Verifying, message)) if message == "invalid package checksum"
            )
    });
    assert!(cx.debug_bounds("update-failed").is_some());
    assert!(cx.debug_bounds("update-completed").is_some());
    assert_eq!(
        fs::read_to_string(directory.path().join("invoked")).unwrap(),
        "browser\ntui\n"
    );
    // Closing the only window must not cut the pipes of the running command.
    fs::remove_file(directory.path().join("continue-browser")).unwrap();
    scroll(cx, 600.);
    click(cx, "update-app browser");
    wait(cx, "download before closing", &|view| {
        matches!(
            view.outcomes.get("app browser"),
            Some(Outcome::Running(Phase::Downloading { .. }))
        )
    });
    cx.update(|window, _| window.remove_window());
    assert!(updating.get());
    fs::write(directory.path().join("continue-browser"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while updating.get() {
        cx.run_until_parked();
        assert!(
            Instant::now() < deadline,
            "update should finish after closing the window"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(matches!(
        updates.read_with(cx, |view, _| view.outcomes.get("app browser").cloned()),
        Some(Outcome::Completed)
    ));
}
