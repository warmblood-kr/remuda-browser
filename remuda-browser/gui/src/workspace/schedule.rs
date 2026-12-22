use super::conversation::inbox::Inbox;
use super::{LocalGui, NodeTarget};
use gpui::{prelude::*, Context, Entity, FocusHandle, Window};
use gpui_kit::base::input::{InputState, TextareaState};
use remuda_core::{
    protocol::Response,
    workspace::{
        inbox::InboxOp,
        schedule::{ScheduleOp, Schedules},
    },
};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct SchedulePane {
    client: Option<Arc<dyn Inbox>>,
    view: Option<View>,
    generation: u64,
}

struct View {
    destination: NodeTarget,
    node: String,
    recipient: Option<String>,
    all_recipients: bool,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    list: Option<Schedules>,
    draft: Option<Draft>,
    busy: bool,
    error: Option<String>,
    saved: bool,
}

struct Draft {
    name: Entity<InputState>,
    target: Entity<InputState>,
    time: Entity<InputState>,
    text: Entity<TextareaState>,
    frequency: Frequency,
    last_submit: Option<ScheduleOp>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Frequency {
    Once,
    #[default]
    Daily,
    Hourly,
    Interval,
}

impl Frequency {
    const OPTIONS: [(Self, &str, &str); 4] = [
        (Self::Once, "schedule-once", "Once"),
        (Self::Daily, "schedule-daily", "Daily"),
        (Self::Hourly, "schedule-hourly", "Hourly"),
        (Self::Interval, "schedule-interval", "Every N minutes"),
    ];

    fn time_hint(self) -> &'static str {
        match self {
            Self::Once | Self::Daily => "Time (24-hour HH:MM)",
            Self::Hourly => "Minute (0–59)",
            Self::Interval => "Minutes (5, 6, 10, 12, 15, 20 or 30)",
        }
    }

    fn spec(self, text: &str) -> Option<String> {
        let number = |s: &str, max: u8| -> Option<u8> {
            (s.len() <= 2 && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u8>().ok().filter(|n| *n <= max))
                .flatten()
        };
        let text = text.trim();
        match self {
            Self::Once | Self::Daily => {
                let (hour, minute) = text.split_once(':')?;
                Some(format!(
                    "{} {} * * *",
                    number(minute, 59)?,
                    number(hour, 23)?
                ))
            }
            Self::Hourly => Some(format!("{} * * * *", number(text, 59)?)),
            Self::Interval => {
                let step = number(text, 30)?;
                [5, 6, 10, 12, 15, 20, 30]
                    .contains(&step)
                    .then(|| format!("*/{step} * * * *"))
            }
        }
    }
}

impl SchedulePane {
    pub(super) fn set_client(&mut self, client: Arc<dyn Inbox>) {
        self.client = Some(client);
    }

