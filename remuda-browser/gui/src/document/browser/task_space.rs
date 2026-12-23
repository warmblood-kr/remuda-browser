//! Task navigation uses the same local caller attribution as the Butler CLI.
//! Never dispatch on an SSH, paired, or peer connection.
pub(super) mod continuity;
use super::*;
use gpui::Focusable;

#[derive(Clone)]
pub(super) enum Action {
    Index,
    Create(String),
    Begin(String, String, String, String),
    Change(String, continuity::Operation, Vec<String>),
    Upload(String, std::path::PathBuf),
    Inspect(String),
    Older(String, String),
    Complete(String),
    Reopen(String),
}

#[derive(serde::Deserialize)]
pub(super) struct Choice {
    id: String,
    category: String,
    label: String,
    body: String,
}

#[derive(serde::Deserialize)]
pub(super) struct Item {
    id: String,
    title: String,
    state: Option<String>,
    progress: Option<String>,
    answer: Option<Answer>,
    #[serde(default)]
    waiting: bool,
    #[serde(default)]
    work_started: bool,
    #[serde(default)]
    needs_decision: bool,
    blocked_by: Option<continuity::Owner>,
    #[serde(default)]
    block_cleared: bool,
    #[serde(default)]
    writer_next: bool,
    #[serde(default)]
    check_delivery: bool,
    #[serde(default)]
    launch_failed: bool,
    #[serde(default)]
    chosen: bool,
}

#[derive(serde::Deserialize)]
struct Answer {
    role: String,
    message: String,
    count: usize,
}

