//! The herd: `remuda` with no arguments.
//!
//! One screen, not two. The list is always on the left and the selected session
//! is always on the right; what moves is **focus**. With focus on the list, keys
//! drive remuda; with focus on the session, every key — `x` and `q` included —
//! is typed into the pty, and `Ctrl-\` brings focus back.
//!
//! One key rather than a prefix, because a prefix exists to open a *namespace*
//! and there is exactly one command from inside a session. One keypress is also
//! one byte, so it carries no inter-key timing to be mangled by nested ttys.
//! `Ctrl-\` is [`client::DETACH`], the key `remuda attach` already leaves by.
//!
//! Focus is exclusive, not a peek: it takes the same `Attach` guard a ride does
//! (PRINCIPLES §6, invariant 3), so orchestrated input is refused while a person
//! is typing. [`render`] and [`Ui::on_key`] stay pure, so the state machine is
//! testable on a machine with no tty; everything needing one lives in [`run`].

use crate::cluster::operator::browser::DocumentRequest;
#[cfg(test)]
use crate::connection::local as client;
use crate::connection::local::RawMode;
use crate::script::mcp;
use crate::terminal::input::{
    composer::{ComposerAction, LineComposer},
    paste_input,
    queue::{InputQueue, InputTarget, QueueEvent},
    sender::{InputSender, RemoteStarted, INPUT_SEND_TIMEOUT},
    to_bytes, BracketedPasteCapture,
};
use crate::terminal::output::{render_styled_row, visible_width};
use crate::workspace::{
    inbox::{Inbox, NativeInbox},
    tui::{attention, conversation, documents as tui_documents},
};
use remuda_core::protocol::{Request, Response};
#[cfg(test)]
use remuda_core::session::agent::Color;
use remuda_core::session::agent::{Cursor, StyledCell};
use remuda_core::session::identity::{
    observe_summary_selection, reconcile_selection, SelectedSession, SnapshotFreshness,
};
use remuda_core::session::registry::SessionSummary;
use remuda_core::workspace::catalog::{CatalogSnapshot, Selection};
use remuda_core::workspace::refresh::{RefreshCadence, RefreshLane};
use remuda_core::Size;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::agent::opencode::permissions::Scan;
use crate::workspace::tui::permissions::Overlay;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::session::port::socket_lock_is_free;
// Preserve the original public path for clients of the TUI port API.
pub use crate::session::port::{KeyStream, RemotePort, SessionPort};
/// An idle herd is relisted and recaptured at this cadence.
const TICK: Duration = Duration::from_millis(250);
const DAEMON_FAILURES_BEFORE_GONE: u8 = 3;

/// How often the keyboard is polled while a session has focus — shorter
/// than `TICK` so a keypress is never left waiting to be noticed. Used to
/// also be the redraw cadence; see docs/steps/017 for why that was the bug.
const TICK_TYPING: Duration = Duration::from_millis(40);
const MAX_ANCHOR_CAPTURES: usize = 3;
/// A node silent longer than this is marked stale (WezTerm's "tardy" floor).
const STALE_AFTER: Duration = Duration::from_secs(3);

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Mode {
    Browse,
    /// The one-line new-session field, holding what has been typed so far.
    Prompt(String),
    /// Kill confirmation for the selected session; only live ones ask.
    Confirm(String),
}

/// Which pane the keyboard is talking to. Always drawn, never remembered — the
/// improvement over a prefix key, whose state is invisible by construction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    List,
    Session,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Action {
    Nothing,
    Quit,
    BrowseCluster,
    Conversation(Selection),
    Restart,
    /// Bytes for the focused session's pty, already encoded.
    Type(Vec<u8>),
    Start(String),
    /// The identity is captured when the user asks to close the session.
    Kill {
        name: String,
        instance_id: Option<String>,
    },
    /// `focus_session` succeeded: keyboard and mouse now point at this name.
    /// `run`'s `reconcile_hold` re-attaches if it differs from what's held.
    Focus(String),
    Scroll(i16),
    Copy(String),
    CopySelection(String),
    Paste,
    /// One composed line (ending in CR) for the session's input queue.
    SendLine {
        name: String,
        instance_id: String,
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct TextPoint {
    row: usize,
    /// Index in the captured wire row. Wide glyphs occupy one cell here;
    /// convert to terminal display columns only when positioning the viewport.
    col: usize,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct TextSelection {
    session: String,
    start: TextPoint,
    end: TextPoint,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordClass {
    Blank,
    Keyword,
    Punctuation,
}

pub struct Ui {
    node_header: bool,
    node_header_label: &'static str,
    node_selected: bool,
    node_status: crate::daemon::status::Status,
    cluster_browser: bool,
    modes: crate::workspace::presentation_policy::ModeHistory,
    inbox_available: bool,
    session_open_policy: crate::workspace::presentation_policy::Policy,
    pub sessions: CatalogSnapshot<SessionSummary>,
    catalog_refresh: RefreshLane,
    pub selected: usize,
    /// A mouse selection can move focus without making the list scroll under
    /// the pointer. Keyboard navigation resumes selection-following scroll.
    list_first_visible: Option<usize>,
    pub pan: u16,
    /// `None` follows the normal content-aware width; `Some` is a user drag.
    pub list_width: Option<u16>,
    list_visible: bool,
    keymap: crate::terminal::keybindings::Snapshot,
    dragging_divider: bool,
    selecting_text: bool,
    text_selection: Option<TextSelection>,
    last_resized: Option<(String, Option<String>, Size)>,
    /// Remuda's own kill ring. It deliberately does not require or alter the
    /// host OS clipboard.
    yank: String,
    scrollback: HashMap<String, ScrollState>,
    pub mode: Mode,
    /// Immutable target captured when the confirmation was opened.
    confirmation_target: Option<(String, Option<String>)>,
    pub focus: Focus,
    /// Visual mode (tmux copy-mode-vi): `visual_cursor` moves; the selection
    /// (`text_selection`) exists only once `v`/Space anchors it there.
    visual: bool,
    visual_cursor: TextPoint,
    visual_g_pending: bool,
    visual_screen: Vec<Vec<StyledCell>>,
    visual_wrapped: Vec<bool>,
    preview_width: u16,
    preview_cursor: Cursor,
    /// What `n` prefills the prompt with. Held rather than read at the prompt,
    /// so the pure state machine still needs no environment.
    shell: String,
    /// One line of feedback under the list — a refusal, or how the last ride
    /// ended. Cleared by the next keypress that does anything.
    pub notice: Option<String>,
    /// The daemon endpoint is gone; retain the cached session list for context.
    daemon_gone: Option<String>,
    consecutive_transport_failures: u8,
    /// The "*sessions*" buffer's rendered rows (`script/presentation/session_list.lua`'s
    /// `remuda._refresh_sessions_buffer`).  Lua owns its presentation; Rust
    /// only adds the per-viewer cursor and maps rows back to sessions.
    sessions_text: Vec<String>,
    /// Rows per session, supplied by the Lua sessions-buffer contract.
    session_rows: usize,
    /// Visible preview rows, refreshed from the terminal dimensions each frame.
    preview_rows: u16,
    /// Set while the shown node has not answered lately; its screen may be old.
    node_stale: Option<Duration>,
    attention: attention::Attention,
    attention_peer: Option<String>,
    /// Line composer (`m`): keys edit a local draft, never the pty, and Enter
    /// sends one InputLine batch written under the session input lock, so
    /// injected text (a Butler notice) cannot land inside a half-typed line.
    composer: LineComposer,
    /// `(name, instance_id)` the composer writes to; `None` = raw keys.
    compose_target: Option<(String, String)>,
    /// Read-only pending permissions overlay; `None` when closed.
    permissions: Option<Overlay>,
    permissions_loading: bool,
    permissions_error: Option<String>,
    permissions_rx: Option<mpsc::Receiver<Scan>>,
    /// Set when the overlay closes, so a scan in flight stops early instead of
    /// asking every remaining binding for a list nobody will read.
    permissions_cancel: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Copy, Default)]
struct ScrollState {
    offset: usize,
    history_rows: usize,
    history_total: usize,
    /// Total corresponding to `offset`; can lag `history_total` when output
    /// keeps arriving through the bounded capture retries.
    anchor_total: usize,
    scroll_direction: i8,
    recent_up_output: usize,
}

impl Ui {
    pub fn new(sessions: Vec<SessionSummary>, shell: &str, notice: Option<String>) -> Self {
        Self {
            node_header: false,
            node_header_label: "This device",
            node_selected: false,
            node_status: crate::daemon::status::Status::default(),
            cluster_browser: false,
            modes: Default::default(),
            inbox_available: false,
            session_open_policy: crate::workspace::presentation_policy::Policy::from_variable(
                "REMUDA_TUI_SESSION_OPEN_LUA",
            ),
            sessions: CatalogSnapshot::new(sessions),
            catalog_refresh: RefreshLane::default(),
            selected: 0,
            list_first_visible: None,
            pan: 0,
            list_width: None,
            list_visible: true,
            keymap: crate::terminal::keybindings::Snapshot::default(),
            dragging_divider: false,
            selecting_text: false,
            text_selection: None,
            last_resized: None,
            yank: String::new(),
            scrollback: HashMap::new(),
            // An empty herd asks rather than acting: it says what to press and
            // waits. It must never spawn a shell on its own — that silent spawn
            // is half of the incident `docs/steps/012` is named after.
            mode: Mode::Browse,
            confirmation_target: None,
            focus: Focus::List,
            visual: false,
            visual_cursor: TextPoint { row: 0, col: 0 },
            visual_g_pending: false,
            visual_screen: Vec::new(),
            visual_wrapped: Vec::new(),
            preview_width: 80,
            preview_cursor: Cursor {
                row: 0,
                col: 0,
                visible: false,
            },
            shell: shell.to_string(),
            notice,
            daemon_gone: None,
            consecutive_transport_failures: 0,
            sessions_text: Vec::new(),
            session_rows: 1,
            preview_rows: 1,
            node_stale: None,
            composer: Default::default(),
            compose_target: None,
            attention: attention::Attention::default(),
            attention_peer: None,
            permissions: None,
            permissions_loading: false,
            permissions_error: None,
            permissions_rx: None,
            permissions_cancel: None,
        }
    }

    /// The session the composer is open on, if it has focus.
    pub fn composing(&self) -> Option<&str> {
        match (&self.compose_target, self.focus) {
            (Some((name, _)), Focus::Session) => Some(name),
            _ => None,
        }
    }

    pub fn compose_text(&self) -> &str {
        self.composer.text()
    }

    /// Insert pasted text into the open composer; false when it is not open.
    pub fn compose_paste(&mut self, text: &str) -> bool {
        if self.composing().is_none() {
            return false;
        }
        self.composer.insert_text(text);
        true
    }

    fn open_composer(&mut self) -> Action {
        let Some(session) = self.selected() else {
            return Action::Nothing;
        };
        if self
            .sessions
            .iter()
            .filter(|row| row.name == session.name)
            .count()
            != 1
        {
            self.notice = Some("duplicate session names; action refused".into());
            return Action::Nothing;
        }
        if !session.alive {
            self.notice = Some(format!("{} has exited; nothing to send to", session.name));
            return Action::Nothing;
        }
        let Some(instance_id) = session.instance_id.clone() else {
            self.notice = Some(format!("{}: session identity is missing", session.name));
            return Action::Nothing;
        };
        let name = session.name.clone();
        self.composer
            .set_history_target(&format!("{name}\0{instance_id}"));
        self.compose_target = Some((name, instance_id));
        if let Some(target) = self.current_session_target() {
            self.modes.remember(&target, false);
        }
        self.notice = None;
        self.focus = Focus::Session;
        Action::Nothing
    }

    fn compose_key(&mut self, key: KeyEvent) -> Action {
        let Some((name, instance_id)) = self.compose_target.clone() else {
            return Action::Nothing;
        };
        match self.composer.handle_key(key, &self.keymap) {
            ComposerAction::Detach => {
                self.focus = Focus::List;
                Action::Nothing
            }
            ComposerAction::Submit(bytes) => {
                if matches!(
                    self.session_state(&name, Some(&instance_id)),
                    SelectedSession::Current(_)
                ) {
                    Action::SendLine {
                        name,
                        instance_id,
                        bytes,
                    }
                } else {
                    self.notice = Some("session unavailable or changed; draft retained".into());
                    Action::Nothing
                }
            }
            ComposerAction::None | ComposerAction::Cleared => Action::Nothing,
        }
    }

    /// Inject one effective map; dispatch and help always share this snapshot.
    pub fn set_keymap(&mut self, keymap: crate::terminal::keybindings::Snapshot) {
        self.keymap = keymap;
    }

    pub fn selected(&self) -> Option<&SessionSummary> {
        (!self.node_selected)
            .then(|| self.sessions.get(self.selected))
            .flatten()
    }

    /// Keep the cursor on a real row after the herd changes underneath it.
    pub fn clamp(&mut self) {
        let selected = self.selected;
        if self.selected >= self.sessions.len() {
            self.selected = self.sessions.len().saturating_sub(1);
        }
        if self.selected != selected {
            self.track_list_selection();
        }
    }

    fn track_list_selection(&mut self) {
        let Some(first) = self.list_first_visible else {
            return;
        };
        let visible = (self.preview_rows.saturating_sub(self.node_header_rows()) as usize
            / self.session_rows)
            .max(1);
        let max_first = self.sessions.len().saturating_sub(visible);
        let mut first = first.min(max_first);
        if self.selected < first {
            first = self.selected;
        } else if self.selected >= first.saturating_add(visible) {
            first = self.selected.saturating_sub(visible - 1);
        }
        self.list_first_visible = Some(first.min(max_first));
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        // Defence in depth for the modal list: whatever still holds focus, a
        // key pressed while the overlay is open belongs to the overlay, never
        // to a session's pty.
        if self.permissions_open() {
            return self.permissions_key(key);
        }
        let selected = self.selected;
        // Whatever left focus on the list, step from the viewport that is drawn.
        if self.focus == Focus::List && self.list_first_visible.is_some() {
            self.list_first_visible = Some(list_viewport(self, self.preview_rows));
        }
        let action = if self.focus == Focus::Session && self.compose_target.is_some() {
            self.compose_key(key)
        } else if self.focus == Focus::Session {
            self.session_key(key)
        } else {
            match self.mode.clone() {
                Mode::Prompt(buffer) => self.prompt_key(key, buffer),
                Mode::Confirm(name) => self.confirm_key(key, name),
                Mode::Browse if self.cluster_entry_key(key) => Action::BrowseCluster,
                Mode::Browse => self.browse_key(key),
            }
        };
        if self.selected != selected {
            self.track_list_selection();
        }
        action
    }

    fn overview_available(&self) -> bool {
        self.inbox_available
            && self.focus == Focus::List
            && self.mode == Mode::Browse
            && self.daemon_gone.is_none()
            && !self.visual
            && !self.permissions_open()
            && self
                .keymap
                .resolve(
                    crate::terminal::keybindings::LIST_CONTEXT,
                    KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE),
                )
                .is_none()
    }

    fn cluster_entry_key(&self, key: KeyEvent) -> bool {
        self.cluster_browser
            && !self.visual
            && key.modifiers.is_empty()
            && match key.code {
                KeyCode::F(6) => true,
                KeyCode::Enter => self.node_selected,
                KeyCode::Char('c') => self
                    .keymap
                    .resolve(crate::terminal::keybindings::LIST_CONTEXT, key)
                    .is_none(),
                _ => false,
            }
    }

    /// A press in the list column switches to that row's session, even if
    /// another one already has focus. A press in the session pane forwards
    /// as a real click to the child instead. See docs/steps/030.
    pub fn on_mouse(&mut self, event: MouseEvent, cols: u16, rows: u16) -> Action {
        // The permissions overlay is modal and read-only: a click must not
        // move keyboard focus to a session behind it, or the next keystroke
        // would be typed into that session's pty unseen.
        if self.permissions_open() {
            return Action::Nothing;
        }
        if self.daemon_gone.is_some() {
            return Action::Nothing;
        }
        if self.mode != Mode::Browse {
            return Action::Nothing;
        }
        let (list_w, preview_w) = ui_layout(self, cols);
        let body = rows.saturating_sub(1);
        // crossterm's column/row are 0-based; frame rows are 1-based, so both
        // get +1 before comparing.
        let col = event.column + 1;
        let row = event.row + 1;

        if self.dragging_divider {
            match event.kind {
                MouseEventKind::Drag(MouseButton::Left) => self.set_list_width(col, cols),
                MouseEventKind::Up(MouseButton::Left) => self.dragging_divider = false,
                _ => {}
            }
            return Action::Nothing;
        }

        let preview_offset = if self.list_visible { list_w + 1 } else { 0 };
        if self.list_visible && col <= list_w {
            match event.kind {
                MouseEventKind::ScrollUp => self.scroll_list(-1, body),
                MouseEventKind::ScrollDown => self.scroll_list(1, body),
                _ => {}
            }
            if matches!(
                event.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) {
                return Action::Nothing;
            }
        }
        if matches!(event.kind, MouseEventKind::ScrollUp)
            && event.modifiers.contains(KeyModifiers::SHIFT)
            && col > preview_offset
        {
            return self.wheel_session(
                "wheel-up",
                row.saturating_sub(1),
                col - preview_offset,
                body,
            );
        }
        if matches!(event.kind, MouseEventKind::ScrollDown)
            && event.modifiers.contains(KeyModifiers::SHIFT)
            && col > preview_offset
        {
            return self.wheel_session(
                "wheel-down",
                row.saturating_sub(1),
                col - preview_offset,
                body,
            );
        }
        if matches!(event.kind, MouseEventKind::ScrollUp) && col > preview_offset {
            if self.focus == Focus::Session {
                return self.wheel_session(
                    "wheel-up",
                    row.saturating_sub(1),
                    col - preview_offset,
                    body,
                );
            }
            return Action::Scroll(3);
        }
        if matches!(event.kind, MouseEventKind::ScrollDown) && col > preview_offset {
            if self.focus == Focus::Session {
                return self.wheel_session(
                    "wheel-down",
                    row.saturating_sub(1),
                    col - preview_offset,
                    body,
                );
            }
            return Action::Scroll(-3);
        }

        if self.list_visible && col <= list_w {
            return self.click_list_row(event.kind, row, body);
        }
        // `col == list_w + 1` is the divider itself — between the two panes,
        // part of neither. Anything past it is the session pane.
        if self.list_visible && col == list_w + 1 {
            if let MouseEventKind::Down(MouseButton::Left) = event.kind {
                self.dragging_divider = true;
            }
            return Action::Nothing;
        }
        if (self.visual || event.modifiers.contains(KeyModifiers::SHIFT))
            && matches!(
                event.kind,
                MouseEventKind::Down(MouseButton::Left)
                    | MouseEventKind::Drag(MouseButton::Left)
                    | MouseEventKind::Up(MouseButton::Left)
            )
        {
            return self.select_session_text(event.kind, row, col - preview_offset, body);
        }
        self.click_session_pane(event.kind, row, col - preview_offset, body, preview_w)
    }

    fn node_status_visible(&self) -> bool {
        self.node_selected || (self.node_header && self.sessions.is_empty())
    }

    fn node_header_rows(&self) -> u16 {
        u16::from(self.node_header)
    }

    fn scroll_list(&mut self, delta: isize, body: u16) {
        let visible =
            (body.saturating_sub(self.node_header_rows()) as usize / self.session_rows).max(1);
        let max_first = self.sessions.len().saturating_sub(visible);
        let first = list_viewport(self, body);
        let first = first.saturating_add_signed(delta).min(max_first);
        self.list_first_visible = Some(first);
        // A focused session owns the selection; only the viewport moves.
        if self.focus == Focus::Session {
            return;
        }

        let before = self.selected;
        if self.selected < first {
            self.selected = first;
        } else if self.selected >= first.saturating_add(visible) {
            self.selected = first
                .saturating_add(visible - 1)
                .min(self.sessions.len().saturating_sub(1));
        }
        if self.selected != before {
            self.pan = 0;
        }
    }

    fn select_session_text(
        &mut self,
        kind: MouseEventKind,
        pane_row: u16,
        pane_col: u16,
        body: u16,
    ) -> Action {
        let Some(session) = self.selected() else {
            return Action::Nothing;
        };
        let session_name = session.name.clone();
        if pane_row < 1 || pane_row > body || pane_col < 1 {
            return Action::Nothing;
        }
        let point = TextPoint {
            row: (session.size.rows() as usize).saturating_sub(body as usize) + pane_row as usize
                - 1,
            col: cell_index_at_display_col(
                self.visual_screen
                    .get(
                        (session.size.rows() as usize).saturating_sub(body as usize)
                            + pane_row as usize
                            - 1,
                    )
                    .map_or(&[], Vec::as_slice),
                usize::from(self.pan) + pane_col as usize - 1,
            ),
        };
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.selecting_text = true;
                self.text_selection = Some(TextSelection {
                    session: session_name,
                    start: point,
                    end: point,
                });
            }
            MouseEventKind::Drag(MouseButton::Left) if self.selecting_text => {
                if let Some(selection) = &mut self.text_selection {
                    selection.end = point;
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.selecting_text => {
                self.selecting_text = false;
                if let Some(selection) = &mut self.text_selection {
                    selection.end = point;
                }
            }
            _ => {}
        }
        Action::Nothing
    }

    fn click_list_row(&mut self, kind: MouseEventKind, row: u16, body: u16) -> Action {
        if !matches!(kind, MouseEventKind::Down(MouseButton::Left)) {
            return Action::Nothing;
        }
        let header = self.node_header_rows();
        if header == 1 && row == 1 {
            self.select_node_header();
            return Action::Nothing;
        }
        if row <= header || row > body {
            return Action::Nothing;
        }
        let viewport = list_viewport(self, body);
        let index = ((row - header - 1) as usize / self.session_rows) + viewport;
        if index >= self.sessions.len() {
            return Action::Nothing;
        }
        self.list_first_visible = Some(viewport);
        self.selected = index;
        self.node_selected = false;
        self.pan = 0;
        self.focus_session()
    }

    /// A left click on the session pane, forwarded as a real SGR mouse
    /// report in the child's own pty-cell coordinates — same encoder the
    /// Lua `click` verb uses. `pane_row`/`pane_col` are 1-based, pane-local.
    fn click_session_pane(
        &mut self,
        kind: MouseEventKind,
        pane_row: u16,
        pane_col: u16,
        body: u16,
        preview_w: u16,
    ) -> Action {
        if self.focus != Focus::Session {
            return Action::Nothing;
        }
        if !matches!(kind, MouseEventKind::Down(MouseButton::Left)) {
            return Action::Nothing;
        }
        if pane_row < 1 || pane_row > body || pane_col < 1 || pane_col > preview_w {
            return Action::Nothing;
        }
        let Some(session) = self.selected() else {
            return Action::Nothing;
        };
        // Click coordinates follow the same content anchor as the visible crop.
        let row_offset = if self.visual_screen.is_empty() {
            (session.size.rows() as usize).saturating_sub(body as usize)
        } else {
            ui_preview_row_offset(self, body)
        };
        let child_row = row_offset + pane_row as usize;
        let child_col = self.pan as usize + pane_col as usize;
        // Only reachable if the outer terminal grew taller/the pan scrolled
        // further than this session's pty extends.
        if child_row > session.size.rows() as usize || child_col > session.size.cols() as usize {
            return Action::Nothing;
        }
        match remuda_core::terminal::keys::mouse("left", child_col as u16, child_row as u16) {
            Some(bytes) => Action::Type(bytes),
            None => Action::Nothing,
        }
    }

    fn wheel_session(&self, button: &str, pane_row: u16, pane_col: u16, body: u16) -> Action {
        if self.focus != Focus::Session || pane_row < 1 || pane_row > body || pane_col == 0 {
            return Action::Nothing;
        }
        let Some(session) = self.selected() else {
            return Action::Nothing;
        };
        if !session.mouse_tracking {
            return match button {
                "wheel-up" => Action::Scroll(3),
                "wheel-down" => Action::Scroll(-3),
                _ => Action::Nothing,
            };
        }
        let row_offset = if self.visual_screen.is_empty() {
            (session.size.rows() as usize).saturating_sub(body as usize)
        } else {
            ui_preview_row_offset(self, body)
        };
        let child_row = row_offset + pane_row as usize;
        let child_col = self.pan as usize + pane_col as usize;
        remuda_core::terminal::keys::mouse(button, child_col as u16, child_row as u16)
            .map_or(Action::Nothing, Action::Type)
    }

    /// Everything reaches the pty except the one key that comes back. Checked
    /// first and unconditionally, so no remuda command can be typed by accident
    /// into a shell — the whole reason focus exists rather than modeless keys.
    fn session_key(&mut self, key: KeyEvent) -> Action {
        if let Some(name) = self.selected().map(|session| session.name.clone()) {
            self.scrollback.entry(name).or_default().offset = 0;
        }
        if is_detach(key) {
            self.focus = Focus::List;
            self.notice = None;
            return Action::Nothing;
        }
        let bytes = to_bytes(key);
        bytes.map_or(Action::Nothing, Action::Type)
    }

    /// Follow the session the keyboard is talking to by NAME, and hand the
    /// keyboard back when it is gone. Rows move under the cursor when the herd
    /// changes, and focus landing on a neighbour would type into the wrong pty.
    pub fn follow_focus(&mut self, name: Option<&str>) {
        let Some(name) = name else { return };
        match self.sessions.iter().position(|s| s.name == name && s.alive) {
            Some(at) => {
                if self.selected != at {
                    self.selected = at;
                    self.track_list_selection();
                }
            }
            // With sessions closing themselves on exit, this is how a ride
            // ordinarily ends: you type `exit`, and you are on the list.
            None => self.focus = Focus::List,
        }
    }

    /// List commands bound in Lua rather than hard-coded in `browse_key`.
    fn list_binding(&mut self, key: KeyEvent) -> Option<Action> {
        if self.toggle_list_key(key) {
            return Some(Action::Nothing);
        }
        if self
            .keymap
            .resolve(crate::terminal::keybindings::LIST_CONTEXT, key)
            == Some(crate::terminal::keybindings::PERMISSIONS)
        {
            self.toggle_permissions();
            return Some(Action::Nothing);
        }
        (self
            .keymap
            .resolve(crate::terminal::keybindings::LIST_CONTEXT, key)
            == Some(crate::terminal::keybindings::COMPOSE))
        .then(|| self.open_composer())
    }

    fn permissions_open(&self) -> bool {
        self.permissions.is_some() || self.permissions_loading || self.permissions_error.is_some()
    }

    /// Close the overlay and stop any scan still running for it.
    fn close_permissions(&mut self) {
        if let Some(cancel) = self.permissions_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.permissions = None;
        self.permissions_loading = false;
        self.permissions_error = None;
        self.permissions_rx = None;
    }

    /// Toggle the read-only list. Opening starts one background scan; the
    /// overlay never sends a decision.
    fn toggle_permissions(&mut self) {
        if self.permissions_open() {
            self.close_permissions();
            return;
        }
        self.refresh_permissions();
    }

    fn refresh_permissions(&mut self) {
        if self.permissions_rx.is_some() {
            return;
        }
        self.permissions_loading = true;
        self.permissions_error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.permissions_cancel = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();
        self.permissions_rx = Some(rx);
        std::thread::spawn(move || {
            let scan = crate::agent::opencode::permissions::default_root()
                .map(|root| {
                    crate::agent::opencode::permissions::scan_cancellable(
                        &root,
                        Some(cancel.as_ref()),
                    )
                })
                .unwrap_or_else(|| {
                    crate::agent::opencode::permissions::scan(Path::new("/nonexistent/bindings"))
                });
            let _ = tx.send(scan);
        });
    }

    /// Receive one finished scan. Returns true when the frame changed.
    fn poll_permissions(&mut self) -> bool {
        let result = self.permissions_rx.as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(scan)) => {
                self.permissions = Some(Overlay::new(scan));
                self.permissions_loading = false;
                self.permissions_rx = None;
                self.permissions_cancel = None;
                true
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.permissions_loading = false;
                self.permissions_error = Some("permission scan stopped".into());
                self.permissions_rx = None;
                self.permissions_cancel = None;
                true
            }
            _ => false,
        }
    }

    fn permissions_key(&mut self, key: KeyEvent) -> Action {
        // The overlay takes every key, so the one global escape hatch has to
        // be honoured here too: a modal list must never trap the terminal.
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            return Action::Quit;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_permissions(),
            KeyCode::Char('r') => self.refresh_permissions(),
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(overlay) = self.permissions.as_mut() {
                    overlay.move_selection(1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(overlay) = self.permissions.as_mut() {
                    overlay.move_selection(-1);
                }
            }
            KeyCode::PageDown => {
                if let Some(overlay) = self.permissions.as_mut() {
                    overlay.move_selection(10);
                }
            }
            KeyCode::PageUp => {
                if let Some(overlay) = self.permissions.as_mut() {
                    overlay.move_selection(-10);
                }
            }
            _ => {}
        }
        Action::Nothing
    }

    fn toggle_list_key(&mut self, key: KeyEvent) -> bool {
        if self
            .keymap
            .resolve(crate::terminal::keybindings::LIST_CONTEXT, key)
            != Some(crate::terminal::keybindings::TOGGLE_LIST)
        {
            return false;
        }
        self.list_visible = !self.list_visible;
        true
    }

    fn select_node_header(&mut self) {
        self.focus = Focus::List;
        self.node_selected = true;
        self.visual = false;
        self.selecting_text = false;
        self.text_selection = None;
        self.compose_target = None;
        self.pan = 0;
    }

    fn browse_key(&mut self, key: KeyEvent) -> Action {
        // The modal permissions list is handled in `on_key`; this map only
        // runs while the list is free to act.
        if self.daemon_gone.is_some() {
            return match key.code {
                KeyCode::Char('r') | KeyCode::Char('R') => Action::Restart,
                KeyCode::Char('q') | KeyCode::Char('Q') => Action::Quit,
                _ => Action::Nothing,
            };
        }
        if self.visual {
            return self.visual_key(key);
        }
        if let Some(action) = self.list_binding(key) {
            return action;
        }
        if self.inbox_available && key.code == KeyCode::F(7) && key.modifiers.is_empty() {
            return self.conversation_action();
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => Action::Quit,
            KeyCode::Char('q') => Action::Quit,
            KeyCode::Up | KeyCode::Char('k') => {
                if self.node_header && (self.node_selected || self.selected == 0) {
                    self.select_node_header();
                    return Action::Nothing;
                }
                self.selected = self.selected.saturating_sub(1);
                self.pan = 0;
                Action::Nothing
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.node_selected && !self.sessions.is_empty() {
                    self.node_selected = false;
                    self.selected = 0;
                    self.track_list_selection();
                    return Action::Nothing;
                }
                if self.selected + 1 < self.sessions.len() {
                    self.selected += 1;
                }
                self.pan = 0;
                Action::Nothing
            }
            KeyCode::PageUp => Action::Scroll(self.preview_page_delta()),
            KeyCode::PageDown => Action::Scroll(-self.preview_page_delta()),
            KeyCode::End => Action::Scroll(i16::MIN),
            KeyCode::Char('h') => {
                self.list_width = None;
                Action::Nothing
            }
            KeyCode::Char('n') => {
                self.mode = Mode::Prompt(self.shell.clone());
                self.notice = None;
                Action::Nothing
            }
            KeyCode::Char('x') => self.kill_selected(),
            KeyCode::Char('y') => self.copy_action(),
            KeyCode::Char('v') if !self.node_selected => {
                self.visual = true;
                self.selecting_text = false;
                self.text_selection = None;
                self.visual_cursor = TextPoint {
                    row: self.preview_cursor.row as usize,
                    col: cell_index_at_display_col(
                        self.visual_screen
                            .get(self.preview_cursor.row as usize)
                            .map_or(&[], Vec::as_slice),
                        self.preview_cursor.col as usize,
                    ),
                };
                Action::Nothing
            }
            KeyCode::Char('p') => Action::Paste,
            KeyCode::Enter if key.modifiers.is_empty() => self.open_browse_session(),
            KeyCode::Enter | KeyCode::Char('i') => self.focus_session(),
            _ => Action::Nothing,
        }
    }

    /// Visual mode's keys, split out so neither this map nor `browse_key`
    /// grows past the unit-shape limits CI enforces.
    fn visual_key(&mut self, key: KeyEvent) -> Action {
        if self.visual_g_pending {
            self.visual_g_pending = false;
            if key.code == KeyCode::Char('g') {
                self.move_visual_to(TextPoint { row: 0, col: 0 });
                return Action::Nothing;
            }
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.leave_visual(),
            // Yank and leave in one key; with no anchor there is nothing
            // to copy, so it only leaves (tmux's copy-selection-and-cancel).
            KeyCode::Char('y') => {
                let anchored = self.anchored();
                self.visual = false;
                self.selecting_text = false;
                if anchored {
                    return self.copy_action();
                }
                self.text_selection = None;
            }
            KeyCode::Char('v') if self.anchored() => self.text_selection = None,
            KeyCode::Char('v') | KeyCode::Char(' ') => self.anchor_visual(),
            KeyCode::Char('h') | KeyCode::Left => self.move_visual(-1, 0),
            KeyCode::Char('j') | KeyCode::Down => self.move_visual(0, 1),
            KeyCode::Char('k') | KeyCode::Up => self.move_visual(0, -1),
            KeyCode::Char('l') | KeyCode::Right => self.move_visual(1, 0),
            KeyCode::Char('0') => self.move_visual_to(TextPoint {
                row: self.visual_line_start_row(self.visual_cursor.row),
                col: 0,
            }),
            KeyCode::Char('$') => self.visual_line_end(),
            KeyCode::Char('^') => self.visual_first_nonblank(),
            KeyCode::Char('w') => self.visual_word_forward(),
            KeyCode::Char('b') => self.visual_word_backward(),
            KeyCode::Char('e') => self.visual_word_end(),
            KeyCode::Char('g') => self.visual_g_pending = true,
            KeyCode::Char('G') => self.visual_bottom(),
            _ => {}
        }
        Action::Nothing
    }

    fn copy_action(&self) -> Action {
        let Some(name) = self.selected().map(|s| s.name.clone()) else {
            return Action::Nothing;
        };
        if self
            .text_selection
            .as_ref()
            .is_some_and(|selection| selection.session == name)
        {
            Action::CopySelection(name)
        } else {
            Action::Copy(name)
        }
    }

    fn preview_page_delta(&self) -> i16 {
        self.preview_rows
            .saturating_sub(1)
            .max(1)
            .min(i16::MAX as u16) as i16
    }

    fn leave_visual(&mut self) {
        self.visual = false;
        self.selecting_text = false;
        self.text_selection = None;
    }

    /// A selection on the shown session exists (anchored by `v`/Space or a drag).
    fn anchored(&self) -> bool {
        let shown = self.selected().map(|s| s.name.as_str());
        self.text_selection
            .as_ref()
            .is_some_and(|selection| Some(selection.session.as_str()) == shown)
    }

    /// Anchor at the cursor — again from the cursor if already anchored, as
    /// tmux's begin-selection does on Space.
    fn anchor_visual(&mut self) {
        if let Some(name) = self.selected().map(|s| s.name.clone()) {
            self.text_selection = Some(TextSelection {
                session: name,
                start: self.visual_cursor,
                end: self.visual_cursor,
            });
        }
    }

    fn move_visual(&mut self, dc: i32, dr: i32) {
        let Some(size) = self.selected().map(|s| s.size) else {
            return;
        };
        let max_row = (size.rows() as usize).saturating_sub(1);
        self.visual_cursor.row = self
            .visual_cursor
            .row
            .saturating_add_signed(dr as isize)
            .min(max_row);
        let max_col = self
            .visual_screen
            .get(self.visual_cursor.row)
            .map_or((size.cols() as usize).saturating_sub(1), |row| {
                row.len().saturating_sub(1)
            });
        self.visual_cursor.col = self
            .visual_cursor
            .col
            .saturating_add_signed(dc as isize)
            .min(max_col);
        self.move_visual_to(self.visual_cursor);
    }

    fn move_visual_to(&mut self, point: TextPoint) {
        let Some(size) = self.selected().map(|s| s.size) else {
            return;
        };
        self.visual_cursor.row = point.row.min((size.rows() as usize).saturating_sub(1));
        let max_col = self
            .visual_screen
            .get(self.visual_cursor.row)
            .map_or((size.cols() as usize).saturating_sub(1), |row| {
                row.len().saturating_sub(1)
            });
        self.visual_cursor.col = point.col.min(max_col);
        self.keep_visual_cursor_visible();
        self.extend_visual(self.visual_cursor);
    }

    fn keep_visual_cursor_visible(&mut self) {
        let Some(row) = self.visual_screen.get(self.visual_cursor.row) else {
            return;
        };
        let col = display_col_for_cell_index(row, self.visual_cursor.col);
        let cursor_width = row
            .get(self.visual_cursor.col)
            .map(|cell| usize::from(cell.width()).max(1))
            .unwrap_or(1);
        let cursor_end = col.saturating_add(cursor_width);
        let total_width: usize = row.iter().map(|cell| usize::from(cell.width())).sum();
        let width = usize::from(self.preview_width.max(1));
        let pan = usize::from(self.pan);
        if col < pan {
            self.pan = col as u16;
        } else {
            let cropped = total_width > pan + width;
            let visible_width = width.saturating_sub(usize::from(cropped));
            if visible_width > 0 && cursor_end > pan + visible_width {
                let mut next_pan = cursor_end
                    .saturating_sub(visible_width)
                    .min(u16::MAX as usize);
                let right_edge = total_width.saturating_sub(width);
                if col >= right_edge {
                    next_pan = next_pan.max(right_edge);
                }
                self.pan = next_pan.min(u16::MAX as usize) as u16;
            }
        }
    }

    fn extend_visual(&mut self, cursor: TextPoint) {
        if let Some(selection) = &mut self.text_selection {
            selection.end = cursor;
        }
    }

    fn visual_line_start_row(&self, row: usize) -> usize {
        let mut start = row.min(self.visual_screen.len().saturating_sub(1));
        while start > 0 && self.visual_wrapped.get(start - 1).copied().unwrap_or(false) {
            start -= 1;
        }
        start
    }

    fn visual_line_end_row(&self, row: usize) -> usize {
        let mut end = row.min(self.visual_screen.len().saturating_sub(1));
        while self.visual_wrapped.get(end).copied().unwrap_or(false)
            && end + 1 < self.visual_screen.len()
        {
            end += 1;
        }
        end
    }

    fn visual_line_end(&mut self) {
        let row = self.visual_line_end_row(self.visual_cursor.row);
        let col = self.visual_screen.get(row).map_or(0, |cells| {
            cells
                .iter()
                .rposition(|cell| cell.width() > 0 && !cell.text.chars().all(char::is_whitespace))
                .unwrap_or(0)
        });
        self.move_visual_to(TextPoint { row, col });
    }

    fn visual_first_nonblank(&mut self) {
        let start = self.visual_line_start_row(self.visual_cursor.row);
        let end = self.visual_line_end_row(self.visual_cursor.row);
        let target = (start..=end).find_map(|row| {
            self.visual_screen.get(row).and_then(|cells| {
                cells
                    .iter()
                    .position(|cell| {
                        cell.width() > 0 && !cell.text.chars().all(char::is_whitespace)
                    })
                    .map(|col| TextPoint { row, col })
            })
        });
        let point = target.unwrap_or(TextPoint { row: start, col: 0 });
        self.move_visual_to(TextPoint {
            row: point.row,
            col: point.col,
        });
    }

    fn visual_words(&self) -> Vec<(TextPoint, WordClass)> {
        let mut words = Vec::new();
        let start = self.visual_line_start_row(self.visual_cursor.row);
        let end = self.visual_line_end_row(self.visual_cursor.row);
        for row in start..=end {
            if let Some(cells) = self.visual_screen.get(row) {
                for (col, cell) in cells.iter().enumerate() {
                    let class = cell.text.chars().next().map_or(WordClass::Blank, |ch| {
                        if ch.is_whitespace() {
                            WordClass::Blank
                        } else if ch.is_alphanumeric() || ch == '_' {
                            WordClass::Keyword
                        } else {
                            WordClass::Punctuation
                        }
                    });
                    words.push((TextPoint { row, col }, class));
                }
            }
        }
        words
    }

    fn visual_word_forward(&mut self) {
        let words = self.visual_words();
        let current = words.iter().rposition(|(at, _)| *at <= self.visual_cursor);
        let mut next = current.unwrap_or(0);
        if let Some(index) = current.filter(|index| words[*index].1 != WordClass::Blank) {
            let class = words[index].1;
            while next < words.len() && words[next].1 == class {
                next += 1;
            }
        }
        while next < words.len() && words[next].1 == WordClass::Blank {
            next += 1;
        }
        let target = words
            .get(next)
            .filter(|(_, class)| *class != WordClass::Blank)
            .map(|(at, _)| *at)
            .or_else(|| {
                words
                    .iter()
                    .rfind(|(_, class)| *class != WordClass::Blank)
                    .map(|(at, _)| *at)
            });
        if let Some(target) = target {
            self.move_visual_to(target);
        }
    }

    fn visual_word_backward(&mut self) {
        let words = self.visual_words();
        let Some(mut index) = words.iter().rposition(|(at, _)| *at < self.visual_cursor) else {
            if let Some((at, _)) = words.iter().find(|(_, class)| *class != WordClass::Blank) {
                self.move_visual_to(*at);
            }
            return;
        };
        while index > 0 && words[index].1 == WordClass::Blank {
            index -= 1;
        }
        let class = words[index].1;
        while index > 0 && words[index - 1].1 == class {
            index -= 1;
        }
        self.move_visual_to(words[index].0);
    }

    fn visual_word_end(&mut self) {
        let words = self.visual_words();
        let here = self.visual_cursor;
        let current = words.iter().rposition(|(at, _)| *at <= here);
        let mut start = current.unwrap_or(0);
        if let Some(index) = current.filter(|index| words[*index].1 != WordClass::Blank) {
            let class = words[index].1;
            let end = (index..words.len())
                .take_while(|i| words[*i].1 == class)
                .last()
                .unwrap_or(index);
            if words[end].0 > here {
                self.move_visual_to(words[end].0);
                return;
            }
            start = end + 1;
        }
        while start < words.len() && words[start].1 == WordClass::Blank {
            start += 1;
        }
        if start < words.len() {
            let class = words[start].1;
            let end = (start..words.len())
                .take_while(|i| words[*i].1 == class)
                .last()
                .unwrap_or(start);
            self.move_visual_to(words[end].0);
        }
    }

    fn visual_bottom(&mut self) {
        let row = self.visual_screen.len().saturating_sub(1);
        self.move_visual_to(TextPoint {
            row,
            col: self.visual_cursor.col,
        });
    }

    /// Refuse before focus moves, not after: an occupied or dead session cannot
    /// be typed into, and finding that out with the keyboard already elsewhere
    /// is the shape of confusion this design keeps deleting.
    fn focus_session(&mut self) -> Action {
        let Some(session) = self.selected() else {
            return Action::Nothing;
        };
        if self
            .sessions
            .iter()
            .filter(|row| row.name == session.name)
            .count()
            != 1
        {
            self.notice = Some("duplicate session names; action refused".into());
            return Action::Nothing;
        }
        if session.attached {
            self.notice = Some(format!("{} is attached by someone else", session.name));
            return Action::Nothing;
        }
        if !session.alive {
            self.notice = Some(format!(
                "{} has exited — its last screen is here; x clears it",
                session.name
            ));
            return Action::Nothing;
        }
        let name = session.name.clone();
        if let Some(target) = self.current_session_target() {
            self.modes.remember(&target, false);
        }
        self.notice = None;
        self.focus = Focus::Session;
        self.compose_target = None;
        self.composer.set_history_target("");
        Action::Focus(name)
    }

    fn kill_selected(&mut self) -> Action {
        let Some((name, instance, alive)) = self
            .selected()
            .map(|s| (s.name.clone(), s.instance_id.clone(), s.alive))
        else {
            return Action::Nothing;
        };
        if self
            .sessions
            .iter()
            .filter(|session| session.name == name)
            .count()
            != 1
        {
            self.notice = Some("duplicate session names; action refused".into());
            return Action::Nothing;
        }
        self.notice = None;
        if alive {
            self.confirmation_target = Some((name.clone(), instance));
            self.mode = Mode::Confirm(name);
            Action::Nothing
        } else {
            Action::Kill {
                name,
                instance_id: instance,
            }
        }
    }

    fn confirm_key(&mut self, key: KeyEvent, name: String) -> Action {
        self.mode = Mode::Browse;
        let target = self.confirmation_target.take();
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if target.as_ref().is_some_and(|(target_name, instance)| {
                    target_name == &name
                        && self
                            .sessions
                            .iter()
                            .filter(|session| session.name == name)
                            .count()
                            == 1
                        && self
                            .sessions
                            .iter()
                            .any(|session| session.name == name && session.instance_id == *instance)
                }) {
                    Action::Kill {
                        name,
                        instance_id: target.and_then(|(_, instance)| instance),
                    }
                } else {
                    self.notice = Some("session changed; confirmation cancelled".into());
                    Action::Nothing
                }
            }
            _ => Action::Nothing,
        }
    }

    fn prompt_key(&mut self, key: KeyEvent, mut buffer: String) -> Action {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Browse;
                Action::Nothing
            }
            KeyCode::Enter if buffer.trim().is_empty() => {
                self.mode = Mode::Browse;
                Action::Nothing
            }
            KeyCode::Enter => {
                self.mode = Mode::Browse;
                Action::Start(buffer.trim().to_string())
            }
            KeyCode::Backspace => {
                buffer.pop();
                self.mode = Mode::Prompt(buffer);
                Action::Nothing
            }
            KeyCode::Char(c) => {
                buffer.push(c);
                self.mode = Mode::Prompt(buffer);
                Action::Nothing
            }
            _ => Action::Nothing,
        }
    }

    fn set_list_width(&mut self, width: u16, cols: u16) {
        let usable = cols.saturating_sub(1);
        let max = usable.saturating_sub(16).max(16).min(usable);
        self.list_width = Some(width.clamp(16.min(max), max));
    }
}

