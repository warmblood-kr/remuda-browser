use super::*;
use gpui_kit::base::input::InputState;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Continuity {
    flow: bool,
    local_title: bool,
    library: Option<Vec<Rule>>,
    pub(super) delivery: Option<Delivery>,
    role_folders: bool,
    fresh_team: bool,
    restore_team: bool,
    #[serde(skip)]
    pub(super) outcomes: Vec<String>,
    journal: Option<Journal>,
    inquiry: Option<Inquiry>,
    blocker: Option<Blocker>,
    warnings: Vec<String>,
    versions: Vec<Artifact>,
    pub(super) result: Option<Outcome>,
    pub(super) copies: Vec<String>,
    bindings: Vec<Binding>,
    team: Option<Team>,
    executions: Vec<Execution>,
    patterns: Vec<String>,
    methods: Option<Vec<Method>>,
    pub(super) proposal: Option<Proposal>,
    threads: bool,
    drafts: bool,
    pub(super) conversation: Option<Thread>,
    guides: Vec<String>,
}
#[derive(Deserialize)]
pub(super) struct Delivery {
    pub(super) ticket: String,
    request: String,
    pub(super) ready: bool,
    pub(super) failed: bool,
}
pub(super) const DELIVER: Operation = op("deliver", "Deliver saved request", &[]);
#[derive(Deserialize)]
struct Method {
    id: String,
    label: String,
}
#[derive(Deserialize)]
pub(super) struct Proposal {
    team: Team,
    token: String,
}
#[derive(Deserialize)]
struct Artifact {
    path: String,
    version: String,
    sha: String,
}
#[derive(Deserialize)]
pub(super) struct Outcome {
    pub(super) decision: String,
    pub(super) copy: String,
    pub(super) version: String,
}
mod journal;
pub(super) mod restore;
mod review;
use journal::Journal;
#[derive(Deserialize)]
struct Binding {
    role: String,
    summary: String,
    member: String,
    conversation: Option<Conversation>,
}
#[derive(Deserialize)]
pub(super) struct Thread {
    #[serde(default)]
    focused: bool,
    role: String,
    messages: Vec<Conversation>,
    older: Option<String>,
}
#[derive(Deserialize)]
struct Conversation {
    sender: Option<String>,
    source: Option<String>,
    #[serde(default)]
    truncated: bool,
    text: String,
    original: bool,
}
#[derive(Default, Deserialize)]
struct Team {
    #[serde(default)]
    guidance: Vec<Rule>,
    version: Option<String>,
    roles: Vec<Seat>,
    instructions: Option<String>,
    pattern_hash: Option<String>,
    guide_hash: Option<String>,
    pattern: Option<String>,
    guide: Option<String>,
}
#[derive(Deserialize)]
struct Rule {
    id: String,
    scope: String,
    label: String,
    body: String,
}
#[derive(Deserialize)]
struct Seat {
    role: String,
    kind: String,
    model: String,
    report: String,
    peers: String,
    prompt: String,
    skill: Option<String>,
}
#[derive(Deserialize)]
struct Execution {
    recovery: Option<String>,
    launched_by: Option<String>,
    #[serde(default)]
    changed: bool,
    previous: Option<String>,
    run: Option<String>,
    role: String,
    revision: String,
    approval: Option<String>,
    workspace: Workspace,
    last: Option<String>,
    instance: Option<String>,
    attempt: Option<String>,
    executor: Option<String>,
    status: Option<String>,
}
#[derive(Deserialize)]
struct Workspace {
    kind: String,
    model: String,
    dir: String,
    branch: String,
    head: String,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    folder: bool,
    #[serde(default)]
    owned: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Operation {
    pub(super) verb: &'static str,
    label: &'static str,
    fields: &'static [&'static str],
}
pub(super) const fn op(
    verb: &'static str,
    label: &'static str,
    fields: &'static [&'static str],
) -> Operation {
    Operation {
        verb,
        label,
        fields,
    }
}
const UNBLOCK: Operation = op("unblock", "Record resolution", &["How was this cleared?"]);

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Owner {
    Operator,
    Writer,
}

impl Owner {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Operator => "Blocked · Your turn",
            Self::Writer => "Blocked · Writer’s turn",
        }
    }
}

#[derive(Deserialize)]
struct Blocker {
    blocker: String,
    owner: Owner,
    reason: String,
    requirement: String,
    resolution: Option<String>,
    #[serde(default)]
    current: bool,
}

impl Blocker {
    fn pending(&self) -> bool {
        self.current && self.resolution.is_none()
    }

    fn actionable(&self) -> bool {
        self.pending() && self.owner == Owner::Operator
    }

    fn context(&self) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.reason.clone())
            .child(format!("To clear · {}", self.requirement))
    }
}

const RESOLVE: Operation = op("resolve", "Answer writer", &["Your decision"]);

#[derive(Deserialize)]
struct Inquiry {
    question: String,
    body: String,
    evidence: String,
    answer: Option<String>,
    #[serde(default)]
    current: bool,
}

impl Inquiry {
    fn context(&self) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.body.clone())
            .child(format!("Writer’s evidence · {}", self.evidence))
    }

    fn pending(&self) -> bool {
        self.current && self.answer.is_none()
    }
}

