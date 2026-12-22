use crate::{theme::theme, widgets};
use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, Entity, Window, WindowBounds,
    WindowOptions,
};
use gpui_kit::base::input::{Textarea, TextareaState};

pub(super) fn open(details: String) {
    gpui_kit::application().run(move |app: &mut App| {
        widgets::init_kit(app);
        let bounds = Bounds::centered(None, size(px(680.), px(300.)), app);
        let opened = app.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("About Remuda");
                crate::workspace::apply_theme(window, cx);
                #[cfg(windows)]
                crate::platform::windows::icon::install(window);
                #[cfg(target_os = "macos")]
                crate::platform::macos::icon::install();
                cx.new(|cx| About::new(details, window, cx))
            },
        );
        app.on_window_closed(|app, _| app.quit()).detach();
        crate::workspace::activate_when_opened(app, opened, |app, error| {
            eprintln!("remuda tray: cannot open About Remuda: {error}");
            app.quit();
        });
    });
}

struct About(Entity<TextareaState>);

impl About {
    fn new(details: String, window: &mut Window, cx: &mut App) -> Self {
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .default_value(details)
                .auto_grow(1, 10)
        });
        editor.update(cx, |input, cx| {
            input.set_readonly(true, cx);
            input.focus(window, cx);
        });
        Self(editor)
    }
}

impl Render for About {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("tray-about")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .text_sm()
            .line_height(px(21.))
            .bg(rgb(theme().panel))
            .text_color(rgb(theme().fg))
            .child(Textarea::new(&self.0))
    }
}

#[cfg(test)]
#[gpui::test]
fn about_copies_the_running_trays_report(cx: &mut gpui::TestAppContext) {
    let report =
        "Running tray (GUI): build-a\nInstalled CLI: build-b\nRunning daemon (default): build-c";
    cx.update(widgets::init_kit);
    let (_, cx) = cx.add_window_view(|window, cx| About::new(report.into(), window, cx));
    let select_and_copy = if cfg!(target_os = "macos") {
        "cmd-a cmd-c"
    } else {
        "ctrl-a ctrl-c"
    };
    cx.simulate_keystrokes(select_and_copy);
    cx.update(|_, app| {
        assert_eq!(
            app.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(report)
        );
    });
}