/// Ctrl-\, the key `remuda attach` already detaches by. ⚠ Also true of Ctrl-4:
/// a terminal sends 0x1C for both, and crossterm spells that byte `C-4`. The
/// conflation is the terminal's, and `client::attach` has always shared it.
fn is_detach(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('\\') | KeyCode::Char('4'))
}

/// List width and preview width, divider excluded. The preview claims what the
/// **widest** session needs — from the herd, not the cursor, so the divider does
/// not jump as you move — and the list takes what is left, within 16..=40.
pub fn layout(term_cols: u16, widest: u16) -> (u16, u16) {
    let usable = term_cols.saturating_sub(1);
    let list = usable.saturating_sub(widest).clamp(16, 40).min(usable);
    (list, usable - list)
}

fn ui_layout(ui: &Ui, term_cols: u16) -> (u16, u16) {
    if !ui.list_visible {
        return (0, term_cols);
    }
    let usable = term_cols.saturating_sub(1);
    let automatic = content_list_width(ui, usable);
    let max = usable.saturating_sub(16).max(16).min(usable);
    let list = ui.list_width.unwrap_or(automatic).clamp(16.min(max), max);
    (list, usable.saturating_sub(list))
}

/// Fit the automatic list pane to its longest rendered row, leaving a little
/// room at the right edge. `sessions_text` is the Lua-owned rendered content;
/// before its first refresh, session names give us a useful estimate instead.
fn content_list_width(ui: &Ui, usable: u16) -> u16 {
    let longest = ui
        .sessions_text
        .iter()
        .map(|line| visible_width(line))
        .max()
        .unwrap_or_else(|| {
            ui.sessions
                .iter()
                .map(|session| visible_width(&session.name) + 2)
                .max()
                .unwrap_or(0)
        });
    let longest = longest.max(if ui.cluster_browser {
        visible_width(ui.node_header_label) + visible_width(CLUSTER_NODE_SUFFIX)
    } else {
        0
    });
    let wanted = longest
        .saturating_add(2 + 2 * usize::from(ui.node_header_rows()))
        .min(u16::MAX as usize) as u16;
    wanted.clamp(16, 40).min(usable)
}

/// Display columns a unit of session content claims. `char`'s answer of 1
/// for everything is deliberately not correct for a wide (CJK) character —
/// see docs/steps/018 for why that's kept for now.
pub trait Cell {
    fn width(&self) -> u16;
}

impl Cell for char {
    fn width(&self) -> u16 {
        1
    }
}

/// A wide (CJK) cell claims 2 columns; its now-empty continuation claims 0.
/// `impl Cell for char` (the plain, pane-dead path) stays wrong on purpose —
/// see docs/steps/023.
impl Cell for StyledCell {
    fn width(&self) -> u16 {
        if self.wide {
            2
        } else if self.text.is_empty() {
            0
        } else {
            1
        }
    }
}

/// The display column of a wire-cell index. The protocol omits a wide
/// character's continuation, so the index is shorter than the terminal row.
fn display_col_for_cell_index(row: &[StyledCell], index: usize) -> usize {
    row.iter()
        .take(index)
        .map(|cell| usize::from(cell.width()))
        .sum()
}

/// Map a terminal display column back to the one wire cell for its glyph.
/// A column inside a wide glyph resolves to its lead cell.
fn cell_index_at_display_col(row: &[StyledCell], display_col: usize) -> usize {
    let mut col = 0usize;
    for (index, cell) in row.iter().enumerate() {
        let width = usize::from(cell.width());
        if width > 0 && display_col < col + width {
            return index;
        }
        col += width;
    }
    row.len().saturating_sub(1)
}

