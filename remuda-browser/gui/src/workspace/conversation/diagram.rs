use crate::document::diagram;
use crate::theme::{is_dark, theme};
use gpui::{
    div, img, prelude::*, px, rgb, AnyElement, App, Context, Entity, ObjectFit, RenderImage,
    SharedString, Task, Window,
};
use std::sync::Arc;

#[derive(Default)]
struct State {
    rendered: bool,
    image: Option<Arc<RenderImage>>,
    error: Option<&'static str>,
    pending: Option<Task<()>>,
}

impl State {
    fn toggle(&mut self, source: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.rendered = !self.rendered;
        if !self.rendered {
            self.pending = None;
        } else if self.image.is_none() {
            self.error = None;
            let dark = is_dark();
            self.pending = Some(cx.spawn_in(window, async move |view, cx| {
                let result = diagram::render(&source, dark, cx).await;
                let _ = view.update_in(cx, |state, _, cx| {
                    match result {
                        Ok(image) => state.image = Some(image),
                        Err(error) => {
                            state.rendered = false;
                            state.error = Some(error);
                        }
                    }
                    state.pending = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release_in(window, |state, window, _| {
            if let Some(image) = state.image.take() {
                let _ = window.drop_image(image);
            }
        })
        .detach();
        Self::default()
    }
}

pub(super) fn block(
    key: SharedString,
    source: SharedString,
    source_view: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let state: Entity<State> = window.use_keyed_state(
        SharedString::from(format!("{key}-{}", is_dark())),
        cx,
        State::new,
    );
    let view = state.read(cx);
    let rendered = view.rendered;
    let error = view.error;
    let button_height = px(if crate::platform::WorkspacePlatform::current().mobile {
        40.
    } else {
        26.
    });
    let palette = theme();
    let body = if rendered {
        match &view.image {
            Some(image) => div()
                .id("mermaid-image")
                .debug_selector(|| "conversation-mermaid-image".into())
                .child(
                    img(image.clone())
                        .w_full()
                        .max_h(px(480.))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            None => div()
                .p_4()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("Rendering diagram…")
                .into_any_element(),
        }
    } else {
        source_view.into_any_element()
    };
    let toggle = super::action_button(
        "mermaid-display-mode",
        if rendered { "Source" } else { "Rendered" },
        false,
    )
    .accessibility_label(if rendered {
        "Show Mermaid source"
    } else {
        "Render Mermaid diagram"
    })
    .h(button_height)
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        state.update(cx, |state, cx| state.toggle(source.clone(), window, cx));
        window.refresh();
    });

    div()
        .id(key)
        .relative()
        .w_full()
        .min_w_0()
        .pt(button_height + px(12.))
        .rounded_sm()
        .bg(rgb(palette.doc_code))
        .debug_selector(|| {
            if rendered {
                "conversation-mermaid-rendered".into()
            } else {
                "conversation-mermaid-source".into()
            }
        })
        .when_some(error, |block, error| {
            block.child(
                div()
                    .mx_3()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(error),
            )
        })
        .child(body)
        .child(div().absolute().top_1().right_2().child(toggle))
        .into_any_element()
}
