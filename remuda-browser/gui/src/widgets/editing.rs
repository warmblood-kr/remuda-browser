//! Platform presentation for the same input state and actions.
use gpui::{AnyElement, App, Entity, IntoElement};
use gpui_kit::base::input::{Input, InputState, Textarea, TextareaState};

/// The platform IME owns marked text. If Enter reaches GPUI while it is still
/// marked, neither a composer shortcut nor Kit's newline action may replace it.
pub(crate) fn consume_enter_during_composition(
    editor: &Entity<TextareaState>,
    cx: &mut App,
) -> bool {
    if !editor.read(cx).is_composing() {
        return false;
    }
    cx.stop_propagation();
    true
}

pub(crate) fn text_area(state: &Entity<TextareaState>, touch: bool) -> AnyElement {
    #[cfg(any(target_os = "ios", target_os = "android", test))]
    if touch {
        use gpui::{rgb, Styled};
        return gpui_kit::component::input::Textarea::new(state)
            .appearance(false)
            .text_color(rgb(crate::theme::theme().fg))
            .into_any_element();
    }
    let _ = touch;
    Textarea::new(state).into_any_element()
}

pub(crate) fn text_field(state: &Entity<InputState>, touch: bool) -> AnyElement {
    #[cfg(any(target_os = "ios", target_os = "android", test))]
    if touch {
        use gpui::{rgb, Styled};
        return gpui_kit::component::input::Input::new(state)
            .appearance(false)
            .p_0()
            .text_color(rgb(crate::theme::theme().fg))
            .into_any_element();
    }
    let _ = touch;
    Input::new(state).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        div, point, prelude::*, px, App, ClipboardItem, Context, InputEvent, LongPressEvent,
        Pixels, Point, TestAppContext, TouchDragEvent, TouchPhase, Window,
    };
    use gpui_kit::test::TestWindowExt;

    struct Composer {
        state: Entity<TextareaState>,
    }

    impl Render for Composer {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().p_8().child(
                div()
                    .id("composer-editor")
                    .debug_selector(|| "composer-editor".into())
                    .w(px(260.))
                    .child(text_area(&self.state, true)),
            )
        }
    }

    fn long_press(window: &mut Window, cx: &mut App, at: Point<Pixels>) {
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            window.dispatch_event(
                LongPressEvent {
                    phase,
                    start_position: at,
                    position: at,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
        }
    }

    #[gpui::test]
    fn touch_composer_selects_drags_and_edits_through_kit_menu(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            crate::widgets::init_kit(cx);
            Composer {
                state: cx
                    .new(|cx| TextareaState::new(window, cx).default_value("alpha beta gamma")),
            }
        });
        let bounds = cx.debug_bounds("composer-editor").unwrap();
        let editor = view.read_with(cx, |view, _| view.state.clone());
        cx.update(|window, cx| {
            let at = point(bounds.left() + px(15.), bounds.top() + px(9.));
            long_press(window, cx, at);
            assert_eq!(editor.read(cx).selected_text().to_string(), "alpha");
            assert!(
                window.try_find("Copy").is_some(),
                "long press opens the editing menu"
            );
            let end = editor.read(cx).touch_selection().unwrap().end();
            let start = point(end.left(), end.bottom() + px(6.));
            let right = point(bounds.right() - px(8.), start.y);
            for (phase, position) in [
                (TouchPhase::Started, start),
                (TouchPhase::Moved, right),
                (TouchPhase::Ended, right),
            ] {
                window.dispatch_event(
                    TouchDragEvent {
                        phase,
                        start_position: start,
                        position,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
            }
            assert_eq!(
                editor.read(cx).selected_text().to_string(),
                "alpha beta gamma"
            );
            window.click("Cut", cx);
            assert!(editor.read(cx).value().is_empty());
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("alpha beta gamma")
            );

            cx.write_to_clipboard(ClipboardItem::new_string("한글 alpha".into()));
            long_press(window, cx, at);
            window.click("Paste", cx);
            assert_eq!(editor.read(cx).value().as_ref(), "한글 alpha");

            long_press(window, cx, at);
            window.click("Select All", cx);
            window.click("Copy", cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("한글 alpha")
            );
        });
    }
}