/// A window from a larger coordinate space onto a smaller one — today, the
/// panel's rectangle onto a session's own screen. Named per 정수님's
/// instruction; see docs/steps/018 for the quote and the cascading design.
pub struct Viewport {
    row_offset: usize,
    col_offset: u16,
    width: u16,
    height: u16,
}

fn anchored_row_offset(source_rows: usize, height: u16, bottom_row: usize) -> usize {
    let max_start = source_rows.saturating_sub(height as usize);
    bottom_row
        .min(source_rows.saturating_sub(1))
        .saturating_add(1)
        .saturating_sub(height as usize)
        .min(max_start)
}

impl Viewport {
    /// Anchor at the bottom: the source's last `height` rows are visible,
    /// the rest scrolled off above — what the preview pane has always done,
    /// since an agent's own input line sits at the bottom.
    pub fn bottom_anchored(source_rows: usize, col_offset: u16, width: u16, height: u16) -> Self {
        Self::bottom_anchored_at(
            source_rows,
            col_offset,
            width,
            height,
            source_rows.saturating_sub(1),
        )
    }

    /// Anchor the visible window so `bottom_row` is its last row when
    /// possible. Short outer terminals use the active content row here,
    /// avoiding a crop made mostly of blank rows below a top-line session.
    pub fn bottom_anchored_at(
        source_rows: usize,
        col_offset: u16,
        width: u16,
        height: u16,
        bottom_row: usize,
    ) -> Self {
        let bottom_row = bottom_row.min(source_rows.saturating_sub(1));
        Self {
            row_offset: anchored_row_offset(source_rows, height, bottom_row),
            col_offset,
            width,
            height,
        }
    }

    /// Crop `source` (session coordinates) into panel coordinates: visible
    /// rows, panned and clipped by display column via [`Cell::width`]. Each
    /// row says whether IT was cut; the caller decides how to mark that.
    pub fn crop<C: Cell + Clone>(&self, source: &[Vec<C>]) -> (Vec<(Vec<C>, bool)>, bool) {
        let start = self.row_offset.min(source.len());
        let mut any_cut = false;
        let rows = source[start..]
            .iter()
            .take(self.height as usize)
            .map(|row| {
                let (visible, cut) = self.crop_row(row);
                any_cut |= cut;
                (visible, cut)
            })
            .collect();
        (rows, any_cut)
    }

    fn crop_row<C: Cell + Clone>(&self, row: &[C]) -> (Vec<C>, bool) {
        // No `.max(1)` here on purpose: a wide cell's continuation is a real
        // zero-width entry now (docs/steps/023), and clamping it back up to 1
        // would double-count the column its own wide cell already claimed.
        let total: u32 = row.iter().map(|c| u32::from(c.width())).sum();
        let (offset, width) = (u32::from(self.col_offset), u32::from(self.width));
        let mut out = Vec::new();
        let (mut col, mut taken) = (0u32, 0u32);
        for cell in row {
            let w = u32::from(cell.width());
            if col < offset {
                col += w;
                continue;
            }
            if taken + w > width {
                break;
            }
            taken += w;
            col += w;
            out.push(cell.clone());
        }
        let cut = total > offset + width;
        (out, cut)
    }

    /// A session-space `(row, col)` cell in panel coordinates, or `None` when
    /// scrolled above the visible rows or panned past the visible columns.
    /// Column math mirrors `crop_row`'s own width-folding. See docs/steps/027.
    pub fn map_cursor<C: Cell>(
        &self,
        source: &[Vec<C>],
        row: usize,
        col: usize,
    ) -> Option<(u16, u16)> {
        if row < self.row_offset {
            return None;
        }
        let panel_row = row - self.row_offset;
        if panel_row >= self.height as usize {
            return None;
        }
        let source_row = source.get(row)?;
        // `Cursor::col` is already a terminal display column: the PTY
        // emulator indexes its grid by columns, including the continuation
        // cell of a wide character. Do not sum cell widths here. Doing so
        // counts a wide lead cell as two before the cursor has crossed its
        // continuation cell, putting the caret one column too far right for
        // CJK input. The row crop still uses `Cell::width` because it emits
        // the lead cell and omits zero-width continuation cells.
        // The clamp, though, is by the row's display width, not its cell
        // count: the wire drops each wide cell's continuation, so a row of k
        // wide glyphs arrives k cells short and a cell-count clamp pinned the
        // caret left of typed Hangul.
        let row_width: usize = source_row.iter().map(|c| usize::from(c.width())).sum();
        let target = col.min(row_width) as u32;
        let offset = u32::from(self.col_offset);
        let panel_col = target.checked_sub(offset)?;
        if panel_col >= u32::from(self.width) {
            return None;
        }
        Some((panel_row as u16, panel_col as u16))
    }
}

#[cfg(test)]
mod visual_mode_tests {
    //! Visual mode on the tmux copy-mode-vi model: `v` gives a movable
    //! cursor and no selection; `v`/Space anchors; motions extend; `y` yanks
    //! and leaves; Esc/`q` cancel; `v` while anchored clears the anchor.
    use super::{capture_styled, selected_screen_text, Action, Focus, TextPoint, Ui};
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use remuda_core::session::agent::{Cursor, StyledCell};
    use remuda_core::{SessionSummary, Size};
    use std::time::Duration;

    fn ui() -> Ui {
        let mut ui = Ui::new(
            vec![SessionSummary {
                id: String::new(),
                name: "agent".into(),
                instance_id: Some("test-agent".into()),
                output_version: Some(0),
                alive: true,
                idle: Duration::ZERO,
                output_idle: Some(Duration::ZERO),
                size: Size::new(120, 24),
                attached: false,
                human_idle: None,
                mouse_tracking: false,
                unavailable: false,
                remote_input_disabled: false,
                team: None,
                program_status: None,
                program_title: None,
                program_status_age_ms: None,
            }],
            "sh",
            None,
        );
        ui.preview_cursor = Cursor {
            row: 0,
            col: 0,
            visible: true,
        };
        ui
    }

    fn press(ui: &mut Ui, keys: &str) -> Action {
        let mut last = Action::Nothing;
        for ch in keys.chars() {
            let code = match ch {
                '\u{1b}' => KeyCode::Esc,
                c => KeyCode::Char(c),
            };
            last = ui.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        last
    }

    fn copied(ui: &Ui) -> String {
        let cells: Vec<Vec<StyledCell>> = ["hello world"]
            .iter()
            .map(|line| {
                line.chars()
                    .map(|c| StyledCell {
                        text: c.to_string(),
                        ..StyledCell::default()
                    })
                    .collect()
            })
            .collect();
        let selection = ui.text_selection.as_ref().expect("an anchored selection");
        selected_screen_text(&cells, &[false], selection)
    }

    fn screen_row(ui: &mut Ui, text: &str) {
        let mut row = Vec::new();
        for ch in text.chars() {
            let wide = ch.len_utf8() > 1 && (ch.is_alphanumeric() || !ch.is_ascii());
            row.push(StyledCell {
                text: ch.to_string(),
                wide,
                ..StyledCell::default()
            });
        }
        ui.visual_screen = vec![row; 24];
        ui.visual_wrapped = vec![false; 24];
    }

    fn at(ui: &Ui) -> TextPoint {
        ui.visual_cursor
    }

    #[test]
    fn zero_moves_to_line_start() {
        let mut ui = ui();
        screen_row(&mut ui, "0123456789");
        press(&mut ui, "v");
        press(&mut ui, "0");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 0 });
    }

    #[test]
    fn dollar_moves_to_true_end_past_pane_and_wide_cells() {
        let mut ui = ui();
        screen_row(&mut ui, &format!("ab한{}", "x".repeat(90)));
        press(&mut ui, "v$");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 92 });
    }

    #[test]
    fn caret_moves_to_first_nonblank_without_landing_inside_wide_cell() {
        let mut ui = ui();
        screen_row(&mut ui, "  한x");
        press(&mut ui, "v^");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 2 });
    }

    #[test]
    fn w_moves_to_next_word_start() {
        let mut ui = ui();
        screen_row(&mut ui, "one two! 한글 ok");
        press(&mut ui, "vw");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 4 });
    }

    #[test]
    fn w_from_inside_the_last_word_clamps_to_the_row_end() {
        let mut ui = ui();
        screen_row(&mut ui, "longword");
        press(&mut ui, "v");
        ui.visual_cursor.col = 3;
        press(&mut ui, "w");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 7 });
    }

    #[test]
    fn w_on_a_single_word_row_terminates_at_its_last_cell() {
        let mut ui = ui();
        screen_row(&mut ui, "singleword");
        press(&mut ui, "vw");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 9 });
    }

    #[test]
    fn b_moves_to_previous_word_start() {
        let mut ui = ui();
        screen_row(&mut ui, "one two three");
        press(&mut ui, "v");
        ui.visual_cursor.col = 8;
        press(&mut ui, "b");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 4 });
    }

    #[test]
    fn e_moves_to_word_end_without_splitting_wide_character() {
        let mut ui = ui();
        screen_row(&mut ui, "한글 ok");
        press(&mut ui, "ve");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 1 });
    }

    #[test]
    fn b_and_e_at_the_row_end_stay_on_the_last_word() {
        let mut ui = ui();
        screen_row(&mut ui, "one two");
        press(&mut ui, "v");
        ui.visual_cursor.col = 6;
        press(&mut ui, "b");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 4 });
        ui.visual_cursor.col = 6;
        press(&mut ui, "e");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 6 });
    }

    #[test]
    fn every_vim_motion_handles_an_empty_line() {
        for motion in ["0", "$", "^", "w", "b", "e", "gg", "G"] {
            let mut ui = ui();
            screen_row(&mut ui, "");
            press(&mut ui, "v");
            press(&mut ui, motion);
            assert_eq!(at(&ui).col, 0, "motion {motion}");
            assert_eq!(
                at(&ui).row,
                if motion == "G" { 23 } else { 0 },
                "motion {motion}"
            );
        }
    }

    #[test]
    fn visual_motion_pans_to_keep_the_cursor_visible() {
        let mut ui = ui();
        ui.preview_width = 10;
        screen_row(&mut ui, &"x".repeat(94));
        press(&mut ui, "v$");
        assert_eq!(at(&ui).col, 93);
        assert_eq!(ui.pan, 85);
        let display_col = super::display_col_for_cell_index(&ui.visual_screen[0], at(&ui).col);
        assert!(display_col < usize::from(ui.pan) + usize::from(ui.preview_width));
    }

    #[test]
    fn visual_cursor_on_wide_glyph_stays_visible_at_crop_boundary() {
        let mut ui = ui();
        ui.preview_width = 10;
        screen_row(&mut ui, &format!("{}한{}", "a".repeat(8), "b".repeat(20)));
        ui.visual_cursor = TextPoint { row: 0, col: 8 };

        ui.keep_visual_cursor_visible();

        assert_eq!(ui.pan, 1);
        let (cropped, _) = super::crop_styled(&ui.visual_screen[..1], 10, 1, ui.pan, 0);
        assert!(
            cropped[0].contains('한'),
            "cropped row was: {:?}",
            cropped[0]
        );
    }

    #[test]
    fn visual_dollar_pans_past_the_crop_marker_on_a_wide_session() {
        let mut ui = ui();
        ui.preview_width = 103;
        let mut row: Vec<_> = "x"
            .repeat(180)
            .chars()
            .map(|ch| StyledCell {
                text: ch.to_string(),
                ..StyledCell::default()
            })
            .collect();
        row.resize_with(200, || StyledCell {
            text: " ".into(),
            ..StyledCell::default()
        });
        ui.visual_screen = vec![row; 24];
        ui.visual_wrapped = vec![false; 24];
        press(&mut ui, "v$");
        assert_eq!(at(&ui).col, 179);
        assert_eq!(ui.pan, 97);
        assert_eq!(ui.pan + ui.preview_width, 200);
    }

    #[test]
    fn line_motions_follow_soft_wrap_metadata() {
        let mut ui = ui();
        screen_row(&mut ui, "");
        ui.visual_screen[0] = "first"
            .chars()
            .map(|ch| StyledCell {
                text: ch.to_string(),
                ..StyledCell::default()
            })
            .collect();
        ui.visual_screen[1] = "second"
            .chars()
            .map(|ch| StyledCell {
                text: ch.to_string(),
                ..StyledCell::default()
            })
            .collect();
        ui.visual_wrapped[0] = true;
        press(&mut ui, "vv$");
        assert_eq!(at(&ui), TextPoint { row: 1, col: 5 });
        let cells = ui.visual_screen.clone();
        assert_eq!(
            selected_screen_text(
                &cells,
                &ui.visual_wrapped,
                ui.text_selection.as_ref().unwrap()
            ),
            "firstsecond"
        );
        press(&mut ui, "0");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 0 });
    }

    #[test]
    fn motions_and_yank_use_real_daemon_capture_cells_for_wide_text() {
        use remuda_core::protocol::{Request, Response};
        use std::time::{Duration, Instant};

        let text = "한글 텍스트 emoji 🚀 end";
        let path = super::tests::scratch_socket("visual-cells");
        let dir = path.parent().expect("socket has a parent");
        let hosts = super::serve_in_scratch(dir, &path);
        let name = "visual-cells";
        let command = vec![
            "sh".into(),
            "-c".into(),
            "printf '%s' \"$1\"; sleep 30".into(),
            "fixture".into(),
            text.into(),
        ];
        assert!(matches!(
            crate::connection::local::request(
                &path,
                &Request::New {
                    name: Some(name.into()),
                    command,
                    size: Size::new(120, 24),
                    cwd: None,
                    env: None,
                },
            ),
            Ok(Response::Value(_))
        ));
        // ConPTY can take several seconds to launch the shell and flush its
        // first output on a loaded Windows CI worker.
        let capture_deadline = Instant::now() + Duration::from_secs(30);
        let (cells, wrapped) = loop {
            let (cells, wrapped, _, _, _) = capture_styled(&path, name, 0).expect("real capture");
            let captured: String = cells[0].iter().map(|cell| cell.text.as_str()).collect();
            if captured.starts_with(text) {
                break (cells, wrapped);
            }
            assert!(
                Instant::now() < capture_deadline,
                "fixture text not captured: {captured:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(cells[0].iter().filter(|cell| cell.wide).count(), 6);

        let make_ui = || {
            let mut ui = ui();
            ui.sessions.presentation_rows_mut()[0].name = name.into();
            ui.visual_screen = cells.clone();
            ui.visual_wrapped = wrapped.clone();
            ui
        };

        let mut ui = make_ui();
        press(&mut ui, "vvw");
        let selected = selected_screen_text(&cells, &wrapped, ui.text_selection.as_ref().unwrap());
        assert_eq!(selected, "한글 텍");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 3 });

        let mut ui = make_ui();
        press(&mut ui, "v");
        ui.visual_cursor.col = 11;
        press(&mut ui, "ve");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 13 });

        let mut ui = make_ui();
        press(&mut ui, "v");
        ui.visual_cursor.col = 17;
        press(&mut ui, "vb");
        assert_eq!(at(&ui), TextPoint { row: 0, col: 15 });

        let _ = crate::connection::local::request(
            &path,
            &Request::Close {
                name: name.into(),
                instance_id: None,
                confirm: None,
            },
        );
        drop(hosts);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gg_and_capital_g_move_to_top_and_bottom_rows() {
        let mut ui = ui();
        screen_row(&mut ui, "line");
        press(&mut ui, "vG");
        assert_eq!(at(&ui).row, 23);
        press(&mut ui, "gg");
        assert_eq!(at(&ui).row, 0);
    }

    #[test]
    fn v_moves_then_v_anchors_then_y_yanks_and_leaves() {
        let mut ui = ui();
        assert_eq!(press(&mut ui, "vll"), Action::Nothing);
        assert!(ui.text_selection.is_none(), "v must not select yet");
        press(&mut ui, "vllll");
        assert_eq!(copied(&ui), "llo w");
        assert_eq!(press(&mut ui, "y"), Action::CopySelection("agent".into()));
        assert!(!ui.visual, "y must leave visual mode");
    }

    #[test]
    fn space_anchors_like_v() {
        let mut ui = ui();
        press(&mut ui, "vl ll");
        assert_eq!(copied(&ui), "ell");
    }

    #[test]
    fn y_without_an_anchor_leaves_and_copies_nothing() {
        let mut ui = ui();
        assert_eq!(press(&mut ui, "vy"), Action::Nothing);
        assert!(!ui.visual);
    }

    #[test]
    fn esc_and_q_cancel_without_copying() {
        for cancel in ["\u{1b}", "q"] {
            let mut ui = ui();
            assert_eq!(
                press(&mut ui, &format!("vvl{cancel}")),
                Action::Nothing,
                "{cancel:?}"
            );
            assert!(!ui.visual, "{cancel:?}");
            assert!(ui.text_selection.is_none(), "{cancel:?}");
        }
    }

    #[test]
    fn v_while_anchored_clears_the_anchor_but_stays() {
        let mut ui = ui();
        press(&mut ui, "vvlv");
        assert!(ui.visual);
        assert!(ui.text_selection.is_none());
    }

    #[test]
    fn vim_motions_extend_an_anchored_selection() {
        let mut ui = ui();
        screen_row(&mut ui, "one two");
        press(&mut ui, "vv$");
        assert_eq!(ui.text_selection.as_ref().unwrap().end, at(&ui));
        assert_eq!(at(&ui).col, 6);
    }

    #[test]
    fn the_footer_names_the_visual_state() {
        let mut ui = ui();
        press(&mut ui, "v");
        assert!(super::render(&ui, "hello world", "s", 120, 30).contains("visual: move"));
        press(&mut ui, "v");
        assert!(super::render(&ui, "hello world", "s", 120, 30).contains("visual: selecting"));
    }

    fn permission_scan(
        rows: Vec<crate::agent::opencode::permissions::Row>,
        unavailable: bool,
    ) -> crate::agent::opencode::permissions::Scan {
        let mut bindings = vec![crate::agent::opencode::permissions::BindingStatus {
            session: "agent".into(),
            status: "ok",
            reason: None,
        }];
        if unavailable {
            bindings.push(crate::agent::opencode::permissions::BindingStatus {
                session: "stale".into(),
                status: "unavailable",
                reason: Some("server_pid"),
            });
        }
        crate::agent::opencode::permissions::Scan { bindings, rows }
    }

    fn permission_row(id: &str, action: &str) -> crate::agent::opencode::permissions::Row {
        crate::agent::opencode::permissions::Row {
            id: id.into(),
            session: "agent".into(),
            opencode_session: "ses_abc".into(),
            action: action.into(),
            resources: vec!["echo hi".into()],
            message: None,
            status: "pending",
            decision: "once | reject",
        }
    }

    #[test]
    fn permissions_overlay_renders_a_read_only_list() {
        let mut ui = ui();
        ui.permissions = Some(crate::workspace::tui::permissions::Overlay::new(
            permission_scan(vec![permission_row("per_1", "bash")], false),
        ));
        let frame = super::render(&ui, "hello world", "s", 100, 30);
        assert!(frame.contains("Permissions (read-only)"));
        assert!(frame.contains("per_1"));
        assert!(frame.contains("read-only (no approval)"));
        assert!(!frame.contains("password"));
    }

    #[test]
    fn permissions_unavailable_is_not_an_empty_list() {
        let mut ui = ui();
        ui.permissions = Some(crate::workspace::tui::permissions::Overlay::new(
            permission_scan(Vec::new(), true),
        ));
        let frame = super::render(&ui, "hello world", "s", 100, 30);
        assert!(frame.contains("unavailable"));
        assert!(!frame.contains("No pending permission requests"));
    }

    #[test]
    fn permissions_keys_move_and_close() {
        let mut ui = ui();
        ui.permissions = Some(crate::workspace::tui::permissions::Overlay::new(
            permission_scan(
                vec![
                    permission_row("per_1", "bash"),
                    permission_row("per_2", "edit"),
                ],
                false,
            ),
        ));
        ui.permissions_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(ui.permissions.as_ref().unwrap().selected(), 1);
        ui.permissions_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!ui.permissions_open());
    }

    #[test]
    fn permissions_overlay_still_quits_on_ctrl_c() {
        let mut ui = ui();
        ui.permissions = Some(crate::workspace::tui::permissions::Overlay::new(
            permission_scan(vec![permission_row("per_1", "bash")], false),
        ));
        let action = ui.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(action, Action::Quit);
        assert!(
            ui.permissions_open(),
            "quitting must not depend on closing first"
        );
    }

    #[test]
    fn the_first_session_replaces_automatic_node_status_but_preserves_explicit_selection() {
        let mut ui = ui();
        ui.node_header = true;
        let sessions = std::mem::take(&mut ui.sessions);
        assert!(ui.node_status_visible());
        ui.sessions = sessions;
        assert!(!ui.node_status_visible());
        assert_eq!(ui.selected().unwrap().name, "agent");

        let sessions = std::mem::take(&mut ui.sessions);
        ui.select_node_header();
        ui.sessions = sessions;
        assert!(ui.node_status_visible());
        assert!(ui.selected().is_none());
    }

    #[test]
    fn node_header_shows_status_and_session_navigation_restores_the_preview() {
        let mut ui = ui();
        ui.node_header = true;
        let cluster_key = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
        assert_eq!(ui.on_key(cluster_key), Action::Nothing);
        ui.cluster_browser = true;
        assert_eq!(ui.on_key(cluster_key), Action::BrowseCluster);
        let alias = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE);
        assert_eq!(ui.on_key(alias), Action::BrowseCluster);
        ui.set_keymap(crate::test_support::keymap(
            "remuda.rebind('session.list.browse', 'session.toggle_list', 'c')",
        ));
        assert_eq!(ui.on_key(alias), Action::Nothing);
        assert!(!ui.list_visible);
        ui.list_visible = true;
        let mut click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert!(super::node_list_row(&ui, 0, 29, 20).starts_with("This device"));
        assert!(super::node_list_row(&ui, 1, 29, 20).starts_with("  "));
        assert_eq!(ui.on_mouse(click, 100, 30), Action::Nothing);
        assert!(ui.selected().is_none());
        assert!(super::render(&ui, "", "test", 100, 30).contains("System disk"));
        assert_eq!(
            ui.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Action::Nothing
        );
        assert_eq!(ui.selected().unwrap().name, "agent");
        assert_eq!(
            ui.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Action::Nothing
        );
        assert!(ui.selected().is_none());
        click.row = 1;
        assert_eq!(ui.on_mouse(click, 100, 30), Action::Focus("agent".into()));
    }

    #[test]
    fn permissions_overlay_is_modal_for_the_mouse() {
        let mut ui = ui();
        ui.focus = Focus::List;
        ui.permissions = Some(crate::workspace::tui::permissions::Overlay::new(
            permission_scan(vec![permission_row("per_1", "bash")], false),
        ));
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(ui.on_mouse(click, 100, 30), Action::Nothing);
        assert_eq!(
            ui.focus,
            Focus::List,
            "a click must not focus a hidden session"
        );
        assert!(ui.permissions_open());
        // Even if focus somehow moved, the key must not reach a pty.
        ui.focus = Focus::Session;
        let action = ui.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(action, Action::Nothing);
        assert_eq!(ui.permissions.as_ref().unwrap().selected(), 0);
    }
}

#[cfg(test)]
mod cursor_width_tests {
    use super::Viewport;
    use remuda_core::session::agent::StyledCell;

    fn cell(text: &str, wide: bool) -> StyledCell {
        StyledCell {
            text: text.into(),
            wide,
            ..StyledCell::default()
        }
    }

    fn cursor_col(row: &[StyledCell], col: usize) -> u16 {
        Viewport::bottom_anchored(1, 0, 20, 1)
            .map_cursor(&[row.to_vec()], 0, col)
            .expect("cursor is visible")
            .1
    }

    /// Bytes -> vt100 -> the wire -> caret, a session pane's real path. The wire
    /// drops wide continuation cells (k Hangul arrive k cells short); the caret
    /// must still land where the text ends, as in iTerm or tmux.
    fn caret_after_typing(typed: &str) -> (u16, u16) {
        use remuda_core::protocol::{collapse_runs, expand_runs};
        let size = remuda_core::Size::new(80, 24);
        let mut parser = vt100::Parser::new(size.rows(), size.cols(), 0);
        // A claude/codex-style input box: a right border, then "│ > " + input.
        parser.process(format!("\x1b[1;80H│\x1b[1;1H│ > {typed}").as_bytes());
        let (_, col) = crate::test_support::display_cursor(parser.screen());
        let wire: Vec<Vec<StyledCell>> = crate::test_support::styled_cells(parser.screen(), size)
            .iter()
            .map(|row| expand_runs(&collapse_runs(row)))
            .collect();
        let caret = Viewport::bottom_anchored(wire.len(), 0, 80, 24)
            .map_cursor(&wire, 0, col as usize)
            .expect("cursor is visible")
            .1;
        (caret, col)
    }

