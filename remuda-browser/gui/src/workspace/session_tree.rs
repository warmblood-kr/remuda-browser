use super::events::Placement as NotificationPlacement;
use super::node_operations::NodeTarget;
use super::sidebar::{SidebarGesture, SidebarPlacement};
use super::*;
use crate::theme::{theme, Theme};
use crate::widgets::FullName;
use crate::workspace::STALE_HELPER;
use cluster_status::Reachability;
use gpui::{AnyElement, MouseButton, NavigationDirection};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Button, SelectableText, Tab, Tabs, Toggle};
use remuda_core::workspace::agent_recovery::{Phase as RecoveryPhase, Slot as RecoverySlot};

const SIDEBAR_PADDING: gpui::Rems = gpui::rems(0.75);

fn render_node_metric(
    metric: remuda_client_core::node_status::Metric,
    stale: bool,
    compact: bool,
) -> impl IntoElement {
    let value = if let Some(usage) = metric.capacity {
        const GIB: f64 = 1_073_741_824.0;
        format!(
            "{:.1} / {:.1} GiB",
            usage.used_bytes as f64 / GIB,
            usage.total_bytes as f64 / GIB
        )
    } else {
        metric
            .percent
            .map_or_else(|| "Unavailable".into(), |value| format!("{value}%"))
    };
    let color = if stale {
        theme().warning
    } else {
        theme().success
    };
    let bar = div()
        .h(px(6.))
        .rounded_full()
        .bg(rgb(theme().track))
        .when_some(metric.percent, |el, percent| {
            el.child(
                div()
                    .w(gpui::relative(f32::from(percent) / 100.))
                    .h_full()
                    .rounded_full()
                    .bg(rgb(color)),
            )
        });
    let label = div().flex_none().child(SelectableText::new(
        format!("node-metric-label-{}", metric.label),
        metric.label,
    ));
    let value = div()
        .flex_none()
        .whitespace_nowrap()
        .text_color(rgb(theme().muted))
        .debug_selector(|| format!("node-metric-value-{}", metric.label))
        .child(SelectableText::new(
            format!("node-metric-value-{}", metric.label),
            value,
        ));
    let row = div().flex().py_1().text_sm();
    if compact {
        row.flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x_3()
                    .child(label)
                    .child(value),
            )
            .child(bar.w_full())
    } else {
        row.items_center()
            .gap_3()
            .child(label.w(px(94.)))
            .child(bar.flex_1().min_w_0())
            .child(value.min_w(px(135.)).text_right())
    }
}