impl Item {
    fn destination(&self) -> (String, Action) {
        let id = self.id.clone();
        let mut parts = Vec::new();
        if let Some(state) = self.state.as_deref().filter(|state| *state != "open") {
            parts.push(state);
        }
        if self.needs_decision || self.blocked_by.is_some() {
            if self.needs_decision {
                parts.push("Your decision needed");
            }
            if let Some(owner) = self.blocked_by {
                parts.push(owner.label());
            }
        } else if self.block_cleared {
            parts.push("Blocker cleared · Awaiting reply");
        } else if self.writer_next {
            parts.push("Answer recorded · Writer’s turn");
        } else if self.check_delivery {
            if self.launch_failed {
                parts.push("Startup problem");
            }
            parts.push("Check request delivery");
        } else if self.waiting && !self.chosen && self.answer.is_none() {
            parts.push(if self.work_started {
                "Writer reported starting · Awaiting reply"
            } else {
                "Request sent · Awaiting reply"
            });
        }
        if self.chosen {
            parts.push("Result chosen");
        }
        if let Some(progress) = self.progress.as_deref() {
            parts.push(progress);
        }
        if parts.is_empty() && self.answer.is_none() && self.state.is_some() {
            parts.push("open");
        }
        parts.push(&id);
        let status = parts.join(" · ");
        if self.needs_decision || self.blocked_by.is_some() {
            return (status, Action::Inspect(id));
        }
        if let Some(a) = &self.answer {
            let action = Action::Change(
                id,
                continuity::op("draft", "Open reply", &[]),
                vec![a.role.clone(), a.message.clone()],
            );
            return (
                format!(
                    "{} · {} new {} · {status}",
                    a.role,
                    a.count,
                    if a.count == 1 { "reply" } else { "replies" }
                ),
                action,
            );
        }
        (status, Action::Inspect(id))
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(super) enum Page {
    Index {
        tasks: Vec<Item>,
        start_ticket: Option<String>,
        #[serde(default)]
        choices: Vec<Choice>,
    },
    Detail {
        id: String,
        title: String,
        state: String,
        files: Vec<String>,
        roles: Vec<String>,
        #[serde(flatten)]
        continuity: Box<continuity::Continuity>,
    },
}

fn checked_id(id: &str) -> Result<&str, String> {
    if id.len() == 26
        && id
            .bytes()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
    {
        Ok(id)
    } else {
        Err("Invalid task identifier".into())
    }
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
const BROWSE_TIMEOUT: &str = "Tasks timed out. Refresh Tasks to check again.";
#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
const BROWSE_DENIED: &str = "Access denied. Check local operator and daemon permissions.";

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
fn browse_error(reason: String) -> String {
    let message = reason.to_ascii_lowercase();
    if message.contains("no such package: butler") {
        return "Butler is not installed. Install Butler on this computer to open Tasks.".into();
    }
    if message.contains("commands-only activation unsupported") {
        return "Update Remuda and Butler to open Tasks without starting an agent.".into();
    }
    if [
        "permission denied",
        "access denied",
        "operation not permitted",
        "requires the local operator",
        "unknown butler caller",
    ]
    .iter()
    .any(|s| message.contains(s))
    {
        return BROWSE_DENIED.into();
    }
    reason
}

impl Action {
    fn inspect_at(id: &str, before: Option<&str>) -> Self {
        match before {
            Some(key) => Self::Older(id.into(), key.into()),
            None => Self::Inspect(id.into()),
        }
    }

    pub(super) fn target(&self, page: &Page) -> Option<(String, String)> {
        let Self::Change(id, op, values) = self else {
            return None;
        };
        let Page::Detail {
            id: current,
            state,
            continuity,
            ..
        } = page
        else {
            return None;
        };
        if id != current || state != "open" {
            return None;
        }
        match op.verb {
            "start" => continuity.target("assistant"),
            "resume" => continuity.target(values.first()?),
            _ => None,
        }
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn is_browse(&self) -> bool {
        matches!(self, Self::Index | Self::Inspect(_) | Self::Older(..))
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn command(&self) -> Result<String, String> {
        let args = match self {
            Self::Change(id, op, values) => {
                let mut args = vec![
                    remuda::mcp::lua_string(op.verb),
                    remuda::mcp::lua_string(checked_id(id)?),
                ];
                for value in values {
                    if value.is_empty() || value.len() > 4096 || value.contains('\0') {
                        return Err(
                            "Complete all fields. Use - for no reporting or collaboration links."
                                .into(),
                        );
                    }
                    args.push(remuda::mcp::lua_string(value));
                }
                args.join(",")
            }
            Self::Begin(ticket, kind, text, rule) => {
                if (!matches!(kind.as_str(), "codex" | "claude" | "opencode")
                    && checked_id(kind).is_err())
                    || text.trim().is_empty()
                    || text.len() > 4096
                    || text.contains('\0')
                {
                    return Err("Enter a request up to 4096 bytes.".into());
                }
                if rule != "-" {
                    checked_id(rule)?;
                }
                format!(
                    "'begin','{}','{}',{},'{rule}'",
                    checked_id(ticket)?,
                    kind,
                    remuda::mcp::lua_string(text)
                )
            }
            Self::Create(title) => {
                if title.trim().is_empty()
                    || title.len() > 240
                    || title.chars().any(char::is_control)
                {
                    return Err("Enter a task title up to 240 bytes.".into());
                }
                format!("'create',{}", remuda::mcp::lua_string(title))
            }
            Self::Index => "'browse'".into(),
            Self::Older(id, before) => {
                format!("'browse','{}','{}'", checked_id(id)?, checked_id(before)?)
            }
            Self::Inspect(id) | Self::Upload(id, _) => format!("'browse','{}'", checked_id(id)?),
            Self::Complete(id) => format!("'complete','{}'", checked_id(id)?),
            Self::Reopen(id) => format!("'reopen','{}'", checked_id(id)?),
        };
        let setup = if self.is_browse() {
            include_str!("task_space/browse.lua")
        } else {
            ""
        };
        Ok(format!(
            "{setup}\nreturn remuda._dispatch_extension_command('butler', {{'task',{args}}}, {{}})"
        ))
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn request(&self) -> Result<String, String> {
        use remuda_core::protocol::Request;
        let request = Request::Eval {
            code: self.command()?,
            name: Some("=remuda mod command".into()),
        };
        // Launch can wait for the agent readiness check. Background Task reads and launch
        // requests get a bounded deadline. A missing response never triggers replay.
        let result = if self.is_browse()
            || matches!(self, Self::Begin(..))
            || matches!(self,Self::Change(_,op,_) if matches!(op.verb,"start"|"resume"|"pickup"|"fresh"|"activate"|"deliver"|"reviewer"))
        {
            remuda_client_core::local::request_with_timeout(
                remuda::distribution::BUILD_VERSION,
                &remuda_client_core::ipc::socket_path("default"),
                &request,
                Duration::from_secs(30),
            )
        } else {
            DeliveryConnection::Local.request(&request)
        };
        self.response(result)
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn response(
        &self,
        result: std::io::Result<remuda_core::protocol::Response>,
    ) -> Result<String, String> {
        use remuda_core::protocol::Response;
        match result {
            Ok(Response::Value(output)) => Ok(output),
            Ok(Response::Error(reason)) if self.is_browse() => Err(browse_error(reason)),
            Err(error) if self.is_browse() && error.kind() == std::io::ErrorKind::TimedOut => {
                Err(BROWSE_TIMEOUT.into())
            }
            Err(error)
                if self.is_browse() && error.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                Err(BROWSE_DENIED.into())
            }
            Ok(Response::Error(reason)) => Err(reason),
            _ => Err("Task result unavailable. Refresh to check its state.".into()),
        }
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn resume_selected(id: &str, values: &[String]) -> Result<DriveResult, String> {
        let (roles, remainder) = values.as_chunks::<3>();
        if roles.is_empty() || roles.len() > 16 || !remainder.is_empty() {
            return Err("Select prepared roles first.".into());
        }
        let mut outcomes = Vec::new();
        for args in roles {
            let command = if args[2] == "fresh" {
                Self::Change(
                    id.into(),
                    continuity::op("fresh", "Start", &[]),
                    args[..2].to_vec(),
                )
            } else {
                Self::Change(id.into(), continuity::restore::ACTIVATE, args.to_vec())
            };
            match command.request() {
                Ok(alias) => outcomes.push(format!("{} · {alias}", args[0])),
                Err(reason) => {
                    outcomes.push(format!(
                        "{} · {reason} · Check this role before retrying.",
                        args[0]
                    ));
                    if args[2] != "fresh" || reason.starts_with("Task result unavailable") {
                        outcomes.push("Later roles were not started.".into());
                        break;
                    }
                }
            }
        }
        let body = Self::Inspect(id.into()).request()?;
        let mut page: Page =
            serde_json::from_str(&body).map_err(|_| "Refresh to check the team.")?;
        if let Page::Detail { continuity, .. } = &mut page {
            continuity.outcomes = outcomes;
        }
        Ok(DriveResult::Tasks(page))
    }

    pub(super) fn run(self, source: &DriveSource) -> Result<DriveResult, String> {
        #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
        if matches!(source, DriveSource::Local) {
            if let Self::Change(id, op, values) = &self {
                if op.verb == continuity::restore::SELECT.verb {
                    return Self::resume_selected(id, values);
                }
            }
            let result = self.request()?;
            let body = match self {
                Self::Upload(id, path) => {
                    let page: Page =
                        serde_json::from_str(&result).map_err(|_| "Cannot verify task status.")?;
                    if !matches!(page,Page::Detail{id:ref current,ref state,..} if current==&id && state=="open")
                    {
                        return Err("Reopen the task before uploading.".into());
                    }
                    let version =
                        remuda_client_core::new_request_id().map_err(|e| e.to_string())?;
                    source.upload(
                        &path,
                        Some(&format!("remuda:///tasks/{id}/artifacts/{version}")),
                    )?;
                    Self::Inspect(id).request()?
                }
                Self::Change(_, op, _) if matches!(op.verb, "compose" | "thread" | "draft") => {
                    result
                }
                Self::Change(id, _, _) | Self::Complete(id) | Self::Reopen(id) => {
                    Self::Inspect(id).request()?
                }
                Self::Begin(ticket, ..) => {
                    let id = checked_id(result.trim())?.to_owned();
                    let inspect = Self::Inspect(id.clone());
                    let deadline = std::time::Instant::now() + Duration::from_secs(42);
                    loop {
                        let body = inspect.request()?;
                        let Ok(Page::Detail {
                            id: actual,
                            continuity,
                            state,
                            ..
                        }) = serde_json::from_str(&body)
                        else {
                            break body;
                        };
                        let Some(d) = continuity.delivery else {
                            break body;
                        };
                        if id != actual || state != "open" || d.ticket != ticket || d.failed {
                            break body;
                        }
                        if d.ready {
                            Self::Change(id, continuity::DELIVER, vec![ticket]).request()?;
                            break inspect.request()?;
                        }
                        if std::time::Instant::now() >= deadline {
                            break body;
                        }
                        std::thread::sleep(Duration::from_millis(850));
                    }
                }
                Self::Create(_) => {
                    let id = checked_id(result.split_whitespace().next().unwrap_or_default())?;
                    Self::Inspect(id.to_owned()).request()?
                }
                _ => result,
            };
            let page = serde_json::from_str(&body)
                .map_err(|_| "Tasks require a compatible running Butler.")?;
            return Ok(DriveResult::Tasks(page));
        }
        let _ = source;
        Err("Tasks require a local connection.".into())
    }
}

impl Drive {
    pub(super) fn offer_first_task(&mut self, window: &mut Window, cx: &mut Context<Browser>) {
        let Some(Page::Index {
            tasks,
            start_ticket: Some(_),
            ..
        }) = &self.tasks
        else {
            return;
        };
        if tasks.is_empty() && self.task_title.is_none() {
            self.task_title = Some(cx.new(|cx| {
                gpui_kit::base::input::InputState::new(window, cx)
                    .placeholder("What would you like to do?")
            }));
        }
    }

    // Never compete with manual navigation or replay the request.
    pub(super) fn watch_task(&mut self, now: std::time::Instant) {
        if self.error.is_some()
            || self.task_editor.is_some()
            || self.pending_action().is_some()
            || self.task_title.is_some()
        {
            return;
        }
        let next = match &self.tasks {
            Some(Page::Detail {
                id,
                state,
                continuity,
                ..
            }) if state == "open"
                && continuity.proposal.is_none()
                && continuity.conversation.is_none()
                && continuity.awaiting_reply() =>
            {
                Some(id)
            }
            Some(Page::Index {
                tasks,
                start_ticket: Some(_),
                ..
            }) if tasks.iter().any(|t| t.waiting) => None,
            _ => return,
        };
        let due = self.watch_due.get_or_insert(now + Duration::from_secs(5));
        if now < *due {
            return;
        }
        // Avoid repeatedly reading the artifact inventory for a long wait.
        self.watch_count = self.watch_count.saturating_add(1);
        *due = now + Duration::from_secs(if self.watch_count <= 12 { 5 } else { 30 });
        let action =
            DriveAction::Tasks(next.map_or(Action::Index, |id| Action::Inspect(id.clone())));
        let worker = &mut self.opens[0];
        self.call = self.call.wrapping_add(1);
        if worker.actions.try_send((self.call, action.clone())).is_ok() {
            worker.pending = Some((self.call, action));
            self.watching = Some(self.call);
        }
    }
}
impl Browser {
    pub(crate) fn task_tab(&self) -> Option<bool> {
        self.access
            .local_tasks()
            .then(|| self.drive.as_ref().is_some_and(|d| d.tasks.is_some()))
    }

    pub(crate) fn select_task_surface(&mut self, tasks: bool) {
        if !self.access.local_tasks() {
            return;
        }
        let Some(drive) = &mut self.drive else { return };
        if drive.directory_pending() {
            return;
        }
        if tasks {
            if drive.tasks.is_none() {
                drive.tasks = drive.parked_tasks.take();
                if drive.tasks.is_none() {
                    drive.send(DriveAction::Tasks(Action::Index));
                }
            }
        } else if drive.tasks.is_some() {
            drive.parked_tasks = drive.tasks.take();
        }
    }

    pub(crate) fn task_target(&self) -> Option<&(String, String, std::time::Instant)> {
        self.drive.as_ref()?.task_target.as_ref()
    }
    #[cfg(test)]
    pub(crate) fn queue_task_fixture(&mut self, instance: &str) {
        self.drive.as_mut().unwrap().task_target = Some((
            "assistant".into(),
            instance.into(),
            std::time::Instant::now(),
        ));
    }
    pub(crate) fn clear_task_target(&mut self) {
        if let Some(drive) = &mut self.drive {
            drive.task_target = None;
        }
    }

    pub(super) fn task_button(
        &self,
        key: &'static str,
        label: &'static str,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Button {
        action_button(key, label)
            .disabled(
                self.drive
                    .as_ref()
                    .is_none_or(|drive| drive.directory_pending() || drive.task_editor.is_some()),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(drive) = &mut this.drive {
                    drive.send(DriveAction::Tasks(action.clone()));
                }
                cx.notify();
            }))
    }

    pub(super) fn tasks_view(
        &self,
        page: &Page,
        drive: &Drive,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut bar = div()
            .flex()
            .gap_1()
            .child(
                action_button("back-drive", "Drive")
                    .disabled(drive.directory_pending())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(drive) = &mut this.drive {
                            drive.parked_tasks = drive.tasks.take();
                            drive.error = None;
                            drive.refresh();
                        }
                        cx.notify();
                    })),
            )
            .child(self.task_button("task-index", "Tasks", Action::Index, cx));
        let page_key = match page {
            Page::Detail { continuity, .. } => continuity.cursors().0.unwrap_or("latest"),
            Page::Index { .. } => "index",
        };
        let mut list = div()
            .id(gpui::SharedString::from(format!("task-list-{page_key}")))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .text_sm();
        match page {
            Page::Index {
                tasks,
                start_ticket,
                choices,
            } => {
                if let Some(input) = &drive.task_title {
                    let input = input.clone();
                    if matches!(
                        drive.pending_action(),
                        Some(DriveAction::Tasks(Action::Begin(..)))
                    ) {
                        list = list.child("Starting your task… Waiting for agent registration.");
                    }
                    list = list.child(
                        div()
                            .flex_none()
                            .h(px(38.))
                            .child(crate::widgets::editing::text_field(&input, false)),
                    );
                    if let Some(ticket) = start_ticket {
                        list = list.child(
                            "New local folder · Request stays out of the shared Drive title",
                        );
                        let more = drive.task_more;
                        list = list.child(
                            action_button(
                                "task-settings",
                                if more {
                                    "Hide options"
                                } else {
                                    "Agent, guidance and team…"
                                },
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(d) = &mut this.drive {
                                        d.task_more = !more
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                        for (i, item) in choices.iter().enumerate().filter(|(_, item)| {
                            item.category == "rule"
                                && (more || drive.task_rule.as_ref() == Some(&item.id))
                        }) {
                            let id = item.id.clone();
                            let selected = drive.task_rule.as_ref() == Some(&id);
                            list = list.child(
                                styled_action_button(Button::new(("use-rule", i)))
                                    .child(format!(
                                        "{} · {}",
                                        if selected {
                                            "Remove for this request"
                                        } else {
                                            "Use guidance"
                                        },
                                        item.label
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(d) = &mut this.drive {
                                            d.task_rule = (!selected).then(|| id.clone());
                                        }
                                        cx.notify();
                                    })),
                            );
                            if selected {
                                list = list.child(item.body.clone());
                            }
                        }
                        let launch = |button: Button, kind: String, cx: &mut Context<Browser>| {
                            let ticket = ticket.clone();
                            let field = input.clone();
                            button
                                .disabled(drive.directory_pending())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let request = field.read(cx).value().trim().to_owned();
                                    if let Some(d) = &mut this.drive {
                                        if !d.directory_pending() {
                                            d.send(DriveAction::Tasks(Action::Begin(
                                                ticket.clone(),
                                                kind.clone(),
                                                request,
                                                d.task_rule.clone().unwrap_or_else(|| "-".into()),
                                            )));
                                        }
                                    }
                                    cx.notify();
                                }))
                        };
                        for (key, label, kind) in [
                            ("begin-codex", "Start with Codex", "codex"),
                            ("begin-claude", "Claude Code", "claude"),
                            ("begin-opencode", "OpenCode", "opencode"),
                        ] {
                            if more || kind == "codex" {
                                list =
                                    list.child(launch(action_button(key, label), kind.into(), cx));
                            }
                        }
                        for (i, method) in choices
                            .iter()
                            .enumerate()
                            .filter(|(_, item)| more && item.category == "method")
                        {
                            if let Some(preview) = continuity::method_preview(&method.body) {
                                list=list.child(div().mt_2().child(preview))
                                .child("Two new folders. Only the writer gets your request. Send a draft for review when ready.")
                                .child(launch(styled_action_button(Button::new(("use-method",i))).child(format!("Start both · {}",method.label)),method.id.clone(),cx));
                            }
                        }
                    }
                    if start_ticket.is_none() || drive.task_more {
                        list = list.child("Or publish the text as a shared Drive title without starting an agent").child(
                        action_button("task-create", "Create shared title")
                            .disabled(drive.directory_pending())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let name = input.read(cx).value().trim().to_owned();
                                if let Some(drive) = &mut this.drive {
                                    drive.send(DriveAction::Tasks(Action::Create(name)));
                                }
                                cx.notify();
                            })),
                    );
                    }
                } else {
                    bar = bar.child(
                        action_button("new-task", "New task")
                            .disabled(drive.directory_pending())
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(drive) = &mut this.drive {
                                    let quick = matches!(
                                        drive.tasks,
                                        Some(Page::Index {
                                            start_ticket: Some(_),
                                            ..
                                        })
                                    );
                                    let field = cx.new(|cx| {
                                        gpui_kit::base::input::InputState::new(window, cx)
                                            .placeholder(if quick {
                                                "What would you like to do?"
                                            } else {
                                                "Task title"
                                            })
                                    });
                                    field.read(cx).focus_handle(cx).focus(window, cx);
                                    drive.task_title = Some(field);
                                }
                                cx.notify();
                            })),
                    );
                }
                if tasks.is_empty() {
                    list = list.child("No tasks yet.");
                }
                for (i, item) in tasks.iter().enumerate() {
                    let id = item.id.clone();
                    if checked_id(&id).is_err() {
                        continue;
                    }
                    let (status, action) = item.destination();
                    list = list.child(
                        div()
                            .id(("task", i))
                            .debug_selector(move || format!("task-card-{i}"))
                            .p_2()
                            .cursor_pointer()
                            .hover(|el| el.bg(rgb(theme().control_hover)))
                            .child(item.title.clone())
                            .child(div().text_xs().text_color(rgb(theme().muted)).child(status))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(drive) = &mut this.drive {
                                    drive.send(DriveAction::Tasks(action.clone()));
                                }
                                cx.notify();
                            })),
                    );
                }
            }
            Page::Detail {
                id,
                title,
                state,
                files,
                roles,
                continuity,
            } => {
                let (before, older) = continuity.cursors();
                let refresh = Action::inspect_at(id, before);
                bar = bar
                    .flex_wrap()
                    .child(self.task_button("task-refresh", "Refresh", refresh, cx))
                    .child(match state.as_str() {
                        "completed" => self.task_button(
                            "task-reopen",
                            "Reopen",
                            Action::Reopen(id.clone()),
                            cx,
                        ),
                        "open" => self.task_button(
                            "task-complete",
                            "Complete",
                            Action::Complete(id.clone()),
                            cx,
                        ),
                        _ => return div().child("Unknown task state").into_any_element(),
                    });
                if before.is_some() {
                    bar = bar.child(self.task_button(
                        "task-latest",
                        "Latest notes",
                        Action::Inspect(id.clone()),
                        cx,
                    ));
                    list = list.child("Earlier notes · unanswered count covers the whole task");
                }
                if let Some(cursor) = older {
                    bar = bar.child(self.task_button(
                        "task-older",
                        "Older notes",
                        Action::Older(id.clone(), cursor.into()),
                        cx,
                    ));
                }
                list = list
                    .child(div().child(title.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme().muted))
                            .child(id.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme().muted))
                            .child(state.clone()),
                    )
                    .child(continuity.render(id, title, state == "open", drive, cx))
                    .child(div().mt_3().child(format!("Artifacts ({})", files.len())));
                if state == "open" && drive.task_editor.is_none() {
                    list = list.child(
                        action_button("task-upload", "Add artifact")
                            .disabled(self.drive_picker_open || drive.directory_pending())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_drive_upload(window, cx)
                            })),
                    );
                }
                let reviewed = continuity.copies.iter().filter_map(|uri| {
                    let tail = uri.strip_prefix(&format!("remuda:///tasks/{id}/.task/reviews/"))?;
                    let (revision, path) = tail.split_once('/')?;
                    checked_id(revision).ok()?;
                    if path.split('/').any(|s| matches!(s, "" | "." | "..")) {
                        return None;
                    }
                    let label = continuity
                        .result
                        .as_ref()
                        .filter(|r| r.copy == *uri)
                        .map(|r| format!("Chosen file · v{} · decision {}", r.version, r.decision))
                        .unwrap_or_else(|| "Reviewed copy".to_owned());
                    Some((uri, format!("{label} · {path}")))
                });
                let current = files.iter().rev().filter_map(|uri| {
                    Some((
                        uri,
                        uri.strip_prefix(&format!("remuda:///tasks/{id}/artifacts/"))?
                            .to_owned(),
                    ))
                });
                for (i, (uri, name)) in current.chain(reviewed).enumerate() {
                    let target = uri.clone();
                    list = list.child(
                        div()
                            .id(("artifact", i))
                            .py_1()
                            .cursor_pointer()
                            .hover(|el| el.bg(rgb(theme().control_hover)))
                            .child(name.rsplit('/').next().unwrap_or(&name).to_owned())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme().muted))
                                    .truncate()
                                    .child(name.to_owned()),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_drive_link(&target);
                                cx.notify();
                            })),
                    );
                }
                if !roles.is_empty() {
                    list = list.child(div().mt_3().child("Assignments"));
                }
                for row in roles {
                    list = list.child(div().py_1().text_xs().child(row.clone()));
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .when_some(drive.error.clone(), |el, e| {
                el.child(div().text_xs().child(e))
            })
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn task_space_restricts_arguments() {
        assert!(Action::Complete("x');error()--".into()).command().is_err());
        assert!(Action::Reopen("01ARZ3NDEKTSV4RRFFQ69G5FAW".into())
            .command()
            .unwrap()
            .contains("'reopen'"));
    }

    #[test]
    fn a_private_request_requires_valid_choices_and_supports_old_indexes() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        let make = |agent: &str, rule: &str| {
            Action::Begin(id.into(), agent.into(), "워크숍 'test'".into(), rule.into())
        };
        assert!(make("codex", "-").command().unwrap().contains("'begin'"));
        assert!(make(id, id).command().is_ok());
        assert!(make("unknown", id).command().is_err());
        assert!(make("codex", "bad").command().is_err());
        let old: Page = serde_json::from_str(r#"{"tasks":[]}"#).unwrap();
        assert!(matches!(
            old,
            Page::Index {
                start_ticket: None,
                ..
            }
        ));
    }

    #[test]
    fn journal_pages_validate_both_keys_and_support_legacy_details() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        let key = "01ARZ3NDEKTSV4RRFFQ69G5FAX";
        let page = Action::inspect_at(id, Some(key)).command().unwrap();
        assert!(page.contains(&format!("'browse','{id}','{key}'")));
        assert!(Action::Older(id.into(), "bad'".into()).command().is_err());
        assert!(Action::Older("../".into(), key.into()).command().is_err());
        let old = continuity::Continuity::default();
        assert_eq!(old.cursors(), (None, None));
        let current: continuity::Continuity = serde_json::from_value(serde_json::json!({
            "journal":{"ticket":id,"entries":[],"before":key,"older":id}
        }))
        .unwrap();
        assert_eq!(current.cursors(), (Some(key), Some(id)));
    }

    #[test]
    fn returning_task_cards_describe_only_recorded_events() {
        let card = |fields: serde_json::Value| {
            let mut row = serde_json::json!({"id":"a","title":"Release","state":"open"});
            row.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            serde_json::from_value::<Item>(row).unwrap().destination()
        };
        for (data, expected) in [
            (serde_json::json!({}), "open · a"),
            (
                serde_json::json!({"blocked_by":"operator","needs_decision":true}),
                "Your decision needed · Blocked · Your turn · a",
            ),
            (
                serde_json::json!({"blocked_by":"writer","work_started":true,"waiting":true}),
                "Blocked · Writer’s turn · a",
            ),
            (
                serde_json::json!({"block_cleared":true,"work_started":true,"waiting":true}),
                "Blocker cleared · Awaiting reply · a",
            ),
            (
                serde_json::json!({"block_cleared":true,"needs_decision":true}),
                "Your decision needed · a",
            ),
            (
                serde_json::json!({"needs_decision":true,"answer":{"role":"author","message":"second","count":1}}),
                "Your decision needed · a",
            ),
            (
                serde_json::json!({"needs_decision":true,"waiting":true,"work_started":true}),
                "Your decision needed · a",
            ),
            (
                serde_json::json!({"writer_next":true,"waiting":true,"work_started":true}),
                "Answer recorded · Writer’s turn · a",
            ),
            (
                serde_json::json!({"waiting":true}),
                "Request sent · Awaiting reply · a",
            ),
            (
                serde_json::json!({"waiting":true,"work_started":true}),
                "Writer reported starting · Awaiting reply · a",
            ),
            (serde_json::json!({"work_started":true}), "open · a"),
            (
                serde_json::json!({"check_delivery":true,"work_started":true,"waiting":true}),
                "Check request delivery · a",
            ),
            (
                serde_json::json!({"check_delivery":true}),
                "Check request delivery · a",
            ),
            (
                serde_json::json!({"check_delivery":true,"launch_failed":true}),
                "Startup problem · Check request delivery · a",
            ),
            (
                serde_json::json!({"waiting":true,"working":true,"received":true,"launch_failed":true}),
                "Request sent · Awaiting reply · a",
            ),
            (
                serde_json::json!({"progress":"1 accepted"}),
                "1 accepted · a",
            ),
            (
                serde_json::json!({"chosen":true,"waiting":true,"work_started":true,"progress":"1 answered"}),
                "Result chosen · 1 answered · a",
            ),
            (
                serde_json::json!({"chosen":true,"state":"completed"}),
                "completed · Result chosen · a",
            ),
        ] {
            let (label, action) = card(data);
            assert_eq!(label, expected);
            assert!(matches!(action,Action::Inspect(id) if id=="a"));
        }
        let (label, action) = card(
            serde_json::json!({"chosen":true,"work_started":true,"waiting":true,"answer":{"role":"author","message":"second","count":2}}),
        );
        assert_eq!(label, "author · 2 new replies · Result chosen · a");
        assert!(
            matches!(action,Action::Change(_,op,args) if op.verb=="draft" && args==["author","second"])
        );
    }

    #[test]
    fn list_watch_opens_only_the_verified_reply_on_selection() {
        let (tx, rx) = mpsc::sync_channel(4);
        let (reply, results) = mpsc::channel();
        let mut drive =
            Drive::with_workers(tx.clone(), std::array::from_fn(|_| tx.clone()), results);
        drive.tasks=Some(serde_json::from_value(serde_json::json!({"tasks":[{"id":"a","title":"work","waiting":true}],"start_ticket":"ticket"})).unwrap());
        let now = std::time::Instant::now();
        drive.watch_task(now);
        drive.watch_task(now + Duration::from_secs(6));
        let (seq, action) = rx.try_recv().unwrap();
        assert!(matches!(action, DriveAction::Tasks(Action::Index)));
        let updated=serde_json::from_value(serde_json::json!({"tasks":[{"id":"a","title":"work","answer":{"role":"author","message":"reply","count":1}}],"start_ticket":"next"})).unwrap();
        reply.send((seq, Ok(DriveResult::Tasks(updated)))).unwrap();
        assert!(drive.poll(false).is_some());
        let Some(Page::Index { tasks, .. }) = &drive.tasks else {
            panic!()
        };
        assert!(
            matches!(tasks[0].destination().1,Action::Change(id,op,args) if id=="a" && op.verb=="draft" && args==["author","reply"])
        );
        drive.watch_task(now + Duration::from_secs(12));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn watching_replies_does_not_replay_or_override_navigation() {
        let (tx, rx) = mpsc::sync_channel(4);
        let (reply, results) = mpsc::channel();
        let mut d = Drive::with_workers(tx.clone(), std::array::from_fn(|_| tx.clone()), results);
        let page = |original: bool| {
            serde_json::from_value(serde_json::json!({"id":"a","title":"work","state":"open","roles":[],"files":[],"flow":true,"bindings":[{"role":"assistant","summary":"","member":"x","conversation":{"original":original,"text":"hello"}}]})).unwrap()
        };
        d.tasks = Some(page(true));
        let now = std::time::Instant::now();
        d.watch_task(now);
        assert!(rx.try_recv().is_err());
        d.watch_task(now + Duration::from_secs(6));
        let (seq, action) = rx.try_recv().unwrap();
        assert!(matches!(action,DriveAction::Tasks(Action::Inspect(id)) if id=="a"));
        reply
            .send((seq, Ok(DriveResult::Tasks(page(false)))))
            .unwrap();
        assert!(d.poll(false).is_some());
        d.watch_task(now + Duration::from_secs(12));
        assert!(rx.try_recv().is_err());
        d.tasks = Some(page(true));
        d.watch_task(now + Duration::from_secs(15));
        let seq = rx.try_recv().unwrap().0;
        assert!(d.send(DriveAction::Tasks(Action::Index)));
        reply
            .send((seq, Ok(DriveResult::Tasks(page(false)))))
            .unwrap();
        assert!(d.poll(false).is_none());
    }

    #[gpui::test]
    fn returning_to_a_chosen_result_only_inspects_the_task(cx: &mut gpui::TestAppContext) {
        cx.update(crate::widgets::init_kit);
        let (actions, commands) = mpsc::sync_channel(2);
        let (_reply, results) = mpsc::channel();
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        let (_view, cx) = cx.add_window_view(|window, cx| {
            let mut browser = Browser::local(None, cx.focus_handle(), cx);
            let mut drive = Drive::with_workers(
                actions.clone(),
                std::array::from_fn(|_| actions.clone()),
                results,
            );
            drive.listings.insert(
                None,
                DriveListing {
                    directory: None,
                    entries: vec![],
                    complete: true,
                    next: None,
                },
            );
            drive.tasks = Some(
                serde_json::from_value(serde_json::json!({"tasks":[
                    {"id":id,"title":"Release notes","state":"open","chosen":true}
                ]}))
                .unwrap(),
            );
            browser.drive = Some(drive);
            browser.select_drive(window, cx);
            browser
        });
        let point = cx.debug_bounds("task-card-0").unwrap().center();
        assert!(commands.try_recv().is_err());
        cx.simulate_click(point, gpui::Modifiers::none());
        assert!(matches!(commands.try_recv().unwrap().1,
            DriveAction::Tasks(Action::Inspect(task)) if task == id));
        assert!(commands.try_recv().is_err());
    }

    #[gpui::test]
    fn new_task_submits_one_private_request(cx: &mut gpui::TestAppContext) {
        cx.update(crate::widgets::init_kit);
        let (actions, commands) = mpsc::sync_channel(2);
        let (reply, results) = mpsc::channel();
        let ticket = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut browser = Browser::local(None, cx.focus_handle(), cx);
            let mut drive = Drive::with_workers(
                actions.clone(),
                std::array::from_fn(|_| actions.clone()),
                results,
            );
            drive.listings.insert(
                None,
                DriveListing {
                    directory: None,
                    entries: vec![],
                    complete: true,
                    next: None,
                },
            );
            assert!(drive.send(DriveAction::Tasks(Action::Index)));
            let (seq, action) = commands.try_recv().unwrap();
            assert!(matches!(action, DriveAction::Tasks(Action::Index)));
            reply
                .send((
                    seq,
                    Ok(DriveResult::Tasks(Page::Index {
                        tasks: vec![],
                        choices: vec![],
                        start_ticket: Some(ticket.into()),
                    })),
                ))
                .unwrap();
            browser.drive = Some(drive);
            browser.select_drive(window, cx);
            browser
        });
        view.update_in(cx, |b, w, cx| {
            b.tick(w, cx);
        });
        view.update_in(cx, |b, w, cx| {
            let field = b.drive.as_ref().unwrap().task_title.clone().unwrap();
            field.update(cx, |input, cx| input.set_value("워크숍 안내", w, cx));
        });
        cx.update(|w, app| w.draw(app).clear(app));
        assert!(cx.debug_bounds("task-create").is_none());
        let point = cx.debug_bounds("begin-codex").unwrap().center();
        for _ in 0..2 {
            cx.simulate_click(point, gpui::Modifiers::none());
        }
        assert!(
            matches!(commands.try_recv().unwrap().1,DriveAction::Tasks(Action::Begin(key,agent,text,rule))
            if key==ticket && agent=="codex" && text=="워크숍 안내" && rule=="-")
        );
        assert!(commands.try_recv().is_err());
    }

    #[gpui::test]
    fn task_space_complete_and_reopen(cx: &mut gpui::TestAppContext) {
        check_task_editor(cx, "task-seat-2");
    }

    #[gpui::test]
    fn cancel_first_request_does_not_launch(cx: &mut gpui::TestAppContext) {
        check_task_editor(cx, "task-start-1");
    }

    #[gpui::test]
    fn cancel_private_note_without_launch(cx: &mut gpui::TestAppContext) {
        check_task_editor(cx, "task-record-1");
    }

    #[gpui::test]
    fn copy_writer_reply_keeps_the_whole_draft(cx: &mut gpui::TestAppContext) {
        check_task_editor(cx, "task-copy-0");
    }

    #[gpui::test]
    fn cancel_writer_decision_does_not_answer(cx: &mut gpui::TestAppContext) {
        check_task_editor(cx, "task-resolve-1");
    }

    #[gpui::test]
    fn cancel_resolution_leaves_the_blocker_open(cx: &mut gpui::TestAppContext) {
        check_task_editor(cx, "task-unblock-1");
    }

    fn check_task_editor(cx: &mut gpui::TestAppContext, editor: &'static str) {
        cx.update(crate::widgets::init_kit);
        let (actions, commands) = mpsc::sync_channel(1);
        let (reply, results) = mpsc::channel();
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        let data = if editor == "task-copy-0" {
            r#"{"team":{"roles":[]},"bindings":[{"role":"assistant","member":"writer","summary":"","conversation":{"text":"금요일\n2 PM workshop","original":false}}]}"#
        } else if editor == "task-unblock-1" {
            r#"{"blocker":{"blocker":"b","owner":"operator","reason":"Missing","requirement":"Upload","current":true}}"#
        } else if editor == "task-resolve-1" {
            r#"{"inquiry":{"question":"q","body":"Which day?","evidence":"Calendar","current":true}}"#
        } else if editor == "task-record-1" {
            r#"{"team":{"roles":[]},"journal":{"ticket":"01ARZ3NDEKTSV4RRFFQ69G5FAX","entries":[]}}"#
        } else {
            r#"{"team":{"roles":[]}}"#
        };
        let detail = |state: &str| Page::Detail {
            id: id.into(),
            title: "First install".into(),
            state: state.into(),
            files: vec![],
            roles: vec![],
            continuity: serde_json::from_str(data).unwrap(),
        };
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut browser = Browser::local(None, cx.focus_handle(), cx);
            let mut drive = Drive::with_workers(
                actions.clone(),
                std::array::from_fn(|_| actions.clone()),
                results,
            );
            drive.listings.insert(
                None,
                DriveListing {
                    directory: None,
                    entries: vec![],
                    complete: true,
                    next: None,
                },
            );
            drive.tasks = Some(detail("open"));
            browser.drive = Some(drive);
            browser.select_task_surface(false);
            assert!(browser.drive.as_ref().unwrap().tasks.is_none());
            browser.select_task_surface(true);
            assert!(matches!(&browser.drive.as_ref().unwrap().tasks,Some(Page::Detail{id:current,..}) if current==id));
            browser.select_drive(window, cx);
            browser
        });
        if editor == "task-copy-0" {
            let point = cx.debug_bounds(editor).unwrap().center();
            cx.simulate_click(point, gpui::Modifiers::none());
            cx.update(|_, app| {
                assert_eq!(
                    app.read_from_clipboard().and_then(|i| i.text()).as_deref(),
                    Some("금요일\n2 PM workshop")
                )
            });
            assert!(commands.try_recv().is_err());
            return;
        }
        assert!(cx.debug_bounds("task-seat-2").is_none());
        if editor == "task-seat-2" {
            for expanded in [true, false, true] {
                let bounds = cx.debug_bounds("task-team-options").unwrap();
                cx.simulate_click(bounds.center(), gpui::Modifiers::none());
                cx.update(|window, app| window.draw(app).clear(app));
                assert_eq!(cx.debug_bounds(editor).is_some(), expanded);
                assert!(commands.try_recv().is_err());
            }
        }
        for key in [editor, "task-cancel"] {
            let bounds = cx
                .debug_bounds(key)
                .unwrap_or_else(|| panic!("missing {key}"));
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            cx.update(|window, app| window.draw(app).clear(app));
            view.update_in(cx, |b, _, _| {
                assert_eq!(
                    b.drive.as_ref().unwrap().task_editor.is_some(),
                    key != "task-cancel"
                );
            });
            assert!(commands.try_recv().is_err());
        }
        for (key, state) in [("task-complete", "completed"), ("task-reopen", "open")] {
            let bounds = cx.debug_bounds(key).unwrap();
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            let (seq, action) = commands.try_recv().unwrap();
            match action {
                DriveAction::Tasks(Action::Complete(target)) if state == "completed" => {
                    assert_eq!(target, id)
                }
                DriveAction::Tasks(Action::Reopen(target)) if state == "open" => {
                    assert_eq!(target, id)
                }
                _ => panic!("wrong task action"),
            }
            reply
                .send((seq, Ok(DriveResult::Tasks(detail(state)))))
                .unwrap();
            view.update_in(cx, |browser, window, cx| browser.tick(window, cx));
            cx.update(|window, app| window.draw(app).clear(app));
        }
    }
}

#[cfg(test)]
mod cold;