const PICKUP: Operation = op("pickup", "Resume and invite", &[]);
const FOLLOW: Operation = op(
    "follow",
    "Ask a follow-up",
    &["Next question · saved for this role until invited"],
);
const QUEUE: Operation = op("queue", "Save for review", &[]);
const INVITE: Operation = op("invite", "Request review", &[]);
const RECORD: Operation = op(
    "record",
    "Add private note",
    &["Only on this node · not sent to agents"],
);
const SEAT: Operation = op(
    "seat",
    "Edit role",
    &[
        "Role",
        "Agent",
        "Model",
        "Reports to",
        "Collaborators (comma separated)",
        "Role prompt",
        "Required Drive skill name (optional)",
    ],
);
const FOLDER: Operation = op(
    "folder",
    "Choose local folder",
    &["Existing folder outside Git"],
);
const PREPARE: Operation = op(
    "prepare",
    "Use workspace",
    &["Role", "Git worktree root", "Agent", "Model"],
);
const ISOLATE: Operation = op("isolate", "New worktree", PREPARE.fields);
const NOTE: Operation = op(
    "note",
    "Share summary",
    &["Linked role", "Decision", "Next action"],
);
const LINK: Operation = op(
    "link",
    "Link assignment",
    &["Role", "Original assignment message ID"],
);
const EXCERPT: Operation = op(
    "excerpt",
    "Prepare for review",
    &["Edit a private excerpt · invite a reviewer after saving"],
);
fn excerpt_args(text: &str, ticket: &str, role: &str, source: &str) -> Vec<String> {
    vec![text.into(), ticket.into(), role.into(), source.into()]
}
const CHOOSE: Operation = op(
    "choose",
    "Choose this Inbox reply",
    &["Why this version? (optional)"],
);
const APPLY: Operation = op(
    "apply",
    "Apply versions",
    &["Team version", "Product version (- for none)"],
);
const PATTERN: Operation = op("pattern", "Publish team", &["Team name on shared Drive"]);
const GUIDE: Operation = op(
    "guide",
    "Publish guide",
    &["Product name on shared Drive", "Shared instructions"],
);
const OFFER: Operation = op(
    "offer",
    "Offer role",
    &[
        "Linked role",
        "Recipient session",
        "Session instance",
        "Request ID",
        "Approved brief",
    ],
);
const START: Operation = op(
    "start",
    "Start work here",
    &[
        "Local folder (full path)",
        "Agent · codex, claude or opencode",
        "Request · sent privately to the assistant",
    ],
);
const RECONCILE: Operation = op("reconcile", "Check interrupted start", &[]);
const RESUME: Operation = op("resume", "Continue", &[]);
const RETIRE: Operation = op("retire", "Close or archive", &[]);
const RESTORE: Operation = op("restore", "Restore worktree", &[]);

pub(crate) struct Editor {
    id: String,
    operation: Operation,
    inputs: Vec<gpui::Entity<InputState>>,
    args: Vec<String>,
}
fn edge_choice(multiple: bool, current: &str, name: &str) -> String {
    if !multiple || name == "-" {
        return name.into();
    }
    let mut roles: Vec<_> = current
        .split(',')
        .map(str::trim)
        .filter(|r| !r.is_empty() && *r != "-")
        .collect();
    if roles.contains(&name) {
        roles.retain(|r| *r != name);
    } else {
        roles.push(name);
    }
    if roles.is_empty() {
        "-".into()
    } else {
        roles.join(",")
    }
}

