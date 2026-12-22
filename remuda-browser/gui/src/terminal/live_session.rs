//! A single attached view's instance-bound input. The view owns focus,
//! currentness and the corresponding strict preview generation.
use super::input_worker::InputHelper;
use crate::workspace::session::Selection;
use gpui::Keystroke;
use remuda_client_core::input::MAX_BATCH;
use std::{cell::RefCell, io, time::Duration};

#[cfg(any(test, not(target_os = "android")))]
use std::sync::{atomic::AtomicBool, Arc};

pub(crate) use crate::terminal::input_worker::{Event, Submit};

pub(crate) const SSH_PEER_READ_ONLY: &str = "This SSH gateway only supports peer previews";

pub(crate) struct LiveSession {
    input: InputHelper,
    pending: RefCell<Vec<u8>>,
}

impl LiveSession {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    pub(crate) fn new(selection: &Selection, compose: bool) -> io::Result<Self> {
        if selection.name.is_empty() || selection.instance.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing session identity",
            ));
        }
        let peer = selection.peer.as_deref().unwrap_or_default();
        let kind = match (selection.peer.is_some(), compose) {
            (false, false) => "local",
            (true, false) => "peer",
            (false, true) => "line-local",
            (true, true) => "line-peer",
        };
        let input = InputHelper::start(
            &std::env::current_exe()?,
            &[
                "--internal-input-worker",
                kind,
                peer,
                &selection.name,
                &selection.instance,
            ],
        )?;
        Ok(Self {
            input,
            pending: RefCell::new(Vec::new()),
        })
    }

    #[cfg(any(test, not(target_os = "android")))]
    pub(crate) fn ssh(
        connection: crate::connection::ssh::SshWorkspace,
        selection: &Selection,
        compose: bool,
    ) -> io::Result<Self> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let transport = connection.input_transport(selection.peer.clone(), cancelled.clone())?;
        Ok(Self {
            input: InputHelper::with_input_transport(
                transport,
                cancelled,
                selection.name.clone(),
                selection.instance.clone(),
                compose,
            )?,
            pending: RefCell::new(Vec::new()),
        })
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn paired(
        transport: remuda::cluster::operator::pairing::BoundPairedSession,
        selection: &Selection,
        compose: bool,
    ) -> io::Result<Self> {
        let cancelled = transport.cancellation();
        Ok(Self {
            input: InputHelper::with_input_transport(
                transport,
                cancelled,
                selection.name.clone(),
                selection.instance.clone(),
                compose,
            )?,
            pending: RefCell::new(Vec::new()),
        })
    }

    /// A session whose input worker is a shell script speaking the helper protocol.
    #[cfg(all(test, unix))]
    pub(crate) fn scripted(script: &str) -> Self {
        Self {
            input: InputHelper::start(std::path::Path::new("/bin/sh"), &["-c", script]).unwrap(),
            pending: RefCell::new(Vec::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_input_helper(input: InputHelper) -> Self {
        Self {
            input,
            pending: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn submit(&self, bytes: &[u8]) -> Submit {
        match self.input.submit(bytes) {
            Submit::Busy => {
                let mut pending = self.pending.borrow_mut();
                if bytes.len() > MAX_BATCH.saturating_sub(pending.len()) {
                    return Submit::Busy;
                }
                pending.extend_from_slice(bytes);
                Submit::Queued
            }
            result => result,
        }
    }

    pub(crate) fn submit_line(&self, bytes: &[u8]) -> Submit {
        self.input.submit(bytes)
    }

    /// A wheel movement is dropped, not queued, while another batch is in flight.
    pub(crate) fn wheel(&self, up: bool, count: usize, column: u16, row: u16) -> Submit {
        self.input.wheel(up, count, column, row)
    }

    pub(crate) fn paste_image_path(&self, path: &str) -> Submit {
        self.input.paste_image_path(path)
    }

    /// Poll only while the view is still attached and authorized. A successful
    /// receipt releases pending keystrokes. An uncertain one discards them.
    pub(crate) fn poll(&self) -> Option<Event> {
        let event = self.input.recv_event_timeout(Duration::ZERO).ok()?;
        let mut pending = self.pending.borrow_mut();
        if matches!(
            event,
            Event::Applied | Event::PasteUnavailable | Event::WheelUnavailable
        ) && !pending.is_empty()
            && self.input.submit(&pending) != Submit::Queued
        {
            pending.clear();
            return Some(Event::NotAcknowledged);
        }
        pending.clear();
        Some(event)
    }

    pub(crate) fn stop(&self) {
        self.pending.borrow_mut().clear();
        self.input.stop();
    }
}

pub(crate) fn key_bytes(key: &Keystroke) -> Option<Vec<u8>> {
    let modifiers = key.modifiers;
    if modifiers.platform || modifiers.function {
        return None;
    }
    if modifiers.control && !modifiers.alt {
        let name = key.key.as_bytes();
        return match name {
            [letter] if letter.is_ascii_alphabetic() => Some(vec![letter & 0x1f]),
            b" " | b"space" => Some(vec![0]),
            _ => None,
        };
    }
    // Only translate names GPUI already delivers as terminal controls.
    let name = match key.key.as_str() {
        "tab" if modifiers.shift => "backtab",
        name @ ("enter" | "space" | "escape" | "tab" | "backspace" | "up" | "down" | "right"
        | "left" | "home" | "end" | "delete" | "pageup" | "pagedown") => name,
        _ => {
            return key
                .key_char
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| s.as_bytes().to_vec())
        }
    };
    remuda_core::terminal::keys::key(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_keys_share_the_encoder_without_expanding_shortcuts() {
        for (name, expected) in [
            ("up", b"\x1b[A".as_slice()),
            ("pageup", b"\x1b[5~"),
            ("delete", b"\x1b[3~"),
        ] {
            let key = Keystroke {
                key: name.into(),
                ..Default::default()
            };
            assert_eq!(key_bytes(&key).as_deref(), Some(expected));
        }
        let mut key = Keystroke {
            key: "tab".into(),
            ..Default::default()
        };
        key.modifiers.shift = true;
        assert_eq!(key_bytes(&key).as_deref(), Some(b"\x1b[Z".as_slice()));
        key.key = "f1".into();
        assert_eq!(key_bytes(&key), None);
    }

    #[test]
    fn terminal_keys_and_literal_text_preserve_order_and_platform_shortcuts() {
        let mut key = Keystroke {
            key: "enter".into(),
            ..Keystroke::default()
        };
        assert_eq!(key_bytes(&key).as_deref(), Some(&b"\r"[..]));
        key.key = "space".into();
        assert_eq!(key_bytes(&key).as_deref(), Some(&b" "[..]));
        key.key = "c".into();
        key.key_char = Some("c".into());
        key.modifiers.control = true;
        assert_eq!(key_bytes(&key).as_deref(), Some(&b"\x03"[..]));
        key.modifiers.platform = true;
        assert_eq!(key_bytes(&key), None);
        key.modifiers = Default::default();
        key.key_char = Some("한".into());
        assert_eq!(key_bytes(&key).as_deref(), Some("한".as_bytes()));
    }

    #[cfg(unix)]
    #[test]
    fn pending_keys_are_coalesced_in_order_after_acknowledgement() {
        let fixture = "printf 'remuda-input-v1\\n'
            dd bs=1 count=5 of=/dev/null 2>/dev/null
            printf '\\001'
            dd bs=1 count=4 of=/dev/null 2>/dev/null
            test \"$(dd bs=1 count=2 2>/dev/null)\" = bc && printf '\\001'";
        let session = LiveSession::scripted(fixture);
        for byte in [b"a", b"b", b"c"] {
            assert_eq!(session.submit(byte), Submit::Queued);
        }
        assert_eq!(&*session.pending.borrow(), b"bc");
        for _ in 0..2 {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(event) = session.poll() {
                    assert_eq!(event, Event::Applied);
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(session.pending.borrow().is_empty());
    }
}
