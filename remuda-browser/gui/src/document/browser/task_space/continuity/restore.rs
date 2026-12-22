//! The operator selects seats. Each launch still has its own deadline and approval.
use super::*;

pub(crate) const SELECT: Operation = op("select-team", "Start or resume team…", &[]);
#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
pub(crate) const ACTIVATE: Operation = op("activate", "Continue", &[]);

impl Continuity {
    pub(super) fn available(&self, role: &str) -> Option<&Execution> {
        self.executions.iter().find(|r| {
            r.role == role
                && r.status.as_deref() == Some("inactive")
                && r.attempt.is_none()
                && r.recovery.is_none()
                && !r.workspace.archived
                && r.approval.is_some()
                && r.previous.is_some()
        })
    }

    pub(super) fn fresh(&self, role: &str) -> bool {
        self.fresh_team
            && self.team.as_ref().is_some_and(|t| t.version.is_some())
            && !self.executions.iter().any(|r| r.role == role)
            && !self.bindings.iter().any(|b| b.role == role)
    }

    pub(super) fn selections(&self, selected: &[String]) -> Vec<String> {
        let Some(team) = &self.team else {
            return Vec::new();
        };
        team.hierarchy()
            .into_iter()
            .filter_map(|(_, seat)| {
                if !selected.contains(&seat.role) {
                    return None;
                }
                if self.fresh(&seat.role) {
                    return Some([seat.role.clone(), team.version.clone()?, "fresh".into()]);
                }
                let run = self.available(&seat.role)?;
                Some([
                    seat.role.clone(),
                    run.approval.clone()?,
                    run.previous.clone()?,
                ])
            })
            .flatten()
            .collect()
    }

    pub(super) fn chooser(
        &self,
        mut panel: gpui::Div,
        selected: &[String],
        cx: &mut Context<Browser>,
    ) -> gpui::Div {
        let Some(team) = &self.team else { return panel };
        panel = panel.child("Running roles stay in place. Supervisors start first. If a supervisor is unavailable, Butler supervises. Questions require separate invitations.");
        if let Some(guide) = &team.instructions {
            panel = panel.child(guide.clone());
        }
        for rule in &team.guidance {
            panel = panel.child(format!("{} · {} · {}", rule.scope, rule.label, rule.body));
        }
        for (i, (_, seat)) in team.hierarchy().into_iter().enumerate() {
            let run = self.available(&seat.role);
            if run.is_none() && !self.fresh(&seat.role) {
                let state = self.executions.iter().find(|e| e.role == seat.role);
                let reason = match state {
                    Some(e) if e.instance.is_some() => "Already running",
                    Some(e) if e.workspace.archived => "Restore folder first",
                    Some(e) => e.recovery.as_deref().unwrap_or("Check execution first"),
                    None => "Choose a folder first",
                };
                panel = panel.child(format!("{} · {reason}", seat.role));
                continue;
            };
            if run.is_some_and(|r| r.changed) {
                panel = panel.child("Next launch settings differ from the previous run.");
            }
            let role = seat.role.clone();
            let active = selected.contains(&role);
            let label = format!(
                "{} {} · {} / {} · reports to {}",
                if active { "✓" } else { "+" },
                role,
                seat.kind,
                seat.model,
                if seat.report == "-" {
                    "Butler"
                } else if selected.contains(&seat.report)
                    || self
                        .executions
                        .iter()
                        .any(|e| e.role == seat.report && e.instance.is_some())
                {
                    &seat.report
                } else {
                    "Butler (supervisor offline)"
                }
            );
            panel = panel
                .child(
                    styled_action_button(Button::new(("select-seat", i)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(editor) = this
                                .drive
                                .as_mut()
                                .and_then(|d| d.task_editor.as_mut())
                                .filter(|e| e.operation.verb == SELECT.verb)
                            {
                                if let Some(index) = editor.args.iter().position(|v| v == &role) {
                                    editor.args.remove(index);
                                } else {
                                    editor.args.push(role.clone());
                                }
                                cx.notify();
                            }
                        })),
                )
                .child(run.map_or_else(
                    || "New local folder · not a sandbox".into(),
                    |r| r.workspace.dir.clone(),
                ))
                .child(format!(
                    "Collaborators · {} · Skill · {}",
                    seat.peers,
                    seat.skill.as_deref().unwrap_or("none")
                ))
                .child(seat.prompt.clone());
            if let Some(binding) = self.bindings.iter().find(|b| b.role == seat.role) {
                panel = panel.child(binding.summary.clone());
            }
        }
        panel
    }
}

#[test]
fn selected_seats_follow_reporting_order_and_skip_active_runs() {
    let seats = [("dev", "lead"), ("live", "lead"), ("lead", "-")];
    let team:Continuity=serde_json::from_value(serde_json::json!({
        "team":{"roles":seats.map(|(role,report)|serde_json::json!({"role":role,"report":report,"peers":"-","kind":"codex","model":"default","prompt":"test"}))},
        "executions":seats.map(|(role,_)|serde_json::json!({"role":role,"revision":"r","previous":"-","approval":"token",
        "status":if role=="live" {"running"} else {"inactive"},"workspace":{"kind":"codex","model":"default","branch":"","dir":"dir","head":""}}))
    })).unwrap();
    assert_eq!(
        team.selections(&["dev".into(), "live".into(), "lead".into(), "dev".into()]),
        ["lead", "token", "-", "dev", "token", "-"]
    );
    assert_eq!(team.selections(&["dev".into()]), ["dev", "token", "-"]);
    assert!(team.selections(&[]).is_empty());
}

#[test]
fn new_team_uses_snapshot_and_keeps_existing_bindings() {
    let team:Continuity=serde_json::from_value(serde_json::json!({
  "fresh_team":true,
  "team":{"version":"v1","roles":([("dev","lead"),("assigned","lead"),("lead","-")].map(|(role,report)|serde_json::json!({"role":role,"report":report,"peers":"-","kind":"codex","model":"default","prompt":"test"})))},
  "bindings":[{"role":"assigned","member":"someone","summary":"private"}]
 })).unwrap();
    assert_eq!(
        team.selections(&["assigned".into(), "dev".into(), "lead".into()]),
        ["lead", "v1", "fresh", "dev", "v1", "fresh"]
    );
}
