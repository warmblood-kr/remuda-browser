//! Task journal and the review choices presented to the operator.
use super::*;

#[derive(Deserialize)]
pub(super) struct Journal {
    pub(super) older: Option<String>,
    pub(super) before: Option<String>,
    #[serde(default)]
    pending: usize,
    #[serde(default)]
    followups: bool,
    pub(super) ticket: String,
    entries: Vec<Entry>,
    decisions: Option<Vec<Decision>>,
}
#[derive(Deserialize)]
struct Decision {
    message: Option<String>,
    author: Option<String>,
    ticket: String,
    entry: String,
    reason: String,
    body: String,
    role: Option<String>,
    answer: Option<String>,
}
impl Decision {
    fn result(&self) -> &str {
        self.answer.as_deref().unwrap_or(&self.body)
    }
}
#[derive(Deserialize, Default)]
struct Entry {
    source: Option<String>,
    revision: Option<String>,
    decision: Option<String>,
    evidence: Option<Evidence>,
    question: Option<String>,
    reply: Option<String>,
    review: Option<Review>,
    entry: String,
    body: String,
}
const APPROVE: Operation = op("approve", "Approve comparison", &[]);

#[derive(Deserialize)]
struct Evidence {
    before: Log,
    after: Log,
    approved: bool,
    ticket: String,
}

#[derive(Deserialize)]
struct Log {
    uri: String,
    build: String,
    environment: String,
    procedure: String,
    log: String,
    result: String,
    sha: String,
}

impl Evidence {
    fn comparison(&self) -> String {
        let describe = |log: &Log| {
            format!(
                "{} · {} · {}\n{}\n{} · {:.12}",
                log.build, log.result, log.environment, log.log, log.uri, log.sha
            )
        };
        format!(
            "{} · {}\nBefore · {}\nAfter · {}",
            if self.approved {
                "Approved snapshot"
            } else {
                "Awaiting decision"
            },
            self.before.procedure,
            describe(&self.before),
            describe(&self.after)
        )
    }
}

#[derive(Deserialize)]
struct Review {
    run: String,
    role: String,
    invitation: String,
    accepted: i64,
    answer: String,
}
impl Review {
    fn status(&self, active: bool) -> &str {
        if !self.answer.is_empty() {
            return "Answered";
        }
        if self.run.is_empty() {
            return "Private · awaiting assignment";
        }
        if self.invitation.is_empty() && self.accepted != 1 {
            return "Delivery unknown · check Inbox";
        }
        if !active {
            return "Execution ended · choose a replacement";
        }
        if self.accepted == 1 {
            return "Accepted · awaiting reply";
        }
        "Invitation queued · waiting for acceptance"
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Target<'a> {
    Queue(&'a str),
    Invite(&'a str, &'a str),
}

// Keep team order for offline roles, then execution order for live runs.
fn targets(task: &Continuity) -> Vec<Target<'_>> {
    let offline = task
        .team
        .iter()
        .flat_map(|team| &team.roles)
        .filter(|seat| {
            !task
                .executions
                .iter()
                .any(|e| e.role == seat.role && e.run.is_some())
        })
        .map(|seat| Target::Queue(&seat.role));
    let live = task
        .executions
        .iter()
        .filter_map(|e| Some(Target::Invite(&e.role, e.run.as_deref()?)));
    offline.chain(live).collect()
}

impl Entry {
    fn allows(&self, open: bool, target: Target<'_>) -> bool {
        if !open {
            return false;
        }
        match (&self.review, target) {
            (None, _) => true,
            (Some(_), Target::Queue(_)) => false,
            (Some(review), Target::Invite(role, run)) => {
                review.answer.is_empty() && review.role == role && review.run != run
            }
        }
    }
}

impl Journal {
    pub(super) fn waiting_for_agent(&self) -> bool {
        self.entries.iter().any(|item| {
            item.review
                .as_ref()
                .is_some_and(|r| r.answer.is_empty() && !r.invitation.is_empty())
        })
    }

