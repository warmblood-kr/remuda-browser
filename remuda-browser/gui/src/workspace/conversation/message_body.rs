use crate::document::web::{
    conversation_html, MarkdownHtml, MAX_MERMAID_SOURCE_BYTES, MERMAID_FENCE,
};
use crate::document::{
    browser::{Browser, ReadInlineImage},
    diagram,
};
use crate::theme::{is_dark, theme};
use gpui::{
    div, prelude::*, px, rgb, AnyElement, App, Context, HighlightStyle, ImageSource, RenderImage,
    SharedString, StyleRefinement, Task, WeakEntity, Window,
};
use gpui_kit::base::{SelectableText, TextView, TextViewStyle};
use remuda_client_core::terminal_links::Target;
use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    hash::{Hash, Hasher},
    sync::Arc,
};

type InlineImages = Arc<HashMap<String, Arc<RenderImage>>>;

#[derive(IntoElement)]
pub(super) struct MessageBody {
    pub key: String,
    pub text: String,
    pub reader: Option<WeakEntity<Browser>>,
}

struct Preview {
    html: SharedString,
    formatted: bool,
    parts: Arc<[MessagePart]>,
    images: InlineImages,
    _load: Option<Task<()>>,
}

enum MessagePart {
    Markup(SharedString),
    Diagram {
        source: SharedString,
        markup: SharedString,
    },
}

fn message_parts(body: SharedString) -> Vec<MessagePart> {
    // Only run the HTML fragment parser for messages containing Mermaid.
    if !diagram::enabled() || !body.contains(MERMAID_FENCE) {
        return vec![MessagePart::Markup(body)];
    }
    let dom = scraper::Html::parse_fragment(&body);
    let mut parts = Vec::new();
    let mut before = String::new();
    for node in dom.root_element().children() {
        let Some(block) = scraper::ElementRef::wrap(node) else {
            if let scraper::Node::Text(text) = node.value() {
                if !text.trim().is_empty() {
                    before.push_str(&crate::document::web::escape(text));
                }
            }
            continue;
        };
        // Keep nested fences as code so list and quote structure stays intact.
        let code = block
            .child_elements()
            .next()
            .filter(|code| {
                block.value().name() == "pre"
                    && code.value().name() == "code"
                    && code
                        .value()
                        .has_class("language-mermaid", scraper::CaseSensitivity::CaseSensitive)
            })
            .map(|code| code.text().collect::<String>())
            .filter(|source| !source.trim().is_empty() && source.len() <= MAX_MERMAID_SOURCE_BYTES);
        if let Some(source) = code {
            if !before.is_empty() {
                parts.push(MessagePart::Markup(std::mem::take(&mut before).into()));
            }
            parts.push(MessagePart::Diagram {
                source: source.into(),
                markup: block.html().replacen(MERMAID_FENCE, "<code>", 1).into(),
            });
        } else {
            before.push_str(&block.html());
        }
    }
    if !before.is_empty() {
        parts.push(MessagePart::Markup(before.into()));
    }
    parts
}

impl Preview {
    fn new(
        text: &str,
        reader: Option<ReadInlineImage>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let MarkdownHtml {
            body,
            formatted,
            images,
        } = conversation_html(text);
        let load = reader.filter(|_| !images.is_empty()).map(|read| {
            cx.on_release_in(window, |preview, window, _| {
                for image in preview.images.values() {
                    let _ = window.drop_image(image.clone());
                }
            })
            .detach();
            let task = cx.background_executor().spawn(async move {
                images
                    .into_iter()
                    .filter_map(|uri| read(&uri).map(|image| (uri, image)))
                    .collect::<HashMap<_, _>>()
            });
            cx.spawn(async move |view, cx| {
                let images = Arc::new(task.await);
                let _ = view.update(cx, |view, cx| {
                    view.images = images;
                    cx.notify();
                });
            })
        });
        let html: SharedString = body.into();
        Self {
            parts: message_parts(html.clone()).into(),
            html,
            formatted,
            images: Arc::default(),
            _load: load,
        }
    }
}