enum Entry<'a> {
    Node(Option<(usize, &'a Peer)>),
    Session(Option<(usize, &'a Peer)>, usize, &'a Session, bool, usize),
    Recovery(NodeTarget, &'a RecoverySlot),
    Message(&'static str),
}

impl Entry<'_> {
    fn target(&self) -> Option<TreeRow> {
        match self {
            Self::Node(peer) => Some(TreeRow::Node(
                peer.map(|(_, peer)| peer.fingerprint.clone()),
            )),
            Self::Session(peer, _, row, _, _) => Some(TreeRow::session(
                peer.map(|(_, peer)| peer.fingerprint.clone()),
                row,
            )),
            Self::Message(_) | Self::Recovery(_, _) => None,
        }
    }
}

fn team_order(rows: &[Session]) -> Vec<(usize, usize)> {
    let by_identity: std::collections::HashMap<_, _> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| Some(((row.name.as_str(), row.instance_id.as_deref()?), index)))
        .collect();
    let mut children = vec![Vec::new(); rows.len()];
    let mut roots = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let parent = row.leader.as_ref().and_then(|leader| {
            by_identity.get(&(leader.name.as_str(), leader.instance_id.as_str()))
        });
        match parent {
            Some(&parent) if parent != index => children[parent].push(index),
            _ => roots.push(index),
        }
    }
    let mut result = Vec::with_capacity(rows.len());
    let mut stack: Vec<_> = roots.into_iter().rev().map(|index| (index, 0)).collect();
    let mut listed = vec![false; rows.len()];
    while let Some((index, depth)) = stack.pop() {
        listed[index] = true;
        result.push((index, depth));
        stack.extend(
            children[index]
                .iter()
                .rev()
                .map(|&child| (child, depth + 1)),
        );
    }
    // Cyclic claims have no root. Keep every affected session selectable.
    result.extend(
        listed
            .iter()
            .enumerate()
            .filter_map(|(index, &listed)| (!listed).then_some((index, 0))),
    );
    result
}

impl LocalGui {
    fn snapshot_label(&self, live: bool, current: bool, drawer_visible: bool) -> String {
        if let Some(error) = self.preview_failure {
            return self.preview_received.map_or_else(
                || error.message().to_owned(),
                |at| {
                    format!(
                        "{} · Last known screen {} ago",
                        error.message(),
                        compact_age(at.elapsed())
                    )
                },
            );
        }
        if let Some(at) = self.preview_received {
            let label = if live {
                "Screen"
            } else if self.preview_failed || !current {
                "Last known screen"
            } else {
                "Read-only snapshot"
            };
            return format!("{label} · {} ago", compact_age(at.elapsed()));
        }
        match &self.selection {
            _ if self.preview_failed => "Screen unavailable",
            Some(_) => "Loading screen…",
            None if drawer_visible => "Select a session in the tree",
            None => "Open Sessions & Drive to select a session",
        }
        .into()
    }

    fn session_menu_available(&self, target: &Selection) -> bool {
        self.can_open_session_inbox(target)
            || self.can_force_close(target)
            || self.can_stop_agent(target)
    }

    fn show_session_menu(
        &mut self,
        menu: (gpui::Point<gpui::Pixels>, Selection),
        cx: &mut Context<Self>,
    ) {
        self.membership.menu = None;
        self.session_menu = Some(menu);
        cx.notify();
    }

    fn session_row_actions(
        &self,
        mut row: gpui::Stateful<gpui::Div>,
        target: Selection,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if !self.session_menu_available(&target) {
            return row;
        }
        if self.platform.mobile {
            let touch_target = target.clone();
            row = row.child(
                browser::icon_button("session-row-menu", IconName::Ellipsis, "Session actions")
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.show_session_menu((event.position(), touch_target.clone()), cx);
                    })),
            );
        }
        row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                this.show_session_menu((event.position, target.clone()), cx);
            }),
        )
    }

    pub(super) fn navigate_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let ime = window.insets().ime;
        if self.platform.mobile
            && [ime.top, ime.right, ime.bottom, ime.left]
                .iter()
                .any(|edge| *edge > px(0.))
        {
            window.dismiss_virtual_keyboard();
            return true;
        }
        if self.session_menu.take().is_some() {
            cx.notify();
            return true;
        }
        if self.notification_panel_handles_back(window, cx) {
            if !self.dismiss_notification_reply(window, cx) {
                self.close_notifications(window, cx);
            }
            return true;
        }
        if self.close_sidebar_overlay(window, cx) {
            return true;
        }
        if self.close_session_inbox(window, cx) || self.close_schedules(window, cx) {
            return true;
        }
        if self.documents.as_ref().is_some_and(|docs| {
            docs.update(cx, |docs, cx| docs.dismiss_workspace_document(window, cx))
        }) {
            self.return_from_review(
                self.documents
                    .as_ref()
                    .and_then(|docs| docs.read(cx).current_generation()),
                window,
                cx,
            );
            cx.notify();
            return true;
        }
        if self.leave_notified_message(window, cx)
            || self.restore_notification_workspace(window, cx)
        {
            return true;
        }
        if self.showing_conversation(window) && self.close_conversation_thread(window, cx) {
            return true;
        }
        self.close_archive(cx)
    }

    pub(super) fn close_sidebar_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let placement =
            SidebarPlacement::for_width(f32::from(self.platform.viewport(window).size.width));
        if placement != SidebarPlacement::Docked
            && self.sidebar.visible(placement, self.platform.mobile)
        {
            self.set_sidebar_open(false, window, cx);
            return true;
        }
        false
    }

    pub(super) fn set_sidebar_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar.set_open(open);
        if open {
            self.sidebar.restore_focus = self
                .sidebar
                .restore_after_exit
                .take()
                .map(|(_, target)| target)
                .or_else(|| window.focused(cx));
            window.dismiss_virtual_keyboard();
            if let Some(focus) = &self.tree_focus {
                focus.focus(window, cx);
            }
        } else {
            let restore_focus = self
                .sidebar
                .restore_focus
                .take()
                .or_else(|| self.sidebar_menu_focus.clone());
            self.sidebar.restore_after_exit =
                restore_focus.map(|target| (window.focused(cx), target));
        }
        cx.notify();
    }

    fn sidebar_edge_swipe(
        &mut self,
        event: &gpui::BackGestureEvent,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::BackGesturePhase;

        match event.phase {
            BackGesturePhase::Started => self.sidebar.begin_gesture(SidebarGesture::Open),
            phase if self.sidebar.gesture() == Some(SidebarGesture::Open) => match phase {
                BackGesturePhase::Progressed => {
                    let width = f32::from(window.viewport_size().width);
                    self.sidebar.follow_gesture(
                        event.progress * width / panel_width.max(1.),
                        window,
                        cx,
                    );
                }
                BackGesturePhase::Committed => self.set_sidebar_open(true, window, cx),
                BackGesturePhase::Cancelled => self.sidebar.cancel_gesture(),
                BackGesturePhase::Started => unreachable!(),
            },
            _ => return,
        }
        cx.notify();
    }

    fn capture_sidebar_resize(viewport_width: f32, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        gpui::canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                // The sidebar occludes its parent hitbox. Continue an active drag
                // in the window's capture phase when the pointer crosses the tree.
                let moved = view.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, app| {
                    if !phase.capture() {
                        return;
                    }
                    let _ = moved.update(app, |this, cx| {
                        let Some((origin, width)) = this.resize_start else {
                            return;
                        };
                        if event.pressed_button != Some(MouseButton::Left) {
                            this.resize_start = None;
                            return;
                        }
                        let width = (width + f32::from(event.position.x) - origin)
                            .clamp(208., (viewport_width - 385.).max(208.));
                        if this.sidebar_width != width {
                            this.sidebar_width = width;
                            cx.notify();
                        }
                    });
                });
                let released = view.clone();
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, app| {
                    if phase.capture() && event.button == MouseButton::Left {
                        let _ = released.update(app, |this, _| {
                            this.resize_start = None;
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }

    fn sidebar_dismiss_grip(panel_width: f32, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        div()
            .id("sidebar-dismiss-grip")
            .debug_selector(|| "sidebar-dismiss-grip".into())
            .flex_1()
            .h(px(36.))
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(28.))
                    .h(px(3.))
                    .rounded_full()
                    .bg(rgb(theme().handle)),
            )
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let view = view.clone();
                        window.on_mouse_event(
                            move |event: &gpui::TouchDragEvent, phase, window, app| {
                                if phase != gpui::DispatchPhase::Bubble {
                                    return;
                                }
                                let _ = view.update(app, |this, cx| {
                                    this.sidebar_dismiss_drag(
                                        event,
                                        bounds,
                                        panel_width,
                                        window,
                                        cx,
                                    );
                                });
                            },
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
    }

    fn sidebar_dismiss_drag(
        &mut self,
        event: &gpui::TouchDragEvent,
        bounds: Bounds<gpui::Pixels>,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::TouchPhase;

        if event.phase == TouchPhase::Started {
            if bounds.contains(&event.start_position) && self.sidebar.gesture().is_none() {
                self.sidebar.begin_gesture(SidebarGesture::Close);
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if self.sidebar.gesture() != Some(SidebarGesture::Close) {
            return;
        }

        let delta = event.position - event.start_position;
        let left = -f32::from(delta.x);
        let horizontal = left > f32::from(delta.y).abs();
        let fraction = if horizontal {
            left / panel_width.max(1.)
        } else {
            0.
        };
        match event.phase {
            TouchPhase::Moved => self.sidebar.follow_gesture(-fraction, window, cx),
            TouchPhase::Ended if fraction >= 0.33 => self.set_sidebar_open(false, window, cx),
            TouchPhase::Ended | TouchPhase::Cancelled => self.sidebar.cancel_gesture(),
            TouchPhase::Started => unreachable!(),
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn sidebar_button(&self, open: bool, overlay: bool, cx: &Context<Self>) -> Button {
        let (id, icon, label) = if overlay {
            ("session-drawer-close", IconName::Close, "Hide Sidebar")
        } else if open {
            ("session-drawer-toggle", IconName::Menu, "Hide Sidebar")
        } else {
            ("session-drawer-toggle", IconName::Menu, "Open navigation")
        };
        let mut button = browser::icon_button(id, icon, label)
            .min_h(px(36.))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.set_sidebar_open(!open, window, cx);
            }));
        if !overlay {
            if let Some(focus) = &self.sidebar_menu_focus {
                button = button.track_focus(focus);
            }
        }
        button
    }

    fn entries(&self) -> Vec<Entry<'_>> {
        let query = self.search.as_deref().unwrap_or("").to_lowercase();
        let filtering = !query.is_empty() || self.attention_only;
        let primary_name = self.primary_node_label();
        let mut entries = Vec::new();
        let peers = self
            .catalog_state
            .peers
            .iter()
            .enumerate()
            .filter(|(_, peer)| peer.admitted);
        let offline = |peer: &Peer| {
            self.view_preferences.available_first
                && self
                    .catalog_state
                    .peer_status(&peer.fingerprint)
                    .is_some_and(|status| {
                        matches!(
                            status.state,
                            Reachability::Connecting | Reachability::Offline
                        )
                    })
        };
        let available = peers.clone().filter(|(_, peer)| !offline(peer));
        let deferred = self
            .view_preferences
            .available_first
            .then_some(peers)
            .into_iter()
            .flatten()
            .filter(|(_, peer)| offline(peer));
        let groups = std::iter::once(None).chain(available.chain(deferred).map(Some));
        for peer in groups {
            let (name, expanded, rows, loading, unavailable, flagged) =
                if let Some((_, peer)) = peer {
                    let remote = self.catalog_state.remote_sessions.get(&peer.fingerprint);
                    let unreachable = self
                        .catalog_state
                        .peer_status(&peer.fingerprint)
                        .is_some_and(|status| {
                            matches!(
                                status.state,
                                Reachability::Connecting | Reachability::Offline
                            )
                        });
                    let stale = remote.is_some_and(|r| !r.rows_are_current());
                    let unavailable = !self.peer_current(&peer.fingerprint) || unreachable || stale;
                    (
                        peer.label.as_str(),
                        self.expanded_peers.contains(&peer.fingerprint),
                        remote.map(|r| r.rows.rows()).unwrap_or_default(),
                        remote.is_some_and(|r| r.loading),
                        unavailable,
                        !peer.admitted || unreachable || stale,
                    )
                } else {
                    (
                        primary_name.as_str(),
                        self.local_expanded,
                        self.catalog_state.sessions.rows(),
                        self.catalog_state.loading,
                        !self.catalog_state.sessions.is_current(),
                        !self.catalog_state.sessions.is_current(),
                    )
                };
            let target = self
                .catalog_state
                .bind_node(peer.map(|(_, peer)| peer.fingerprint.as_str()));
            let pending = target
                .as_ref()
                .and_then(|target| self.agent_recovery.slots.get(target))
                .map(Vec::as_slice)
                .unwrap_or_default();
            let node_matches = name.to_lowercase().contains(&query);
            let recovery_rows = pending
                .iter()
                .filter(|slot| node_matches || slot.name.to_lowercase().contains(&query));
            let matches = |row: &Session| {
                !pending.iter().any(|slot| slot.name == row.name)
                    && (node_matches || row.name.to_lowercase().contains(&query))
                    && (!self.attention_only
                        || flagged
                        || !row.alive
                        || row.unavailable
                        || row
                            .decoration
                            .as_ref()
                            .is_some_and(|status| status.glyph == "!"))
            };
            if filtering
                && !(node_matches && (!self.attention_only || flagged))
                && !rows.iter().any(matches)
                && recovery_rows.clone().next().is_none()
            {
                continue;
            }
            entries.push(Entry::Node(peer));
            if !expanded && !filtering {
                continue;
            }
            if loading {
                entries.push(Entry::Message("Loading sessions…"));
            } else if unavailable && rows.is_empty() {
                entries.push(Entry::Message("Sessions unavailable"));
            } else if unavailable {
                entries.push(Entry::Message("Last known sessions"));
            } else if rows.is_empty() && pending.is_empty() && !filtering {
                entries.push(Entry::Message("No sessions"));
            }
            entries.extend(
                team_order(rows)
                    .into_iter()
                    .filter(|&(index, _)| matches(&rows[index]))
                    .map(|(index, depth)| {
                        Entry::Session(peer, index, &rows[index], unavailable, depth)
                    }),
            );
            if let Some(target) = target {
                entries.extend(recovery_rows.map(|slot| Entry::Recovery(target.clone(), slot)));
            }
        }
        entries
    }

    pub(super) fn tree_rows(&self) -> Vec<TreeRow> {
        self.entries().iter().filter_map(Entry::target).collect()
    }

    fn set_attention(&mut self, enabled: bool) {
        self.attention_only = enabled;
        if enabled {
            self.refresh_filter_data();
        }
    }

    fn refresh_filter_data(&mut self) {
        let missing: Vec<_> = self
            .catalog_state
            .peers
            .iter()
            .filter(|p| {
                self.peer_current(&p.fingerprint)
                    && !self
                        .catalog_state
                        .remote_sessions
                        .contains_key(&p.fingerprint)
            })
            .map(|p| p.fingerprint.clone())
            .collect();
        for fp in missing {
            self.refresh_peer(fp);
        }
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut App) {
        self.search.get_or_insert_with(String::new);
        self.refresh_filter_data();
        if let Some(focus) = &self.tree_focus {
            focus.focus(window, cx);
        }
    }

    fn ensure_tree_cursor_visible(&mut self) {
        let rows = self.tree_rows();
        if let Some(first) = rows.first().filter(|_| !rows.contains(&self.focused_row)) {
            self.focused_row = first.clone();
        }
        if let Some(index) = self
            .entries()
            .iter()
            .position(|entry| entry.target().as_ref() == Some(&self.focused_row))
        {
            self.tree_scroll.scroll_to_item(index);
        }
    }

    fn tree_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drive_selected
            || self.conversation.threads_visible()
            || self
                .sidebar_tabs_focus
                .as_ref()
                .is_some_and(|focus| focus.contains_focused(window, cx))
            || [&self.refresh_focus, &self.attention_focus, &self.keys_focus]
                .into_iter()
                .flatten()
                .any(|focus| focus.is_focused(window))
        {
            return;
        }
        let key = &event.keystroke;
        let printable = key.key_char.as_deref().or_else(|| {
            (key.key.chars().count() == 1 && !key.modifiers.control && !key.modifiers.platform)
                .then_some(key.key.as_str())
        });
        match (key.key.as_str(), printable) {
            ("escape", _) if self.show_help => self.show_help = false,
            ("escape", _) if self.search.is_some() => self.search = None,
            (_, Some("/")) if self.search.is_none() => self.focus_search(window, cx),
            (_, Some("?")) if self.search.is_none() => self.show_help = !self.show_help,
            (_, Some("!")) if self.search.is_none() => self.set_attention(!self.attention_only),
            ("backspace", _) if self.search.is_some() => {
                self.search.as_mut().unwrap().pop();
            }
            ("enter" | "space", _) if self.show_help => self.show_help = false,
            ("enter" | "up" | "down" | "left" | "right" | "home" | "end", _) => {
                self.move_tree(&key.key);
                if matches!(self.focused_row, TreeRow::Node(_)) {
                    self.open_node_details(cx);
                    if key.key == "enter" && !self.keep_node_sidebar() {
                        self.close_sidebar_overlay(window, cx);
                    }
                } else {
                    self.node_details_requested = false;
                }
                if key.key == "enter"
                    && self.search.is_none()
                    && matches!((&self.focused_row, &self.selection),
                        (TreeRow::Session(peer, name, Some(instance)), Some(selection))
                            if peer.as_deref() == self.catalog_state.tree_peer(selection) && name == &selection.name
                                && instance == &selection.instance)
                {
                    self.activate_session(window, cx);
                }
            }
            ("k", _) if self.search.is_none() && !self.showing_node_details() => {
                if self.live.is_none() {
                    self.attach_input(window, cx, false);
                }
            }
            (_, Some(text))
                if self.search.is_some() && !key.modifiers.control && !key.modifiers.platform =>
            {
                let query = self.search.as_mut().unwrap();
                if query.len() < 160 && !text.chars().any(char::is_control) {
                    query.push_str(text);
                }
            }
            _ => return,
        }
        self.ensure_tree_cursor_visible();
        cx.stop_propagation();
        cx.notify();
        window.refresh();
    }

    fn move_tree(&mut self, key: &str) {
        let rows = self.tree_rows();
        let Some(first) = rows.first() else {
            return;
        };
        let position = rows
            .iter()
            .position(|row| row == &self.focused_row)
            .unwrap_or_default();
        let current = rows[position].clone();
        match (key, current) {
            ("home", _) => self.focused_row = first.clone(),
            ("end", _) => self.focused_row = rows[rows.len() - 1].clone(),
            ("up", _) => self.focused_row = rows[position.saturating_sub(1)].clone(),
            ("down", _) => self.focused_row = rows[(position + 1).min(rows.len() - 1)].clone(),
            ("left", TreeRow::Node(peer) | TreeRow::Session(peer, _, _)) => {
                self.focused_row = TreeRow::Node(peer.clone());
                self.set_expanded(peer, false);
            }
            ("right", TreeRow::Node(peer)) => self.set_expanded(peer, true),
            ("enter", TreeRow::Node(peer)) => {
                let expanded = self.is_expanded(peer.as_deref());
                self.set_expanded(peer, !expanded);
            }
            ("enter", TreeRow::Session(peer, name, instance)) => {
                let rows = match peer.as_deref() {
                    Some(fp) => self
                        .catalog_state
                        .remote_sessions
                        .get(fp)
                        .map(|state| state.rows.rows())
                        .unwrap_or_default(),
                    None => self.catalog_state.sessions.rows(),
                };
                if let Some(row) = rows
                    .iter()
                    .find(|row| row.name == name && row.instance_id == instance)
                    .cloned()
                {
                    if row.alive && !row.unavailable {
                        self.select_session(peer, row);
                    }
                }
            }
            _ => {}
        }
    }

    fn keep_node_sidebar(&self) -> bool {
        remuda::workspace::presentation_policy::Navigation::Node {
            remote: matches!(self.focused_row, TreeRow::Node(Some(_))),
        }
        .choose()
    }

    fn open_node_details(&mut self, cx: &mut Context<Self>) {
        self.schedules.clear();
        self.conversation.archive_visible = false;
        self.node_details_requested = true;
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.select_terminal(cx));
        }
    }

    pub(super) fn primary_node_label(&self) -> String {
        self.catalog_state.primary_alias.as_deref().map_or_else(
            || display_label(&self.terminal.primary_name()),
            display_label,
        )
    }

    fn selected_node_panel(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if !self.showing_node_details() {
            return None;
        }
        let TreeRow::Node(peer) = &self.focused_row else {
            return None;
        };
        let name = peer.as_ref().map_or_else(
            || self.primary_node_label(),
            |fp| {
                self.catalog_state
                    .peers
                    .iter()
                    .find(|peer| peer.fingerprint == *fp)
                    .map_or_else(|| display_label(fp), |peer| display_label(&peer.label))
            },
        );
        let peer_entry = peer.as_ref().and_then(|fp| {
            self.catalog_state
                .peers
                .iter()
                .find(|p| &p.fingerprint == fp)
        });
        let details = self
            .selected_status_target()
            .map_or_else(remuda_client_core::node_status::unavailable, |node| {
                self.selected_node_status.details_for(&node)
            });
        let (reachability, reachability_color) = self.node_status_label(peer_entry, theme());
        let caption = if (details.health == "Status unavailable" || details.stale)
            && matches!(
                reachability.split(" · ").next(),
                Some("Offline" | "Revoked")
            ) {
            reachability.split(" · ").next().unwrap_or(&reachability)
        } else {
            details.health
        };
        let status = details.age.map_or_else(
            || caption.to_owned(),
            |age| format!("{caption} · updated {} ago", compact_age(age)),
        );
        let (rows, rows_unavailable, rows_loading) = match peer {
            None => (
                self.catalog_state.sessions.rows(),
                !self.catalog_state.sessions.is_current(),
                self.catalog_state.loading,
            ),
            Some(fp) => self.catalog_state.remote_sessions.get(fp).map_or(
                (&[][..], !self.peer_current(fp), false),
                |state| {
                    (
                        state.rows.rows(),
                        !state.rows_are_current() || !self.peer_current(fp),
                        state.loading,
                    )
                },
            ),
        };
        let rows = rows.iter().cloned().enumerate().map(|(index, row)| {
            let state = if rows_unavailable || row.unavailable {
                "Unavailable"
            } else if row.alive {
                "Running"
            } else {
                "Exited"
            };
            let enabled = state == "Running";
            let fp = peer.clone();
            div()
                .id(SharedString::from(format!("node-detail-session-{index}")))
                .debug_selector(move || format!("node-detail-session-{index}"))
                .flex()
                .justify_between()
                .gap_2()
                .py_1()
                .child(div().truncate().child(display_label(&row.name)))
                .child(
                    div()
                        .flex_none()
                        .text_color(rgb(theme().muted))
                        .child(state),
                )
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(|el| el.bg(rgb(theme().hover)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focused_row = TreeRow::session(fp.clone(), &row);
                            if this.select_session(fp.clone(), row.clone())
                                && this.apply_session_open_policy(window)
                            {
                                this.open_session_composer(window, cx);
                            }
                            cx.notify();
                        }))
                })
        });
        Some(
            crate::widgets::selectable_text_region(div().id("selected-node-status"))
                .debug_selector(|| "selected-node-status".into())
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .p_4()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_lg()
                                .truncate()
                                .child(SelectableText::new("node-name", name.clone())),
                        )
                        .children(self.catalog_state.bind_node(peer.as_deref()).and_then(
                            |destination| {
                                self.schedule_action(destination, name, None, compact, cx)
                            },
                        )),
                )
                .child(
                    div()
                        .text_sm()
                        .py_2()
                        .text_color(rgb(if details.stale {
                            theme().warning
                        } else {
                            reachability_color
                        }))
                        .child(SelectableText::new("node-health", status)),
                )
                .child(
                    div()
                        .border_t_1()
                        .border_b_1()
                        .border_color(rgb(theme().border))
                        .py_2()
                        .children(
                            details
                                .metrics
                                .map(|metric| render_node_metric(metric, details.stale, compact)),
                        ),
                )
                .children(
                    details
                        .version_lines()
                        .into_iter()
                        .chain(details.storage_lines())
                        .enumerate()
                        .map(|(index, line)| {
                            div()
                                .debug_selector(move || format!("node-detail-text-{index}"))
                                .text_sm()
                                .text_color(rgb(theme().muted))
                                .py_1()
                                .child(SelectableText::new(("node-detail", index), line))
                        }),
                )
                .child(div().pt_3().pb_1().child("Sessions"))
                .when(rows_loading, |el| el.child("Loading sessions…"))
                .when(rows_unavailable, |el| {
                    el.child("Session list unavailable or stale")
                })
                .when(
                    rows.len() == 0 && !rows_loading && !rows_unavailable,
                    |el| el.child("No sessions"),
                )
                .children(rows),
        )
    }

    fn node_status_label(&self, peer: Option<&Peer>, palette: &Theme) -> (String, u32) {
        let Some(peer) = peer else {
            return if !self.catalog_state.sessions.is_current() {
                ("Offline".into(), palette.danger)
            } else if self.catalog_state.loading {
                ("Connecting".into(), palette.warning)
            } else {
                let (status, color) = self.terminal.primary_ready_label(palette);
                (status.into(), color)
            };
        };
        if !peer.admitted {
            return ("Revoked".into(), palette.danger);
        }
        let state = self.catalog_state.peer_status(&peer.fingerprint);
        let (status, color) = match state.map(|s| s.state) {
            Some(Reachability::Reachable) => ("Online", palette.success),
            Some(Reachability::Connecting) => ("Connecting", palette.warning),
            Some(Reachability::Offline) => ("Offline", palette.danger),
            _ if self
                .catalog_state
                .remote_sessions
                .get(&peer.fingerprint)
                .is_some_and(|r| !r.rows_are_current()) =>
            {
                ("Unavailable", palette.danger)
            }
            _ => ("Unknown", palette.muted),
        };
        let age = state
            .and_then(|s| s.last_updated_at)
            .and_then(|time| SystemTime::now().duration_since(time).ok());
        (
            age.map_or_else(
                || status.into(),
                |age| format!("{status} · {}", compact_age(age)),
            ),
            color,
        )
    }

    fn render_session_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries();
        let empty = entries.is_empty();
        let scrollbar_width = px(12.);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .mx(-SIDEBAR_PADDING)
            .child(
                div()
                    .id("node-tree")
                    .debug_selector(|| "node-tree".into())
                    .size_full()
                    .min_h_0()
                    .pl(SIDEBAR_PADDING)
                    .pr(scrollbar_width)
                    .overflow_y_scroll()
                    .track_scroll(&self.tree_scroll)
                    .children(
                        entries
                            .into_iter()
                            .map(|entry| self.render_entry(entry, cx)),
                    )
                    .when(empty, |list| {
                        list.child(div().p_2().text_sm().child("No matching sessions or nodes"))
                    }),
            )
            .child(
                crate::widgets::vertical_scrollbar(
                    &self.tree_scroll,
                    gpui_kit::base::ScrollbarMode::Scrolling,
                    theme(),
                )
                .styles(|styles| {
                    styles
                        .track(|track| track.width(scrollbar_width))
                        .thumb(|thumb| thumb.inset(px(0.)))
                }),
            )
    }

    fn render_entry(&self, entry: Entry<'_>, cx: &mut Context<Self>) -> AnyElement {
        match entry {
            Entry::Recovery(node, slot) => {
                let status = match slot.phase {
                    RecoveryPhase::Stopping => "Stopping",
                    RecoveryPhase::Stopped => "Stopped",
                    RecoveryPhase::Starting => "Resuming",
                };
                let name = display_label(&slot.name);
                let target = Selection {
                    peer: match &node {
                        NodeTarget::Primary => None,
                        NodeTarget::Peer(peer) => Some(peer.clone()),
                    },
                    name: slot.name.clone(),
                    instance: slot.instance_id.clone(),
                };
                let row = div()
                    .id(SharedString::from(format!(
                        "agent-recovery-{}",
                        slot.instance_id
                    )))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_5()
                    .pr_2()
                    .py_1()
                    .min_w_0()
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
                    .child(div().text_xs().text_color(rgb(theme().muted)).child(status));
                if slot.phase == RecoveryPhase::Stopped {
                    let slot = slot.clone();
                    self.session_row_actions(row, target, cx)
                        .child(action_button("resume-agent", "Resume", false).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.resume_agent(node.clone(), slot.clone(), cx);
                            }),
                        ))
                        .into_any_element()
                } else {
                    row.into_any_element()
                }
            }
            Entry::Message(notice) => div()
                .pl_8()
                .py_1()
                .text_xs()
                .text_color(rgb(theme().muted))
                .child(notice)
                .into_any_element(),
            Entry::Node(peer) => {
                let (name, key) = peer.map_or_else(
                    || (self.primary_node_label(), "node-local".into()),
                    |(index, peer)| (display_label(&peer.label), format!("node-peer-{index}")),
                );
                let (status, color) = self.node_status_label(peer.map(|(_, p)| p), theme());
                let fp = peer.map(|(_, peer)| peer.fingerprint.clone());
                let expanded = self.is_expanded(fp.as_deref());
                let filtering = self.attention_only
                    || self.search.as_ref().is_some_and(|query| !query.is_empty());
                let focused = self.focused_row == TreeRow::Node(fp.clone());
                let debug = key.clone();
                let full_name = format!("{name} · {status}");
                let membership = self.membership_target(fp.as_deref(), &name);
                let glyph = match status.split(" · ").next() {
                    Some("Online" | "Local") => "●",
                    Some("Connecting" | "Unknown") => "○",
                    _ => "!",
                };
                div()
                    .id(SharedString::from(key))
                    .debug_selector(move || debug.clone())
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(theme().hover)))
                    .when(focused, |d| d.bg(rgb(theme().focus)))
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(theme().subtle))
                            .child(if filtering {
                                "·"
                            } else if expanded {
                                "▾"
                            } else {
                                "▸"
                            }),
                    )
                    .child(div().flex_none().text_color(rgb(color)).child(glyph))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .tooltip(move |_, app| app.new(|_| FullName(full_name.clone())).into())
                    .when_some(membership, |row, member| {
                        row.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                this.show_membership_menu(member.clone(), event.position, cx);
                            }),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(focus) = &this.tree_focus {
                            focus.focus(window, cx);
                        }
                        this.focused_row = TreeRow::Node(fp.clone());
                        this.open_node_details(cx);
                        if !this.keep_node_sidebar() {
                            this.close_sidebar_overlay(window, cx);
                        }
                        if !filtering {
                            this.set_expanded(fp.clone(), !this.is_expanded(fp.as_deref()));
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Entry::Session(peer, index, session, unavailable, depth) => {
                let fp = peer.map(|(_, peer)| peer.fingerprint.clone());
                let key = peer.map_or_else(
                    || format!("session-{index}"),
                    |(node, _)| format!("peer-session-{node}-{index}"),
                );
                let row = TreeRow::session(fp.clone(), session);
                let focused = self.focused_row == row;
                let selected = self.selection.as_ref().is_some_and(|s| {
                    self.catalog_state.tree_peer(s) == fp.as_deref()
                        && s.name == session.name
                        && session.instance_id.as_deref() == Some(&s.instance)
                });
                let (status, dot) = if unavailable || session.unavailable {
                    ("Unavailable", theme().unavailable)
                } else if session.alive {
                    ("Running", theme().running)
                } else {
                    ("Exited", theme().danger)
                };
                let openable = session.alive && !session.unavailable && !unavailable;
                let name = display_label(&session.name);
                let (glyph, mut detail) = match session.decoration.as_ref().filter(|_| openable) {
                    Some(decoration) => (decoration.glyph.clone(), decoration.detail.clone()),
                    None if unavailable || session.unavailable => ("!".into(), String::new()),
                    None if session.alive => ("●".into(), String::new()),
                    None => ("●".into(), String::new()),
                };
                let relation = session.remote_leader.as_ref().filter(|_| {
                    openable
                        && session.instance_id.as_deref().is_some_and(|instance| {
                            matches!(
                                self.catalog_state.observed_session(
                                    fp.as_deref(),
                                    &session.name,
                                    instance
                                ),
                                SelectedSession::Current(_)
                            )
                        })
                });
                if let Some(relation) = relation {
                    if let Some(node) = self.catalog_state.remote_leader_label(
                        fp.as_deref(),
                        relation,
                        &self.terminal.primary_name(),
                    ) {
                        if !detail.is_empty() {
                            detail.push_str(" · ");
                        }
                        detail.push_str(&format!(
                            "Led by {} / {}",
                            display_label(node),
                            display_label(&relation.leader.name)
                        ));
                    }
                }
                let (status, dot) = match glyph.as_str() {
                    "🏇" => ("Working", dot),
                    "○" => ("Idle", dot),
                    "!" if openable => ("Needs attention", theme().danger),
                    _ => (status, dot),
                };
                let full_name = if detail.is_empty() {
                    format!("{name} · {status}")
                } else {
                    format!("{name} · {status} · {detail}")
                };
                let session = session.clone();
                let debug = key.clone();
                let mut item = div()
                    .id(SharedString::from(key))
                    .debug_selector(move || debug.clone())
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .rounded_sm()
                    .when(focused && !selected, |d| d.bg(rgb(theme().focus)))
                    .when(selected, |d| d.bg(rgb(theme().selected)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(18.))
                            .text_color(rgb(dot))
                            .child(glyph),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(name))
                            .when(!detail.is_empty(), |d| {
                                d.child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(rgb(theme().muted))
                                        .child(detail),
                                )
                            }),
                    )
                    .tooltip(move |_, app| app.new(|_| FullName(full_name.clone())).into());
                if let Some(target) = session.instance_id.clone().and_then(|instance| {
                    self.catalog_state
                        .bind_selection(fp.clone(), session.name.clone(), instance)
                }) {
                    item = self.session_row_actions(item, target, cx);
                }
                if openable {
                    item = item
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(theme().hover)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(focus) = &this.tree_focus {
                                focus.focus(window, cx);
                            }
                            this.close_session_inbox(window, cx);
                            this.focused_row = row.clone();
                            this.select_session(fp.clone(), session.clone());
                            if matches!((&this.focused_row, &this.selection),
                                (TreeRow::Session(peer, name, Some(instance)), Some(selected))
                                    if peer.as_deref() == this.catalog_state.tree_peer(selected)
                                        && name == &selected.name && instance == &selected.instance)
                            {
                                this.activate_session(window, cx);
                            }
                            cx.notify();
                        }));
                }
                div()
                    .pl(px(20. + depth.min(8) as f32 * self.tree_indent_px))
                    .child(item)
                    .into_any_element()
            }
        }
    }
}