    pub(super) fn active(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn clear(&mut self) {
        self.view = None;
    }
}

fn request(
    client: &dyn Inbox,
    destination: NodeTarget,
    operation: ScheduleOp,
) -> Result<Schedules, String> {
    let id = match &operation {
        ScheduleOp::Create { creation_id, .. } => Some(creation_id.clone()),
        ScheduleOp::List => None,
    };
    let operation = InboxOp::ScheduledMail { operation };
    let response = match destination {
        NodeTarget::Peer(peer) => client.request_at(&peer, operation, id.as_deref()),
        NodeTarget::Primary => client.request(operation),
    };
    match response {
        Ok(Response::Value(body)) => serde_json::from_str(&body).map_err(|_| {
            "The node returned an invalid schedule list. Refresh to check what was saved.".into()
        }),
        Ok(Response::Error(error))
            if error.contains("unknown variant")
                || error.contains("Butler workspace schedules is unavailable") =>
        {
            Err("Update Remuda and Butler on the node to manage schedules.".into())
        }
        Ok(Response::Error(error)) => {
            let reason = error.strip_prefix("runtime error: ").unwrap_or(&error);
            Err(reason
                .lines()
                .next()
                .unwrap_or("Schedule request rejected.")
                .to_owned())
        }
        Ok(Response::Uncertain) | Err(_) if id.is_some() => Err(
            "Could not confirm creation. Retry with the same details to check the result.".into(),
        ),
        Ok(Response::RateLimited) => Err("The node is busy. Try again.".into()),
        _ => Err("Could not reach the node to load schedules.".into()),
    }
}

impl LocalGui {
    fn open_schedules(
        &mut self,
        destination: NodeTarget,
        node: String,
        recipient: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let return_focus = window.focused(cx);
        self.close_sidebar_overlay(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.schedules.view = Some(View {
            destination,
            node,
            all_recipients: recipient.is_none(),
            recipient,
            focus,
            return_focus,
            list: None,
            draft: None,
            busy: false,
            error: None,
            saved: false,
        });
        self.request_schedules(ScheduleOp::List, cx);
    }

    pub(super) fn close_schedules(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.schedules.view.as_mut() else {
            return false;
        };
        if view.busy && view.draft.is_some() {
            return true;
        }
        if view.draft.take().is_some() {
            view.error = None;
            view.focus.focus(window, cx);
        } else if let Some(view) = self.schedules.view.take() {
            if let Some(focus) = view.return_focus {
                focus.focus(window, cx);
            }
        }
        cx.notify();
        true
    }

    fn begin_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.schedules.view.as_mut() else {
            return;
        };
        if view.busy
            || view.error.is_some()
            || view
                .list
                .as_ref()
                .is_none_or(|list| list.entries.len() >= list.limit)
        {
            return;
        }
        crate::widgets::init_kit(cx);
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("review-check"));
        let target = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(view.recipient.clone().unwrap_or_default())
                .placeholder("Session alias")
        });
        let time = cx.new(|cx| InputState::new(window, cx).placeholder("09:00"));
        let text = cx.new(|cx| TextareaState::new(window, cx).placeholder("Message to deliver"));
        name.update(cx, |state, cx| state.focus(window, cx));
        view.draft = Some(Draft {
            name,
            target,
            time,
            text,
            frequency: Frequency::default(),
            last_submit: None,
        });
        view.saved = false;
        cx.notify();
    }

    fn submit_schedule(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.schedules.view.as_mut() else {
            return;
        };
        let Some(draft) = view.draft.as_mut() else {
            return;
        };
        if view.busy {
            return;
        }
        let fields = (|| {
            let name = draft.name.read(cx).value().trim().to_owned();
            let target = draft.target.read(cx).value().trim().to_owned();
            let text = draft.text.read(cx).value().to_string();
            let spec = draft
                .frequency
                .spec(draft.time.read(cx).value().as_ref())
                .ok_or_else(|| draft.frequency.time_hint().to_owned())?;
            let once = draft.frequency == Frequency::Once;
            let creation_id = match &draft.last_submit {
                Some(ScheduleOp::Create {
                    creation_id,
                    name: old_name,
                    target: old_target,
                    spec: old_spec,
                    once: old_once,
                    text: old_text,
                }) if (old_name, old_target, old_spec, *old_once, old_text)
                    == (&name, &target, &spec, once, &text) =>
                {
                    creation_id.clone()
                }
                _ => remuda_client_core::inbox::new_request_id()
                    .map_err(|error| error.to_string())?,
            };
            let operation = ScheduleOp::Create {
                creation_id,
                name,
                target,
                spec,
                once,
                text,
            };
            operation.validate()?;
            Ok::<_, String>(operation)
        })();
        let operation = match fields {
            Ok(operation) => operation,
            Err(reason) => {
                view.error = Some(reason);
                cx.notify();
                return;
            }
        };
        draft.last_submit = Some(operation.clone());
        self.request_schedules(operation, cx);
    }

    fn request_schedules(&mut self, operation: ScheduleOp, cx: &mut Context<Self>) {
        let Some(view) = self.schedules.view.as_mut() else {
            return;
        };
        let Some(client) = self.schedules.client.clone() else {
            return;
        };
        if view.busy {
            return;
        }
        view.busy = true;
        view.error = None;
        let destination = view.destination.clone();
        let create = operation.is_write();
        self.schedules.generation = self.schedules.generation.wrapping_add(1);
        let generation = self.schedules.generation;
        cx.notify();
        cx.spawn(async move |entity, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { request(client.as_ref(), destination, operation) })
                .await;
            let _ = entity.update(cx, |this, cx| {
                if this.schedules.generation != generation {
                    return;
                }
                let Some(view) = this.schedules.view.as_mut() else {
                    return;
                };
                view.busy = false;
                match result {
                    Ok(list) => {
                        if create {
                            view.draft = None;
                            view.saved = true;
                            if view.recipient.is_some() {
                                view.all_recipients = remuda::workspace::presentation_policy::Navigation::ScheduleSaved {
                                    all: view.all_recipients,
                                }.choose();
                            }
                        }
                        view.list = Some(list);
                    }
                    Err(reason) => view.error = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn filter_schedules(&mut self, all: bool, cx: &mut Context<Self>) {
        if let Some(view) = self.schedules.view.as_mut() {
            view.all_recipients = all;
            cx.notify();
        }
    }
}

mod view;

#[cfg(test)]
mod tests;