    /// DECAWM pending wrap: after exactly filling a row the emulator's
    /// cursor sits one past the last column; a terminal draws (and reports)
    /// it ON the last column. Clamped, the caret stays visible at the edge.
    #[test]
    fn caret_stays_on_the_last_column_in_pending_wrap() {
        for typed in ["a".repeat(80), "한".repeat(40)] {
            let size = remuda_core::Size::new(80, 24);
            let mut parser = vt100::Parser::new(size.rows(), size.cols(), 0);
            parser.process(typed.as_bytes());
            let (row, col) = crate::test_support::display_cursor(parser.screen());
            assert_eq!((row, col), (0, 79), "{typed:?}");
            let cells = crate::test_support::styled_cells(parser.screen(), size);
            let caret = Viewport::bottom_anchored(cells.len(), 0, 80, 24).map_cursor(
                &cells,
                0,
                col as usize,
            );
            assert_eq!(caret.map(|c| c.1), Some(79), "caret hidden at the edge");
        }
    }

    #[test]
    fn caret_follows_ascii_typed_across_a_bordered_row() {
        let (caret, col) = caret_after_typing(&"a".repeat(60));
        assert_eq!((caret, col), (64, 64));
    }

    #[test]
    fn caret_follows_hangul_typed_across_a_bordered_row() {
        let (caret, col) = caret_after_typing(&"한".repeat(30));
        assert_eq!(col, 64, "the emulator's own cursor");
        assert_eq!(caret, col, "the caret lags left of the typed text");
    }

    #[test]
    fn latin_cursor_uses_terminal_column() {
        assert_eq!(cursor_col(&[cell("a", false), cell("b", false)], 2), 2);
    }

    #[test]
    fn korean_cursor_does_not_double_count_wide_lead_cell() {
        let row = [cell("안", true), cell("", false), cell("b", false)];
        assert_eq!(cursor_col(&row, 2), 2);
        assert_eq!(cursor_col(&row, 3), 3);
    }

    #[test]
    fn combining_text_stays_in_one_terminal_column() {
        let row = [cell("e\u{301}", false), cell("x", false)];
        assert_eq!(cursor_col(&row, 1), 1);
    }

    #[test]
    fn mixed_korean_and_ascii_tracks_the_terminal_grid() {
        let row = [
            cell("A", false),
            cell("한", true),
            cell("", false),
            cell("B", false),
        ];
        assert_eq!(cursor_col(&row, 4), 4);
    }
}

/// The visible rectangle of a screen: the last `rows` lines, each panned by
/// `pan` and cut to `cols`. Bottom-left, because agents left-align and put
/// their input line at the bottom. The flag says whether anything was cut.
pub fn crop(screen: &str, cols: u16, rows: u16, pan: u16) -> (Vec<String>, bool) {
    let source: Vec<Vec<char>> = screen.lines().map(|line| line.chars().collect()).collect();
    let viewport = Viewport::bottom_anchored(source.len(), pan, cols, rows);
    let (cropped, cut) = viewport.crop(&source);
    let out = cropped
        .into_iter()
        .map(|(cells, row_cut)| {
            let mut visible: String = cells.into_iter().collect();
            // The marker has to go on here rather than in `fit`: by the time
            // the row is padded there is nothing left to tell it was cut.
            if row_cut && cols > 0 {
                visible.pop();
                visible.push('→');
            }
            visible
        })
        .collect();
    (out, cut)
}

/// Exactly `width` columns: padded with spaces, or cut with a `→` in the
/// last cell. Counts real display width via `visible_width`, not `char`s —
/// a wide (CJK) name used to overflow this budget. See docs/steps/025.
fn fit(text: &str, width: u16) -> String {
    remuda_core::workspace::session_view::fit(text, width)
}

/// The whole frame as one string of text and ANSI cursor moves. Pure on
/// purpose: this is the part a test can read without owning a terminal.
pub fn render(ui: &Ui, screen: &str, server: &str, cols: u16, rows: u16) -> String {
    if ui.permissions_open() {
        return render_permissions(ui, cols, rows);
    }
    let (list_w, preview_w) = ui_layout(ui, cols);
    let body = rows.saturating_sub(1);
    // The border, and the only thing on screen that is always saying where the
    // keyboard is pointing. A prefix key's state is invisible; this is not.
    let divider = if ui.list_visible && list_w < cols {
        match ui.focus {
            Focus::List => "│",
            Focus::Session => "\x1b[7m┃\x1b[0m",
        }
    } else {
        ""
    };

    let (mut lines, cut) = if ui.node_status_visible() {
        (ui.node_status.lines().into(), false)
    } else {
        crop(screen, preview_w, body, ui.pan)
    };
    if let Some(indicator) = scrollback_indicator(ui) {
        if let Some(first) = lines.first_mut() {
            *first = indicator;
        }
    }
    let mut out = String::from("\x1b[H\x1b[2J");
    for row in 0..body {
        out.push_str(&format!("\x1b[{};1H", row + 1));
        if ui.list_visible {
            let left = node_list_row(ui, row, body, list_w);
            out.push_str(&fit(&left, list_w));
        }
        out.push_str(divider);
        let line = lines.get(row as usize).map_or("", String::as_str);
        out.push_str(&fit(line, preview_w));
    }

    out.push_str(&format!("\x1b[{};1H", rows));
    out.push_str(&footer(ui, server, cut, preview_w, cols));
    out
}

/// The read-only permissions frame. It shares the same cursor-move protocol as
/// `render`, so tests can read it without a terminal.
fn render_permissions(ui: &Ui, cols: u16, rows: u16) -> String {
    let height = rows.saturating_sub(1) as usize;
    let mut lines: Vec<String> = vec!["Permissions (read-only)".into()];
    if let Some(error) = &ui.permissions_error {
        lines.push(format!("error: {error}"));
    }
    if let Some(overlay) = &ui.permissions {
        lines.push(overlay.summary());
        lines.push(String::new());
        let list_height = height.saturating_sub(lines.len() + 8).clamp(1, 64);
        lines.extend(overlay.lines(list_height, cols as usize));
        if !overlay.is_empty() {
            // A partial list must say which bindings are missing from it.
            lines.extend(overlay.unavailable_lines(3));
        }
        lines.push(String::new());
        lines.extend(overlay.detail());
    } else if ui.permissions_loading {
        lines.push("Loading pending permissions...".into());
    }
    if ui.permissions_loading && ui.permissions.is_some() {
        lines.push("(refreshing)".into());
    }
    let mut out = String::from("\x1b[H\x1b[2J");
    for (row, line) in lines.iter().take(height).enumerate() {
        out.push_str(&format!("\x1b[{};1H{}", row + 1, fit(line, cols)));
    }
    out.push_str(&format!(
        "\x1b[{};1H{}",
        rows,
        fit(
            "Esc close · j/k move · r refresh · read-only (no approval)",
            cols
        )
    ));
    out
}

/// The styled counterpart of the free `crop`, byte-identical to it when
/// every cell is plain — see docs/steps/020's oracle.
#[cfg(test)]
fn crop_styled(
    cells: &[Vec<StyledCell>],
    cols: u16,
    rows: u16,
    pan: u16,
    bottom_row: usize,
) -> (Vec<String>, bool) {
    let row_offset = anchored_row_offset(cells.len(), rows, bottom_row);
    crop_styled_at_offset(cells, cols, rows, pan, row_offset)
}

fn crop_styled_at_offset(
    cells: &[Vec<StyledCell>],
    cols: u16,
    rows: u16,
    pan: u16,
    row_offset: usize,
) -> (Vec<String>, bool) {
    let viewport = Viewport {
        row_offset: row_offset.min(cells.len().saturating_sub(rows as usize)),
        col_offset: pan,
        width: cols,
        height: rows,
    };
    let (cropped, cut) = viewport.crop(cells);
    let out = cropped
        .into_iter()
        .map(|(mut visible, row_cut)| {
            if row_cut && cols > 0 {
                // Free at least 1 display column for `→`. A wide cell's
                // trailing continuation frees 0 on its own, so keep popping
                // until real width comes back — see docs/steps/023.
                let mut freed = 0u16;
                while freed < 1 {
                    match visible.pop() {
                        Some(cell) => freed += cell.width(),
                        None => break,
                    }
                }
            }
            let mut s = render_styled_row(&visible);
            if row_cut && cols > 0 {
                s.push('→');
            }
            s
        })
        .collect();
    (out, cut)
}

/// The crop should end at the most relevant row: the child's cursor, or the
/// last row containing visible text when content extends below the cursor.
fn preview_anchor_row(cells: &[Vec<StyledCell>], cursor_row: u16) -> usize {
    let last_nonempty = cells
        .iter()
        .rposition(|row| row.iter().any(|cell| !cell.text.trim().is_empty()));
    usize::from(cursor_row)
        .max(last_nonempty.unwrap_or(0))
        .min(cells.len().saturating_sub(1))
}

fn preview_row_offset(
    cells: &[Vec<StyledCell>],
    cursor: Cursor,
    height: u16,
    preserve_history: bool,
) -> usize {
    if preserve_history || !cursor.visible {
        return cells.len().saturating_sub(height as usize);
    }
    anchored_row_offset(cells.len(), height, preview_anchor_row(cells, cursor.row))
        .min(cursor.row as usize)
}

fn ui_preview_row_offset(ui: &Ui, height: u16) -> usize {
    let preserve_history = ui
        .selected()
        .and_then(|session| ui.scrollback.get(&session.name))
        .is_some_and(|state| state.offset > 0);
    preview_row_offset(
        &ui.visual_screen,
        ui.preview_cursor,
        height,
        preserve_history,
    )
}

fn scrollback_indicator(ui: &Ui) -> Option<String> {
    let offset = ui
        .selected()
        .and_then(|session| ui.scrollback.get(&session.name))
        .map_or(0, |state| state.offset);
    (offset > 0).then(|| format!("[scrollback: {offset} rows — any key returns]"))
}

/// `fit`'s padding step for a styled row: pad to `width` visible columns
/// without counting escape bytes as columns. `crop_styled` never hands back
/// a row wider than asked, so there is nothing here to cut.
fn fit_styled(line: &str, width: u16) -> String {
    let pad = (width as usize).saturating_sub(visible_width(line));
    let mut out = line.to_string();
    out.push_str(&" ".repeat(pad));
    out
}

/// The session's own cursor on the real screen, 1-based `(row, col)` for
/// `\x1b[{row};{col}H`. `None` hides the caret: the child asked for that, or
/// it's scrolled/panned out of the pane's current crop. See docs/steps/027.
fn locate_cursor(
    cells: &[Vec<StyledCell>],
    cursor: Cursor,
    pan: u16,
    preview_w: u16,
    body: u16,
    list_w: u16,
    preserve_history: bool,
) -> Option<(u16, u16)> {
    if !cursor.visible {
        return None;
    }
    let mut viewport = Viewport::bottom_anchored_at(
        cells.len(),
        pan,
        preview_w,
        body,
        preview_anchor_row(cells, cursor.row),
    );
    viewport.row_offset = preview_row_offset(cells, cursor, body, preserve_history);
    let (panel_row, panel_col) =
        viewport.map_cursor(cells, cursor.row as usize, cursor.col as usize)?;
    // Convert pane-local coordinates to 1-based terminal coordinates, adding
    // the list and divider widths when the preview shares the screen.
    Some((
        panel_row + 1,
        if list_w == 0 {
            panel_col + 1
        } else {
            list_w + panel_col + 2
        },
    ))
}

/// Same frame as [`render`], but the preview column carries real colour, is
/// written with row-local clears plus synchronized output instead of a full
/// erase, and the terminal's own caret follows the session's cursor.
pub fn render_styled(
    ui: &Ui,
    cells: &[Vec<StyledCell>],
    cursor: Cursor,
    server: &str,
    cols: u16,
    rows: u16,
) -> String {
    let (list_w, preview_w) = ui_layout(ui, cols);
    let body = rows.saturating_sub(1);
    let divider = if ui.list_visible && list_w < cols {
        match ui.focus {
            Focus::List => "│",
            Focus::Session => "\x1b[7m┃\x1b[0m",
        }
    } else {
        ""
    };

    let selected = cells_with_selection(ui, cells);
    let preserve_history = ui
        .selected()
        .and_then(|session| ui.scrollback.get(&session.name))
        .is_some_and(|state| state.offset > 0);
    let row_offset = preview_row_offset(cells, cursor, body, preserve_history);
    let (mut lines, cut) = if ui.node_status_visible() {
        (ui.node_status.lines().into(), false)
    } else {
        crop_styled_at_offset(&selected, preview_w, body, ui.pan, row_offset)
    };
    if let Some(indicator) = scrollback_indicator(ui) {
        if let Some(first) = lines.first_mut() {
            *first = indicator;
        }
    }
    let caret = locate_cursor(
        cells,
        cursor,
        ui.pan,
        preview_w,
        body,
        list_w,
        preserve_history,
    );
    // Hide before moving the terminal cursor around the frame. The final
    // caret state below is the only place that makes it visible again.
    let mut out = String::from("\x1b[?2026h\x1b[?25l\x1b[H");
    for row in 0..body {
        out.push_str(&format!("\x1b[{};1H\x1b[K", row + 1));
        if ui.list_visible {
            let left = node_list_row(ui, row, body, list_w);
            out.push_str(&fit(&left, list_w));
        }
        out.push_str(divider);
        let line = lines.get(row as usize).map_or("", String::as_str);
        out.push_str(&fit_styled(line, preview_w));
    }

    out.push_str(&format!("\x1b[{};1H\x1b[K", rows));
    out.push_str(&footer(ui, server, cut, preview_w, cols));
    // Erase anything a previous, taller frame left below this one — a resize
    // to fewer rows is the only way stale content can survive past here. Must
    // happen BEFORE the caret move below, or `\x1b[J` erases from the caret's
    // new position instead of the footer's.
    out.push_str("\x1b[J");
    match caret.filter(|_| ui.composing().is_none()) {
        Some((row, col)) => out.push_str(&format!("\x1b[{row};{col}H\x1b[?25h")),
        None => out.push_str("\x1b[?25l"),
    }
    out.push_str("\x1b[?2026l");
    out
}

fn cells_with_selection(ui: &Ui, cells: &[Vec<StyledCell>]) -> Vec<Vec<StyledCell>> {
    let mut selected = cells.to_vec();
    // Visual mode before an anchor: the movable cursor, drawn as one cell.
    let cursor_only = (ui.visual && !ui.anchored()).then(|| TextSelection {
        session: ui.selected().map_or_else(String::new, |s| s.name.clone()),
        start: ui.visual_cursor,
        end: ui.visual_cursor,
    });
    let Some(selection) = cursor_only.as_ref().or(ui.text_selection.as_ref()) else {
        return selected;
    };
    let Some(session) = ui.selected() else {
        return selected;
    };
    if selection.session != session.name {
        return selected;
    }
    let (start, end) =
        if (selection.start.row, selection.start.col) <= (selection.end.row, selection.end.col) {
            (selection.start, selection.end)
        } else {
            (selection.end, selection.start)
        };
    for (row_index, row) in selected.iter_mut().enumerate() {
        if row_index < start.row || row_index > end.row {
            continue;
        }
        let from = if row_index == start.row { start.col } else { 0 };
        let to = if row_index == end.row {
            end.col.saturating_add(1)
        } else {
            row.len()
        };
        let row_len = row.len();
        for cell in row
            .iter_mut()
            .skip(from.min(row_len))
            .take(to.saturating_sub(from).min(row_len.saturating_sub(from)))
        {
            cell.inverse = !cell.inverse;
        }
    }
    selected
}

/// The widest session in the herd, which is what the preview column claims —
/// from the herd rather than the cursor, so the divider does not jump. Zero
/// when there is no herd: nothing to preview, so nothing to reserve.
#[cfg(test)]
fn widest(ui: &Ui) -> u16 {
    ui.sessions.iter().map(|s| s.size.cols()).max().unwrap_or(0)
}

/// The first session shown in the list, based on Lua's rows-per-session
/// contract rather than a native presentation policy.
fn list_viewport(ui: &Ui, body: u16) -> usize {
    let visible = body.saturating_sub(ui.node_header_rows()) as usize / ui.session_rows;
    if visible == 0 {
        return 0;
    }
    let max_first = ui.sessions.len().saturating_sub(visible);
    let follows_selection = ui.selected.saturating_sub(visible - 1).min(max_first);
    let Some(first) = ui.list_first_visible.map(|first| first.min(max_first)) else {
        return follows_selection;
    };
    // A focused session lets the wheel scroll the list past the selection.
    if ui.focus == Focus::Session
        || (ui.selected >= first && ui.selected < first.saturating_add(visible))
    {
        first
    } else {
        follows_selection
    }
}

/// The current size requested for the selected session panel. The pane opts
/// out of the column floor so the child lays out to the visible width; the
/// ordinary `Size::new` path keeps its 80-column safety floor.
pub fn pane_size(ui: &Ui, cols: u16, rows: u16) -> Size {
    let (_, preview_w) = ui_layout(ui, cols);
    Size::for_pane(preview_w, rows.saturating_sub(1))
}

/// A row that degrades instead of being cut. When the preview claims most of
/// the terminal the list can floor at 16 columns, and a truncated row loses
/// `live`/`dead` — the one field the whole list exists to show.
// Lua owns the content, spacing, and colour of every list row.  The cursor is
// intentionally still per-viewer state, never buffer content.
const CLUSTER_NODE_SUFFIX: &str = " · F6 cluster";

fn node_list_row(ui: &Ui, row: u16, body: u16, width: u16) -> String {
    let viewport = list_viewport(ui, body) * ui.session_rows;
    if !ui.node_header {
        return list_row(ui, usize::from(row) + viewport, width);
    }
    if row == 0 {
        let label = if ui.cluster_browser
            && usize::from(width)
                >= visible_width(ui.node_header_label) + visible_width(CLUSTER_NODE_SUFFIX)
        {
            fit(
                &format!("{}{CLUSTER_NODE_SUFFIX}", ui.node_header_label),
                width,
            )
        } else {
            fit(ui.node_header_label, width)
        };
        return if ui.node_status_visible() {
            format!("\x1b[7m{label}\x1b[0m")
        } else {
            label
        };
    }
    let index = usize::from(row - 1) + viewport;
    format!("  {}", list_row(ui, index, width.saturating_sub(2)))
}

fn list_row(ui: &Ui, row: usize, width: u16) -> String {
    if ui.sessions.is_empty() {
        // The empty herd says what it is and what to do about it. It does not
        // open a prompt on its own, and it never starts anything by itself.
        return match row {
            1 => format!("  {}", ui.sessions_text.first().map_or("", String::as_str)),
            3 => format!("  {}", ui.sessions_text.get(1).map_or("", String::as_str)),
            _ => String::new(),
        };
    }
    let session_index = row / ui.session_rows;
    let Some(session) = ui.sessions.get(session_index) else {
        return String::new();
    };
    // A failed or not-yet-completed Lua refresh must not turn a real session
    // into a blank selectable row. The buffer supplies the styled version in
    // normal operation; this fallback keeps the name readable until then.
    // No caret column: selection is Lua's zero-width reverse-video name, and
    // this fallback marks it the same way.
    let content = match ui.sessions_text.get(row) {
        Some(text) => text.clone(),
        None if !row.is_multiple_of(ui.session_rows) => String::new(),
        None if session_index == ui.selected => {
            format!("\x1b[7m{}\x1b[0m", safe_session_label(&session.name))
        }
        None => safe_session_label(&session.name),
    };
    fit_session_row(&content, width)
}

/// Fit a row to the list width. The status cell and its separator keep their
/// two/shared columns; only the styled name is shortened, one Unicode scalar at
/// a time, by `fit`.
fn fit_session_row(content: &str, width: u16) -> String {
    remuda_core::workspace::session_view::fit_session_row(content, width)
}

/// Validate remote Lua rows using the exact paint path and local selection.
#[cfg(test)]
fn validated_peer_view(
    view: &remuda_core::workspace::session_view::SessionView,
    width: u16,
    selected: Option<(&str, &str)>,
) -> Result<remuda_core::workspace::session_view::ValidatedView, &'static str> {
    view.validate_for_display(selected, width)
}

/// Quote and escape invisible or ambiguous names without changing their identity.
fn safe_session_label(name: &str) -> String {
    let hidden = |ch: char| {
        crate::terminal::text::is_terminal_control(ch)
            || unicode_width::UnicodeWidthChar::width(ch) == Some(0)
            || (ch.is_whitespace() && ch != ' ')
    };
    if !name.is_empty() && name.trim() == name && !name.chars().any(hidden) {
        return name.to_owned();
    }
    let mut result = String::from("\"");
    for ch in name.chars() {
        if hidden(ch) {
            use std::fmt::Write as _;
            let _ = write!(&mut result, "\\u{{{:x}}}", ch as u32);
        } else if ch == '\\' || ch == '\"' {
            result.push('\\');
            result.push(ch);
        } else {
            result.push(ch);
        }
    }
    result.push('\"');
    result
}