pub(super) fn method_preview(body: &str) -> Option<String> {
    let team: Team = serde_json::from_str(body).ok()?;
    if team.roles.len() != 2 {
        return None;
    }
    Some(
        team.roles
            .into_iter()
            .map(|r| {
                format!(
                    "{} · {} / {} — {} · Skill {}",
                    r.role,
                    r.kind,
                    r.model,
                    r.prompt,
                    r.skill.as_deref().unwrap_or("none")
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

impl Team {
    fn hierarchy(&self) -> Vec<(usize, &Seat)> {
        let mut result = Vec::new();
        let mut stack: Vec<_> = self
            .roles
            .iter()
            .rev()
            .filter(|s| s.report == "-")
            .map(|s| (0, s))
            .collect();
        while let Some((depth, seat)) = stack.pop() {
            if result.len() >= self.roles.len() {
                break;
            }
            result.push((depth, seat));
            stack.extend(
                self.roles
                    .iter()
                    .rev()
                    .filter(|s| s.report == seat.role)
                    .map(|s| (depth + 1, s)),
            );
        }
        if result.len() != self.roles.len() {
            return self.roles.iter().map(|s| (0, s)).collect();
        }
        result
    }
}

impl Operation {
    // Keep immutable identifiers from the displayed snapshot out of editable fields.
    fn prepare(self, args: &[String], values: &mut Vec<String>) {
        match self.verb {
            "seat" if values.last().is_some_and(String::is_empty) => {
                values.pop();
            }
            "configure" => values.truncate(2),
            "brief" | "follow" | "excerpt" | "revise" | "choose" | "adopt" => {
                if matches!(self.verb, "choose" | "adopt") && values[0].is_empty() {
                    values[0] = "-".into();
                }
                values.splice(0..0, args[self.fields.len()..].iter().cloned());
            }
            "method" | "template" => values.extend_from_slice(&args[self.fields.len()..]),
            "unblock" | "resolve" | "record" | "folder" => values.insert(0, args[1].clone()),
            _ => {}
        }
    }
}

impl Editor {
    fn new(
        id: String,
        operation: Operation,
        values: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Browser>,
    ) -> Self {
        let inputs: Vec<_> = operation
            .fields
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(*label));
                if let Some(v) = values.get(i) {
                    input.update(cx, |state, cx| state.set_value(v.clone(), window, cx));
                }
                input
            })
            .collect();
        if let Some(input) = inputs.first() {
            input.read(cx).focus_handle(cx).focus(window, cx);
        }
        Self {
            id,
            operation,
            inputs,
            args: values,
        }
    }

    fn render(&self, drive: &Drive, cx: &mut Context<Browser>) -> AnyElement {
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border_1()
            .border_color(rgb(theme().muted));
        let operation = self.operation;
        panel = panel.child(operation.label);
        let choosing = operation.verb == restore::SELECT.verb;
        let mut args = self.args.clone();
        if choosing {
            if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                panel = continuity.chooser(panel, &self.args, cx);
                args = continuity.selections(&self.args);
            } else {
                args.clear();
            }
        }
        if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
            if let Some(run) = continuity.executions.iter().find(|r| {
                !choosing && operation.fields.is_empty() && Some(&r.role) == self.args.first()
            }) {
                panel = panel.child(format!(
                    "{} · {} / {} · {} · {}",
                    run.role,
                    run.workspace.kind,
                    run.workspace.model,
                    run.workspace.dir,
                    run.workspace.head
                ));
                if let Some(team) = &continuity.team {
                    if let Some(seat) = team.roles.iter().find(|s| s.role == run.role) {
                        panel = panel.child(seat.prompt.clone());
                        if let Some(skill) = &seat.skill {
                            panel = panel.child(format!("Required skill · {skill}"));
                        }
                        for rule in &team.guidance {
                            if !rule.scope.starts_with("role:")
                                || rule.scope.strip_prefix("role:") == Some(&run.role)
                            {
                                panel = panel.child(format!("{} · {}", rule.label, rule.body));
                            }
                        }
                    }
                    if let Some(g) = &team.instructions {
                        panel = panel.child(g.clone());
                    }
                }
                if let Some(b) = continuity.bindings.iter().find(|b| b.role == run.role) {
                    panel = panel.child(b.summary.clone());
                }
            }
        }
        let responding = matches!(operation.verb, "resolve" | "unblock");
        if responding {
            let context = match &drive.tasks {
                Some(Page::Detail {
                    continuity, state, ..
                }) if state == "open" => continuity.response_context(operation, args.get(1)),
                _ => None,
            };
            if let Some(context) = context {
                panel = panel.child(context).child(
                    "The writer can read this in task mine. This won’t start or resume a session.",
                );
            } else {
                panel = panel.child("This request has changed. Cancel and refresh the task.");
                args.clear();
            }
        }
        if operation.verb == "queue" {
            panel = panel.child(format!(
                "Keep this note private until you invite a specific {} execution.",
                self.args[1]
            ));
        }
        if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
            if operation.verb == "invite" {
                if let Some(run) = continuity
                    .executions
                    .iter()
                    .find(|e| e.run.as_ref() == self.args.get(2))
                {
                    panel = panel.child(format!(
                        "Recipient · {} · {} / {} · {} · {}",
                        run.role,
                        run.workspace.kind,
                        run.workspace.model,
                        run.workspace.dir,
                        run.instance.as_deref().unwrap_or("Check session")
                    ));
                }
            }
            if operation.verb == "choose" {
                if let Some(m) = continuity
                    .bindings
                    .iter()
                    .filter_map(|b| b.conversation.as_ref())
                    .chain(continuity.conversation.iter().flat_map(|t| &t.messages))
                    .find(|m| m.source.as_ref() == self.args.get(3))
                {
                    panel = panel
                        .child(m.text.clone())
                        .child("Kept on this computer. No message will be sent.");
                }
            }
            if let Some(journal) = &continuity.journal {
                if let Some(preview) = journal.preview(operation.verb, &self.args) {
                    panel = panel.child(preview);
                }
            }
        }
        if operation.verb == "export" {
            panel=panel.child(format!("remuda:///tasks/{}/artifacts/…/result.txt · new version. Review the saved file before completing.",self.id));
        }
        if operation.verb == "template" {
            panel=panel.child("Save roles, models, relationships and skill names locally. Only named roles keep their prompts. Other roles receive a generic instruction. No product rules, folders or messages.");
            if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                for seat in continuity.team.iter().flat_map(|team| &team.roles) {
                    panel = panel.child(format!(
                        "{} · {} / {} · {}",
                        seat.role, seat.kind, seat.model, seat.prompt
                    ));
                }
            }
        }
        if operation.verb == "finish" {
            panel=panel.child(format!("Keep this version with the chosen result on this computer? All task files will be archived on Drive. Sessions stay open.\n{} · v{}\n{}",args[1],args[2],args[3]));
        }
        if operation.verb == "configure" {
            panel=panel.child(self.args[2].clone()).child("Changes future launches on this task only. Running roles keep their current instructions.");
        }
        if operation.verb == "method" {
            panel=panel.child("On this computer only. Writer → reviewer → writer for corrections → you. Only the role settings and instructions below are reused. No previous files or permissions.");
            if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                if let Some(team) = &continuity.team {
                    for seat in &team.roles {
                        panel =
                            panel.child(format!("{} · {} / {}", seat.role, seat.kind, seat.model));
                    }
                }
            }
        }
        if operation.verb == "folder" {
            panel=panel.child(format!("Prepare a separate folder for {}. The agent will have access to this folder. Existing files stay in place. This does not start a session.", self.args[1]));
        }
        if operation.verb == "start" {
            panel = panel.child(
                "Confirm the folder and request before starting. Only choose a folder you trust.",
            );
        }
        if !choosing
            && operation.fields.is_empty()
            && !matches!(
                operation.verb,
                "invite" | "approve" | "configure" | "finish" | "export"
            )
        {
            panel = panel.child(format!("Confirm {} for {}?", operation.label, self.args[0]));
        }
        for (index, (name, input)) in operation.fields.iter().zip(&self.inputs).enumerate() {
            panel = panel.child(div().text_xs().child(*name)).child(
                div()
                    .flex_none()
                    .h(px(36.))
                    .child(crate::widgets::editing::text_field(input, false)),
            );
            if matches!(operation.verb, "start" | "folder") && index == 0 {
                let field = input.clone();
                panel = panel.child(action_button("task-folder", "Choose folder…").on_click(
                    cx.listener(move |_, _, window, cx| {
                        let field = field.clone();
                        let picked = cx.prompt_for_paths(PathPromptOptions {
                            files: false,
                            directories: true,
                            multiple: false,
                            prompt: Some("Choose a trusted folder".into()),
                        });
                        cx.spawn_in(window, async move |view, cx| {
                            let Ok(Ok(Some(paths))) = picked.await else {
                                return;
                            };
                            let Some(path) = paths.first().and_then(|p| p.to_str()) else {
                                return;
                            };
                            let _ = view.update_in(cx, |_, window, cx| {
                                field.update(cx, |state, cx| {
                                    state.set_value(path.to_owned(), window, cx)
                                });
                            });
                        })
                        .detach();
                    }),
                ));
            }
            if operation.verb == "follow" {
                if let Some(Page::Detail { files, .. }) = &drive.tasks {
                    let mut links = div().flex().flex_wrap().gap_1();
                    for (i, uri) in files.iter().enumerate() {
                        let field = input.clone();
                        let path = uri.clone();
                        let name = uri.rsplit('/').take(2).collect::<Vec<_>>();
                        let label =
                            format!("Include {} · {:.10}", name[0], name.get(1).unwrap_or(&""));
                        links = links.child(
                            styled_action_button(Button::new(("include-file", i)))
                                .child(label)
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    field.update(cx, |state, cx| {
                                        let value = format!("{} {}", state.value(), path);
                                        state.set_value(value, window, cx);
                                    });
                                })),
                        );
                    }
                    panel = panel.child(links);
                }
            }
            if operation.verb == "seat" && matches!(index, 3 | 4) {
                if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                    let mut edges = div().flex().flex_wrap().gap_1();
                    let names = continuity
                        .team
                        .iter()
                        .flat_map(|t| &t.roles)
                        .map(|s| s.role.as_str());
                    for (i, name) in std::iter::once("-").chain(names).enumerate() {
                        if name == self.inputs[0].read(cx).value().as_ref() {
                            continue;
                        }
                        let field = input.clone();
                        let role = name.to_owned();
                        edges = edges.child(
                            styled_action_button(Button::new(("edge", index * 32 + i)))
                                .child(role.clone())
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    let value =
                                        edge_choice(index == 4, &field.read(cx).value(), &role);
                                    field.update(cx, |s, cx| s.set_value(value, window, cx));
                                })),
                        );
                    }
                    panel = panel.child(edges);
                }
            }
            if matches!(operation.verb, "apply" | "compose") {
                if let Some(Page::Detail { continuity, .. }) = &drive.tasks {
                    let keys = if index == 0 {
                        &continuity.patterns
                    } else {
                        &continuity.guides
                    };
                    let mut choices = div().flex().flex_wrap().gap_1();
                    let mut options: Vec<_> = keys.iter().map(|k| (k.clone(), k.clone())).collect();
                    if index == 0 {
                        options.extend(
                            continuity.methods.iter().flatten().map(|m| {
                                (format!("Local · {}", m.label), format!("local:{}", m.id))
                            }),
                        );
                    } else {
                        options.push(("No product guide".into(), "-".into()));
                    }
                    for (i, (key, value)) in options.into_iter().enumerate() {
                        let input = input.clone();
                        choices = choices.child(
                            styled_action_button(Button::new(("version", index * 100 + i)))
                                .child(key.clone())
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    input
                                        .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
                                })),
                        );
                    }
                    panel = panel.child(choices);
                }
            }
        }
        let inputs = self.inputs.clone();

        let id = self.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        action_button("task-confirm", "Confirm")
                            .disabled(
                                drive.directory_pending()
                                    || ((choosing || responding) && args.is_empty()),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut values: Vec<String> = if inputs.is_empty() {
                                    args.clone()
                                } else {
                                    inputs
                                        .iter()
                                        .map(|input| input.read(cx).value().trim().to_owned())
                                        .collect()
                                };
                                operation.prepare(&args, &mut values);
                                if let Some(d) = &mut this.drive {
                                    d.send(DriveAction::Tasks(Action::Change(
                                        id.clone(),
                                        operation,
                                        values,
                                    )));
                                }
                                cx.notify();
                            })),
                    )
                    .child(action_button("task-cancel", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(d) = &mut this.drive {
                                d.task_editor = None;
                            }
                            cx.notify();
                        },
                    ))),
            )
            .child(panel)
            .into_any_element()
    }
}

