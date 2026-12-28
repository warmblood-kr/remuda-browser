use super::*;
#[cfg(unix)]
use crate::test_support::daemon_is_definitively_gone;
use remuda_core::Size;

const REAL_OUTPUT_WAIT: Duration = Duration::from_secs(60);
const REAL_OUTPUT_POLL: Duration = Duration::from_millis(50);

#[test]
fn old_mouse_state_wire_shape_defaults_bracketed_paste_to_off() {
    let state: remuda_core::session::agent::MouseState =
        serde_json::from_str(r#"{"mode":"None","encoding":"Default"}"#).unwrap();
    assert!(!state.bracketed_paste);
}

fn wait_for_output<T>(
    mut check: impl FnMut() -> Option<T>,
    timeout_message: impl FnMut() -> String,
) -> T {
    let deadline = Instant::now() + REAL_OUTPUT_WAIT;
    let mut timeout_message = timeout_message;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "{}", timeout_message());
        std::thread::sleep(REAL_OUTPUT_POLL);
    }
}

#[test]
fn anchor_capture_retries_when_history_advances_between_captures() {
    let captures = [(10_000, 10_044), (10_000, 10_050), (10_000, 10_050)];
    let mut requested_offsets = Vec::new();
    let (_, _, total, offset, anchor_total) = capture_anchored(28, 10_038, |requested| {
        requested_offsets.push(requested);
        let (rows, total) = captures[requested_offsets.len() - 1];
        Ok(((), rows, total))
    })
    .expect("capture stabilizes");

    assert_eq!(requested_offsets, [28, 34, 40]);
    assert_eq!(offset, 40);
    assert_eq!(total, 10_050);
    assert_eq!(anchor_total, 10_050);
}

#[test]
fn anchor_capture_stops_retrying_when_output_never_quiets() {
    let mut calls = 0;
    let (requested, rows, total, offset, anchor_total) =
        capture_anchored(28, 10_038, |requested| {
            calls += 1;
            assert!(calls <= 3, "anchor capture exceeded its retry budget");
            Ok((requested, 10_000, 10_038 + calls * 6))
        })
        .expect("bounded capture returns its final consistent snapshot");

    assert_eq!(calls, 3);
    assert_eq!(requested, 40);
    assert_eq!(rows, 10_000);
    assert_eq!(total, 10_056);
    assert_eq!(offset, 40);
    // Offset 40 was chosen from total 10_050; the 6 rows after it are the
    // drift the next frame still owes.
    assert_eq!(anchor_total, 10_050);

    let mut next_offsets = Vec::new();
    let (_, _, _, next_offset, _) = capture_anchored(offset, anchor_total, |requested| {
        next_offsets.push(requested);
        let total = 10_060;
        Ok(((), 10_000, total))
    })
    .expect("the next frame catches up to output seen during capped retries");
    // Back on the content first shown: offset 28 at 10_038 is 28 + 22 here.
    assert_eq!(next_offsets, [40, 50]);
    assert_eq!(next_offset, 50);
}

/// Capped retries on every frame (a slow capture under steady output) must
/// not let the offset run ahead of the output: CI's hosted runs climbed to
/// the top of history while the wheel scrolled down (#713).
#[test]
fn capped_anchor_retries_on_every_frame_keep_the_content_anchored() {
    let (mut offset, mut anchor_total, mut total) = (28, 10_038, 10_038);
    for _ in 0..20 {
        let (_, _, _, next, next_total) = capture_anchored(offset, anchor_total, |requested| {
            total += 6;
            Ok((requested, 10_000, total))
        })
        .expect("bounded capture");
        offset = next;
        anchor_total = next_total;
    }
    // 20 frames of 3 captures each saw 360 new rows; the shown offset was
    // chosen one capture (6 rows) before the last one.
    assert_eq!(offset, 28 + 360 - 6);
    assert_eq!(anchor_total, total - 6);
}

/// The regression docs/steps/017 guards: an idle *list*-focused herd must not
/// redo the full IPC cycle on every poll wake — `run` only uses the
/// faster `TICK_TYPING` gate for a focused session, see the next test.
#[test]
fn an_idle_list_refreshes_on_the_slow_tick_not_every_poll_wake() {
    let mut refreshes = 0;
    let mut cadence = RefreshCadence::new(Duration::ZERO);
    for wake in 1..=25 {
        if cadence.take(TICK_TYPING * wake, TICK, false) {
            refreshes += 1;
        }
    }
    assert!(
        refreshes <= 5,
        "an idle list must not redo the full IPC cycle on every \
             {TICK_TYPING:?} poll wake — got {refreshes} refreshes in one \
             simulated second; gating on TICK_TYPING gives 25"
    );
}

/// The lag docs/steps/026 fixes: a keystroke's echo can land just after the
/// capture that missed it, and `run` gates the retry on `TICK_TYPING`
/// while focused, so the corrected screen is ~40ms behind, not 250ms.
#[test]
fn a_focused_sessions_late_echo_is_retried_within_the_typing_tick() {
    let mut cadence = RefreshCadence::new(Duration::ZERO);
    assert!(
        !cadence.take(TICK_TYPING - Duration::from_millis(1), TICK_TYPING, false),
        "sanity: not yet at the boundary"
    );
    assert!(
        cadence.take(TICK_TYPING, TICK_TYPING, false),
        "a focused session's unforced refresh must fire within TICK_TYPING, \
             not wait out the rest of TICK"
    );
}

/// The other half of the report: typing does not wait for a tick at all.
/// Echoing a keystroke has always meant an immediate refresh, and that is
/// still true — it is proportional to typing speed, not the bug.
#[test]
fn a_key_forces_an_immediate_refresh_regardless_of_the_tick() {
    assert!(
        RefreshCadence::new(Duration::ZERO).take(Duration::ZERO, TICK, true),
        "a keystroke must not wait for a tick to be echoed"
    );
}

/// Sanity on the list-tick boundary itself, so the tests above cannot
/// both pass by accident of a threshold that admits everything or nothing.
#[test]
fn refresh_waits_for_the_slow_tick_when_nothing_forced_it() {
    let mut cadence = RefreshCadence::new(Duration::ZERO);
    assert!(!cadence.take(TICK - Duration::from_millis(1), TICK, false));
    assert!(cadence.take(TICK, TICK, false));
}

fn row(name: &str, alive: bool, attached: bool) -> SessionSummary {
    SessionSummary {
        id: String::new(),
        name: name.into(),
        instance_id: Some("test-session".into()),
        output_version: Some(0),
        alive,
        idle: Duration::from_secs(4),
        output_idle: Some(Duration::from_secs(4)),
        size: Size::new(80, 24),
        attached,
        human_idle: None,
        mouse_tracking: false,
        unavailable: false,
        remote_input_disabled: false,
        team: None,
        program_status: None,
        program_title: None,
        program_status_age_ms: None,
    }
}

fn make_keymap_ui(rows: Vec<SessionSummary>) -> Ui {
    let mut ui = Ui::new(rows, "/bin/sh", None);
    ui.set_keymap(crate::terminal::keybindings::Snapshot::from_json(r#"{"generation":1,"ready":true,"rows":[{"context":"session.list.browse","key":"l","action":"session.toggle_list","help":"list"}]}"#).unwrap());
    ui
}

fn make_ui(rows: Vec<SessionSummary>) -> Ui {
    let mut ui = make_keymap_ui(rows);
    // Unit fixtures use the same row contract the Lua renderer publishes.
    ui.session_rows = 3;
    ui.preview_rows = 23;
    ui
}

#[test]
fn short_terminal_preview_keeps_a_top_line_visible_at_all_supported_heights() {
    let mut ui = make_ui(vec![row("shell", true, false)]);
    ui.list_visible = false;
    let mut cells = vec![vec![remuda_core::session::agent::StyledCell::default(); 80]; 24];
    for (col, ch) in "one-line".chars().enumerate() {
        cells[0][col] = remuda_core::session::agent::StyledCell {
            text: ch.to_string(),
            ..remuda_core::session::agent::StyledCell::default()
        };
    }
    let cursor = remuda_core::session::agent::Cursor {
        row: 0,
        col: 8,
        visible: true,
    };

    for terminal_rows in [10, 12, 16, 20, 24] {
        let frame = render_styled(&ui, &cells, cursor, "test", 80, terminal_rows);
        assert!(
            frame.contains("one-line"),
            "top-line session content disappeared at terminal height {terminal_rows}"
        );
    }
}

#[test]
fn a_visible_cursor_stays_in_a_short_crop_even_with_a_footer_below_it() {
    fn cell(text: &str) -> remuda_core::session::agent::StyledCell {
        remuda_core::session::agent::StyledCell {
            text: text.into(),
            ..Default::default()
        }
    }
    let mut cells = vec![vec![cell(" "); 80]; 24];
    cells[0][0] = cell("cursor");
    cells[23][0] = cell("footer");
    let cursor = Cursor {
        row: 0,
        col: 0,
        visible: true,
    };

    let mut ui = make_ui(vec![row("shell", true, false)]);
    ui.list_visible = false;
    for body in [2, 3] {
        let frame = render_styled(&ui, &cells, cursor, "test", 80, body + 1);
        let (lines, _) = crop_styled(&cells, 80, body, 0, cursor.row as usize);
        assert!(lines.iter().any(|line| line.contains("cursor")));
        assert!(
            frame.contains("cursor"),
            "cursor row was cropped: {frame:?}"
        );
        assert!(frame.contains("\x1b[1;1H"), "caret was cropped: {frame:?}");
    }
}

#[test]
fn hidden_cursor_keeps_the_bottom_crop_stable_as_historical_output_grows() {
    fn cell(text: &str) -> remuda_core::session::agent::StyledCell {
        remuda_core::session::agent::StyledCell {
            text: text.into(),
            ..Default::default()
        }
    }
    let mut before = vec![vec![cell(" "); 80]; 24];
    before[20][0] = cell("older");
    let mut after = before.clone();
    after[21][0] = cell("new output");
    let hidden = hidden_cursor();

    let mut ui = make_ui(vec![row("shell", true, false)]);
    ui.list_visible = false;
    ui.scrollback.entry("shell".into()).or_default().offset = 5;
    let before_offset = preview_row_offset(&before, hidden, 2, true);
    let after_offset = preview_row_offset(&after, hidden, 2, true);
    assert_eq!(
        before_offset, after_offset,
        "historical view must not follow new last text row"
    );
    let before_frame = render_styled(&ui, &before, hidden, "test", 80, 3);
    let after_frame = render_styled(&ui, &after, hidden, "test", 80, 3);
    assert_eq!(
        before_frame, after_frame,
        "new output must not move the short historical crop"
    );
}

#[cfg(windows)]
fn streaming_command(_unix_script: &str, windows_script: &str) -> Vec<String> {
    vec![
        "powershell.exe".into(),
        "-NoLogo".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-Command".into(),
        windows_script.into(),
    ]
}

#[cfg(not(windows))]
fn streaming_command(unix_script: &str, _windows_script: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), unix_script.into()]
}

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn the_selection_stops_at_both_ends() {
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    ui.on_key(press(KeyCode::Up));
    assert_eq!(ui.selected, 0, "up at the top stays");
    ui.on_key(press(KeyCode::Down));
    ui.on_key(press(KeyCode::Down));
    assert_eq!(ui.selected, 1, "down at the bottom stays");
}

#[test]
fn selected_session_stays_visible_when_the_list_exceeds_a_short_terminal() {
    let mut ui = make_ui(
        (0..12)
            .map(|index| row(&format!("session-{index}"), true, false))
            .collect(),
    );
    for _ in 0..11 {
        ui.on_key(press(KeyCode::Down));
    }

    let frame = render(&ui, "", "test", 80, 24);
    assert!(
        frame.contains("\x1b[19;1H\x1b[7msession-11\x1b[0m"),
        "the selected final session must be rendered in the 24-row viewport: {frame:?}"
    );
    assert!(
        !frame.contains("session-0"),
        "the list must have advanced rather than rendering only its initial rows"
    );
}

#[test]
fn list_wheel_scrolls_one_session_and_moves_selection_with_the_viewport() {
    let mut ui = make_ui(
        (0..12)
            .map(|index| row(&format!("session-{index}"), true, false))
            .collect(),
    );
    let wheel = |kind| MouseEvent {
        kind,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };

    assert_eq!(
        ui.on_mouse(wheel(MouseEventKind::ScrollDown), 80, 24),
        Action::Nothing
    );
    assert_eq!(ui.list_first_visible, Some(1));
    assert_eq!(ui.selected, 1, "selection follows the viewport when needed");

    ui.on_mouse(wheel(MouseEventKind::ScrollUp), 80, 24);
    assert_eq!(ui.list_first_visible, Some(0));
    assert_eq!(ui.selected, 1, "selection stays visible while scrolling up");
}

#[test]
fn list_wheel_clamps_at_both_ends() {
    let mut ui = make_ui(
        (0..12)
            .map(|index| row(&format!("session-{index}"), true, false))
            .collect(),
    );
    let wheel = |kind| MouseEvent {
        kind,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };

    ui.on_mouse(wheel(MouseEventKind::ScrollUp), 80, 24);
    assert_eq!(ui.list_first_visible, Some(0));
    for _ in 0..20 {
        ui.on_mouse(wheel(MouseEventKind::ScrollDown), 80, 24);
    }
    assert_eq!(ui.list_first_visible, Some(5));
    assert_eq!(ui.selected, 5);
    for _ in 0..20 {
        ui.on_mouse(wheel(MouseEventKind::ScrollDown), 80, 24);
    }
    assert_eq!(ui.list_first_visible, Some(5));
    assert_eq!(ui.selected, 5);
}

#[test]
fn clicking_the_top_visible_session_keeps_the_list_under_the_pointer() {
    let mut ui = make_ui(
        (0..12)
            .map(|index| row(&format!("session-{index}"), true, false))
            .collect(),
    );
    for _ in 0..11 {
        ui.on_key(press(KeyCode::Down));
    }

    let before = render(&ui, "", "test", 80, 24);
    let before_top = before.split("\x1b[2;1H").next().expect("first row exists");
    assert!(
        before_top.contains("session-5"),
        "top row before click: {before_top:?}"
    );

    assert_eq!(
        ui.on_mouse(click(5, 0), 80, 24),
        Action::Focus("session-5".into())
    );
    assert_eq!(ui.selected, 5);

    let after = render(&ui, "", "test", 80, 24);
    let after_top = after.split("\x1b[2;1H").next().expect("first row exists");
    assert!(
        after_top.contains("session-5"),
        "clicking the first visible row must not move the list: {after_top:?}"
    );
    assert!(
        !after_top.contains("session-0"),
        "the list must not snap back to its first row: {after_top:?}"
    );

    ui.on_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
    ui.on_key(press(KeyCode::Up));
    assert_eq!(ui.selected, 4);
    let after_navigation = render(&ui, "", "test", 80, 24);
    let navigation_top = after_navigation
        .split("\x1b[2;1H")
        .next()
        .expect("first row exists");
    assert!(
        navigation_top.contains("session-4"),
        "keyboard movement should scroll just enough to keep selection visible: {navigation_top:?}"
    );
}

#[test]
fn enter_points_the_keyboard_at_the_selected_session() {
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    ui.on_key(press(KeyCode::Char('j')));
    assert_eq!(ui.on_key(press(KeyCode::Enter)), Action::Focus("b".into()));
    assert_eq!(ui.focus, Focus::Session);
    assert_eq!(ui.selected().unwrap().name, "b");
    // The list stays on screen: nothing about entering removes a session.
    assert_eq!(ui.sessions.len(), 2);
}

#[test]
fn timed_out_input_sets_notice_and_ctrl_backslash_keeps_the_list_focus() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    ui.focus = Focus::Session;
    let mut held = Some(());

    input_write_failed(
        &mut ui,
        "a",
        &std::io::Error::new(std::io::ErrorKind::TimedOut, "write deadline"),
        &mut held,
    );

    assert_eq!(ui.focus, Focus::List);
    assert!(held.is_none(), "a failed Hold must be released");
    assert!(ui
        .notice
        .as_deref()
        .unwrap()
        .contains("this key batch may not have been delivered"));
    assert!(ui
        .notice
        .as_deref()
        .unwrap()
        .contains("a large paste may be cut mid-way; check the session"));
    assert!(!ui.notice.as_deref().unwrap().contains("dropped"));
    ui.on_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
    assert_eq!(ui.focus, Focus::List, "the next Ctrl-\\ event is handled");
}

#[test]
fn closed_input_pipe_has_a_distinct_notice_from_a_stuck_write() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    let mut held = None::<()>;
    input_write_failed(
        &mut ui,
        "a",
        &std::io::Error::new(std::io::ErrorKind::BrokenPipe, "peer closed"),
        &mut held,
    );

    assert!(ui.notice.as_deref().unwrap().contains("input pipe closed"));
    assert!(!ui.notice.as_deref().unwrap().contains("input stuck"));
}