impl TreeRow {
    pub(super) fn session(peer: Option<String>, row: &Session) -> Self {
        Self::Session(peer, row.name.clone(), row.instance_id.clone())
    }
}

fn compact_age(age: Duration) -> String {
    let seconds = age.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else {
        format!("{}h", seconds / 3600)
    }
}

pub(super) fn display_label(value: &str) -> String {
    let escaped = label(value);
    escaped[1..escaped.len() - 1].to_owned()
}

impl Render for LocalGui {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::widgets::init_kit(cx);
        let focus = self
            .tree_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let input_focus = self
            .live_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let refresh_focus = self
            .refresh_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let session_action_focus = self
            .session_action_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let attention_focus = self
            .attention_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let keys_focus = self
            .keys_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let terminal_layout_focus = self
            .terminal_layout_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let viewport = window.viewport_size();
        let visible = self.platform.viewport(window);
        let width = f32::from(visible.size.width);
        let top = visible.top();
        let bottom = viewport.height - visible.bottom();
        let left = visible.left();
        let right = viewport.width - visible.right();
        let placement = SidebarPlacement::for_width(width);
        let drawer_open = self.sidebar.visible(placement, self.platform.mobile);
        let frame = self
            .sidebar
            .frame(placement, self.platform.mobile, window, cx);
        let drawer_visible = frame.present;
        let docked = frame.docked;
        let overlay = drawer_visible && !docked;
        let edge_swipe = self.platform.mobile
            && (!drawer_open || self.sidebar.gesture() == Some(SidebarGesture::Open));
        if !drawer_visible {
            if let Some((from, target)) = self.sidebar.restore_after_exit.take() {
                if from.as_ref().is_none_or(|focus| focus.is_focused(window)) {
                    target.focus(window, cx);
                }
            }
        }
        self.sidebar_menu_focus
            .get_or_insert_with(|| cx.focus_handle());
        let touch_dividers = self.platform.touch_dividers;
        let sidebar_divider = self.sidebar_divider_px;
        let sidebar = self.sidebar_width.clamp(208., (width - 385.).max(208.));
        let live = self.live.is_some();
        let tree_peer = self
            .selection
            .as_ref()
            .and_then(|selection| self.catalog_state.tree_peer(selection));
        let node = tree_peer.map_or_else(
            || self.primary_node_label(),
            |fp| {
                self.catalog_state
                    .peers
                    .iter()
                    .find(|peer| peer.fingerprint == fp)
                    .map_or_else(|| display_label(fp), |peer| display_label(&peer.label))
            },
        );
        let title = self.selection.as_ref().map_or_else(
            || "Session".into(),
            |s| format!("{node} / {}", display_label(&s.name)),
        );
        let detail = self.selection.as_ref().and_then(|selection| {
            let rows = match tree_peer {
                Some(peer) => self.catalog_state.remote_sessions.get(peer)?.rows.rows(),
                None => self.catalog_state.sessions.rows(),
            };
            let row = rows.iter().find(|row| {
                row.name == selection.name
                    && row.instance_id.as_deref() == Some(selection.instance.as_str())
            })?;
            let detail = &row.decoration.as_ref()?.detail;
            (!detail.is_empty()).then(|| detail.clone())
        });
        let current = self
            .selection
            .as_ref()
            .is_some_and(|s| self.selection_current(s));
        let current = current && !self.selected_peer_offline();
        let snapshot = self.snapshot_label(live, current, drawer_visible);
        let connected =
            usize::from(self.catalog_state.sessions.is_current() && !self.catalog_state.loading)
                + self
                    .catalog_state
                    .peers
                    .iter()
                    .filter(|p| {
                        p.admitted
                            && self
                                .catalog_state
                                .peer_status(&p.fingerprint)
                                .is_some_and(|s| s.state == Reachability::Reachable)
                    })
                    .count();
        let total = 1 + self
            .catalog_state
            .peers
            .iter()
            .filter(|p| p.admitted)
            .count();
        let panel_width = match placement {
            SidebarPlacement::Full => width,
            SidebarPlacement::Overlay => sidebar.min(width * 0.8),
            SidebarPlacement::Docked => sidebar,
        };
        let tree = div()
            .id("session-sidebar")
            .debug_selector(|| "session-sidebar".into())
            .flex_none()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme().sidebar))
            .text_color(rgb(theme().fg))
            .p(SIDEBAR_PADDING)
            .w(px(panel_width))
            .h_full()
            .occlude()
            .when(overlay || self.platform.mobile, |tree| {
                tree.child(
                    div()
                        .flex()
                        .justify_end()
                        .pb_2()
                        .when(self.platform.mobile && drawer_open, |header| {
                            header.child(Self::sidebar_dismiss_grip(panel_width, cx))
                        })
                        .child(self.sidebar_button(true, true, cx)),
                )
            })
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::tree_key));
        let docs = self.documents.clone();
        let task_tab = docs.as_ref().and_then(|d| d.read(cx).task_tab());
        let drive_status = docs
            .as_ref()
            .and_then(|docs| docs.read(cx).drive_status(window, self.platform));
        let open_terminal_link = docs.as_ref().map(|docs| {
            browser::Browser::terminal_link_handler(docs.downgrade(), self.selection.as_ref())
        });
        let workspace_wide = browser::Browser::wide(window);
        let showing_threads = self.conversation.threads_visible();
        let overview_thread = showing_threads && self.conversation.overview_thread_open();
        let showing_sessions = !showing_threads && !self.drive_selected;
        let document_selected = docs
            .as_ref()
            .is_some_and(|docs| docs.read(cx).showing_document());
        let showing_inbox = self.session_inbox.active();
        let showing_secondary = self.schedules.active() || showing_inbox;
        let split = !showing_secondary
            && workspace_wide
            && ((showing_sessions && self.selection.is_some()) || overview_thread)
            && docs.as_ref().is_some_and(|docs| {
                let docs = docs.read(cx);
                docs.has_document() && docs.split_requested()
            });
        let drive = if self.drive_selected && (docked || !document_selected) {
            docs.as_ref()
                .map(|docs| docs.update(cx, |docs, cx| docs.drive_listing(cx)))
        } else {
            None
        };
        let (drive_sidebar, drive_main) = if docked { (drive, None) } else { (None, drive) };
        let overview = (showing_threads && (docked || (!overview_thread && !document_selected)))
            .then(|| self.threads_overview(docked, window, cx));
        let (overview_sidebar, overview_main) = if docked {
            (overview, None)
        } else {
            (None, overview)
        };
        let unread_threads = self.overview_unread_badge();
        let layout_controls = (self.selection.is_some() || overview_thread)
            && !self.drive_selected
            && docs.as_ref().is_some_and(|docs| {
                let docs = docs.read(cx);
                docs.has_document() && workspace_wide
            });
        let pane_width = if docked {
            width - sidebar - sidebar_divider
        } else {
            width
        };
        let notification_placement = NotificationPlacement::for_space(width, pane_width);
        self.notifications.placement = notification_placement;
        let notification_dock_width = if self.notifications.open {
            notification_placement.dock_width()
        } else {
            0.
        };
        let notifications_docked = notification_dock_width > 0.;
        let notifications_overlay = self.notifications.open && !notifications_docked;
        let pane_width = pane_width - notification_dock_width;
        let composition = docs
            .as_ref()
            .and_then(|docs| docs.read(cx).review_split)
            .filter(|_| split && self.showing_conversation(window));
        let stacked = composition.is_some_and(|(vertical, _)| vertical)
            && window.viewport_size().height >= px(480.);
        let (terminal_width, document_width) = if stacked {
            self.document_split.stop();
            (pane_width, pane_width)
        } else if let Some((false, percent)) = composition {
            self.document_split
                .suggested_widths(pane_width, Some(percent))
        } else if split {
            self.document_split.widths(pane_width)
        } else {
            self.document_split.stop();
            (pane_width, pane_width)
        };
        let node_panel = (showing_sessions && !document_selected && !showing_secondary)
            .then(|| self.selected_node_panel(width < 360., cx))
            .flatten();
        let showing_node = node_panel.is_some();
        let document = if !showing_secondary && (split || document_selected) {
            docs.as_ref().map(|docs| {
                docs.update(cx, |docs, cx| {
                    docs.document_panel(
                        document_width,
                        self.document_split.dragging() || overlay || notifications_overlay,
                        layout_controls,
                        cx,
                    )
                })
            })
        } else {
            if let Some(docs) = &docs {
                docs.update(cx, |docs, cx| docs.hide_native_document(cx));
            }
            None
        };
        let has_visible_document = document.is_some();
        let sidebar_tabs_focus = self
            .sidebar_tabs_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let content_tabs_focus = self
            .content_tabs_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let showing_conversation = self.showing_conversation(window);
        let showing_session_pane = !showing_secondary
            && (showing_sessions || overview_thread)
            && !showing_node
            && (split || !document_selected);
        if !showing_secondary {
            self.update_terminal_visibility(showing_session_pane && !showing_conversation);
        }
        let showing_archive = self.conversation.archive_visible;
        let conversation_available = self.conversation.supports(self.selection.as_ref());
        let header_docs = docs
            .as_ref()
            .filter(|_| showing_sessions && (!workspace_wide || self.platform.mobile));
        let session_mode = (showing_sessions
            && !showing_archive
            && conversation_available
            && header_docs.is_none())
        .then(|| {
            self.conversation
                .controls
                .get_or_insert_with(|| cx.focus_handle())
                .clone()
        });
        let content_tabs = header_docs.map(|docs| {
            let unread = docs.read(cx).unseen_document();
            div().flex().gap_2().px_3().py_1().child(
                Tabs::new("local-content-tabs")
                    .track_focus(&content_tabs_focus)
                    .flex()
                    .gap_2()
                    .child(
                        tab(
                            "local-terminal-tab",
                            "Terminal",
                            !showing_conversation && !document_selected,
                            gpui_kit::assets::IconName::Terminal,
                            theme(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.node_details_requested = false;
                            if this.showing_conversation(window) {
                                this.select_conversation(false, window, cx);
                            }
                            if let Some(docs) = &this.documents {
                                docs.update(cx, |docs, cx| docs.select_terminal(cx));
                            }
                            this.focus_terminal_input(window, cx);
                            cx.notify();
                        })),
                    )
                    .when(conversation_available, |tabs| {
                        tabs.child(
                            tab(
                                "local-conversation-tab",
                                "Conversation",
                                showing_conversation && !showing_archive && !document_selected,
                                gpui_kit::assets::IconName::MessageSquare,
                                theme(),
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.select_conversation(true, window, cx);
                                },
                            )),
                        )
                    })
                    .child(
                        tab(
                            "local-document-tab",
                            if unread { "Document •" } else { "Document" },
                            document_selected,
                            gpui_kit::assets::IconName::FileText,
                            theme(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(docs) = &this.documents {
                                docs.update(cx, |docs, cx| docs.select_document(window, cx));
                            }
                            cx.notify();
                        })),
                    ),
            )
        });
        let session_layout = (layout_controls && showing_session_pane).then(|| {
            let maximized = docs
                .as_ref()
                .is_some_and(|docs| docs.read(cx).maximized() == Some(browser::Content::Terminal));
            browser::pane_layout_button("terminal-layout", maximized)
                .track_focus(&terminal_layout_focus)
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(docs) = &this.documents {
                        docs.update(cx, |docs, cx| {
                            docs.toggle_pane(browser::Content::Terminal, window, cx);
                        });
                    }
                    if this.showing_conversation(window) {
                        if let Some(focus) = &this.terminal_layout_focus {
                            focus.focus(window, cx);
                        }
                    } else {
                        this.focus_terminal_input(window, cx);
                    }
                    cx.notify();
                }))
        });
        let (header_layout, session_layout) = if session_mode.is_some() {
            (None, session_layout)
        } else {
            (session_layout, None)
        };
        let show_help = self.show_help;
        let filtered = self.attention_only;
        let sidebar_scrim = div()
            .id("sidebar-scrim")
            .absolute()
            .inset_0()
            .bg(gpui::rgba((112. * frame.progress) as u32))
            .on_click(cx.listener(|this, _, window, cx| {
                this.set_sidebar_open(false, window, cx);
            }));
        let sidebar_frame = |tree: gpui::Stateful<gpui::Div>| {
            let tree = tree
                .absolute()
                .top_0()
                .left(px(panel_width * (frame.progress - 1.)));
            if !overlay {
                return div()
                    .relative()
                    .overflow_hidden()
                    .w(px(panel_width))
                    .h_full()
                    .flex_none()
                    .child(tree)
                    .into_any_element();
            }
            gpui::deferred(
                div()
                    .id("workspace-sidebar-overlay")
                    .absolute()
                    .inset_0()
                    .when(self.platform.inset_workspace, |drawer| {
                        drawer.top(top).bottom(bottom).left(left).right(right)
                    })
                    .occlude()
                    .child(sidebar_scrim)
                    .child(tree),
            )
            .into_any_element()
        };
        div()
            .size_full()
            .child(gpui_kit::base::TextSelectionLayer)
            .when(self.platform.inset_workspace, |root| {
                root.pt(top).pb(bottom).pl(left).pr(right)
            })
            .flex()
            .relative()
            .bg(rgb(theme().bg))
            .text_color(rgb(theme().fg))
            .when_some(self.platform.font_family, |root, _| root.font_family(".SystemUIFont"))
            // Leave the PTY's plain Tab and Shift+Tab handling intact.
            .capture_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    if (this.session_menu.is_some() || this.notifications_can_go_back(window, cx) || this.schedules.active() || this.session_inbox.active()) && this.navigate_back(window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if overlay && !this.show_help && this.search.is_none() {
                        this.set_sidebar_open(false, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                crate::widgets::workspace_tab_navigation(event, window, cx, true);
            }))
            .on_key_down(|event, window, cx| {
                crate::widgets::workspace_tab_navigation(event, window, cx, false)
            })
            .on_mouse_up(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    if this.navigate_back(window, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                if this.document_split.mouse_move(event, pane_width) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.document_split.stop() {
                        cx.notify();
                    }
                }),
            )
            .when(drawer_visible, |root| root.child(sidebar_frame(
                tree.when(docs.is_some() || self.conversation.has_inbox(), |tree| {
                    tree.child(
                        Tabs::new("local-sidebar-tabs")
                            .track_focus(&sidebar_tabs_focus)
                            .flex()
                            .gap_2()
                            .pb_2()
                            .child(
                                tab("local-sessions-tab", "Sessions", showing_sessions && !showing_archive, IconName::Monitor, theme())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.drive_selected = false;
                                        this.select_sessions_surface();
                                        if let Some(focus) = &this.tree_focus { focus.focus(window, cx); }
                                        cx.notify();
                                    })),
                            )
                            .when(self.conversation.has_inbox(), |tabs| {
                                tabs.child(
                                    tab("local-threads-tab", "Chat", showing_threads || showing_archive, IconName::MessagesSquare, theme())
                                        .when_some(unread_threads, |tab, count| {
                                            tab.child(super::conversation::overview::unread_badge(count, true))
                                        })
                                        .tooltip(|_, cx| cx.new(|_| FullName("Threads · badge counts unread threads in loaded history".into())).into())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.drive_selected = false;
                                            this.select_threads(window, cx);
                                            this.restore_threads_focus();
                                        })),
                                )
                            })
                            .map(|mut tabs| {
                                for (tasks,id,label,icon) in [
                                    (true,"local-tasks-tab","Tasks",IconName::FileText),
                                    (false,"local-drive-tab","Drive",IconName::Database),
                                ] {
                                    if docs.is_none() || (tasks && task_tab.is_none()) { continue; }
                                    let selected = self.drive_selected && task_tab.unwrap_or(false)==tasks;
                                    tabs=tabs.child(tab(id,label,selected,icon,theme()).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.drive_selected = true;
                                            this.select_sessions_surface();
                                            this.close_sidebar_overlay(window, cx);
                                            if let Some(docs) = &this.documents {
                                                docs.update(cx, |docs, cx| {
                                                    docs.select_terminal(cx);
                                                    docs.select_task_surface(tasks);
                                                    docs.select_drive(window, cx);
                                                });
                                            }
                                            cx.notify();
                                        }),
                                    ));
                                }
                                tabs
                            }),
                    )
                })
                .when_some(drive_sidebar, |tree, drive| tree.child(drive))
                .when_some(overview_sidebar, |tree, overview| tree.child(overview))
                .when(showing_sessions, |tree| {
                    tree.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pb_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .gap_2()
                                    .items_center()
                                    .when(docs.is_none() || !self.catalog_state.peers.is_empty(), |label| {
                                        label.child(div().text_sm().child(if self.catalog_state.peers.is_empty() {
                                            "Sessions"
                                        } else {
                                            "Cluster"
                                        }))
                                    })
                                    .when(!self.catalog_state.peers.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(theme().subtle))
                                                .whitespace_nowrap()
                                                .child(format!("{connected}/{total} online")),
                                        )
                                    }),
                            )
                            .child(
                                browser::icon_button(
                                    "refresh",
                                    gpui_kit::assets::IconName::RefreshCw,
                                    "Refresh sessions",
                                )
                                    .track_focus(&refresh_focus)
                                    .on_click(cx.listener(|this, event, window, cx| {
                                        this.refresh();
                                        this.refresh_nodes();
                                        if !matches!(event, gpui::ClickEvent::Keyboard(_)) {
                                            if let Some(focus) = &this.tree_focus {
                                                focus.focus(window, cx);
                                            }
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(self.platform.sidebar_toolbar, |sidebar| sidebar.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .pb_2()
                            .child(
                                browser::icon_button("tree-find", IconName::Search, "Find a session")
                                    .when(self.search.is_some(), |button| button.bg(rgb(theme().selected)))
                                    .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        if this.search.is_some() {
                                            this.search = None;
                                        } else {
                                            this.focus_search(window, cx);
                                        }
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                browser::icon_button("tree-theme", IconName::SunMoon, crate::theme::preference().label())
                                    .on_click(|_, _, cx| {
                                        crate::theme::cycle();
                                        crate::widgets::sync_input_palette(cx);
                                        cx.refresh_windows();
                                    }),
                            )
                            .child(
                                sidebar_toggle("tree-filter", IconName::CircleAlert, "Attention filter", filtered)
                                    .track_focus(&attention_focus)
                                    .on_change({
                                        let activate = cx.listener(|this, pressed: &bool, window, cx| {
                                            this.set_attention(*pressed);
                                            if let Some(focus) = &this.tree_focus {
                                                focus.focus(window, cx);
                                            }
                                            cx.notify();
                                        });
                                        move |pressed, _, window, cx| activate(&pressed, window, cx)
                                    }),
                            )
                            .child(
                                sidebar_toggle("tree-help", IconName::Keyboard, "Keyboard shortcuts", show_help)
                                    .track_focus(&keys_focus)
                                    .on_change({
                                        let activate = cx.listener(|this, pressed: &bool, window, cx| {
                                            this.show_help = *pressed;
                                            if let Some(focus) = &this.tree_focus {
                                                focus.focus(window, cx);
                                            }
                                            cx.notify();
                                        });
                                        move |pressed, _, window, cx| activate(&pressed, window, cx)
                                    }),
                            ),
                    ))
                    .when_some(self.search.as_ref(), |d, query| {
                        d.child(
                            div()
                                .id("tree-query")
                                .debug_selector(|| "tree-query".into())
                                .pb_2()
                                .text_sm()
                                .text_color(rgb(theme().info))
                                .child(if query.is_empty() {
                                    "Type a node or session name…".into()
                                } else {
                                    format!("Find: {query}")
                                }),
                        )
                    })
                    .when(self.helper_changed, |d| {
                        d.child(
                            div()
                                .id("helper-changed")
                                .debug_selector(|| "helper-changed".into())
                                .child(STALE_HELPER),
                        )
                    })
                    .when(self.catalog_state.nodes_loading || self.catalog_state.nodes_error, |d| {
                        d.child(div().text_xs().pb_1().child(if self.catalog_state.nodes_loading {
                            "Loading nodes…"
                        } else {
                            "Node list may be stale"
                        }))
                    })
                    .when(show_help, |d| {
                        d.child(
                            div()
                                .id("tree-shortcuts")
                                .debug_selector(|| "tree-shortcuts".into())
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .text_sm()
                                .text_color(rgb(theme().muted))
                                .children(
                                    [
                                        "↑ ↓   Move",
                                        "← →   Fold / unfold",
                                        "Enter   Compose line / Fold node",
                                        "K   Direct input",
                                        "Ctrl+\\   Detach",
                                        "Esc   Close line input, search, or help",
                                        "/   Find",
                                        "!   Attention",
                                        "?   Keys",
                                    ]
                                    .map(|text| div().py_1().child(text)),
                                ),
                        )
                    })
                    .when(!show_help, |d| d.child(self.render_session_list(cx)))
                }),
            )))
            .when(docked || self.resize_start.is_some(), |root| {
                root.child(Self::capture_sidebar_resize(width, cx))
            })
            .when(docked, |root| {
                root.child(
                    div()
                        .id("sidebar-divider")
                        .debug_selector(|| "sidebar-divider".into())
                        .w(px(sidebar_divider))
                        .flex_none()
                        .h_full()
                        .bg(rgb(theme().divider))
                        .when(touch_dividers, |divider| divider.relative().child(
                            div().absolute().left(px((sidebar_divider - 2.) / 2.)).top(px(0.)).bottom(px(0.)).w(px(2.)).bg(rgb(theme().handle))
                        ))
                        .cursor(gpui::CursorStyle::ResizeLeftRight)
                        .when(touch_dividers, |divider| {
                            let view = cx.weak_entity();
                            divider.child(crate::workspace::layout::touch_handle(move |bounds, event, cx| {
                                use crate::workspace::layout::{touch_phase, DividerTouch};
                                let _ = view.update(cx, |this, cx| {
                                    if let DividerTouch::Moved(dx) = touch_phase(&mut this.sidebar_touch_resize, event, bounds) {
                                        this.sidebar_width = (this.sidebar_width + dx).clamp(208., (width - 385.).max(208.));
                                        cx.notify();
                                    }
                                });
                            }))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                this.resize_start = Some((f32::from(event.position.x), sidebar));
                                cx.notify();
                            }),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(div().flex().items_center().flex_none()
                        .min_h(px(42.)).px_3()
                        .when(!overlay, |bar| bar.child(self.sidebar_button(drawer_open, false, cx)))
                        .when(!showing_secondary, |bar| bar.children(content_tabs)
                            .when_some(header_layout, |bar, layout| bar.child(div().ml_auto().child(layout))))
                        .when_some(self.notification_back_button(cx), |bar, button| bar.child(button))
                        .when_some(self.notification_button(cx), |bar, button| {
                            bar.child(div().ml_auto().child(button))
                        }))
                    .children(self.session_inbox_panel(cx))
                    .when(!showing_inbox, |content| content
                    .when(document_selected && !split && !showing_secondary, |body| {
                        let destination = if self.drive_selected {
                            "‹ Drive"
                        } else if self.thread_back_label().is_some() {
                            "‹ Thread"
                        } else if showing_conversation {
                            "‹ Conversation"
                        } else {
                            "‹ Terminal"
                        };
                        body.child(
                            action_button("workspace-document-back", destination, false)
                                .self_start()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.navigate_back(window, cx);
                                })),
                        )
                    })
                    .when_some(self.ssh_startup_failure.as_ref(), |d, (destination, failure)| {
                        d.child(
                            div()
                                .id("ssh-startup-error")
                                .debug_selector(|| "ssh-startup-error".into())
                                .px_4()
                                .py_3()
                                .text_color(rgb(theme().warning))
                                .child(format!("Could not connect to {}. {failure}", display_label(destination)))
                        )
                    })
                    .children(self.schedule_panel(cx))
                    .when_some(node_panel, |d, panel| d.child(panel))
                    .when_some(drive_main, |d, drive| {
                        d.child(div().flex().flex_col().flex_1().min_h_0().px_3().pb_3()
                            .child(div().pb_2().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child("Drive"))
                            .child(drive))
                    })
                    .when_some(overview_main, |d, overview| d.child(overview))
                    .when(docked && showing_threads && !overview_thread && !document_selected, |d| {
                        d.child(div().px_4().text_sm().text_color(rgb(theme().muted)).child("Select a thread"))
                    })
                    .when(docked && self.drive_selected && !document_selected, |d| {
                        d.child(div().px_4().text_sm().text_color(rgb(theme().muted)).child("Select a file in Drive"))
                    })
                    .when(showing_session_pane || has_visible_document, |body| body.child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .when(stacked, |d| d.flex_col())
                            .when(showing_session_pane, |d| {
                                d.child(
                                    div()
                                        .id("session-pane")
                                        .debug_selector(|| "session-pane".into())
                                        .when(stacked, |pane| pane.h(gpui::relative(f32::from(composition.unwrap().1)/100.)).flex_none())
                                        .when(split && !stacked, |pane| pane.w(px(terminal_width)).flex_none())
                                        .when(!split, |pane| pane.flex_1())
                                        .min_w_0()
                                        .min_h_0()
                                        .flex()
                                        .flex_col()
                                        .p_4()
                                        .when_some(session_mode, |pane, focus| {
                                            pane.child(
                                                div()
                                                    .id("session-mode-toolbar")
                                                    .debug_selector(|| "session-mode-toolbar".into())
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .pb_2()
                                                    .child(
                                                        Tabs::new("session-mode")
                                                            .track_focus(&focus)
                                                            .flex()
                                                            .w(px(280.))
                                                            .min_w_0()
                                                            .gap(px(2.))
                                                            .p_1()
                                                            .rounded_md()
                                                            .bg(rgb(theme().input))
                                                            .child(
                                                                tab("session-mode-terminal", "Terminal", !showing_conversation,
                                                                    gpui_kit::assets::IconName::Terminal, theme())
                                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                                        this.select_conversation(false, window, cx);
                                                                    })),
                                                            )
                                                            .child(
                                                                tab("session-mode-conversation", "Conversation", showing_conversation,
                                                                    gpui_kit::assets::IconName::MessageSquare, theme())
                                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                                        this.select_conversation(true, window, cx);
                                                                    })),
                                                            ),
                                                    )
                                                    .children(session_layout),
                                            )
                                        })
                                        .when(showing_conversation, |pane| {
                                            let thread = self.active_thread_subject();
                                            let heading = div().flex().items_start().justify_between().gap_2().py_1()
                                                .child(div().flex().flex_col().min_w_0()
                                                    .child(div().text_xl().font_weight(gpui::FontWeight::SEMIBOLD).truncate()
                                                        .child(thread.clone().unwrap_or_else(|| if showing_archive { "Archive".into() } else if overview_thread && self.conversation.chat_draft_open() { "New conversation".into() } else if overview_thread { "Thread".into() } else { title.clone() })))
                                                    .when(thread.is_some() && !overview_thread, |labels| labels.child(div().text_xs().text_color(rgb(theme().muted)).truncate().child(title.clone()))))
                                                .when(overview_thread, |header| header.child(self.thread_session_action(cx)))
                                                .when(!overview_thread && !showing_archive && thread.is_none(), |header| {
                                                    header.children(self.selected_session_schedule_action(terminal_width < 480., cx))
                                                })
                                                .when(showing_archive && thread.is_none(), |header| header.child(
                                                    action_button("archive-back", "‹ Chat", false)
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.navigate_back(window, cx);
                                                        })),
                                                ));
                                            pane.child(self.conversation_pane(heading, terminal_width, window, cx))
                                        })
                                        .when(!showing_conversation, |pane| {
                                            pane.child(
                                            div()
                                                .flex()
                                                .items_start()
                                                .gap_2()
                                                .pb_1()
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .flex_wrap()
                                                        .gap_x_3()
                                                        .gap_y_1()
                                                        .child(
                                                            div()
                                                                .id("preview-title")
                                                                .debug_selector(|| "preview-title".into())
                                                                .max_w_full()
                                                                .truncate()
                                                                .text_lg()
                                                                .child(title),
                                                        )
                                                        .when_some(detail, |d, detail| {
                                                            d.child(
                                                                div().max_w_full().truncate().text_sm()
                                                                    .text_color(rgb(theme().muted))
                                                                    .child(detail),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .id("preview-status")
                                                                .debug_selector(|| "preview-status".into())
                                                                .max_w_full()
                                                                .text_sm()
                                                                .text_color(rgb(if self.preview_failed
                                                                    || self.preview_failure.is_some()
                                                                    || (!current && self.preview_received.is_some())
                                                                {
                                                                    theme().warning
                                                                } else {
                                                                    theme().muted
                                                                }))
                                                                .child(snapshot),
                                                        )
                                                        .when_some(self.live_notice, |d, notice| {
                                                            d.child(
                                                                div()
                                                                    .id("preview-notice")
                                                                    .debug_selector(|| "preview-notice".into())
                                                                    .max_w_full()
                                                                    .text_xs()
                                                                    .text_color(rgb(theme().info))
                                                                    .child(notice),
                                                            )
                                                        }),
                                                )
                                                .children(self.selected_session_schedule_action(terminal_width < 480., cx))
                                                .when(live, |d| {
                                                    d.child(
                                                        action_button("detach-session", "Detach", true)
                                                            .flex_none()
                                                            .track_focus(&session_action_focus)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.detach();
                                                                    if let Some(focus) =
                                                                        &this.tree_focus
                                                                    {
                                                                        focus.focus(window, cx);
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                })
                                                .when(!live && current, |d| {
                                                    d.child(
                                                        action_button("attach-session", "Compose", true)
                                                            .flex_none()
                                                            .track_focus(&session_action_focus)
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.open_session_composer(window, cx);
                                                                },
                                                            )),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .id("preview")
                                                .debug_selector(|| "preview".into())
                                                .flex_1()
                                                .min_h_0()
                                                .flex()
                                                .flex_col()
                                                .border_t_1()
                                                .border_color(rgb(if live {
                                                    theme().accent
                                                } else {
                                                    theme().divider
                                                }))
                                                .track_focus(&input_focus)
                                                .on_key_down(cx.listener(Self::live_key))
                                                .on_scroll(cx.listener(
                                                    |this, event, _, cx| {
                                                        this.scroll_terminal(event, cx)
                                                    },
                                                ))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_h_0()
                                                        .relative()
                                                        .overflow_hidden()
                                                        .child(crate::terminal::view::measure(
                                                            self.viewport.clone(),
                                                        ))
                                                        .child({
                                                            let bounds = self.terminal_bounds.clone();
                                                            gpui::canvas(
                                                                move |area, _, _| bounds.set(Some(area)),
                                                                |_, _, _, _| {},
                                                            )
                                                            .absolute()
                                                            .size_full()
                                                        })
                                                        .child(
                                                            div()
                                                                .id("terminal-cells")
                                                                .track_scroll(&self.terminal_cells_scroll)
                                                                .on_mouse_down(MouseButton::Left, cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.focus_terminal_input(window, cx);
                                                                    },
                                                                ))
                                                                .size_full()
                                                                .overflow_scroll()
                                                                .when_some(
                                                                    self.preview.as_ref(),
                                                                    |d, screen| {
                                                                        d.child(self.terminal.viewport
                                                                            .display(screen, self.viewport.get())
                                                                            .view(
                                                                                &self.terminal_selection,
                                                                                open_terminal_link.clone(),
                                                                            ))
                                                                    },
                                                                ),
                                                        ),
                                                )
                                                .when_some(self.line_input.as_ref(), |d, editor| {
                                                    d.child(composer::view(
                                                        editor,
                                                        #[cfg(target_os = "ios")]
                                                        &self.dictation,
                                                        cx,
                                                    ))
                                                }),
                                        )
                                        }),
                                )
                            })
                            .when(split && !stacked, |d| {
                                let divider = self.document_split.divider().when(touch_dividers, |divider| {
                                    let view = cx.weak_entity();
                                    divider.child(crate::workspace::layout::touch_handle(move |bounds, event, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            if this.document_split.touch_move(event, bounds, pane_width) {
                                                cx.notify();
                                            }
                                        });
                                    }))
                                });
                                d.child(divider.on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                        this.document_split.start_at(f32::from(event.position.x), terminal_width);
                                        if let Some(docs) = &this.documents {
                                            docs.update(cx, |docs, cx| docs.hide_native_document(cx));
                                        }
                                        cx.notify();
                                    }),
                                ))
                            })
                            .when_some(document, |d, doc| d.child(doc)),
                    ))),
            )
            .when(notifications_docked, |root| root.children(self.notification_center(cx)))
            .when(edge_swipe, |root| {
                root.child(gpui::deferred(
                    div()
                        .id("workspace-sidebar-activation-edge")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(px(24.))
                        .on_back_gesture(cx.listener(move |this, event, window, cx| {
                            this.sidebar_edge_swipe(event, panel_width, window, cx);
                        })),
                ))
            })
            .when_some(self.session_menu.clone().filter(|(_, target)| self.session_menu_available(target)), |root, (position, target)| {
                let stop_target = target.clone();
                let inbox_target = target.clone();
                root.child(gpui::deferred(gpui::anchored().position(position).snap_to_window().child(
                    div()
                        .id("session-context-menu")
                        .debug_selector(|| "session-context-menu".into())
                        .occlude()
                        .p_1()
                        .bg(rgb(theme().surface))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .rounded_md()
                        .on_mouse_down_out(cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                            if event.button == MouseButton::Left {
                                this.session_menu = None;
                                cx.notify();
                            }
                        }))
                        .when(self.can_open_session_inbox(&inbox_target), |menu| menu
                            .child(action_button("session-menu-open-inbox", "Open Inbox", false)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.session_menu = None;
                                    this.open_session_inbox(inbox_target.clone(), window, cx);
                                }))))
                        .when(self.can_stop_agent(&stop_target), |menu| menu
                            .child(action_button("session-menu-stop-agent", "Stop Agent…", false)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.session_menu = None;
                                    this.confirm_stop_agent(stop_target.clone(), window, cx);
                                    cx.notify();
                                }))))
                        .when(self.can_force_close(&target), |menu| menu
                            .child(action_button("session-menu-force-close", "Force Close…", false)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.session_menu = None;
                                    this.confirm_force_close(target.clone(), window, cx);
                                    cx.notify();
                                })))),
                )))
            })
            .when_some(self.membership.menu.clone(), |root, (position, member)| {
                root.child(self.render_membership_menu(position, member, cx))
            })
            .when_some(self.render_alias_editor(cx), |root, dialog| root.child(dialog))
            .when_some(self.workspace_notice.as_ref(), |root, notice| {
                root.child(div().absolute().bottom_2().left_2().px_2().py_1()
                    .bg(rgb(theme().surface)).text_sm().child(notice.clone()))
            })
            .when_some(drive_status, |root, status| root.child(status))
            .when(notifications_overlay, |root| {
                root.child(gpui::deferred(
                    div()
                        .id("workspace-notification-overlay")
                        .debug_selector(|| "workspace-notification-overlay".into())
                        .absolute()
                        .inset_0()
                        .when(self.platform.inset_workspace, |drawer| {
                            drawer.top(top).bottom(bottom).left(left).right(right)
                        })
                        .flex()
                        .justify_end()
                        .children(self.notification_center(cx)),
                ))
            })
    }
}