impl Continuity {
    fn response_context(&self, op: Operation, key: Option<&String>) -> Option<gpui::Div> {
        match op.verb {
            "resolve" => self
                .inquiry
                .as_ref()
                .filter(|q| q.pending() && Some(&q.question) == key)
                .map(Inquiry::context),
            "unblock" => self
                .blocker
                .as_ref()
                .filter(|b| b.actionable() && Some(&b.blocker) == key)
                .map(Blocker::context),
            _ => None,
        }
    }

    pub(super) fn awaiting_reply(&self) -> bool {
        self.flow
            && self.delivery.is_none()
            && self.cursors().0.is_none()
            && (self
                .bindings
                .iter()
                .any(|b| b.conversation.as_ref().is_some_and(|m| m.original))
                || self
                    .journal
                    .as_ref()
                    .is_some_and(Journal::waiting_for_agent))
    }
    fn solo(&self) -> bool {
        self.team.as_ref().is_some_and(|team| team.roles.is_empty())
            && self.bindings.iter().all(|b| b.role == "assistant")
            && self.executions.iter().all(|e| e.role == "assistant")
    }

    fn can_prepare_folder(&self, role: &str) -> bool {
        self.role_folders
            && self.executions.iter().filter(|e| e.role == role).all(|e| {
                e.workspace.folder && e.status.as_deref() == Some("inactive") && e.attempt.is_none()
            })
    }

