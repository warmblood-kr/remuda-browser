//! Shared rendering and focus helpers for workspace and document views.
use crate::theme::theme;
pub(crate) mod editing;
use gpui::{div, prelude::*, px, rgb, App, ClipboardItem, Context, Div, Stateful, Window};
use gpui_kit::base::{input::Copy, TextSelection};

struct KitInitialized;
impl gpui::Global for KitInitialized {}

pub(crate) fn init_kit(cx: &mut App) {
    if !cx.has_global::<KitInitialized>() {
        gpui_kit::init(cx);
        cx.set_global(KitInitialized);
        sync_input_palette(cx);
    }
}

pub(crate) fn sync_input_palette(cx: &mut App) {
    if cx.has_global::<KitInitialized>() {
        let foreground = rgb(theme().fg).into();
        #[cfg(any(target_os = "ios", target_os = "android", test))]
        gpui_kit::component::Theme::update(cx, |palette| {
            palette.colors.caret = foreground;
        });
        // Unstyled Kit inputs resolve their caret from the Base foreground.
        gpui_kit::base::Theme::global_mut(cx)
            .tokens
            .colors
            .foreground = foreground;
    }
}

/// Keyboard access for a region containing Kit's selectable text runs.
pub(crate) fn selectable_text_region(region: Stateful<Div>) -> Stateful<Div> {
    region
        .key_context("TextView")
        .focusable()
        .on_action(|_: &Copy, window, cx| {
            let text = TextSelection::selected_text(window, cx);
            if text.is_empty() {
                cx.propagate();
            } else {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        })
}

pub(crate) fn workspace_tab_navigation(
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
    from_terminal: bool,
) {
    let key = &event.keystroke;
    let modifiers = key.modifiers;
    if key.key != "tab"
        || modifiers.control != from_terminal
        || modifiers.alt
        || modifiers.platform
        || modifiers.function
    {
        return;
    }
    if modifiers.shift {
        window.focus_prev(cx);
    } else {
        window.focus_next(cx);
    }
    cx.stop_propagation();
}

pub(crate) fn scroll_area(
    scroll: &gpui::ScrollHandle,
    mode: gpui_kit::base::ScrollbarMode,
    palette: &'static crate::theme::Theme,
    content: impl IntoElement,
) -> impl IntoElement {
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(content)
        .child(vertical_scrollbar(scroll, mode, palette))
}

pub(crate) fn vertical_scrollbar(
    scroll: &gpui::ScrollHandle,
    mode: gpui_kit::base::ScrollbarMode,
    palette: &'static crate::theme::Theme,
) -> gpui_kit::base::Scrollbar {
    gpui_kit::base::Scrollbar::vertical(scroll)
        .mode(mode)
        .styles(|styles| {
            styles
                .thumb(|thumb| thumb.bg(rgb(palette.thumb)))
                .thumb_hover(|thumb| thumb.bg(rgb(palette.thumb_hover)))
                .thumb_active(|thumb| thumb.bg(rgb(palette.info)))
        })
}

pub(crate) struct FullName(pub(crate) String);

impl FullName {
    pub(crate) fn bubble(&self) -> Div {
        div()
            .debug_selector(|| "full-name-tooltip".into())
            .max_w(px(420.))
            .px_2()
            .py_1()
            .rounded_sm()
            .text_sm()
            .bg(rgb(theme().focus))
            .text_color(rgb(theme().fg))
            .child(self.0.clone())
    }
}

impl Render for FullName {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.bubble()
    }
}