/// Session names and notices can originate at a peer; never emit control effects.
fn safe_display_text(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if crate::terminal::text::is_terminal_control(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// The crop notice moved here when the preview lost its title band: a crop that
/// reads as absence is the failure this repo keeps re-discovering, and the
/// footer is the only band left that is not the session's own screen.
fn footer(ui: &Ui, server: &str, cut: bool, preview_w: u16, cols: u16) -> String {
    let binding_help = ui.keymap.help(crate::terminal::keybindings::LIST_CONTEXT);
    let status = match &ui.mode {
        Mode::Prompt(buffer) => format!("start: {buffer}▏   ⏎ run · esc cancel"),
        Mode::Confirm(name) => format!("kill {}? it is running — y / n", safe_session_label(name)),
        Mode::Browse if let Some(name) = ui.composing() => {
            let prefix = format!("✎ {} › ", safe_session_label(name));
            let width = (cols as usize).saturating_sub(visible_width(&prefix));
            let line = ui
                .composer
                .display_lines("", width, 1)
                .into_iter()
                .next()
                .unwrap_or_default();
            return format!("{prefix}{line}");
        }
        // Focus is named in words as well as drawn, because the one thing a
        // person must never wonder is where their next keystroke lands.
        Mode::Browse if ui.focus == Focus::Session => format!(
            "▶ {} — every key goes to the session{}   ctrl-\\ back to the list",
            ui.selected()
                .map_or_else(String::new, |s| safe_session_label(&s.name)),
            if cut {
                format!("   showing {preview_w} cols")
            } else {
                String::new()
            },
        ),
        Mode::Browse if ui.visual => {
            if ui.anchored() {
                "visual: selecting — hjkl 0$^ wbe ggG   y yank   v clear   esc/q cancel".into()
            } else {
                "visual: move — hjkl 0$^ wbe ggG   v/space anchor   y/esc/q leave".into()
            }
        }
        Mode::Browse if let Some(socket) = &ui.daemon_gone => {
            let prefix = "daemon gone (stale): ";
            let controls = " · r restart · q quit";
            let path_width = (cols as usize)
                .saturating_sub(visible_width(prefix) + visible_width(controls))
                .min(u16::MAX as usize) as u16;
            format!("{prefix}{}{controls}", fit(socket, path_width))
        }
        Mode::Browse => match &ui.notice {
            Some(notice) => format!("remuda: {notice}"),
            None if ui.sessions.is_empty() => "n new   q quit".into(),
            None if cut => {
                format!("↑↓/jk ⏎ enter n new {binding_help} q quit · showing {preview_w}")
            }
            None => format!("↑↓/jk select   ⏎ enter   n new   x kill   {binding_help}   q quit"),
        },
    };
    let status = if ui.inbox_available
        && ui.focus == Focus::List
        && ui.mode == Mode::Browse
        && !ui.visual
        && ui.notice.is_none()
        && ui.selected().is_some()
    {
        format!("F7 conversation · {status}")
    } else {
        status
    };
    let status = if ui.overview_available() {
        format!("F8 Chat · {status}")
    } else {
        status
    };
    let status = match ui.attention_label() {
        Some(label) => format!("{label} · {status}"),
        None => status,
    };
    let status = match &ui.keymap.diagnostic {
        Some(diagnostic) => {
            let diagnostic: String = diagnostic
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            format!("keymap config: {diagnostic} · {status}")
        }
        None => status,
    };
    let brand = match ui.node_stale {
        Some(age) if age == Duration::MAX => format!("remuda · {server} · waiting 🏇"),
        Some(age) => format!("remuda · {server} · stale {}s 🏇", age.as_secs()),
        None => format!("remuda · {server} 🏇"),
    };
    let status = safe_display_text(&status);
    let brand = safe_display_text(&brand);
    let status_width = visible_width(&status);
    let brand_width = visible_width(&brand);
    if status_width + 3 + brand_width <= cols as usize {
        format!(
            "{status}{}{}",
            " ".repeat(cols as usize - status_width - brand_width),
            brand
        )
    } else {
        fit(&status, cols)
    }
}

fn observe_node_catalog<P: SessionPort + ?Sized>(path: &P, ui: &mut Ui) -> Result<(), String> {
    let result = ui
        .catalog_refresh
        .collect(|| list(path))
        .expect("synchronous TUI owns the catalog refresh lane");
    ui.sessions.observe(result)
}

/// The one expensive act of a frame: relist the herd, take or release the
/// focus hold, capture the focused screen and repaint if that changed
/// anything. `skip_list` skips the relist for a `Type`-forced wake. See docs/steps/022.
// ponytail: 8 plain params over clippy's 7 rather than a bundling struct
// only `refresh` would ever construct — split out if a 9th ever shows up.
#[allow(clippy::too_many_arguments)]
fn refresh<P: SessionPort + ?Sized>(
    path: &P,
    server: &str,
    ui: &mut Ui,
    held: &mut Option<(String, P::Keys)>,
    painted: &mut String,
    shown: &mut Option<ShownTarget>,
    skip_list: bool,
    selection_moved: bool,
) -> std::io::Result<(u16, u16)> {
    let _ = ui.poll_permissions();
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    ui.node_stale = path.staleness().filter(|age| *age > STALE_AFTER);
    ui.preview_rows = rows.saturating_sub(1).max(1);
    ui.preview_width = ui_layout(ui, cols).1;
    if !skip_list {
        // The buffer is allowed to reorder the herd. Keep the identity, not
        // the old numeric position, so a refresh cannot move a cursor (or an
        // attached pane) onto its new neighbour.
        let selected_name = ui.selected().map(|session| session.name.clone());
        let previous_instance = ui.selected().and_then(|s| s.instance_id.clone());
        match observe_node_catalog(path, ui) {
            Ok(()) => {
                if ui.daemon_gone.take().is_some() {
                    ui.notice = None;
                }
                ui.consecutive_transport_failures = 0;
                reconcile_list_selection(
                    path,
                    ui,
                    held,
                    selected_name.as_deref(),
                    previous_instance.as_deref(),
                );
            }
            // Keep the last known herd rather than blanking it: a transport
            // failure is not a report that every session vanished. See docs/steps/021.
            Err(e) => match path.probe() {
                Ok(_) => {
                    ui.consecutive_transport_failures = 0;
                    ui.notice = Some(e);
                }
                Err(probe_error) => record_daemon_probe_failure(path, ui, e, probe_error),
            },
        }
        // Same skip as the relist above, and for the same reason: a
        // `Type`-forced wake (fast-typing tick) needs none of this, so
        // paying for it there would be the exact per-keystroke IPC cost
        // docs/steps/017/022 exist to avoid.
        if ui.daemon_gone.is_none() {
            refresh_list_text(path, ui, cols, selected_name.as_deref());
        }
    }
    ui.clamp();
    ui.follow_focus(held.as_ref().map(|(name, _)| name.as_str()));
    // Dropping the hold is the detach, and this is the only place it
    // happens: focus went back to the list, or the session ended under it.
    if ui.focus == Focus::List || !ui.catalog_writes_allowed() {
        *held = None;
    } else if held.is_none() {
        *held = take(path, ui);
    }

    // Hidden-at-origin is the safe default: nothing selected, or a failed
    // capture, means there is no cursor to trust — showing one anyway would
    // paint a caret the daemon never reported. See docs/steps/027.
    let hidden = Cursor {
        row: 0,
        col: 0,
        visible: false,
    };
    // A Type-forced wake can never change the selection (`session_key` never
    // touches `self.selected`, and the only actions that do are never
    // `Type` — see the RED test this fixes), so re-syncing the window there
    // would be a per-keystroke Eval for an answer that can't have changed.
    if !skip_list && ui.daemon_gone.is_none() {
        sync_shown_session(path, ui, shown, selection_moved);
    }
    resize_held_shown_session(path, ui, shown, held, cols, rows);
    let (cells, wrapped, cursor) = if ui.daemon_gone.is_some() || ui.node_status_visible() {
        (Vec::new(), Vec::new(), hidden)
    } else {
        match shown.as_ref() {
            Some(ShownTarget::Session(name)) => match capture_preview(path, ui, name) {
                Ok(result) => result,
                Err(e) => {
                    ui.notice = Some(format!("{name}: {e}"));
                    (Vec::new(), Vec::new(), hidden)
                }
            },
            Some(ShownTarget::Buffer(name)) => match capture_buffer(path, name) {
                Ok((cells, cursor)) => (cells, Vec::new(), cursor),
                Err(e) => {
                    ui.notice = Some(format!("{name}: {e}"));
                    (Vec::new(), Vec::new(), hidden)
                }
            },
            None => (Vec::new(), Vec::new(), hidden),
        }
    };
    ui.preview_cursor = cursor;
    ui.visual_screen = cells.clone();
    ui.visual_wrapped = wrapped;
    let frame = render_styled(ui, &cells, cursor, server, cols, rows);
    // The write is gated on change, as it always was — but before
    // refresh cadence existed, everything ABOVE this line (a relist, an IPC
    // round-trip for a full screen snapshot, a rebuilt frame) ran on every
    // wake of the input poll too, key or not. That is what a session with
    // focus cost ~25 times a second while sitting idle, and every keystroke
    // on top of that.
    if frame != *painted {
        #[cfg(not(test))]
        {
            let mut stdout = std::io::stdout();
            let previous_content = painted
                .rsplit_once("\x1b[J")
                .map_or(painted.as_str(), |(content, _)| content);
            let current_content = frame
                .rsplit_once("\x1b[J")
                .map_or(frame.as_str(), |(content, _)| content);
            if previous_content == current_content {
                let cursor = frame.rsplit_once("\x1b[J").map_or("", |(_, cursor)| cursor);
                // A cursor-only update still moves a visible terminal caret.
                // Hide it for that move, then let the frame's suffix restore
                // the child-requested visibility state.
                stdout.write_all(b"\x1b[?25l")?;
                stdout.write_all(cursor.as_bytes())?;
            } else {
                stdout.write_all(frame.as_bytes())?;
            }
            stdout.flush()?;
        }
        *painted = frame;
    }
    Ok((cols, rows))
}

impl Ui {
    fn forward_candidates(&self) -> Vec<remuda_client_core::inbox::Selection> {
        if !self.catalog_writes_allowed() {
            return Vec::new();
        }
        super::overview::forward::local_candidates(self.sessions.rows(), None).collect()
    }

    fn catalog_writes_allowed(&self) -> bool {
        self.sessions.is_current() && self.node_stale.is_none() && self.daemon_gone.is_none()
    }

    fn open_browse_session(&mut self) -> Action {
        use crate::workspace::presentation_policy::{SessionOpen, SessionOpenIntent};

        if self.inbox_available {
            if let Some(selection) = self.current_session_target() {
                if self.session_open_policy.reopen(
                    SessionOpen { compact: false },
                    self.modes.previous(&selection),
                ) == SessionOpenIntent::Conversation
                {
                    return Action::Conversation(selection);
                }
            }
        }
        self.focus_session()
    }

    fn attention_label(&self) -> Option<&'static str> {
        if self.mode != Mode::Browse || self.visual || self.daemon_gone.is_some() {
            return None;
        }
        let mut target = self.current_session_target()?;
        target.peer.clone_from(&self.attention_peer);
        self.attention.label(&target)
    }

    fn current_session_target(&self) -> Option<Selection> {
        self.selected().and_then(|session| {
            let instance = session.instance_id.as_deref()?;
            matches!(
                self.session_state(&session.name, Some(instance)),
                SelectedSession::Current(_)
            )
            .then(|| Selection {
                peer: None,
                name: session.name.clone(),
                instance: instance.into(),
            })
        })
    }

    fn conversation_action(&mut self) -> Action {
        if let Some(target) = self.current_session_target() {
            Action::Conversation(target)
        } else {
            self.notice = Some("Select an available session to open its conversation".into());
            Action::Nothing
        }
    }

    fn session_state(&self, name: &str, instance: Option<&str>) -> SelectedSession {
        let freshness = if self.catalog_writes_allowed() {
            SnapshotFreshness::Fresh
        } else {
            SnapshotFreshness::Stale
        };
        observe_summary_selection(freshness, &self.sessions, name, instance)
    }
}

fn reconcile_list_selection<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    held: &mut Option<(String, P::Keys)>,
    name: Option<&str>,
    instance: Option<&str>,
) {
    let Some(name) = name else {
        return;
    };
    match ui.session_state(name, instance) {
        SelectedSession::Current(index) => ui.selected = index,
        SelectedSession::Unavailable(index) | SelectedSession::Ended(index) => {
            ui.selected = index;
            *held = None;
            ui.focus = Focus::List;
            ui.notice = Some(format!("{name}: session not available"));
        }
        SelectedSession::Ambiguous(index) => {
            ui.selected = index.unwrap_or(ui.selected);
            *held = None;
            ui.focus = Focus::List;
            ui.notice = Some("duplicate session names; action refused".into());
        }
        SelectedSession::Replaced | SelectedSession::Missing => {
            *held = None;
            ui.focus = Focus::List;
            ui.notice = Some(format!(
                "{name}: session instance changed or ended; select again"
            ));
        }
        SelectedSession::Unbound if path.remote_node().is_some() => {
            let result = reconcile_selection(
                ui.sessions
                    .iter()
                    .map(|row| (row.name.as_str(), row.instance_id.as_deref())),
                Some(name),
                instance,
            );
            ui.selected = result.index.unwrap_or(ui.selected);
        }
        SelectedSession::Stale | SelectedSession::Unbound => {}
    }
}

/// The list column's text: Lua's sessions buffer, or plain names for a node
/// whose Lua this screen cannot ask (a cluster peer).
fn refresh_list_text<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    cols: u16,
    selected_name: Option<&str>,
) {
    if !path.has_lua() {
        let (width, _) = ui_layout(ui, cols);
        let width = width.saturating_sub(2 * ui.node_header_rows());
        let selection = selected_name
            .and_then(|name| ui.sessions.iter().find(|s| s.name == name))
            .and_then(|s| {
                s.instance_id
                    .as_deref()
                    .map(|id| (s.name.clone(), id.to_owned()))
            });
        let view = if selection.is_none() && !ui.sessions.is_empty() {
            None
        } else {
            path.session_list_view(
                width,
                selection
                    .as_ref()
                    .map(|(name, id)| (name.as_str(), id.as_str())),
            )
        };
        if let Some(view) = view {
            if let Ok(checked) = view.validate_for_display(
                selection
                    .as_ref()
                    .map(|(name, id)| (name.as_str(), id.as_str())),
                width,
            ) {
                if let Some(ordered) = remuda_core::workspace::session_view::order_matching_sessions(
                    ui.sessions.iter(),
                    checked.entries(),
                ) {
                    *ui.sessions.presentation_rows_mut() = ordered.into_iter().cloned().collect();
                    ui.session_rows = checked.height();
                    ui.sessions_text = checked
                        .entries()
                        .iter()
                        .flat_map(|entry| entry.lines.iter().cloned())
                        .collect();
                    ui.selected = selection
                        .as_ref()
                        .and_then(|(name, id)| {
                            ui.sessions.iter().position(|s| {
                                s.name == *name && s.instance_id.as_deref() == Some(id)
                            })
                        })
                        .unwrap_or(ui.selected);
                    ui.clamp();
                    return;
                }
            }
        }
        ui.session_rows = 1;
        ui.sessions_text = if ui.sessions.is_empty() {
            vec!["no sessions on this node".into()]
        } else {
            ui.sessions
                .iter()
                .enumerate()
                .map(|(index, session)| {
                    let name = safe_session_label(&session.name);
                    if index == ui.selected {
                        format!("\x1b[7m{name}\x1b[0m")
                    } else {
                        name
                    }
                })
                .collect()
        };
        return;
    }
    let (list_w, _) = ui_layout(ui, cols);
    match sessions_buffer_lines(path, list_w, ui.selected, selected_name) {
        Ok((session_rows, lines, order)) => {
            ui.session_rows = session_rows;
            ui.sessions_text = lines;
            apply_session_order(ui, selected_name, &order);
        }
        // Same fallback as the relist: keep whatever was last drawn
        // rather than blanking the tail column on a transport hiccup.
        Err(e) => ui.notice = Some(e),
    }
}

fn sync_shown_session<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    shown: &mut Option<ShownTarget>,
    selection_moved: bool,
) {
    let selected_name = ui.selected().map(|s| s.name.clone());
    if !path.has_lua() {
        *shown = selected_name
            .filter(|name| {
                ui.sessions
                    .iter()
                    .filter(|session| session.name == *name)
                    .count()
                    == 1
            })
            .map(ShownTarget::Session);
        return;
    }
    // `selection_moved` is `true` only for a real Up/Down keypress that
    // actually moved `ui.selected` (see `run()`) — never a session
    // first appearing in the list, `clamp()`, or `follow_focus()`.
    match window_shown_session(path, selected_name.as_deref(), selection_moved) {
        Ok(target) => *shown = target,
        Err(e) => {
            ui.notice = Some(e);
            *shown = None;
        }
    }
}

fn resize_shown_session<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    shown: &Option<ShownTarget>,
    held_name: Option<&str>,
    cols: u16,
    rows: u16,
) {
    resize_shown_session_with(ui, shown, held_name, cols, rows, |name, instance, size| {
        resize(path, name, instance, size)
    });
}

fn resize_shown_session_with(
    ui: &mut Ui,
    shown: &Option<ShownTarget>,
    held_name: Option<&str>,
    cols: u16,
    rows: u16,
    mut send_resize: impl FnMut(&str, Option<&str>, Size) -> Result<(), String>,
) {
    if let Some((name, target)) = shown_session_resize_target(ui, shown, held_name, cols, rows) {
        let instance = ui
            .selected()
            .filter(|session| session.name == name)
            .and_then(|session| session.instance_id.clone());
        let key = (name, instance, target);
        if ui.last_resized.as_ref() != Some(&key) {
            match send_resize(&key.0, key.1.as_deref(), target) {
                Ok(()) => ui.last_resized = Some(key),
                Err(error) => ui.notice = Some(format!("{}: {error}", key.0)),
            }
        }
    } else {
        ui.last_resized = None;
    }
}

fn resize_held_shown_session<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    shown: &Option<ShownTarget>,
    held: &Option<(String, P::Keys)>,
    cols: u16,
    rows: u16,
) {
    resize_shown_session(
        path,
        ui,
        shown,
        held.as_ref().map(|(name, _)| name.as_str()),
        cols,
        rows,
    );
}

/// Only an actively held session is attached to this pane. A session shown
/// while list-focused is a preview, so its PTY keeps its creation or last
/// attached size even when the client itself is narrow.
fn shown_session_resize_target(
    ui: &Ui,
    shown: &Option<ShownTarget>,
    held_name: Option<&str>,
    cols: u16,
    rows: u16,
) -> Option<(String, Size)> {
    if ui.focus != Focus::Session {
        return None;
    }
    let Some(ShownTarget::Session(name)) = shown.as_ref() else {
        return None;
    };
    (held_name == Some(name.as_str())).then(|| (name.clone(), pane_size(ui, cols, rows)))
}

/// Enables SGR mouse reporting on construction, disables it on drop — for
/// the whole `run` now, not just while the list has focus (docs/steps/028 toggled
/// this off on attach; docs/steps/030 explains why that changed).
struct MouseCapture;

impl MouseCapture {
    fn enable() -> std::io::Result<Self> {
        crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
    }
}

struct HerdDocuments<'a> {
    subscription: &'a tui_documents::Subscription,
    active: Option<HerdDocument>,
}

struct HerdDocument {
    presentation: Option<DocumentRequest>,
    title: String,
    body: String,
    offset: usize,
}

impl<'a> HerdDocuments<'a> {
    fn new(subscription: &'a tui_documents::Subscription) -> Self {
        Self {
            subscription,
            active: None,
        }
    }

    fn poll(&mut self) -> bool {
        if self.active.is_some() {
            return false;
        }
        let Some((request, body)) = self.subscription.next() else {
            return false;
        };
        self.active = Some(HerdDocument {
            title: tui_documents::filename(&request.uri),
            presentation: Some(request),
            body,
            offset: 0,
        });
        true
    }

    fn paint(&mut self, painted: &mut String) -> Option<std::io::Result<(u16, u16)>> {
        let document = self.active.as_mut()?;
        Some(document.paint(self.subscription, painted))
    }

    fn event(&mut self, event: &Event, rows: u16, painted: &mut String) -> bool {
        let Some(document) = self.active.as_mut() else {
            return false;
        };
        if let Event::Key(key) = event {
            if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE {
                if key.code == KeyCode::Esc {
                    self.active = None;
                    painted.clear();
                } else {
                    document.offset =
                        tui_documents::scroll(&document.body, document.offset, key.code, rows);
                }
            }
        }
        true
    }
}

impl HerdDocument {
    fn paint(
        &mut self,
        subscription: &tui_documents::Subscription,
        painted: &mut String,
    ) -> std::io::Result<(u16, u16)> {
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let document_rows = rows.saturating_sub(1);
        let mut lines =
            tui_documents::lines(&self.title, &self.body, self.offset, cols, document_rows);
        if rows > 1 {
            lines.resize(usize::from(document_rows), String::new());
            lines.push(remuda_core::workspace::session_view::fit(
                "↑/↓ scroll · Esc back",
                cols,
            ));
        }
        let frame = format!("\x1b[?25l\x1b[H\x1b[2J{}", lines.join("\r\n"));
        if frame != *painted {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(frame.as_bytes())?;
            stdout.flush()?;
            *painted = frame;
            if cols > 0 {
                subscription.presented(&mut self.presentation, document_rows);
            }
        }
        Ok((cols, rows))
    }
}

fn poll_herd_documents(
    documents: &mut Option<HerdDocuments>,
    ui: &Ui,
    detached: bool,
    painted: &mut String,
) -> bool {
    let opened = ui.focus == Focus::List
        && ui.mode == Mode::Browse
        && !ui.visual
        && detached
        && documents.as_mut().is_some_and(HerdDocuments::poll);
    if opened {
        painted.clear();
    }
    opened
}

/// Draw the herd until the user quits. One screen for the whole run: focus
/// moves between the panes, and the terminal is never handed over, so the
/// alternate screen is entered exactly once. `notice` is what stderr cannot reach.
pub fn run(path: &Path, server: &str, notice: Option<String>) -> std::io::Result<()> {
    let documents = tui_documents::Subscription::new(path, tui_documents::Scope::Local);
    run_node_port(
        NodeEndpoint::Daemon(path),
        path,
        server,
        notice,
        None,
        Some(&documents),
    )
    .map(|_| ())
}

/// The session screen for PORT's node. LOCAL is this machine's daemon, which
/// still supplies key bindings and is the only daemon `r` may restart.
#[allow(clippy::too_many_lines)]
pub fn run_port<P: SessionPort + ?Sized>(
    local: &Path,
    port: &P,
    server: &str,
    notice: Option<String>,
) -> std::io::Result<()> {
    let browser = port.remote_node().is_some().then_some(false);
    run_node_port(
        NodeEndpoint::Daemon(local),
        port,
        server,
        notice,
        browser,
        None,
    )
    .map(|_| ())
}

/// Return true when the user opens the cluster tree from the local session list.
pub fn run_local_browser(
    path: &Path,
    server: &str,
    notice: Option<String>,
    cluster_browser: bool,
) -> std::io::Result<bool> {
    let documents = tui_documents::Subscription::new(path, tui_documents::Scope::Local);
    run_node_port(
        NodeEndpoint::Daemon(path),
        path,
        server,
        notice,
        Some(cluster_browser),
        Some(&documents),
    )
}

pub(crate) fn run_ssh(
    workspace: &crate::connection::ssh::SshWorkspace,
    root: &RemotePort,
    documents: &tui_documents::Subscription,
) -> std::io::Result<bool> {
    run_node_port(
        NodeEndpoint::Ssh(workspace),
        root,
        "default",
        None,
        Some(workspace.source_node().is_some()),
        Some(documents),
    )
}

#[derive(Clone, Copy)]
enum NodeEndpoint<'a> {
    Daemon(&'a Path),
    Ssh(&'a crate::connection::ssh::SshWorkspace),
}

impl NodeEndpoint<'_> {
    fn attention_peer(self, remote: &Option<String>) -> Option<String> {
        match self {
            Self::Daemon(_) => remote.clone(),
            Self::Ssh(_) => None,
        }
    }

    fn poll_attention(self, ui: &mut Ui) {
        if ui.current_session_target().is_none() {
            return;
        }
        match self {
            Self::Daemon(path) => {
                let path = path.to_path_buf();
                ui.attention.poll(&ui.attention_peer, move |request| {
                    crate::connection::local::request_with_timeout(
                        &path,
                        request,
                        attention::REQUEST_TIMEOUT,
                    )
                });
            }
            Self::Ssh(workspace) => {
                let workspace = workspace.clone();
                ui.attention
                    .poll(&None, move |request| workspace.request(request));
            }
        }
    }

    fn inbox(self, local_port: bool) -> Option<Arc<dyn Inbox>> {
        match self {
            Self::Daemon(path) if local_port => Some(Arc::new(NativeInbox::new(path))),
            _ => None,
        }
    }

    fn keymap(self) -> Result<crate::terminal::keybindings::Snapshot, String> {
        match self {
            Self::Daemon(path) => crate::terminal::keybindings::fetch(path, Duration::from_secs(3)),
            Self::Ssh(workspace) => crate::connection::ssh::keymap(workspace),
        }
    }

    fn restart(self, server: &str) -> Result<(), String> {
        match self {
            Self::Daemon(path) => restart_daemon(path, server),
            Self::Ssh(workspace) => Err(format!(
                "restart remuda on {} itself",
                workspace.destination()
            )),
        }
    }

    fn update_status(
        self,
        status: &mut crate::daemon::status::Status,
        visible: bool,
        peer: Option<&str>,
    ) {
        match self {
            Self::Daemon(local) => status.update(visible.then(|| {
                peer.map_or_else(
                    || crate::daemon::status::Node::local(local),
                    |node| crate::daemon::status::Node::Peer(node.to_owned()),
                )
            })),
            Self::Ssh(workspace) => {
                let workspace = workspace.clone();
                status.update_with(
                    visible.then(|| {
                        crate::daemon::status::Node::Peer(workspace.destination().to_owned())
                    }),
                    move |_| match workspace.request(&Request::NodeStatus)? {
                        Response::NodeStatus(sample) => Ok(sample),
                        _ => Err(std::io::Error::other("node status unavailable")),
                    },
                );
            }
        }
    }
}

fn refresh_conversation<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    chat: &mut conversation::Conversations,
    held: &mut Option<(String, P::Keys)>,
    painted: &mut String,
    cadence: &mut RefreshCadence<Instant>,
    review: &mut super::cluster::ReviewPane,
) -> std::io::Result<()> {
    let Some(target) = chat.active().cloned() else {
        return Ok(());
    };
    ui.node_stale = path.staleness().filter(|age| *age > STALE_AFTER);
    if !cadence.take(Instant::now(), TICK, false) || observe_node_catalog(path, ui).is_ok() {
        reconcile_list_selection(path, ui, held, Some(&target.name), Some(&target.instance));
        if ui.current_session_target().as_ref() == Some(&target) && chat.supports(&target) {
            let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
            if let Some(frame) = review.local_frame(chat, cols, rows) {
                if frame != *painted {
                    let mut stdout = std::io::stdout().lock();
                    stdout.write_all(b"\x1b[H\x1b[2J")?;
                    stdout.write_all(frame.as_bytes())?;
                    stdout.flush()?;
                    *painted = frame;
                }
                return Ok(());
            }
        }
    }
    review.clear();
    chat.deactivate();
    ui.notice = Some("Conversation unavailable. Select a current session.".into());
    painted.clear();
    Ok(())
}

fn conversation_input(
    endpoint: NodeEndpoint<'_>,
    conversations: &mut conversation::Conversations,
    review: &mut super::cluster::ReviewPane,
    file_loading: &Arc<AtomicBool>,
    event: Event,
    ui: &Ui,
    painted: &mut String,
) -> bool {
    let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
    if review.handle(conversations, &event, width, height) {
        return false;
    }
    if let NodeEndpoint::Daemon(root) = endpoint {
        if review.open_link(
            conversations,
            &event,
            width,
            file_loading,
            &tui_documents::TerminalConnection::Daemon(root.to_owned()),
        ) {
            return false;
        }
    }
    match conversations.event(event, &ui.keymap) {
        Some(conversation::Exit::Quit) => return true,
        Some(conversation::Exit::Terminal) => {
            review.clear();
            conversations.deactivate();
            painted.clear();
        }
        None => {}
    }
    false
}

fn input_tick(focus: Focus) -> Duration {
    if focus == Focus::Session {
        TICK_TYPING
    } else {
        TICK
    }
}

fn remote_action_refusal<K>(
    ui: &Ui,
    cols: u16,
    action: &Action,
    held: &Option<(String, K)>,
) -> Option<&'static str> {
    let target = match action {
        Action::Focus(name)
        | Action::Kill { name, .. }
        | Action::SendLine { name, .. }
        | Action::Copy(name)
        | Action::CopySelection(name) => Some(name.as_str()),
        Action::Type(_) | Action::Paste => held.as_ref().map(|(name, _)| name.as_str()),
        _ => None,
    };
    let name = target?;
    let (width, _) = ui_layout(ui, cols);
    let label = safe_session_label(name);
    let displayed = fit_session_row(&label, width);
    let ambiguous = ui
        .sessions
        .iter()
        .filter(|session| session.name == name)
        .count()
        != 1
        || ui.sessions.iter().any(|session| {
            session.name != name
                && fit_session_row(&safe_session_label(&session.name), width) == displayed
        });
    if ambiguous || !remuda_core::workspace::session_view::fitted_row_shows_name(&displayed, &label)
    {
        return Some(if ambiguous {
            "session names have identical display labels; action refused"
        } else {
            "session name is not fully visible; widen the list before sending input"
        });
    }
    None
}

