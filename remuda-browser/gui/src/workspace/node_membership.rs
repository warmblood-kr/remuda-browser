//! Editing membership from a workspace attached to its local cluster node.

use super::{session_tree::display_label, LocalGui};
use crate::{theme::theme, widgets::editing};
use gpui::{div, prelude::*, px, rgb, rgba, Context, Entity, MouseButton, Pixels, Point, Window};
use gpui_kit::base::input::InputState;
use std::io;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Member {
    cluster: String,
    fingerprint: String,
    label: String,
}

impl Member {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn snapshot(&self) -> io::Result<remuda::cluster::membership::nodes::ClusterSnapshot> {
        use remuda::cluster::membership::{nodes, registry::NodeState};
        nodes::snapshot()?
            .filter(|snapshot| {
                snapshot.identity.node_fp == self.cluster
                    && snapshot.entries().iter().any(|entry| {
                        entry.node_fp == self.fingerprint && entry.state == NodeState::Admitted
                    })
            })
            .ok_or_else(|| io::Error::other("This node is no longer a current cluster member"))
    }

    fn is_local(&self) -> bool {
        self.cluster == self.fingerprint
    }
}

pub(super) trait MemberAdministration: Send + Sync {
    fn alias(&self, member: &Member) -> io::Result<String>;
    fn set_alias(&self, member: &Member, alias: &str) -> io::Result<bool>;
    fn revoke(&self, member: &Member) -> io::Result<bool>;
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
pub(super) struct NativeMembership;

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
impl MemberAdministration for NativeMembership {
    fn alias(&self, member: &Member) -> io::Result<String> {
        Ok(member
            .snapshot()?
            .aliases
            .get(&member.fingerprint)
            .cloned()
            .unwrap_or_default())
    }

    fn set_alias(&self, member: &Member, alias: &str) -> io::Result<bool> {
        member.snapshot()?;
        let alias = (!alias.is_empty()).then_some(alias);
        remuda::cluster::configuration::set_node_alias(&member.fingerprint, alias)
            .map(pushes_pending)
    }

    fn revoke(&self, member: &Member) -> io::Result<bool> {
        member.snapshot()?;
        match remuda::cluster::revoke_local(&member.fingerprint)? {
            remuda::cluster::RevokeOutcome::Revoked => Ok(pushes_pending(
                remuda::cluster::push_now_with_revoked_target(&member.fingerprint),
            )),
            remuda::cluster::RevokeOutcome::AlreadyRevoked => Ok(false),
        }
    }
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
fn pushes_pending(results: Vec<remuda::cluster::PeerPushResult>) -> bool {
    let pending = results.iter().any(|peer| !peer.reached);
    if pending {
        remuda::cluster::registry_changed();
    }
    pending
}

#[derive(Default)]
pub(super) struct MembershipView {
    pub(super) menu: Option<(Point<Pixels>, Member)>,
    alias: Option<AliasEditor>,
}

struct AliasEditor {
    member: Member,
    input: Entity<InputState>,
    loading: bool,
    saving: bool,
    error: Option<String>,
}

impl LocalGui {
    pub(super) fn membership_target(&self, peer: Option<&str>, label: &str) -> Option<Member> {
        self.node_operations.as_ref()?.membership()?;
        let cluster = self.catalog_state.primary_fingerprint.as_ref()?;
        if self.catalog_state.nodes_error || self.catalog_state.nodes_loading {
            return None;
        }
        let fingerprint = match peer {
            Some(peer) if self.peer_current(peer) => peer.to_owned(),
            Some(_) => return None,
            None => cluster.clone(),
        };
        Some(Member {
            cluster: cluster.clone(),
            fingerprint,
            label: label.into(),
        })
    }

    fn member_is_current(&self, member: &Member) -> bool {
        self.catalog_state.primary_fingerprint.as_deref() == Some(member.cluster.as_str())
            && (member.is_local() || self.peer_current(&member.fingerprint))
    }

    pub(super) fn show_membership_menu(
        &mut self,
        member: Member,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.session_menu = None;
        self.membership.menu = Some((position, member));
        cx.notify();
    }