fn click(col: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// docs/steps/028: a click is the same `Action` `↓ ↓ ⏎` already produces.
#[test]
fn a_click_on_a_list_row_selects_and_enters_it_like_arrow_plus_enter() {
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    assert_eq!(ui.on_mouse(click(5, 4), 80, 24), Action::Focus("b".into()));
    assert_eq!(ui.selected, 1, "clicked the second row");
    assert_eq!(ui.focus, Focus::Session, "a click enters, same as Enter");
}

#[test]
fn mouse_actions_are_ignored_after_daemon_is_gone() {
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    ui.daemon_gone = Some("/tmp/dead.sock".into());
    assert_eq!(ui.on_mouse(click(5, 4), 80, 24), Action::Nothing);
    assert_eq!(ui.focus, Focus::List);
    assert_eq!(ui.selected, 0);
}

#[test]
fn clicks_start_on_the_first_row_and_stop_after_the_list() {
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    assert_eq!(
        ui.on_mouse(click(5, 0), 80, 24),
        Action::Focus("a".into()),
        "the first terminal row selects the first session"
    );
    assert_eq!(ui.selected, 0, "first row selected a");
    assert_eq!(ui.focus, Focus::Session, "the first row click enters a");
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    // Screen row 8 (0-based 7) is past "b" — the herd has 6 rows.
    assert_eq!(
        ui.on_mouse(click(5, 7), 80, 24),
        Action::Nothing,
        "past the last row"
    );
    assert_eq!(ui.selected, 0, "unmoved by the out-of-range click");
}

/// Only a press selects. A release or a drag reaching here (e.g. the drag
/// tail of a click that started off the list) must be inert.
#[test]
fn a_release_or_drag_alone_never_selects() {
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    let up = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 5,
        row: 2,
        modifiers: KeyModifiers::NONE,
    };
    let drag = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: 5,
        row: 2,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(ui.on_mouse(up, 80, 24), Action::Nothing);
    assert_eq!(ui.selected, 0, "a release did not select");
    assert_eq!(ui.on_mouse(drag, 80, 24), Action::Nothing);
    assert_eq!(ui.selected, 0, "a drag did not select");
}

/// docs/steps/030: a click on a *different* list row switches straight to it
/// even while another session is already attached — the one-way door
/// #028 left. See docs/steps/030 for the full before/after.
#[test]
fn a_click_on_a_different_list_row_switches_focus_even_while_attached() {
    let mut ui = make_ui(vec![row("a", true, false), row("b", true, false)]);
    assert_eq!(ui.on_key(press(KeyCode::Enter)), Action::Focus("a".into()));
    assert_eq!(ui.focus, Focus::Session);
    assert_eq!(
        ui.on_mouse(click(5, 4), 80, 24),
        Action::Focus("b".into()),
        "row 2 (0-based) is \"b\" — clicking it must switch, not be ignored"
    );
    assert_eq!(ui.focus, Focus::Session, "still attached, now to \"b\"");
    assert_eq!(ui.selected, 1, "the click's row did override it");
}

/// The ⒝ half of docs/steps/030: a click inside the session pane forwards as
/// a real SGR mouse report at the child's OWN coordinates — screen (20,
/// 5) lands at child (3, 6), not (20, 5). See docs/steps/030 for the math.
#[test]
fn a_click_inside_the_session_pane_is_forwarded_to_the_child_as_a_click() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    assert_eq!(ui.on_key(press(KeyCode::Enter)), Action::Focus("a".into()));
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 19, // screen col 20, 1-based
        row: 4,     // screen row 5, 1-based
        modifiers: KeyModifiers::NONE,
    };
    let expected = remuda_core::terminal::keys::mouse("left", 3, 6).unwrap();
    assert_eq!(
        ui.on_mouse(event, 80, 24),
        Action::Type(expected),
        "the click must reach the child at its OWN (3, 6), not remuda's screen (20, 5)"
    );
}

/// The divider column is part of neither pane — a click there selects
/// nothing and forwards nothing.
#[test]
fn a_click_on_the_divider_is_a_no_op() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    ui.on_key(press(KeyCode::Enter));
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 16, // screen col 17 = list_w(16) + 1: the divider
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(ui.on_mouse(event, 80, 24), Action::Nothing);
}

#[test]
fn dragging_the_divider_sets_a_clamped_list_width() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 16,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    ui.on_mouse(down, 120, 24);
    let drag = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: 54,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    ui.on_mouse(drag, 120, 24);
    assert_eq!(ui.list_width, Some(55));
    let up = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 54,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    ui.on_mouse(up, 120, 24);
    assert!(!ui.dragging_divider);
}

/// Nothing is attached, so a click landing where the pane *would* be has
/// nothing to forward to — this is what keeps a stray click from ever
/// reaching a child that was never asked to receive it.
#[test]
fn a_click_in_the_pane_region_with_nothing_attached_is_a_no_op() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 19,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(ui.on_mouse(event, 80, 24), Action::Nothing);
    assert_eq!(ui.focus, Focus::List, "unmoved — nothing was attached");
}

#[test]
fn shift_wheel_is_forwarded_to_the_child_tui() {
    let mut session = row("a", true, false);
    session.mouse_tracking = true;
    let mut ui = make_ui(vec![session]);
    ui.on_key(press(KeyCode::Enter));
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 19,
        row: 4,
        modifiers: KeyModifiers::SHIFT,
    };
    assert_eq!(
        ui.on_mouse(wheel, 80, 24),
        Action::Type(remuda_core::terminal::keys::mouse("wheel-down", 3, 5).unwrap())
    );
}

#[test]
fn any_session_key_returns_scrollback_to_live_follow() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    assert_eq!(ui.on_key(press(KeyCode::Enter)), Action::Focus("a".into()));
    ui.scrollback.insert(
        "a".into(),
        ScrollState {
            offset: 7,
            history_rows: 20,
            ..ScrollState::default()
        },
    );

    assert_eq!(ui.on_key(press(KeyCode::Null)), Action::Nothing);
    assert_eq!(ui.scrollback["a"].offset, 0);
}

#[test]
fn scrolled_preview_shows_indicator_in_plain_and_styled_frames_until_live() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    ui.scrollback.insert(
        "a".into(),
        ScrollState {
            offset: 3,
            history_rows: 20,
            ..ScrollState::default()
        },
    );
    let indicator = "[scrollback: 3 rows — any key returns]";
    let plain = render(&ui, "older content", "test", 80, 24);
    assert!(plain.contains(indicator), "plain frame: {plain:?}");

    let cells = vec![vec![remuda_core::session::agent::StyledCell::default(); 80]; 24];
    let styled = render_styled(
        &ui,
        &cells,
        Cursor {
            row: 0,
            col: 0,
            visible: false,
        },
        "test",
        80,
        24,
    );
    assert!(styled.contains(indicator), "styled frame: {styled:?}");

    scroll_selected(&mut ui, -3);
    let live = render(&ui, "current content", "test", 80, 24);
    assert!(!live.contains("[scrollback:"), "live frame: {live:?}");
}

#[test]
fn paging_moves_by_one_preview_page_and_end_returns_to_follow() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    ui.scrollback.insert(
        "a".into(),
        ScrollState {
            offset: 0,
            history_rows: 100,
            ..ScrollState::default()
        },
    );

    assert_eq!(ui.on_key(press(KeyCode::PageUp)), Action::Scroll(22));
    scroll_selected(&mut ui, 22);
    assert_eq!(ui.scrollback["a"].offset, 22);
    assert_eq!(ui.on_key(press(KeyCode::PageUp)), Action::Scroll(22));
    scroll_selected(&mut ui, 22);
    assert_eq!(ui.scrollback["a"].offset, 44, "two PageUps are two pages");

    assert_eq!(
        ui.on_key(press(KeyCode::PageDown)),
        Action::Scroll(-22),
        "PageDown should move by one preview page"
    );
    scroll_selected(&mut ui, -22);
    assert_eq!(ui.scrollback["a"].offset, 22);
    assert_eq!(ui.on_key(press(KeyCode::PageDown)), Action::Scroll(-22));
    scroll_selected(&mut ui, -22);
    assert_eq!(
        ui.scrollback["a"].offset, 0,
        "PageDown to zero enables follow"
    );

    ui.scrollback.get_mut("a").unwrap().offset = 80;
    assert_eq!(ui.on_key(press(KeyCode::End)), Action::Scroll(i16::MIN));
    scroll_selected(&mut ui, i16::MIN);
    assert_eq!(ui.scrollback["a"].offset, 0);
}

#[test]
fn preview_wheel_down_returns_to_follow_and_clamps_past_bottom() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    let wheel = |kind| MouseEvent {
        kind,
        column: 19,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(
        ui.on_mouse(wheel(MouseEventKind::ScrollUp), 80, 24),
        Action::Scroll(3)
    );
    ui.scrollback.insert(
        "a".into(),
        ScrollState {
            offset: 3,
            history_rows: 30,
            ..ScrollState::default()
        },
    );

    assert_eq!(
        ui.on_mouse(wheel(MouseEventKind::ScrollDown), 80, 24),
        Action::Scroll(-3)
    );
    {
        scroll_state(ui.scrollback.get_mut("a").unwrap(), -3);
        assert_eq!(
            ui.scrollback["a"].offset, 0,
            "wheel-down to the bottom must enable follow"
        );
    }

    assert_eq!(
        ui.on_mouse(wheel(MouseEventKind::ScrollDown), 80, 24),
        Action::Scroll(-3)
    );
    scroll_state(ui.scrollback.get_mut("a").unwrap(), -3);
    assert_eq!(
        ui.scrollback["a"].offset, 0,
        "scrolling past the bottom stays in follow mode"
    );
}

#[test]
fn scrolled_preview_offset_stays_with_its_content_as_history_grows() {
    assert_eq!(anchor_offset_to_new_history(6, 40, 43, 100), 9);
    assert_eq!(anchor_offset_to_new_history(0, 40, 43, 100), 0);
    assert_eq!(anchor_offset_to_new_history(6, 43, 43, 100), 6);
}

#[test]
fn monotonic_history_keeps_anchor_moving_after_the_retained_buffer_is_full() {
    assert_eq!(anchor_offset_to_new_history(6, 20_000, 20_003, 10_000), 9);
    assert_eq!(anchor_offset_to_new_history(0, 20_000, 20_003, 10_000), 0);
}

#[test]
fn session_input_returns_to_live_view_without_swallowing_the_key() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    ui.on_key(press(KeyCode::Enter));
    ui.scrollback.insert(
        "a".into(),
        ScrollState {
            offset: 5,
            history_rows: 20,
            ..ScrollState::default()
        },
    );

    assert_eq!(
        ui.on_key(press(KeyCode::Char('x'))),
        Action::Type(b"x".to_vec())
    );
    assert_eq!(ui.scrollback["a"].offset, 0);
}

fn streaming_preview_ui(path: &Path) -> Ui {
    let response = client::request(path, &Request::List).expect("list the streaming session");
    let Response::Sessions(rows) = response else {
        panic!("expected the streaming session list, got {response:?}");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "stream");
    assert!(rows[0]
        .instance_id
        .as_ref()
        .is_some_and(|id| !id.is_empty()));
    make_ui(rows)
}