#[allow(clippy::too_many_lines)]
fn run_node_port<P: SessionPort + ?Sized>(
    endpoint: NodeEndpoint<'_>,
    port: &P,
    server: &str,
    notice: Option<String>,
    browser: Option<bool>,
    documents: Option<&tui_documents::Subscription>,
) -> std::io::Result<bool> {
    let path = port;
    let keymap = endpoint
        .keymap()
        .map_err(|error| std::io::Error::other(format!("key bindings unavailable: {error}")))?;
    let _terminal = RawMode::enable()?;
    // Scoped to the herd screen, not `RawMode` itself: `attach` uses `RawMode`
    // too, forwards every raw byte it reads, and has no list to click — a
    // session reached directly by `remuda attach` has no list to switch to,
    // so there is nothing for a click there to do. See docs/steps/028 and docs/steps/030.
    let _mouse = MouseCapture::enable()?;
    let shell = crate::daemon::default_shell();
    let (sessions, list_err) = match list(path) {
        Ok(sessions) => (sessions, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    // The caller's own notice (e.g. a version-skew warning) is the more
    // specific diagnosis when both exist; only fall back to the raw list
    // failure if nothing else already explains why nothing works.
    let mut ui = Ui::new(sessions, &shell, notice.or(list_err));
    ui.set_keymap(keymap);
    ui.cluster_browser = browser.unwrap_or_default();
    ui.node_header = browser.is_some();
    let remote = port.remote_node();
    ui.attention_peer = endpoint.attention_peer(&remote);
    ui.node_header_label = remote
        .as_ref()
        .map_or(ui.node_header_label, |_| "Remote node");
    let mut review = super::cluster::ReviewPane::new();
    let file_loading = Arc::new(AtomicBool::new(false));
    let mut chat_cadence = RefreshCadence::immediate();
    let inbox = endpoint.inbox(remote.is_none());
    let mut overview = super::overview::Overview::new(inbox.clone());
    let mut conversations = conversation::Conversations::new(inbox);
    ui.inbox_available = conversations.is_available();
    let mut painted = String::new();
    let mut documents = documents.map(HerdDocuments::new);
    // The exclusive hold on the focused session, and the name it was taken on.
    // Its `Drop` is the detach, so letting it fall out of scope is the release.
    let mut held: Option<(String, P::Keys)> = None;
    let mut paste_capture = BracketedPasteCapture::new(std::io::stdout());
    // Composed lines wait here until the daemon acknowledges them. Each has a
    // client id and sequence, so a retry is deduplicated, never written twice.
    let mut line_sender = InputSender::random()?;
    let mut line_queue = InputQueue::default();
    // The one remote line in flight; its reply arrives through `take_replies`.
    let mut line_in_flight: Option<RemoteStarted> = None;
    // What the window last reported showing — refreshed only on a
    // non-skip_list wake, and reused as-is on a Type-forced one.
    let mut shown: Option<ShownTarget> = None;
    let mut refresh_cadence = RefreshCadence::new(Instant::now());
    let mut force_refresh = true;
    // Set only by an `Action::Type` below, consumed by the very next refresh,
    // then always cleared — never carried into a tick-driven refresh.
    let mut skip_list = false;
    // Set only by a real Up/Down keypress that moved `ui.selected`, consumed
    // by the very next refresh, then cleared — never by a session appearing
    // in the list, `clamp()`, `follow_focus()`, or a mouse click (out of scope).
    let mut selection_moved = false;
    let (mut cols, mut rows) = (80u16, 24u16);

    loop {
        let showing_overview = overview.paint(&mut painted)?;
        if conversations.active().is_some() {
            refresh_conversation(
                path,
                &mut ui,
                &mut conversations,
                &mut held,
                &mut painted,
                &mut chat_cadence,
                &mut review,
            )?;
            force_refresh = true;
        } else if !showing_overview {
            force_refresh |= poll_herd_documents(&mut documents, &ui, held.is_none(), &mut painted);
        }
        let tick = input_tick(ui.focus);
        if !overview.active()
            && conversations.active().is_none()
            && refresh_cadence.take(Instant::now(), tick, force_refresh)
        {
            force_refresh = false;
            let status_visible = ui.node_status_visible();
            endpoint.update_status(&mut ui.node_status, status_visible, remote.as_deref());
            endpoint.poll_attention(&mut ui);
            let document_size = documents
                .as_mut()
                .and_then(|documents| documents.paint(&mut painted))
                .transpose()?;
            (cols, rows) = document_size.map_or_else(
                || {
                    refresh(
                        path,
                        server,
                        &mut ui,
                        &mut held,
                        &mut painted,
                        &mut shown,
                        skip_list,
                        selection_moved,
                    )
                },
                Ok,
            )?;
            // A composer needs whole pastes too: a key-by-key paste would
            // turn its first newline into Enter and send half of it.
            paste_capture.set(held.is_some() || ui.composing().is_some())?;
            skip_list = false;
            selection_moved = false;
        }

        force_refresh |= check_held_input(&mut ui, &mut held);

        // Only a port that takes lines queues any.
        let due = (path.accepts_lines()
            && (ui.catalog_writes_allowed() || line_in_flight.is_some()))
        .then(|| pump_lines(path, &mut line_sender, &mut line_queue, &mut line_in_flight))
        .flatten();
        let line_outcome = ui.composer.apply_receipts(&mut line_queue);
        if let Some(event) = due {
            ui.notice = line_outcome
                .and_then(|outcome| {
                    crate::workspace::presentation_policy::Policy::recovery().line_notice(outcome)
                })
                .map(str::to_owned)
                .or_else(|| line_notice(event))
                .or(ui.notice.take());
            force_refresh = true;
        }

        let input_wait = if overview.active() || conversations.active().is_some() {
            Duration::from_millis(60)
        } else {
            tick
        };
        if !crossterm::event::poll(input_wait)? {
            continue;
        }
        selection_moved = false;
        let event = crossterm::event::read()?;
        if showing_overview
            && overview.handle(&event, &ui.keymap, || false, || ui.forward_candidates())
        {
            force_refresh = true;
            continue;
        }
        if conversations.active().is_some() {
            if conversation_input(
                endpoint,
                &mut conversations,
                &mut review,
                &file_loading,
                event,
                &ui,
                &mut painted,
            ) {
                return Ok(false);
            }
            continue;
        }
        if documents
            .as_mut()
            .is_some_and(|documents| documents.event(&event, rows.saturating_sub(1), &mut painted))
        {
            force_refresh = true;
            continue;
        }
        if overview.handle(
            &event,
            &ui.keymap,
            || ui.overview_available(),
            || ui.forward_candidates(),
        ) {
            continue;
        }
        let action = match event {
            // Windows delivers Release as well, and acting on both double-fires.
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let before = ui.selected;
                let action = ui.on_key(key);
                selection_moved = ui.selected != before;
                action
            }
            Event::Paste(text) => {
                if ui.compose_paste(&text) {
                    force_refresh = true;
                    continue;
                }
                // Crossterm emits this only after finding the matching end
                // marker; it buffers an unterminated host paste internally.
                let Some((name, _)) = &held else { continue };
                if path.remote_node().is_some() {
                    Action::Type(text.into_bytes())
                } else {
                    match path.request(&Request::MouseState { name: name.clone() }) {
                        Ok(Response::MouseState(state)) => {
                            Action::Type(paste_input(&text, state.bracketed_paste))
                        }
                        other => {
                            ui.notice =
                                Some(format!("{name}: cannot determine paste mode: {other:?}"));
                            Action::Nothing
                        }
                    }
                }
            }
            Event::Mouse(m) => ui.on_mouse(m, cols, rows),
            Event::Resize(_, _) => {
                force_refresh = true;
                continue;
            }
            _ => continue,
        };
        if let Some(reason) = path
            .remote_node()
            .and_then(|_| remote_action_refusal(&ui, cols, &action, &held))
        {
            held = None;
            ui.focus = Focus::List;
            ui.notice = Some(reason.into());
            force_refresh = true;
            continue;
        }
        if !ui.catalog_writes_allowed()
            && matches!(
                action,
                Action::Type(_) | Action::Focus(_) | Action::Kill { .. } | Action::Paste
            )
        {
            ui.notice = Some("session catalog is stale; refresh before acting".into());
            force_refresh = true;
            continue;
        }
        skip_list = matches!(action, Action::Type(_));
        match action {
            Action::Nothing => {}
            Action::Quit => return Ok(false),
            Action::BrowseCluster => return Ok(true),
            Action::Conversation(target) => {
                held = None;
                paste_capture.set(true)?;
                ui.modes.remember(&target, true);
                conversations.activate_supported(target);
                painted.clear();
            }
            Action::Restart if !path.restartable() => {
                ui.notice = Some(format!("restart remuda on {} itself", path.label()));
            }
            Action::Restart => match endpoint.restart(server) {
                Ok(()) => {
                    ui.daemon_gone = None;
                    ui.consecutive_transport_failures = 0;
                    ui.notice = None;
                }
                Err(error) => ui.notice = Some(error),
            },
            Action::Type(bytes) => {
                let failure = held.as_ref().and_then(|(name, hold)| {
                    hold.keys(&bytes).err().map(|error| (name.clone(), error))
                });
                if let Some((name, error)) = failure {
                    input_write_failed(&mut ui, &name, &error, &mut held);
                }
            }
            Action::Start(command) => {
                ui.notice = start(path, &command, pane_size(&ui, cols, rows)).err();
                match ui.sessions.observe(list(path)) {
                    Ok(()) => {}
                    Err(e) if ui.notice.is_none() => ui.notice = Some(e),
                    Err(_) => {}
                }
            }
            Action::Kill { name, instance_id } => {
                ui.notice = kill(path, &name, instance_id).err();
            }
            Action::Focus(name) => reconcile_hold(path, &mut ui, &mut held, &name),
            Action::Scroll(delta) => {
                scroll_selected(&mut ui, delta);
            }
            Action::Copy(name) => copy_screen(path, &mut ui, &name),
            Action::CopySelection(name) => copy_selection(path, &mut ui, &name),
            Action::Paste => {
                paste(path, &mut ui, &mut held);
            }
            Action::SendLine {
                name,
                instance_id,
                bytes,
            } => {
                let notice = queue_line(
                    port,
                    &mut ui.composer,
                    &mut line_sender,
                    &mut line_queue,
                    name,
                    instance_id,
                    bytes,
                );
                ui.notice = Some(notice);
            }
        }
        // Not `painted.clear()`: the frame-vs-`painted` compare in `refresh`
        // already skips the write when a key changed nothing visible — see
        // docs/steps/026. Only the immediate re-check is forced here.
        force_refresh = true;
    }
}

/// Queue a composed line for NAME, or refuse it on a port that takes none.
fn queue_line<P: SessionPort + ?Sized>(
    port: &P,
    composer: &mut LineComposer,
    sender: &mut InputSender,
    queue: &mut InputQueue,
    name: String,
    instance_id: String,
    bytes: Vec<u8>,
) -> String {
    if !port.accepts_lines() {
        return format!("{name}: lines to {} are not available yet", port.label());
    }
    let target = InputTarget {
        remote_node: port.remote_node(),
        name: name.clone(),
        instance_id,
    };
    match composer.enqueue(sender, queue, target, bytes, Instant::now()) {
        Ok(_) => format!("sending line to {name}"),
        Err(error) => format!("{name}: {error}"),
    }
}

fn send_due_line<P: SessionPort + ?Sized>(
    sender: &mut InputSender,
    queue: &mut InputQueue,
    path: &P,
) -> Option<QueueEvent> {
    sender.attempt_due(queue, Instant::now(), |request| {
        path.request_bounded(request, INPUT_SEND_TIMEOUT)
    })
}

/// Move composed lines along: in place for this machine, through the port's
/// background sender for a peer, one line at a time and in order.
fn pump_lines<P: SessionPort + ?Sized>(
    path: &P,
    sender: &mut InputSender,
    queue: &mut InputQueue,
    in_flight: &mut Option<RemoteStarted>,
) -> Option<QueueEvent> {
    if path.remote_node().is_none() {
        return send_due_line(sender, queue, path);
    }
    let now = Instant::now();
    if let Some(started) = in_flight.take() {
        let Some(reply) = path.take_replies().into_iter().next() else {
            *in_flight = Some(started);
            return None;
        };
        return sender.finish_remote(queue, &started, reply, now);
    }
    queue.begin_due(now)?;
    match sender.prepare_remote(queue, now)? {
        Err(event) => event,
        Ok(started) => match path.submit(started.request.clone()) {
            Ok(()) => {
                *in_flight = Some(started);
                None
            }
            Err(error) => sender.finish_remote(queue, &started, Err(error), now),
        },
    }
}

/// What the footer says about a composed line. A retry stays quiet; an
/// uncertain line is reported, never sent again under a new id.
fn line_notice(event: QueueEvent) -> Option<String> {
    match event {
        QueueEvent::Sent { .. } => Some("line sent".into()),
        QueueEvent::RetryScheduled { .. } => None,
        QueueEvent::Uncertain { reason, .. } => Some(format!(
            "delivery uncertain; check the session before resending: {reason}"
        )),
        QueueEvent::Dropped { reason, .. }
        | QueueEvent::Failed { reason, .. }
        | QueueEvent::UnsupportedRequest { reason, .. }
        | QueueEvent::PasteAborted { reason, .. } => Some(format!("line not sent: {reason}")),
        other => Some(format!("line not sent: {other:?}")),
    }
}

fn copy_screen<P: SessionPort + ?Sized>(path: &P, ui: &mut Ui, name: &str) {
    let instance = ui
        .selected()
        .filter(|session| session.name == name)
        .and_then(|session| session.instance_id.clone());
    match capture_styled_for_instance(path, name, instance.as_deref(), 0) {
        Ok((cells, wrapped, _, _, _)) => {
            ui.yank = all_screen_text(&cells, &wrapped);
            ui.notice = Some(format!(
                "copied {} bytes; p pastes into the selected session",
                ui.yank.len()
            ));
        }
        Err(e) => ui.notice = Some(format!("{name}: {e}")),
    }
}

fn copy_selection<P: SessionPort + ?Sized>(path: &P, ui: &mut Ui, name: &str) {
    let offset = ui.scrollback.get(name).map_or(0, |state| state.offset);
    let instance = ui
        .selected()
        .filter(|session| session.name == name)
        .and_then(|session| session.instance_id.clone());
    match capture_styled_for_instance(path, name, instance.as_deref(), offset) {
        Ok((cells, wrapped, _, _, _)) => {
            // Copy-and-cancel, as tmux: the selection has done its job.
            ui.yank = ui.text_selection.take().map_or_else(
                || all_screen_text(&cells, &wrapped),
                |selection| selected_screen_text(&cells, &wrapped, &selection),
            );
            ui.notice = Some(format!(
                "copied {} bytes; p pastes into the selected session",
                ui.yank.len()
            ));
        }
        Err(e) => ui.notice = Some(format!("{name}: {e}")),
    }
}

/// Start a replacement only after the user presses `r` in the gone-daemon
/// state. The child owns the daemon socket and is detached from this terminal.
fn restart_daemon(path: &Path, server: &str) -> Result<(), String> {
    if crate::connection::ipc::connect(path).is_ok() {
        return Ok(());
    }
    if path.exists() && !socket_lock_is_free(path) {
        return Err(format!(
            "daemon lock is still held for {}; wait or quit",
            path.display()
        ));
    }
    let exe = std::env::var_os(super::entry::CLI_ENV)
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(Ok)
        .unwrap_or_else(std::env::current_exe)
        .map_err(|error| format!("cannot find the Remuda CLI: {error}"))?;
    let exe = crate::daemon::executable::companion_or_legacy(exe)
        .map_err(|error| format!("cannot inspect installed daemon: {error}"))?;
    let mut command = std::process::Command::new(exe);
    command
        .args(["-s", server, "daemon"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid() is async-signal-safe and this is a fresh child.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    crate::daemon::own_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot restart daemon: {error}"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if crate::connection::ipc::connect(path).is_ok() {
            return Ok(());
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("cannot check restarted daemon: {error}"))?
        {
            return Err(format!("restarted daemon exited with {status}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(format!(
        "restarted daemon did not answer at {} within five seconds",
        path.display()
    ))
}

fn scroll_state(state: &mut ScrollState, delta: i16) {
    if delta > 0 {
        if state.scroll_direction != 1 {
            state.recent_up_output = 0;
        }
        state.scroll_direction = 1;
        state.offset = state
            .offset
            .saturating_add(delta as usize)
            .min(state.history_rows);
    } else if delta < 0 {
        if state.scroll_direction != -1 {
            state.offset = state.offset.saturating_sub(state.recent_up_output);
            state.recent_up_output = 0;
        }
        state.scroll_direction = -1;
        state.offset = state.offset.saturating_sub(delta.unsigned_abs() as usize);
    }
}

fn scroll_selected(ui: &mut Ui, delta: i16) {
    if let Some(name) = ui.selected().map(|session| session.name.clone()) {
        scroll_state(ui.scrollback.entry(name).or_default(), delta);
    }
}

fn anchor_offset_to_new_history(
    offset: usize,
    previous_total: usize,
    current_total: usize,
    current_rows: usize,
) -> usize {
    crate::terminal::mouse::anchor_offset_to_new_history(
        offset,
        previous_total,
        current_total,
        current_rows,
    )
}

/// Capture at the offset computed from the history total in that capture.
/// Output can arrive between a probe and its corrective capture; retry until
/// the offset and the captured total describe the same screen state.
fn capture_anchored<T>(
    base_offset: usize,
    previous_total: usize,
    mut capture: impl FnMut(usize) -> Result<(T, usize, usize), String>,
) -> Result<(T, usize, usize, usize, usize), String> {
    let mut requested = base_offset;
    for attempt in 0..MAX_ANCHOR_CAPTURES {
        let (value, rows, total) = capture(requested)?;
        let anchored = anchor_offset_to_new_history(base_offset, previous_total, total, rows);
        if anchored == requested {
            return Ok((value, rows, total, anchored, total));
        }
        if attempt + 1 == MAX_ANCHOR_CAPTURES {
            // The captured cells use `requested`, while `total` may already
            // include output that arrived after that offset was chosen. Store
            // the total that corresponds to the captured offset so the next
            // frame accounts for that missed drift exactly once: only the
            // drift `requested` has not absorbed, `anchored - requested`.
            let anchor_total = total.saturating_sub(anchored.saturating_sub(requested));
            return Ok((value, rows, total, requested, anchor_total));
        }
        requested = anchored;
    }
    unreachable!("the bounded anchor loop always returns a capture")
}

/// Keep a scrolled preview on the same history rows as output pushes new rows.
fn capture_preview<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    name: &str,
) -> Result<PreviewCapture, String> {
    let instance = ui
        .selected()
        .filter(|session| session.name == name)
        .and_then(|session| session.instance_id.clone());
    let state = ui.scrollback.entry(name.to_string()).or_default();
    let (capture, history_rows, history_total, anchored, anchor_total) =
        capture_anchored(state.offset, state.anchor_total, |offset| {
            let (cells, wrapped, cursor, rows, total) =
                capture_styled_for_instance(path, name, instance.as_deref(), offset)?;
            Ok(((cells, wrapped, cursor), rows, total))
        })?;
    let (cells, wrapped, cursor) = capture;
    state.offset = anchored;
    if state.scroll_direction == 1 {
        state.recent_up_output = state
            .recent_up_output
            .saturating_add(history_total.saturating_sub(state.history_total));
    }
    state.history_rows = history_rows;
    state.history_total = history_total;
    state.anchor_total = anchor_total;
    Ok((cells, wrapped, cursor))
}

fn check_held_input<K: KeyStream>(ui: &mut Ui, held: &mut Option<(String, K)>) -> bool {
    if let Some((name, error)) = held
        .as_ref()
        .and_then(|(name, keys)| keys.check().err().map(|error| (name.clone(), error)))
    {
        input_write_failed(ui, &name, &error, held);
        return true;
    }
    false
}

fn input_write_failed<T>(ui: &mut Ui, name: &str, error: &std::io::Error, held: &mut Option<T>) {
    let message = if error.kind() == std::io::ErrorKind::BrokenPipe {
        format!("{name}: input pipe closed ({error})")
    } else {
        format!("{name}: input stuck; this key batch may not have been delivered (a large paste may be cut mid-way; check the session) ({error})")
    };
    ui.notice = Some(message);
    ui.focus = Focus::List;
    *held = None;
}

fn paste<P: SessionPort + ?Sized>(path: &P, ui: &mut Ui, held: &mut Option<(String, P::Keys)>) {
    if ui.yank.is_empty() {
        ui.notice = Some("kill ring is empty".into());
    } else if let Some((name, hold)) = &*held {
        if let Err(e) = hold.keys(ui.yank.as_bytes()) {
            let name = name.clone();
            input_write_failed(ui, &name, &e, held);
        }
    } else if let Some(name) = ui.selected().map(|session| session.name.clone()) {
        match path.request(&Request::Send {
            name: name.clone(),
            bytes: ui.yank.as_bytes().to_vec(),
        }) {
            Ok(Response::Ok) => {}
            Ok(Response::Error(reason)) => ui.notice = Some(reason),
            other => ui.notice = Some(format!("{other:?}")),
        }
    }
}

/// [`Action::Focus`]`(name)` just fired. Already held: no-op. A different
/// name: drop the stale hold (its `Drop` is the detach) and take the new one
/// immediately — `refresh` must never be the one to notice. See docs/steps/030.
fn reconcile_hold<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    held: &mut Option<(String, P::Keys)>,
    name: &str,
) {
    if held.as_ref().is_some_and(|(held, _)| held == name) {
        return;
    }
    *held = None;
    *held = take(path, ui);
}

/// Take the exclusive hold focus needs, or say why not and stay on the list.
/// The refusal is the daemon's — a session someone else attached is refused
/// there, not here, so a second viewer over any transport is refused too.
fn take<P: SessionPort + ?Sized>(path: &P, ui: &mut Ui) -> Option<(String, P::Keys)> {
    let Some((name, instance)) = ui
        .selected()
        .map(|s| (s.name.clone(), s.instance_id.clone()))
    else {
        ui.focus = Focus::List;
        return None;
    };
    match path.hold_instance(&name, instance.as_deref()) {
        Ok(hold) => Some((name, hold)),
        Err(e) => {
            ui.notice = Some(format!("{name}: {e}"));
            ui.focus = Focus::List;
            None
        }
    }
}

/// A transport failure and a daemon `Response::Error` are both real answers —
/// `start`/`kill` already say so this way; see docs/steps/021 for why the herd list
/// and the styled capture used to say it a different, worse way instead.
fn list<P: SessionPort + ?Sized>(path: &P) -> Result<Vec<SessionSummary>, String> {
    match path.request(&Request::List) {
        Ok(Response::Sessions(sessions)) => Ok(sessions),
        Ok(Response::Error(reason)) => Err(reason),
        other => Err(format!("{other:?}")),
    }
}

fn daemon_failure_marks_gone(consecutive: u8, definitive: bool) -> bool {
    definitive || consecutive >= DAEMON_FAILURES_BEFORE_GONE
}

fn record_daemon_probe_failure<P: SessionPort + ?Sized>(
    path: &P,
    ui: &mut Ui,
    list_error: String,
    probe_error: std::io::Error,
) {
    let (definitive, busy_refusal) = path.probe_verdict(&probe_error);
    if !definitive {
        if busy_refusal {
            ui.consecutive_transport_failures = 0;
        } else {
            ui.consecutive_transport_failures = ui.consecutive_transport_failures.saturating_add(1);
        }
    }
    if daemon_failure_marks_gone(ui.consecutive_transport_failures, definitive) {
        ui.daemon_gone = Some(path.label());
        ui.notice = None;
        ui.focus = Focus::List;
        ui.mode = Mode::Browse;
        ui.visual = false;
        ui.text_selection = None;
    } else {
        ui.notice = Some(list_error);
    }
}

/// The "*sessions*" buffer's content, refreshed at WIDTH and fetched in one
/// `Eval` round trip (`script/presentation/session_list.lua`'s `remuda._refresh_sessions_buffer`, then
/// `remuda.buffer.new("*sessions*"):get()`).
fn sessions_buffer_lines<P: SessionPort + ?Sized>(
    path: &P,
    width: u16,
    selected: usize,
    selected_name: Option<&str>,
) -> Result<(usize, Vec<String>, Vec<String>), String> {
    let selected_name = selected_name.map_or_else(|| "nil".to_string(), mcp::lua_string);
    let code = format!(
        "remuda._refresh_sessions_buffer({width}, {selected}, {selected_name}); return remuda.buffer.new('*sessions*'):get()"
    );
    match path.request(&Request::Eval { code, name: None }) {
        Ok(Response::Value(text)) => parse_sessions_buffer(&text),
        Ok(Response::Error(reason)) => Err(reason),
        other => Err(format!("{other:?}")),
    }
}

/// Decode Lua's private sessions-buffer header. The body stays ordinary
/// newline-separated styled text; only the row grouping crosses the boundary.
fn parse_sessions_buffer(text: &str) -> Result<(usize, Vec<String>, Vec<String>), String> {
    let mut lines = text.split('\n');
    let rows = lines
        .next()
        .and_then(|line| line.strip_prefix('\x1e'))
        .and_then(|rows| rows.parse::<usize>().ok())
        .filter(|rows| *rows > 0)
        .ok_or_else(|| "invalid sessions-buffer layout contract".to_string())?;
    let body: Vec<_> = lines.collect();
    let (order, body) = match body.first().and_then(|line| line.strip_prefix('\x1f')) {
        Some(names) => (names.split('\t').map(str::to_string).collect(), &body[1..]),
        None => (Vec::new(), body.as_slice()),
    };
    Ok((
        rows,
        body.iter().map(|line| (*line).to_string()).collect(),
        order,
    ))
}

/// Apply Lua's optional ordering header while retaining every live session
/// exactly once. Names absent from the header deliberately keep their daemon
/// order at the end, which makes a partial hook safe.
fn apply_session_order(ui: &mut Ui, selected_name: Option<&str>, order: &[String]) {
    if order.is_empty() {
        return;
    }
    let mut sessions = std::mem::take(ui.sessions.presentation_rows_mut());
    let mut ordered = Vec::with_capacity(sessions.len());
    for name in order {
        if let Some(index) = sessions.iter().position(|session| session.name == *name) {
            ordered.push(sessions.remove(index));
        }
    }
    ordered.append(&mut sessions);
    *ui.sessions.presentation_rows_mut() = ordered;
    ui.selected = selected_name
        .and_then(|name| ui.sessions.iter().position(|session| session.name == name))
        .unwrap_or(ui.selected);
    ui.clamp();
}

/// What the window shows — a real session, a script's own buffer, or
/// nothing — parsed from `remuda._sync_window_shown`'s return string.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ShownTarget {
    Session(String),
    Buffer(String),
}

