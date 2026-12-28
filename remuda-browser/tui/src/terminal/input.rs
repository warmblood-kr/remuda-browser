//! Shared terminal keyboard encoding and session input submission.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use remuda_core::protocol::{Request, Response, INVALID_REMOTE_REQUEST};
use std::io::Write;

pub mod composer;
pub mod queue;
pub mod sender;

/// A keypress as the bytes a terminal would have sent, or `None` for a key we
/// cannot spell — refused rather than sent as an empty burst, the rule
/// `remuda_core::terminal::keys` already states. The spelling is that module's, reused.
pub(crate) fn to_bytes(key: KeyEvent) -> Option<Vec<u8>> {
    let base = match key.code {
        KeyCode::Char(c) => c.to_string(),
        KeyCode::F(n) => format!("<f{n}>"),
        KeyCode::Null => return None,
        code => super::keybindings::named_code(code)?.into(),
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    // Shift is deliberately absent: crossterm has already applied it to the
    // character, and naming it again would ask for `C-S-a`, which xterm spells
    // with a CSI parameter that a plain letter has no room for.
    let spec = format!(
        "{}{}{base}",
        if ctrl { "C-" } else { "" },
        if alt { "M-" } else { "" }
    );
    remuda_core::terminal::keys::key(&spec)
}

/// Restore the terminal's bracketed paste mode when a view leaves it enabled.
pub(crate) struct BracketedPasteCapture<W: Write> {
    output: W,
    enabled: bool,
}

impl<W: Write> BracketedPasteCapture<W> {
    pub(crate) fn new(output: W) -> Self {
        Self {
            output,
            enabled: false,
        }
    }

    pub(crate) fn set(&mut self, enabled: bool) -> std::io::Result<()> {
        if self.enabled == enabled {
            return Ok(());
        }
        if enabled {
            crossterm::execute!(&mut self.output, crossterm::event::EnableBracketedPaste)?;
        } else {
            crossterm::execute!(&mut self.output, crossterm::event::DisableBracketedPaste)?;
        }
        self.enabled = enabled;
        Ok(())
    }
}

impl<W: Write> Drop for BracketedPasteCapture<W> {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::execute!(&mut self.output, crossterm::event::DisableBracketedPaste);
        }
    }
}

pub(crate) fn paste_input(text: &str, bracketed: bool) -> Vec<u8> {
    let text: String = text
        .chars()
        .filter(|character| {
            let codepoint = *character as u32;
            matches!(codepoint, 0x09 | 0x0a | 0x0d)
                || (0x20..=0x7e).contains(&codepoint)
                || codepoint >= 0xa0
        })
        .collect();
    let mut bytes = Vec::new();
    if bracketed {
        bytes.extend_from_slice(b"\x1b[200~");
    }
    bytes.extend_from_slice(text.as_bytes());
    if bracketed {
        bytes.extend_from_slice(b"\x1b[201~");
    }
    bytes
}

pub(crate) fn unsupported_request_reason(
    request: &Request,
    response: &Response,
) -> Option<&'static str> {
    let Response::Error(reason) = response else {
        return None;
    };
    if reason != INVALID_REMOTE_REQUEST {
        return None;
    }
    match request {
        Request::InputLine { .. } => Some(
            "remote receiver is too old for InputLine; upgrade it; this line was not submitted",
        ),
        Request::ResizeSession { .. } => {
            Some("remote receiver is too old for ResizeSession; upgrade it; pane was not resized")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
