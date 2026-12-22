//! Connect the terminal input editor to the owning workspace.
use super::LocalGui;
use crate::terminal::line_input::{KillLine, LineInput, MOBILE_COMPOSER_BUTTON_HEIGHT};
use crate::theme::theme;
use crate::widgets::editing;
use gpui::{div, prelude::*, rgb, AnyElement, Context, Div};
use gpui_kit::base::input::{Enter, Escape, MoveDown, MoveUp, Paste};

#[cfg(target_os = "ios")]
pub(super) mod dictation;
#[cfg(any(target_os = "ios", test))]
mod dictation_controls;

pub(super) fn view(
    input: &LineInput,
    #[cfg(target_os = "ios")] dictation: &dictation::Dictation,
    cx: &Context<LocalGui>,
) -> impl IntoElement {
    let submit_on_enter = input.submit_on_enter();
    let editor = input.state.clone();
    div()
        .id("line-composer")
        .key_context("TerminalComposer")
        .debug_selector(|| "line-composer".into())
        .w_full()
        .when(!submit_on_enter, |composer| composer.flex_none())
        .px_2()
        .py_1()
        .text_sm()
        .bg(rgb(if submit_on_enter {
            theme().input
        } else {
            theme().bg
        }))
        .capture_key_down(cx.listener(|gui, _, _, cx| gui.mark_terminal_input(cx)))
        .capture_action(cx.listener(move |gui, action: &Enter, window, cx| {
            if editing::consume_enter_during_composition(&editor, cx) || !submit_on_enter {
                return;
            }
            if action.secondary {
                cx.stop_propagation();
            } else if !action.shift {
                gui.submit_composer(window, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|gui, _: &Escape, window, cx| {
            gui.close_composer(window, cx);
            cx.stop_propagation();
        }))
        .capture_action(cx.listener(|gui, _: &Paste, window, cx| {
            gui.paste_composer(window, cx);
            cx.stop_propagation();
        }))
        .capture_action(cx.listener(|gui, _: &MoveUp, window, cx| {
            if gui
                .line_input
                .as_mut()
                .is_some_and(|input| input.history_key(true, window, cx))
            {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|gui, _: &MoveDown, window, cx| {
            if gui
                .line_input
                .as_mut()
                .is_some_and(|input| input.history_key(false, window, cx))
            {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|gui, _: &KillLine, window, cx| {
            if let Some(input) = &gui.line_input {
                input.kill_line(window, cx);
            }
            cx.stop_propagation();
        }))
        .when(!submit_on_enter, |composer| {
            #[cfg(target_os = "ios")]
            let (notice, voice) = {
                let (notice, controls) = dictation::controls(dictation, cx);
                (notice, Some(controls))
            };
            #[cfg(not(target_os = "ios"))]
            let (notice, voice) = (None::<AnyElement>, None);
            composer.flex().flex_col().children(notice).child(touch_row(
                input,
                voice,
                send_button(cx),
            ))
        })
        .when(submit_on_enter, |composer| {
            composer.child(editing::text_area(&input.state, !submit_on_enter))
        })
}

fn touch_row(input: &LineInput, voice: Option<AnyElement>, send: impl IntoElement) -> Div {
    div()
        .flex()
        .items_end()
        .gap_2()
        .child(
            div()
                .id("terminal-composer-editor")
                .debug_selector(|| "terminal-composer-editor".into())
                .flex_1()
                .min_w_0()
                .rounded_md()
                .border_1()
                .border_color(rgb(theme().divider))
                .bg(rgb(theme().input))
                .child(editing::text_area(&input.state, true)),
        )
        .children(voice)
        .child(send)
}

fn send_button(cx: &Context<LocalGui>) -> impl IntoElement {
    div()
        .id("send-terminal-line")
        .aria_label("Send terminal input")
        .debug_selector(|| "send-terminal-line".into())
        .w(gpui::px(44.))
        .h(gpui::px(MOBILE_COMPOSER_BUTTON_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(rgb(theme().primary))
        .text_color(rgb(theme().on_primary))
        .text_xl()
        .child("↑")
        .on_click(cx.listener(|gui, _, window, cx| {
            #[cfg(target_os = "ios")]
            if gui.dictation.active() {
                return;
            }
            gui.submit_composer(window, cx);
            if gui.platform.focus_composer_automatically && gui.line_input.is_some() {
                gui.focus_terminal_input(window, cx);
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::ComposerControls;
    use gpui::{px, Focusable, Modifiers, TestAppContext, Window};

    struct TouchComposer {
        input: LineInput,
        recording: bool,
    }

    impl Render for TouchComposer {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (_, voice) = dictation_controls::view(
                dictation_controls::State {
                    language: "한국어",
                    active: self.recording,
                    stopping: false,
                    notice: "",
                },
                MOBILE_COMPOSER_BUTTON_HEIGHT,
                cx.listener(|this, _, _, cx| {
                    this.recording = !this.recording;
                    cx.notify();
                }),
                |_, _, _| {},
            );
            let send = div()
                .debug_selector(|| "test-send".into())
                .w(px(44.))
                .h(px(MOBILE_COMPOSER_BUTTON_HEIGHT))
                .flex_none();
            touch_row(&self.input, Some(voice), send)
        }
    }

    #[gpui::test]
    fn microphone_is_outside_the_editor_and_does_not_focus_it(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| TouchComposer {
            input: LineInput::with_history(
                Default::default(),
                ComposerControls::SendButton,
                window,
                cx,
            ),
            recording: false,
        });
        cx.simulate_resize(gpui::size(px(320.), px(480.)));
        let editor = cx.debug_bounds("terminal-composer-editor").unwrap();
        let language = cx.debug_bounds("dictation-language").unwrap();
        let mic = cx.debug_bounds("composer-dictation").unwrap();
        let send = cx.debug_bounds("test-send").unwrap();
        assert!(editor.right() < language.left());
        assert!(language.right() <= mic.left() && mic.right() < send.left());
        assert_eq!(mic.bottom(), send.bottom());
        assert_eq!(mic.size.height, send.size.height);

        for recording in [true, false] {
            cx.simulate_click(mic.center(), Modifiers::none());
            view.update(cx, |view, _| assert_eq!(view.recording, recording));
            cx.update(|window, cx| {
                let editor = &view.read(cx).input.state;
                assert!(!editor.read(cx).focus_handle(cx).is_focused(window));
            });
        }
        cx.simulate_click(editor.center(), Modifiers::none());
        cx.update(|window, cx| {
            let editor = &view.read(cx).input.state;
            assert!(editor.read(cx).focus_handle(cx).is_focused(window));
        });
    }
}
