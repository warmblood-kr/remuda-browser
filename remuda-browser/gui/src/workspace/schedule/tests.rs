use super::*;
use gpui::px;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use remuda_core::workspace::schedule::ScheduledMail;
use std::sync::Mutex;

#[derive(Default)]
struct Fixture(Mutex<Vec<ScheduledMail>>);

impl Inbox for Fixture {
    fn supports(&self, _: &super::super::Selection) -> bool {
        true
    }

    fn request(&self, command: InboxOp) -> std::io::Result<Response> {
        let mut entries = self.0.lock().unwrap();
        match command {
            InboxOp::ScheduledMail {
                operation: ScheduleOp::List,
            } => {}
            InboxOp::ScheduledMail {
                operation:
                    ScheduleOp::Create {
                        name,
                        target,
                        spec,
                        once,
                        text,
                        ..
                    },
            } => entries.push(ScheduledMail {
                name,
                target,
                spec,
                once,
                enabled: true,
                completed: false,
                preview: text,
            }),
            _ => panic!("unexpected request"),
        }
        Ok(Response::Value(
            serde_json::to_string(&Schedules {
                timezone: "KST".into(),
                limit: 16,
                entries: entries.clone(),
            })
            .unwrap(),
        ))
    }
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let center = cx.debug_bounds(id).expect(id).center();
    cx.simulate_click(center, Modifiers::none());
}

fn wait_for(cx: &mut VisualTestContext, id: &'static str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        cx.run_until_parked();
        if cx.debug_bounds(id).is_some() {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "missing {id}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[gpui::test]
fn schedule_form_preserves_session_scope_and_returns_to_the_workspace(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, _| {
        let mut gui = LocalGui::new();
        gui.schedules
            .set_client(Arc::new(Fixture(Mutex::new(vec![ScheduledMail {
                name: "other-job".into(),
                target: "other".into(),
                spec: "0 9 * * *".into(),
                once: false,
                completed: false,
                enabled: true,
                preview: "Other".into(),
            }]))));
        gui
    });
    cx.simulate_resize(gpui::size(px(490.), px(930.)));
    view.update_in(cx, |gui, window, cx| {
        gui.open_schedules(
            NodeTarget::Primary,
            "test-node".into(),
            Some("selected".into()),
            window,
            cx,
        );
    });
    let executor = cx.update(|_, app| app.background_executor().clone());
    executor.advance_clock(std::time::Duration::from_millis(250));
    cx.update(|window, app| window.draw(app).clear(app));
    wait_for(cx, "schedule-create");
    assert!(cx.debug_bounds("schedule-row-other-job").is_none());
    click(cx, "schedule-all-sessions");
    assert!(view.read_with(cx, |gui, _| gui
        .schedules
        .view
        .as_ref()
        .unwrap()
        .all_recipients));
    wait_for(cx, "schedule-row-other-job");
    click(cx, "schedule-this-session");
    click(cx, "schedule-create");
    assert!(cx.debug_bounds("schedule-submit").is_some());
    view.update_in(cx, |gui, window, cx| {
        let draft = gui.schedules.view.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.target.read(cx).value().as_ref(), "selected");
        draft.name.update(cx, |state, cx| {
            state.set_value("selected-check", window, cx)
        });
        draft
            .time
            .update(cx, |state, cx| state.set_value("09:30", window, cx));
        draft.text.update(cx, |state, cx| {
            state.set_value("Check this session.", window, cx)
        });
    });
    click(cx, "schedule-once");
    click(cx, "schedule-submit");
    wait_for(cx, "schedule-row-selected-check");
    view.read_with(cx, |gui, _| {
        let page = gui.schedules.view.as_ref().unwrap();
        assert!(page.saved && page.draft.is_none());
        assert!(page.list.as_ref().unwrap().entries.iter().any(|entry| {
            entry.name == "selected-check"
                && entry.target == "selected"
                && entry.once
                && entry.spec == "30 9 * * *"
        }));
    });
    view.update_in(cx, |gui, window, cx| assert!(gui.navigate_back(window, cx)));
    assert!(cx.debug_bounds("schedule-pane").is_none());
}
