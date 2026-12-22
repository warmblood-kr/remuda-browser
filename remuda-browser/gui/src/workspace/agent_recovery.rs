//! Restore a managed agent from the session tree.

use super::{node_operations::NodeTarget, LocalGui, Selection};
use gpui::{Context, PromptButton, PromptLevel, Window};
use remuda_core::protocol::Response;
use remuda_core::workspace::agent_recovery::{Operation, Phase, Slot, Target};
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct View {
    pub(super) slots: HashMap<NodeTarget, Vec<Slot>>,
    next: HashMap<NodeTarget, Instant>,
    active: std::collections::HashSet<NodeTarget>,
    follow: Option<Follow>,
}

struct Follow {
    before: Option<Selection>,
    node: NodeTarget,
    target: Target,
}

impl LocalGui {
    pub(super) fn refresh_agent_recovery(&mut self, cx: &mut Context<Self>) {
        let Some(operations) = self.node_operations.clone() else {
            return;
        };
        let now = Instant::now();
        let targets = self
            .catalog_state
            .bind_node(None)
            .into_iter()
            .chain(
                self.expanded_peers
                    .iter()
                    .filter(|peer| self.peer_current(peer))
                    .cloned()
                    .map(NodeTarget::Peer),
            )
            .collect::<Vec<_>>();
        for target in targets {
            if self.agent_recovery.active.contains(&target)
                || self
                    .agent_recovery
                    .next
                    .get(&target)
                    .is_some_and(|next| now < *next)
            {
                continue;
            }
            self.agent_recovery.active.insert(target.clone());
            self.agent_recovery
                .next
                .insert(target.clone(), now + Duration::from_secs(8));
            let operations = operations.clone();
            cx.spawn(async move |view, cx| {
                let requested = target.clone();
                let reply = cx
                    .background_executor()
                    .spawn(async move { operations.agent_recovery(requested, Operation::List) })
                    .await;
                let _ = view.update(cx, |this, cx| {
                    this.agent_recovery.active.remove(&target);
                    if let Ok(Response::AgentRecoverySlots(slots)) = reply {
                        let changed = this.agent_recovery.slots.get(&target) != Some(&slots);
                        this.agent_recovery.slots.insert(target, slots);
                        if this.follow_recovered_agent() || changed {
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn can_stop_agent(&self, selected: &Selection) -> bool {
        let node = NodeTarget::from_peer(selected.peer.as_deref());
        selected.name != "butler"
            && self
                .catalog_state
                .current_session(selected)
                .is_some_and(|row| row.recovery_id.is_some())
            && self
                .agent_recovery
                .slots
                .get(&node)
                .is_some_and(|slots| !slots.iter().any(|slot| slot.name == selected.name))
    }

    pub(super) fn confirm_stop_agent(
        &mut self,
        selected: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_stop_agent(&selected) {
            return;
        }
        let title = format!(
            "Stop agent in {}?",
            super::session_tree::display_label(&selected.name)
        );
        let confirmed = window.prompt(
            PromptLevel::Warning,
            &title,
            Some("The agent's process and terminal scrollback will end. Its saved conversation can be resumed."),
            &[PromptButton::cancel("Cancel"), PromptButton::ok("Stop Agent")],
            cx,
        );
        cx.spawn(async move |view, cx| {
            if confirmed.await.ok() != Some(1) {
                return;
            }
            let _ = view.update(cx, |this, cx| {
                if this.can_stop_agent(&selected) {
                    this.apply_agent_recovery(
                        NodeTarget::from_peer(selected.peer.as_deref()),
                        Operation::Stop {
                            name: selected.name,
                            instance_id: selected.instance,
                            confirmed: true,
                        },
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    pub(super) fn resume_agent(&mut self, node: NodeTarget, slot: Slot, cx: &mut Context<Self>) {
        if slot.phase != Phase::Stopped {
            return;
        }
        self.apply_agent_recovery(
            node,
            Operation::Resume {
                target: Target {
                    name: slot.name,
                    id: slot.id,
                    instance_id: slot.instance_id,
                },
            },
            cx,
        );
    }

    pub(super) fn follow_recovered_agent(&mut self) -> bool {
        let Some(follow) = &self.agent_recovery.follow else {
            return false;
        };
        if self.selection != follow.before {
            self.agent_recovery.follow = None;
            return false;
        }
        let finished = self
            .agent_recovery
            .slots
            .get(&follow.node)
            .is_some_and(|slots| !slots.iter().any(|slot| slot.id == follow.target.id));
        if !finished {
            return false;
        }
        let old = Selection {
            peer: match &follow.node {
                NodeTarget::Primary => None,
                NodeTarget::Peer(peer) => Some(peer.clone()),
            },
            name: follow.target.name.clone(),
            instance: follow.target.instance_id.clone(),
        };
        let Some((peer, row)) = self
            .catalog_state
            .recovered_session(&old, &follow.target.id)
        else {
            return false;
        };
        self.agent_recovery.follow = None;
        self.select_session(peer, row)
    }

    fn apply_agent_recovery(
        &mut self,
        node: NodeTarget,
        operation: Operation,
        cx: &mut Context<Self>,
    ) {
        let Some(operations) = self.node_operations.clone() else {
            return;
        };
        let follow = match &operation {
            Operation::Resume { target } => Some(Follow {
                before: self.selection.clone(),
                node: node.clone(),
                target: target.clone(),
            }),
            _ => None,
        };
        cx.spawn(async move |view, cx| {
            let target = node.clone();
            let reply = cx
                .background_executor()
                .spawn(async move { operations.agent_recovery(target, operation) })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.workspace_notice = Some(match reply {
                    Ok(Response::Value(_)) if follow.is_some() => {
                        this.agent_recovery.follow = follow;
                        "Starting the saved conversation".into()
                    }
                    Ok(Response::Value(_)) => "Stopping the agent".into(),
                    Ok(Response::Error(error)) => error
                        .lines()
                        .next()
                        .unwrap_or("Agent recovery did not start")
                        .into(),
                    Ok(Response::RemoteControlDisabled) => {
                        "Remote control is disabled on the session's node".into()
                    }
                    Ok(Response::WrongInstance) => "The selected execution has changed".into(),
                    _ => "Agent recovery could not be confirmed".into(),
                });
                this.agent_recovery.next.remove(&node);
                this.refresh_agent_recovery(cx);
                if this.catalog_state.bind_node(None).as_ref() == Some(&node) {
                    this.refresh();
                } else if let NodeTarget::Peer(peer) = node {
                    this.refresh_peer(peer);
                }
                cx.notify();
            });
        })
        .detach();
    }
}
