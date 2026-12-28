use super::{paste_input, to_bytes, BracketedPasteCapture};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::{Arc, Mutex};

fn key(code: KeyCode, modifiers: KeyModifiers) -> Vec<u8> {
    to_bytes(KeyEvent::new(code, modifiers)).expect("terminal key spelling")
}

#[test]
fn terminal_key_events_spell_the_expected_pty_bytes() {
    assert_eq!(key(KeyCode::Esc, KeyModifiers::NONE), b"\x1b");
    assert_eq!(key(KeyCode::Char('c'), KeyModifiers::CONTROL), b"\x03");
    assert_eq!(key(KeyCode::Up, KeyModifiers::NONE), b"\x1b[A");
    assert_eq!(key(KeyCode::Tab, KeyModifiers::NONE), b"\t");
    assert_eq!(key(KeyCode::Enter, KeyModifiers::NONE), b"\r");
    assert_eq!(key(KeyCode::Char('y'), KeyModifiers::NONE), b"y");
}

#[test]
fn paste_input_strips_escape_and_wraps_only_when_child_mode_is_enabled() {
    assert_eq!(
        paste_input("first\n\x1b[201~second", true),
        b"\x1b[200~first\n[201~second\x1b[201~"
    );
    assert_eq!(paste_input("first\nsecond", false), b"first\nsecond");
}

#[test]
fn paste_input_strips_c0_controls_except_tab_line_feed_and_carriage_return() {
    assert_eq!(
        paste_input("a\u{3}\u{4}\u{1a}\u{1c}\t\n\r\u{7f}z", false),
        b"a\t\n\rz"
    );
}

#[test]
fn paste_input_strips_del_and_c1_without_corrupting_utf8() {
    assert_eq!(paste_input("한\u{9b}글\u{7f}!", false), "한글!".as_bytes());
}

#[derive(Clone)]
struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn bracketed_paste_capture_toggles_and_drop_resets_the_terminal() {
    let output = Arc::new(Mutex::new(Vec::new()));
    {
        let mut capture = BracketedPasteCapture::new(SharedWriter(Arc::clone(&output)));
        capture.set(true).unwrap();
        capture.set(true).unwrap();
        capture.set(false).unwrap();
        capture.set(false).unwrap();
        capture.set(true).unwrap();
    }
    assert_eq!(
        *output.lock().unwrap(),
        b"\x1b[?2004h\x1b[?2004l\x1b[?2004h\x1b[?2004l"
    );
}

#[test]
fn bracketed_paste_capture_disables_when_dropped_on_return_or_panic() {
    fn enable_then_drop(output: &mut Vec<u8>) {
        let mut capture = BracketedPasteCapture::new(output);
        capture.set(true).unwrap();
    }

    let mut returned = Vec::new();
    enable_then_drop(&mut returned);
    assert_eq!(returned, b"\x1b[?2004h\x1b[?2004l");

    let mut panicked = Vec::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut capture = BracketedPasteCapture::new(&mut panicked);
        capture.set(true).unwrap();
        panic!("exercise capture guard unwind");
    }));
    assert!(result.is_err());
    assert_eq!(panicked, b"\x1b[?2004h\x1b[?2004l");
}