/// Reconciles the window with NAME, the session Rust wants to auto-follow.
/// SELECTION_CHANGED is the only thing allowed to reclaim the window from a
/// buffer a script explicitly showed — a bare tick must leave one alone.
fn window_shown_session<P: SessionPort + ?Sized>(
    path: &P,
    name: Option<&str>,
    selection_changed: bool,
) -> Result<Option<ShownTarget>, String> {
    let target = name.map_or_else(|| "nil".to_string(), mcp::lua_string);
    let code = format!("return remuda._sync_window_shown({target}, {selection_changed})");
    match path.request(&Request::Eval { code, name: None }) {
        Ok(Response::Value(shown)) => Ok(parse_shown_target(&shown)),
        Ok(Response::Error(reason)) => Err(reason),
        other => Err(format!("{other:?}")),
    }
}

/// `remuda._sync_window_shown`'s string, unwrapped: `"nil"`, `"session:<name>"`,
/// or `"buffer:<name>"` — an unrecognized shape falls back to `None`.
fn parse_shown_target(text: &str) -> Option<ShownTarget> {
    text.strip_prefix("session:")
        .map(|name| ShownTarget::Session(name.to_string()))
        .or_else(|| {
            text.strip_prefix("buffer:")
                .map(|name| ShownTarget::Buffer(name.to_string()))
        })
}

/// Rows of cells, each row's soft-wrap flag, and the cursor.
type StyledCapture = (Vec<Vec<StyledCell>>, Vec<bool>, Cursor, usize, usize);
type PreviewCapture = (Vec<Vec<StyledCell>>, Vec<bool>, Cursor);

/// Styled counterpart of the (now unused) plain `capture` — see docs/steps/020,
/// 021. The wire carries runs, expanded back to cells here — see docs/steps/022.
/// The cursor rides the same round trip — see docs/steps/027.
#[cfg(test)]
fn capture_styled<P: SessionPort + ?Sized>(
    path: &P,
    name: &str,
    scrollback: usize,
) -> Result<StyledCapture, String> {
    capture_styled_for_instance(path, name, None, scrollback)
}

fn capture_styled_for_instance<P: SessionPort + ?Sized>(
    path: &P,
    name: &str,
    expected: Option<&str>,
    scrollback: usize,
) -> Result<StyledCapture, String> {
    let frame = crate::session::preview::decode_capture(
        path.capture_instance(name, expected, scrollback),
        expected,
        crate::session::preview::CaptureIdentity::TrustedLocalLegacy,
        crate::session::preview::PreviewOutput::Terminal,
        path.remote_node().is_some(),
    )
    .map_err(|error| error.to_string())?;
    Ok((
        frame.cells,
        frame.wrapped,
        frame.cursor,
        frame.scrollback_len,
        frame.scrollback_total,
    ))
}

fn all_screen_text(cells: &[Vec<StyledCell>], wrapped: &[bool]) -> String {
    cells
        .iter()
        .enumerate()
        .map(|(row_index, row)| {
            let text = row
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .trim_end()
                .to_string();
            (row_index, text)
        })
        .fold(String::new(), |mut text, (row_index, row)| {
            text.push_str(&row);
            if !wrapped.get(row_index).copied().unwrap_or(false) {
                text.push('\n');
            }
            text
        })
        .trim_end_matches('\n')
        .to_string()
}

fn selected_screen_text(
    cells: &[Vec<StyledCell>],
    wrapped: &[bool],
    selection: &TextSelection,
) -> String {
    let (start, end) =
        if (selection.start.row, selection.start.col) <= (selection.end.row, selection.end.col) {
            (selection.start, selection.end)
        } else {
            (selection.end, selection.start)
        };
    (start.row..=end.row)
        .filter_map(|row_index| cells.get(row_index).map(|row| (row_index, row)))
        .map(|(row_index, row)| {
            let from = if row_index == start.row { start.col } else { 0 };
            let to = if row_index == end.row {
                end.col.saturating_add(1)
            } else {
                row.len()
            };
            let text = row
                .iter()
                .skip(from.min(row.len()))
                .take(to.saturating_sub(from).min(row.len().saturating_sub(from)))
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .trim_end()
                .to_string();
            (row_index, text)
        })
        .fold(String::new(), |mut text, (row_index, row)| {
            text.push_str(&row);
            if row_index != end.row && !wrapped.get(row_index).copied().unwrap_or(false) {
                text.push('\n');
            }
            text
        })
}

/// A shown buffer's counterpart to `capture_styled` — same `Eval`/`Value`
/// round trip `sessions_buffer_lines` already uses, not a new wire path.
/// Plain text, one default-styled cell per char; no cursor, always hidden.
fn capture_buffer<P: SessionPort + ?Sized>(
    path: &P,
    name: &str,
) -> Result<(Vec<Vec<StyledCell>>, Cursor), String> {
    let code = format!("return remuda.buffer.new({}):get()", mcp::lua_string(name));
    let text = match path.request(&Request::Eval { code, name: None }) {
        Ok(Response::Value(text)) => text,
        Ok(Response::Error(reason)) => return Err(reason),
        other => return Err(format!("{other:?}")),
    };
    let hidden = Cursor {
        row: 0,
        col: 0,
        visible: false,
    };
    let rows = text
        .split('\n')
        .map(|line| {
            line.chars()
                .map(|ch| StyledCell {
                    text: ch.to_string(),
                    ..Default::default()
                })
                .collect()
        })
        .collect();
    Ok((rows, hidden))
}

/// A session started here begins at its panel size; later panel changes resize
/// the PTY through the same path.
fn start<P: SessionPort + ?Sized>(path: &P, command: &str, size: Size) -> Result<(), String> {
    let request = Request::New {
        name: None,
        command: command.split_whitespace().map(str::to_string).collect(),
        size,
        cwd: None,
        env: None,
    };
    match path.request(&request) {
        Ok(Response::Value(_)) => Ok(()),
        Ok(Response::Error(reason)) => Err(reason),
        other => Err(format!("{other:?}")),
    }
}

fn resize<P: SessionPort + ?Sized>(
    path: &P,
    name: &str,
    instance: Option<&str>,
    size: Size,
) -> Result<(), String> {
    match path.resize_instance(name, instance, size) {
        Ok(Response::Ok) => Ok(()),
        Ok(Response::Error(reason)) => Err(reason),
        Ok(Response::WrongInstance) => Err("session instance changed; select again".into()),
        Ok(Response::RemoteControlDisabled) => {
            Err("remote resizing is disabled on this node".into())
        }
        other => Err(format!("{other:?}")),
    }
}

/// A peer only closes a confirmed close bound to the instance the user saw.
fn kill<P: SessionPort + ?Sized>(
    path: &P,
    name: &str,
    instance_id: Option<String>,
) -> Result<(), String> {
    let remote = path.remote_node().is_some();
    let request = Request::Close {
        name: name.to_string(),
        instance_id: if remote { instance_id } else { None },
        confirm: remote.then_some(true),
    };
    match path.request(&request) {
        Ok(Response::Ok) => Ok(()),
        Ok(Response::Error(reason)) => Err(reason),
        other => Err(format!("{other:?}")),
    }
}