    fn edit_node_alias(&mut self, member: Member, window: &mut Window, cx: &mut Context<Self>) {
        self.membership.menu = None;
        let Some(operations) = self.node_operations.clone() else {
            return;
        };
        if !self.member_is_current(&member) {
            self.workspace_notice = Some("This node is no longer a current cluster member".into());
            cx.notify();
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Node alias"));
        self.membership.alias = Some(AliasEditor {
            member: member.clone(),
            input: input.clone(),
            loading: true,
            saving: false,
            error: None,
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    operations
                        .membership()
                        .ok_or_else(|| {
                            io::Error::other("Cluster management requires a local node")
                        })?
                        .alias(&member)
                })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                let Some(editor) = this
                    .membership
                    .alias
                    .as_mut()
                    .filter(|editor| editor.input == input)
                else {
                    return;
                };
                editor.loading = false;
                match result {
                    Ok(alias) => input.update(cx, |state, cx| {
                        state.set_value(alias, window, cx);
                        state.focus(window, cx);
                    }),
                    Err(error) => editor.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_node_alias(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .membership
            .alias
            .as_mut()
            .filter(|editor| !editor.saving && !editor.loading)
        else {
            return;
        };
        let Some(operations) = self.node_operations.clone() else {
            return;
        };
        let member = editor.member.clone();
        let input = editor.input.clone();
        let alias = input.read(cx).value().trim().to_owned();
        editor.saving = true;
        editor.error = None;
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    operations
                        .membership()
                        .ok_or_else(|| {
                            io::Error::other("Cluster management requires a local node")
                        })?
                        .set_alias(&member, &alias)
                })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                let Some(editor) = this
                    .membership
                    .alias
                    .as_mut()
                    .filter(|editor| editor.input == input)
                else {
                    return;
                };
                match result {
                    Ok(pending) => {
                        editor.saving = false;
                        this.close_alias_editor(window, cx);
                        this.workspace_notice = Some(status("Node alias saved", pending));
                        this.refresh_nodes();
                    }
                    Err(error) => {
                        editor.saving = false;
                        editor.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_node_revoke(&mut self, member: Member, window: &mut Window, cx: &mut Context<Self>) {
        self.membership.menu = None;
        let Some(operations) = self.node_operations.clone() else {
            return;
        };
        let message = format!("Remove {} from the cluster?", display_label(&member.label));
        let detail = format!(
            "This node will lose cluster access and will need a new invitation to rejoin.\n{}",
            member.fingerprint
        );
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            &message,
            Some(&detail),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok("Remove Node"),
            ],
            cx,
        );
        cx.spawn(async move |view, cx| {
            if confirmation.await.ok() != Some(1) {
                return;
            }
            let removed = member.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    operations
                        .membership()
                        .ok_or_else(|| {
                            io::Error::other("Cluster management requires a local node")
                        })?
                        .revoke(&member)
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.workspace_notice = Some(match result {
                    Ok(pending) => {
                        this.remove_revoked_member(&removed);
                        status("Node removed", pending)
                    }
                    Err(error) => error.to_string(),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove_revoked_member(&mut self, member: &Member) {
        if self.catalog_state.primary_fingerprint.as_deref() != Some(member.cluster.as_str()) {
            return;
        }
        let fingerprint = &member.fingerprint;
        self.catalog_state
            .peers
            .iter_mut()
            .filter(|peer| &peer.fingerprint == fingerprint)
            .for_each(|peer| peer.admitted = false);
        self.catalog_state.remote_sessions.remove(fingerprint);
        self.expanded_peers.remove(fingerprint);
        if self
            .selection
            .as_ref()
            .and_then(|selection| selection.peer.as_ref())
            == Some(fingerprint)
        {
            self.clear_preview();
        }
        self.reconcile_focused_peer();
        self.refresh_nodes();
    }

    pub(super) fn render_membership_menu(
        &self,
        position: Point<Pixels>,
        member: Member,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        use super::session_tree::action_button;
        let edit_target = member.clone();
        gpui::deferred(
            gpui::anchored().position(position).child(
                div()
                    .id("node-context-menu")
                    .debug_selector(|| "node-context-menu".into())
                    .flex()
                    .flex_col()
                    .p_1()
                    .rounded_md()
                    .bg(rgb(theme().surface))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .on_mouse_down_out(cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                        if event.button == MouseButton::Left {
                            this.membership.menu = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        action_button("node-menu-edit-alias", "Edit Alias…", false).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.edit_node_alias(edit_target.clone(), window, cx)
                            }),
                        ),
                    )
                    .when(!member.is_local(), |menu| {
                        menu.child(
                            action_button("node-menu-remove", "Remove from Cluster…", false)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_node_revoke(member.clone(), window, cx)
                                })),
                        )
                    }),
            ),
        )
    }

    pub(super) fn render_alias_editor(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        use super::session_tree::action_button;
        let editor = self.membership.alias.as_ref()?;
        let busy = editor.loading || editor.saving;
        let close = cx.listener(|this, _, window, cx| this.close_alias_editor(window, cx));
        Some(gpui::deferred(
            div()
                .id("node-alias-dialog")
                .debug_selector(|| "node-alias-dialog".into())
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x00000066))
                .flex()
                .items_center()
                .justify_center()
                .on_key_down(cx.listener(|this, key: &gpui::KeyDownEvent, window, cx| {
                    match key.keystroke.key.as_str() {
                        "escape" => this.close_alias_editor(window, cx),
                        "enter" => this.save_node_alias(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .w(px(390.))
                        .max_w_full()
                        .rounded_lg()
                        .p_4()
                        .gap_3()
                        .flex()
                        .flex_col()
                        .bg(rgb(theme().surface))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .child(format!(
                            "Edit alias for {}",
                            display_label(&editor.member.label)
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(theme().muted))
                                .child("Leave empty to clear the alias."),
                        )
                        .when_else(
                            editor.loading,
                            |dialog| dialog.child("Loading alias…"),
                            |dialog| dialog.child(editing::text_field(&editor.input, false)),
                        )
                        .when_some(editor.error.clone(), |dialog, error| {
                            dialog
                                .child(div().text_sm().text_color(rgb(theme().danger)).child(error))
                        })
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .justify_end()
                                .child(
                                    action_button("node-alias-cancel", "Cancel", false)
                                        .on_click(close),
                                )
                                .when(!busy, |buttons| {
                                    buttons.child(
                                        action_button("node-alias-save", "Save", true).on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.save_node_alias(window, cx)
                                            }),
                                        ),
                                    )
                                })
                                .when(editor.saving, |buttons| buttons.child("Saving…")),
                        ),
                ),
        ))
    }