fn tab(
    id: &'static str,
    text: &'static str,
    active: bool,
    icon: gpui_kit::assets::IconName,
    palette: &'static Theme,
) -> Tab {
    Tab::new(id)
        .debug_selector(move || id.into())
        .selected(active)
        .styles(move |style| style.selected(|style| style.bg(rgb(palette.selected))))
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_sm()
        .text_xs()
        .bg(rgb(palette.surface))
        .text_color(rgb(palette.fg))
        .cursor_pointer()
        .hover(move |d| d.bg(rgb(palette.control_hover)))
        .focus_visible(move |d| {
            d.bg(rgb(palette.control_hover))
                .text_color(rgb(palette.on_control))
        })
        .child(icon)
        .child(text)
}

pub(super) fn action_button(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    emphasized: bool,
) -> Button {
    action_control(id, emphasized).child(text.into())
}

pub(super) fn action_control(id: impl Into<SharedString>, emphasized: bool) -> Button {
    let id = id.into();
    Button::new(id.clone())
        .debug_selector(move || id.to_string())
        .flex_none()
        .px_2()
        .py_1()
        .rounded_sm()
        .text_xs()
        .line_height(gpui::TextStyle::default().line_height)
        .bg(rgb(if emphasized {
            theme().selected
        } else {
            theme().surface
        }))
        .text_color(rgb(theme().fg))
        .cursor_pointer()
        .hover(|d| d.bg(rgb(theme().control_hover)))
        .focus_visible(|d| {
            d.bg(rgb(theme().control_hover))
                .text_color(rgb(theme().on_control))
        })
}

