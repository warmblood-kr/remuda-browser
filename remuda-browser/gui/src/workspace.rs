use gpui::{div, prelude::*, px, rgb, size, App, Bounds, Context, SharedString, Window};
#[cfg(any(test, not(target_os = "android")))]
use gpui::{WindowBounds, WindowOptions};
use remuda_client_core::node_status::Status as NodeMetricsStatus;
use remuda_client_core::ssh_wire::WorkspacePeerInfo as Peer;
use remuda_core::session::identity::SelectedSession;
use remuda_core::workspace::refresh::{RefreshTicket, SelectedRefresh};
use std::{
    collections::HashMap,
    sync::{mpsc, Arc},
    time::{Duration, Instant, SystemTime},
};

mod agent_recovery;
pub(crate) mod catalog;
mod composer;
mod conversation;
pub(crate) mod events;
mod inbox_timestamp;
pub(crate) mod layout;
mod node_membership;
mod node_operations;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod pairing;
#[cfg(target_os = "android")]
pub(crate) use pairing::import_paired_profile;
mod schedule;
pub(crate) mod session;
mod session_inbox;
mod session_tree;
mod sidebar;
#[cfg(any(test, not(target_os = "android")))]
pub(crate) mod worker;

pub(crate) const STALE_HELPER: &str = "GUI helper version changed; restart the GUI";

#[cfg(any(test, not(target_os = "android")))]
use crate::connection::ssh::SshWorkspace;
use crate::document::browser;
#[cfg(windows)]
use crate::document::webview;
#[cfg(target_os = "macos")]
use crate::platform::macos::lifecycle as macos_lifecycle;
#[cfg(windows)]
use crate::platform::windows::{icon as windows_icon, input as windows_input};
use crate::platform::WorkspacePlatform;
#[cfg(not(target_os = "android"))]
use crate::terminal::input_worker as input_helper;
use crate::terminal::{
    clipboard_image, connection as workspace_terminal, line_input, live_session, preview,
    view as terminal_view,
};
#[cfg(test)]
use crate::theme::theme;
use catalog::reachability as cluster_status;
#[cfg(not(target_os = "android"))]
use catalog::worker as catalog_worker;
#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
use catalog::worker::WorkerCatalog;
#[cfg(test)]
use catalog::PeerSessions;
use catalog::{
    peer_is_unique, CatalogCoordinator, CatalogEffect, CatalogInterest, CatalogState, CatalogTarget,
};
#[cfg(any(test, not(target_os = "android")))]
use catalog::{DisconnectedCatalog, SplitCatalog};
use layout as document_split;
#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
use node_operations::NativeNodeOperations;
use node_operations::{NodeOperations, NodeTarget};
use remuda_client_core::ssh::BootstrapFailure;
use session::{Selection, Session};
use terminal_view::Screen;
use workspace_terminal::{PreviewFailure, WorkspaceTerminal};

gpui_kit::assets::icon_assets!(
    WorkspaceIcons,
    [
        ArrowUp,
        Bell,
        Mic,
        Square,
        Check,
        ChevronDown,
        ChevronRight,
        CircleAlert,
        Clock,
        Close,
        Database,
        Download,
        Ellipsis,
        File,
        FileCode,
        FileImage,
        FileText,
        Folder,
        Forward,
        Keyboard,
        Maximize,
        Menu,
        MessageSquare,
        MessagesSquare,
        Monitor,
        Minimize,
        Paperclip,
        Printer,
        RefreshCw,
        Reply,
        ReplyAll,
        Search,
        SunMoon,
        Terminal,
        Image,
        ZoomIn,
        ZoomOut,
    ]
);

fn label(value: &str) -> String {
    let mut text = String::from("\"");
    for ch in value.chars() {
        if ch == '\\' || ch == '"' {
            text.push('\\');
            text.push(ch);
        } else if ch.is_control() || remuda_core::protocol::is_secret_prompt_format_or_separator(ch)
        {
            text.push_str(&format!("\\u{{{:x}}}", ch as u32));
        } else {
            text.push(ch);
        }
    }
    text.push('"');
    text
}