    pub(super) fn mail_choice(&self, role: &str, message: &str) -> Vec<String> {
        vec![
            String::new(),
            self.ticket.clone(),
            role.into(),
            message.into(),
            self.prior(),
        ]
    }
    fn prior(&self) -> String {
        self.decisions
            .as_ref()
            .and_then(|ds| ds.first())
            .map_or_else(|| "-".into(), |d| d.ticket.clone())
    }
    fn choice(&self, item: &Entry, run: &str) -> Vec<String> {
        vec![
            String::new(),
            self.ticket.clone(),
            item.entry.clone(),
            run.into(),
            self.prior(),
        ]
    }
    pub(super) fn preview(&self, verb: &str, args: &[String]) -> Option<String> {
        if verb == "export" {
            let decision = self
                .decisions
                .as_ref()?
                .first()
                .filter(|d| Some(&d.ticket) == args.first())?;
            return Some(format!(
                "Share this exact text on Drive? The reason and history stay private.\n{}",
                decision.result()
            ));
        }
        if verb == "adopt" {
            let item = self
                .entries
                .iter()
                .find(|e| Some(&e.entry) == args.get(2))?;
            let run = args.get(3)?;
            let result = if run == "-" {
                &item.body
            } else {
                &item.review.as_ref().filter(|r| &r.run == run)?.answer
            };
            return Some(format!(
                "Keep this version privately. No message will be sent.\n{result}"
            ));
        }
        if verb == "reviewer" {
            let item = self
                .entries
                .iter()
                .find(|e| Some(&e.entry) == args.first())?;
            return Some(format!("Start a reviewer with the writer’s agent and model in a new folder and invite them to this saved text? Replies stay in this task. The folder is not an OS sandbox.\n{}",item.body));
        }
        let (key, role) = match verb {
            "approve" => {
                let entry = self
                    .entries
                    .iter()
                    .find(|e| Some(&e.entry) == args.first())?;
                return Some(format!(
                    "{}\n{}\n{}\nApproval records this comparison only. No deployment.",
                    entry.body,
                    entry.review.as_ref()?.answer,
                    entry.evidence.as_ref()?.comparison()
                ));
            }
            "pickup" => (args.get(1)?, args.first()?),
            "invite" => (args.first()?, args.get(1)?),
            "revise" => {
                let item = self
                    .entries
                    .iter()
                    .find(|e| Some(&e.entry) == args.get(2))?;
                let review = item
                    .review
                    .as_ref()
                    .filter(|r| Some(&r.run) == args.get(3))?;
                return Some(format!("Reviewed text · {}\nFeedback · {}\nInclude the parts the writer needs in your brief. Invite separately.",item.body,review.answer));
            }
            "follow" => {
                let item = self
                    .entries
                    .iter()
                    .find(|e| Some(&e.entry) == args.get(2))?;
                let review = item.review.as_ref()?;
                return Some(format!("Save for {}. Nothing is sent until invited.\nPrevious question · {}\nPrevious answer · {}",review.role,item.body,review.answer));
            }
            _ => return None,
        };
        let item = self.entries.iter().find(|e| &e.entry == key)?;
        let mut preview = format!("Share with {role} after acceptance?");
        if let (Some(q), Some(a)) = (&item.question, &item.reply) {
            preview.push_str(&format!("\nPrevious question · {q}\nPrevious answer · {a}"));
        }
        Some(format!("{preview}\nQuestion · {}", item.body))
    }