    fn close_alias_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .membership
            .alias
            .as_ref()
            .is_some_and(|editor| editor.saving)
        {
            return;
        }
        self.membership.alias = None;
        if let Some(focus) = &self.tree_focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }
}

fn status(done: &str, pending: bool) -> String {
    if pending {
        format!("{done} locally · some peers have yet to sync")
    } else {
        done.into()
    }
}

#[cfg(test)]
#[gpui::test]
fn node_membership_edits_by_fingerprint_and_confirms_revocation(cx: &mut gpui::TestAppContext) {
    use super::{
        catalog::DisconnectedCatalog,
        node_operations::{NodeOperations, NodeTarget},
    };
    use remuda_client_core::ssh_wire::WorkspacePeerInfo;
    use remuda_core::protocol::{NodeMetrics, Response};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct LocalOperations(Mutex<Vec<(String, String)>>);

    impl MemberAdministration for LocalOperations {
        fn alias(&self, _: &Member) -> io::Result<String> {
            Ok("original".into())
        }
        fn set_alias(&self, member: &Member, name: &str) -> io::Result<bool> {
            self.0
                .lock()
                .unwrap()
                .push((member.fingerprint.clone(), name.into()));
            Ok(false)
        }
        fn revoke(&self, member: &Member) -> io::Result<bool> {
            self.0
                .lock()
                .unwrap()
                .push((member.fingerprint.clone(), "revoke".into()));
            Ok(false)
        }
    }

    impl NodeOperations for LocalOperations {
        fn membership(&self) -> Option<&dyn MemberAdministration> {
            Some(self)
        }
        fn can_force_close(&self, _: &NodeTarget) -> bool {
            false
        }
        fn status(&self, _: NodeTarget) -> io::Result<Option<NodeMetrics>> {
            Ok(None)
        }
        fn force_close(&self, _: NodeTarget, _: String, _: String) -> io::Result<Response> {
            unreachable!()
        }
    }

    let operations = Arc::new(LocalOperations::default());
    let backend = operations.clone();
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.catalog = Box::new(DisconnectedCatalog);
        gui.node_operations = Some(backend);
        gui.catalog_state.primary_fingerprint = Some("self-key".into());
        gui.catalog_state.primary_alias = Some("Local alias".into());
        gui.catalog_state.peers = vec![
            WorkspacePeerInfo {
                fingerprint: "peer-key".into(),
                label: "Same label".into(),
                admitted: true,
            },
            WorkspacePeerInfo {
                fingerprint: "revoked-key".into(),
                label: "Same label".into(),
                admitted: false,
            },
        ];
        gui
    });
    cx.simulate_resize(gpui::size(px(1000.), px(650.)));
    assert!(cx.debug_bounds("node-peer-1").is_none());
    let row = cx.debug_bounds("node-peer-0").unwrap().center();
    let open_menu = |cx: &mut gpui::VisualTestContext| {
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Right,
            position: row,
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
    };
    let click = |cx: &mut gpui::VisualTestContext, id| {
        let at = cx.debug_bounds(id).unwrap().center();
        cx.simulate_click(at, gpui::Modifiers::none());
    };

    open_menu(cx);
    assert!(cx.debug_bounds("node-context-menu").is_some());
    assert!(!cx.has_pending_prompt());
    assert!(operations.0.lock().unwrap().is_empty());
    click(cx, "node-menu-edit-alias");
    cx.run_until_parked();
    assert!(cx.debug_bounds("node-alias-dialog").is_some());
    view.update_in(cx, |this, window, cx| {
        let input = this.membership.alias.as_ref().unwrap().input.clone();
        assert_eq!(input.read(cx).value().as_str(), "original");
        input.update(cx, |state, cx| state.set_value("Office", window, cx));
    });
    click(cx, "node-alias-save");
    cx.run_until_parked();
    assert!(cx.debug_bounds("node-alias-dialog").is_none());
    assert_eq!(
        *operations.0.lock().unwrap(),
        [("peer-key".into(), "Office".into())]
    );

    open_menu(cx);
    click(cx, "node-menu-remove");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    assert_eq!(operations.0.lock().unwrap().len(), 1);
    open_menu(cx);
    click(cx, "node-menu-remove");
    cx.simulate_prompt_answer("Remove Node");
    cx.run_until_parked();
    assert_eq!(
        operations.0.lock().unwrap()[1],
        ("peer-key".into(), "revoke".into())
    );
    assert!(cx.debug_bounds("node-peer-0").is_none());
}