type PreviewResult = (RefreshTicket, Selection, Result<Screen, preview::Failure>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum TreeRow {
    Node(Option<String>),
    Session(Option<String>, String, Option<String>),
}

struct LocalGui {
    view_preferences: remuda::workspace::presentation_policy::ViewPreferences,
    _refresh_task: Option<gpui::Task<()>>,
    platform: WorkspacePlatform,
    terminal: WorkspaceTerminal,
    ssh_startup_failure: Option<(String, BootstrapFailure)>,
    catalog: Box<dyn CatalogCoordinator>,
    catalog_state: CatalogState,
    tree_focus: Option<gpui::FocusHandle>,
    tree_scroll: gpui::ScrollHandle,
    search: Option<String>,
    attention_only: bool,
    show_help: bool,
    sidebar_width: f32,
    tree_indent_px: f32,
    sidebar_divider_px: f32,
    resize_start: Option<(f32, f32)>,
    sidebar_touch_resize: bool,
    document_split: document_split::DocumentSplit,
    conversation: conversation::WorkspaceConversation,
    alert_policy: remuda::workspace::presentation_policy::Policy,
    session_open_policy: remuda::workspace::presentation_policy::Policy,
    threads_view: conversation::overview::ThreadsView,
    sidebar: sidebar::SidebarNavigation,
    sidebar_menu_focus: Option<gpui::FocusHandle>,
    node_operations: Option<Arc<dyn NodeOperations>>,
    selected_node_status: NodeMetricsStatus<NodeTarget>,
    node_details_requested: bool,
    schedules: schedule::SchedulePane,
    workspace_notice: Option<String>,
    notifications: events::Notifications,
    membership: node_membership::MembershipView,
    session_menu: Option<(gpui::Point<gpui::Pixels>, Selection)>,
    session_inbox: session_inbox::Inspector,
    agent_recovery: agent_recovery::View,
    live: Option<live_session::LiveSession>,
    live_focus: Option<gpui::FocusHandle>,
    sidebar_tabs_focus: Option<gpui::FocusHandle>,
    content_tabs_focus: Option<gpui::FocusHandle>,
    refresh_focus: Option<gpui::FocusHandle>,
    attention_focus: Option<gpui::FocusHandle>,
    keys_focus: Option<gpui::FocusHandle>,
    session_action_focus: Option<gpui::FocusHandle>,
    terminal_layout_focus: Option<gpui::FocusHandle>,
    documents: Option<gpui::Entity<browser::Browser>>,
    drive_selected: bool,
    live_notice: Option<&'static str>,
    preview_failed: bool,
    preview_failure: Option<preview::Failure>,
    line_input: Option<line_input::LineInput>,
    #[cfg(target_os = "ios")]
    dictation: composer::dictation::Dictation,
    line_submission: remuda_core::workspace::line_submission::LineSubmission,
    clipboard_images: clipboard_image::ClipboardImages,
    line_history: HashMap<Selection, line_input::LineHistory>,
    viewport: terminal_view::Viewport,
    terminal_bounds: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    requested_size: Option<remuda_core::session::agent::Size>,
    focused_row: TreeRow,
    local_expanded: bool,
    expanded_peers: std::collections::HashSet<String>,
    preview_received: Option<Instant>,
    helper_changed: bool,
    selection: Option<Selection>,
    preview: Option<Screen>,
    terminal_scroll: terminal_view::HistoryScroll,
    terminal_cells_scroll: gpui::ScrollHandle,
    terminal_visible: bool,
    terminal_selection: terminal_view::TextSelection,
    preview_refresh: SelectedRefresh<Selection>,
    preview_sender: mpsc::Sender<PreviewResult>,
    preview_results: mpsc::Receiver<PreviewResult>,
}
impl LocalGui {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn new() -> Self {
        Self::with_platform(WorkspacePlatform::current())
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn with_platform(platform: WorkspacePlatform) -> Self {
        let mut gui = Self::with_components(
            platform,
            WorkspaceTerminal::native(),
            Box::new(SplitCatalog(WorkerCatalog)),
            Some(Arc::new(NativeNodeOperations)),
        );
        gui.configure_operator_inbox(remuda::workspace::inbox::NativeInbox::new(
            &remuda_client_core::ipc::socket_path("default"),
        ));
        gui
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn with_ssh(connection: &SshWorkspace) -> Self {
        Self::with_components(
            WorkspacePlatform::current(),
            WorkspaceTerminal::ssh(connection.clone()),
            Box::new(SplitCatalog(connection.clone())),
            connection
                .supports_node_operations()
                .then(|| Arc::new(connection.clone()) as Arc<dyn NodeOperations>),
        )
    }

    fn with_components(
        platform: WorkspacePlatform,
        terminal: WorkspaceTerminal,
        catalog: Box<dyn CatalogCoordinator>,
        node_operations: Option<Arc<dyn NodeOperations>>,
    ) -> Self {
        let (preview_sender, preview_results) = mpsc::channel();
        let policy = remuda::workspace::presentation_policy::Policy::layout();
        let view_preferences = policy.view_preferences(platform.touch_dividers);
        let hints = policy.layout_hints(platform.touch_dividers);
        Self {
            view_preferences,
            _refresh_task: None,
            platform,
            terminal,
            ssh_startup_failure: None,
            catalog,
            catalog_state: CatalogState::new(),
            tree_focus: None,
            tree_scroll: gpui::ScrollHandle::new(),
            search: None,
            attention_only: false,
            show_help: false,
            sidebar_width: f32::from(hints.sidebar_px.unwrap_or(
                if view_preferences.compact_sidebar {
                    222
                } else {
                    266
                },
            )),
            tree_indent_px: f32::from(hints.tree_indent_px.unwrap_or(12)),
            sidebar_divider_px: f32::from(
                hints
                    .sidebar_divider_px
                    .unwrap_or(if platform.touch_dividers { 20 } else { 5 }),
            ),
            resize_start: None,
            sidebar_touch_resize: false,
            document_split: document_split::DocumentSplit::with_hints(
                platform.touch_dividers,
                hints,
            ),
            conversation: conversation::WorkspaceConversation::unavailable(),
            alert_policy: remuda::workspace::presentation_policy::Policy::from_variable(
                "REMUDA_BROWSER_ALERT_LUA",
            ),
            session_open_policy: remuda::workspace::presentation_policy::Policy::from_variable(
                "REMUDA_BROWSER_SESSION_OPEN_LUA",
            ),
            threads_view: Default::default(),
            sidebar: sidebar::SidebarNavigation::default(),
            sidebar_menu_focus: None,
            node_operations,
            selected_node_status: NodeMetricsStatus::default(),
            node_details_requested: false,
            schedules: Default::default(),
            workspace_notice: None,
            notifications: Default::default(),
            membership: Default::default(),
            session_menu: None,
            session_inbox: Default::default(),
            agent_recovery: Default::default(),
            live: None,
            live_focus: None,
            sidebar_tabs_focus: None,
            content_tabs_focus: None,
            refresh_focus: None,
            attention_focus: None,
            keys_focus: None,
            session_action_focus: None,
            terminal_layout_focus: None,
            documents: None,
            drive_selected: false,
            live_notice: None,
            preview_failed: false,
            preview_failure: None,
            line_input: None,
            #[cfg(target_os = "ios")]
            dictation: Default::default(),
            line_submission: Default::default(),
            clipboard_images: Default::default(),
            line_history: HashMap::new(),
            viewport: Default::default(),
            terminal_bounds: Default::default(),
            requested_size: None,
            focused_row: TreeRow::Node(None),
            local_expanded: true,
            expanded_peers: Default::default(),
            preview_received: None,
            helper_changed: false,
            selection: None,
            preview: None,
            terminal_scroll: Default::default(),
            terminal_cells_scroll: gpui::ScrollHandle::new(),
            terminal_visible: false,
            terminal_selection: Default::default(),
            preview_refresh: SelectedRefresh::default(),
            preview_sender,
            preview_results,
        }
    }
    #[cfg(any(test, not(target_os = "android")))]
    fn with_ssh_failure(destination: String, failure: BootstrapFailure) -> Self {
        let mut gui = Self::with_components(
            WorkspacePlatform::current(),
            WorkspaceTerminal::disconnected(destination.clone()),
            Box::new(DisconnectedCatalog),
            None,
        );
        gui.ssh_startup_failure = Some((destination, failure));
        gui
    }

    fn start_refresh(&mut self, window: gpui::AnyWindowHandle, cx: &Context<Self>) {
        self._refresh_task = Some(refresh_window(
            window,
            cx,
            Duration::from_millis(150),
            |gui, window, cx| {
                let changed = gui.tick(window, cx);
                if changed || !gui.platform.mobile || !gui.showing_conversation(window) {
                    cx.notify();
                }
            },
        ));
    }

    fn cancel_preview_request(&mut self) {
        self.preview_refresh.invalidate();
    }
    fn clear_preview(&mut self) {
        self.conversation.policy_mode = None;
        self.cancel_preview_request();
        self.terminal.clear_preview_retry();
        self.detach();
        self.live_notice = None;
        self.selection = None;
        self.preview = None;
        self.terminal_scroll = Default::default();
        self.terminal_cells_scroll = gpui::ScrollHandle::new();
        self.terminal_visible = false;
        self.terminal_selection.clear();
        self.preview_received = None;
        self.preview_failed = false;
        self.preview_failure = None;
    }
    fn selection_state(&self, session: &Selection) -> SelectedSession {
        self.catalog_state.selection_state(session)
    }

    fn selection_current(&self, s: &Selection) -> bool {
        matches!(self.selection_state(s), SelectedSession::Current(_))
    }

    fn reconcile_selected_session(&mut self) {
        if self.follow_recovered_agent() {
            return;
        }
        let Some(selection) = &self.selection else {
            return;
        };
        match self.selection_state(selection) {
            SelectedSession::Current(_) => self.schedule_preview(),
            SelectedSession::Missing
            | SelectedSession::Replaced
            | SelectedSession::Ambiguous(_) => {
                self.cancel_preview_request();
                self.preview = None;
                self.preview_received = None;
                self.preview_failed = true;
                self.terminal_scroll = Default::default();
                self.terminal_selection.clear();
                if self.live.is_some() {
                    self.suspend_input();
                }
            }
            SelectedSession::Stale
            | SelectedSession::Unavailable(_)
            | SelectedSession::Ended(_) => {
                if self.live.is_some() {
                    self.suspend_input();
                }
            }
            SelectedSession::Unbound => {}
        }
    }

    fn select_session(&mut self, peer: Option<String>, row: Session) -> bool {
        self.schedules.clear();
        self.node_details_requested = false;
        let Some(instance) = row.instance_id else {
            self.clear_preview();
            return false;
        };
        let Some(s) = self.catalog_state.bind_selection(peer, row.name, instance) else {
            return false;
        };
        if !self.selection_current(&s) {
            if self.line_input.is_none() {
                self.clear_preview();
            }
            return false;
        }
        self.select_sessions_surface();
        if self.selection.as_ref() == Some(&s) {
            return true;
        }
        self.clear_preview();
        self.selection = Some(s);
        self.schedule_preview();
        true
    }
    fn schedule_preview(&mut self) {
        let Some(selection) = self
            .selection
            .as_ref()
            .filter(|selection| self.selection_current(selection))
        else {
            return;
        };
        self.preview_refresh.select(selection);
        if self.preview_refresh.request() {
            self.launch_preview();
        }
    }
    fn stop_input_transport(&mut self) -> bool {
        self.requested_size = None;
        if let Some(live) = self.live.take() {
            live.stop();
            true
        } else {
            false
        }
    }

    fn detach(&mut self) {
        #[cfg(target_os = "ios")]
        self.dictation.discard();
        self.line_input = None;
        self.line_submission = Default::default();
        if self.stop_input_transport() {
            self.live_notice = Some("Detached · session keeps running");
        }
    }

    fn suspend_input(&mut self) {
        if self.line_input.is_some() {
            let unconfirmed = self.line_submission.interrupt();
            self.stop_input_transport();
            self.live_notice = Some(if unconfirmed {
                "Input outcome unconfirmed · check the terminal before retrying"
            } else {
                "Connection interrupted · draft retained"
            });
        } else {
            self.detach();
            self.live_notice = Some("Session unavailable · detached");
        }
    }

    fn selected_peer_offline(&self) -> bool {
        self.selection
            .as_ref()
            .and_then(|selection| self.catalog_state.tree_peer(selection))
            .and_then(|fp| self.catalog_state.peer_status(fp))
            .is_some_and(|status| {
                matches!(
                    status.state,
                    cluster_status::Reachability::Offline
                        | cluster_status::Reachability::Connecting
                )
            })
    }

    fn activate_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_sidebar_overlay(window, cx);
        self.apply_session_open_policy(window);
        self.open_session_composer(window, cx);
    }

    fn apply_session_open_policy(&mut self, window: &Window) -> bool {
        use remuda::workspace::presentation_policy::{SessionOpen, SessionOpenIntent};

        self.conversation.policy_mode = None;
        let can_open_chat = self.selection.as_ref().is_some_and(|selection| {
            self.selection_current(selection) && self.conversation.supports(Some(selection))
        });
        if let Some(target) = self.selection.clone().filter(|_| can_open_chat) {
            let compact = self.platform.defaults_to_conversation(window);
            match self.session_open_policy.reopen(
                SessionOpen { compact },
                self.conversation.modes.previous(&target),
            ) {
                SessionOpenIntent::Conversation => {
                    self.stop_terminal_for_conversation();
                    self.conversation.policy_mode = Some(true);
                }
                SessionOpenIntent::Terminal => self.conversation.policy_mode = Some(false),
                SessionOpenIntent::Native => {}
            }
            let chat = self.conversation.entry_mode(compact);
            self.conversation.modes.remember(&target, chat);
        }
        self.conversation.policy_mode == Some(true)
    }

    fn open_session_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(docs) = &self.documents {
            docs.update(cx, |docs, cx| docs.focus_terminal_for_input(window, cx));
        }
        if self.showing_conversation(window) {
            self.tick_conversation(window, cx);
            return;
        }
        if self.platform.composer.drafts_without_connection() && self.line_input.is_none() {
            if let Some(selection) = self.selection.clone() {
                self.stop_input_transport();
                let history = self.line_history.entry(selection).or_default().clone();
                self.line_input = Some(line_input::LineInput::with_history(
                    history,
                    self.platform.composer,
                    window,
                    cx,
                ));
            }
        }
        if self.line_input.is_some() {
            self.activate_terminal_composer(window, cx);
            cx.notify();
        } else {
            self.attach_input(window, cx, true);
        }
    }

    fn attach_input(&mut self, window: &mut Window, cx: &mut Context<Self>, compose: bool) {
        if self.showing_conversation(window) || self.selected_peer_offline() {
            return;
        }
        if let Some(selection) = self
            .selection
            .as_ref()
            .filter(|s| self.selection_current(s))
        {
            let live = self.terminal.input(selection, compose);
            match live {
                Ok(live) => {
                    let history = compose.then(|| {
                        self.line_history
                            .entry(selection.clone())
                            .or_default()
                            .clone()
                    });
                    self.detach();
                    self.live = Some(live);
                    self.line_input = history.map(|history| {
                        line_input::LineInput::with_history(
                            history,
                            self.platform.composer,
                            window,
                            cx,
                        )
                    });
                    self.live_notice = None;
                    self.terminal.start_preview();
                    if compose {
                        self.activate_terminal_composer(window, cx);
                    } else {
                        self.focus_terminal_input(window, cx);
                    }
                }
                Err(error) => {
                    self.live_notice = Some(match error.kind() {
                        std::io::ErrorKind::Unsupported => live_session::SSH_PEER_READ_ONLY,
                        _ => "Could not attach. Check session and input permissions.",
                    });
                }
            }
            cx.notify();
        }
    }

    fn activate_terminal_composer(&self, window: &mut Window, cx: &mut App) {
        if self.platform.focus_composer_automatically {
            self.focus_terminal_input(window, cx);
            self.platform.request_keyboard(window);
        }
    }

    fn focus_terminal_input(&self, window: &mut Window, cx: &mut App) {
        if let Some(input) = &self.line_input {
            input.focus(window, cx);
        } else if let Some(focus) = &self.live_focus {
            focus.focus(window, cx);
        }
    }

    fn input_current(&mut self) -> bool {
        if self.selected_peer_offline()
            || self.preview_failed
            || !self
                .selection
                .as_ref()
                .is_some_and(|s| self.selection_current(s))
        {
            self.suspend_input();
            return false;
        }
        true
    }

    fn close_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "ios")]
        if self.dictation.active() {
            self.dictation.cancel(window, cx);
            cx.notify();
            return;
        }
        if self
            .line_input
            .as_ref()
            .is_some_and(|editor| editor.is_composing(cx))
        {
            return;
        }
        self.detach();
        if let Some(focus) = &self.tree_focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn submit_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "ios")]
        if self.dictation.active() {
            return;
        }
        if self
            .line_input
            .as_ref()
            .is_some_and(|editor| editor.is_composing(cx))
        {
            return;
        }
        if !self.input_current() {
            cx.notify();
            return;
        }
        if self.line_input.is_some() && !self.connect_composer_transport() {
            cx.notify();
            return;
        }
        if self.line_submission.is_pending() {
            self.live_notice = Some("Previous line pending · draft retained");
            cx.notify();
            return;
        }
        let (Some(live), Some(editor)) = (&self.live, &mut self.line_input) else {
            return;
        };
        if let Err(reason) = editor.insert_uploaded_image(window, cx) {
            self.live_notice = Some(reason);
            cx.notify();
            return;
        }
        self.live_notice = Some(match editor.bytes(cx) {
            Ok(bytes) => match live.submit_line(&bytes) {
                live_session::Submit::Queued => {
                    self.line_submission.queued(bytes);
                    "Sending line…"
                }
                live_session::Submit::Busy => "Previous line pending · draft retained",
                _ => "Line could not be sent · draft retained",
            },
            Err(reason) => reason,
        });
        self.mark_terminal_input(cx);
        cx.notify();
    }

    fn connect_composer_transport(&mut self) -> bool {
        if self.live.is_some() {
            return true;
        }
        let Some(selection) = self.selection.as_ref() else {
            return false;
        };
        match self.terminal.input(selection, true) {
            Ok(live) => {
                self.live = Some(live);
                true
            }
            Err(_) => {
                self.live_notice = Some("Could not reconnect · draft retained");
                false
            }
        }
    }

    fn paste_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.line_input else {
            return;
        };
        if editor.is_composing(cx) {
            return;
        }
        let clipboard = cx.read_from_clipboard();
        if let Some(image) = clipboard_image::preferred_image(clipboard.as_ref()) {
            if self.input_current() {
                if !self.terminal.device_clipboard(
                    self.selection
                        .as_ref()
                        .and_then(|selection| self.catalog_state.tree_peer(selection)),
                ) {
                    self.upload_terminal_clipboard_image(image, window, cx);
                } else if self.connect_composer_transport() {
                    self.paste_terminal_image(&image);
                }
            }
        } else if let Some(text) = clipboard.and_then(|item| item.text()) {
            editor.insert(&text.replace("\r\n", "\n").replace('\r', "\n"), window, cx);
        }
        self.mark_terminal_input(cx);
        cx.notify();
    }

    fn upload_terminal_clipboard_image(
        &mut self,
        image: gpui::Image,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.terminal.publishes_drive_attachments() {
            self.live_notice = Some("This connection cannot upload Drive attachments");
            return;
        }
        let (Some(selection), Some(editor)) = (self.selection.clone(), &mut self.line_input) else {
            return;
        };
        if !editor.start_image_upload() {
            self.live_notice = Some("An image is still being attached · draft retained");
            return;
        }
        self.live_notice = Some("Uploading image to Drive…");
        let editor_id = editor.state.entity_id();
        let upload = cx.background_executor().spawn(async move {
            let (name, bytes) = clipboard_image::image_attachment(&image)?;
            remuda::drive::attachment::store(name, &bytes)
                .map_err(|_| "Could not share the image on Drive · draft retained")
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = upload.await;
            let _ = view.update_in(cx, |gui, window, cx| {
                let Some(editor) = gui.line_input.as_mut().filter(|editor| {
                    editor.state.entity_id() == editor_id
                        && gui.selection.as_ref() == Some(&selection)
                }) else {
                    return;
                };
                gui.live_notice = Some(match result {
                    Ok(uri) => {
                        editor.complete_image_upload(Some(uri));
                        match editor.insert_uploaded_image(window, cx) {
                            Ok(true) => "Image link added to the draft",
                            Ok(false) => {
                                "Image ready · link will be added when text composition ends"
                            }
                            Err(reason) => reason,
                        }
                    }
                    Err(reason) => {
                        editor.complete_image_upload(None);
                        reason
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn paste_terminal_image(&mut self, image: &gpui::Image) {
        use live_session::Submit;
        let Some(live) = &self.live else { return };
        self.live_notice = Some(
            if !self.terminal.device_clipboard(
                self.selection
                    .as_ref()
                    .and_then(|selection| self.catalog_state.tree_peer(selection)),
            ) {
                "Clipboard images require a session on this device"
            } else {
                match self.clipboard_images.paste(image, live) {
                    Ok(Submit::Queued) => "Pasting image into the terminal…",
                    Ok(Submit::Busy) => "Previous input pending · image was not pasted",
                    Ok(_) => "Input unavailable · image was not pasted",
                    Err(reason) => reason,
                }
            },
        );
    }

    fn mark_terminal_input(&self, cx: &mut App) {
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, _| docs.mark_terminal_input());
        }
    }

    fn live_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        if self.terminal_selection.copy(key, self.preview.as_ref(), cx) {
            cx.stop_propagation();
            return;
        }
        self.mark_terminal_input(cx);
        if self.live.is_none() {
            if key.key == "enter" && !key.modifiers.modified() {
                self.open_session_composer(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let modifiers = key.modifiers;
        if key.key == "\\" && modifiers.control && !modifiers.alt && !modifiers.platform {
            self.detach();
            if let Some(focus) = &self.tree_focus {
                focus.focus(window, cx);
            }
        } else if self.input_current() {
            if self.line_input.is_some() {
                // The Kit editor is the sole owner of text and IME events.
                return;
            }
            let paste = key.key == "v"
                && (modifiers.platform
                    || (modifiers.control && (modifiers.shift || cfg!(windows))));
            let image = paste
                .then(|| clipboard_image::preferred_image(cx.read_from_clipboard().as_ref()))
                .flatten();
            if let Some(image) = image {
                self.paste_terminal_image(&image);
            } else if let Some(bytes) = live_session::key_bytes(key) {
                self.live_notice = Some(match self.live.as_ref().unwrap().submit(&bytes) {
                    live_session::Submit::Queued => "Input pending",
                    live_session::Submit::Busy => "Input still pending · key was not sent",
                    live_session::Submit::Invalid => "Unsupported input",
                    live_session::Submit::Stopped => "Input unavailable · detach and reconnect",
                });
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn update_terminal_visibility(&mut self, visible: bool) {
        let was_visible = std::mem::replace(&mut self.terminal_visible, visible);
        let opening = visible && !was_visible;
        if opening {
            self.terminal_cells_scroll
                .set_offset(gpui::Point::default());
            if self.terminal_scroll.offset != 0 {
                self.terminal_scroll = Default::default();
                self.cancel_preview_request();
                self.schedule_preview();
            }
        }
        // A captured screen can exceed the pane, especially after mobile reflow.
        // Follow the bottom while it is visible and preserve deliberate scrollback.
        let scroll = &self.terminal_cells_scroll;
        if visible && (opening || scroll.max_offset().y + scroll.offset().y <= px(1.)) {
            scroll.scroll_to_bottom();
        }
    }

    fn scroll_terminal(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        let (limit, mouse_reporting) = self.preview.as_ref().map_or((0, false), |screen| {
            (screen.scrollback_len, screen.mouse_reporting)
        });
        let mouse_reporting = mouse_reporting
            || self
                .selection
                .as_ref()
                .is_some_and(|selection| self.catalog_state.mouse_tracking(selection));
        let lines = self.terminal_scroll.wheel_lines(event.delta);
        if lines == 0 {
            return;
        }
        // A child that asked for mouse reports owns the wheel, as in a direct
        // attach. Scrolled-back history keeps it until the view returns.
        if mouse_reporting
            && self.terminal_scroll.offset == 0
            && self.live.is_some()
            && self.input_current()
        {
            if let (Some(live), Some((column, row))) = (
                &self.live,
                terminal_view::cell_at(
                    event.position,
                    self.terminal_bounds.get(),
                    self.viewport.get(),
                ),
            ) {
                // A busy helper drops the movement instead of queueing it.
                let _ = live.wheel(lines > 0, lines.unsigned_abs(), column, row);
            }
            cx.stop_propagation();
            return;
        }
        if self.terminal_scroll.shift(lines, limit) {
            self.cancel_preview_request();
            self.schedule_preview();
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn open_task_target(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(docs) = self.documents.clone() else {
            return false;
        };
        let Some((name, instance, since)) = docs.read(cx).task_target().cloned() else {
            return false;
        };
        let row = self
            .catalog_state
            .sessions
            .rows()
            .iter()
            .find(|row| {
                row.alive
                    && !row.unavailable
                    && row.name == name
                    && row.instance_id.as_deref() == Some(instance.as_str())
            })
            .cloned();
        if row.is_none() && since.elapsed() < Duration::from_secs(5) {
            return false;
        }
        docs.update(cx, |browser, _| browser.clear_task_target());
        if row.is_some_and(|row| self.select_session(None, row)) {
            docs.update(cx, |browser, cx| browser.select_terminal(cx));
            self.activate_session(window, cx);
        } else {
            self.workspace_notice =
                Some("Session not verified. Refresh the task before continuing.".into());
        }
        true
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        #[cfg(any(target_os = "macos", windows))]
        {
            let updates_available = crate::platform::tray::updates_available();
            changed |= self.notifications.updates_available != updates_available;
            self.notifications.updates_available = updates_available;
        }
        let documents = self.documents.clone();
        let review = self.review_current(window, cx);
        if let Some(documents) = documents {
            let before = documents.read(cx);
            let was_document = before.showing_document();
            let was_unseen = before.unseen_document();
            let drive_open =
                documents.update(cx, |docs, cx| docs.tick_with_review(window, cx, review));
            let after = documents.read(cx);
            let showing_document = after.showing_document();
            let became_document = !was_document && showing_document;
            let review_finished = review.is_some() && !after.review_pending();
            changed |= drive_open.opened()
                || was_document != showing_document
                || was_unseen != after.unseen_document();
            match &drive_open {
                browser::DriveOpen::ReviewChat => self.focus_review_draft(window, cx),
                browser::DriveOpen::ReviewFailed(error) => {
                    self.workspace_notice = Some(format!("Could not review the document: {error}"));
                    changed = true;
                }
                _ => {}
            }
            if review_finished {
                self.complete_review(
                    &drive_open,
                    documents.read(cx).current_generation(),
                    window,
                    cx,
                );
            }
            if drive_open.opened() {
                self.close_sidebar_overlay(window, cx);
                if drive_open == browser::DriveOpen::FocusDocument {
                    self.sidebar.restore_after_exit = None;
                }
            }
            if became_document
                && !matches!(
                    drive_open,
                    browser::DriveOpen::Review | browser::DriveOpen::ReviewChat
                )
                && browser::Browser::wide(window)
                && self.showing_conversation(window)
            {
                self.keep_latest_reply_visible();
            }
        }
        let had_input = (self.live.is_some(), self.line_input.is_some());
        changed |= self.drain();
        if self.live.is_some() && self.showing_conversation(window) {
            self.stop_terminal_for_conversation();
        }
        changed |= self.tick_conversation(window, cx);
        self.update_selected_node_status();
        changed |= self.tick_notification_replies(window, cx);
        changed |= self.tick_catalog(Instant::now());
        self.refresh_agent_recovery(cx);
        changed |= self.open_task_target(window, cx);
        if self.notifications.connected() {
            changed |= self.notifications.tick(&self.catalog_state, self.platform);
            self.route_system_notification(window, cx);
        }
        let offline = self.selected_peer_offline();
        if self.live.is_some()
            && (offline
                || self.preview_failed
                || !self
                    .selection
                    .as_ref()
                    .is_some_and(|selection| self.selection_current(selection)))
        {
            self.suspend_input();
        }
        let reading_document = self.documents.as_ref().is_some_and(|docs| {
            let docs = docs.read(cx);
            docs.owns_document_focus(window, cx)
                || docs.maximized() == Some(browser::Content::Document)
                || (!browser::Browser::wide(window) && docs.showing_document())
        });
        #[cfg(target_os = "ios")]
        if reading_document || self.showing_conversation(window) {
            self.dictation.keep_preview_and_stop(window, cx);
        } else {
            self.dictation.tick(window, cx);
        }
        // Focusing a workspace control does not activate another pane.
        let navigating_controls = [
            &self.sidebar_tabs_focus,
            &self.content_tabs_focus,
            &self.refresh_focus,
            &self.attention_focus,
            &self.keys_focus,
            &self.session_action_focus,
            &self.terminal_layout_focus,
            &self.conversation.controls,
        ]
        .into_iter()
        .flatten()
        .any(|focus| focus.contains_focused(window, cx))
            || self.notification_panel_has_focus(window, cx);
        if self.platform.composer.detach_when_unfocused()
            && self.live.is_some()
            && !reading_document
            && !navigating_controls
            && !self.session_inbox.active()
            && !self
                .live_focus
                .as_ref()
                .is_some_and(|focus| focus.contains_focused(window, cx))
        {
            self.detach();
        }
        if !reading_document
            && !self.showing_conversation(window)
            && self.line_input.is_some()
            && self
                .live_focus
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window))
        {
            // Closing a shared document can return focus to the terminal pane.
            self.focus_terminal_input(window, cx);
        }
        if let Some(editor) = &mut self.line_input {
            if matches!(editor.insert_uploaded_image(window, cx), Ok(true)) {
                self.live_notice = Some("Image link added to the draft");
                cx.notify();
            }
        }
        if let Some(event) = self.live.as_ref().and_then(live_session::LiveSession::poll) {
            self.apply_live_event(event, window, cx);
            changed = true;
        }
        let live_period = self
            .platform
            .composer
            .preview_period(self.live.is_some(), self.line_input.is_some());
        if !(self.platform.mobile && self.showing_conversation(window))
            && self.terminal.preview_due(
                Instant::now(),
                self.preview_refresh.active().is_some(),
                live_period,
            )
        {
            self.schedule_preview();
        }
        changed || had_input != (self.live.is_some(), self.line_input.is_some())
    }
    fn apply_live_event(
        &mut self,
        event: live_session::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use remuda_core::workspace::line_submission::LineOutcome;

        let outcome = match event {
            live_session::Event::Applied => LineOutcome::Written,
            live_session::Event::LineRejected(reason) => LineOutcome::Refused(reason),
            live_session::Event::NotAcknowledged => LineOutcome::Unconfirmed,
            live_session::Event::WheelUnavailable => return,
            live_session::Event::PasteUnavailable => {
                self.live_notice = Some("The terminal does not accept bracketed paste");
                return;
            }
        };
        let acknowledged = self.line_submission.settle(outcome);
        if let Some(notice) =
            remuda::workspace::presentation_policy::Policy::recovery().line_notice(outcome)
        {
            self.suspend_input();
            self.live_notice = Some(notice);
        } else {
            if let (Some(bytes), Some(editor)) = (acknowledged, &mut self.line_input) {
                editor.acknowledge(&bytes, window, cx);
            }
            self.live_notice = None;
            self.terminal.start_preview();
        }
    }

    fn start_preview_work(&mut self) -> Option<(RefreshTicket, Selection)> {
        let (ticket, selection) = self.preview_refresh.start()?;
        if self.selection.as_ref() == Some(&selection) && self.selection_current(&selection) {
            return Some((ticket, selection));
        }
        self.preview_refresh.complete(ticket);
        None
    }

    fn launch_preview(&mut self) {
        let Some((ticket, selection)) = self.start_preview_work() else {
            return;
        };
        let source = self.terminal.preview_source(&selection);
        let resize = self
            .terminal
            .viewport
            .session_resize(self.viewport.get())
            .filter(|size| self.live.is_some() && self.requested_size != Some(*size));
        if resize.is_some() {
            self.requested_size = resize;
        }
        let scroll = self.terminal_scroll.offset;
        let sender = self.preview_sender.clone();
        std::thread::spawn(move || {
            let result = source.read(&selection, resize, scroll);
            let _ = sender.send((ticket, selection, result));
        });
    }
    fn refresh(&mut self) {
        self.request_catalog(CatalogTarget::Sessions);
    }

    fn refresh_nodes(&mut self) {
        self.request_catalog(CatalogTarget::Nodes);
    }

    fn refresh_peer(&mut self, peer: String) {
        self.request_catalog(CatalogTarget::Peer(peer));
    }

    fn request_catalog(&mut self, target: CatalogTarget) {
        let effects = self.catalog.refresh(
            &mut self.catalog_state,
            target,
            CatalogInterest::new(self.selection.as_ref(), &self.expanded_peers),
            Instant::now(),
        );
        self.apply_catalog_effects(effects);
    }

    fn tick_catalog(&mut self, now: Instant) -> bool {
        let effects = self.catalog.tick(
            &mut self.catalog_state,
            CatalogInterest::new(self.selection.as_ref(), &self.expanded_peers),
            now,
        );
        let changed = !effects.is_empty();
        self.apply_catalog_effects(effects);
        changed
    }

    fn apply_catalog_effects(&mut self, effects: Vec<CatalogEffect>) {
        for effect in effects {
            match effect {
                #[cfg(any(test, not(target_os = "android")))]
                CatalogEffect::InvalidatePreview => {
                    self.cancel_preview_request();
                    if self.live.is_some() || self.line_input.is_some() {
                        self.suspend_input();
                    }
                }
                #[cfg(any(test, not(target_os = "android")))]
                CatalogEffect::ClearSelection => self.clear_preview(),
                CatalogEffect::ReconcileSelection => self.reconcile_selected_session(),
                #[cfg(any(test, not(target_os = "android")))]
                CatalogEffect::PruneExpanded => {
                    let peers = &self.catalog_state.peers;
                    self.expanded_peers.retain(|fp| peer_is_unique(peers, fp));
                    self.reconcile_focused_peer();
                }
                #[cfg(any(test, not(target_os = "android")))]
                CatalogEffect::StaleHelper => self.helper_changed = true,
                #[cfg(any(target_os = "ios", target_os = "android", test))]
                CatalogEffect::ExpandPeer(fp) => {
                    self.expanded_peers.insert(fp);
                }
                #[cfg(any(target_os = "ios", target_os = "android", test))]
                CatalogEffect::SuspendInput => self.suspend_input(),
            }
        }
    }

    fn peer_current(&self, fingerprint: &str) -> bool {
        self.catalog_state.peer_current(fingerprint)
    }

    fn reconcile_focused_peer(&mut self) {
        if matches!(
            &self.focused_row,
            TreeRow::Node(Some(fp)) | TreeRow::Session(Some(fp), _, _)
                if !peer_is_unique(&self.catalog_state.peers, fp)
        ) {
            self.focused_row = TreeRow::Node(None);
            self.node_details_requested = false;
        }
    }

    fn set_expanded(&mut self, peer: Option<String>, expanded: bool) {
        match peer {
            None => self.local_expanded = expanded,
            Some(fp) if expanded && self.peer_current(&fp) => {
                if self.expanded_peers.insert(fp.clone())
                    && self
                        .catalog_state
                        .remote_sessions
                        .get(&fp)
                        .is_none_or(|peer| {
                            !peer.rows_are_current() && peer.refresh.active().is_none()
                        })
                {
                    self.refresh_peer(fp);
                }
            }
            Some(fp) if !expanded => {
                self.expanded_peers.remove(&fp);
            }
            Some(_) => {}
        }
    }
    fn is_expanded(&self, peer: Option<&str>) -> bool {
        peer.map_or(self.local_expanded, |fp| self.expanded_peers.contains(fp))
    }
    fn showing_node_details(&self) -> bool {
        matches!(self.focused_row, TreeRow::Node(_)) && self.node_details_requested
    }

    fn can_force_close(&self, selected: &Selection) -> bool {
        self.node_operations.as_ref().is_some_and(|ops| {
            ops.can_force_close(&NodeTarget::from_peer(selected.peer.as_deref()))
        }) && matches!(
            self.selection_state(selected),
            SelectedSession::Current(_) | SelectedSession::Unavailable(_)
        )
    }

    fn confirm_force_close(
        &mut self,
        selected: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const STALE_CLOSE: &str =
            "Force close not sent · session catalog no longer confirms this instance";
        if !self.can_force_close(&selected) {
            self.workspace_notice = Some(STALE_CLOSE.into());
            return;
        }
        let peer = selected.peer.clone();
        let name = selected.name.clone();
        let node_label = peer
            .as_ref()
            .and_then(|fp| {
                self.catalog_state
                    .peers
                    .iter()
                    .find(|node| &node.fingerprint == fp)
            })
            .map_or_else(
                || self.primary_node_label(),
                |node| session_tree::display_label(&node.label),
            );
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            &format!(
                "Force close {} on {node_label}?",
                session_tree::display_label(&name)
            ),
            Some("This ends the session process and its host. Unsaved work may be lost."),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok("Force Close"),
            ],
            cx,
        );
        cx.spawn(async move |view, cx| {
            if confirmation.await.ok() != Some(1) {
                return;
            }
            let Ok(Some(operations)) = view.update(cx, |this, cx| {
                if this.can_force_close(&selected) {
                    return this.node_operations.clone();
                }
                this.workspace_notice = Some(STALE_CLOSE.into());
                cx.notify();
                None
            }) else {
                return;
            };
            let target = NodeTarget::from_peer(peer.as_deref());
            let result = cx
                .background_executor()
                .spawn(async move {
                    use remuda_core::protocol::Response;
                    match operations.force_close(target, name.clone(), selected.instance) {
                        Ok(Response::Ok) => format!("Force-closed {name}"),
                        Ok(Response::RemoteControlDisabled) => {
                            "Remote control is disabled on the host node".into()
                        }
                        Ok(Response::Error(error)) => error,
                        Ok(Response::Uncertain) => {
                            "Force close outcome could not be confirmed".into()
                        }
                        Ok(_) => "Daemon did not confirm force close".into(),
                        Err(error) => {
                            format!("Force close outcome could not be confirmed: {error}")
                        }
                    }
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.workspace_notice = Some(result);
                if let Some(peer) = peer {
                    this.refresh_peer(peer);
                } else {
                    this.request_catalog(CatalogTarget::SessionsSoon);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn selected_status_target(&self) -> Option<NodeTarget> {
        self.node_operations.as_ref()?;
        if !self.showing_node_details() || self.drive_selected {
            return None;
        }
        match &self.focused_row {
            TreeRow::Node(None) => Some(NodeTarget::Primary),
            TreeRow::Node(Some(fp)) if self.peer_current(fp) => Some(NodeTarget::Peer(fp.clone())),
            _ => None,
        }
    }

    fn update_selected_node_status(&mut self) {
        let node = self.selected_status_target();
        let operations = self.node_operations.clone();
        self.selected_node_status.update_with(node, move |target| {
            operations
                .ok_or_else(|| std::io::Error::other("node operations unavailable"))?
                .status(target)
        });
    }

    fn drain(&mut self) -> bool {
        let mut changed = false;
        while let Ok((ticket, selection, result)) = self.preview_results.try_recv() {
            if self.preview_refresh.complete(ticket) == Some(&selection)
                && self.selection.as_ref() == Some(&selection)
                && self.selection_current(&selection)
            {
                changed = true;
                match result {
                    Ok(body) => {
                        self.terminal.clear_preview_retry();
                        self.preview_received = Some(Instant::now());
                        if body.resize_refused && self.live.is_some() {
                            self.live_notice = Some("Terminal resize unavailable");
                        }
                        self.preview = Some(body);
                        self.preview_failed = false;
                        self.preview_failure = None;
                    }
                    Err(error) => {
                        match self.terminal.preview_failed(
                            error,
                            self.preview_received,
                            Instant::now(),
                        ) {
                            PreviewFailure::ReplaceSelection => {
                                self.clear_preview();
                                self.preview_failure = Some(error);
                                self.preview_failed = true;
                                self.refresh();
                                continue;
                            }
                            PreviewFailure::KeepRecentFrame => {
                                self.preview_failure = Some(error);
                                continue;
                            }
                            PreviewFailure::Unavailable => {}
                        }
                        self.helper_changed |= error == preview::Failure::StaleHelper;
                        self.preview_failure = Some(error);
                        self.preview_failed = true;
                        if !error.is_transient() {
                            self.preview = None;
                            self.preview_received = None;
                            self.terminal_selection.clear();
                        }
                    }
                }
            }
            self.launch_preview();
        }
        let effects = self.catalog.drain(
            &mut self.catalog_state,
            CatalogInterest::new(self.selection.as_ref(), &self.expanded_peers),
        );
        changed |= !effects.is_empty();
        self.apply_catalog_effects(effects);
        changed
    }
}
#[cfg(not(target_os = "android"))]
pub(super) fn run() {
    let mut worker_args = std::env::args().skip(1);
    let worker_status = match worker_args.next().as_deref() {
        Some("--internal-input-worker") => input_helper::worker(&worker_args.collect::<Vec<_>>()),
        Some("--internal-preview-worker") => preview::run_worker(worker_args.collect()),
        Some("--internal-list-worker") => {
            catalog_worker::list_worker(worker_args.next().as_deref())
        }
        Some("--internal-status-worker") => {
            node_operations::status_worker(worker_args.next().as_deref(), worker_args.next())
        }
        Some("--internal-nodes-worker") => {
            catalog_worker::nodes_worker(worker_args.next().as_deref())
        }
        Some("--internal-peer-worker") => catalog_worker::peer_worker(
            worker_args.next().as_deref(),
            worker_args.next().as_deref(),
        ),
        _ => return open_app(),
    };
    std::process::exit(worker_status);
}

#[cfg(not(target_os = "android"))]
fn open_app() {
    let destination = if std::env::args().nth(1).as_deref() == Some("--browser") {
        match std::env::args().nth(2) {
            Some(host) if remuda_client_core::ssh::valid_ssh_destination(&host) => Some(host),
            _ => {
                eprintln!("Expected a Browser SSH hostname, IP address or config alias");
                std::process::exit(2);
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "ios")]
    if destination.is_none() {
        let app = gpui_platform::application();
        let (sender, events) = async_channel::bounded(8);
        crate::platform::ios::invitation_scanner::install(sender.clone());
        app.on_open_urls(move |urls| {
            for url in urls {
                let _ = sender.try_send(crate::MobileEvent::OpenUrl(url));
            }
        });
        run_paired(
            app,
            Arc::new(crate::platform::ios::credentials::Keychain),
            events,
            WorkspacePlatform::current()
                .with_invitation_scanner(crate::platform::ios::invitation_scanner::open),
            |cx| crate::platform::mobile_font::register_terminal_font(cx),
        );
        return;
    }
    let browser = match destination
        .as_ref()
        .map(|_| remuda::cluster::operator::browser::Client::from_env())
        .transpose()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("Browser credentials: {error}");
            std::process::exit(1);
        }
    };
    #[cfg(target_os = "macos")]
    if destination.is_none() {
        use std::{cell::Cell, rc::Rc};
        let primary = match macos_lifecycle::PrimaryWindow::acquire() {
            Ok(Some(primary)) => primary,
            Ok(None) => return,
            Err(error) => {
                eprintln!("remuda gui: cannot open the Remuda window: {error}");
                std::process::exit(1);
            }
        };
        let window = Rc::new(Cell::new(LocalWindow::Closed));
        let app = gpui_kit::application().with_assets(WorkspaceIcons);
        let reopen = window.clone();
        app.on_reopen(move |cx| show_local_window(reopen.clone(), cx));
        app.run(move |cx| {
            macos_lifecycle::install_menu(cx, macos_lifecycle::WindowKind::Remuda);
            show_local_window(window.clone(), cx);
            cx.spawn(async move |cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if primary.take_open_request() {
                    cx.update(|cx| show_local_window(window.clone(), cx));
                }
            })
            .detach();
        });
        return;
    }
    #[cfg(windows)]
    webview::configure_platform();
    #[cfg(target_os = "ios")]
    let app = gpui_platform::application().with_assets(WorkspaceIcons);
    #[cfg(not(target_os = "ios"))]
    let app = gpui_kit::application().with_assets(WorkspaceIcons);
    #[cfg(target_os = "macos")]
    app.on_reopen(|cx| {
        if let Some(window) = cx.windows().first().copied() {
            macos_lifecycle::activate(window, cx);
        }
    });
    app.run(move |cx: &mut App| {
        let bounds = default_window_bounds(cx);
        if let Some(destination) = destination {
            #[cfg(target_os = "macos")]
            {
                macos_lifecycle::install_menu(cx, macos_lifecycle::WindowKind::Browser);
                cx.on_window_closed(|cx, _| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
            }
            let probe_host = destination.clone();
            let probe = cx
                .background_executor()
                .spawn(async move { SshWorkspace::connect(&probe_host) });
            cx.spawn(async move |cx| {
                let probed = probe.await;
                cx.update(|cx| {
                    let entry = match probed {
                        Ok(connection) => WorkspaceEntry::Connected(connection, browser.flatten()),
                        Err(BootstrapFailure::LegacyHelperMissing) => {
                            browser::open(cx, bounds, destination, browser.flatten());
                            return;
                        }
                        Err(failure) => WorkspaceEntry::Failed(destination, failure),
                    };
                    let opening = open_workspace(cx, bounds, entry);
                    activate_when_opened(cx, opening, |cx, error| {
                        eprintln!("remuda gui: cannot open the Browser window: {error}");
                        cx.quit();
                    });
                });
            })
            .detach();
            return;
        }
        #[cfg(not(target_os = "ios"))]
        {
            let opening = open_workspace(cx, bounds, WorkspaceEntry::Local);
            activate_when_opened(cx, opening, |cx, error| {
                eprintln!("remuda gui: cannot open the Remuda window: {error}");
                cx.quit();
            });
        }
    });
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn run_paired(
    app: gpui::Application,
    credentials: Arc<dyn crate::PairingCredentials>,
    events: async_channel::Receiver<crate::MobileEvent>,
    platform: WorkspacePlatform,
    prepare: impl FnOnce(&mut App) + 'static,
) {
    let app = app.with_assets(WorkspaceIcons);
    app.run(move |cx| {
        prepare(cx);
        pairing::open(cx, default_window_bounds(cx), events, credentials, platform);
    });
}

fn default_window_bounds(cx: &App) -> Bounds<gpui::Pixels> {
    Bounds::centered(None, size(px(1000.), px(650.)), cx)
}

/// Applies the saved theme choice and keeps `System` in step with the OS.
pub(crate) fn apply_theme(window: &mut Window, cx: &mut App) {
    if let Some(path) = crate::theme::preference_path() {
        let saved = crate::theme::load(&path);
        let preference = if path.exists() {
            saved
        } else {
            match remuda::workspace::presentation_policy::Policy::layout()
                .view_preferences(WorkspacePlatform::current().touch_dividers)
                .dark
            {
                Some(true) => crate::theme::Preference::Dark,
                Some(false) => crate::theme::Preference::Light,
                None => saved,
            }
        };
        crate::theme::set_preference(preference);
    }
    let os_dark = |window: &Window| {
        matches!(
            window.appearance(),
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        )
    };
    crate::theme::set_system_dark(os_dark(window));
    crate::widgets::sync_input_palette(cx);
    window
        .observe_window_appearance(move |window, cx| {
            crate::theme::set_system_dark(os_dark(window));
            crate::widgets::sync_input_palette(cx);
            window.refresh();
        })
        .detach();
    window.refresh();
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
enum LocalWindow {
    Closed,
    Opening,
    Open(gpui::AnyWindowHandle),
}

#[cfg(target_os = "macos")]
fn show_local_window(state: std::rc::Rc<std::cell::Cell<LocalWindow>>, cx: &mut App) {
    match state.get() {
        LocalWindow::Opening => return,
        LocalWindow::Open(window) if cx.windows().contains(&window) => {
            macos_lifecycle::activate(window, cx);
            return;
        }
        LocalWindow::Open(_) | LocalWindow::Closed => {}
    }
    state.set(LocalWindow::Opening);
    let opening = open_workspace(cx, default_window_bounds(cx), WorkspaceEntry::Local);
    cx.spawn(async move |cx| {
        let result = opening.await;
        cx.update(|cx| match result {
            Ok(window) => {
                let window = window.into();
                state.set(LocalWindow::Open(window));
                macos_lifecycle::activate(window, cx);
            }
            Err(error) => {
                state.set(LocalWindow::Closed);
                eprintln!("remuda gui: cannot open the Remuda window: {error}");
            }
        });
    })
    .detach();
}

pub(crate) fn activate_when_opened<T: 'static>(
    cx: &mut App,
    opening: gpui::Task<gpui::Result<T>>,
    on_failure: impl FnOnce(&mut App, String) + 'static,
) {
    cx.spawn(async move |cx| {
        let result = opening.await;
        cx.update(|cx| match result {
            Ok(_) => cx.activate(true),
            Err(error) => on_failure(cx, error.to_string()),
        });
    })
    .detach();
}

/// The window's root owns the task. A nested platform message pump can make
/// the app temporarily unavailable for one tick while that root is still alive.
pub(crate) fn refresh_window<T: 'static>(
    window: gpui::AnyWindowHandle,
    cx: &Context<T>,
    interval: Duration,
    refresh: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> gpui::Task<()> {
    cx.spawn(async move |view, cx| loop {
        cx.background_executor().timer(interval).await;
        let _ = window.update(cx, |_, window, cx| {
            view.update(cx, |view, cx| refresh(view, window, cx))
        });
    })
}

#[cfg(any(test, not(target_os = "android")))]
enum WorkspaceEntry {
    #[cfg(not(target_os = "ios"))]
    Local,
    Connected(
        SshWorkspace,
        Option<remuda::cluster::operator::browser::Client>,
    ),
    Failed(String, BootstrapFailure),
}

#[cfg(any(test, not(target_os = "android")))]
fn open_workspace(
    cx: &mut App,
    bounds: Bounds<gpui::Pixels>,
    entry: WorkspaceEntry,
) -> gpui::Task<gpui::Result<gpui::WindowHandle<LocalGui>>> {
    #[cfg(any(target_os = "macos", windows))]
    crate::platform::tray::watch_updates();
    #[cfg(any(target_os = "macos", windows))]
    let browser = !matches!(&entry, WorkspaceEntry::Local);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        move |window, cx| {
            #[cfg(target_os = "macos")]
            macos_lifecycle::install_window(
                window,
                cx,
                if browser {
                    macos_lifecycle::WindowKind::Browser
                } else {
                    macos_lifecycle::WindowKind::Remuda
                },
            );
            #[cfg(windows)]
            {
                window.set_window_title(if browser { "Remuda Browser" } else { "Remuda" });
                windows_icon::install(window);
                windows_input::install(window);
            }
            apply_theme(window, cx);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let window = window.window_handle();
            cx.new(move |cx| {
                let mut gui = match &entry {
                    WorkspaceEntry::Connected(connection, _) => {
                        let mut gui = LocalGui::with_ssh(connection);
                        gui.platform.initialize_notifications();
                        gui.notifications
                            .connect(events::Connection::Ssh(connection.clone()));
                        gui
                    }
                    WorkspaceEntry::Failed(destination, failure) => {
                        LocalGui::with_ssh_failure(destination.clone(), *failure)
                    }
                    #[cfg(not(target_os = "ios"))]
                    WorkspaceEntry::Local => {
                        let mut gui = LocalGui::new();
                        gui.platform.initialize_notifications();
                        gui.notifications.connect(events::Connection::Local);
                        gui
                    }
                };
                gui.tree_focus = Some(focus);
                let live_focus = cx.focus_handle();
                gui.live_focus = Some(live_focus.clone());
                match entry {
                    WorkspaceEntry::Connected(connection, client) => {
                        gui.documents =
                            Some(cx.new(|cx| {
                                browser::Browser::ssh(connection, client, live_focus, cx)
                            }));
                    }
                    WorkspaceEntry::Failed(..) => {}
                    #[cfg(not(target_os = "ios"))]
                    WorkspaceEntry::Local => {
                        let client = match remuda::cluster::operator::browser::Client::from_env() {
                            Ok(client) => client,
                            Err(error) => {
                                eprintln!("Remuda Drive credentials: {error}");
                                None
                            }
                        };
                        gui.documents =
                            Some(cx.new(|cx| browser::Browser::local(client, live_focus, cx)));
                    }
                }

                gui.refresh();
                gui.refresh_nodes();
                gui.start_refresh(window, cx);
                gui
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::catalog::CatalogDirectory;
    use crate::workspace::session::session_rows;
    use crate::workspace::STALE_HELPER;

    fn pause_preview_worker(gui: &mut LocalGui) -> RefreshTicket {
        gui.preview_refresh.select(&Selection {
            peer: None,
            name: "old".into(),
            instance: "old".into(),
        });
        let (ticket, _) = gui.preview_refresh.start_now().unwrap();
        gui.preview_refresh.invalidate();
        ticket
    }

    fn take_preview_work(gui: &mut LocalGui) -> (RefreshTicket, Selection) {
        let paused = gui.preview_refresh.active().unwrap();
        gui.preview_refresh.complete(paused);
        gui.start_preview_work().unwrap()
    }

    #[gpui::test]
    async fn workspace_refresh_survives_a_reentrant_window_update(cx: &mut gpui::TestAppContext) {
        // Use the production ticker with a disconnected workspace so that no
        // daemon or network requests are needed for this scheduler test.
        let opening = cx.update(|app| {
            open_workspace(
                app,
                default_window_bounds(app),
                WorkspaceEntry::Failed("fixture".into(), BootstrapFailure::SshConnection),
            )
        });
        let window = opening.await.unwrap();
        cx.run_until_parked();

        let executor = cx.background_executor.clone();
        let mut nested = cx.to_async();
        let interval = Duration::from_millis(150);
        window
            .update(cx, |gui, _, cx| {
                let focus = cx.focus_handle();
                let documents = cx.new(|cx| browser::Browser::with_queued_drive_result(focus, cx));
                gui.documents = Some(documents.clone());
                let selection = Selection {
                    peer: None,
                    name: "fixture".into(),
                    instance: "instance".into(),
                };
                gui.catalog_state.sessions.replace(vec![row("fixture")]);
                gui.selection = Some(selection.clone());
                gui.preview_refresh.select(&selection);
                let (ticket, selection) = gui.preview_refresh.start_now().unwrap();
                gui.preview_sender
                    .send((ticket, selection, Ok(Screen::from("new terminal output"))))
                    .unwrap();

                assert!(window.update(&mut nested, |_, _, _| ()).is_err());
                executor.advance_clock(interval);
                while executor.tick() {}
                assert!(gui.preview.is_none());
                assert!(!documents.read(cx).has_document());
            })
            .unwrap();
        assert!(window.update(&mut nested, |_, _, _| ()).is_ok());

        executor.advance_clock(interval);
        cx.run_until_parked();
        let view = window
            .update(cx, |gui, window, cx| {
                assert_eq!(
                    gui.preview.as_ref().map(|screen| screen.text.as_str()),
                    Some("new terminal output"),
                    "the production ticker must drain results after one busy frame"
                );
                assert!(
                    gui.documents.as_ref().unwrap().read(cx).has_document(),
                    "the same tick must open the queued Drive document"
                );
                window.remove_window();
                cx.weak_entity()
            })
            .unwrap();
        cx.run_until_parked();
        assert!(view.upgrade().is_none());
        executor.advance_clock(interval);
        cx.run_until_parked();
        assert!(!cx.dispatcher.advance_clock_to_next_timer());
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn local_gui_reuses_the_open_window_and_recreates_a_closed_one(cx: &mut gpui::TestAppContext) {
        use std::{cell::Cell, rc::Rc};
        let state = Rc::new(Cell::new(LocalWindow::Closed));
        cx.update(|app| {
            show_local_window(state.clone(), app);
            show_local_window(state.clone(), app);
            assert!(matches!(state.get(), LocalWindow::Opening));
        });
        cx.run_until_parked();
        let first = cx.update(|app| {
            let LocalWindow::Open(first) = state.get() else {
                panic!("Remuda window did not open");
            };
            show_local_window(state.clone(), app);
            assert!(matches!(state.get(), LocalWindow::Open(window) if window == first));
            assert_eq!(app.windows().len(), 1);
            first
                .update(app, |_, window, _| window.remove_window())
                .unwrap();
            first
        });
        cx.run_until_parked();
        cx.update(|app| {
            assert!(app.windows().is_empty());
            show_local_window(state.clone(), app);
        });
        cx.run_until_parked();
        cx.update(|app| {
            assert!(matches!(state.get(), LocalWindow::Open(window) if window != first));
            assert_eq!(app.windows().len(), 1);
        });
    }

    #[gpui::test]
    fn open_remuda_keeps_the_session_when_showing_drive_and_documents(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            let documents = cx.new(|cx| browser::Browser::local(None, focus.clone(), cx));
            let mut gui = LocalGui::new();
            gui.live_focus = Some(focus);
            gui.documents = Some(documents);
            gui.catalog_state.sessions.replace(vec![row("research")]);
            gui.preview = Some(
                terminal_view::Screen::from_cells(vec![vec![
                    remuda_core::session::agent::StyledCell {
                        text: "terminal output".into(),
                        hyperlink: Some("remuda:///docs/guide.md".into()),
                        ..Default::default()
                    },
                ]])
                .unwrap(),
            );
            gui
        });
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        assert!(cx.debug_bounds("local-sessions-tab").is_some());
        assert!(cx.debug_bounds("local-drive-tab").is_some());
        assert!(cx.debug_bounds("session-0").is_some());
        assert!(cx.debug_bounds("terminal-link-0-0").is_some());
        view.update_in(cx, |gui, window, cx| {
            gui.documents
                .as_ref()
                .unwrap()
                .update(cx, |docs, cx| docs.seed_test_document(window, cx));
            cx.notify();
        });
        assert!(cx.debug_bounds("browser-document-body").is_some());
        cx.simulate_resize(gpui::size(px(1420.), px(720.)));
        view.update(cx, |_, cx| cx.notify());
        assert!(cx.debug_bounds("browser-document-body").unwrap().size.width > px(1000.));

        assert!(cx.debug_bounds("local-terminal-tab").is_none());
        assert!(cx.debug_bounds("document-layout").is_none());
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        let terminal = cx.debug_bounds("local-terminal-tab").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            !gui.documents.as_ref().unwrap().read(app).showing_document()
                && gui.preview.as_ref().unwrap().text.trim_end() == "terminal output"
        }));
    }

    #[gpui::test]
    fn clicking_local_terminal_file_link_opens_the_document_pane(cx: &mut gpui::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("guide.md");
        std::fs::write(&path, "# Opened from terminal").unwrap();
        let uri = url::Url::from_file_path(path).unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            let mut gui = LocalGui::new();
            gui.documents = Some(cx.new(|cx| browser::Browser::local(None, focus, cx)));
            pause_preview_worker(&mut gui);
            gui.catalog_state.sessions.replace(vec![row("local")]);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui.preview = Some(
                terminal_view::Screen::from_cells(vec![vec![
                    remuda_core::session::agent::StyledCell {
                        text: "Open guide".into(),
                        hyperlink: Some(uri.to_string()),
                        ..Default::default()
                    },
                ]])
                .unwrap(),
            );
            gui
        });
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        let link = cx.debug_bounds("terminal-link-0-0").unwrap();
        cx.simulate_click(link.center(), gpui::Modifiers::none());
        let timeout = Instant::now() + Duration::from_secs(3);
        while cx.debug_bounds("browser-document-body").is_none() {
            assert!(Instant::now() < timeout, "the linked document did not open");
            view.update_in(cx, |gui, window, cx| {
                gui.documents
                    .as_ref()
                    .unwrap()
                    .update(cx, |docs, cx| docs.tick(window, cx));
                cx.notify();
            });
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    fn workspace_tabs_keep_navigation_out_of_the_local_composer(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let input_focus = cx.focus_handle();
            let documents = cx.new(|cx| browser::Browser::local(None, input_focus.clone(), cx));
            let mut gui = LocalGui::new();
            gui.live_focus = Some(input_focus);
            gui.documents = Some(documents);
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui.open_session_composer(window, cx);
            gui.line_input.as_ref().unwrap().insert("draft", window, cx);
            gui
        });
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        cx.update(|window, app| window.draw(app).clear(app));
        cx.simulate_keystrokes("ctrl-tab end home right");
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .sidebar_tabs_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
            gui.tick(window, cx);
            assert!(!gui.drive_selected);
            assert!(gui.live.is_some());
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        let traverse_tabs =
            |cx: &mut gpui::VisualTestContext,
             key: &str,
             target: fn(&LocalGui) -> Option<&gpui::FocusHandle>| {
                // Sidebar actions can add stops between the two groups.
                for _ in 0..16 {
                    cx.simulate_keystrokes(key);
                    let arrived = view.update_in(cx, |gui, window, cx| {
                        let editor = gui.line_input.as_ref().unwrap();
                        assert!(!gpui::Focusable::focus_handle(editor.state.read(cx), cx)
                            .contains_focused(window, cx));
                        assert_eq!(editor.bytes(cx).unwrap(), b"draft\r");
                        assert!(!gui.drive_selected);
                        assert!(!gui.documents.as_ref().unwrap().read(cx).showing_document());
                        target(gui).unwrap().contains_focused(window, cx)
                    });
                    if arrived {
                        return;
                    }
                }
                panic!("{key} never reached the expected workspace tab group");
            };
        traverse_tabs(cx, "tab", |gui| gui.content_tabs_focus.as_ref());
        cx.simulate_keystrokes("end");
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .content_tabs_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
        });
        view.read_with(cx, |gui, app| {
            assert!(!gui.drive_selected);
            assert!(!gui.documents.as_ref().unwrap().read(app).showing_document());
        });
        traverse_tabs(cx, "shift-tab", |gui| gui.sidebar_tabs_focus.as_ref());
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .sidebar_tabs_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
        });
        cx.simulate_keystrokes("end enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(view.read_with(cx, |gui, _| gui.drive_selected));
        let sessions = cx.debug_bounds("local-sessions-tab").unwrap();
        cx.simulate_click(sessions.center(), gpui::Modifiers::none());
        assert!(view.read_with(cx, |gui, _| !gui.drive_selected));

        let terminal = cx.debug_bounds("local-terminal-tab").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        cx.simulate_keystrokes("ctrl-shift-tab");
        traverse_tabs(cx, "shift-tab", |gui| gui.content_tabs_focus.as_ref());
        cx.simulate_keystrokes("end space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert!(view.read_with(cx, |gui, app| gui
            .documents
            .as_ref()
            .unwrap()
            .read(app)
            .showing_document()));

        view.update_in(cx, |gui, window, cx| {
            gui.documents
                .as_ref()
                .unwrap()
                .update(cx, |docs, cx| docs.seed_test_document(window, cx));
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(1119.), px(720.)));
        assert!(cx.debug_bounds("local-split-tab").is_none());
        assert!(cx.debug_bounds("browser-document-body").is_some());
        assert!(cx.debug_bounds("session-pane").is_none());
        cx.simulate_resize(gpui::size(px(1120.), px(720.)));
        assert!(cx.debug_bounds("local-split-tab").is_none());
        assert!(cx.debug_bounds("terminal-layout").is_some());
        let tabs = cx.debug_bounds("document-tab-bar").unwrap();
        assert!(tabs.contains(&cx.debug_bounds("document-layout").unwrap().center()));
        let divider = cx.debug_bounds("document-split-divider").unwrap();
        let document = cx.debug_bounds("browser-document-body").unwrap();
        let terminal_pane = cx.debug_bounds("session-pane").unwrap();
        let start = divider.center();
        let end = gpui::point(start.x - px(80.), start.y);
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: start,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseMoveEvent {
            pressed_button: Some(gpui::MouseButton::Left),
            position: end,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: end,
            ..Default::default()
        });
        let resized = cx.debug_bounds("browser-document-body").unwrap();
        assert_eq!(resized.size.width, document.size.width + px(80.));
        assert_eq!(
            cx.debug_bounds("session-pane").unwrap().size.width,
            terminal_pane.size.width - px(80.)
        );
        cx.simulate_event(gpui::MouseMoveEvent {
            pressed_button: Some(gpui::MouseButton::Left),
            position: gpui::point(end.x + px(40.), end.y),
            ..Default::default()
        });
        assert_eq!(cx.debug_bounds("browser-document-body").unwrap(), resized);
        cx.simulate_resize(gpui::size(px(1119.), px(720.)));
        assert!(cx.debug_bounds("document-split-divider").is_none());
        cx.simulate_resize(gpui::size(px(1120.), px(720.)));
        assert_eq!(cx.debug_bounds("browser-document-body").unwrap(), resized);

        assert!(cx.debug_bounds("local-terminal-tab").is_none());
        let session = cx.debug_bounds("session-pane").unwrap();
        let maximize = cx.debug_bounds("terminal-layout").unwrap();
        cx.simulate_click(maximize.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("browser-document-body").is_none());
        assert!(cx.debug_bounds("document-split-divider").is_none());
        assert!(cx.debug_bounds("session-pane").unwrap().size.width > session.size.width);
        let restore = cx.debug_bounds("terminal-layout").unwrap();
        cx.simulate_click(restore.center(), gpui::Modifiers::none());
        assert_eq!(
            cx.debug_bounds("session-pane").unwrap().size.width,
            session.size.width
        );

        let maximize = cx.debug_bounds("document-layout").unwrap();
        cx.simulate_click(maximize.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("session-pane").is_none());
        assert!(cx.debug_bounds("document-split-divider").is_none());
        assert!(cx.debug_bounds("browser-document-body").unwrap().size.width > resized.size.width);
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .documents
                .as_ref()
                .unwrap()
                .read(cx)
                .owns_document_focus(window, cx));
            gui.tick(window, cx);
            assert!(gui.live.is_some());
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        let restore = cx.debug_bounds("document-layout").unwrap();
        cx.simulate_click(restore.center(), gpui::Modifiers::none());
        assert_eq!(cx.debug_bounds("browser-document-body").unwrap(), resized);

        let terminal = cx.debug_bounds("terminal-layout").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("browser-document-body").is_none());
        assert!(cx.debug_bounds("session-pane").is_some());
    }

    #[gpui::test]
    #[cfg(not(target_os = "ios"))]
    fn theme_button_cycles_system_light_dark_without_reopening(cx: &mut gpui::TestAppContext) {
        use crate::theme::{Preference, DARK, LIGHT};
        let (_view, cx) = cx.add_window_view(|_, _| LocalGui::new());
        let mut seen = Vec::new();
        for _ in 0..3 {
            let button = cx.debug_bounds("tree-theme").unwrap();
            cx.simulate_click(button.center(), gpui::Modifiers::none());
            seen.push((crate::theme::preference(), theme().bg));
        }
        assert_eq!(
            seen,
            [
                (Preference::Light, LIGHT.bg),
                (Preference::Dark, DARK.bg),
                (Preference::System, DARK.bg),
            ]
        );
    }
    #[gpui::test]
    fn helper_abi_error_shows_restart_notice(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| LocalGui::new());
        view.update(cx, |gui, cx| {
            let ticket = gui.catalog_state.session_refresh.start_now().unwrap();
            gui.catalog_state
                .sender
                .send((ticket, Err(STALE_HELPER.into())))
                .unwrap();
            gui.drain();
            cx.notify();
        });
        assert!(cx.read(|app| view.read(app).helper_changed));
        assert!(cx.debug_bounds("helper-changed").is_some());
    }
    #[gpui::test]
    #[ignore = "run the isolated real-daemon acceptance supervisor"]
    fn real_local_daemon_reaches_session_row(cx: &mut gpui::TestAppContext) {
        assert!(std::env::var_os("REMUDA_GUI_ACCEPTANCE_WORKER").is_some());
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.refresh();
            gui
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let expect_stale = std::env::var_os("REMUDA_GUI_EXPECT_STALE").is_some();
        loop {
            view.update(cx, |gui, cx| {
                gui.drain();
                cx.notify();
            });
            cx.run_until_parked();
            let found = cx.read(|app| {
                let gui = view.read(app);
                if expect_stale {
                    gui.helper_changed
                } else {
                    gui.catalog_state
                        .sessions
                        .iter()
                        .any(|row| row.name == "local-gui-proof" && row.alive)
                }
            });
            if found {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "real session did not reach the GUI model"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if expect_stale {
            assert!(cx.debug_bounds("helper-changed").is_some());
            assert!(cx.read(|app| view.read(app).catalog_state.sessions.is_empty()));
            return;
        }
        assert!(cx.read(|app| view.read(app).expanded_peers.is_empty()));
        assert_eq!(
            cx.read(|app| view.read(app).catalog_state.sessions.len()),
            1,
            "fixture must have exactly one local session"
        );
        assert_eq!(
            cx.read(|app| view.read(app).catalog_state.sessions[0].name.clone()),
            "local-gui-proof"
        );
        assert!(
            cx.debug_bounds("session-0").is_some(),
            "exact local session row was not laid out"
        );
        let node = cx.debug_bounds("node-local").unwrap();
        cx.simulate_click(node.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("selected-node-status").is_some());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            view.update(cx, |gui, cx| {
                gui.update_selected_node_status();
                cx.notify();
            });
            cx.run_until_parked();
            let sampled = cx.read(|app| {
                let gui = view.read(app);
                let target = gui.selected_status_target().unwrap();
                let details = gui.selected_node_status.details_for(&target);
                details.age.is_some()
                    && details
                        .metrics
                        .iter()
                        .all(|metric| metric.percent.is_some())
            });
            if sampled {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "live metrics did not reach the GUI"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn peer(fp: &str, name: &str) -> Peer {
        Peer {
            fingerprint: fp.into(),
            label: name.into(),
            admitted: true,
        }
    }
    #[test]
    fn peer_selection_requires_unique_current_full_fingerprint() {
        let mut gui = LocalGui::new();
        gui.catalog_state.pause_peer_worker();
        gui.catalog_state.peers = vec![peer("full-a", "same"), peer("full-b", "same")];
        gui.set_expanded(Some("full-a".into()), true);
        assert!(gui.expanded_peers.contains("full-a"));
        gui.catalog_state.nodes_loading = true;
        gui.set_expanded(Some("full-b".into()), true);
        assert!(!gui.expanded_peers.contains("full-b"));
        gui.catalog_state.nodes_loading = false;
        gui.catalog_state.nodes_error = true;
        assert!(!gui.peer_current("full-a"));
        gui.catalog_state.nodes_error = false;
        gui.catalog_state.peers.push(peer("full-a", "duplicate"));
        assert!(!gui.peer_current("full-a"));
        assert!(gui.peer_current("full-b"));
        assert!(!gui.peer_current("same"));
        gui.catalog_state.peers.push(Peer {
            admitted: false,
            ..peer("full-b", "revoked duplicate")
        });
        assert!(!gui.peer_current("full-b"));
    }
    #[test]
    fn peers_load_independently_and_directory_changes_discard_late_replies() {
        let mut gui = LocalGui::new();
        gui.catalog_state.peers = vec![peer("a", "alpha"), peer("b", "beta")];
        gui.catalog_state.pause_peer_worker();
        gui.set_expanded(Some("a".into()), true);
        let a = gui.catalog_state.start_test_peer_job();
        gui.catalog_state
            .remote_sender
            .send((a, Ok(vec![row("session-a")])))
            .unwrap();
        gui.drain();
        assert_eq!(
            gui.catalog_state.remote_sessions["a"].rows[0].name,
            "session-a"
        );

        gui.catalog_state.pause_peer_worker();
        gui.set_expanded(Some("b".into()), true);
        let b = gui.catalog_state.start_test_peer_job();
        assert!(gui.catalog_state.remote_sessions["b"].loading);
        gui.catalog_state.node_refresh.start_now().unwrap();
        gui.refresh_nodes();
        gui.catalog_state
            .remote_sender
            .send((b, Ok(vec![row("stale")])))
            .unwrap();
        gui.drain();
        assert!(gui.catalog_state.remote_sessions["b"].rows.is_empty());
        assert!(!gui.catalog_state.remote_sessions["a"].rows.is_current());
    }

    #[test]
    fn peer_failure_retains_stale_rows_and_exact_instance_identity() {
        let mut gui = LocalGui::new();
        gui.catalog_state.peers = vec![peer("a", "a")];
        gui.catalog_state.pause_peer_worker();
        gui.set_expanded(Some("a".into()), true);
        let job = gui.catalog_state.start_test_peer_job();
        gui.catalog_state
            .remote_sender
            .send((job, Ok(vec![row("proof")])))
            .unwrap();
        gui.drain();
        assert_eq!(
            gui.catalog_state.remote_sessions["a"].rows[0]
                .instance_id
                .as_deref(),
            Some("instance")
        );
        gui.catalog_state.pause_peer_worker();
        gui.refresh_peer("a".into());
        let job = gui.catalog_state.start_test_peer_job();
        gui.catalog_state
            .remote_sender
            .send((job, Err("offline".into())))
            .unwrap();
        gui.drain();
        let peer = &gui.catalog_state.remote_sessions["a"];
        assert!(!peer.rows.is_current() && !peer.loading);
        assert_eq!(peer.rows[0].name, "proof");
        let status = gui.catalog_state.peer_status("a").unwrap();
        assert_eq!(status.state, cluster_status::Reachability::Connecting);
        assert!(status.last_updated_at.is_some());
    }

    #[test]
    fn queued_peer_work_is_not_dispatched_after_revocation_or_duplicate() {
        for duplicate in [false, true] {
            let mut gui = LocalGui::new();
            gui.catalog_state.peers = vec![peer("a", "a")];
            let active = gui.catalog_state.pause_peer_worker();
            gui.set_expanded(Some("a".into()), true);
            if duplicate {
                gui.catalog_state.peers.push(peer("a", "duplicate"));
            } else {
                gui.catalog_state.peers[0].admitted = false;
            }
            gui.catalog_state
                .remote_sender
                .send((active, Ok(vec![])))
                .unwrap();
            gui.drain();
            assert!(gui.catalog_state.peer_work_is_idle());
            assert!(gui.catalog_state.remote_sessions["a"].rows.is_empty());
        }
    }
    #[gpui::test]
    fn tree_filters_navigation_without_discarding_the_preview(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            let mut ended = row("test-runner");
            ended.alive = false;
            gui.catalog_state
                .sessions
                .replace(vec![row("codex-main"), ended]);
            gui.preview = Some("saved screen".into());
            gui
        });
        view.update_in(cx, |gui, window, cx| {
            gui.tree_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("/ r u n n e r down");
        assert!(cx.read(|app| {
            let gui = view.read(app);
            gui.search.as_deref() == Some("runner")
                && gui.tree_rows().len() == 2
                && matches!(&gui.focused_row, TreeRow::Session(_, name, _) if name == "test-runner")
                && gui.preview.as_ref().map(|screen| screen.text.as_str()) == Some("saved screen")
        }));
        cx.simulate_keystrokes("escape");
        cx.simulate_keystrokes("!");
        assert!(
            cx.read(|app| view.read(app).attention_only && view.read(app).tree_rows().len() == 2)
        );
    }

    #[gpui::test]
    fn session_sidebar_and_selected_row_follow_system_palette(app: &mut gpui::TestAppContext) {
        let (_, cx) = app.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            gui.catalog_state.pause_peer_worker();
            gui.local_expanded = true;
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));

        for (dark, expected) in [
            (false, &crate::theme::LIGHT),
            (true, &crate::theme::DARK),
            (false, &crate::theme::LIGHT),
        ] {
            cx.update(|window, cx| {
                crate::theme::set_system_dark(dark);
                window.refresh();
                window.draw(cx).clear(cx);
            });
            let sidebar = cx.debug_bounds("session-sidebar").unwrap();
            let session = cx.debug_bounds("session-0").unwrap();
            cx.update(|window, _| {
                let quads = window.painted_quads();
                let scale = window.scale_factor();
                for (bounds, color) in [(sidebar, expected.sidebar), (session, expected.selected)] {
                    assert!(
                        quads.iter().any(|quad| {
                            quad.bounds == bounds.scale(scale)
                                && quad.background == rgb(color).into()
                        }),
                        "expected sidebar or row fill {color:06x} in {bounds:?}"
                    );
                }
            });
        }
    }

    #[gpui::test]
    #[cfg(not(target_os = "ios"))]
    fn sidebar_toggles_preserve_tree_shortcuts_and_focus(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            let mut failed = row("failed");
            failed.alive = false;
            gui.catalog_state
                .sessions
                .replace(vec![row("agent"), failed]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            let live_focus = cx.focus_handle();
            gui.live_focus = Some(live_focus);
            gui.open_session_composer(window, cx);
            gui.line_input.as_ref().unwrap().insert("draft", window, cx);
            gui
        });
        view.update_in(cx, |gui, window, cx| {
            gui.attention_focus.as_ref().unwrap().focus(window, cx);
            gui.tick(window, cx);
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        view.update_in(cx, |gui, window, _| {
            assert!(gui.attention_only);
            assert_eq!(gui.tree_rows().len(), 2);
            assert!(gui.local_expanded);
            assert!(!gui.node_details_requested);
            assert_eq!(gui.selection.as_ref().unwrap().name, "agent");
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
        });
        cx.simulate_keystrokes("!");
        assert!(!view.read_with(cx, |gui, _| gui.attention_only));
        let attention = cx.debug_bounds("tree-filter").unwrap();
        cx.simulate_click(attention.center(), gpui::Modifiers::none());
        assert!(view.read_with(cx, |gui, _| gui.attention_only));

        view.update_in(cx, |gui, window, cx| {
            gui.keys_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert!(cx.debug_bounds("tree-shortcuts").is_some());
        view.update_in(cx, |gui, window, _| {
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
        });
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("tree-shortcuts").is_none());
        cx.simulate_keystrokes("?");
        assert!(cx.debug_bounds("tree-shortcuts").is_some());
        let keys = cx.debug_bounds("tree-help").unwrap();
        cx.simulate_click(keys.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("tree-shortcuts").is_none());
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn right_click_on_unavailable_session_only_opens_the_context_menu(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            gui.catalog_state.pause_peer_worker();
            gui.local_expanded = true;
            let mut unavailable = row("unavailable");
            unavailable.alive = false;
            unavailable.unavailable = true;
            gui.catalog_state.sessions.replace(vec![unavailable]);
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));
        assert!(cx.debug_bounds("session-context-menu").is_none());
        let row = cx.debug_bounds("session-0").unwrap();
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Right,
            position: row.center(),
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        assert!(!cx.has_pending_prompt());
        let action = cx.debug_bounds("session-menu-force-close").unwrap();
        assert!(cx.read(|app| {
            let gui = view.read(app);
            gui.workspace_notice.is_none()
                && gui.selection.is_none()
                && gui.catalog_state.sessions.len() == 1
                && gui
                    .session_menu
                    .as_ref()
                    .is_some_and(|(_, target)| target.name == "unavailable")
        }));
        cx.simulate_click(action.center(), gpui::Modifiers::none());
        assert!(cx.has_pending_prompt());
        assert!(cx.debug_bounds("session-context-menu").is_none());
        cx.simulate_prompt_answer("Cancel");
        assert!(cx.read(|app| view.read(app).workspace_notice.is_none()));

        view.update_in(cx, |gui, window, cx| {
            gui.confirm_force_close(
                Selection {
                    peer: None,
                    name: "unavailable".into(),
                    instance: gui.catalog_state.sessions[0].instance_id.clone().unwrap(),
                },
                window,
                cx,
            );
            gui.catalog_state.sessions.mark_stale();
            cx.notify();
        });
        cx.simulate_prompt_answer("Force Close");
        cx.run_until_parked();
        assert!(cx.read(|app| view.read(app).workspace_notice.as_deref()
            == Some("Force close not sent · session catalog no longer confirms this instance")));
    }

    #[gpui::test]
    #[cfg(not(target_os = "ios"))]
    fn session_inbox_menu_reads_another_session_and_back_keeps_the_terminal_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        use remuda_client_core::inbox::Inbox;
        use remuda_core::{protocol::Response, workspace::inbox::InboxOp};
        use std::sync::Mutex;

        struct Mailbox(Arc<Mutex<Vec<InboxOp>>>);
        impl Inbox for Mailbox {
            fn supports(&self, _: &Selection) -> bool {
                true
            }
            fn request(&self, operation: InboxOp) -> std::io::Result<Response> {
                let older = matches!(
                    operation,
                    InboxOp::SessionInbox {
                        before_seq: Some(_),
                        ..
                    }
                );
                self.0.lock().unwrap().push(operation);
                Ok(Response::Value(if older {
                    r#"{"messages":[]}"#.into()
                } else {
                    serde_json::json!({"previous_before_seq":14, "messages":[{
                        "message_id":"first", "thread_id":"first", "from":{"alias":"sender"},
                        "subject":"Inbox mail", "created_at":"2026-12-22T01:00:00Z",
                        "text":"Read only", "is_read":false
                    }]})
                    .to_string()
                }))
            }
        }
        let commands = Arc::new(Mutex::new(Vec::new()));
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            let agent = row("working");
            gui.local_expanded = true;
            gui.catalog_state
                .sessions
                .replace(vec![agent.clone(), row("recipient")]);
            pause_preview_worker(&mut gui);
            gui.catalog_state.pause_peer_worker();
            gui.select_session(None, agent);
            gui.live_focus = Some(cx.focus_handle());
            gui.open_session_composer(window, cx);
            gui.line_input.as_ref().unwrap().insert("draft", window, cx);
            gui.configure_operator_inbox(Mailbox(commands.clone()));
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));
        let target = cx.debug_bounds("session-1").unwrap();
        let right_click = gpui::MouseDownEvent {
            button: gpui::MouseButton::Right,
            position: target.center(),
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        };
        cx.simulate_event(right_click.clone());
        view.update_in(cx, |gui, window, cx| assert!(gui.navigate_back(window, cx)));
        assert!(cx.debug_bounds("session-context-menu").is_none());
        cx.simulate_event(right_click);
        let item = cx.debug_bounds("session-menu-open-inbox").unwrap();
        cx.simulate_click(item.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-inbox").is_some());
        assert!(cx.debug_bounds("session-pane").is_none());
        let older = cx.debug_bounds("session-inbox-older").unwrap();
        cx.simulate_click(older.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("session-inbox").is_none());
        view.update_in(cx, |gui, _, app| {
            assert_eq!(gui.selection.as_ref().unwrap().name, "working");
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(app).unwrap(),
                b"draft\r"
            );
        });
        view.update_in(cx, |gui, _, cx| {
            gui.platform = WorkspacePlatform::touch(|window| gpui::Bounds {
                origin: gpui::point(px(0.), px(0.)),
                size: window.viewport_size(),
            });
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(384.), px(700.)));
        view.update_in(cx, |gui, window, cx| gui.set_sidebar_open(true, window, cx));
        cx.background_executor
            .advance_clock(Duration::from_millis(250));
        let target = cx.debug_bounds("session-1").unwrap();
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Right,
            position: gpui::point(target.right() - px(16.), target.center().y),
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        let item = cx.debug_bounds("session-menu-open-inbox").unwrap();
        let over_row = gpui::point(item.center().x, item.top() + px(4.));
        assert!(item.contains(&over_row) && target.contains(&over_row));
        cx.simulate_click(over_row, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-inbox").is_some());
        assert!(
            view.read_with(cx, |gui, _| gui.selection.as_ref().unwrap().name
                == "working")
        );

        let commands = commands.lock().unwrap();
        assert!(matches!(commands.as_slice(), [
            InboxOp::SessionInbox { session, instance_id, before_seq: None },
            InboxOp::SessionInbox { session: next, instance_id: pinned, before_seq: Some(14) },
            InboxOp::SessionInbox { session: touch, instance_id: touched, before_seq: None },
        ] if session == "recipient" && next == session && instance_id == pinned
             && touch == session && instance_id == touched));
    }

    #[gpui::test]
    fn failed_ssh_startup_uses_common_workspace_without_polling_locally(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui =
                LocalGui::with_ssh_failure("office".into(), BootstrapFailure::SshConnection);
            gui.refresh();
            gui.refresh_nodes();
            gui.tick_catalog(Instant::now());
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));
        assert!(cx.debug_bounds("ssh-startup-error").is_some());
        assert!(cx.debug_bounds("node-tree").is_some());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            gui.primary_node_label() == "office"
                && gui.catalog_state.session_refresh.active().is_none()
                && gui.catalog_state.node_refresh.active().is_none()
                && gui.documents.is_none()
                && gui.node_operations.is_none()
        }));
    }

    #[gpui::test]
    fn node_selection_shows_details_and_session_selection_restores_the_pane(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            gui.catalog_state.pause_peer_worker();
            gui.catalog_state.sessions.replace(vec![row("local")]);
            gui.catalog_state.peers = vec![peer("a", "alpha")];
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));
        let peer = cx.debug_bounds("node-peer-0").unwrap();
        cx.simulate_click(peer.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).showing_node_details()));
        assert!(cx.debug_bounds("selected-node-status").is_some());
        let daemon = cx.debug_bounds("node-detail-text-0").unwrap();
        let cli = cx.debug_bounds("node-detail-text-1").unwrap();
        let start = gpui::point(daemon.left() + px(1.), daemon.center().y);
        let end = gpui::point(cli.left() + px(250.), cli.center().y);
        let modifiers = gpui::Modifiers::none();
        cx.simulate_mouse_down(start, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_move(end, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_up(end, gpui::MouseButton::Left, modifiers);
        let copy = if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        };
        cx.simulate_keystrokes(copy);
        cx.update(|_, app| {
            let copied = app
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap();
            assert!(copied.contains("Daemon"), "{copied}");
            assert!(copied.contains("CLI"), "{copied}");
        });
        let session = cx.debug_bounds("session-0").unwrap();
        cx.simulate_click(session.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            !gui.showing_node_details() && gui.selection.as_ref().is_some_and(|s| s.name == "local")
        }));
        assert!(cx.debug_bounds("session-pane").is_some());
    }

    #[gpui::test]
    fn peer_branches_fold_independently_and_preserve_the_preview(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            gui.catalog_state.pause_peer_worker();
            gui.catalog_state.peers = vec![peer("a", "alpha"), peer("b", "beta")];
            gui.catalog_state.sessions.replace(vec![row("local")]);
            gui
        });
        for key in ["node-peer-0", "node-peer-1"] {
            let node = cx.debug_bounds(key).unwrap();
            cx.simulate_click(node.center(), gpui::Modifiers::none());
        }
        view.update(cx, |gui, cx| {
            for (id, row_name) in [("a", "remote-a"), ("b", "remote-b")] {
                let state = gui.catalog_state.remote_sessions.get_mut(id).unwrap();
                state
                    .observe_rows(Ok::<_, ()>(vec![row(row_name)]))
                    .unwrap();
                state.loading = false;
            }
            cx.notify();
        });
        let alpha = cx.debug_bounds("node-peer-0").unwrap();
        let child = cx.debug_bounds("peer-session-0-0").unwrap();
        assert!(child.origin.x > alpha.origin.x && child.origin.y > alpha.origin.y);
        assert!(cx.debug_bounds("session-0").is_some());
        assert!(cx.debug_bounds("peer-session-1-0").is_some());
        cx.simulate_click(child.center(), gpui::Modifiers::none());
        view.update(cx, |gui, cx| {
            let (ticket, target) = take_preview_work(gui);
            gui.preview_sender
                .send((ticket, target, Ok("test snapshot".into())))
                .unwrap();
            gui.drain();
            cx.notify();
        });
        view.update_in(cx, |gui, window, cx| {
            gui.tree_focus.as_ref().unwrap().focus(window, cx)
        });
        cx.simulate_keystrokes("left");
        let alpha_session = TreeRow::session(Some("a".into()), &row("remote-a"));
        let beta_session = TreeRow::session(Some("b".into()), &row("remote-b"));
        assert!(cx.read(|app| {
            let visible = view.read(app).tree_rows();
            !visible.contains(&alpha_session) && visible.contains(&beta_session)
        }));
        assert!(cx.read(|app| view.read(app).preview_received.is_some()));
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .preview
                .as_ref()
                .map(|screen| screen.text.clone()))
                .as_deref(),
            Some("test snapshot")
        );
        cx.simulate_keystrokes("right");
        assert!(cx.read(|app| view.read(app).tree_rows().contains(&alpha_session)));
        cx.simulate_keystrokes("down");
        assert!(cx.read(|app| view.read(app).focused_row == alpha_session));
        let local = cx.debug_bounds("node-local").unwrap();
        cx.simulate_click(local.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            !gui.local_expanded && gui.tree_rows().contains(&beta_session)
        }));
    }
    #[test]
    fn node_replies_reject_old_generations_and_mark_errors_stale() {
        let mut gui = LocalGui::new();
        gui.catalog_state.peers = vec![peer("full-a", "first")];
        gui.expanded_peers.insert("full-a".into());
        let old = gui.catalog_state.node_refresh.start_now().unwrap();
        gui.refresh_nodes();
        gui.catalog_state.node_refresh.invalidate();
        gui.catalog_state
            .nodes_sender
            .send((
                old,
                Ok(CatalogDirectory {
                    peers: vec![peer("wrong", "stale")],
                    ..Default::default()
                }),
            ))
            .unwrap();
        gui.drain();
        assert!(gui.catalog_state.nodes_loading);
        assert_eq!(gui.catalog_state.peers[0].fingerprint, "full-a");
        let current = gui.catalog_state.node_refresh.start_now().unwrap();
        gui.catalog_state
            .nodes_sender
            .send((current, Err("unavailable".into())))
            .unwrap();
        gui.drain();
        assert!(gui.catalog_state.nodes_error);
        assert_eq!(gui.catalog_state.peers[0].fingerprint, "full-a");
        assert!(gui.expanded_peers.contains("full-a"));
        assert!(!gui.peer_current("full-a"));
    }
    fn observed_peer_rows(rows: Vec<Session>) -> PeerSessions {
        let mut peer = PeerSessions::default();
        peer.observe_rows(Ok::<_, ()>(rows)).unwrap();
        peer.status.state = cluster_status::Reachability::Reachable;
        peer
    }

    fn row(name: &str) -> Session {
        Session {
            recovery_id: None,
            name: name.into(),
            instance_id: Some("instance".into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            leader: None,
            remote_leader: None,
        }
    }
    #[test]
    fn butler_display_data_requires_matching_instance_and_removes_style_codes() {
        use remuda_core::workspace::session_view::{SessionView, ViewEntry};

        let summary: remuda_core::SessionSummary = serde_json::from_value(serde_json::json!({
            "name": "agent",
            "instance_id": "new",
            "alive": true,
            "idle": { "secs": 0, "nanos": 0 },
            "size": { "cols": 80, "rows": 24 },
            "attached": false,
        }))
        .unwrap();
        let entry = ViewEntry {
            name: "agent".into(),
            instance_id: "new".into(),
            lines: vec!["🏇 \x1b[1magent\x1b[0m  \x1b[2mCodex · model-a · 23K 18%\x1b[0m".into()],
        };
        let view = SessionView::new(vec![summary.clone()], 1, vec![entry.clone()]);
        let rows = session_rows(vec![summary.clone()], Some(view.clone()));
        let decoration = rows[0].decoration.as_ref().unwrap();
        assert_eq!(decoration.glyph, "🏇");
        assert_eq!(decoration.detail, "Codex · model-a · 23K 18%");

        let mut replacement = summary;
        replacement.instance_id = Some("replacement".into());
        assert!(session_rows(vec![replacement], Some(view))[0]
            .decoration
            .is_none());
    }

    #[gpui::test]
    fn continuing_opens_only_the_verified_task_instance(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            gui.catalog_state.sessions.replace(vec![row("assistant")]);
            gui.documents = Some(cx.new(|cx| browser::Browser::local(None, cx.focus_handle(), cx)));
            gui
        });
        view.update_in(cx, |gui, window, cx| {
            let docs = gui.documents.clone().unwrap();
            docs.update(cx, |browser, _| browser.queue_task_fixture("old"));
            assert!(!gui.open_task_target(window, cx));
            assert!(gui.selection.is_none());
            docs.update(cx, |browser, _| browser.queue_task_fixture("instance"));
            assert!(gui.open_task_target(window, cx));
            assert_eq!(gui.selection.as_ref().unwrap().instance, "instance");
            assert!(!gui.open_task_target(window, cx));
        });
    }

    #[gpui::test]
    fn enter_on_a_session_opens_a_local_draft(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.focused_row = TreeRow::session(None, &gui.catalog_state.sessions[0]);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            gui.tree_focus = Some(focus);
            gui
        });
        cx.simulate_keystrokes("enter h space i");
        assert!(cx.debug_bounds("line-composer").is_some());
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"h i\r"
        );
        cx.simulate_keystrokes("escape");
        assert!(cx.read(|app| view.read(app).line_input.is_none()));
    }

    #[cfg(unix)]
    #[gpui::test]
    fn terminal_composer_paste_sends_an_image_and_keeps_the_text_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("received.png");
        let script = format!(
            r#"printf 'remuda-input-v1\n'
set -- $(dd bs=1 count=4 2>/dev/null | od -An -t u1)
[ "$#" = 4 ] && [ "$1" = 128 ] || exit 1
path=$(dd bs=1 count="$(($2 * 65536 + $3 * 256 + $4))" 2>/dev/null)
cat "$path" > '{}'
printf '\001'"#,
            output.display(),
        );
        let png = b"\x89PNG\r\n\x1a\nfixture";
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui.live = Some(live_session::LiveSession::scripted(&script));
            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            editor.insert("keep this draft", window, cx);
            gui.line_input = Some(editor);
            gui.focus_terminal_input(window, cx);
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
        view.update_in(cx, |gui, window, cx| {
            assert!(gui.input_current());
            gui.focus_terminal_input(window, cx);
            cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                png.to_vec(),
            )));
        });
        cx.simulate_keystrokes("ctrl-shift-v");
        assert_eq!(
            view.read_with(cx, |gui, _| gui.live_notice),
            Some("Pasting image into the terminal…")
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while !output.exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        view.update_in(cx, |gui, window, cx| {
            let live = gui.live.as_ref().unwrap();
            let ack = loop {
                if let Some(event) = live.poll() {
                    break event;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(ack, live_session::Event::Applied);
            gui.apply_live_event(ack, window, cx);
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"keep this draft\r"
            );
        });
        assert_eq!(std::fs::read(output).unwrap(), png);
    }

    #[gpui::test]
    fn composer_keys_edit_lines_and_restore_draft_after_recalling_history(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler;

        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.focused_row = TreeRow::session(None, &gui.catalog_state.sessions[0]);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            gui.tree_focus = Some(focus);
            gui
        });
        cx.simulate_keystrokes("enter");
        view.update_in(cx, |gui, window, cx| {
            gui.line_input
                .as_ref()
                .unwrap()
                .state
                .update(cx, |editor, cx| {
                    editor.replace_and_mark_text_in_range(None, "한", Some(1..1), window, cx);
                });
        });
        cx.simulate_keystrokes("enter shift-enter");
        view.update_in(cx, |gui, window, cx| {
            assert!(!gui.line_submission.is_pending());
            let editor = gui.line_input.as_mut().unwrap();
            assert_eq!(editor.bytes(cx).unwrap(), "한\r".as_bytes());
            editor.state.update(cx, |editor, cx| {
                assert!(editor.is_composing());
                editor.unmark_text(window, cx);
                editor.set_value("", window, cx);
            });
        });
        view.update_in(cx, |gui, window, cx| {
            let editor = gui.line_input.as_mut().unwrap();
            editor.insert("previous input", window, cx);
            let bytes = editor.bytes(cx).unwrap();
            editor.acknowledge(&bytes, window, cx);
            cx.notify();
        });
        cx.simulate_keystrokes("escape enter a b c shift-enter x y z");
        let assert_selection = |cx: &mut gpui::VisualTestContext, expected| {
            assert_eq!(
                view.read_with(cx, |gui, cx| {
                    gui.line_input
                        .as_ref()
                        .unwrap()
                        .state
                        .read(cx)
                        .selected_range()
                }),
                expected,
            );
        };
        cx.simulate_keystrokes("home");
        assert_selection(cx, 4..4);
        cx.simulate_keystrokes("ctrl-e");
        assert_selection(cx, 4..4);
        cx.simulate_keystrokes("end");
        assert_selection(cx, 7..7);
        cx.simulate_keystrokes("ctrl-home");
        assert_selection(cx, 0..0);
        cx.simulate_keystrokes("ctrl-end");
        assert_selection(cx, 7..7);
        cx.simulate_keystrokes("ctrl-a");
        assert_selection(cx, 0..7);
        #[cfg(target_os = "macos")]
        {
            cx.simulate_keystrokes("ctrl-end cmd-a");
            assert_selection(cx, 0..7);
        }
        cx.simulate_keystrokes("ctrl-end home ctrl-f up");
        // Keep the same column in the first line. Backspace proves the
        // cursor moved into the draft before Up reaches the history.
        cx.simulate_keystrokes("backspace end ctrl-b up");
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"previous input\r",
        );
        // Down restores the original draft and its cursor between b and c.
        cx.simulate_keystrokes("down ctrl-k");
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"b\nxyz\r",
        );
    }

    #[test]
    fn stale_reply_is_ignored_and_failure_preserves_old_rows() {
        let mut gui = LocalGui::new();
        gui.catalog_state.sessions.replace(vec![row("old")]);
        let old = gui.catalog_state.session_refresh.start_now().unwrap();
        gui.refresh();
        gui.catalog_state.session_refresh.invalidate();
        gui.catalog_state
            .sender
            .send((old, Ok(vec![row("wrong")])))
            .unwrap();
        gui.drain();
        assert_eq!(gui.catalog_state.sessions.rows(), vec![row("old")]);
        assert!(gui.catalog_state.loading);
        let latest = gui.catalog_state.session_refresh.start_now().unwrap();
        gui.catalog_state
            .sender
            .send((latest, Err("offline".into())))
            .unwrap();
        gui.drain();
        assert!(!gui.catalog_state.sessions.is_current());
        assert!(!gui.catalog_state.loading);
        assert_eq!(gui.catalog_state.sessions.rows(), vec![row("old")]);
        let current = gui.catalog_state.session_refresh.start_now().unwrap();
        gui.catalog_state
            .sender
            .send((current, Ok(vec![])))
            .unwrap();
        gui.drain();
        assert!(gui.catalog_state.sessions.is_current());
        assert!(gui.catalog_state.sessions.is_empty());
    }
    #[test]
    fn selected_snapshot_survives_interruption_and_reorder_until_instance_replacement() {
        let mut gui = LocalGui::new();
        pause_preview_worker(&mut gui);
        gui.catalog_state
            .sessions
            .replace(vec![row("proof"), row("other")]);
        gui.select_session(None, row("proof"));
        gui.preview = Some("last known screen".into());
        gui.preview_received = Some(Instant::now());

        let ticket = gui.catalog_state.session_refresh.start_now().unwrap();
        gui.catalog_state
            .sender
            .send((ticket, Err("offline".into())))
            .unwrap();
        gui.drain();
        assert_eq!(gui.selection.as_ref().unwrap().name, "proof");
        assert_eq!(gui.preview.as_ref().unwrap().text, "last known screen");

        let ticket = gui.catalog_state.session_refresh.start_now().unwrap();
        gui.catalog_state
            .sender
            .send((ticket, Ok(vec![row("other"), row("proof")])))
            .unwrap();
        gui.drain();
        assert_eq!(gui.selection.as_ref().unwrap().name, "proof");
        assert!(gui.selection_current(gui.selection.as_ref().unwrap()));

        let mut replacement = row("proof");
        replacement.instance_id = Some("replacement".into());
        let ticket = gui.catalog_state.session_refresh.start_now().unwrap();
        gui.catalog_state
            .sender
            .send((ticket, Ok(vec![replacement])))
            .unwrap();
        gui.drain();
        assert!(
            gui.preview.is_none(),
            "a positive replacement must retire the old screen"
        );
        assert!(!gui.selection_current(gui.selection.as_ref().unwrap()));
    }

    #[test]
    fn preview_requires_current_unique_instance_and_fences_late_replies() {
        let mut gui = LocalGui::new();
        pause_preview_worker(&mut gui);
        gui.catalog_state
            .sessions
            .replace(vec![row("one"), row("two")]);
        gui.select_session(None, row("one"));
        let (old, old_selection) = take_preview_work(&mut gui);
        gui.select_session(None, row("two"));
        let (ticket, selection) = take_preview_work(&mut gui);
        gui.preview_sender
            .send((old, old_selection, Ok("stale".into())))
            .unwrap();
        gui.drain();
        assert!(gui.preview.is_none());
        assert_eq!(gui.preview_refresh.active(), Some(ticket));
        gui.catalog_state.sessions.presentation_rows_mut()[1].instance_id =
            Some("replacement".into());
        gui.preview_sender
            .send((ticket, selection, Ok("stale".into())))
            .unwrap();
        gui.drain();
        assert!(gui.preview.is_none());
        gui.catalog_state
            .sessions
            .replace(vec![row("one"), row("one")]);
        gui.select_session(None, row("one"));
        assert!(gui.selection.is_none());
        gui.catalog_state.sessions.replace(vec![row("one")]);
        gui.catalog_state.sessions.mark_stale();
        gui.select_session(None, row("one"));
        assert!(gui.selection.is_none());
    }
    #[gpui::test]
    fn clicking_session_displays_current_snapshot(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            gui.catalog_state.sessions.replace(vec![row("local")]);
            gui
        });
        let session = cx.debug_bounds("session-0").unwrap();
        cx.simulate_click(session.center(), gpui::Modifiers::none());
        view.update(cx, |gui, cx| {
            let (ticket, selection) = take_preview_work(gui);
            gui.preview_sender
                .send((ticket, selection, Ok("screen text".into())))
                .unwrap();
            gui.drain();
            cx.notify();
        });
        assert!(cx.debug_bounds("line-composer").is_some());
        view.update_in(cx, |gui, window, cx| {
            gui.tree_focus.as_ref().unwrap().focus(window, cx)
        });
        let editor = cx.debug_bounds("line-composer").unwrap();
        cx.simulate_click(editor.center(), gpui::Modifiers::none());
        view.update_in(cx, |gui, window, cx| {
            let editor = gui.line_input.as_ref().unwrap().state.read(cx);
            assert!(gpui::Focusable::focus_handle(editor, cx).is_focused(window));
            assert!(editor
                .cursor_layout()
                .is_some_and(|(bounds, _)| bounds.size.height > px(0.)));
        });
        cx.simulate_keystrokes("a");
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"a\r"
        );
        assert!(cx.debug_bounds("preview").is_some());
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .preview
                .as_ref()
                .map(|screen| screen.text.clone()))
                .as_deref(),
            Some("screen text")
        );
    }
    #[gpui::test]
    fn sidebar_divider_tracks_back_across_the_session_tree(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![
                row("agent-with-a-long-name"),
                row("another-agent-with-a-long-name"),
            ]);
            gui
        });
        cx.simulate_resize(gpui::size(px(1600.), px(720.)));
        let width = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds("session-sidebar").unwrap().size.width
        };
        let start = cx.debug_bounds("sidebar-divider").unwrap().center();
        let modifiers = gpui::Modifiers::none();
        let button = gpui::MouseButton::Left;
        cx.simulate_mouse_down(start, button, modifiers);
        let wide = gpui::point(start.x + px(920.), start.y);
        cx.simulate_mouse_move(wide, button, modifiers);
        assert_eq!(width(cx), px(1186.));

        let narrow = gpui::point(start.x + px(54.), start.y);
        cx.simulate_mouse_move(narrow, button, modifiers);
        assert_eq!(width(cx), px(320.));

        cx.simulate_mouse_up(narrow, button, modifiers);
        cx.simulate_mouse_move(wide, button, modifiers);
        assert_eq!(width(cx), px(320.));
    }

    #[gpui::test]
    fn session_sidebar_scrolls_without_scrolling_the_terminal(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.catalog_state
                .sessions
                .replace((0..70).map(|i| row(&format!("agent-{i}"))).collect());
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(540.)));
        let tree = cx.read(|app| view.read(app).tree_scroll.bounds());
        let sidebar = cx.debug_bounds("session-sidebar").unwrap();
        assert_eq!(tree.right(), sidebar.right());
        cx.simulate_event(gpui::ScrollEvent {
            position: tree.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -6.)),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        let offset = cx.read(|app| {
            let gui = view.read(app);
            assert_eq!(gui.terminal_scroll.offset, 0);
            assert!(gui.tree_scroll.offset().y < px(0.));
            gui.tree_scroll.offset().y
        });
        let track = gpui::point(tree.right() - px(6.), tree.bottom() - px(10.));
        cx.simulate_click(track, gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            gui.tree_scroll.offset().y < offset && gui.terminal_scroll.offset == 0
        }));
    }

    #[gpui::test]
    fn detached_terminal_drag_focuses_the_pane_and_copies(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui.preview = Some(
                Screen::from_cells(vec![vec![remuda_core::session::agent::StyledCell {
                    text: "shell output".into(),
                    ..Default::default()
                }]])
                .unwrap(),
            );
            let sidebar = cx.focus_handle();
            sidebar.focus(window, cx);
            gui.tree_focus = Some(sidebar);
            gui
        });
        let screen = cx.debug_bounds("selectable-terminal").unwrap();
        let start = gpui::point(screen.left() + px(1.), screen.center().y);
        let end = gpui::point(screen.left() + px(150.), screen.center().y);
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: start,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseMoveEvent {
            pressed_button: Some(gpui::MouseButton::Left),
            position: end,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: end,
            ..Default::default()
        });
        cx.simulate_keystrokes("ctrl-shift-c");
        assert_eq!(
            cx.read(|app| app.read_from_clipboard().unwrap().text().unwrap()),
            "shell output"
        );
    }

    fn wheel_up(cx: &mut gpui::VisualTestContext) {
        let terminal = cx.debug_bounds("preview").unwrap();
        cx.simulate_event(gpui::ScrollEvent {
            position: terminal.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
    }

    #[gpui::test]
    fn terminal_pane_opens_at_latest_output_and_preserves_scrollback(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            let mut gui = LocalGui::new();
            gui.documents = Some(cx.new(|cx| browser::Browser::local(None, focus, cx)));
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui.preview = Some(
                Screen::from_cells(
                    (0..80)
                        .map(|index| {
                            vec![remuda_core::session::agent::StyledCell {
                                text: format!("output row {index}"),
                                ..Default::default()
                            }]
                        })
                        .collect(),
                )
                .unwrap(),
            );
            gui
        });
        let assert_latest = |cx: &mut gpui::VisualTestContext| {
            let content = cx.debug_bounds("selectable-terminal").unwrap();
            view.read_with(cx, |gui, _| {
                let scroll = &gui.terminal_cells_scroll;
                assert!(scroll.max_offset().y > px(50.));
                assert_eq!(scroll.offset().y, -scroll.max_offset().y);
                assert!((content.bottom() - scroll.bounds().bottom()).abs() <= px(1.));
            });
        };
        cx.simulate_resize(gpui::size(px(840.), px(520.)));
        assert_latest(cx);

        wheel_up(cx);
        let scrolled = view.read_with(cx, |gui, _| {
            let scroll = &gui.terminal_cells_scroll;
            assert!(scroll.max_offset().y + scroll.offset().y > px(1.));
            scroll.offset()
        });
        view.update(cx, |_, cx| cx.notify());
        assert_eq!(
            view.read_with(cx, |gui, _| gui.terminal_cells_scroll.offset()),
            scrolled
        );

        view.update_in(cx, |gui, window, cx| {
            gui.terminal_scroll.offset = 3;
            gui.documents
                .as_ref()
                .unwrap()
                .update(cx, |docs, cx| docs.seed_test_document(window, cx));
            cx.notify();
        });
        assert!(cx.debug_bounds("selectable-terminal").is_none());
        let terminal = cx.debug_bounds("local-terminal-tab").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        assert_latest(cx);
        assert_eq!(view.read_with(cx, |gui, _| gui.terminal_scroll.offset), 0);
        cx.simulate_resize(gpui::size(px(420.), px(440.)));
        assert_latest(cx);
    }

    fn mouse_reporting_gui(live: Option<live_session::LiveSession>) -> LocalGui {
        let mut gui = LocalGui::new();
        gui.catalog_state.sessions.replace(vec![row("agent")]);
        pause_preview_worker(&mut gui);
        gui.select_session(None, gui.catalog_state.sessions[0].clone());
        gui.preview = Some(Screen {
            scrollback_len: 12,
            mouse_reporting: true,
            ..Screen::default()
        });
        gui.live = live;
        gui
    }

    #[cfg(unix)]
    #[gpui::test]
    fn attached_wheel_goes_to_a_child_that_reports_the_mouse(cx: &mut gpui::TestAppContext) {
        // The worker acknowledges only after one complete six-byte wheel frame.
        let (view, cx) = cx.add_window_view(|_, _| {
            mouse_reporting_gui(Some(live_session::LiveSession::scripted(
                "printf 'remuda-input-v1\\n'
                 dd bs=1 count=10 of=/dev/null 2>/dev/null
                 printf '\\001'",
            )))
        });
        wheel_up(cx);
        assert_eq!(cx.read(|app| view.read(app).terminal_scroll.offset), 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let event = cx.read(|app| view.read(app).live.as_ref().unwrap().poll());
            if let Some(event) = event {
                assert_eq!(event, live_session::Event::Applied);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    fn detached_wheel_keeps_scrolling_history_of_a_mouse_reporting_child(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| mouse_reporting_gui(None));
        wheel_up(cx);
        assert_eq!(cx.read(|app| view.read(app).terminal_scroll.offset), 3);
    }

    #[gpui::test]
    fn detached_terminal_enter_and_wheel_use_the_selected_session(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui.preview = Some(Screen {
                scrollback_len: 12,
                ..Screen::default()
            });
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            gui.live_focus = Some(focus);
            gui
        });
        let terminal = cx.debug_bounds("preview").unwrap();
        cx.simulate_event(gpui::ScrollEvent {
            position: terminal.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        assert_eq!(cx.read(|app| view.read(app).terminal_scroll.offset), 3);
        cx.simulate_keystrokes("enter");
        assert!(cx.debug_bounds("line-composer").is_some());
        assert!(cx.read(|app| view.read(app).line_input.is_some()));
    }

    #[test]
    fn split_peer_results_keep_a_stale_selection_until_the_exact_instance_is_observed() {
        let mut gui = LocalGui::new();
        pause_preview_worker(&mut gui);
        gui.catalog_state.peers = vec![peer("full", "peer")];
        gui.catalog_state
            .remote_sessions
            .insert("full".into(), observed_peer_rows(vec![row("one")]));
        gui.select_session(Some("full".into()), row("one"));
        let selected = gui.selection.clone().unwrap();

        gui.catalog_state.pause_peer_worker();
        gui.refresh_peer("full".into());
        let offline = gui.catalog_state.start_test_peer_job();
        gui.catalog_state
            .remote_sender
            .send((offline.clone(), Err("offline".into())))
            .unwrap();
        gui.drain();
        assert_eq!(gui.selection_state(&selected), SelectedSession::Stale);
        assert_eq!(gui.catalog_state.remote_sessions["full"].rows.len(), 1);

        gui.catalog_state.pause_peer_worker();
        gui.refresh_peer("full".into());
        let fresh = gui.catalog_state.start_test_peer_job();
        gui.catalog_state
            .remote_sender
            .send((offline, Ok(vec![row("one")])))
            .unwrap();
        gui.drain();
        assert_eq!(gui.selection_state(&selected), SelectedSession::Stale);
        gui.catalog_state
            .remote_sender
            .send((fresh, Ok(vec![row("one")])))
            .unwrap();
        gui.drain();
        assert!(gui.selection_current(&selected));

        let mut replacement = row("one");
        replacement.instance_id = Some("new-instance".into());
        gui.catalog_state.pause_peer_worker();
        gui.refresh_peer("full".into());
        let current = gui.catalog_state.start_test_peer_job();
        gui.catalog_state
            .remote_sender
            .send((current, Ok(vec![replacement])))
            .unwrap();
        gui.drain();
        assert_eq!(gui.selection_state(&selected), SelectedSession::Replaced);
    }

    #[test]
    fn preview_peer_revocation_and_refresh_discard_queued_work() {
        let mut gui = LocalGui::new();
        let old = pause_preview_worker(&mut gui);
        gui.catalog_state.peers = vec![peer("full", "peer")];
        gui.catalog_state
            .remote_sessions
            .insert("full".into(), observed_peer_rows(vec![row("one")]));
        gui.select_session(Some("full".into()), row("one"));
        gui.catalog_state.peers[0].admitted = false;
        gui.preview_sender
            .send((
                old,
                Selection {
                    peer: None,
                    name: "old".into(),
                    instance: "old".into(),
                },
                Ok("old".into()),
            ))
            .unwrap();
        gui.drain();
        assert!(gui.preview_refresh.active().is_none() && gui.preview_refresh.start().is_none());
        assert!(gui.preview.is_none());
        gui.catalog_state.node_refresh.start_now().unwrap();
        gui.refresh_nodes();
        assert!(gui.selection.is_none());
    }
    #[test]
    fn labels_escape_controls_and_literal_escapes() {
        assert_ne!(label("\u{1b}"), label("\\u{1b}"));
        assert!(label("a\u{202e}b").contains("\\u{202e}"));
        assert_eq!(label("한글"), "\"한글\"");
    }
    #[gpui::test]
    fn stale_node_cannot_reopen_after_it_is_collapsed(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.catalog_state.pause_peer_worker();
            gui.catalog_state.peers = vec![peer("full-a", "peer")];
            gui
        });
        let button = cx.debug_bounds("node-peer-0").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).expanded_peers.contains("full-a")));
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        view.update(cx, |gui, cx| {
            gui.catalog_state.nodes_loading = true;
            cx.notify();
        });
        let button = cx.debug_bounds("node-peer-0").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).expanded_peers.is_empty()));
    }
    #[gpui::test]
    fn dictation_profile_reveals_the_composer_without_focusing_the_editor(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Focusable;

        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut platform = WorkspacePlatform::touch(|window| Bounds {
                origin: gpui::point(px(0.), px(0.)),
                size: window.viewport_size(),
            });
            platform.focus_composer_automatically = false;
            let mut gui = LocalGui::with_platform(platform);
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui.open_session_composer(window, cx);
            gui
        });
        let editor = cx.debug_bounds("terminal-composer-editor").unwrap();
        cx.update(|window, cx| {
            let editor = &view.read(cx).line_input.as_ref().unwrap().state;
            assert!(!editor.read(cx).focus_handle(cx).is_focused(window));
        });
        cx.simulate_click(editor.center(), gpui::Modifiers::none());
        cx.update(|window, cx| {
            let editor = &view.read(cx).line_input.as_ref().unwrap().state;
            assert!(editor.read(cx).focus_handle(cx).is_focused(window));
        });
    }

    #[gpui::test]
    fn workspace_touch_profile_controls_composer_and_divider(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            cx.set_reduce_motion(true);
            let platform = WorkspacePlatform::touch(|window| Bounds {
                origin: gpui::point(px(14.), px(20.)),
                size: gpui::size(window.viewport_size().width - px(28.), px(200.)),
            });
            let mut gui = LocalGui::with_platform(platform);
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            assert_eq!(
                gui.can_force_close(gui.selection.as_ref().unwrap()),
                cfg!(target_os = "macos"),
                "touch layout preserves the native host's session operations"
            );
            gui.catalog_state.loading = true;
            gui.open_session_composer(window, cx);
            let editor = gui
                .line_input
                .as_ref()
                .expect("touch composer opens while reconnecting");
            assert!(gui.live.is_none());
            assert!(editor.insert("offline draft", window, cx));
            gui.catalog_state.loading = false;
            assert_eq!(editor.bytes(cx).unwrap(), b"offline draft\r");
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
        assert!(cx.debug_bounds("send-terminal-line").is_some());
        assert!(cx.debug_bounds("tree-find").is_none());
        assert!(cx.debug_bounds("session-sidebar").is_none());
        cx.simulate_resize(gpui::size(px(402.), px(874.)));
        let toggle = cx.debug_bounds("session-drawer-toggle").unwrap();
        assert!(toggle.left() >= px(14.) && toggle.top() >= px(20.));
        cx.simulate_click(toggle.center(), gpui::Modifiers::none());
        let overlay = cx.debug_bounds("session-sidebar").unwrap();
        assert_eq!(overlay.left(), px(14.));
        assert_eq!(overlay.top(), px(20.));
        assert_eq!(overlay.right(), px(388.));
        let close = cx.debug_bounds("session-drawer-close").unwrap();
        cx.simulate_click(close.center(), gpui::Modifiers::none());
        cx.simulate_resize(gpui::size(px(1000.), px(620.)));
        let toggle = cx.debug_bounds("session-drawer-toggle").unwrap();
        cx.simulate_click(toggle.center(), gpui::Modifiers::none());
        assert_eq!(cx.debug_bounds("session-sidebar").unwrap().top(), px(20.));
        assert_eq!(
            cx.debug_bounds("sidebar-divider").unwrap().size.width,
            px(20.)
        );
    }

    #[gpui::test]
    fn remote_composer_keeps_fresh_list_evidence_during_a_foreground_refresh(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            gui.catalog_state.pause_peer_worker();
            gui.catalog_state.peers = vec![peer("full", "peer")];
            gui.catalog_state
                .remote_sessions
                .insert("full".into(), observed_peer_rows(vec![row("one")]));
            gui.select_session(Some("full".into()), row("one"));

            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            assert!(editor.insert("keep this draft", window, cx));
            gui.line_submission.queued(editor.bytes(cx).unwrap());
            gui.line_input = Some(editor);
            assert!(gui.input_current());

            gui.refresh_peer("full".into());
            let pending = gui.catalog_state.start_test_peer_job();
            assert!(
                gui.input_current(),
                "a pending List is not evidence of disconnect"
            );
            assert!(gui.line_submission.is_pending());
            gui.catalog_state
                .remote_sender
                .send((pending, Err("peer offline".into())))
                .unwrap();
            gui.drain();
            assert!(!gui.input_current());
            assert!(!gui.line_submission.is_pending());
            assert_eq!(
                gui.live_notice,
                Some("Input outcome unconfirmed · check the terminal before retrying")
            );

            gui.catalog_state.pause_peer_worker();
            gui.refresh_peer("full".into());
            let next = gui.catalog_state.start_test_peer_job();
            gui.catalog_state
                .remote_sender
                .send((next, Ok(vec![row("one")])))
                .unwrap();
            gui.drain();
            assert!(gui.input_current());
            assert!(
                !gui.line_submission.is_pending(),
                "recovery must not resend"
            );
            let selected = gui.selection.clone().unwrap();
            assert!(gui.catalog_state.peer_current("full"));
            gui.catalog_state
                .remote_sessions
                .get_mut("full")
                .unwrap()
                .rows
                .replace_at(
                    vec![row("one")],
                    Instant::now(),
                    SystemTime::now() - remuda_client_core::catalog::REMOTE_RETENTION,
                );
            assert_eq!(gui.selection_state(&selected), SelectedSession::Stale);
            assert_eq!(
                gui.catalog_state.peer_status("full").unwrap().state,
                cluster_status::Reachability::Connecting
            );
            assert!(
                !gui.input_current(),
                "expiry stops input even with an admitted route"
            );
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"keep this draft\r"
            );
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
    }

    #[gpui::test]
    fn paired_batch_refresh_keeps_the_exact_composer_and_fences_unsafe_input(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::catalog::{CatalogBatch, CatalogNodeObservation};

        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            let batch = |primary: Option<&str>, changed, session| CatalogBatch {
                primary_fingerprint: primary.map(str::to_owned),
                nodes: primary
                    .map(|_| CatalogNodeObservation::Primary {
                        changed,
                        rows: None,
                    })
                    .into_iter()
                    .chain([CatalogNodeObservation::Peer {
                        peer: peer("session-node", "Peer"),
                        rows: Some(vec![session]),
                        unreachable: false,
                    }])
                    .collect(),
            };
            let original = row("agent");
            let effects = gui.catalog_state.apply_batch(batch(
                Some("original-gateway"),
                false,
                original.clone(),
            ));
            gui.apply_catalog_effects(effects);
            gui.select_session(Some("session-node".into()), original.clone());
            let selection = gui.selection.clone().unwrap();
            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            assert!(editor.insert("keep this draft", window, cx));
            gui.line_input = Some(editor);

            for (primary, changed) in [(None, false), (Some("new-gateway"), true)] {
                let effects =
                    gui.catalog_state
                        .apply_batch(batch(primary, changed, original.clone()));
                gui.apply_catalog_effects(effects);
                assert_eq!(gui.catalog_state.primary_fingerprint.as_deref(), primary);
                assert_eq!(gui.selection.as_ref(), Some(&selection));
                assert!(gui.input_current());
                assert_eq!(
                    gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                    b"keep this draft\r"
                );
            }

            gui.line_submission.queued(b"keep this draft\r".to_vec());
            let effect = gui.catalog_state.batch_failed(true);
            gui.apply_catalog_effects(vec![effect]);
            assert_eq!(gui.selection_state(&selection), SelectedSession::Stale);
            assert!(!gui.input_current());
            assert!(!gui.line_submission.is_pending());

            let mut replacement = original;
            replacement.instance_id = Some("replacement".into());
            let effects =
                gui.catalog_state
                    .apply_batch(batch(Some("new-gateway"), false, replacement));
            gui.apply_catalog_effects(effects);
            assert_eq!(gui.selection_state(&selection), SelectedSession::Replaced);
            assert!(!gui.input_current());
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"keep this draft\r"
            );
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
    }

    #[gpui::test]
    fn paired_composer_keeps_its_node_when_the_selected_gateway_becomes_a_peer(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::catalog::{CatalogBatch, CatalogNodeObservation};

        cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            pause_preview_worker(&mut gui);
            let original = row("agent");
            let batch =
                |gateway: &str,
                 changed,
                 gateway_row: Session,
                 old_node: Option<Option<Vec<Session>>>| CatalogBatch {
                    primary_fingerprint: Some(gateway.into()),
                    nodes: [CatalogNodeObservation::Primary {
                        changed,
                        rows: Some(vec![gateway_row]),
                    }]
                    .into_iter()
                    .chain(old_node.map(|rows| CatalogNodeObservation::Peer {
                        peer: peer("original-gateway", "Original"),
                        rows,
                        unreachable: false,
                    }))
                    .collect(),
                };
            let effects = gui.catalog_state.apply_batch(batch(
                "original-gateway",
                false,
                original.clone(),
                None,
            ));
            gui.apply_catalog_effects(effects);
            gui.select_session(None, original.clone());
            let selected = gui.selection.clone().unwrap();
            assert_eq!(selected.peer.as_deref(), Some("original-gateway"));
            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            assert!(editor.insert("keep this draft", window, cx));
            gui.line_input = Some(editor);
            assert!(gui.input_current());

            let mut replacement = original.clone();
            replacement.instance_id = Some("restarted-on-original".into());
            for (gateway, gateway_row, old_node, tree_peer, observation) in [
                (
                    "new-gateway",
                    original.clone(),
                    Some(None),
                    Some("original-gateway"),
                    SelectedSession::Stale,
                ),
                (
                    "new-gateway",
                    original.clone(),
                    Some(Some(vec![original.clone()])),
                    Some("original-gateway"),
                    SelectedSession::Current(0),
                ),
                (
                    "original-gateway",
                    original,
                    None,
                    None,
                    SelectedSession::Current(0),
                ),
                (
                    "original-gateway",
                    replacement,
                    None,
                    None,
                    SelectedSession::Replaced,
                ),
            ] {
                // Even an identical name and instance token on the new
                // gateway cannot adopt the selected node's draft.
                let effects =
                    gui.catalog_state
                        .apply_batch(batch(gateway, true, gateway_row, old_node));
                gui.apply_catalog_effects(effects);
                assert_eq!(gui.selection.as_ref(), Some(&selected));
                assert_eq!(gui.catalog_state.tree_peer(&selected), tree_peer);
                assert_eq!(gui.selection_state(&selected), observation);
                assert_eq!(
                    gui.input_current(),
                    observation == SelectedSession::Current(0)
                );
                assert_eq!(
                    gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                    b"keep this draft\r"
                );
            }
            gui
        });
    }

    #[gpui::test]
    fn workspace_composer_keeps_the_draft_during_temporary_interruption(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            assert!(editor.insert("keep this draft", window, cx));
            gui.line_input = Some(editor);
            gui.catalog_state.loading = true;
            assert!(!gui.input_current());
            assert_eq!(
                gui.line_input
                    .as_ref()
                    .and_then(|editor| editor.bytes(cx).ok()),
                Some(b"keep this draft\r".to_vec())
            );
            gui.catalog_state.loading = false;
            assert!(gui.input_current());
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
    }

    #[gpui::test]
    fn workspace_composer_clears_only_the_unchanged_acknowledged_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            assert!(editor.insert("draft", window, cx));
            gui.line_submission.queued(editor.bytes(cx).unwrap());
            assert!(editor.insert(" edited", window, cx));
            gui.line_input = Some(editor);

            gui.apply_live_event(live_session::Event::Applied, window, cx);
            let editor = gui.line_input.as_ref().unwrap();
            assert_eq!(editor.bytes(cx).unwrap(), b"draft edited\r");

            gui.line_submission.queued(editor.bytes(cx).unwrap());
            gui.apply_live_event(live_session::Event::NotAcknowledged, window, cx);
            assert!(!gui.line_submission.is_pending());
            assert!(gui.live_notice.unwrap().contains("unconfirmed"));
            gui.apply_live_event(live_session::Event::Applied, window, cx);
            let editor = gui.line_input.as_ref().unwrap();
            assert_eq!(editor.bytes(cx).unwrap(), b"draft edited\r");

            gui.line_submission.queued(editor.bytes(cx).unwrap());
            gui.apply_live_event(live_session::Event::Applied, window, cx);
            assert_eq!(gui.line_input.as_ref().unwrap().bytes(cx).unwrap(), b"\r");
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
    }

    #[gpui::test]
    fn remote_composer_distinguishes_refusal_from_unconfirmed_delivery(
        cx: &mut gpui::TestAppContext,
    ) {
        use remuda_core::protocol::{Request, Response};

        struct Reply {
            response: Option<Response>,
            sent: std::sync::mpsc::Sender<Request>,
        }
        impl remuda_client_core::input::InputTransport for Reply {
            fn send(&mut self, request: &Request) -> std::io::Result<Response> {
                self.sent.send(request.clone()).unwrap();
                Ok(self.response.take().expect("a composed line is sent once"))
            }
        }

        for (response, notice) in [
            (Response::Busy, "Line was not sent · session input busy"),
            (
                Response::RateLimited,
                "Line was not sent · input rate limited",
            ),
            (
                Response::Uncertain,
                "Input outcome unconfirmed · check the terminal before retrying",
            ),
        ] {
            let (sent, requests) = std::sync::mpsc::channel();
            let (_, cx) = cx.add_window_view(|window, cx| {
                let mut gui = LocalGui::new();
                gui.catalog_state.sessions.replace(vec![row("agent")]);
                pause_preview_worker(&mut gui);
                gui.select_session(None, gui.catalog_state.sessions[0].clone());
                let instance = gui.selection.as_ref().unwrap().instance.clone();
                let helper = input_helper::InputHelper::with_input_transport(
                    Reply {
                        response: Some(response),
                        sent,
                    },
                    Default::default(),
                    "agent".into(),
                    instance.clone(),
                    true,
                )
                .unwrap();
                gui.live = Some(live_session::LiveSession::from_input_helper(helper));
                let editor = line_input::LineInput::with_history(
                    Default::default(),
                    gui.platform.composer,
                    window,
                    cx,
                );
                assert!(editor.insert("keep draft", window, cx));
                gui.line_input = Some(editor);
                gui.submit_composer(window, cx);
                assert!(gui.line_submission.is_pending());

                let deadline = Instant::now() + Duration::from_secs(3);
                let live = gui.live.as_ref().unwrap();
                let event = loop {
                    if let Some(event) = live.poll() {
                        break event;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                };
                gui.apply_live_event(event, window, cx);
                assert!(!gui.line_submission.is_pending());
                assert_eq!(
                    gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                    b"keep draft\r"
                );
                assert!(matches!(
                    requests.try_iter().collect::<Vec<_>>().as_slice(),
                    [Request::RemoteInputLine { name, instance_id, seq: 1, bytes, .. }]
                        if name == "agent" && instance_id == &instance && bytes == b"keep draft\r"
                ));
                assert_eq!(gui.live_notice, Some(notice));
                gui
            });
            assert!(cx.debug_bounds("line-composer").is_some());
        }
    }

    #[gpui::test]
    fn session_action_buttons_keep_the_connection_until_detach_is_activated(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.catalog_state.sessions.replace(vec![row("agent")]);
            pause_preview_worker(&mut gui);
            gui.select_session(None, gui.catalog_state.sessions[0].clone());
            gui
        });
        assert!(cx.debug_bounds("attach-session").is_some());
        view.update_in(cx, |gui, window, cx| {
            gui.session_action_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(cx.debug_bounds("line-composer").is_some());
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .live_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
            gui.line_input.as_ref().unwrap().insert("draft", window, cx);
            gui.session_action_focus.as_ref().unwrap().focus(window, cx);
            gui.tick(window, cx);
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert!(cx.debug_bounds("line-composer").is_none());
        view.update_in(cx, |gui, window, _| {
            assert!(gui.live.is_none());
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
        });
        let compose = cx.debug_bounds("attach-session").unwrap();
        cx.simulate_click(compose.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("line-composer").is_some());
        let detach = cx.debug_bounds("detach-session").unwrap();
        cx.simulate_click(detach.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("line-composer").is_none());
    }

    #[gpui::test]
    fn refresh_click_starts_new_generation(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.catalog_state.session_refresh.start_now().unwrap();
            gui.catalog_state.sessions.replace(vec![row("local")]);
            gui
        });
        let button = cx.debug_bounds("refresh").expect("refresh rendered");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).catalog_state.loading));
        let clicked = cx.read(|app| {
            view.read(app)
                .catalog_state
                .session_refresh
                .latest()
                .unwrap()
        });
        assert_eq!(
            cx.read(|app| view.read(app).catalog_state.sessions[0].name.clone()),
            "local"
        );
        view.update_in(cx, |gui, window, cx| {
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
            gui.refresh_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        view.update_in(cx, |gui, window, _| {
            assert_ne!(gui.catalog_state.session_refresh.latest(), Some(clicked));
            assert!(!gui.node_details_requested);
            assert!(gui.refresh_focus.as_ref().unwrap().is_focused(window));
        });
    }
}