    pub(super) fn render(
        &self,
        mut panel: gpui::Div,
        task: &Continuity,
        open: bool,
        control: &mut impl FnMut(Operation, Vec<String>, &mut Context<Browser>) -> Button,
        cx: &mut Context<Browser>,
    ) -> gpui::Div {
        let running = task
            .executions
            .iter()
            .filter(|e| e.instance.is_some())
            .count();
        panel = panel.child(format!("{} unanswered · {running} active", self.pending));
        if let Some(latest) = self.decisions.as_ref().and_then(|ds| ds.first()) {
            panel = panel
                .child(format!(
                    "Chosen result · {}",
                    latest
                        .role
                        .as_deref()
                        .or(latest.author.as_deref())
                        .unwrap_or("your note")
                ))
                .child(latest.result().to_owned());
            if let Some(source) = &latest.message {
                panel = panel.child(format!("Inbox reply · {source}"));
            }
            if latest.reason != "-" {
                panel = panel.child(format!("Why · {}", latest.reason));
            }
            panel = panel.child(div().text_xs().child(format!(
                "Decision {} · From note {}",
                latest.ticket, latest.entry
            )));
            if open {
                if task.drafts {
                    panel = panel.child(control(
                        op("export", "Save chosen text on Drive", &[]),
                        vec![latest.ticket.clone()],
                        cx,
                    ));
                }
                for file in &task.versions {
                    panel = panel.child(
                        div()
                            .child(format!(
                                "{} · v{}",
                                file.path.split('/').skip(3).collect::<Vec<_>>().join("/"),
                                file.version
                            ))
                            .child(control(
                                op("finish", "Complete with this file", &[]),
                                vec![
                                    latest.ticket.clone(),
                                    file.path.clone(),
                                    file.version.clone(),
                                    file.sha.clone(),
                                ],
                                cx,
                            )),
                    );
                }
                if task.library.is_some() {
                    panel = panel.child(control(
                        op(
                            "learn",
                            "Keep a rule for next time",
                            &[
                                "Scope · product, process or role:NAME",
                                "Name",
                                "Edit down to the reusable instruction",
                            ],
                        ),
                        vec![
                            "product".into(),
                            String::new(),
                            if latest.reason == "-" {
                                String::new()
                            } else {
                                latest.reason.clone()
                            },
                        ],
                        cx,
                    ));
                }
                if let Some(team) = task.team.as_ref().filter(|t| !t.roles.is_empty()) {
                    panel = panel.child(control(
                        op(
                            "brief",
                            "Continue from this version",
                            &["Role", "Edit the excerpt and next step · invite separately"],
                        ),
                        vec![
                            team.roles
                                .iter()
                                .find(|s| s.role == "assistant")
                                .unwrap_or(&team.roles[0])
                                .role
                                .clone(),
                            latest.result().to_owned(),
                            self.ticket.clone(),
                            latest.ticket.clone(),
                        ],
                        cx,
                    ));
                }
            }
            for previous in self.decisions.iter().flatten().skip(1) {
                panel = panel.child(div().text_xs().child(format!(
                    "Earlier choice · {} · {}",
                    previous.entry, previous.reason
                )));
            }
        }
        if open && (running > 0 || self.pending > 0) {
            panel = panel.child(
                "Completion pauses reviews. Review each session separately before closing it.",
            );
        }
        if !open {
            panel = panel.child("Reopening keeps your notes and does not start agents.");
        }
        if open {
            panel = panel.child(control(
                RECORD,
                vec![String::new(), self.ticket.clone()],
                cx,
            ));
        }
        let targets = targets(task);
        for item in &self.entries {
            if let Some(source) = &item.source {
                panel = panel.child(format!("Excerpt from reply {source}"));
            }
            if let Some(parent) = &item.revision {
                panel = panel.child(format!(
                    "Revision of review {parent} · only this brief will be shared"
                ));
            }
            if let Some(ticket) = &item.decision {
                panel = panel.child(
                    div()
                        .text_xs()
                        .child(format!("Continued from decision {ticket}")),
                );
            }
            let status = match &item.review {
                None => "Private".to_owned(),
                Some(r) => {
                    let active = task
                        .executions
                        .iter()
                        .any(|e| e.run.as_ref() == Some(&r.run));
                    format!("{} · {}", r.role, r.status(active))
                }
            };
            if let (Some(q), Some(a)) = (&item.question, &item.reply) {
                panel = panel.child(div().text_xs().child(format!("Following · {q} → {a}")));
            }
            panel = panel
                .child(div().text_xs().child(format!("{status} · {}", item.entry)))
                .child(item.body.clone());
            if open && self.decisions.is_some() {
                panel = panel.child(control(
                    op(
                        "adopt",
                        "Choose this note",
                        &["Why this version? (optional)"],
                    ),
                    self.choice(item, "-"),
                    cx,
                ));
            }
            if open && task.flow && item.review.is_none() {
                if let (Some(team), Some(writer)) = (
                    &task.team,
                    task.executions
                        .iter()
                        .find(|e| e.role == "assistant")
                        .and_then(|e| e.run.clone()),
                ) {
                    if (task.solo() || team.roles.len() == 1) && team.instructions.is_none() {
                        panel = panel.child(control(
                            op("reviewer", "Add reviewer for this note", &[]),
                            vec![
                                item.entry.clone(),
                                writer,
                                team.version.clone().unwrap_or_else(|| "-".into()),
                            ],
                            cx,
                        ));
                    }
                }
            }
            if let Some(review) = &item.review {
                if !review.answer.is_empty() {
                    panel = panel.child(format!("{} replied · {}", review.role, review.answer));
                    if open && self.decisions.is_some() {
                        panel = panel.child(control(
                            op(
                                "adopt",
                                "Choose this reply",
                                &["Why this version? (optional)"],
                            ),
                            self.choice(item, &review.run),
                            cx,
                        ));
                    }
                    let answer = review.answer.clone();
                    panel = panel.child(
                        styled_action_button(Button::new(gpui::SharedString::from(format!(
                            "copy-reply-{}",
                            item.entry
                        ))))
                        .child("Copy reply")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(answer.clone()));
                        })),
                    );
                    if let Some(proof) = &item.evidence {
                        panel = panel.child(proof.comparison());
                        if open && !proof.approved {
                            panel = panel.child(control(
                                APPROVE,
                                vec![item.entry.clone(), proof.ticket.clone()],
                                cx,
                            ));
                        }
                    }
                    if open && task.flow && review.role == "reviewer" && task.drafts {
                        panel = panel.child(control(
                            op(
                                "revise",
                                "Prepare revision for writer",
                                &["Edited brief for the writer · saved privately"],
                            ),
                            vec![
                                format!(
                                    "Revise this draft: {} — Feedback: {}",
                                    item.body, review.answer
                                ),
                                self.ticket.clone(),
                                item.entry.clone(),
                                review.run.clone(),
                            ],
                            cx,
                        ));
                    } else if open && task.flow && review.role == "reviewer" {
                        panel = panel.child(control(
                            Operation {
                                label: "Prepare revision for writer",
                                ..RECORD
                            },
                            vec![
                                format!(
                                    "Revise this draft: {} — Feedback: {}",
                                    item.body, review.answer
                                ),
                                self.ticket.clone(),
                            ],
                            cx,
                        ));
                    }
                    if open && self.followups {
                        panel = panel.child(control(
                            FOLLOW,
                            vec![String::new(), self.ticket.clone(), item.entry.clone()],
                            cx,
                        ));
                    }
                    continue;
                }
            }

            if let Some(review) = item.review.as_ref().filter(|_| open && self.followups) {
                if let Some(run) = task.available(&review.role) {
                    if let (Some(approval), Some(previous)) = (&run.approval, &run.previous) {
                        let mut args = vec![run.role.clone(), approval.clone(), previous.clone()];
                        let action = if item.decision.is_some() || item.revision.is_some() {
                            op("activate", "Start role without sharing", &[])
                        } else {
                            args.insert(1, item.entry.clone());
                            PICKUP
                        };
                        panel = panel.child(control(action, args, cx));
                    }
                }
            }
            for &target in &targets {
                if !item.allows(open, target) {
                    continue;
                }
                let (role, operation, args) = match target {
                    Target::Queue(role) => (role, QUEUE, vec![item.entry.clone(), role.into()]),
                    Target::Invite(role, run) => (
                        role,
                        INVITE,
                        vec![item.entry.clone(), role.into(), run.into()],
                    ),
                };
                panel = panel.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(role.to_owned())
                        .child(control(operation, args, cx)),
                );
            }
        }
        panel
    }
}