    pub(super) fn cursors(&self) -> (Option<&str>, Option<&str>) {
        self.journal
            .as_ref()
            .map(|j| (j.before.as_deref(), j.older.as_deref()))
            .unwrap_or_default()
    }

    pub(super) fn target(&self, role: &str) -> Option<(String, String)> {
        let run = self
            .executions
            .iter()
            .find(|r| r.role == role && r.status.as_deref() == Some("running"))?;
        Some((run.last.clone()?, run.instance.clone()?))
    }

    pub(super) fn render(
        &self,
        id: &str,
        title: &str,
        open: bool,
        drive: &Drive,
        cx: &mut Context<Browser>,
    ) -> AnyElement {
        let mut panel = div().flex().flex_col().gap_2().py_2();
        if self.journal.is_none() || !self.role_folders {
            panel = panel.child("Some task actions are unavailable. Update Butler on this computer with remuda mod upgrade butler.");
        }
        for warning in &self.warnings {
            panel = panel.child(div().text_color(rgb(0xeab96d)).child(warning.clone()));
        }
        let mut count = 0usize;
        let mut control = |operation: Operation, values: Vec<String>, cx: &mut Context<Browser>| {
            let task = id.to_owned();
            count += 1;
            styled_action_button(Button::new(("task-control", count)))
                .debug_selector(move || format!("task-{}-{count}", operation.verb))
                .child(operation.label)
                .disabled(drive.directory_pending())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(d) = &mut this.drive {
                        d.task_editor = Some(Editor::new(
                            task.clone(),
                            operation,
                            values.clone(),
                            window,
                            cx,
                        ));
                    }
                    cx.notify();
                }))
        };
        if let Some(editor) = drive.task_editor.as_ref().filter(|e| e.id == id) {
            return panel.child(editor.render(drive, cx)).into_any_element();
        }
        if let Some(q) = &self.inquiry {
            let heading = match (open && q.current, q.pending()) {
                (false, _) => "Earlier writer question · Read only",
                (true, true) => "Your decision needed",
                (true, false) => "Answer recorded",
            };
            panel = panel
                .child(div().text_color(rgb(theme().muted)).child(heading))
                .child(q.context());
            if let Some(answer) = &q.answer {
                panel = panel.child(format!("Your answer · {answer}"));
                if open
                    && q.current
                    && self.awaiting_reply()
                    && !self.blocker.as_ref().is_some_and(Blocker::pending)
                {
                    panel = panel.child("Writer’s turn · No automatic restart");
                }
            } else if open && q.pending() {
                panel = panel.child(control(
                    RESOLVE,
                    vec![String::new(), q.question.clone()],
                    cx,
                ));
            }
        }
        if let Some(b) = &self.blocker {
            let heading = match (open && b.current, b.pending()) {
                (false, _) => "Earlier blocker · Read only",
                (true, true) => b.owner.label(),
                (true, false) => "Blocker cleared",
            };
            panel = panel
                .child(div().text_color(rgb(theme().muted)).child(heading))
                .child(b.context());
            if let Some(text) = &b.resolution {
                panel = panel.child(format!("Resolution · {text}"));
            } else if open && b.actionable() {
                panel = panel.child(control(UNBLOCK, vec![String::new(), b.blocker.clone()], cx));
            }
        }
        if let Some(thread) = &self.conversation {
            return thread
                .render(panel, open, self, &mut control, cx)
                .into_any_element();
        }
        if let Some(proposal) = &self.proposal {
            return proposal.render(panel, &mut control, cx).into_any_element();
        }
        if self.local_title {
            panel = panel.child(control(
                op("rename", "Rename on this computer", &["Private task name"]),
                vec![title.to_owned()],
                cx,
            ));
        }
        if let Some(d) = &self.delivery {
            panel = panel.child(d.request.clone());
            let request = d.request.clone();
            panel = panel.child(
                action_button("task-copy-request", "Copy saved request").on_click(cx.listener(
                    move |_, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(request.clone()));
                    },
                )),
            );
            if d.ready && open {
                panel = panel.child(control(DELIVER, vec![d.ticket.clone()], cx));
            } else if d.failed {
                panel=panel.child("Startup problem. Check the session and Inbox before retrying. Your request is saved here.");
            } else {
                panel=panel.child("Delivery unconfirmed. Refresh after startup or check the session and Inbox before retrying.");
            }
        }
        for result in &self.outcomes {
            panel = panel.child(result.clone());
        }
        if open
            && self.restore_team
            && self
                .team
                .as_ref()
                .is_some_and(|t| t.roles.len() > 1 || t.roles.iter().any(|s| self.fresh(&s.role)))
        {
            let fresh = self
                .team
                .iter()
                .flat_map(|t| &t.roles)
                .filter(|s| self.fresh(&s.role))
                .map(|s| s.role.clone())
                .collect();
            panel = panel.child(control(restore::SELECT, fresh, cx));
        }
        if let Some(journal) = &self.journal {
            panel = journal.render(panel, self, open, &mut control, cx);
        }
        if open && self.flow {
            panel = panel.child(control(
                op(
                    "remember",
                    "Save guidance on this computer",
                    &[
                        "Use for (e.g. Workshop)",
                        "Only this instruction will be saved",
                    ],
                ),
                vec![],
                cx,
            ));
        }
        if open && self.flow {
            if let Some(version) = self
                .team
                .as_ref()
                .filter(|team| {
                    team.roles.len() == 2
                        && team.roles.iter().all(|r| {
                            r.peers == "-"
                                && matches!(
                                    (r.role.as_str(), r.report.as_str()),
                                    ("assistant", "-") | ("reviewer", "assistant")
                                )
                        })
                })
                .and_then(|team| team.version.clone())
            {
                panel = panel.child(control(
                    op(
                        "method",
                        "Save writer and reviewer",
                        &["Name", "Writer instruction", "Reviewer instruction"],
                    ),
                    vec![
                        "Write and review".into(),
                        "Prepare a draft and revise it on request.".into(),
                        "Check the selected draft and report corrections.".into(),
                        version,
                    ],
                    cx,
                ));
            }
        }
        let solo = self.solo();
        if open && solo && self.executions.is_empty() && self.bindings.is_empty() {
            panel = panel.child(control(
                START,
                vec![String::new(), "codex".into(), title.into()],
                cx,
            ));
        }
        let expanded = drive.team_options_for.as_deref() == Some(id);
        if open {
            let task = id.to_owned();
            let label = if expanded {
                if solo {
                    "Hide team options"
                } else {
                    "Hide guidance"
                }
            } else {
                if solo {
                    "Team and guidance…"
                } else {
                    "Local guidance…"
                }
            };
            panel = panel.child(
                action_button("task-team-options", label)
                    .disabled(drive.directory_pending())
                    .on_click(cx.listener(move |browser, _, _, cx| {
                        if let Some(drive) = &mut browser.drive {
                            drive.team_options_for = (!expanded).then(|| task.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        if let Some(team) = self.team.as_ref().filter(|_| !solo || expanded || !open) {
            if open {
                let defaults = vec![
                    String::new(),
                    "codex".into(),
                    "default".into(),
                    "-".into(),
                    "-".into(),
                ];
                panel = panel.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(control(SEAT, defaults, cx))
                        .child(control(LINK, vec![], cx))
                        .child(control(OFFER, vec![], cx))
                        .child(control(NOTE, vec![], cx)),
                );
            }
            if let Some(lib) = self.library.as_ref().filter(|_| expanded) {
                if open && !team.roles.is_empty() {
                    panel=panel.child("Local guidance · product and process reach all roles. Role rules reach that role only.");
                    let available = lib.iter().filter(|rule| {
                        !team.guidance.iter().any(|r| r.scope == rule.scope)
                            && rule
                                .scope
                                .strip_prefix("role:")
                                .is_none_or(|role| team.roles.iter().any(|s| s.role == role))
                    });
                    for rule in team.guidance.iter().chain(available) {
                        let used = team.guidance.iter().any(|r| r.id == rule.id);
                        let label = format!("{} · {} · {}", rule.scope, rule.label, rule.body);
                        panel = panel.child(label.clone()).child(control(
                            op(
                                "configure",
                                if used {
                                    "Remove from this task"
                                } else {
                                    "Use on next launch"
                                },
                                &[],
                            ),
                            vec![
                                rule.id.clone(),
                                team.version.clone().unwrap_or_else(|| "-".into()),
                                label,
                            ],
                            cx,
                        ));
                    }
                }
            }
            if let Some(guide) = &team.instructions {
                panel = panel
                    .child(format!(
                        "{} · {}",
                        team.pattern.as_deref().unwrap_or("Custom team"),
                        team.guide.as_deref().unwrap_or("Project")
                    ))
                    .child(guide.clone());
            }
            if let (Some(pattern), Some(guide)) = (&team.pattern_hash, &team.guide_hash) {
                panel = panel.child(div().text_xs().child(format!(
                    "Saved versions · team {:.10} · project {:.10}",
                    pattern, guide
                )));
            }
            if !team.roles.is_empty() {
                panel = panel.child("↑ Reports to     ↔ Collaborates with");
            }
            for (depth, seat) in team.hierarchy() {
                let mut row = div()
                    .ml(px(10.0 * depth.min(5) as f32))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(theme().muted))
                    .child(format!(
                        "{}   ·   {} / {}",
                        seat.role, seat.kind, seat.model
                    ))
                    .child(format!(
                        "↑ {}     ↔ {}",
                        if seat.report == "-" {
                            "Butler"
                        } else {
                            &seat.report
                        },
                        seat.peers
                    ))
                    .child(seat.prompt.clone());
                if open {
                    let values = vec![
                        seat.role.clone(),
                        seat.kind.clone(),
                        seat.model.clone(),
                        seat.report.clone(),
                        seat.peers.clone(),
                        seat.prompt.clone(),
                        seat.skill.clone().unwrap_or_default(),
                    ];
                    let dir = vec![
                        seat.role.clone(),
                        String::new(),
                        seat.kind.clone(),
                        seat.model.clone(),
                    ];
                    if self.can_prepare_folder(&seat.role) {
                        row =
                            row.child(control(FOLDER, vec![String::new(), seat.role.clone()], cx));
                    }
                    row = row.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(control(SEAT, values, cx))
                            .child(control(PREPARE, dir.clone(), cx))
                            .child(control(ISOLATE, dir, cx)),
                    );
                }
                panel = panel.child(row);
            }
            if open {
                let mut actions = div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(control(PATTERN, vec![], cx))
                    .child(control(GUIDE, vec![], cx));
                if let Some(version) = team.version.as_ref().filter(|_| self.drafts) {
                    actions = actions.child(control(
                        op(
                            "template",
                            "Save team on this computer",
                            &[
                                "Team name",
                                "Keep prompts for these roles · comma-separated, or - for none",
                            ],
                        ),
                        vec![String::new(), "-".into(), version.clone()],
                        cx,
                    ));
                }
                let local = self
                    .methods
                    .iter()
                    .flatten()
                    .next()
                    .map(|m| format!("local:{}", m.id));
                if let Some(pattern) = self.patterns.first().cloned().or(local) {
                    let action = if self.methods.is_some() {
                        Operation {
                            verb: "compose",
                            label: "Preview team and product…",
                            ..APPLY
                        }
                    } else {
                        APPLY
                    };
                    actions = actions.child(control(action, vec![pattern, "-".into()], cx));
                }
                panel = panel.child(actions);
            }
        }
        for (idx, binding) in self.bindings.iter().enumerate() {
            if self.threads {
                panel = panel.child(control(
                    op("thread", "Assignment history", &[]),
                    vec![binding.role.clone()],
                    cx,
                ));
            }
            if let Some(message) = &binding.conversation {
                panel = panel
                    .child(if message.original {
                        "Original request"
                    } else {
                        "Latest message"
                    })
                    .child(message.text.clone());
                if message.truncated {
                    panel = panel.child("Excerpt only. Open Inbox for the full message.");
                } else {
                    let text = message.text.clone();
                    panel = panel.child(
                        styled_action_button(Button::new(("copy-message", idx)))
                            .debug_selector(move || format!("task-copy-{idx}"))
                            .child("Copy message")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    text.clone(),
                                ));
                            })),
                    );
                }
                if open && self.flow && !message.truncated {
                    panel = panel.child(control(
                        op(
                            "remember",
                            "Reuse part of this message",
                            &["Use for", "Edit to keep only the reusable instruction"],
                        ),
                        vec![String::new(), message.text.clone()],
                        cx,
                    ));
                }
                if let Some(journal) = self.journal.as_ref().filter(|_| open) {
                    if let Some(source) = &message.source {
                        if message.text.len() <= 4096 && !message.truncated {
                            panel = panel.child(control(
                                CHOOSE,
                                journal.mail_choice(&binding.role, source),
                                cx,
                            ));
                        }
                        if self.drafts {
                            panel = panel.child(control(
                                EXCERPT,
                                excerpt_args(&message.text, &journal.ticket, &binding.role, source),
                                cx,
                            ));
                        }
                    }
                    let copy = Operation {
                        label: "Use as private note",
                        ..RECORD
                    };
                    panel = panel.child(control(
                        copy,
                        vec![message.text.clone(), journal.ticket.clone()],
                        cx,
                    ));
                }
            }
            panel = panel
                .child(format!("{} · assigned to {}", binding.role, binding.member))
                .child(binding.summary.clone());
        }
        for run in &self.executions {
            let w = &run.workspace;
            let mut row = div()
                .flex()
                .flex_col()
                .gap_1()
                .py_2()
                .child(format!("{} · {} / {}", run.role, w.kind, w.model))
                .child(w.dir.clone())
                .child(format!("{} · {}", w.branch, w.head));
            if let Some(parent) = &run.launched_by {
                row = row.child(format!("Supervisor at launch · {parent}"));
            }
            if run.changed {
                row = row
                    .child("Launch settings changed since the last run. Review before restarting.");
            }
            if let Some(reason) = &run.recovery {
                row = row.child(reason.clone());
            }
            if let Some(alias) = &run.last {
                row = row.child(format!(
                    "{} · {}",
                    alias,
                    run.status.as_deref().unwrap_or("Check status")
                ));
            }
            if let Some(member) = &run.executor {
                row = row.child(format!("Running as {member}"));
            }
            let args = vec![run.role.clone(), run.revision.clone()];
            if !open && !w.archived && self.warnings.is_empty() {
                row = row.child(if w.owned {
                    "Only a clean, dedicated worktree can be archived."
                } else {
                    "The folder and its files will stay in place."
                });
                row = row.child(control(RETIRE, args, cx));
            } else if let (true, Some(attempt)) = (open, &run.attempt) {
                row=row.child("Check whether the previous launch is still live. This does not start another session.")
                    .child(control(RECONCILE,vec![run.role.clone(),attempt.clone()],cx));
            } else if open && w.archived {
                row = row.child(control(RESTORE, args, cx));
            } else if let (true, Some(approval)) = (
                open && run.recovery.is_none() && run.instance.is_none(),
                &run.approval,
            ) {
                row = row.child(control(
                    RESUME,
                    vec![run.role.clone(), approval.clone()],
                    cx,
                ));
            }
            panel = panel.child(row);
        }
        panel.into_any_element()
    }
}