impl RenderOnce for MessageBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut version = DefaultHasher::new();
        self.text.hash(&mut version);
        self.reader.hash(&mut version);
        let key = SharedString::from(format!(
            "conversation-markup-{}-{}",
            self.key,
            version.finish()
        ));
        let read = self.reader.as_ref().and_then(|reader| {
            reader
                .upgrade()
                .and_then(|reader| reader.read(cx).inline_image_reader())
        });
        let preview = window.use_keyed_state(key.clone(), cx, |window, cx| {
            Preview::new(&self.text, read, window, cx)
        });
        let preview = preview.read(cx);
        let has_reader = self.reader.is_some();
        let drive_links = if has_reader {
            remuda::document::links::in_message(&self.text)
        } else {
            Default::default()
        };
        let content = div()
            .id(key.clone())
            .flex()
            .flex_col()
            .min_w_0()
            .gap_1()
            .text_sm()
            .line_height(px(22.))
            .whitespace_normal()
            .text_left();
        let images = preview.images.clone();
        let html = preview.html.clone();
        let content = if preview.formatted {
            let parts = preview.parts.clone();
            content
                .debug_selector(|| "conversation-markdown-body".into())
                .children(parts.iter().enumerate().map(|(index, part)| {
                    let key: SharedString = format!("{key}-{index}").into();
                    let markup = match part {
                        MessagePart::Markup(markup) | MessagePart::Diagram { markup, .. } => markup,
                    };
                    let text = rich_text(
                        key.clone(),
                        markup.clone(),
                        images.clone(),
                        self.reader.clone(),
                    );
                    match part {
                        MessagePart::Markup(_) => text.into_any_element(),
                        MessagePart::Diagram { source, .. } => {
                            super::diagram::block(
                                key,
                                source.clone(),
                                text.style(markdown_style().with_code_block(
                                    StyleRefinement::default().border_0().pt(px(4.)),
                                )),
                                window,
                                cx,
                            )
                        }
                    }
                }))
        } else {
            crate::widgets::selectable_text_region(content)
                .debug_selector(|| "conversation-plain-body".into())
                .child(SelectableText::new(key, self.text))
        };
        let links = drive_links.into_iter().filter(|uri| {
            let escaped = uri.replace('&', "&amp;");
            !html.contains(&format!("href=\"{escaped}\""))
                || (!images.contains_key(uri) && html.contains(&format!("src=\"{escaped}\"")))
        });
        content.when_some(self.reader, |body, reader| {
            body.child(drive_link_buttons(links, reader))
        })
    }
}

fn rich_text(
    key: SharedString,
    markup: SharedString,
    images: InlineImages,
    reader: Option<WeakEntity<Browser>>,
) -> TextView {
    let has_reader = reader.is_some();
    TextView::html(key, markup)
        .style(markdown_style())
        .link(move |link, _| match Target::parse(link.url.as_ref()) {
            Some(Target::Drive(_)) if has_reader => Some(link.clone()),
            Some(Target::Web(_)) => Some(link.clone()),
            _ => None,
        })
        .link_tooltip(|url, _, cx| {
            let label = link_tooltip(url);
            cx.new(|_| crate::widgets::FullName(label)).into()
        })
        .on_link_click(move |url, _, window, cx| {
            cx.stop_propagation();
            match Target::parse(url) {
                Some(Target::Drive(_)) => {
                    if let Some(reader) = &reader {
                        open_drive(reader, url, window, cx);
                    }
                }
                Some(Target::Web(url)) => cx.open_url(url.as_str()),
                _ => {}
            }
        })
        .image_source(move |uri| {
            images.get(uri.as_ref()).cloned().map_or_else(
                || ImageSource::from(|_: &mut Window, _: &mut App| None),
                ImageSource::from,
            )
        })
}