#[test]
fn decision_keeps_the_selected_version_after_a_late_answer() {
    let j:Journal=serde_json::from_value(serde_json::json!({
 "ticket":"new","decisions":[{"ticket":"last","entry":"a","body":"2pm","reason":"calendar-2026"}],
 "entries":[{"entry":"a","body":"2pm","review":{"role":"author","run":"b","invitation":"sent","answer":"3pm","accepted":1}}]
 })).unwrap();
    assert_eq!(j.decisions.as_ref().unwrap()[0].result(), "2pm");
    let args = j.choice(&j.entries[0], "b");
    assert_eq!(args, ["", "new", "a", "b", "last"]);
    let preview = j.preview("adopt", &args).unwrap();
    assert!(preview.contains("3pm") && !preview.contains("calendar-2026"));
}

#[test]
fn reviews_follow_the_original_role_and_never_reinvite_the_same_run() {
    let mut item = Entry {
        entry: "note".into(),
        body: "question".into(),
        review: None,
        ..Default::default()
    };
    let offline = Target::Queue("dev");
    let next = Target::Invite("dev", "new");
    assert!(item.allows(true, offline));
    assert!(item.allows(true, next));
    assert!(!item.allows(false, next));
    item.review = Some(Review {
        role: "dev".into(),
        run: "old".into(),
        answer: String::new(),
        invitation: "sent".into(),
        accepted: 1,
    });
    assert!(!item.allows(true, offline));
    assert!(!item.allows(true, Target::Invite("dev", "old")));
    assert!(!item.allows(true, Target::Invite("lead", "new")));
    assert!(item.allows(true, next));
    item.review.as_mut().unwrap().answer = "done".into();
    assert!(!item.allows(true, next));
}