/// HOME and XDG_STATE_HOME pointed at one directory until dropped.
#[cfg(all(test, unix))]
struct ScratchEnv {
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: [(&'static str, Option<std::ffi::OsString>); 2],
}

#[cfg(all(test, unix))]
impl ScratchEnv {
    fn new(dir: &std::path::Path) -> Self {
        let lock = crate::test_support::PROCESS_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved = ["HOME", "XDG_STATE_HOME"].map(|key| (key, std::env::var_os(key)));
        for (key, _) in &saved {
            std::env::set_var(key, dir);
        }
        Self { _lock: lock, saved }
    }
}

#[cfg(all(test, unix))]
impl Drop for ScratchEnv {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Stops the session hosts a test daemon started (#713).
#[cfg(test)]
#[path = "../../../tests/daemon_support/hosts.rs"]
mod test_hosts;

/// Starts a private daemon at `path` and returns once it answers. The guard
/// stops, on drop, the session hosts started under `dir`: they outlive the
/// in-process daemon, which itself lives until the test binary exits.
#[cfg(test)]
#[must_use = "dropping it stops the daemon's session hosts at once"]
fn serve_in_scratch(dir: &std::path::Path, path: &std::path::Path) -> test_hosts::HostSweep {
    use remuda_core::protocol::Request;
    #[cfg(unix)]
    use remuda_core::protocol::Response;
    use std::time::{Duration, Instant};

    // The daemon reads cluster state under HOME/XDG_STATE_HOME while it starts:
    // point both at scratch, under the lock every env-swapping test holds (#661).
    #[cfg(unix)]
    let scratch_env = ScratchEnv::new(&dir.join("home"));
    #[cfg(not(unix))]
    let _ = dir;
    let serving = path.to_path_buf();
    std::thread::spawn(move || {
        if let Err(error) = crate::daemon::serve(&serving) {
            eprintln!("fixture daemon at {}: {error}", serving.display());
        }
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    // Served, not just connectable: the listener task reads the env after bind.
    while crate::connection::local::request(path, &Request::List).is_err() {
        assert!(
            Instant::now() < deadline,
            "private test daemon did not start"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    #[cfg(unix)]
    drop(scratch_env);
    #[cfg(unix)]
    assert!(
        matches!(
            crate::connection::local::request(
                path,
                &Request::ClusterListener(remuda_core::protocol::ListenerOp::Status)
            ),
            Ok(Response::ClusterListenerStatus(
                remuda_core::protocol::ListenerStatus::Off
            ))
        ),
        "the test daemon read cluster state outside its scratch directory"
    );
    test_hosts::HostSweep::new(dir)
}

#[cfg(test)]
mod port_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod keybindings_adopter_tests {
    use super::*;

    fn remapped() -> Ui {
        let sessions = vec![SessionSummary {
            id: "synthetic".into(),
            name: "test".into(),
            instance_id: Some("synthetic-instance".into()),
            output_version: Some(0),
            alive: true,
            idle: Duration::ZERO,
            output_idle: Some(Duration::ZERO),
            size: Size::new(80, 24),
            attached: false,
            human_idle: None,
            mouse_tracking: false,
            unavailable: false,
            remote_input_disabled: false,
            team: None,
            program_status: None,
            program_title: None,
            program_status_age_ms: None,
        }];
        let mut ui = Ui::new(sessions, "sh", None);
        ui.set_keymap(crate::terminal::keybindings::Snapshot::from_json(r#"{"generation":2,"ready":true,"rows":[{"context":"session.list.browse","key":"M-l","action":"session.toggle_list","help":"list"}]}"#).unwrap());
        ui
    }

    #[test]
    fn keybindings_adopter_uses_remap_only_in_browse() {
        let mut ui = remapped();
        ui.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(ui.list_visible);
        ui.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT));
        assert!(!ui.list_visible);
        ui.visual = true;
        ui.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(!ui.list_visible);
        ui.visual = false;
        ui.focus = Focus::Session;
        assert_eq!(
            ui.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
            Action::Type(b"l".to_vec())
        );
        ui.focus = Focus::List;
        ui.mode = Mode::Prompt(String::new());
        ui.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert_eq!(ui.mode, Mode::Prompt("l".into()));
    }

    #[test]
    fn keybindings_adopter_help_uses_the_dispatch_snapshot() {
        let mut ui = remapped();
        // A populated browse list uses the effective help in both layouts.
        ui.notice = None;
        assert!(footer(&ui, "test", false, 80, 180).contains("M-l list"));
        assert!(footer(&ui, "test", true, 63, 180).contains("M-l list"));
        assert_eq!(
            ui.keymap.help(crate::terminal::keybindings::LIST_CONTEXT),
            "M-l list"
        );
        ui.keymap.diagnostic = Some("bad init.lua".into());
        assert!(footer(&ui, "test", false, 80, 180).contains("bad init.lua"));
    }
}

#[cfg(test)]
mod composer_tests {
    use super::*;

    fn summary(name: &str, alive: bool) -> SessionSummary {
        SessionSummary {
            id: format!("id-{name}"),
            name: name.into(),
            instance_id: Some(format!("instance-{name}")),
            output_version: Some(0),
            alive,
            idle: Duration::ZERO,
            output_idle: Some(Duration::ZERO),
            size: Size::new(80, 24),
            attached: false,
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

    fn ui() -> Ui {
        let mut ui = Ui::new(
            vec![
                summary("agent", true),
                summary("shell", true),
                summary("gone", false),
            ],
            "sh",
            None,
        );
        ui.set_keymap(crate::test_support::keymap(""));
        ui
    }

    fn press(ui: &mut Ui, code: KeyCode) -> Action {
        ui.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(ui: &mut Ui, text: &str) -> Vec<Action> {
        text.chars().map(|c| press(ui, KeyCode::Char(c))).collect()
    }

    #[test]
    fn session_open_policy_applies_to_browse_enter_only() {
        let fixture = crate::test_support::TestPolicyFile::new("tui-open");
        let path = &fixture.0;
        std::fs::write(path, "return 'session.open_chat'").unwrap();
        let configured = || {
            let mut user = ui();
            user.inbox_available = true;
            user.session_open_policy =
                crate::workspace::presentation_policy::Policy::new(Some(path.clone()));
            user
        };

        for (source, expected) in include!("../../../tests/fixtures/session_open_cases.inc") {
            std::fs::write(path, source).unwrap();
            let mut case = configured();
            assert_eq!(
                matches!(press(&mut case, KeyCode::Enter), Action::Conversation(_)),
                expected,
                "{source}"
            );
        }
        let mut returning = configured();
        let target = returning.current_session_target().unwrap();
        returning.modes.remember(&target, true);
        std::fs::write(
            path,
            "if event.has_previous_mode and event.was_chat then return 'session.open_chat' end",
        )
        .unwrap();
        assert!(matches!(
            press(&mut returning, KeyCode::Enter),
            Action::Conversation(_)
        ));
        std::fs::write(path, "return 'session.open_chat'").unwrap();
        let mut browse = configured();
        assert!(matches!(press(&mut browse, KeyCode::Enter),
            Action::Conversation(target) if target.name == "agent" && target.instance == "instance-agent"
        ));
        assert_eq!(browse.focus, Focus::List);

        let mut compose = configured();
        assert_eq!(press(&mut compose, KeyCode::Char('m')), Action::Nothing);
        type_text(&mut compose, "hello");
        assert!(matches!(
            press(&mut compose, KeyCode::Enter),
            Action::SendLine { .. }
        ));

        let mut terminal = configured();
        assert_eq!(
            press(&mut terminal, KeyCode::Char('i')),
            Action::Focus("agent".into())
        );
        assert!(!matches!(
            press(&mut terminal, KeyCode::Enter),
            Action::Conversation(_)
        ));

        let mut unavailable = configured();
        unavailable.inbox_available = false;
        assert_eq!(
            press(&mut unavailable, KeyCode::Enter),
            Action::Focus("agent".into())
        );
        std::fs::write(path, "return 'default'").unwrap();
        assert_eq!(
            press(&mut browse, KeyCode::Enter),
            Action::Focus("agent".into())
        );
    }

    #[test]
    fn composing_writes_nothing_to_the_session_until_enter_sends_one_line() {
        let mut ui = ui();
        assert_eq!(press(&mut ui, KeyCode::Char('m')), Action::Nothing);
        assert_eq!(ui.composing(), Some("agent"));
        let typed = type_text(&mut ui, "hello world");
        assert!(typed.iter().all(|action| *action == Action::Nothing));
        assert_eq!(ui.compose_text(), "hello world");
        assert_eq!(
            press(&mut ui, KeyCode::Enter),
            Action::SendLine {
                name: "agent".into(),
                instance_id: "instance-agent".into(),
                bytes: b"hello world\r".to_vec(),
            }
        );
        assert_eq!(
            ui.compose_text(),
            "hello world",
            "the draft stays visible before ACK"
        );
        assert_eq!(ui.composing(), Some("agent"), "the composer stays open");
    }

    #[test]
    fn composer_never_carries_a_draft_to_a_replacement_instance() {
        let mut ui = ui();
        press(&mut ui, KeyCode::Char('m'));
        type_text(&mut ui, "original draft");
        press(&mut ui, KeyCode::Esc);
        ui.sessions.presentation_rows_mut()[0].instance_id = Some("replacement".into());
        press(&mut ui, KeyCode::Char('m'));
        assert_eq!(ui.compose_text(), "");
        press(&mut ui, KeyCode::Esc);
        ui.sessions.presentation_rows_mut()[0].instance_id = Some("instance-agent".into());
        press(&mut ui, KeyCode::Char('m'));
        assert_eq!(ui.compose_text(), "original draft");
    }

    #[test]
    fn leaving_the_composer_keeps_each_sessions_draft() {
        let mut ui = ui();
        press(&mut ui, KeyCode::Char('m'));
        type_text(&mut ui, "half");
        let back = ui.on_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
        assert_eq!(back, Action::Nothing);
        assert_eq!(ui.focus, Focus::List);
        assert_eq!(ui.composing(), None);

        press(&mut ui, KeyCode::Down);
        press(&mut ui, KeyCode::Char('m'));
        assert_eq!(ui.composing(), Some("shell"));
        assert_eq!(ui.compose_text(), "");
        type_text(&mut ui, "other");
        ui.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        press(&mut ui, KeyCode::Up);
        press(&mut ui, KeyCode::Char('m'));
        assert_eq!(ui.composing(), Some("agent"));
        assert_eq!(ui.compose_text(), "half");
    }

    #[test]
    fn raw_focus_closes_the_composer_and_sends_keys_again() {
        let mut ui = ui();
        press(&mut ui, KeyCode::Char('m'));
        type_text(&mut ui, "draft");
        ui.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(
            press(&mut ui, KeyCode::Enter),
            Action::Focus("agent".into())
        );
        assert_eq!(ui.composing(), None);
        assert_eq!(
            press(&mut ui, KeyCode::Char('x')),
            Action::Type(b"x".to_vec())
        );
        // The unsent draft is still there for the next `m`.
        ui.on_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
        press(&mut ui, KeyCode::Char('m'));
        assert_eq!(ui.compose_text(), "draft");
    }

    #[test]
    fn ended_session_has_no_composer() {
        let mut ui = ui();
        press(&mut ui, KeyCode::Down);
        press(&mut ui, KeyCode::Down);
        assert_eq!(press(&mut ui, KeyCode::Char('m')), Action::Nothing);
        assert_eq!(ui.composing(), None);
        assert!(ui.notice.as_deref().unwrap().contains("exited"));
    }

    #[test]
    fn paste_goes_into_the_draft_whole() {
        let mut ui = ui();
        assert!(!ui.compose_paste("ignored"));
        press(&mut ui, KeyCode::Char('m'));
        assert!(ui.compose_paste("line one\nline two"));
        assert_eq!(ui.compose_text(), "line one\nline two");
    }

    #[test]
    fn footer_shows_the_draft_and_the_target() {
        let mut ui = ui();
        press(&mut ui, KeyCode::Char('m'));
        type_text(&mut ui, "hi");
        let footer = footer(&ui, "test", false, 80, 80);
        assert!(footer.starts_with("✎ agent › hi"));
    }

    #[test]
    fn a_composed_line_is_one_idempotent_input_line_request() {
        let mut sender = InputSender::with_client_id([7; 16]);
        let mut queue = InputQueue::default();
        let target = InputTarget {
            remote_node: None,
            name: "agent".into(),
            instance_id: "instance-agent".into(),
        };
        sender
            .enqueue_line(&mut queue, target, b"hello\r".to_vec(), Instant::now())
            .unwrap();
        let mut sent = Vec::new();
        let event = sender.attempt_due(&mut queue, Instant::now(), |request| {
            sent.push(request.clone());
            Ok(Response::Ack { duplicate: false })
        });
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            &sent[0],
            Request::InputLine { name, instance_id, seq: 1, bytes, .. }
                if name == "agent" && instance_id == "instance-agent" && bytes == b"hello\r"
        ));
        assert_eq!(line_notice(event.unwrap()).as_deref(), Some("line sent"));
    }

    /// A node that takes no lines yet, as a cluster peer is until #779.
    struct NoLinesPort;

    struct NoKeys;

    impl KeyStream for NoKeys {
        fn keys(&self, _bytes: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl SessionPort for NoLinesPort {
        type Keys = NoKeys;

        fn request(&self, _request: &Request) -> std::io::Result<Response> {
            panic!("a refused line must never reach the node")
        }

        fn hold(&self, _name: &str) -> std::io::Result<NoKeys> {
            Ok(NoKeys)
        }

        fn probe(&self) -> std::io::Result<()> {
            Ok(())
        }

        fn probe_verdict(&self, _error: &std::io::Error) -> (bool, bool) {
            (false, false)
        }

        fn label(&self) -> String {
            "node peer".into()
        }

        fn accepts_lines(&self) -> bool {
            false
        }
    }

    #[test]
    fn a_port_that_takes_no_lines_refuses_m_and_queues_nothing() {
        let mut sender = InputSender::with_client_id([7; 16]);
        let mut queue = InputQueue::default();
        let notice = queue_line(
            &NoLinesPort,
            &mut Default::default(),
            &mut sender,
            &mut queue,
            "agent".into(),
            "instance-agent".into(),
            b"hello\r".to_vec(),
        );
        assert_eq!(notice, "agent: lines to node peer are not available yet");
        assert_eq!(queue.items().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_local_line_keeps_its_one_second_bound_when_the_daemon_never_answers() {
        use interprocess::local_socket::traits::ListenerExt as _;
        let path = std::env::temp_dir().join(format!(
            "remuda-tui-line-bound-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let listener = crate::connection::ipc::listen(&path).unwrap();
        let server = std::thread::spawn(move || {
            let _stream = listener.incoming().next().unwrap().unwrap();
            std::thread::sleep(Duration::from_secs(4));
        });
        let mut sender = InputSender::with_client_id([7; 16]);
        let mut queue = InputQueue::default();
        let notice = queue_line(
            path.as_path(),
            &mut Default::default(),
            &mut sender,
            &mut queue,
            "agent".into(),
            "instance-agent".into(),
            b"hello\r".to_vec(),
        );
        assert_eq!(notice, "sending line to agent");
        let started = Instant::now();
        let event = send_due_line(&mut sender, &mut queue, &path);
        // INPUT_SEND_TIMEOUT is 1 s; the unbounded default would wait 10 s.
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert!(event.is_some());
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod peer_view_fit_acceptance {
    use super::*;
    use remuda_core::workspace::session_view::{SessionView, ViewEntry};
    use std::time::Duration;

    fn session(name: &str, id: &str) -> SessionSummary {
        SessionSummary {
            id: format!("id-{name}"),
            name: name.into(),
            instance_id: Some(id.into()),
            output_version: None,
            alive: true,
            idle: Duration::ZERO,
            output_idle: None,
            size: Size::new(80, 24),
            attached: false,
            human_idle: None,
            mouse_tracking: false,
            unavailable: false,
            program_status: None,
            program_title: None,
            program_status_age_ms: None,
            remote_input_disabled: false,
            team: None,
        }
    }
    fn lua_view(compact: bool) -> SessionView {
        let lua = mlua::Lua::new();
        let remuda = lua.create_table().unwrap();
        remuda
            .set("_registry", lua.create_table().unwrap())
            .unwrap();
        lua.globals().set("remuda", remuda).unwrap();
        crate::test_support::install_tools(&lua).unwrap();
        lua.globals().set("compact", compact).unwrap();
        let view: mlua::Table = lua.load(r#"
            remuda.session_order = function(rows) return {{name='한글', depth=1}} end
            remuda.session_list_decorate = function(row)
                return { layout=compact and 'compact' or 'stacked', description='codex' }
            end
            return remuda._render_sessions_snapshot({{name='한글', instance_id='b', alive=true}}, 20, '한글', 'b')
        "#).eval().unwrap();
        let entries: mlua::Table = view.get("entries").unwrap();
        let entries = entries
            .sequence_values::<mlua::Table>()
            .map(|entry| {
                let entry = entry.unwrap();
                let lines: mlua::Table = entry.get("lines").unwrap();
                ViewEntry {
                    name: entry.get("name").unwrap(),
                    instance_id: entry.get("instance_id").unwrap(),
                    lines: lines
                        .sequence_values::<String>()
                        .map(Result::unwrap)
                        .collect(),
                }
            })
            .collect();
        SessionView::new(
            vec![session("한글", "b")],
            view.get("height").unwrap(),
            entries,
        )
    }
    #[test]
    fn rendered_peer_rows_cannot_replace_catalog_authority() {
        struct RenderedPeer(SessionView);
        impl SessionPort for RenderedPeer {
            type Keys = crate::connection::local::Hold;

            fn request(&self, _: &Request) -> std::io::Result<Response> {
                unreachable!("only the rendered view is requested")
            }

            fn hold(&self, _: &str) -> std::io::Result<Self::Keys> {
                unreachable!("display never attaches")
            }

            fn probe(&self) -> std::io::Result<()> {
                unreachable!("display never probes")
            }

            fn probe_verdict(&self, _: &std::io::Error) -> (bool, bool) {
                unreachable!("display never probes")
            }

            fn label(&self) -> String {
                "peer".into()
            }

            fn has_lua(&self) -> bool {
                false
            }

            fn session_list_view(&self, _: u16, _: Option<(&str, &str)>) -> Option<SessionView> {
                Some(self.0.clone())
            }
        }

        let a = session("alpha", "a");
        let mut b = session("beta", "b");
        let rendered = RenderedPeer(SessionView::new(
            vec![a.clone(), b.clone()],
            1,
            vec![
                ViewEntry {
                    name: "beta".into(),
                    instance_id: "b".into(),
                    lines: vec!["beta".into()],
                },
                ViewEntry {
                    name: "alpha".into(),
                    instance_id: "a".into(),
                    lines: vec!["alpha".into()],
                },
            ],
        ));
        b.unavailable = true;
        let mut ui = Ui::new(vec![a, b], "sh", None);
        refresh_list_text(&rendered, &mut ui, 80, Some("beta"));
        assert_eq!(ui.sessions[0].name, "beta");
        assert_eq!(ui.selected, 0);
        assert_eq!(
            ui.session_state("beta", Some("b")),
            SelectedSession::Unavailable(0)
        );
    }

    #[test]
    fn duplicate_names_block_ui_focus_composer_and_confirmation() {
        let mut ui = Ui::new(
            vec![session("proof", "first"), session("proof", "second")],
            "sh",
            None,
        );
        ui.selected = 1;
        assert_eq!(ui.focus_session(), Action::Nothing);
        assert_eq!(ui.focus, Focus::List);
        assert_eq!(ui.open_composer(), Action::Nothing);
        assert_eq!(ui.focus, Focus::List);
        assert_eq!(ui.kill_selected(), Action::Nothing);
        assert_eq!(ui.mode, Mode::Browse);
        assert!(ui
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("duplicate")));
    }

    #[test]
    fn confirmation_carries_exact_instance_and_rejects_later_duplicates() {
        let mut ui = Ui::new(vec![session("proof", "second")], "sh", None);
        assert_eq!(
            ui.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Action::Nothing
        );
        let action = ui.on_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert_eq!(
            action,
            Action::Kill {
                name: "proof".into(),
                instance_id: Some("second".into())
            }
        );
        assert_eq!(
            ui.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Action::Nothing
        );
        ui.sessions
            .presentation_rows_mut()
            .insert(0, session("proof", "first"));
        assert_eq!(
            ui.on_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            Action::Nothing
        );
        assert!(ui
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("changed")));
    }

    #[test]
    fn ambiguous_peer_name_never_selects_a_name_only_preview() {
        struct Peer;
        impl remuda_client_core::peer::PeerLink for Peer {
            fn send(&self, _: &Request, _: Duration) -> std::io::Result<Response> {
                Ok(Response::Sessions(vec![]))
            }
        }
        let port = super::RemotePort::with_link("peer", std::sync::Arc::new(Peer));
        let mut ui = Ui::new(
            vec![session("proof", "first"), session("proof", "second")],
            "sh",
            None,
        );
        let mut shown = Some(ShownTarget::Session("proof".into()));
        sync_shown_session(&port, &mut ui, &mut shown, false);
        assert!(shown.is_none());
    }

    #[test]
    fn confirmed_close_sends_the_confirmed_instance_without_name_lookup() {
        struct Peer(std::sync::Mutex<Vec<Request>>);
        impl remuda_client_core::peer::PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> std::io::Result<Response> {
                self.0.lock().unwrap().push(request.clone());
                match request {
                    Request::List => Ok(Response::Sessions(vec![])),
                    _ => Ok(Response::Ok),
                }
            }
        }
        let peer = std::sync::Arc::new(Peer(std::sync::Mutex::new(vec![])));
        let port = super::RemotePort::with_link("peer", peer.clone());
        let mut ui = Ui::new(vec![session("proof", "second")], "sh", None);
        assert_eq!(
            ui.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            Action::Nothing
        );
        let Action::Kill { name, instance_id } =
            ui.on_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
        else {
            panic!("missing close action");
        };
        // A name lookup here would pick this newly inserted first row instead.
        ui.sessions
            .presentation_rows_mut()
            .insert(0, session("proof", "first"));
        kill(&port, &name, instance_id).unwrap();
        assert!(peer.0.lock().unwrap().iter().any(|request| matches!(request, Request::Close { name, instance_id: Some(id), confirm: Some(true) } if name == "proof" && id == "second")));
    }

    #[test]
    fn malicious_peer_styled_screen_cannot_emit_osc_or_c1_controls() {
        struct Peer;
        impl remuda_client_core::peer::PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> std::io::Result<Response> {
                match request {
                    Request::List => Ok(Response::Sessions(vec![session("proof", "i")])),
                    Request::CaptureStyled { .. } => {
                        let cell = StyledCell {
                            text: "before\x1b]52;c;PWNED\x07after\u{009b}2J".into(),
                            fg: Color::Idx(1),
                            ..Default::default()
                        };
                        Ok(Response::StyledScreen {
                            rows: vec![remuda_core::protocol::collapse_runs(&[cell])],
                            instance_id: Some("i".into()),
                            output_version: Some(1),
                            wrapped: vec![false],
                            scrollback_len: 0,
                            scrollback_total: 0,
                            cursor: Cursor {
                                row: 0,
                                col: 0,
                                visible: false,
                            },
                        })
                    }
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }
        }
        let port = super::RemotePort::with_link("malicious", std::sync::Arc::new(Peer));
        let (cells, _, _, _, _) =
            capture_styled_for_instance(&port, "proof", Some("i"), 0).unwrap();
        let rendered = render_styled_row(&cells[0]);
        assert!(!rendered.contains("\x1b]52"), "{rendered:?}");
        assert!(!rendered.contains('\u{009b}'), "{rendered:?}");
        assert!(
            rendered.contains("\x1b[31m"),
            "legitimate style is retained: {rendered:?}"
        );
    }

    #[test]
    fn ui_hold_never_retargets_a_recreated_same_name_session() {
        struct Peer(std::sync::Mutex<Vec<Request>>);
        impl remuda_client_core::peer::PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> std::io::Result<Response> {
                self.0.lock().unwrap().push(request.clone());
                match request {
                    Request::List => Ok(Response::Sessions(vec![session("proof", "new")])),
                    Request::Input { .. } => Ok(Response::Ack { duplicate: false }),
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }
        }
        let peer = std::sync::Arc::new(Peer(std::sync::Mutex::new(vec![])));
        let port = super::RemotePort::with_link("peer", peer.clone());
        assert!(matches!(
            port.request(&Request::List),
            Ok(Response::Sessions(_))
        ));
        let mut ui = Ui::new(vec![session("proof", "old")], "sh", None);
        ui.focus = Focus::Session;
        let held = take(&port, &mut ui);
        if let Some((_, keys)) = &held {
            keys.keys(b"x").unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            held.is_none(),
            "a newer instance must never be attached by name"
        );
        assert!(!peer
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|r| matches!(r, Request::Input { .. })));
    }

    #[test]
    fn wire_keys_keep_the_displayed_instance_when_peer_restarts_after_hold() {
        struct Peer(std::sync::Mutex<Vec<Request>>);
        impl remuda_client_core::peer::PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> std::io::Result<Response> {
                self.0.lock().unwrap().push(request.clone());
                match request {
                    Request::List => Ok(Response::Sessions(vec![session("proof", "old")])),
                    Request::Input { .. } => Ok(Response::WrongInstance),
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }
        }
        let peer = std::sync::Arc::new(Peer(std::sync::Mutex::new(vec![])));
        let port = super::RemotePort::with_link("peer", peer.clone());
        let mut ui = Ui::new(vec![session("proof", "old")], "sh", None);
        ui.focus = Focus::Session;
        let (_, keys) = take(&port, &mut ui).expect("old instance remains in the observed list");
        keys.keys(b"x").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while keys.check().is_ok() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(peer.0.lock().unwrap().iter().any(|request| matches!(request, Request::Input { name, instance_id, .. } if name == "proof" && instance_id == "old")));
        assert!(!peer.0.lock().unwrap().iter().any(
            |request| matches!(request, Request::Input { instance_id, .. } if instance_id == "new")
        ));
    }

    #[test]
    fn peer_preview_remains_readable_when_remote_input_is_disabled() {
        struct Peer;
        impl remuda_client_core::peer::PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> std::io::Result<Response> {
                match request {
                    Request::List => {
                        let mut row = session("proof", "old");
                        row.remote_input_disabled = true;
                        Ok(Response::Sessions(vec![row]))
                    }
                    Request::CaptureStyled { .. } => Ok(Response::StyledScreen {
                        rows: vec![],
                        instance_id: Some("old".into()),
                        output_version: Some(1),
                        wrapped: vec![],
                        scrollback_len: 0,
                        scrollback_total: 0,
                        cursor: Cursor {
                            row: 0,
                            col: 0,
                            visible: false,
                        },
                    }),
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }
        }
        let port = super::RemotePort::with_link("peer", std::sync::Arc::new(Peer));
        let mut ui = Ui::new(vec![session("proof", "old")], "sh", None);
        assert!(capture_preview(&port, &mut ui, "proof").is_ok());
    }

    #[test]
    fn peer_preview_rejects_recreated_instance_and_missing_proof() {
        struct Peer(Option<String>);
        impl remuda_client_core::peer::PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> std::io::Result<Response> {
                match request {
                    Request::List => Ok(Response::Sessions(vec![session("proof", "old")])),
                    Request::CaptureStyled { .. } => Ok(Response::StyledScreen {
                        rows: vec![],
                        instance_id: self.0.clone(),
                        output_version: Some(1),
                        wrapped: vec![],
                        scrollback_len: 0,
                        scrollback_total: 0,
                        cursor: Cursor {
                            row: 0,
                            col: 0,
                            visible: false,
                        },
                    }),
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }
        }
        use crate::session::preview::CaptureFailure;
        for (proof, expected) in [
            (Some("new".into()), CaptureFailure::Replaced),
            (None, CaptureFailure::UnverifiedInstance),
        ] {
            let port = super::RemotePort::with_link("peer", std::sync::Arc::new(Peer(proof)));
            let mut ui = Ui::new(vec![session("proof", "old")], "sh", None);
            let error = capture_preview(&port, &mut ui, "proof")
                .expect_err("unbound preview must be unavailable");
            assert_eq!(error, expected.message());
        }
    }

    #[test]
    fn fallback_name_must_be_completely_visible_before_remote_input() {
        assert!(
            !remuda_core::workspace::session_view::fitted_row_shows_name(
                &fit_session_row("longname", 4),
                "longname"
            )
        );
        assert!(remuda_core::workspace::session_view::fitted_row_shows_name(
            &fit_session_row("longname", 8),
            "longname"
        ));
        assert!(
            !remuda_core::workspace::session_view::fitted_row_shows_name(
                &fit_session_row("a\u{200b}b", 8),
                "a\u{200b}b"
            )
        );
    }

    #[test]
    fn changed_or_vanished_peer_instance_releases_focused_input() {
        struct Keys;
        impl super::KeyStream for Keys {
            fn keys(&self, _: &[u8]) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Peer;
        impl super::SessionPort for Peer {
            type Keys = Keys;
            fn request(&self, _: &Request) -> std::io::Result<Response> {
                Ok(Response::Sessions(vec![]))
            }
            fn hold(&self, _: &str) -> std::io::Result<Keys> {
                Ok(Keys)
            }
            fn probe(&self) -> std::io::Result<()> {
                Ok(())
            }
            fn probe_verdict(&self, _: &std::io::Error) -> (bool, bool) {
                (false, false)
            }
            fn label(&self) -> String {
                "peer".into()
            }
            fn remote_node(&self) -> Option<String> {
                Some("peer".into())
            }
        }
        for sessions in [vec![session("한글", "new")], vec![]] {
            let mut ui = Ui::new(sessions, "sh", None);
            ui.focus = Focus::Session;
            let mut held = Some(("한글".into(), Keys));
            reconcile_list_selection(&Peer, &mut ui, &mut held, Some("한글"), Some("old"));
            assert!(held.is_none());
            assert!(ui.focus == Focus::List);
        }
        let mut ui = Ui::new(vec![session("한글", "old")], "sh", None);
        ui.focus = Focus::Session;
        let mut held = Some(("한글".into(), Keys));
        reconcile_list_selection(&Peer, &mut ui, &mut held, Some("한글"), Some("old"));
        assert!(held.is_some());
        assert!(ui.focus == Focus::Session);

        ui.sessions
            .presentation_rows_mut()
            .push(session("한글", "new"));
        reconcile_list_selection(&Peer, &mut ui, &mut held, Some("한글"), Some("old"));
        assert!(held.is_none());
        assert!(ui.focus == Focus::List);
        assert_eq!(
            ui.notice.as_deref(),
            Some("duplicate session names; action refused")
        );
    }

    #[test]
    fn a_reachable_node_with_a_failed_list_retains_rows_without_authorizing_input() {
        struct Keys;

        impl super::KeyStream for Keys {
            fn keys(&self, _: &[u8]) -> std::io::Result<()> {
                Ok(())
            }
        }

        struct Port(bool);

        impl SessionPort for Port {
            type Keys = Keys;

            fn request(&self, request: &Request) -> std::io::Result<Response> {
                match request {
                    Request::List if self.0 => {
                        Ok(Response::Sessions(vec![session("proof", "old")]))
                    }
                    Request::List => Ok(Response::Error("catalog unavailable".into())),
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }

            fn hold(&self, _: &str) -> std::io::Result<Self::Keys> {
                Ok(Keys)
            }

            fn probe(&self) -> std::io::Result<()> {
                Ok(())
            }

            fn probe_verdict(&self, _: &std::io::Error) -> (bool, bool) {
                (false, false)
            }

            fn label(&self) -> String {
                "node".into()
            }

            fn has_lua(&self) -> bool {
                false
            }
        }

        let mut ui = Ui::new(vec![session("proof", "old")], "sh", None);
        ui.focus = Focus::Session;
        let mut held = Some(("proof".into(), Keys));
        let mut painted = String::new();
        let mut shown = None;
        refresh(
            &Port(false),
            "node",
            &mut ui,
            &mut held,
            &mut painted,
            &mut shown,
            false,
            false,
        )
        .unwrap();
        assert_eq!(ui.selected().map(|row| row.name.as_str()), Some("proof"));
        assert!(
            ui.daemon_gone.is_none(),
            "the endpoint itself still answers"
        );
        assert_eq!(
            ui.session_state("proof", Some("old")),
            SelectedSession::Stale
        );
        refresh(
            &Port(true),
            "node",
            &mut ui,
            &mut held,
            &mut painted,
            &mut shown,
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            ui.session_state("proof", Some("old")),
            SelectedSession::Current(0)
        );
        assert!(held.is_some(), "fresh evidence restores the same target");
    }

    #[test]
    fn session_reconciliation_preserves_order_and_checks_local_identity() {
        struct Keys;
        impl super::KeyStream for Keys {
            fn keys(&self, _: &[u8]) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Port(bool);
        impl super::SessionPort for Port {
            type Keys = Keys;
            fn request(&self, _: &Request) -> std::io::Result<Response> {
                Ok(Response::Sessions(vec![]))
            }
            fn hold(&self, _: &str) -> std::io::Result<Keys> {
                Ok(Keys)
            }
            fn probe(&self) -> std::io::Result<()> {
                Ok(())
            }
            fn probe_verdict(&self, _: &std::io::Error) -> (bool, bool) {
                (false, false)
            }
            fn label(&self) -> String {
                "node".into()
            }
            fn remote_node(&self) -> Option<String> {
                self.0.then(|| "peer".into())
            }
        }
        let mut ui = Ui::new(
            vec![session("other", "x"), session("proof", "old")],
            "sh",
            None,
        );
        ui.focus = Focus::Session;
        let mut held = Some(("proof".into(), Keys));
        reconcile_list_selection(&Port(true), &mut ui, &mut held, Some("proof"), Some("old"));
        assert_eq!(ui.selected, 1);
        assert!(held.is_some());
        assert!(ui.focus == Focus::Session);
        ui.sessions
            .presentation_rows_mut()
            .push(session("proof", "old"));
        ui.selected = 0;
        reconcile_list_selection(&Port(true), &mut ui, &mut held, Some("proof"), Some("old"));
        assert_eq!(
            ui.selected, 1,
            "first exact row is selected before ambiguity is reported"
        );
        assert!(held.is_none());
        assert_eq!(
            ui.notice.as_deref(),
            Some("duplicate session names; action refused")
        );
        let mut unknown = session("proof", "old");
        unknown.instance_id = None;
        ui.sessions.replace(vec![session("other", "x"), unknown]);
        ui.selected = 0;
        ui.focus = Focus::Session;
        ui.notice = Some("previous notice".into());
        held = Some(("proof".into(), Keys));
        reconcile_list_selection(&Port(true), &mut ui, &mut held, Some("proof"), None);
        assert_eq!(ui.selected, 1);
        assert!(held.is_some());
        assert!(ui.focus == Focus::Session);
        assert_eq!(ui.notice.as_deref(), Some("previous notice"));
        ui.selected = 0;
        reconcile_list_selection(&Port(false), &mut ui, &mut held, Some("proof"), None);
        assert_eq!(ui.selected, 0, "local selection is unchanged");
        assert!(held.is_some());
        ui.sessions
            .replace(vec![session("other", "x"), session("proof", "old")]);
        ui.selected = 0;
        reconcile_list_selection(&Port(false), &mut ui, &mut held, Some("proof"), Some("old"));
        assert_eq!(
            ui.selected, 1,
            "local selection follows the exact instance through a reorder"
        );
        assert!(held.is_some());
        ui.sessions.presentation_rows_mut()[1] = session("proof", "replacement");
        reconcile_list_selection(&Port(false), &mut ui, &mut held, Some("proof"), Some("old"));
        assert!(held.is_none(), "a replacement cannot inherit the old hold");
        assert!(ui.focus == Focus::List);
        ui.selected = 0;
        held = Some(("proof".into(), Keys));
        reconcile_list_selection(&Port(true), &mut ui, &mut held, None, Some("old"));
        assert_eq!(ui.selected, 0, "missing name leaves selection unchanged");
        assert!(held.is_some());
    }

    #[test]
    fn actual_fitting_gates_compact_wide_names_and_truncation() {
        let view = lua_view(true);
        // Two cells of indent, a two-cell status cell and its separator, then
        // the four cells of 한글: eight is one short, nine is exact.
        assert!(validated_peer_view(&view, 8, Some(("한글", "b"))).is_err());
        assert!(validated_peer_view(&view, 9, Some(("한글", "b"))).is_ok());
    }
    #[test]
    fn actual_fitting_accounts_for_stacked_status_cell_space() {
        let view = lua_view(false);
        assert!(validated_peer_view(&view, 8, Some(("한글", "b"))).is_err());
        assert!(validated_peer_view(&view, 9, Some(("한글", "b"))).is_ok());
    }
    #[test]
    fn local_selection_survives_peer_resets_in_actual_fitted_output() {
        let view = SessionView::new(
            vec![session("한글", "b")],
            1,
            vec![ViewEntry {
                name: "한글".into(),
                instance_id: "b".into(),
                lines: vec!["  \x1b[0m한\x1b[0m글 ● detail".into()],
            }],
        );
        let checked = validated_peer_view(&view, 9, Some(("한글", "b"))).unwrap();
        let painted = fit_session_row(&checked.entries()[0].lines[0], 9);
        assert!(painted.contains("\x1b[1;7;36m한글\x1b[0m"), "{painted:?}");
    }
    #[test]
    fn selected_style_is_chosen_locally_and_never_by_peer() {
        let view = lua_view(true);
        let checked = validated_peer_view(&view, 30, None).unwrap();
        assert!(!checked.entries()[0].lines[0].contains("\x1b[7m"));
        assert!(!checked.entries()[0].lines[0].contains("\x1b[1;7;36m"));
        let checked = validated_peer_view(&view, 30, Some(("한글", "b"))).unwrap();
        assert!(checked.entries()[0].lines[0].contains("\x1b[1;7;36m한글\x1b[0m"));
        assert!(validated_peer_view(&view, 30, Some(("한글", "old"))).is_err());
    }

    #[test]
    fn nested_selected_colored_status_row_survives_validation_and_fitting() {
        // The row that exposed the parser gap: indented, colored status cell,
        // selected name. It must validate through the real remote path, keep
        // the cell, and truncate through the cell at narrow widths.
        let lua = mlua::Lua::new();
        let remuda = lua.create_table().unwrap();
        remuda
            .set("_registry", lua.create_table().unwrap())
            .unwrap();
        lua.globals().set("remuda", remuda).unwrap();
        crate::test_support::install_tools(&lua).unwrap();
        let view: mlua::Table = lua
            .load(
                r#"
            remuda.session_order = function() return {{name='idle-child', depth=1}} end
            remuda.session_list_decorate = function() return { agent_kind='codex', description='42%' } end
            return remuda._render_sessions_snapshot({
                {name='idle-child', instance_id='i', alive=true,
                 program_status={state='idle'}, program_status_fresh=true},
            }, 40, 'idle-child', 'i')
        "#,
            )
            .eval()
            .unwrap();
        let entries: mlua::Table = view.get("entries").unwrap();
        let entries = entries
            .sequence_values::<mlua::Table>()
            .map(|entry| {
                let entry = entry.unwrap();
                let lines: mlua::Table = entry.get("lines").unwrap();
                ViewEntry {
                    name: entry.get("name").unwrap(),
                    instance_id: entry.get("instance_id").unwrap(),
                    lines: lines
                        .sequence_values::<String>()
                        .map(Result::unwrap)
                        .collect(),
                }
            })
            .collect();
        let view = SessionView::new(
            vec![session("idle-child", "i")],
            view.get("height").unwrap(),
            entries,
        );
        let checked = validated_peer_view(&view, 40, Some(("idle-child", "i")))
            .expect("nested colored row with a selection");
        let line = &checked.entries()[0].lines[0];
        assert!(line.contains("\x1b[1;7;36midle-child\x1b[0m"), "{line:?}");
        assert!(line.contains("\x1b[32m○\x1b[0m"), "{line:?}");
        let narrow = fit_session_row(line, 12);
        assert!(narrow.starts_with("  \x1b[32m○\x1b[0m  "), "{narrow:?}");
        assert!(narrow.ends_with('→'), "{narrow:?}");
        assert_eq!(visible_width(&narrow), 12);
        assert!(validated_peer_view(&view, 12, Some(("idle-child", "i"))).is_err());
        assert!(validated_peer_view(&view, 16, Some(("idle-child", "i"))).is_ok());
    }
}
