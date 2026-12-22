//! Render voice input state and dispatch button actions to the owning workspace.
use gpui::{div, prelude::*, px, AnyElement, App, ClickEvent, Window};
use gpui_kit::{assets::IconName, base::Button};

pub(super) struct State<'a> {
    pub language: &'a str,
    pub active: bool,
    pub stopping: bool,
    pub notice: &'a str,
}

pub(super) fn view(
    state: State<'_>,
    button_height: f32,
    toggle_recording: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    change_language: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> (Option<AnyElement>, AnyElement) {
    let (icon, label) = if state.active {
        (IconName::Square, "Stop dictation")
    } else {
        (IconName::Mic, "Dictate")
    };
    let microphone = Button::new("composer-dictation")
        .debug_selector(|| "composer-dictation".into())
        .accessibility_label(label)
        .w(px(44.))
        .h(px(button_height))
        .py_0()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .disabled(state.stopping)
        .child(icon)
        .on_click(toggle_recording);
    let language = state.language;
    let picker = Button::new("dictation-language")
        .debug_selector(|| "dictation-language".into())
        .accessibility_label(format!("Dictation language: {language}. Change language"))
        .h(px(button_height))
        .px_2()
        .py_0()
        .flex()
        .items_center()
        .disabled(state.stopping)
        .child(language.to_owned())
        .on_click(change_language);
    let notice = (!state.notice.is_empty()).then(|| {
        div()
            .id("dictation-notice")
            .debug_selector(|| "dictation-notice".into())
            .text_sm()
            .child(state.notice.to_owned())
            .into_any_element()
    });
    let buttons = div()
        .flex()
        .items_center()
        .flex_none()
        .child(picker)
        .child(microphone)
        .into_any_element();
    (notice, buttons)
}