fn sidebar_toggle(id: &'static str, icon: IconName, label: &'static str, pressed: bool) -> Toggle {
    Toggle::new(id)
        .debug_selector(move || id.into())
        .accessibility_label(label)
        .tooltip(move |_, cx| cx.new(|_| FullName(label.into())).into())
        .pressed(pressed)
        .styles(|styles| styles.pressed(|style| style.bg(rgb(theme().selected))))
        .flex_none()
        .px_2()
        .py_1()
        .rounded_sm()
        .text_xs()
        .line_height(gpui::TextStyle::default().line_height)
        .bg(rgb(theme().surface))
        .text_color(rgb(theme().fg))
        .cursor_pointer()
        .hover(|d| d.bg(rgb(theme().control_hover)))
        .focus_visible(|d| {
            d.bg(rgb(theme().control_hover))
                .text_color(rgb(theme().on_control))
        })
        .child(icon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::session::session_rows;
    use remuda_core::session::registry::TeamLeader;

    #[test]
    fn snapshot_label_prioritizes_cached_screens_over_empty_states() {
        let mut gui = LocalGui::new();
        assert_eq!(
            gui.snapshot_label(false, false, true),
            "Select a session in the tree"
        );
        gui.preview_failed = true;
        assert_eq!(gui.snapshot_label(false, false, true), "Screen unavailable");
        gui.preview_received = Some(std::time::Instant::now());
        assert!(gui
            .snapshot_label(false, true, true)
            .starts_with("Last known screen · "));
        gui.preview_failed = false;
        assert!(gui
            .snapshot_label(false, true, false)
            .starts_with("Read-only snapshot · "));
        assert!(gui
            .snapshot_label(true, false, false)
            .starts_with("Screen · "));
    }

    struct MeterLayout;

    impl Render for MeterLayout {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let compact = window.viewport_size().width < px(360.);
            let disk = remuda_core::protocol::ResourceUsage {
                used_bytes: (362.8 * 1_073_741_824.) as u64,
                total_bytes: (460.4 * 1_073_741_824.) as u64,
            };
            div()
                .size_full()
                .font_family("Menlo")
                .child(render_node_metric(
                    remuda_client_core::node_status::Metric {
                        label: "CPU",
                        percent: Some(15),
                        capacity: None,
                    },
                    false,
                    compact,
                ))
                .child(render_node_metric(
                    remuda_client_core::node_status::Metric {
                        label: "System disk",
                        percent: Some(79),
                        capacity: Some(disk),
                    },
                    false,
                    compact,
                ))
        }
    }

    #[gpui::test]
    fn capacity_value_stays_on_one_line_at_narrow_and_wide_widths(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| MeterLayout);
        for width in [260., 320., 420., 720.] {
            cx.simulate_resize(gpui::size(px(width), px(300.)));
            let cpu = cx.debug_bounds("node-metric-value-CPU").unwrap();
            let disk = cx.debug_bounds("node-metric-value-System disk").unwrap();
            assert_eq!(disk.size.height, cpu.size.height, "viewport {width}");
            assert!(disk.right() <= px(width), "viewport {width}: {disk:?}");
        }
    }

    #[test]
    fn team_rows_follow_exact_leaders_with_nested_members_and_no_cycle_loss() {
        let row = |name: &str, leader: Option<(&str, &str)>| Session {
            recovery_id: None,
            name: name.into(),
            instance_id: Some(name.into()),
            alive: true,
            unavailable: false,
            mouse_tracking: false,
            decoration: None,
            remote_leader: None,
            leader: leader.map(|(name, instance)| TeamLeader {
                name: name.into(),
                instance_id: instance.into(),
            }),
        };
        let rows = [
            row("grandchild", Some(("member", "member"))),
            row("stale", Some(("lead", "old-instance"))),
            row("member", Some(("lead", "lead"))),
            row("other-member", Some(("lead", "lead"))),
            row("lead", None),
            row("cycle-a", Some(("cycle-b", "cycle-b"))),
            row("cycle-b", Some(("cycle-a", "cycle-a"))),
        ];
        assert_eq!(
            team_order(&rows),
            vec![(1, 0), (4, 0), (2, 1), (0, 2), (3, 1), (5, 0), (6, 0)]
        );
    }

    #[test]
    fn worker_preserves_peer_team_relations_without_affecting_other_nodes() {
        let peer_row = |name: &str, instance: &str, team: serde_json::Value| {
            serde_json::from_value(serde_json::json!({
                "name": name, "instance_id": instance, "alive": true,
                "idle": {"secs": 0, "nanos": 0},
                "size": {"cols": 80, "rows": 24}, "attached": false, "team": team
            }))
            .unwrap()
        };
        let member = peer_row(
            "member",
            "member-instance",
            serde_json::json!({"depth": 1, "leader": {
                "name": "lead", "instance_id": "lead-instance"
            }, "remote_leader": {
                "node_fingerprint": "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "name": "elsewhere", "instance_id": "other-instance"
            }}),
        );
        let leader = peer_row("lead", "lead-instance", serde_json::Value::Null);
        let sessions = session_rows(vec![member, leader], None);
        let payload = serde_json::to_vec(&sessions).unwrap();
        let decoded: Vec<Session> = serde_json::from_slice(&payload).unwrap();
        assert_eq!(team_order(&decoded), vec![(1, 0), (0, 1)]);
        assert_eq!(team_order(&decoded[..1]), vec![(0, 0)]);
        assert_eq!(
            decoded[0].remote_leader.as_ref().unwrap().leader.name,
            "elsewhere"
        );
    }
}