#[test]
fn real_preview_follows_output_after_wheel_returns_to_bottom() {
    let path = scratch_socket("preview-follow-after-wheel");
    let _daemon = daemon_at(&path);
    let command = streaming_command(
        "i=0; while [ $i -lt 200 ]; do printf 'newest-%03d\\n' $i; i=$((i + 1)); sleep 0.02; done; sleep 3",
        "$ErrorActionPreference='Stop'; for ($i=0; $i -lt 200; $i++) { Write-Output ('newest-{0:D3}' -f $i); Start-Sleep -Milliseconds 20 }; Start-Sleep -Seconds 3",
    );
    let response = client::request(
        &path,
        &Request::New {
            name: Some("stream".into()),
            command,
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new streaming session");
    assert_eq!(response, Response::Value("stream".into()));

    let mut ui = streaming_preview_ui(&path);
    wait_for_output(
        || {
            capture_preview(&path, &mut ui, "stream").expect("initial live preview");
            (ui.scrollback["stream"].history_rows >= 40).then_some(())
        },
        || "output did not reach scrollback".into(),
    );
    let wheel = |kind| MouseEvent {
        kind,
        column: 19,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    for _ in 0..10 {
        assert_eq!(
            ui.on_mouse(wheel(MouseEventKind::ScrollUp), 80, 24),
            Action::Scroll(3)
        );
        scroll_selected(&mut ui, 3);
        capture_preview(&path, &mut ui, "stream").expect("capture scrolling output");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ui.scrollback["stream"].offset >= 30);

    let mut trail = Vec::new();
    for _ in 0..60 {
        assert_eq!(
            ui.on_mouse(wheel(MouseEventKind::ScrollDown), 80, 24),
            Action::Scroll(-3)
        );
        scroll_selected(&mut ui, -3);
        let started = Instant::now();
        if let Err(error) = capture_preview(&path, &mut ui, "stream") {
            panic!("capture while returning live: {error}; offset/rows/total/ms: {trail:?}");
        }
        let state = ui.scrollback["stream"];
        trail.push((
            state.offset,
            state.history_rows,
            state.history_total,
            started.elapsed().as_millis(),
        ));
        if state.offset == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        ui.scrollback["stream"].offset, 0,
        "offset/rows/total/ms per step: {trail:?}"
    );

    let last_frame = std::cell::RefCell::new(String::new());
    wait_for_output(
        || {
            let (cells, _, cursor) =
                capture_preview(&path, &mut ui, "stream").expect("capture the streaming preview");
            let frame = render_styled(&ui, &cells, cursor, "default", 80, 25);
            *last_frame.borrow_mut() = frame.clone();
            frame.contains("newest-199").then_some(())
        },
        || {
            format!(
                "latest output never appeared after returning to bottom: {:?}",
                last_frame.borrow()
            )
        },
    );
    let _ = client::request(
        &path,
        &Request::Close {
            name: "stream".into(),
            instance_id: None,
            confirm: None,
        },
    );
}

#[test]
fn real_preview_keeps_scrolled_content_anchored_while_output_arrives() {
    let path = scratch_socket("preview-content-anchor");
    let _daemon = daemon_at(&path);
    let command = streaming_command(
        "i=0; while [ $i -lt 70 ]; do printf 'row-%02d\\n' $i; i=$((i + 1)); sleep 0.1; done; sleep 3",
        "$ErrorActionPreference='Stop'; for ($i=0; $i -lt 70; $i++) { Write-Output ('row-{0:D2}' -f $i); Start-Sleep -Milliseconds 100 }; Start-Sleep -Seconds 3",
    );
    let response = client::request(
        &path,
        &Request::New {
            name: Some("stream".into()),
            command,
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new streaming session");
    assert_eq!(response, Response::Value("stream".into()));

    let mut ui = streaming_preview_ui(&path);
    wait_for_output(
        || {
            capture_preview(&path, &mut ui, "stream").expect("capture preview");
            (ui.scrollback["stream"].history_rows >= 3).then_some(())
        },
        || "output did not reach scrollback".into(),
    );
    assert_eq!(
        ui.on_mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 19,
                row: 4,
                modifiers: KeyModifiers::NONE,
            },
            80,
            24,
        ),
        Action::Scroll(3)
    );
    scroll_selected(&mut ui, 3);
    let (anchor_cells, _, _) = capture_preview(&path, &mut ui, "stream").expect("scroll up");
    let anchor_text = terminal_rows_text(&anchor_cells);
    let anchor_history = ui.scrollback["stream"].history_rows;

    // A capture taken while output is still arriving may settle on a stale
    // offset that the next frame corrects (see `capture_anchored`), so keep
    // polling until one capture is exact instead of asserting on the first.
    let last = std::cell::RefCell::new(String::new());
    let started = Instant::now();
    wait_for_output(
        || {
            let (cells, _, _) = capture_preview(&path, &mut ui, "stream").unwrap_or_else(|error| {
                panic!(
                    "capture output after {:?}: {error}; last capture: {}",
                    started.elapsed(),
                    last.borrow()
                )
            });
            let state = ui.scrollback["stream"];
            let expected = (3 + state.history_rows).saturating_sub(anchor_history);
            *last.borrow_mut() = format!(
                "offset {} (expected {expected}), rows {} (anchor {anchor_history}), \
                 total {}, content moved: {}",
                state.offset,
                state.history_rows,
                state.history_total,
                terminal_rows_text(&cells) != anchor_text
            );
            if state.history_rows < anchor_history + 3 {
                return None;
            }
            let exact = state.offset == expected && terminal_rows_text(&cells) == anchor_text;
            exact.then_some(())
        },
        || {
            format!(
                "scrolled content never stayed anchored as history grew; last capture: {}",
                last.borrow()
            )
        },
    );
    let _ = client::request(
        &path,
        &Request::Close {
            name: "stream".into(),
            instance_id: None,
            confirm: None,
        },
    );
}

#[test]
fn real_preview_keeps_content_anchored_after_wheel_down_enters_settle() {
    let path = scratch_socket("preview-settle-content-anchor");
    let _daemon = daemon_at(&path);
    let command = streaming_command(
        "i=0; while [ $i -lt 90 ]; do printf 'settle-%03d\\n' $i; i=$((i + 1)); sleep 0.1; done; sleep 2",
        "$ErrorActionPreference='Stop'; for ($i=0; $i -lt 90; $i++) { Write-Output ('settle-{0:D3}' -f $i); Start-Sleep -Milliseconds 100 }; Start-Sleep -Seconds 2",
    );
    let response = client::request(
        &path,
        &Request::New {
            name: Some("stream".into()),
            command,
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new streaming session");
    assert_eq!(response, Response::Value("stream".into()));

    let mut ui = streaming_preview_ui(&path);
    wait_for_output(
        || {
            capture_preview(&path, &mut ui, "stream").expect("capture preview");
            (ui.scrollback["stream"].history_rows >= 40).then_some(())
        },
        || "output did not reach scrollback".into(),
    );
    let wheel = |kind| MouseEvent {
        kind,
        column: 19,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    for _ in 0..5 {
        assert_eq!(
            ui.on_mouse(wheel(MouseEventKind::ScrollUp), 80, 24),
            Action::Scroll(3)
        );
        scroll_selected(&mut ui, 3);
        capture_preview(&path, &mut ui, "stream").expect("capture scroll-up");
    }
    assert_eq!(
        ui.on_mouse(wheel(MouseEventKind::ScrollDown), 80, 24),
        Action::Scroll(-3)
    );
    scroll_selected(&mut ui, -3);
    let (anchor_cells, _, _) = capture_preview(&path, &mut ui, "stream").expect("enter settle");
    let anchor_text = terminal_rows_text(&anchor_cells);
    let anchor_history = ui.scrollback["stream"].history_rows;

    wait_for_output(
        || {
            let (cells, _, _) = capture_preview(&path, &mut ui, "stream").expect("capture output");
            let state = ui.scrollback["stream"];
            if state.history_rows >= anchor_history + 3 {
                assert_eq!(
                    terminal_rows_text(&cells),
                    anchor_text,
                    "wheel-down settle must preserve the visible history rows"
                );
                Some(())
            } else {
                None
            }
        },
        || "history did not grow while in wheel-down settle".into(),
    );
    let _ = client::request(
        &path,
        &Request::Close {
            name: "stream".into(),
            instance_id: None,
            confirm: None,
        },
    );
}

#[test]
// Windows drifts at the 10k cap under ConPTY: #201.
#[cfg(unix)]
fn real_preview_keeps_content_anchored_after_scrollback_reaches_its_cap() {
    let path = scratch_socket("preview-content-anchor-at-cap");
    let _daemon = daemon_at(&path);
    let command = streaming_command(
        "i=0; while [ $i -lt 10100 ]; do printf 'row-%05d\\n' $i; i=$((i + 1)); done; j=0; while [ $j -lt 30 ]; do printf 'tail-%02d\\n' $j; j=$((j + 1)); sleep 0.1; done; sleep 3",
        "$ErrorActionPreference='Stop'; for ($i=0; $i -lt 10100; $i++) { Write-Output ('row-{0:D5}' -f $i) }; for ($j=0; $j -lt 30; $j++) { Write-Output ('tail-{0:D2}' -f $j); Start-Sleep -Milliseconds 100 }; Start-Sleep -Seconds 3",
    );
    let response = client::request(
        &path,
        &Request::New {
            name: Some("stream".into()),
            command,
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new long-running session");
    assert_eq!(response, Response::Value("stream".into()));

    let mut ui = streaming_preview_ui(&path);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        capture_preview(&path, &mut ui, "stream").expect("capture history");
        let state = ui.scrollback["stream"];
        if state.history_rows == 10_000 && state.history_total > 10_000 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "history did not reach the 10k cap"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ui.on_key(press(KeyCode::PageUp)), Action::Scroll(22));
    scroll_selected(&mut ui, 22);
    let (anchor_cells, _, _) = capture_preview(&path, &mut ui, "stream").expect("scroll up");
    let anchor_text = terminal_rows_text(&anchor_cells);
    let anchor_total = ui.scrollback["stream"].history_total;
    let initial_offset = ui.scrollback["stream"].offset;

    loop {
        let (cells, _, _) = capture_preview(&path, &mut ui, "stream").expect("capture tail");
        let state = ui.scrollback["stream"];
        if state.history_total >= anchor_total + 4 {
            let visible_text = terminal_rows_text(&cells);
            let text_matches = visible_text == anchor_text;
            assert_eq!(
                state.history_rows, 10_000,
                "retained history remains capped"
            );
            #[cfg(unix)]
            assert_eq!(
                state.offset,
                initial_offset + state.history_total - anchor_total,
                "anchor_total={}, history_total={}, initial_offset={}, offset={}, history_rows={}, text_matches={text_matches}",
                anchor_total,
                state.history_total,
                initial_offset,
                state.offset,
                state.history_rows,
            );
            // ConPTY can report repaint/scroll operations with a different
            // row count than the parser's retained history. On Windows the
            // contract is the visible content staying anchored, not matching
            // the Unix counter arithmetic exactly.
            #[cfg(windows)]
            assert!(
                text_matches,
                "Windows anchor drift: anchor_total={}, history_total={}, initial_offset={}, offset={}, history_rows={}, text_matches={text_matches}, anchor_first={:?}, visible_first={:?}",
                anchor_total,
                state.history_total,
                initial_offset,
                state.offset,
                state.history_rows,
                anchor_text.first(),
                visible_text.first(),
            );
            #[cfg(unix)]
            assert!(text_matches, "visible scrollback content drifted");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "new rows did not arrive beyond the cap"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = client::request(
        &path,
        &Request::Close {
            name: "stream".into(),
            instance_id: None,
            confirm: None,
        },
    );
}

fn terminal_rows_text(rows: &[Vec<StyledCell>]) -> Vec<String> {
    rows.iter()
        .map(|row| row.iter().map(|cell| cell.text.as_str()).collect())
        .collect()
}

#[test]
fn ctrl_backslash_is_the_only_key_that_comes_back() {
    let mut ui = make_ui(vec![row("sh", true, false)]);
    ui.on_key(press(KeyCode::Enter));
    assert_eq!(ui.focus, Focus::Session);
    let detach = KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL);
    assert_eq!(ui.on_key(detach), Action::Nothing);
    assert_eq!(ui.focus, Focus::List);
    // And now the same keys are commands again.
    assert_eq!(ui.on_key(press(KeyCode::Char('q'))), Action::Quit);
}

/// crossterm reports 0x1C as `C-4`, because a terminal sends that byte for
/// Ctrl-\ and Ctrl-4 alike. Accepting only `C-\` would leave the key dead
/// on unix — measured against crossterm 0.29's own parser.
#[test]
fn the_detach_byte_is_recognised_however_crossterm_spells_it() {
    for code in [KeyCode::Char('\\'), KeyCode::Char('4')] {
        let mut ui = make_ui(vec![row("sh", true, false)]);
        ui.on_key(press(KeyCode::Enter));
        ui.on_key(KeyEvent::new(code, KeyModifiers::CONTROL));
        assert_eq!(ui.focus, Focus::List, "{code:?} did not come back");
    }
}

#[test]
fn a_key_reaches_the_pty_as_the_bytes_a_terminal_would_have_sent() {
    let mut ui = make_ui(vec![row("sh", true, false)]);
    ui.on_key(press(KeyCode::Enter));
    // Enter is CR, not LF: canonical mode takes CR as submit.
    assert_eq!(
        ui.on_key(press(KeyCode::Enter)),
        Action::Type(b"\r".to_vec())
    );
    assert_eq!(
        ui.on_key(press(KeyCode::Up)),
        Action::Type(b"\x1b[A".to_vec())
    );
    assert_eq!(
        ui.on_key(press(KeyCode::Backspace)),
        Action::Type(vec![0x7f]),
        "backspace sends DEL, not BS"
    );
    assert_eq!(
        ui.on_key(press(KeyCode::BackTab)),
        Action::Type(b"\x1b[Z".to_vec()),
        "shift-tab is its own sequence, and agents cycle modes on it"
    );
    assert_eq!(
        ui.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Action::Type(vec![0x03]),
        "Ctrl-C interrupts the program, it does not quit remuda"
    );
}

#[test]
fn a_session_that_ends_hands_the_keyboard_back() {
    let mut ui = make_ui(vec![row("sh", true, false)]);
    ui.on_key(press(KeyCode::Enter));
    assert_eq!(ui.focus, Focus::Session);
    // What the next `List` returns once the shell has exited and closed.
    ui.sessions.presentation_rows_mut().clear();
    ui.clamp();
    ui.follow_focus(Some("sh"));
    assert_eq!(ui.focus, Focus::List);
}

/// The keyboard is pointed at a name, not at a row. A session vanishing
/// above the focused one shifts every row below it, and focus following the
/// row would start typing into a neighbour.
#[test]
fn focus_follows_the_session_when_the_herd_shifts_under_it() {
    let mut ui = make_ui(vec![
        row("a", true, false),
        row("b", true, false),
        row("c", true, false),
    ]);
    ui.on_key(press(KeyCode::Char('j')));
    ui.on_key(press(KeyCode::Enter));
    assert_eq!(ui.selected().unwrap().name, "b");

    ui.sessions.presentation_rows_mut().remove(0);
    ui.clamp();
    ui.follow_focus(Some("b"));
    assert_eq!(ui.focus, Focus::Session);
    assert_eq!(ui.selected().unwrap().name, "b", "not c");
}

#[test]
fn a_session_someone_else_holds_is_refused_before_the_handover() {
    let mut ui = make_ui(vec![row("busy", true, true)]);
    assert_eq!(ui.on_key(press(KeyCode::Enter)), Action::Nothing);
    assert!(ui.notice.unwrap().contains("attached by someone else"));
}

#[test]
fn a_dead_session_is_not_ridden_it_is_explained() {
    let mut ui = make_ui(vec![row("gone", false, false)]);
    assert_eq!(ui.on_key(press(KeyCode::Enter)), Action::Nothing);
    assert!(ui.notice.unwrap().contains("x clears it"));
}

#[test]
fn killing_a_live_session_asks_and_killing_a_dead_one_does_not() {
    let mut ui = make_ui(vec![row("live", true, false)]);
    assert_eq!(ui.on_key(press(KeyCode::Char('x'))), Action::Nothing);
    assert_eq!(ui.mode, Mode::Confirm("live".into()));
    assert_eq!(
        ui.on_key(press(KeyCode::Char('y'))),
        Action::Kill {
            name: "live".into(),
            instance_id: Some("test-session".into())
        }
    );

    let mut dead = make_ui(vec![row("dead", false, false)]);
    assert_eq!(
        dead.on_key(press(KeyCode::Char('x'))),
        Action::Kill {
            name: "dead".into(),
            instance_id: Some("test-session".into())
        }
    );
}

#[test]
fn anything_but_y_cancels_the_kill() {
    let mut ui = make_ui(vec![row("live", true, false)]);
    ui.on_key(press(KeyCode::Char('x')));
    assert_eq!(ui.on_key(press(KeyCode::Char('n'))), Action::Nothing);
    assert_eq!(ui.mode, Mode::Browse, "and it does not open the new prompt");
}

#[test]
fn an_empty_herd_invites_and_does_not_open_a_prompt_by_itself() {
    let ui = make_ui(vec![]);
    assert_eq!(ui.mode, Mode::Browse, "nothing was opened for the user");
    assert_eq!(ui.focus, Focus::List);
}

#[test]
fn the_prompt_edits_and_starts_what_it_shows() {
    let mut ui = make_ui(vec![]);
    ui.on_key(press(KeyCode::Char('n')));
    ui.on_key(press(KeyCode::Backspace));
    for c in "!".chars() {
        ui.on_key(press(KeyCode::Char(c)));
    }
    assert_eq!(ui.mode, Mode::Prompt("/bin/s!".into()));
    assert_eq!(
        ui.on_key(press(KeyCode::Enter)),
        Action::Start("/bin/s!".into())
    );
    assert_eq!(ui.mode, Mode::Browse);
}

#[test]
fn esc_leaves_the_prompt_without_starting_anything() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    ui.on_key(press(KeyCode::Char('n')));
    assert_eq!(
        ui.mode,
        Mode::Prompt("/bin/sh".into()),
        "n prefills the shell — the prompt is the same wherever it came from"
    );
    assert_eq!(ui.on_key(press(KeyCode::Esc)), Action::Nothing);
    assert_eq!(ui.mode, Mode::Browse);
}

#[test]
fn q_and_ctrl_c_leave_but_only_in_browse() {
    let mut ui = make_ui(vec![row("a", true, false)]);
    assert_eq!(ui.on_key(press(KeyCode::Char('q'))), Action::Quit);
    assert_eq!(
        ui.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Action::Quit
    );
    // In the prompt they are text, not commands — otherwise typing the name
    // of a program with a `q` in it quits.
    ui.on_key(press(KeyCode::Char('n')));
    assert_eq!(ui.on_key(press(KeyCode::Char('q'))), Action::Nothing);
    assert_eq!(ui.mode, Mode::Prompt("/bin/shq".into()));
}

#[test]
fn the_preview_claims_what_the_widest_session_needs() {
    // 120 wide, sessions 80×24: the preview fits exactly and nothing crops.
    assert_eq!(layout(120, 80), (39, 80));
    // Sessions as wide as the terminal: the list floors at 16 and the
    // preview takes the rest, cropping the difference.
    assert_eq!(layout(120, 120), (16, 103));
    // Wide terminal, narrow sessions: the list ceilings at 40.
    assert_eq!(layout(400, 80), (40, 359));
}

#[test]
fn a_shown_list_fits_its_content_without_overriding_a_manual_width() {
    let mut ui = make_ui(vec![row("short", true, false)]);
    ui.sessions_text = vec![
        "\x1b[1mshort\x1b[0m".into(),
        "a rendered detail row that is longer".into(),
        String::new(),
    ];

    ui.on_key(press(KeyCode::Char('l')));
    assert_eq!(
        ui_layout(&ui, 120),
        (0, 120),
        "hidden list uses full preview"
    );
    ui.on_key(press(KeyCode::Char('l')));
    assert_eq!(ui_layout(&ui, 120), (38, 81));

    ui.set_list_width(31, 120);
    assert_eq!(
        ui_layout(&ui, 120),
        (31, 88),
        "dragged width remains preferred"
    );
}

#[test]
fn narrow_terminals_clamp_content_fit_and_manual_widths_without_panicking() {
    let mut ui = make_ui(vec![row("long-enough-to-fit", true, false)]);
    for cols in [30u16, 20u16] {
        let usable = cols.saturating_sub(1);
        let (list, preview) = ui_layout(&ui, cols);
        assert!(list + preview <= usable, "content fit at {cols} cols");

        ui.set_list_width(24, 120);
        let (list, preview) = ui_layout(&ui, cols);
        assert!(list + preview <= usable, "manual width at {cols} cols");

        ui.list_width = None;
        ui.set_list_width(24, cols);
        let (list, preview) = ui_layout(&ui, cols);
        assert!(list + preview <= usable, "drag at {cols} cols");
    }
}

#[test]
fn a_seventeen_column_frame_never_paints_past_the_terminal_edge() {
    let ui = make_ui(vec![row("alpha", true, false)]);
    let cols = 17;
    let frames = [
        render(&ui, &"preview".repeat(20), "default", cols, 5),
        render_styled(
            &ui,
            &vec![text_row(80); 4],
            hidden_cursor(),
            "default",
            cols,
            5,
        ),
    ];

    fn painted_lines(frame: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let mut chars = frame.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\x1b' || chars.next() != Some('[') {
                if ch != '\x1b' {
                    line.push(ch);
                }
                continue;
            }
            let mut end = None;
            for control in chars.by_ref() {
                if control.is_ascii_alphabetic() {
                    end = Some(control);
                    break;
                }
            }
            if end == Some('H') && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }

    for (renderer, frame) in ["plain", "styled"].into_iter().zip(frames.iter()) {
        let lines = painted_lines(frame);
        assert_eq!(
            lines.len(),
            5,
            "{renderer}: one painted line per terminal row"
        );
        for (index, line) in lines.iter().enumerate() {
            assert!(
                visible_width(line) <= cols as usize,
                "{renderer} row {} exceeds {cols} columns: {line:?}",
                index + 1
            );
        }
    }
}

#[test]
fn a_terminal_too_small_to_split_still_produces_a_frame() {
    let (list, preview) = layout(10, 80);
    assert_eq!(list + preview, 9, "the divider, and no underflow");
}

/// `crop`'s behaviour before the `Viewport` migration, kept only as the
/// reference the byte-identity oracle below migrates against. See
/// docs/steps/018.
fn crop_reference(screen: &str, cols: u16, rows: u16, pan: u16) -> (Vec<String>, bool) {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.len().saturating_sub(rows as usize);
    let mut cut = false;
    let out = lines[start..]
        .iter()
        .map(|line| {
            let chars: Vec<char> = line.chars().collect();
            let mut visible: String = chars
                .iter()
                .skip(pan as usize)
                .take(cols as usize)
                .collect();
            if chars.len() > (pan as usize) + (cols as usize) {
                cut = true;
                if cols > 0 {
                    visible.pop();
                    visible.push('→');
                }
            }
            visible
        })
        .collect();
    (out, cut)
}

#[test]
fn the_viewport_migration_reproduces_crop_byte_for_byte() {
    let screens = [
        "",
        "one line, no newline",
        "short\nlines",
        "a line that is definitely longer than the pane\nsecond, shorter",
        "exact\nfit!!",
        "one\ntwo\nthree\nfour\nfive\nsix",
        "унікод and 漢字 mixed with ascii",
    ];
    for screen in screens {
        // Exhaustive through and just past the two boundaries `crop`
        // actually branches on — a line exactly full (cols/pan) and the
        // screen exactly full (rows) — rather than a handful of picked
        // geometries, which a first pass here missed: a deliberately
        // injected off-by-one in the cut threshold (`total > offset +
        // width + 1`) passed a hand-picked geometry list undetected and
        // was only caught once the sweep below was made exhaustive near
        // the boundary. Kept exhaustive so that class of gap cannot
        // recur silently.
        let max_len = screen.lines().map(|l| l.chars().count()).max().unwrap_or(0) as u16;
        let max_rows = screen.lines().count() as u16;
        for cols in 0..=max_len + 2 {
            for pan in 0..=max_len + 2 {
                for rows in 0..=max_rows + 2 {
                    let got = crop(screen, cols, rows, pan);
                    let want = crop_reference(screen, cols, rows, pan);
                    assert_eq!(
                        got, want,
                        "screen={screen:?} cols={cols} rows={rows} pan={pan}"
                    );
                }
            }
        }
    }
}

/// Every cell plain, so the styled path must degrade to exactly what the
/// plain `crop` produces — same screens, same exhaustive sweep as the
/// migration oracle above. See docs/steps/020.
#[test]
fn the_styled_crop_matches_plain_crop_when_every_cell_is_default() {
    let screens = [
        "",
        "one line, no newline",
        "short\nlines",
        "a line that is definitely longer than the pane\nsecond, shorter",
        "exact\nfit!!",
        "one\ntwo\nthree\nfour\nfive\nsix",
        "унікод and 漢字 mixed with ascii",
    ];
    for screen in screens {
        let cells: Vec<Vec<StyledCell>> = screen
            .lines()
            .map(|l| {
                l.chars()
                    .map(|c| StyledCell {
                        text: c.to_string(),
                        ..Default::default()
                    })
                    .collect()
            })
            .collect();
        let max_len = screen.lines().map(|l| l.chars().count()).max().unwrap_or(0) as u16;
        let max_rows = screen.lines().count() as u16;
        for cols in 0..=max_len + 2 {
            for pan in 0..=max_len + 2 {
                for rows in 0..=max_rows + 2 {
                    let want = crop(screen, cols, rows, pan);
                    let (got_lines, got_cut) =
                        crop_styled(&cells, cols, rows, pan, cells.len().saturating_sub(1));
                    // Defensive: a default-only row should never actually
                    // carry a trailing reset, but strip one if present
                    // rather than assume it.
                    let got_lines: Vec<String> = got_lines
                        .into_iter()
                        .map(|l| l.strip_suffix("\x1b[0m").unwrap_or(&l).to_string())
                        .collect();
                    assert_eq!(
                        (got_lines, got_cut),
                        want,
                        "screen={screen:?} cols={cols} rows={rows} pan={pan}"
                    );
                }
            }
        }
    }
}

/// [MEASURED] `StyledCell::width` — the trait `crop_styled`/`render_styled`
/// actually call through `Viewport::crop` — answers 2 for a wide cell, 0
/// for its empty continuation, 1 otherwise. See docs/steps/023.
#[test]
fn styled_cell_width_reflects_wide_and_continuation() {
    let normal = StyledCell {
        text: "a".into(),
        ..Default::default()
    };
    let wide = StyledCell {
        text: "안".into(),
        wide: true,
        ..Default::default()
    };
    let continuation = StyledCell {
        text: String::new(),
        ..Default::default()
    };
    assert_eq!(normal.width(), 1);
    assert_eq!(wide.width(), 2);
    assert_eq!(continuation.width(), 0);
}

/// [MEASURED] A cut right after a wide cell used to pop only its
/// zero-width continuation, pushing `→` one column past the pane's
/// width. Exercises `crop_styled`, what the live pane calls. See docs/steps/023.
#[test]
fn a_cut_after_a_wide_cell_never_overflows_the_pane_width() {
    fn plain(text: &str) -> StyledCell {
        StyledCell {
            text: text.into(),
            ..Default::default()
        }
    }
    let wide = StyledCell {
        text: "안".into(),
        wide: true,
        ..Default::default()
    };
    let continuation = plain("");
    // "ab안" is exactly 4 columns (1+1+2); "x" after it forces the cut
    // right where the wide cell's continuation is the naive last entry.
    let row = vec![plain("a"), plain("b"), wide, continuation, plain("x")];
    let cols = 4;

    let (lines, cut) = crop_styled(&[row], cols, 1, 0, 0);
    assert!(
        cut,
        "there is more content than fits — this must be marked cut"
    );
    assert!(
        visible_width(&lines[0]) <= cols as usize,
        "row {:?} claims {} columns, more than the pane's {cols}",
        lines[0],
        visible_width(&lines[0])
    );
    assert!(
        lines[0].ends_with('→'),
        "a cut row must show it was cut: {:?}",
        lines[0]
    );
}

/// [MEASURED] A wide (CJK) session name used to overflow `list_row`'s own
/// column budget — `fit` counted `char`s, not display width. Exercises
/// `list_row`, what `render_styled` actually calls. See docs/steps/025.
#[test]
fn list_row_with_a_wide_session_name_still_fits_its_column_budget() {
    let ui = make_ui(vec![row("안녕하세요", true, false)]);
    let width = 20;
    let line = list_row(&ui, 0, width);
    assert_eq!(
        visible_width(&line),
        width as usize,
        "a wide-named session must still occupy exactly {width} columns: {line:?}"
    );
}

#[test]
fn a_session_uses_spaced_name_and_state_rows() {
    let mut ui = make_ui(vec![row("monocle", true, false)]);
    ui.sessions_text = vec![
        "\x1b[1;7;36mmonocle\x1b[0m".into(),
        "\x1b[32mlive\x1b[0m  \x1b[2mclaude · opus · CTX 12k/200k 6%\x1b[0m".into(),
        String::new(),
    ];
    assert!(list_row(&ui, 0, 40).contains("monocle"));
    assert!(list_row(&ui, 0, 40).contains("\x1b[1;7;36mmonocle\x1b[0m"));
    assert!(list_row(&ui, 1, 40).contains("CTX 12k/200k 6%"));
    assert!(list_row(&ui, 1, 40).contains("\x1b[32mlive\x1b[0m"));
    assert_eq!(list_row(&ui, 2, 40).trim(), "");
    assert_eq!(
        ui.click_list_row(MouseEventKind::Down(MouseButton::Left), 3, 23),
        Action::Focus("monocle".into())
    );
}

#[test]
fn sessions_buffer_contract_leaves_entry_height_to_lua() {
    let (rows, lines, order) =
        parse_sessions_buffer("\x1e3\nname\nstate\n\nnext\nstate\n").unwrap();
    assert_eq!(rows, 3);
    assert_eq!(lines, vec!["name", "state", "", "next", "state", ""]);
    assert!(order.is_empty());
    let (_, lines, order) = parse_sessions_buffer("\x1e3\n\x1fnext\tname\nnext\nstate\n").unwrap();
    assert_eq!(order, vec!["next", "name"]);
    assert_eq!(lines, vec!["next", "state", ""]);
    assert!(parse_sessions_buffer("name\nstate").is_err());
}

#[test]
fn session_order_header_makes_selection_follow_the_rendered_session() {
    let mut ui = make_ui(vec![
        row("alpha", true, false),
        row("bravo", true, false),
        row("charlie", true, false),
    ]);
    ui.selected = 1;

    apply_session_order(&mut ui, Some("bravo"), &["charlie".into(), "alpha".into()]);

    assert_eq!(
        ui.sessions
            .iter()
            .map(|session| session.name.as_str())
            .collect::<Vec<_>>(),
        vec!["charlie", "alpha", "bravo"],
        "the native list must have the same order as Lua's rendered rows"
    );
    assert_eq!(
        ui.selected().map(|session| session.name.as_str()),
        Some("bravo")
    );
    ui.selected = 1;
    assert_eq!(
        ui.on_key(press(KeyCode::Enter)),
        Action::Focus("alpha".into())
    );
}

/// The flicker docs/steps/026 fixes: a full erase repaints every cell on every
/// frame, which is what a real terminal shows as flashing. Row-local
/// clears (`\x1b[K`) replace it; nothing here erases the whole screen.
#[test]
fn render_styled_never_erases_the_whole_screen() {
    let ui = make_ui(vec![row("claude", true, false)]);
    let cells = vec![vec![StyledCell::default(); 10]; 5];
    let out = render_styled(&ui, &cells, hidden_cursor(), "default", 80, 10);
    assert!(
        !out.contains("\x1b[2J"),
        "a full erase is exactly the flicker being fixed: {out:?}"
    );
    assert!(out.contains("\x1b[K"), "rows are cleared locally instead");
}

/// A terminal that supports synchronized output never paints a
/// half-written frame — see docs/steps/026.
#[test]
fn render_styled_wraps_the_frame_in_synchronized_output() {
    let ui = make_ui(vec![row("claude", true, false)]);
    let cells = vec![vec![StyledCell::default(); 10]; 5];
    let out = render_styled(&ui, &cells, hidden_cursor(), "default", 80, 10);
    assert!(out.starts_with("\x1b[?2026h"), "begin sync: {out:?}");
    assert!(out.ends_with("\x1b[?2026l"), "end sync: {out:?}");
}

/// Verify the list header stays blank after moving the server brand into the footer.
#[test]
fn render_styled_of_the_session_list_moves_the_brand_to_the_footer() {
    let mut ui = make_ui(vec![row("alpha", true, false), row("bravo", true, true)]);
    // What a real refresh() would have fetched from the "*sessions*"
    // buffer at this scenario's list width (16, per `layout(80, 80)`):
    // the status cell leads each name, and an attached human adds no row
    // marker. These rows model the live Lua buffer at width 16. This is the
    // `render_styled` input that no longer comes from `ui.sessions` directly.
    ui.sessions_text = vec![
        "\x1b[32m●\x1b[0m  alpha".into(),
        String::new(),
        String::new(),
        "\x1b[32m●\x1b[0m  bravo".into(),
        String::new(),
        String::new(),
    ];
    let cells = vec![text_row(10); 23];
    let out = render_styled(&ui, &cells, hidden_cursor(), "default", 80, 24);
    let first_line = out
        .split("\x1b[1;1H\x1b[K")
        .nth(1)
        .and_then(|row| row.split("\x1b[2;1H").next())
        .expect("first body row");
    assert!(
        first_line.contains("alpha"),
        "list starts with its first session: {first_line:?}"
    );
    assert!(
        first_line.contains("xxxxxxxxxx"),
        "preview starts on row one: {first_line:?}"
    );

    assert!(
        !out.contains("remuda · default│"),
        "the server brand is no longer in the pane header"
    );
    assert!(
        out.contains("remuda · default 🏇\x1b[J"),
        "the server brand and horse end the footer"
    );
}

/// Empty-herd counterpart with a distinct `list_row` path.
#[test]
fn render_styled_of_the_empty_session_list_moves_the_brand_to_the_footer() {
    let mut ui = make_ui(vec![]);
    // What a real refresh() would have fetched for an empty herd: the
    // two fixed lines `script/presentation/session_list.lua`'s `remuda._refresh_sessions_buffer`
    // returns, now content rather than a Rust string literal.
    ui.sessions_text = vec![
        "the herd is empty.".into(),
        "press n to start a session.".into(),
    ];
    let cells: Vec<Vec<StyledCell>> = vec![];
    let out = render_styled(&ui, &cells, hidden_cursor(), "default", 80, 24);
    assert!(
        !out.contains("remuda · default│"),
        "the server brand is no longer in the pane header"
    );
    assert!(
        out.contains("remuda · default 🏇\x1b[J"),
        "the server brand and horse end the footer"
    );
}

/// Creates a real session the same way `remuda-node/tests/daemon.rs` does —
/// `sh`, no pty features exercised, just something alive to list.
fn new_session(path: &std::path::Path, name: &str) {
    let response = client::request(
        path,
        &Request::New {
            name: Some(name.to_string()),
            command: vec!["sh".into()],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new");
    assert_eq!(
        response,
        Response::Value(name.to_string()),
        "New answers with the name it gave the session"
    );
}

/// The e2e counterpart to the two literal oracles above: same expected
/// bytes, but fed from a real daemon instead of hand-built fixtures.
// Proves the half of the migration the hand-fed oracle can't: that
// script/presentation/session_list.lua's real three-row, styled output renders as expected. Measured ~13ms: one daemon thread, two `sh`
// children, one held Attach connection, one Eval round trip.
#[test]
fn render_styled_of_the_session_list_moves_the_real_brand_to_the_footer() {
    let path = scratch_socket("e2e-sessions-oracle");
    let _daemon = daemon_at(&path);

    new_session(&path, "alpha");
    new_session(&path, "bravo");
    let _held = client::hold(&path, "bravo").expect("attach bravo for real");

    let sessions = match client::request(&path, &Request::List).expect("list") {
        Response::Sessions(s) => s,
        other => panic!("unexpected: {other:?}"),
    };
    let mut ui = Ui::new(sessions, "/bin/sh", None);
    let (list_w, _) = layout(80, widest(&ui));
    let (rows, lines, _) =
        sessions_buffer_lines(&path, list_w, 0, None).expect("refresh sessions buffer");
    // script/presentation/session_list.lua's three-row contract: status cell, separator, bold name
    // (cyan when selected), detail on row two, then a blank spacer row.
    assert_eq!(rows, 3);
    assert_eq!(
        lines,
        vec![
            "\x1b[32m●\x1b[0m  \x1b[1;7;36malpha\x1b[0m".to_string(),
            String::new(),
            String::new(),
            "\x1b[32m●\x1b[0m  \x1b[1mbravo\x1b[0m".to_string(),
            String::new(),
            String::new(),
        ],
        "real Lua output for this scenario"
    );
    ui.session_rows = rows;
    ui.sessions_text = lines;

    let cells = vec![text_row(10); 23];
    let out = render_styled(&ui, &cells, hidden_cursor(), "default", 80, 24);
    let first_line = out
        .split("\x1b[1;1H\x1b[K")
        .nth(1)
        .and_then(|row| row.split("\x1b[2;1H").next())
        .expect("first body row");
    assert!(
        first_line.contains("alpha"),
        "first row has the first session: {first_line:?}"
    );
    assert!(
        first_line.contains("xxxxxxxxxx"),
        "preview starts on row one: {first_line:?}"
    );
    assert!(
        !out.contains("remuda · default│"),
        "the server brand is no longer in the pane header"
    );
    assert!(
        out.contains("remuda · default 🏇\x1b[J"),
        "the server brand and horse end the footer"
    );
}

#[test]
fn session_order_hook_indents_rows_and_an_error_keeps_the_legacy_buffer_bytes() {
    let path = scratch_socket("session-order-hook");
    let _daemon = daemon_at(&path);
    new_session(&path, "alpha");
    new_session(&path, "bravo");
    new_session(&path, "charlie");

    let refresh_buffer = "remuda._refresh_sessions_buffer(80, 0, 'alpha'); return remuda.buffer.new('*sessions*'):get()";
    let legacy = eval(&path, refresh_buffer);
    assert!(
        !legacy.contains('\x1f'),
        "without a hook the old one-line private header is byte-identical"
    );

    eval(
        &path,
        "remuda.session_order = function() return {{name = 'bravo', depth = 1}, {name = 'alpha', depth = 0}} end",
    );
    let ordered = eval(&path, refresh_buffer);
    let (_, _, names) = parse_sessions_buffer(&ordered).expect("ordered private header");
    assert_eq!(names, vec!["bravo", "alpha", "charlie"]);
    assert!(
        ordered.contains("  \x1b[1mbravo\x1b[0m"),
        "a depth of one indents the name row by two spaces: {ordered:?}"
    );

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .expect("refresh ordered session list");
    assert_eq!(
        ui.sessions
            .iter()
            .map(|session| session.name.as_str())
            .collect::<Vec<_>>(),
        vec!["bravo", "alpha", "charlie"]
    );
    ui.selected = 1;
    assert_eq!(
        ui.on_key(press(KeyCode::Enter)),
        Action::Focus("alpha".into()),
        "selecting rendered row one must attach alpha, not its daemon-list neighbour"
    );

    eval(
        &path,
        "remuda.session_order = function() error('broken ordering mod') end",
    );
    assert_eq!(
        eval(&path, refresh_buffer),
        legacy,
        "a hook error must fall back to the exact no-hook buffer"
    );
}

#[test]
fn compact_session_list_renders_multiple_ordered_entries() {
    let path = scratch_socket("compact-session-list");
    let _daemon = daemon_at(&path);
    new_session(&path, "alpha");
    new_session(&path, "bravo");
    eval(
        &path,
        r#"remuda.session_list_decorate = function() return { layout = "compact" } end"#,
    );
    let (rows, lines, _) = sessions_buffer_lines(&path, 80, 0, None).expect("render compact list");
    assert_eq!(rows, 1);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("alpha"), "first entry: {lines:?}");
    assert!(lines[1].contains("bravo"), "second entry: {lines:?}");
}

#[test]
fn typed_session_decorator_is_bounded_and_layout_override_is_whitelisted() {
    let path = scratch_socket("session-list-decorator");
    let _daemon = daemon_at(&path);
    new_session(&path, "agent");
    eval(
        &path,
        r#"
            remuda.session_list_decorate = function()
              return { activity = "working", agent_kind = "claude", description = "safe\27[31m text", layout = "compact" }
            end
        "#,
    );
    let (rows, lines, _) = sessions_buffer_lines(&path, 80, 0, None).expect("decorated list");
    assert_eq!(rows, 1, "compact layout is a one-row entry");
    assert!(
        lines[0].contains("claude · safe [31m text"),
        "kind and description remain, the activity word does not: {lines:?}"
    );
    assert!(
        !lines[0].contains("working"),
        "the activity is an icon now, never a word: {lines:?}"
    );
    assert!(
        lines[0].starts_with('🏇'),
        "a working decorator leads with the horse: {lines:?}"
    );
    assert!(
        !lines[0].contains("\x1b[31m"),
        "decorator data cannot inject its own terminal escapes: {lines:?}"
    );

    eval(
        &path,
        r#"remuda.session_list_decorate = function() return { activity = "execute", layout = "arbitrary", description = string.rep("x", 300) } end"#,
    );
    let (rows, lines, _) =
        sessions_buffer_lines(&path, 400, 0, None).expect("invalid fields fall back");
    assert_eq!(rows, 3, "unrecognized layout retains the base layout");
    assert!(
        lines[0].starts_with("\x1b[32m●\x1b[0m "),
        "an unknown activity falls back to the ordinary dot: {lines:?}"
    );
    assert!(
        lines[1].starts_with("\x1b[2m"),
        "bounded description remains available"
    );
    assert_eq!(
        lines[1].matches('x').count(),
        160,
        "description is capped at 160 bytes"
    );
    assert!(
        !lines[1].contains("execute"),
        "activity accepts only the documented enum"
    );

    eval(
        &path,
        r#"remuda.session_list_decorate = function() return { description = string.rep("한", 54) } end"#,
    );
    let (_, lines, _) = sessions_buffer_lines(&path, 400, 0, None).expect("UTF-8 description");
    assert_eq!(lines[1], format!("\x1b[2m{}\x1b[0m", "한".repeat(53)));
}

#[test]
fn every_row_of_a_nested_entry_shares_one_offset() {
    let path = scratch_socket("session-order-indent");
    let _daemon = daemon_at(&path);
    for name in ["alpha", "bravo", "charlie"] {
        new_session(&path, name);
    }
    eval(
        &path,
        "remuda.session_order = function() return {{name = 'alpha', depth = 0}, \
         {name = 'bravo', depth = 1}, {name = 'charlie', depth = 2}} end",
    );
    let (rows, lines, _) =
        sessions_buffer_lines(&path, 40, 99, None).expect("refresh sessions buffer");
    assert_eq!(rows, 3);
    let block = |i: usize| &lines[i * 3..i * 3 + 3];

    // Depth 0 is the local layout itself, byte-identical to the flat list:
    // a two-cell status cell, its separator, then the bold name.
    assert_eq!(block(0), ["\x1b[32m●\x1b[0m  \x1b[1malpha\x1b[0m", "", ""]);
    // Every row of a deeper entry, blank spacer included, is that same
    // block shifted right by 2 * depth.
    for (i, depth) in [(1, 1), (2, 2)] {
        let pad = " ".repeat(2 * depth);
        let name = ["alpha", "bravo", "charlie"][i];
        let expected = [
            format!("{pad}\x1b[32m●\x1b[0m  \x1b[1m{name}\x1b[0m"),
            pad.clone(),
            pad.clone(),
        ];
        assert_eq!(block(i), expected, "depth {depth}");
    }
}

#[test]
fn a_nested_entry_never_overflows_a_narrow_list() {
    let path = scratch_socket("session-order-narrow");
    let _daemon = daemon_at(&path);
    new_session(&path, "root");
    new_session(&path, "a-deeply-nested-child-with-a-long-name");
    eval(
        &path,
        "remuda.session_order = function() return {{name = 'root', depth = 0}, \
         {name = 'a-deeply-nested-child-with-a-long-name', depth = 3}} end",
    );
    let width = 16;
    let (rows, lines, order) =
        sessions_buffer_lines(&path, width, 0, None).expect("refresh sessions buffer");
    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    ui.sessions.replace(vec![
        row("root", true, false),
        row("a-deeply-nested-child-with-a-long-name", true, true),
    ]);
    apply_session_order(&mut ui, None, &order);
    ui.session_rows = rows;
    ui.sessions_text = lines;
    for r in 0..ui.sessions.len() * rows {
        let shown = list_row(&ui, r, width);
        assert_eq!(
            visible_width(&shown),
            width as usize,
            "row {r} must fill the list exactly, never spill past it: {shown:?}"
        );
    }
}

#[test]
fn the_status_cell_leads_the_name_row_and_names_the_state() {
    // The cell carries live/dead and the three advisory states, so the detail
    // row spells none of them. Each style is reset before the next begins:
    // the selection style must not reach the cell, and the cell's colour must
    // not reach the name.
    let path = scratch_socket("status-cell");
    let _daemon = daemon_at(&path);
    eval(
        &path,
        include_str!("../../../../tests/fixtures/tui/the_status_cell_leads_the_name_row_and_names_the_state.lua"),
    );
    let (_, lines, _) = sessions_buffer_lines(&path, 40, 0, None).expect("refresh sessions buffer");
    let entry = |i: usize| (lines[i * 3].as_str(), lines[i * 3 + 1].as_str());
    assert_eq!(
        entry(0),
        ("\x1b[32m●\x1b[0m  \x1b[1;7;36mplain\x1b[0m", ""),
        "selected, live: the cell leads and the selection covers the name only"
    );
    assert_eq!(
        entry(1),
        ("🏇 \x1b[1mbusy\x1b[0m", ""),
        "working is the horse, and an attached human leaves no row marker"
    );
    assert_eq!(
        entry(2),
        ("\x1b[32m○\x1b[0m  \x1b[1mresting\x1b[0m", ""),
        "a fresh idle program is a green hollow circle"
    );
    assert_eq!(
        entry(3),
        ("\x1b[31m!\x1b[0m  \x1b[1mwaiting\x1b[0m", ""),
        "a blocked program is the one that needs a human"
    );
    assert_eq!(
        entry(4),
        ("\x1b[32m●\x1b[0m  \x1b[1mstale\x1b[0m", ""),
        "a stale report falls back to the ordinary dot"
    );
    assert_eq!(
        visible_width("🏇"),
        2,
        "the horse occupies two terminal cells, the whole status cell"
    );
    assert_eq!(
        visible_width(entry(1).0),
        3 + visible_width("busy"),
        "the horse row is the two-cell status cell, its separator, and the name"
    );
    assert_eq!(
        visible_width(&fit(entry(1).0, 16)),
        16,
        "fitting the row accounts for the horse's two display cells"
    );
    for (index, glyph) in [(1usize, "🏇"), (2, "○"), (3, "!"), (4, "●")] {
        let cell = visible_width(&entry(index).0[..entry(index).0.find(glyph).unwrap()]);
        assert_eq!(cell, 0, "every status starts its own column");
    }
    assert_eq!(
        entry(5),
        (
            "\x1b[32m●\x1b[0m  \x1b[1magent\x1b[0m",
            "\x1b[2mclaude · opus · 12K\x1b[0m"
        ),
        "live detail is dim, like any other telemetry"
    );
    assert_eq!(
        entry(6),
        (
            "\x1b[31m●\x1b[0m  \x1b[1mgone\x1b[0m",
            "\x1b[2mclaude · opus · 12K\x1b[0m"
        ),
        "dead keeps its red dot, not a word"
    );
}

#[test]
fn a_fresh_program_report_reaches_the_status_cell() {
    // End to end through the real daemon: the child emits OSC 7501, the
    // registry ages the report, and the list renders the horse.
    let path = scratch_socket("program-status-cell");
    let _daemon = daemon_at(&path);
    let response = client::request(
        &path,
        &Request::New {
            name: Some("worker".into()),
            command: vec![
                "sh".into(),
                "-c".into(),
                "printf '\\033]7501;state=working\\033\\\\'; sleep 30".into(),
            ],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new");
    assert!(matches!(response, Response::Value(_)));
    let mut shown = Vec::new();
    for _ in 0..100 {
        shown = sessions_buffer_lines(&path, 40, 0, None)
            .expect("refresh sessions buffer")
            .1;
        if shown[0].starts_with('🏇') {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the working report never reached the list: {shown:?}");
}

#[test]
fn a_legacy_activity_word_becomes_its_icon() {
    let path = scratch_socket("legacy-activity");
    let _daemon = daemon_at(&path);
    new_session(&path, "helper");
    eval(
        &path,
        r#"
            remuda.session_list_decorate = function() return { activity = "needs you" } end
            remuda.session_detail = function() return "needs you" end
        "#,
    );
    let (_, lines, _) = sessions_buffer_lines(&path, 40, 0, None).expect("decorated list");
    assert_eq!(lines[0], "\x1b[31m!\x1b[0m  \x1b[1;7;36mhelper\x1b[0m");
    assert!(
        !lines[0].contains("needs you") && lines[1].is_empty(),
        "the word is gone, the meaning is not, and the legacy detail hook \
         must not put the word back: {lines:?}"
    );
}

#[test]
fn the_status_dot_counts_as_one_column() {
    // Owner choice: ambiguous-width characters (East Asian Width A) such as
    // "●" count as narrow. Pinned so a change to that rule fails loudly
    // here instead of silently shifting the list divider.
    assert_eq!(visible_width("●"), 1);
    let path = scratch_socket("status-dot-width");
    let _daemon = daemon_at(&path);
    eval(
        &path,
        r#"remuda.ls = function() return {
          { name = "alpha", alive = true, attached = false },
        } end"#,
    );
    let (_, lines, _) = sessions_buffer_lines(&path, 40, 0, None).expect("refresh sessions buffer");
    assert_eq!(lines[0], "\x1b[32m●\x1b[0m  \x1b[1;7;36malpha\x1b[0m");
    assert_eq!(visible_width(&lines[0]), "●  alpha".chars().count());
}

#[test]
fn the_list_has_no_caret_column_at_any_depth() {
    // The status cell leads each name and the tree indentation shifts both
    // together, with no gutter or caret column. Within a depth the cell and
    // the name keep one column, so names line up.
    let path = scratch_socket("no-caret");
    let _daemon = daemon_at(&path);
    for name in ["alpha", "bravo", "charlie"] {
        new_session(&path, name);
    }
    eval(
        &path,
        "remuda.session_order = function() return {{name = 'alpha', depth = 0},          {name = 'bravo', depth = 1}, {name = 'charlie', depth = 2}} end",
    );
    let width = 30;
    let (rows, lines, order) =
        sessions_buffer_lines(&path, width, 0, None).expect("refresh sessions buffer");
    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    ui.sessions.replace(
        ["alpha", "bravo", "charlie"]
            .iter()
            .map(|name| row(name, true, false))
            .collect(),
    );
    apply_session_order(&mut ui, None, &order);
    ui.session_rows = rows;
    ui.sessions_text = lines.clone();
    for (r, text) in lines.iter().enumerate() {
        let rendered = list_row(&ui, r, width);
        let Some(depth) = (r / rows < 3).then(|| r / rows) else {
            continue;
        };
        let name = ["alpha", "bravo", "charlie"][depth];
        let Some(name_at) = rendered.find(name) else {
            assert_eq!(rendered, fit(text, width), "blank row {r}");
            continue;
        };
        assert_eq!(
            visible_width(&rendered[..name_at]),
            2 * depth + 3,
            "row {r} name column"
        );
        let dot = rendered.find('●').expect("status cell");
        assert_eq!(
            visible_width(&rendered[..dot]),
            2 * depth,
            "row {r} status column"
        );
    }
}

#[test]
fn the_selected_entry_stands_out_without_a_caret() {
    // A zero-width cue: reverse video on the selected name, focused or not,
    // live or dead, and on the fallback row before Lua has answered.
    let path = scratch_socket("selection-cue");
    let _daemon = daemon_at(&path);
    eval(
        &path,
        r#"remuda.ls = function() return {
          { name = "live", alive = true, attached = false },
          { name = "gone", alive = false, attached = false },
        } end"#,
    );
    for selected in [0, 1] {
        let (rows, lines, _) =
            sessions_buffer_lines(&path, 30, selected, None).expect("refresh sessions buffer");
        let mut ui = Ui::new(
            vec![row("live", true, false), row("gone", false, false)],
            "/bin/sh",
            None,
        );
        ui.selected = selected;
        ui.session_rows = rows;
        ui.sessions_text = lines;
        for focus in [Focus::List, Focus::Session] {
            ui.focus = focus;
            for entry in [0, 1] {
                let name_row = list_row(&ui, entry * rows, 30);
                assert_eq!(
                    name_row.contains("\x1b[1;7;36m"),
                    entry == selected,
                    "entry {entry}, selected {selected}: {name_row:?}"
                );
            }
        }
    }

    let mut ui = Ui::new(
        vec![row("live", true, false), row("gone", false, false)],
        "/bin/sh",
        None,
    );
    ui.session_rows = 3;
    ui.selected = 1;
    assert!(list_row(&ui, 3, 30).starts_with("\x1b[7mgone\x1b[0m"));
    assert!(list_row(&ui, 0, 30).starts_with("live"));
}

/// Empty-herd counterpart, fed by a real (empty) daemon registry.
// No sessions created at all, so `remuda.ls()` itself sees a real empty
// herd rather than an empty `Vec` constructed by hand. Measured ~13ms:
// one daemon thread, one Eval round trip, no children.
#[test]
fn render_styled_of_the_empty_session_list_moves_the_real_brand_to_the_footer() {
    let path = scratch_socket("e2e-empty-oracle");
    let _daemon = daemon_at(&path);

    let lines = sessions_buffer_lines(&path, 16, 0, None)
        .expect("refresh sessions buffer")
        .1;
    assert_eq!(
        lines,
        vec![
            "the herd is empty.".to_string(),
            "press n to start a session.".to_string()
        ],
        "real Lua output for the empty herd must match the hand-fed oracle's input"
    );

    let mut ui = make_ui(vec![]);
    ui.sessions_text = lines;
    let cells: Vec<Vec<StyledCell>> = vec![];
    let out = render_styled(&ui, &cells, hidden_cursor(), "default", 80, 24);
    assert!(
        !out.contains("remuda · default│"),
        "the server brand is no longer in the pane header"
    );
    assert!(
        out.contains("remuda · default 🏇\x1b[J"),
        "the server brand and horse end the footer"
    );
}

/// Pins the attached marker against real Lua at narrow widths. The marker
/// stays on the name row instead of occupying the detail row.
// `alpha` unattached, `bravo` attached, both alive. Two Eval round trips.
#[test]
fn the_status_cell_stays_on_the_name_row_at_narrow_widths() {
    let path = scratch_socket("e2e-live-dead-threshold");
    let _daemon = daemon_at(&path);

    new_session(&path, "alpha");
    new_session(&path, "bravo");
    let _held = client::hold(&path, "bravo").expect("attach bravo for real");

    for width in [22, 21] {
        let lines = sessions_buffer_lines(&path, width, 0, None)
            .expect("refresh sessions buffer")
            .1;
        let states: Vec<&str> = lines
            .iter()
            .skip(1)
            .step_by(3)
            .map(String::as_str)
            .collect();
        assert_eq!(
            states,
            vec!["", ""],
            "at width {width}, the status cell must not occupy the detail row"
        );
        for row in [0, 3] {
            assert!(
                lines[row].starts_with("\x1b[32m●\x1b[0m  "),
                "the status cell leads the name row, attached or not: {lines:?}"
            );
        }
        assert!(
            !lines.iter().any(|line| line.contains('🏇')),
            "an attached human is no longer drawn in the row: {lines:?}"
        );
    }
}

#[test]
fn long_names_keep_the_status_cell_and_ellipsize_the_name() {
    const ATTACHED: &str = "attached-name-abcdefghijklmnopqrstuvwxyz-한글";
    const PLAIN: &str = "plain-name-abcdefghijklmnopqrstuvwxyz-한글";
    let path = scratch_socket("attached-marker-long-name");
    let _daemon = daemon_at(&path);
    eval(
        &path,
        r#"
          remuda.ls = function() return {
            { name = "attached-name-abcdefghijklmnopqrstuvwxyz-한글", alive = true, attached = true },
            { name = "plain-name-abcdefghijklmnopqrstuvwxyz-한글", alive = true, attached = false },
          } end
        "#,
    );

    for width in [16, 40] {
        let (rows, lines, _) =
            sessions_buffer_lines(&path, width, 0, None).expect("refresh sessions buffer");
        let mut ui = make_ui(vec![row(ATTACHED, true, true), row(PLAIN, true, false)]);
        ui.session_rows = rows;
        ui.sessions_text = lines.clone();

        for r in [0, rows] {
            let rendered = list_row(&ui, r, width);
            assert!(
                rendered.starts_with("\x1b[32m●\x1b[0m  "),
                "the status cell stays at the left at width {width}: {rendered:?}"
            );
            assert!(
                rendered.contains('→'),
                "the long name is ellipsized: {rendered:?}"
            );
            assert_eq!(visible_width(&rendered), width as usize);
            let name_at = rendered
                .find(['a', 'p'])
                .expect("a name follows the status cell");
            assert_eq!(
                visible_width(&rendered[..name_at]),
                3,
                "both names start in the same column at width {width}"
            );
            assert!(rendered.is_char_boundary(name_at));
        }
    }
}

fn hidden_cursor() -> Cursor {
    Cursor {
        row: 0,
        col: 0,
        visible: false,
    }
}

/// A row of real cells (not `StyledCell::default`, whose empty text
/// claims 0 columns), so cumulative width advances one column per cell.
fn text_row(width: usize) -> Vec<StyledCell> {
    (0..width)
        .map(|_| StyledCell {
            text: "x".into(),
            ..Default::default()
        })
        .collect()
}

/// With a real 16-wide list column and header row in front of it, a
/// cursor at session (2, 3) must land at absolute (3, 21) — not at
/// (2, 3) itself. See docs/steps/027 and the PR's negative control.
#[test]
fn a_focused_cursor_lands_at_its_absolute_screen_position_not_at_origin() {
    let ui = make_ui(vec![row("claude", true, false)]);
    let cells = vec![text_row(10); 5];
    let cursor = Cursor {
        row: 2,
        col: 3,
        visible: true,
    };
    let out = render_styled(&ui, &cells, cursor, "default", 80, 10);
    assert!(
        out.ends_with("\x1b[3;21H\x1b[?25h\x1b[?2026l"),
        "row 2 col 3 in session space, with a 16-col list + divider in \
             front and a header row above, must land at screen (3, 21), \
             positioned before the end-sync marker: {out:?}"
    );
}

/// The child's own DECTCEM hide must win: docs/steps/027's axis 4. A visible
/// caret painted over an app that deliberately hid its own (a spinner, a
/// full-screen TUI) is worse than none.
#[test]
fn a_hidden_cursor_never_gets_a_show_sequence() {
    let ui = make_ui(vec![row("claude", true, false)]);
    let cells = vec![text_row(10); 5];
    let cursor = Cursor {
        row: 2,
        col: 3,
        visible: false,
    };
    let out = render_styled(&ui, &cells, cursor, "default", 80, 10);
    assert!(
        !out.contains("\x1b[?25h"),
        "the child asked to hide: {out:?}"
    );
    assert!(
        out.ends_with("\x1b[?25l\x1b[?2026l"),
        "an explicit hide, not a silently-omitted one: {out:?}"
    );
}

/// A visible cursor stays in the preview even when the outer terminal is
/// shorter than the session screen; it must not be clamped to a wrong row.
#[test]
fn a_visible_cursor_stays_in_the_preview_when_the_outer_terminal_is_short() {
    let ui = make_ui(vec![row("claude", true, false)]);
    // 20 session rows into a 9-row body (rows=10): the content-aware
    // viewport must move up to include the still-visible cursor at row 0.
    let cells = vec![text_row(10); 20];
    let cursor = Cursor {
        row: 0,
        col: 0,
        visible: true,
    };
    let out = render_styled(&ui, &cells, cursor, "default", 80, 10);
    assert!(
        out.contains("\x1b[1;18H\x1b[?25h"),
        "cursor row remains visible: {out:?}"
    );
}

/// A cursor panned past the visible columns must not paint a caret
/// inside the list column or the divider — docs/steps/027's axis 3 and 5.
#[test]
fn a_cursor_panned_out_of_view_is_hidden() {
    let mut ui = make_ui(vec![row("claude", true, false)]);
    ui.pan = 5;
    let cells = vec![text_row(3); 5];
    let cursor = Cursor {
        row: 2,
        col: 1,
        visible: true,
    };
    let out = render_styled(&ui, &cells, cursor, "default", 80, 10);
    assert!(
        out.ends_with("\x1b[?25l\x1b[?2026l"),
        "column 1 is behind the pan of 5, so nothing of it is visible: {out:?}"
    );
}

#[test]
fn the_crop_anchors_bottom_left_and_admits_what_it_cut() {
    let screen = "one\ntwo\nthree\nfourfourfour";
    let (lines, cut) = crop(screen, 4, 2, 0);
    assert_eq!(lines, vec!["thr→", "fou→"], "every cut row says it was cut");
    assert!(cut, "and the title band is told too");

    let (lines, _) = crop("exactfit\nshort", 8, 2, 0);
    assert_eq!(
        lines,
        vec!["exactfit", "short"],
        "a row that fits is untouched"
    );

    let (lines, cut) = crop("abcdefgh", 4, 1, 4);
    assert_eq!(lines, vec!["efgh"], "h/l pans into what was cut");
    assert!(!cut, "nothing is beyond the panned window");
}

#[test]
fn a_cut_row_is_never_silent() {
    assert_eq!(fit("abcdef", 4), "abc→");
    assert_eq!(fit("ab", 4), "ab  ");
}

#[test]
fn the_frame_says_what_it_is_showing() {
    let mut ui = make_ui(vec![row("claude", true, false), row("busy", true, true)]);
    ui.notice = None;
    ui.sessions_text = vec![
        "\x1b[1;7;36mclaude\x1b[0m".into(),
        "live".into(),
        String::new(),
        "busy 🏇".into(),
        "live".into(),
        String::new(),
    ];
    let frame = render(&ui, "hello", "default", 120, 10);
    assert!(frame.contains("remuda · default"));
    assert!(
        frame.contains("\x1b[1;7;36mclaude"),
        "the selected first row is reverse video"
    );
    assert!(
        frame.contains('🏇'),
        "and the busy one carries the horse marker"
    );
    assert!(frame.contains("⏎ enter"), "the footer teaches the keys");
    assert!(frame.contains('│'), "and the border is the quiet one");
}

/// The preview column of each row — where a ride puts the same content.
fn preview_rows(frame: &str, _list_w: usize) -> Vec<String> {
    fn without_sgr(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for escape in chars.by_ref() {
                    if escape == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    frame
        .split('│')
        .skip(1)
        .filter_map(|row| row.split_once("\x1b["))
        .map(|(preview, _)| without_sgr(preview))
        .collect()
}

#[test]
fn the_preview_starts_at_the_sessions_own_first_row() {
    let ui = make_ui(vec![row("claude", true, false)]);
    let (list_w, _) = layout(120, 80);
    let frame = render(&ui, "first line\nsecond line", "default", 120, 10);
    let rows = preview_rows(&frame, list_w as usize);
    assert_eq!(
        rows[0].trim_end(),
        "first line",
        "nothing sits above the screen, so entering does not shift it"
    );
    assert_eq!(rows[1].trim_end(), "second line");
    assert!(
        !frame.contains("80×24"),
        "and no size: it is the size at creation, false the moment you resize"
    );
}

/// The pane is where a session will live for its whole life, and nothing
/// can resize a pty afterwards — so sizing it to the whole terminal would
/// crop it permanently against a list that is now never going away.
#[test]
fn a_session_started_here_is_sized_to_the_pane_not_the_terminal() {
    let empty = make_ui(vec![]);
    let first = pane_size(&empty, 160, 40);
    assert_eq!((first.cols(), first.rows()), (143, 39));

    // And once it exists, the content-fit layout preserves that width.
    let mut herd = make_ui(vec![row("sh", true, false)]);
    herd.sessions.presentation_rows_mut()[0].size = first;
    let next = pane_size(&herd, 160, 40);
    assert_eq!(
        next.cols(),
        first.cols(),
        "the second frame must not crop it"
    );
}

#[test]
fn a_narrow_pane_opts_out_of_the_default_size_floor() {
    let size = pane_size(&make_ui(vec![]), 80, 24);
    assert_eq!((size.cols(), size.rows()), (63, 24));
    assert_eq!(
        (Size::new(11, 3).cols(), Size::new(11, 3).rows()),
        (Size::MIN_COLS, Size::MIN_ROWS),
        "ordinary sizes keep the safety floor"
    );
}

#[test]
fn a_narrow_shown_list_pane_passes_its_visible_width_to_the_child() {
    let mut ui = make_ui(vec![row("agent", true, false)]);
    ui.set_list_width(24, 100);
    assert_eq!(ui_layout(&ui, 100), (24, 75));

    let size = pane_size(&ui, 100, 30);
    assert_eq!(size.cols(), 75);
    assert_eq!(size.rows(), 29);

    let encoded = serde_json::to_vec(&size).expect("serialize pane size");
    let decoded: Size = serde_json::from_slice(&encoded).expect("deserialize pane size");
    assert_eq!(decoded, size, "the daemon must preserve the visible width");

    let ordinary: Size =
        serde_json::from_str(r#"{"cols":75,"rows":29}"#).expect("deserialize ordinary size");
    assert_eq!(
        ordinary.cols(),
        Size::MIN_COLS,
        "ordinary requests stay floored"
    );
}

/// A list preview is observational: only an attached pane may send a Resize.
#[test]
fn a_narrow_preview_does_not_send_a_resize_request() {
    let mut ui = make_ui(vec![row("background", true, false)]);
    let shown = Some(ShownTarget::Session("background".into()));
    let mut requests = Vec::new();
    resize_shown_session_with(&mut ui, &shown, None, 36, 24, |name, _, size| {
        requests.push((name.to_owned(), size));
        Ok(())
    });
    assert!(
        requests.is_empty(),
        "a list preview must not resize its child PTY"
    );
}

#[test]
fn a_focused_narrow_attach_still_sends_its_pane_resize() {
    let mut ui = make_ui(vec![row("agent", true, false)]);
    ui.focus = Focus::Session;
    let shown = Some(ShownTarget::Session("agent".into()));

    let mut requests = Vec::new();
    resize_shown_session_with(&mut ui, &shown, Some("agent"), 36, 24, |name, _, size| {
        requests.push((name.to_owned(), size));
        Ok(())
    });

    let [(name, target)] = requests.as_slice() else {
        panic!("the focused, held session should receive one resize: {requests:?}");
    };
    assert_eq!(name, "agent");
    assert_eq!(*target, pane_size(&ui, 36, 24));
    assert!(
        target.cols() < Size::MIN_COLS,
        "focused pane should use its narrow width"
    );
}

#[test]
fn a_squeezed_list_drops_fields_rather_than_being_cut() {
    // 80-wide terminal, 80-wide sessions: the list floors at 16. What
    // list_row owns is degrading the NAME rather than ever truncating the
    // rest of the Lua-provided row.
    let mut ui = make_ui(vec![row("claude", true, false)]);
    let (list_w, _) = layout(80, 80);
    assert_eq!(list_w, 16);
    ui.sessions_text = vec!["claude".into(), "".into(), String::new()];
    assert!(
        !list_row(&ui, 0, list_w).contains('→'),
        "it fits, by dropping"
    );
    ui.sessions_text = vec!["claude".into(), "live".into(), String::new()];
    assert!(
        list_row(&ui, 1, 40).contains("live"),
        "and keeps it when there is room"
    );
}

/// `idle` never resets on typing, so it read as uptime, not liveness —
/// and was the list's only per-second repaint source. See docs/steps/026.
#[test]
fn the_list_row_carries_no_seconds_counter() {
    let mut ui = make_ui(vec![row("claude", true, false)]);
    ui.sessions_text = vec!["claude".into(), "live".into(), String::new()];
    let line = list_row(&ui, 1, 40);
    assert!(
        !line.contains('s'),
        "no seconds suffix even at full width: {line:?}"
    );
}

#[test]
fn a_cropped_preview_says_so_in_the_footer() {
    let mut ui = make_ui(vec![row("wide", true, false)]);
    ui.sessions.presentation_rows_mut()[0].size = Size::new(200, 50);
    let frame = render(&ui, &"x".repeat(300), "default", 100, 10);
    assert!(
        frame.contains("showing"),
        "a crop that reads as absence is the bug"
    );
    assert!(frame.contains("l list"));
}

#[test]
fn an_empty_herd_says_so_and_says_what_to_do_about_it() {
    let mut ui = make_ui(vec![]);
    ui.sessions_text = vec![
        "the herd is empty.".into(),
        "press n to start a session.".into(),
    ];
    let frame = render(&ui, "", "default", 80, 10);
    assert!(frame.contains("the herd is empty."));
    assert!(
        frame.contains("press n to start a session."),
        "an empty screen that only states a fact leaves a new user stuck"
    );
    assert!(
        !frame.contains("start: "),
        "and no prompt was opened on the user's behalf"
    );
    assert!(
        frame.contains("n new   q quit"),
        "the footer drops what a herdless screen cannot do"
    );
}

/// The focused pane is drawn, not remembered — the improvement over a
/// prefix key, whose state exists only in the user's head.
#[test]
fn which_pane_has_the_keyboard_is_on_screen_either_way() {
    let mut ui = make_ui(vec![row("sh", true, false)]);
    let list = render(&ui, "hello", "default", 120, 10);
    ui.on_key(press(KeyCode::Enter));
    let session = render(&ui, "hello", "default", 120, 10);
    assert_ne!(list, session, "the two states must not look alike");
    assert!(session.contains('┃'), "the focused border is heavier");
    assert!(!list.contains('┃'));
    assert!(session.contains("every key goes to the session"));
    assert!(session.contains("ctrl-\\ back to the list"));
}

#[test]
fn narrow_footers_keep_mode_status_before_the_optional_server_brand() {
    let modes = [
        (Mode::Browse, Focus::List, "↑↓/jk", true),
        (Mode::Browse, Focus::Session, "▶ sh", false),
        (Mode::Prompt("/bin/sh".into()), Focus::List, "start:", true),
        (Mode::Confirm("sh".into()), Focus::List, "kill sh?", true),
    ];

    for (mode, focus, status_prefix, brand_fits_at_80) in modes {
        let mut ui = make_ui(vec![row("sh", true, false)]);
        ui.mode = mode;
        ui.focus = focus;
        for width in [17, 20, 30] {
            let line = footer(&ui, "srv5", false, 0, width);
            assert_eq!(visible_width(&line), width as usize);
            assert!(
                line.starts_with(status_prefix),
                "mode status comes first at {width} columns: {line:?}"
            );
            assert!(
                !line.contains("remuda · srv5 🏇"),
                "brand is omitted when status and brand cannot fit at {width}: {line:?}"
            );
        }

        let wide = footer(&ui, "srv5", false, 0, 80);
        assert!(wide.starts_with(status_prefix));
        assert_eq!(
            wide.ends_with("remuda · srv5 🏇"),
            brand_fits_at_80,
            "brand visibility follows available space for {status_prefix:?}: {wide:?}"
        );
    }

    let ui = make_ui(vec![row("sh", true, false)]);
    let wide = footer(&ui, "srv5", false, 0, 80);
    assert_eq!(visible_width(&wide), 80);
    assert!(
        wide.ends_with("remuda · srv5 🏇"),
        "brand is right-aligned: {wide:?}"
    );
}

pub(super) fn scratch_socket(tag: &str) -> std::path::PathBuf {
    let root = if cfg!(unix) {
        std::path::PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    // A hosted session's endpoint is `<socket>.hosts/<16 hex>`, 23 bytes past
    // the daemon socket, and must still fit sun_path (103 bytes on macOS):
    // keep the directory short, with a hash so truncated tags stay unique.
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tag.hash(&mut hasher);
        hasher.finish() as u32
    };
    let short: String = tag.chars().take(20).collect();
    let dir = root.join(format!(
        "remuda-tuitest-{}-{hash:08x}-{short}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    crate::daemon::socket_path_in(&dir, "s")
}

/// Starts a real daemon and returns once it answers, in scratch cluster state
/// under the env lock like every in-process test daemon (#672). Hold the
/// guard for the test: its drop stops the daemon's session hosts (#713).
#[must_use = "dropping it stops the daemon's session hosts at once"]
fn daemon_at(path: &std::path::Path) -> super::test_hosts::HostSweep {
    super::serve_in_scratch(path.parent().expect("socket has a parent"), path)
}

/// [MEASURED] `list` (the pane's own function, not a stand-in) must say a
/// transport failure happened, not report an empty herd. See docs/steps/021.
#[test]
fn list_reports_a_transport_failure_instead_of_an_empty_herd() {
    let path = scratch_socket("list-no-daemon");
    // Nothing is listening at this address on purpose.
    let result = list(&path);
    assert!(
        result.is_err(),
        "no daemon answered — an empty Ok(vec![]) would read as \
             'no sessions exist', which is not what happened: {result:?}"
    );
}

#[test]
fn daemon_gone_requires_three_transport_failures_unless_the_endpoint_is_definitively_dead() {
    assert!(!daemon_failure_marks_gone(1, false));
    assert!(!daemon_failure_marks_gone(2, false));
    assert!(daemon_failure_marks_gone(3, false));
    assert!(daemon_failure_marks_gone(1, true));
}

#[cfg(unix)]
#[test]
fn held_lock_refused_connection_does_not_accumulate_gone_failures() {
    use std::os::fd::AsRawFd;

    struct TestDir(std::path::PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let dir = TestDir(std::env::temp_dir().join(format!("r{:x}-{nonce:x}", std::process::id())));
    std::fs::create_dir(&dir.0).expect("create unique busy daemon directory");
    let socket = dir.0.join("s.sock");
    std::fs::write(&socket, b"stale endpoint").expect("make endpoint exist");
    let lock_path = dir.0.join("s.sock.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .expect("open private lifetime lock");
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let refused = std::io::Error::from_raw_os_error(libc::ECONNREFUSED);
    assert!(
        !socket_lock_is_free(&socket),
        "the fixture must hold the daemon lifetime lock"
    );
    assert!(
        !daemon_is_definitively_gone(&socket, &refused),
        "the held flock is why this refusal is not definitive"
    );

    let mut ui = make_ui(vec![row("remembered", true, false)]);
    ui.consecutive_transport_failures = 2;
    record_daemon_probe_failure(
        &socket,
        &mut ui,
        "synthetic connection refusal".into(),
        refused,
    );
    assert!(
        ui.daemon_gone.is_none(),
        "held lifetime lock means the daemon may be busy"
    );
    assert_eq!(
        ui.consecutive_transport_failures, 0,
        "busy refusal must not count"
    );

    // Exercise the refresh path while the flock is still held. Connecting to
    // this regular file fails with ENOTSOCK on macOS and ECONNREFUSED on Linux;
    // the latter is non-definitive specifically because the lock is held.
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    assert!(
        !socket_lock_is_free(&socket),
        "refresh runs under the held flock"
    );
    refresh(
        &socket,
        "test",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .expect("refresh handles a non-socket endpoint");
    assert!(ui.daemon_gone.is_none());
    assert!(
        ui.consecutive_transport_failures <= 1,
        "one endpoint transport error must not mark the daemon gone while the flock is held"
    );
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    assert!(socket_lock_is_free(&socket));
    assert!(
        daemon_is_definitively_gone(
            &socket,
            &std::io::Error::from_raw_os_error(libc::ECONNREFUSED)
        ),
        "after releasing the flock, the same refusal is definitive"
    );
    drop(lock);
}

#[test]
fn a_missing_daemon_marks_the_cached_list_stale_and_offers_restart_or_quit() {
    // Use the daemon's platform-specific address shape. On Windows the IPC
    // endpoint is a named pipe, and arbitrary filesystem paths are rejected
    // before connection (so they cannot prove that a daemon is gone).
    let dir = if cfg!(unix) {
        std::path::PathBuf::from(format!("/tmp/rm-{}", std::process::id()))
    } else {
        std::env::temp_dir().join(format!("remuda-tui-missing-{}", std::process::id()))
    };
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("make private missing-daemon fixture");
    let path = crate::daemon::socket_path_in(&dir, "s");
    let mut ui = make_ui(vec![row("remembered", true, false)]);
    ui.mode = Mode::Prompt("sh".into());
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    refresh(
        &path,
        "test",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .expect("draw stale list");

    assert_eq!(ui.sessions.len(), 1, "keep the last known sessions");
    assert_eq!(ui.mode, Mode::Browse, "leave prompts when daemon dies");
    let frame = render(&ui, "", "test", 80, 24);
    assert!(
        frame.contains(&format!("daemon gone (stale): {}", path.display())),
        "identify the missing daemon and stale list: {frame:?}"
    );
    assert!(
        frame.contains("r restart"),
        "offer an explicit restart: {frame:?}"
    );
    assert!(frame.contains("q quit"), "offer quit: {frame:?}");
    assert_eq!(ui.on_key(press(KeyCode::Char('r'))), Action::Restart);
    assert_eq!(ui.on_key(press(KeyCode::Char('q'))), Action::Quit);
    std::fs::remove_dir_all(dir).expect("remove private missing-daemon fixture");
}

/// [MEASURED] `capture_styled` (the pane's own function) against a real
/// daemon's real "no such session" error — must surface it, not swallow
/// it into an empty grid. See docs/steps/021.
#[test]
fn capture_styled_reports_the_daemons_own_words_instead_of_an_empty_grid() {
    let path = scratch_socket("capture-no-session");
    let _daemon = daemon_at(&path);

    let result = capture_styled(&path, "no-such-session", 0);
    let err = result.expect_err(
        "the daemon has no session by this name — Ok(vec![]) here is the \
             exact defect: a blank pane where a real error was available",
    );
    assert!(
        err.contains("no such session"),
        "the fix must surface what the daemon actually said, not a made-up \
             message: {err:?}"
    );
}

/// Measure the 10k-row capture cost at the live and oldest-history offsets.
/// Run explicitly with `cargo test capture_styled_10k_history_measurement
/// -- --ignored --nocapture`; this is a measurement fixture, not a timing assertion.
#[test]
#[ignore]
fn capture_styled_10k_history_measurement() {
    let path = scratch_socket("capture-10k-baseline");
    let _daemon = daemon_at(&path);
    let command = "i=0; while [ $i -lt 10000 ]; do printf '%05d\\n' $i; i=$((i+1)); done; sleep 5";
    let response = client::request(
        &path,
        &Request::New {
            name: Some("history".to_string()),
            command: vec!["sh".into(), "-c".into(), command.into()],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new");
    assert_eq!(response, Response::Value("history".into()));

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok((live, _, _, _, _)) = capture_styled(&path, "history", 0) {
            let visible: String = live
                .iter()
                .flatten()
                .map(|cell| cell.text.as_str())
                .collect();
            if visible.contains("09999") {
                let (oldest, _, _, _, _) =
                    capture_styled(&path, "history", 9_999).expect("oldest capture");
                let first: String = oldest[0].iter().map(|cell| cell.text.as_str()).collect();
                assert!(first.contains("00000"), "oldest line was {first:?}");

                let started = Instant::now();
                let live = capture_styled(&path, "history", 0).expect("live capture");
                let live_elapsed = started.elapsed();
                let visible: String = live
                    .0
                    .iter()
                    .flatten()
                    .map(|cell| cell.text.as_str())
                    .collect();
                assert!(visible.contains("09999"), "visible screen omitted the tail");

                let started = Instant::now();
                let measured = capture_styled(&path, "history", 9_999).expect("history capture");
                let history_elapsed = started.elapsed();
                let first: String = measured.0[0]
                    .iter()
                    .map(|cell| cell.text.as_str())
                    .collect();
                assert!(first.contains("00000"), "oldest line was {first:?}");
                eprintln!(
                    "capture_styled with 10k history: live viewport={live_elapsed:?}, oldest history={history_elapsed:?}"
                );
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "10k output did not reach scrollback"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The window is real state, not a local variable dressed up: syncing it
/// to a name and reading it back returns that name.
// Clearing it (`None`) reads back as `None`, not the literal string
// "nil" — `Eval`'s own rendering of Lua's `nil` that this function has
// to unwrap. Measured ~13ms: one daemon thread, two Eval round trips.
#[test]
fn window_shown_session_round_trips_a_real_name_and_clears_to_none() {
    let path = scratch_socket("window-shown-round-trip");
    let _daemon = daemon_at(&path);

    let shown = window_shown_session(&path, Some("alpha"), false).expect("show alpha");
    assert_eq!(shown, Some(ShownTarget::Session("alpha".to_string())));

    let cleared = window_shown_session(&path, None, false).expect("clear");
    assert_eq!(
        cleared, None,
        "a nil target must read back as None, not the string \"nil\""
    );
}

/// The e2e proof for step ③: the right pane's `cells` come from a real
/// session, reached through a real window that was actually asked to
/// show it — not `text_row`, and not `ui.selected()` read directly.
// `printf` (no shell) makes the screen's content exactly "hello" with no
// prompt noise. Polls before capturing, so this doesn't race the child.
// Measured ~20ms: one daemon thread, one `printf` child, up to a few
// 10ms poll ticks, two Eval/capture round trips.
#[test]
fn render_styled_of_the_right_pane_is_fed_by_a_real_window_showing_a_real_session() {
    let path = scratch_socket("window-preview-oracle");
    let _daemon = daemon_at(&path);

    let response = client::request(
        &path,
        &Request::New {
            name: Some("alpha".to_string()),
            command: vec!["printf".into(), "hello".into()],
            size: Size::new(80, 24),
            cwd: None,
            env: None,
        },
    )
    .expect("new");
    assert_eq!(response, Response::Value("alpha".to_string()));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok((cells, _, _, _, _)) = capture_styled(&path, "alpha", 0) {
            let first_five: String = cells
                .first()
                .map(|row| row.iter().take(5).map(|c| c.text.as_str()).collect())
                .unwrap_or_default();
            if first_five == "hello" {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "\"hello\" never appeared on alpha's real screen"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let shown = window_shown_session(&path, Some("alpha"), false).expect("show alpha");
    assert_eq!(
        shown,
        Some(ShownTarget::Session("alpha".to_string())),
        "the window must show what it was just asked to show"
    );
    let ShownTarget::Session(name) = shown.unwrap() else {
        unreachable!("just asserted it above");
    };
    let (cells, _, cursor, _, _) =
        capture_styled(&path, &name, 0).expect("capture through the window's target");

    // No sessions buffer yet: `list_row` falls back to the bare name, which
    // keeps this oracle about the right pane rather than Lua's list styling.
    let ui = make_keymap_ui(vec![row("alpha", true, false)]);
    // rows=25, not 24: the pty is a real 24-row screen (`Size::MIN_ROWS`
    // floors it there), and `body = rows - 1` is what the bottom-anchored
    // crop keeps — 24 would drop row 0, exactly where "hello" printed.
    let out = render_styled(&ui, &cells, cursor, "default", 80, 25);
    assert_eq!(
            out,
            "\x1b[?2026h\x1b[?25l\x1b[H\
             \x1b[1;1H\x1b[K\x1b[7malpha\x1b[0m           │hello                                                         →\
             \x1b[2;1H\x1b[K                │                                                              →\
             \x1b[3;1H\x1b[K                │                                                              →\
             \x1b[4;1H\x1b[K                │                                                              →\
             \x1b[5;1H\x1b[K                │                                                              →\
             \x1b[6;1H\x1b[K                │                                                              →\
             \x1b[7;1H\x1b[K                │                                                              →\
             \x1b[8;1H\x1b[K                │                                                              →\
             \x1b[9;1H\x1b[K                │                                                              →\
             \x1b[10;1H\x1b[K                │                                                              →\
             \x1b[11;1H\x1b[K                │                                                              →\
             \x1b[12;1H\x1b[K                │                                                              →\
             \x1b[13;1H\x1b[K                │                                                              →\
             \x1b[14;1H\x1b[K                │                                                              →\
             \x1b[15;1H\x1b[K                │                                                              →\
             \x1b[16;1H\x1b[K                │                                                              →\
             \x1b[17;1H\x1b[K                │                                                              →\
             \x1b[18;1H\x1b[K                │                                                              →\
             \x1b[19;1H\x1b[K                │                                                              →\
             \x1b[20;1H\x1b[K                │                                                              →\
             \x1b[21;1H\x1b[K                │                                                              →\
             \x1b[22;1H\x1b[K                │                                                              →\
             \x1b[23;1H\x1b[K                │                                                              →\
             \x1b[24;1H\x1b[K                │                                                              →\
             \x1b[25;1H\x1b[K↑↓/jk ⏎ enter n new l list q quit · showing 63               remuda · default 🏇\
             \x1b[J\x1b[1;23H\x1b[?25h\x1b[?2026l",
            "byte-identical oracle for the right pane, fed through a real window"
        );
}

/// [MEASURED] `skip_list=true` really skips the relist, and
/// `skip_list=false` — all a `Start`/`Kill` wake ever uses — still sees
/// a herd change. See docs/steps/022.
#[test]
fn refresh_skips_the_herd_relist_only_when_asked() {
    let path = scratch_socket("refresh-skip-list");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(ui.sessions.len(), 1, "the first session must be seen");

    // A herd change from elsewhere — exactly what a `Kill` from the list
    // (which sets no `skip_list`) or a second client would produce.
    start(&path, "sh", Size::new(80, 24)).unwrap();

    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        true,
        false,
    )
    .unwrap();
    assert_eq!(
        ui.sessions.len(),
        1,
        "skip_list=true must not relist — this is the optimisation"
    );

    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(
        ui.sessions.len(),
        2,
        "skip_list=false must still see the herd change — a Start/Kill \
             wake never sets skip_list, so it can never lose one"
    );
}

/// `request_counts()`'s three fields read back through one `Eval` — the
/// same shape `remuda-node/tests/script.rs`'s sibling helper reads.
fn request_counts(path: &std::path::Path) -> (u64, u64, u64) {
    let code = "local c = remuda.request_counts(); \
                     return c.list .. ',' .. c.eval .. ',' .. c.capture_styled";
    match client::request(
        path,
        &Request::Eval {
            code: code.to_string(),
            name: None,
        },
    ) {
        Ok(Response::Value(text)) => {
            let parts: Vec<u64> = text.split(',').map(|n| n.parse().unwrap()).collect();
            (parts[0], parts[1], parts[2])
        }
        other => panic!("request_counts failed: {other:?}"),
    }
}

/// [MEASURED, RED as of PR #46 / 121a64e9] A `Type`-forced refresh
/// (`skip_list=true`) must cost exactly one daemon request once the
/// window is already synced to the selected session. See docs/steps/022.
// Today it costs two: `window_shown_session`'s `Eval` (tui.rs:952) runs
// unconditionally, outside the `skip_list` guard, even when nothing changed.
#[test]
fn a_type_forced_refresh_with_unchanged_selection_costs_one_daemon_request() {
    let path = scratch_socket("type-forced-request-count");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    // Steady state first: one relist, one window sync, one capture. The
    // Type-forced refresh below has no selection change to react to.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert!(
        ui.selected().is_some(),
        "one session must be selected before measuring"
    );

    let before = request_counts(&path);
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        true,
        false,
    )
    .unwrap();
    let after = request_counts(&path);

    // `after`'s own read is itself one Eval, counted in `after` but not
    // caused by `refresh()` — subtract it to isolate what refresh() did.
    let list = after.0 - before.0;
    let eval = after.1 - before.1 - 1;
    let capture_styled = after.2 - before.2;
    let total = list + eval + capture_styled;
    assert_eq!(
        total, 1,
        "a Type-forced refresh with an unchanged selection must cost exactly \
             one daemon request (just the capture) — got {total} (list={list}, \
             eval={eval}, capture_styled={capture_styled})"
    );
}

/// [MEASURED, RED as of PR #46 / 121a64e9] A tick refresh
/// (`skip_list=false`) must send exactly one `Request::List`. See docs/steps/031.
// Today it sends two: the direct `list(path)` call here, plus
// `remuda.ls()`'s own loopback socket connection inside
// `_refresh_sessions_buffer`'s `Eval` (`script.rs:110-114`).
#[test]
fn a_tick_refresh_sends_exactly_one_request_list() {
    let path = scratch_socket("tick-refresh-list-count");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    let before = request_counts(&path);
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    let after = request_counts(&path);

    let list = after.0 - before.0;
    assert_eq!(
        list, 1,
        "a tick refresh must send exactly one Request::List — got {list}"
    );
}

/// [MEASURED] The real bug behind docs/steps/030: which session's pty a real
/// `Hold` is attached to, not just `Ui` state — proven against a real
/// daemon and two real held sessions, not a mock. See docs/steps/030.
#[test]
fn reconcile_hold_switches_the_real_attach_not_just_ui_state() {
    let path = scratch_socket("reconcile-hold-switch");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(ui.sessions.len(), 2, "both sessions must be seen");
    let first = ui.sessions[0].name.clone();
    let second = ui.sessions[1].name.clone();

    ui.selected = 0;
    reconcile_hold(&path, &mut ui, &mut held, &first);
    assert_eq!(
        held.as_ref().map(|(name, _)| name.as_str()),
        Some(first.as_str()),
        "attached to the first session"
    );

    // The regression: selecting a DIFFERENT session while one is already
    // held must drop the stale hold and take the new one.
    ui.selected = 1;
    reconcile_hold(&path, &mut ui, &mut held, &second);
    assert_eq!(
        held.as_ref().map(|(name, _)| name.as_str()),
        Some(second.as_str()),
        "must have switched — a stale hold on the first is the exact bug"
    );

    // Idempotence: calling it again with the SAME name must not
    // needlessly drop and re-take a hold that already matches.
    let before = held.as_ref().map(|(name, _)| name.clone());
    reconcile_hold(&path, &mut ui, &mut held, &second);
    assert_eq!(
        held.as_ref().map(|(name, _)| name.clone()),
        before,
        "already held — must be a no-op, not a needless re-attach"
    );
}

/// A small `Eval` helper for the buffer tests below — same wire shape as
/// `request_counts()`, but for arbitrary Lua rather than the fixed
/// counter read.
fn eval(path: &std::path::Path, code: &str) -> String {
    match client::request(
        path,
        &Request::Eval {
            code: code.to_string(),
            name: None,
        },
    ) {
        Ok(Response::Value(text)) => text,
        other => panic!("eval failed: {other:?}"),
    }
}

/// Shows a fresh Lua buffer named `scratch`, with TEXT as its content —
/// the real `Window:show(buf)` path a plugin uses, not a stand-in.
fn show_scratch_buffer(path: &std::path::Path, text: &str) {
    eval(
        path,
        &format!(
            "remuda.buffer.new('scratch'):set({}); \
                 remuda.window.current():show(remuda.buffer.new('scratch'))",
            mcp::lua_string(text)
        ),
    );
}

/// `show(buf)` now survives a refresh: `capture_buffer` renders it,
/// not `capture_styled` mistaking a buffer's name for a session's.
#[test]
fn a_buffer_shown_via_window_renders_its_text_not_a_no_such_session_error() {
    let path = scratch_socket("buffer-shown-renders-text");
    let _daemon = daemon_at(&path);

    show_scratch_buffer(&path, "hello from buffer");

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    // Nothing selected before or after (no sessions at all), so this is
    // an ordinary tick — no selection change to report.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();

    assert_eq!(shown, Some(ShownTarget::Buffer("scratch".to_string())));
    assert!(
        painted.contains("hello from buffer"),
        "a shown buffer's own text must reach the screen: {painted:?}"
    );
    assert!(
        !painted.contains("no such session"),
        "a buffer is not a session — capture_styled must not be asked \
             to treat one as one: {painted:?}"
    );
}

/// Unchanged buffer content between two refreshes must not repaint —
/// same real text captured twice, not both calls erroring identically.
#[test]
fn a_shown_buffers_unchanged_update_does_not_repaint() {
    let path = scratch_socket("buffer-unchanged-no-repaint");
    let _daemon = daemon_at(&path);

    show_scratch_buffer(&path, "hello from buffer");

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert!(
        painted.contains("hello from buffer"),
        "sanity: the first refresh must have actually captured the \
             buffer's real text, or an unchanged second refresh would prove \
             nothing: {painted:?}"
    );
    let after_first = painted.clone();

    // Content unchanged.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();

    assert_eq!(
        painted, after_first,
        "no content change happened, so no repaint should have either"
    );
}

/// A real content change must repaint, keeping the same no-full-erase /
/// synchronized-output shape `render_styled_*` requires of every frame.
#[test]
fn a_shown_buffers_changed_update_does_repaint_without_full_erase() {
    let path = scratch_socket("buffer-changed-repaints");
    let _daemon = daemon_at(&path);

    show_scratch_buffer(&path, "before");

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    let before_frame = painted.clone();
    assert!(before_frame.contains("before"), "{before_frame:?}");

    eval(&path, "remuda.buffer.new('scratch'):set('after')");
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();

    assert_ne!(
        painted, before_frame,
        "the buffer's text changed, so the painted frame must too: {painted:?}"
    );
    assert!(
        painted.contains("after") && !painted.contains("before"),
        "the new frame must show the buffer's NEW text: {painted:?}"
    );
    assert!(
        !painted.contains("\x1b[2J"),
        "a repaint must still never be a full erase: {painted:?}"
    );
    assert!(
        painted.starts_with("\x1b[?2026h"),
        "begin sync: {painted:?}"
    );
    assert!(painted.ends_with("\x1b[?2026l"), "end sync: {painted:?}");
}

/// Mirrors `a_type_forced_refresh_with_unchanged_selection_costs_one_daemon_request`:
/// a buffer shown, unchanged, must also cost exactly one request.
#[test]
fn a_type_forced_refresh_while_a_buffer_is_shown_costs_one_daemon_request() {
    let path = scratch_socket("buffer-type-forced-request-count");
    let _daemon = daemon_at(&path);

    show_scratch_buffer(&path, "hello from buffer");

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    // Steady state first, exactly like the session-based test: one
    // ordinary refresh syncs the window to the buffer.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(
        shown,
        Some(ShownTarget::Buffer("scratch".to_string())),
        "steady state must have the buffer shown before measuring"
    );

    let before = request_counts(&path);
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        true,
        false,
    )
    .unwrap();
    let after = request_counts(&path);

    let list = after.0 - before.0;
    let eval_calls = after.1 - before.1 - 1; // `after`'s own read is one Eval
    let capture_styled = after.2 - before.2;
    let total = list + eval_calls + capture_styled;
    assert_eq!(
        total, 1,
        "a Type-forced refresh with an unchanged buffer target must \
             cost exactly one daemon request — got {total} (list={list}, \
             eval={eval_calls}, capture_styled={capture_styled})"
    );
}

/// Arrowing the list must reclaim the window from a shown buffer —
/// the next refresh shows the newly selected session, not the buffer.
#[test]
fn a_selection_change_reclaims_the_window_from_a_shown_buffer() {
    let path = scratch_socket("buffer-selection-change-reclaims");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    // Steady state: both real sessions seen, the first selected and shown.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(ui.sessions.len(), 2, "both sessions must be seen");
    let second = ui.sessions[1].name.clone();
    assert_eq!(
        shown,
        Some(ShownTarget::Session(ui.sessions[0].name.clone())),
        "steady state must have the first session shown"
    );

    // A script takes the window over.
    show_scratch_buffer(&path, "hello from buffer");

    // The explicit user act: arrowing down to the other session.
    ui.on_key(press(KeyCode::Down));
    assert_eq!(ui.selected, 1, "the selection must have moved");

    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        true,
    )
    .unwrap();

    assert_eq!(
        shown,
        Some(ShownTarget::Session(second)),
        "an explicit selection change must reclaim the window from the \
             buffer, showing the newly selected session"
    );
}

/// The defect the fix closes: a tick with no user action must NOT
/// clear a shown buffer — only an explicit selection change may.
#[test]
fn a_tick_refresh_keeps_a_shown_buffer() {
    let path = scratch_socket("buffer-tick-refresh-keeps-it");
    let _daemon = daemon_at(&path);

    // No sessions at all, so there is nothing to compete for the window
    // via a default selection either — isolates "a tick fired" from
    // "something was already selected".
    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    // Steady state, nothing shown yet.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(shown, None, "nothing selected, nothing shown yet");

    // A script takes the window over, out of band from any refresh.
    show_scratch_buffer(&path, "hello from buffer");

    // A tick fires with no user action at all: `run`'s own loop only
    // ever sets `skip_list=true` right after an `Action::Type`, and
    // always clears it straight after — a schedule- or TICK-driven wake
    // is always this shape, and the selection here never moved.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();

    assert_eq!(
        shown,
        Some(ShownTarget::Buffer("scratch".to_string())),
        "no user action fired — a tick alone must not clear a shown buffer"
    );
}

/// A default selection being assigned to a real session (no keypress at
/// all) must not reclaim a shown buffer — unlike
/// `a_tick_refresh_keeps_a_shown_buffer`, this uses a REAL session.
#[test]
fn a_shown_buffer_survives_the_first_refresh_when_a_default_selection_is_assigned() {
    let path = scratch_socket("buffer-first-refresh-default-selection");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();

    // Show the buffer BEFORE ever calling refresh() — nothing has
    // synced yet, and no `selection_moved` is passed below.
    show_scratch_buffer(&path, "hello from buffer");

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    // The very first refresh ever: `ui.clamp()` assigns a default
    // selection (None -> Some), with no key event involved at all.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();

    assert_eq!(
        shown,
        Some(ShownTarget::Buffer("scratch".to_string())),
        "a default selection being assigned is not a user action — the \
             shown buffer must survive it"
    );
}

/// Positive control: a real Down keypress that moves `ui.selected`
/// (NOT the mouse-driven `click_list_row`, out of scope) must reclaim
/// the window — passed explicitly as `selection_moved` below.
#[test]
fn a_key_driven_selection_move_still_reclaims_the_window_from_a_shown_buffer() {
    let path = scratch_socket("buffer-key-driven-selection-reclaims");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    // Steady state: both real sessions seen, the first selected and shown.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(ui.sessions.len(), 2, "both sessions must be seen");
    let second = ui.sessions[1].name.clone();

    // A script takes the window over.
    show_scratch_buffer(&path, "hello from buffer");

    // The explicit user act: a real Down keypress, genuinely moving
    // `ui.selected` from 0 to 1.
    ui.on_key(press(KeyCode::Down));
    assert_eq!(ui.selected, 1, "the selection must have moved");

    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        true,
    )
    .unwrap();

    assert_eq!(
        shown,
        Some(ShownTarget::Session(second)),
        "a real key-driven selection move must reclaim the window from \
             the buffer, showing the newly selected session"
    );
}

/// Steady state (already synced once), then a second tick with no key
/// event: distinct from the "buffer set before the first-ever refresh"
/// case above — here it's set after a session was already selected.
#[test]
fn a_shown_buffer_survives_a_tick_while_a_real_session_is_selected() {
    let path = scratch_socket("buffer-tick-with-real-session-selected");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;

    // First, ordinary refresh: a default selection is assigned and
    // synced. Under today's buggy code this may already have reclaimed
    // the window — irrelevant here, since no buffer is shown yet.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();

    // Now a script takes the window over, out of band from any refresh.
    show_scratch_buffer(&path, "hello from buffer");

    // A second, ordinary tick — no key event, no selection change.
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();

    assert_eq!(
        shown,
        Some(ShownTarget::Buffer("scratch".to_string())),
        "no user action fired while a real session was already \
             selected — the shown buffer must survive the tick"
    );
}

/// Sanity companion only — `skip_list=true` never enters the
/// selection-sync block at all, so this can't isolate the selection
/// bug; it just confirms the one-request invariant with a session too.
#[test]
fn a_type_forced_refresh_with_a_real_session_and_a_shown_buffer_costs_one_daemon_request() {
    let path = scratch_socket("buffer-type-forced-request-count-with-session");
    let _daemon = daemon_at(&path);
    start(&path, "sh", Size::new(80, 24)).unwrap();

    let mut ui = Ui::new(Vec::new(), "/bin/sh", None);
    let mut held = None;
    let mut painted = String::new();
    let mut shown = None;
    // Steady state: the session is synced first...
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    // ...then a script takes the window over.
    show_scratch_buffer(&path, "hello from buffer");
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        false,
        false,
    )
    .unwrap();
    assert_eq!(
        shown,
        Some(ShownTarget::Buffer("scratch".to_string())),
        "steady state must have the buffer shown before measuring"
    );

    let before = request_counts(&path);
    refresh(
        &path,
        "default",
        &mut ui,
        &mut held,
        &mut painted,
        &mut shown,
        true,
        false,
    )
    .unwrap();
    let after = request_counts(&path);

    let list = after.0 - before.0;
    let eval_calls = after.1 - before.1 - 1; // `after`'s own read is one Eval
    let capture_styled = after.2 - before.2;
    let total = list + eval_calls + capture_styled;
    assert_eq!(
        total, 1,
        "a Type-forced refresh with an unchanged buffer target and a \
             real session present must still cost exactly one daemon \
             request — got {total} (list={list}, eval={eval_calls}, \
             capture_styled={capture_styled})"
    );
}

#[test]
fn list_wheel_scrolls_while_a_session_is_focused_without_moving_selection() {
    let mut ui = make_ui(
        (0..30)
            .map(|index| row(&format!("session-{index}"), true, false))
            .collect(),
    );
    ui.focus = Focus::Session;
    let down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };

    for _ in 0..40 {
        assert_eq!(ui.on_mouse(down, 80, 24), Action::Nothing);
    }
    assert_eq!(ui.selected, 0, "the focused session keeps the selection");
    let frame = render(&ui, "", "test", 80, 24);
    assert!(
        frame.contains("session-29"),
        "last session missing: {frame:?}"
    );
    // The status line names the focused session-0, so probe session-1 instead.
    assert!(
        !frame.contains("session-1 "),
        "top of the list still visible: {frame:?}"
    );

    assert_eq!(
        ui.on_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            },
            80,
            24,
        ),
        Action::Focus("session-23".into())
    );
    assert_eq!(ui.selected, 23, "click follows the scrolled row");
}

/// The session name drawn in the first list row of a rendered frame.
fn top_list_row(ui: &Ui) -> String {
    let frame = render(ui, "", "test", 80, 24);
    let row = frame.split("\x1b[1;1H").nth(1).expect("first row");
    let row = row.strip_prefix("\x1b[7m").unwrap_or(row);
    row.chars()
        .take_while(|c| !c.is_whitespace() && *c != '\x1b')
        .collect()
}

fn thirty_sessions_with_a_stale_viewport() -> Ui {
    let mut ui = make_ui(
        (0..30)
            .map(|index| row(&format!("session-{index}"), true, false))
            .collect(),
    );
    ui.selected = 0;
    ui.list_first_visible = Some(20);
    ui
}

#[test]
fn returning_to_list_normalizes_the_focused_viewport() {
    let mut ui = thirty_sessions_with_a_stale_viewport();
    ui.focus = Focus::Session;
    let detach = KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL);
    assert_eq!(ui.on_key(detach), Action::Nothing);
    assert_eq!(ui.focus, Focus::List);
    assert_eq!(top_list_row(&ui), "session-0");
    ui.on_key(press(KeyCode::Down));
    assert_eq!(ui.selected, 1);
    assert_eq!(
        top_list_row(&ui),
        "session-0",
        "down must not jump the viewport"
    );
}

#[test]
fn a_stale_viewport_does_not_jump_the_list_on_the_next_key() {
    let mut ui = thirty_sessions_with_a_stale_viewport();
    assert_eq!(ui.focus, Focus::List);
    assert_eq!(top_list_row(&ui), "session-0");
    ui.on_key(press(KeyCode::Down));
    assert_eq!(ui.selected, 1);
    assert_eq!(
        top_list_row(&ui),
        "session-0",
        "down must not jump the viewport"
    );
}

#[test]
fn list_wheel_is_a_no_op_when_the_list_fits_in_either_focus() {
    for (count, focus) in [0, 1, 6]
        .into_iter()
        .flat_map(|count| [(count, Focus::List), (count, Focus::Session)])
    {
        let mut ui = make_ui(
            (0..count)
                .map(|index| row(&format!("session-{index}"), true, false))
                .collect(),
        );
        ui.focus = focus;
        for kind in [MouseEventKind::ScrollDown, MouseEventKind::ScrollUp] {
            let wheel = MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(ui.on_mouse(wheel, 80, 24), Action::Nothing);
        }
        assert_eq!(ui.selected, 0);
        assert_eq!(ui.list_first_visible.unwrap_or(0), 0);
    }
}