#[test]
fn continuing_requires_the_matching_live_execution() {
    let page:Page=serde_json::from_str(r#"{"id":"a","title":"Setup","state":"open","roles":[],"files":[],
        "executions":[{"role":"assistant","revision":"r","workspace":{"dir":"/work","kind":"codex","model":"default","branch":"","head":""},
        "status":"running","last":"task-alias","instance":"new"}]}"#).unwrap();
    let change = |id: &str, op, role: &str| Action::Change(id.into(), op, vec![role.into()]);
    assert_eq!(
        change("a", START, "").target(&page),
        Some(("task-alias".into(), "new".into()))
    );
    assert!(change("b", RESUME, "assistant").target(&page).is_none());
    assert!(change("a", RESUME, "other").target(&page).is_none());
    assert!(change("a", NOTE, "assistant").target(&page).is_none());
}

#[test]
fn collaboration_toggles_without_altering_the_manager() {
    assert_eq!(edge_choice(false, "dev", "lead"), "lead");
    assert_eq!(edge_choice(true, "dev", "lead"), "dev,lead");
    assert_eq!(edge_choice(true, "dev,lead", "dev"), "lead");
    assert_eq!(edge_choice(true, "lead", "lead"), "-");
}

#[test]
fn ordinary_folders_require_capability_and_preserve_git_workspaces() {
    assert!(!Continuity::default().can_prepare_folder("review"));
    let state:Continuity=serde_json::from_str(r#"{"role_folders":true,"executions":[
        {"role":"dev","revision":"1","status":"inactive","workspace":{"kind":"codex","dir":"repo","head":"abc","branch":"main","model":"default"}},
        {"role":"lead","revision":"2","status":"running","workspace":{"kind":"codex","dir":"docs","head":"local","branch":"folder","model":"default","folder":true}}
    ]}"#).unwrap();
    assert!(!state.can_prepare_folder("dev"));
    assert!(!state.can_prepare_folder("lead"));
    assert!(state.can_prepare_folder("review"));
}