fn link_tooltip(uri: &str) -> String {
    match Target::parse(uri) {
        Some(Target::Drive(_)) => format!("Open in Remuda Document Browser\n{uri}"),
        Some(Target::Web(_)) => format!("Open in system browser\n{uri}"),
        _ => uri.to_owned(),
    }
}

fn markdown_style() -> TextViewStyle {
    let palette = theme();
    let secondary_surface = rgb(palette.doc_quote);
    // Kit starts from a light palette. Bind both text and block surfaces to
    // the workspace theme so nested blocks use the same colors as a quote.
    TextViewStyle::default()
        .with_dark(is_dark())
        .with_foreground(rgb(palette.fg).into())
        .with_muted_foreground(rgb(palette.muted).into())
        .with_link(rgb(palette.link).into())
        .with_selection(rgb(palette.selection).opacity(0.8).into())
        .with_code_background(rgb(palette.doc_code).into())
        .with_inline_code(HighlightStyle::default())
        .with_border(rgb(palette.doc_rule).into())
        .with_table(StyleRefinement::default().bg(secondary_surface))
        .with_blockquote_style(
            StyleRefinement::default()
                .bg(secondary_surface)
                .border_color(rgb(palette.accent)),
        )
}

fn drive_link_buttons(
    uris: impl Iterator<Item = String>,
    reader: WeakEntity<Browser>,
) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .children(uris.enumerate().map(|(index, uri)| {
            let name = uri.rsplit('/').next().unwrap_or_default();
            let reader = reader.clone();
            let tooltip = link_tooltip(&uri);
            super::action_button(
                format!("conversation-document-{index}"),
                name.to_owned(),
                false,
            )
            .accessibility_label(format!("Open {name}"))
            .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(tooltip.clone())).into())
            .text_color(rgb(theme().link))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                open_drive(&reader, &uri, window, cx);
            })
        }))
        .into_any_element()
}

fn open_drive(reader: &WeakEntity<Browser>, uri: &str, window: &mut Window, cx: &mut App) {
    let _ = reader.update(cx, |reader, cx| {
        window.dismiss_virtual_keyboard();
        reader.open_drive_link(uri);
        cx.notify();
    });
}

#[cfg(test)]
#[gpui::test]
fn conversation_links_use_the_theme_color_and_web_urls_open(cx: &mut gpui::TestAppContext) {
    use crate::theme::{self, Preference};

    struct TestView(gpui::Entity<Browser>);
    impl Render for TestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(400.))
                .child(gpui_kit::base::TextSelectionLayer)
                .child(MessageBody {
                    key: "web-link".into(),
                    text: "https://example.org/guide\n\n[Drive](remuda:///guide.md)".into(),
                    reader: Some(self.0.downgrade()),
                })
        }
    }
    cx.update(crate::widgets::init_kit);
    let (_, cx) = cx.add_window_view(|_, cx| {
        let focus = cx.focus_handle();
        TestView(cx.new(|cx| Browser::local(None, focus, cx)))
    });
    let preference = theme::preference();
    for choice in [Preference::Dark, Preference::Light] {
        theme::set_preference(choice);
        let link_color: gpui::Hsla = rgb(theme().link).into();
        let underlines = cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.painted_underlines()
        });
        assert_eq!(underlines.len(), 2);
        assert!(underlines
            .iter()
            .all(|underline| underline.color == link_color.opacity(0.4)));
    }
    theme::set_preference(preference);
    let bounds = cx.debug_bounds("conversation-markdown-body").unwrap();
    let position = gpui::point(bounds.left() + px(10.), bounds.top() + px(10.));
    cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
    cx.update(|window, app| {
        window.draw(app).clear(app);
        window.simulate_next_frame(app);
    });
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
    assert!(cx.debug_bounds("full-name-tooltip").is_some());
    let drive = "remuda:///guide.md#setup";
    let web = "https://example.org/guide?a=1&b=2#setup";
    assert_eq!(
        link_tooltip(drive),
        format!("Open in Remuda Document Browser\n{drive}")
    );
    assert_eq!(link_tooltip(web), format!("Open in system browser\n{web}"));
    cx.simulate_click(position, gpui::Modifiers::none());
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.org/guide")
    );
}