#[test]
fn offline_roles_precede_invitations_without_duplicating_live_roles() {
    let task: Continuity = serde_json::from_str(r#"{
        "team":{"roles":[
            {"role":"dev","kind":"codex","model":"default","report":"-","peers":"-","prompt":"Build"},
            {"role":"lead","kind":"codex","model":"default","report":"-","peers":"-","prompt":"Plan"}
        ]},
        "executions":[{"role":"dev","run":"current","revision":"r",
            "workspace":{"kind":"codex","model":"default","dir":"project","branch":"","head":""}}]
    }"#).unwrap();
    assert_eq!(
        targets(&task),
        [Target::Queue("lead"), Target::Invite("dev", "current")]
    );
}

#[test]
fn followup_preview_is_scoped_to_the_selected_exchange() {
    let journal: Journal = serde_json::from_str(
        r#"{
        "ticket":"fresh","followups":true,"entries":[
        {"entry":"older","body":"private"},
        {"entry":"next","body":"Try B","question":"Try A","reply":"failed",
        "review":{"run":"current","role":"dev","accepted":1,"invitation":"sent","answer":"fixed"}}]
    }"#,
    )
    .unwrap();
    let pick = journal
        .preview("pickup", &["dev".into(), "next".into()])
        .unwrap();
    assert!(pick.contains("Try A") && pick.contains("failed") && pick.contains("Try B"));
    assert!(!pick.contains("private"));
    let next = journal
        .preview("follow", &["".into(), "fresh".into(), "next".into()])
        .unwrap();
    assert!(next.contains("Try B") && next.contains("fixed"));
    assert!(!next.contains("Try A"));
}

#[test]
fn decision_preview_identifies_both_builds_and_the_exact_answer() {
    let log = |build: &str, result: &str| {
        serde_json::json!({
            "build":build, "environment":"win", "procedure":"install", "log":"output",
            "uri":"remuda:///tasks/t/artifacts/x/test.json", "sha":"abc", "result":result,
        })
    };
    let journal: Journal = serde_json::from_value(serde_json::json!({
        "ticket":"next","entries":[{"entry":"entry","body":"verify",
        "review":{"run":"run","role":"dev","accepted":1,"invitation":"sent","answer":"retested"},
        "evidence":{"before":log("A","fail"),"after":log("B","pass"),"approved":false,"ticket":"proof"}}]
    })).unwrap();
    let text = journal
        .preview("approve", &["entry".into(), "proof".into()])
        .unwrap();
    for expected in ["A · fail", "B · pass", "retested", "No deployment"] {
        assert!(text.contains(expected));
    }
}