#[test]
fn team_with_roles_stays_visible_before_any_agent_starts() {
    let task: Continuity = serde_json::from_str(
        r#"{"team":{"roles":[{
        "role":"reviewer","kind":"codex","model":"default",
        "report":"-","peers":"-","prompt":"Review"
    }]}}"#,
    )
    .unwrap();
    assert!(!task.solo());
}

#[test]
fn writer_answer_keeps_the_exact_question_key() {
    let mut values = vec!["Use Friday".to_owned()];
    RESOLVE.prepare(&[String::new(), "question-a".to_owned()], &mut values);
    assert_eq!(values, ["question-a", "Use Friday"]);
    for (current, answer, pending) in [
        (false, None, false),
        (true, None, true),
        (true, Some("Friday"), false),
    ] {
        let q: Inquiry = serde_json::from_value(serde_json::json!({
            "question":"question-a","body":"Which day?","evidence":"Calendar",
            "current":current,"answer":answer
        }))
        .unwrap();
        assert_eq!(q.pending(), pending);
    }
}

#[test]
fn only_the_current_operator_blocker_can_be_cleared_from_the_editor() {
    for (owner, current, resolution, enabled) in [
        ("operator", true, None, true),
        ("writer", true, None, false),
        ("operator", false, None, false),
        ("operator", true, Some("Uploaded"), false),
    ] {
        let c: Continuity = serde_json::from_value(serde_json::json!({"blocker":{
            "blocker":"b","owner":owner,"current":current,"reason":"Missing",
            "requirement":"Upload","resolution":resolution
        }}))
        .unwrap();
        assert_eq!(
            c.response_context(UNBLOCK, Some(&"b".into())).is_some(),
            enabled
        );
        assert!(c.response_context(UNBLOCK, Some(&"stale".into())).is_none());
        assert!(c.response_context(RESOLVE, Some(&"b".into())).is_none());
    }
}