#[cfg(test)]
#[gpui::test]
fn previews_read_only_explicit_drive_images(cx: &mut gpui::TestAppContext) {
    use std::sync::Mutex;

    struct TestView(gpui::Entity<Preview>);
    impl Render for TestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    let requests = Arc::new(Mutex::new(Vec::new()));
    let read: ReadInlineImage = Arc::new({
        let requests = requests.clone();
        move |uri| {
            requests.lock().unwrap().push(uri.to_owned());
            let frame = image::Frame::new(image::RgbaImage::new(1, 1));
            Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])))
        }
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        TestView(cx.new(|cx| {
            Preview::new(
                "![Drive](remuda:///preview.png) ![Duplicate](remuda:///preview.png) \
                 ![Local](file:///private.png) ![External](https://example.org/pixel.png)",
                Some(read),
                window,
                cx,
            )
        }))
    });
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(view.0.read(cx).images.contains_key("remuda:///preview.png"));
        assert_eq!(*requests.lock().unwrap(), ["remuda:///preview.png"]);
    });
}

#[cfg(test)]
#[gpui::test]
fn conversation_markdown_surfaces_follow_the_workspace_palette(cx: &mut gpui::TestAppContext) {
    use crate::theme::{self, Preference};

    struct TestView;
    impl Render for TestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(440.)).bg(rgb(theme().bg)).child(MessageBody {
                key: "markdown-palette".into(),
                text: concat!(
                    "> Quoted `inline code` and [a link](https://example.org).\n",
                    ">\n> | Name | Value |\n> | --- | --- |\n> | Thread | Read |\n\n",
                    "```text\nA fenced example\n```",
                )
                .into(),
                reader: None,
            })
        }
    }

    cx.update(crate::widgets::init_kit);
    let (_, cx) = cx.add_window_view(|_, _| TestView);
    let old = theme::preference();
    for choice in [Preference::Dark, Preference::Light] {
        theme::set_preference(choice);
        let palette = theme();
        let quote_fill: gpui::Background = rgb(palette.doc_quote).into();
        let code_fill: gpui::Background = rgb(palette.doc_code).into();
        let quote_bar: gpui::Background = rgb(palette.accent).into();
        let (quads, underlines) = cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            (window.painted_quads(), window.painted_underlines())
        });
        assert!(
            quads.iter().any(|quad| quad.background == quote_bar),
            "missing themed quote rail for {choice:?}"
        );
        assert!(
            quads
                .iter()
                .filter(|quad| quad.background == quote_fill)
                .count()
                >= 2,
            "the table body should follow the quote surface palette"
        );
        assert!(
            quads
                .iter()
                .filter(|quad| quad.background == code_fill)
                .count()
                >= 3,
            "the table header, inline code and fence should use the neutral code surface"
        );
        let link_color: gpui::Hsla = rgb(palette.link).into();
        assert!(underlines
            .iter()
            .any(|line| line.color == link_color.opacity(0.4)));
        assert!(!quads
            .iter()
            .any(|quad| quad.background == gpui::white().into()));

        for (text, background) in [
            (palette.fg, palette.bg),
            (palette.fg, palette.doc_code),
            (palette.muted, palette.doc_quote),
            (palette.muted, palette.doc_code),
            (palette.link, palette.doc_quote),
            (palette.link, palette.doc_code),
        ] {
            assert!(theme::contrast(text, background) >= 4.5);
        }
        assert!(theme::contrast(palette.accent, palette.doc_quote) >= 3.);
        let selection = markdown_style().selection().to_rgb();
        for surface in [palette.bg, palette.doc_quote, palette.doc_code] {
            let selected = u32::from(rgb(surface).blend(selection)) >> 8;
            for foreground in [palette.fg, palette.muted, palette.link] {
                assert!(theme::contrast(foreground, selected) >= 4.5);
            }
        }
    }
    theme::set_preference(old);
}
