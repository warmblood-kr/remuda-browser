//! The document viewer's presentation and origin policy, shared by desktop and mobile.

use pulldown_cmark::{
    html, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd, TextMergeStream,
};
use remuda::drive::store::MAX_BLOB_BYTES;
use remuda_client_core::terminal_links::{decoded_path, DriveLink, Target};
use remuda_core::drive::VfsUri;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use url::Url;

mod mermaid;

const MAX_MARKDOWN_BYTES: u64 = 1024 * 1024;
const HTML: &str = "text/html; charset=utf-8";
const IMAGE_QUERY: &str = "remuda-image";
const INLINE_IMAGE_QUERY: &str = "remuda-inline-image=";
const ISOLATED_PAGE_PATH: &str = "diagram.md";
pub(crate) const MERMAID_FENCE: &str = "<code class=\"language-mermaid\">";
pub(crate) const MAX_MERMAID_SOURCE_BYTES: usize = 32 * 1024;
pub(super) const IMAGE_PAN_SCRIPT: &str = include_str!("image_pan.js");
const IMAGE_VIEWER: &str = r#"<!doctype html><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
:root{color-scheme:light dark}body{margin:0}main{height:100vh;overflow:auto}
img{display:block;height:auto;margin:0 auto;user-select:none}
</style>
<main><img src="?remuda-image" alt="" draggable="false"></main>"#;

fn image_viewer() -> Vec<u8> {
    format!("{IMAGE_VIEWER}<script>{IMAGE_PAN_SCRIPT}
window.remudaImageZoom = remudaImagePan(document.querySelector('img'), document.querySelector('main'), false).setZoom;</script>").into_bytes()
}

pub struct Page {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    scripts: Scripts,
    image: Option<(&'static str, Vec<u8>)>,
    inline_images: Vec<String>,
}

enum Scripts {
    None,
    ImageViewer,
    HtmlDocument,
    Mermaid(String),
}

impl Page {
    pub fn is_image(&self) -> bool {
        self.image.is_some()
    }

    pub fn allows_external_assets(&self) -> bool {
        matches!(self.scripts, Scripts::HtmlDocument)
    }

    pub fn inline_image(&self, url: &str) -> Option<&str> {
        let url = Url::parse(url).ok()?;
        let index = url
            .query()?
            .strip_prefix(INLINE_IMAGE_QUERY)?
            .parse::<usize>()
            .ok()?;
        self.inline_images.get(index).map(String::as_str)
    }

    pub fn response(&self, url: &str) -> (&'static str, &[u8]) {
        if let Ok(url) = Url::parse(url) {
            if let Some((mime, bytes)) = &self.image {
                if url.query() == Some(IMAGE_QUERY) {
                    return (mime, bytes);
                }
            }
            if matches!(self.scripts, Scripts::Mermaid(_)) && url.query() == Some(mermaid::QUERY) {
                return ("text/javascript; charset=utf-8", mermaid::source());
            }
        }
        (self.mime, &self.bytes)
    }
}

/// This generated page receives source as inert text on an isolated origin.
#[cfg(any(
    test,
    target_os = "macos",
    windows,
    target_os = "ios",
    target_os = "android"
))]
pub(super) fn diagram_page(source: &str, dark: bool) -> Option<Page> {
    if source.trim().is_empty() || source.len() > MAX_MERMAID_SOURCE_BYTES {
        return None;
    }
    let theme = if dark { "dark" } else { "default" };
    let mut body = format!(
        "<pre data-remuda-diagram=\"{theme}\">{MERMAID_FENCE}{}</code></pre>",
        escape(source)
    );
    let scripts = mermaid::prepare(&mut body);
    Some(Page {
        mime: HTML,
        bytes: wrap(&body).into_bytes(),
        scripts,
        image: None,
        inline_images: Vec::new(),
    })
}

fn is_html(path: &str) -> bool {
    matches!(extension(path).as_str(), "html" | "htm")
}

pub fn limit(path: &str) -> u64 {
    if is_html(path) || asset_type(path).is_some_and(|mime| mime.starts_with("image/")) {
        MAX_BLOB_BYTES
    } else {
        MAX_MARKDOWN_BYTES
    }
}

pub fn asset_type(path: &str) -> Option<&'static str> {
    Some(match extension(path).as_str() {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => return None,
    })
}

fn extension(path: &str) -> String {
    path.rsplit('/')
        .next()
        .unwrap_or(path)
        .rsplit_once('.')
        .map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase())
}

pub fn prepare(path: &str, original: &[u8]) -> Result<Page, &'static str> {
    if original.len() as u64 > limit(path) {
        return Err("This document is too large to preview.");
    }
    if let Some(mime) = asset_type(path).filter(|mime| mime.starts_with("image/")) {
        return Ok(Page {
            mime: HTML,
            bytes: image_viewer(),
            scripts: Scripts::ImageViewer,
            image: Some((mime, original.to_vec())),
            inline_images: Vec::new(),
        });
    }
    let ext = extension(path);
    let (mime, bytes, scripts) = match ext.as_str() {
        "md" | "markdown" | "txt" | "html" | "htm" => {
            let source =
                super::media::text_source(original).ok_or("This document is not UTF-8 text.")?;
            match ext.as_str() {
                "md" | "markdown" => {
                    let mut body = markdown_html(source).body;
                    let scripts = mermaid::prepare(&mut body);
                    (HTML, wrap(&body).into_bytes(), scripts)
                }
                "txt" => (
                    HTML,
                    wrap(&format!("<pre>{}</pre>", escape(source))).into_bytes(),
                    Scripts::None,
                ),
                _ => (HTML, original.to_vec(), Scripts::HtmlDocument),
            }
        }
        _ => {
            let text = super::media::text_source(original)
                .ok_or("This document format is unavailable in the WebView.")?;
            (
                HTML,
                wrap(&format!("<pre>{}</pre>", escape(text))).into_bytes(),
                Scripts::None,
            )
        }
    };
    let (bytes, inline_images) = project_inline_images(bytes);
    Ok(Page {
        mime,
        bytes,
        scripts,
        image: None,
        inline_images,
    })
}

// Project only statically declared Drive image sources into the document's
// origin. Other requests still go through the existing same-directory rules.
fn project_inline_images(bytes: Vec<u8>) -> (Vec<u8>, Vec<String>) {
    use scraper::{Html, Node, Selector};

    let source = std::str::from_utf8(&bytes).expect("prepared UTF-8 document");
    if !source.contains("remuda:") {
        return (bytes, Vec::new());
    }
    let mut document = Html::parse_document(source);
    let images = Selector::parse("img[src]").expect("static image selector");
    let sources: Vec<_> = document
        .select(&images)
        .filter_map(|image| {
            let uri = image.attr("src")?;
            let Some(Target::Drive(target)) = Target::parse(uri) else {
                return None;
            };
            asset_type(&target.document.path).filter(|mime| mime.starts_with("image/"))?;
            Some((image.id(), uri.to_owned()))
        })
        .take(remuda::document::html::MAX_IMAGES)
        .collect();
    if sources.is_empty() {
        return (bytes, Vec::new());
    }
    let mut uris = Vec::new();
    for (id, uri) in sources {
        let index = uris
            .iter()
            .position(|entry| entry == &uri)
            .unwrap_or_else(|| {
                uris.push(uri);
                uris.len() - 1
            });
        let mut node = document.tree.get_mut(id).expect("selected image");
        if let Node::Element(element) = node.value() {
            if let Some((_, src)) = element
                .attrs
                .iter_mut()
                .find(|(name, _)| name.local.as_str() == "src")
            {
                *src = format!("?{INLINE_IMAGE_QUERY}{index}").as_str().into();
            }
        }
    }
    (document.html().into_bytes(), uris)
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn wrap(body: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
:root{{color-scheme:light dark;background:Canvas;color:CanvasText}}body{{font:16px/1.55 system-ui,sans-serif;margin:clamp(12px,4vw,42px);overflow-wrap:anywhere}}
table{{border-collapse:collapse;display:block;max-width:100%;overflow-x:auto;margin:1em 0}}
th,td{{border:1px solid color-mix(in srgb, currentColor 28%, transparent);padding:.35em .65em;text-align:start}}
th,pre,code{{background:color-mix(in srgb,currentColor 8%,transparent)}}
pre{{padding:.7em;overflow:auto}}blockquote{{border-inline-start:.2em solid;padding-inline-start:1em;margin-inline-start:0}}
img{{max-width:100%;height:auto}}
@media print {{
    :root{{color-scheme:light}}
    body{{font-size:10.5pt;line-height:1.4;margin:0}}
    h1,h2,h3,h4,h5,h6{{break-after:avoid}}
    p,li{{orphans:3;widows:3}}
    table{{display:table;overflow:visible}}
    tr,img{{break-inside:avoid}}
    pre{{white-space:pre-wrap;overflow:visible}}
}}
</style></head><body>{body}</body></html>"#
    )
}

pub struct MarkdownHtml {
    pub body: String,
    pub formatted: bool,
    pub images: Vec<String>,
}

/// Generate inert markup for document and conversation views.
pub fn markdown_html(source: &str) -> MarkdownHtml {
    let source = remuda::document::markdown::pipe_tables(source);
    let events = Parser::new_ext(
        &source,
        remuda::document::markdown::options() | Options::ENABLE_HEADING_ATTRIBUTES,
    );
    render_markdown(heading_anchors(events), false)
}

fn heading_anchors<'a>(
    mut events: impl Iterator<Item = Event<'a>>,
) -> impl Iterator<Item = Event<'a>> {
    let mut buffered = VecDeque::new();
    let mut used = HashMap::new();
    std::iter::from_fn(move || {
        if let Some(event) = buffered.pop_front() {
            return Some(event);
        }
        let mut start = events.next()?;
        if let Event::Start(Tag::Heading {
            id, classes, attrs, ..
        }) = &mut start
        {
            let mut title = String::new();
            for event in events.by_ref() {
                match &event {
                    Event::Text(text) | Event::Code(text) => title.push_str(text),
                    Event::SoftBreak | Event::HardBreak => title.push(' '),
                    _ => {}
                }
                let end = matches!(&event, Event::End(TagEnd::Heading(_)));
                buffered.push_back(event);
                if end {
                    break;
                }
            }
            let base = id
                .take()
                .map_or_else(|| heading_slug(&title), |id| id.to_string());
            if !base.is_empty() {
                let mut anchor = base.clone();
                let mut suffix = used.get(&base).copied().unwrap_or(1);
                while used.contains_key(&anchor) {
                    anchor = format!("{base}-{suffix}");
                    suffix += 1;
                }
                used.insert(base, suffix);
                used.entry(anchor.clone()).or_insert(1);
                *id = Some(anchor.into());
            }
            // Heading attributes are allowed solely to supply a stable ID.
            classes.clear();
            attrs.clear();
        }
        Some(start)
    })
}

fn heading_slug(title: &str) -> String {
    title
        .trim()
        .chars()
        .flat_map(char::to_lowercase)
        .filter_map(|ch| match ch {
            ch if ch.is_whitespace() => Some('-'),
            '-' | '_' => Some(ch),
            ch if ch.is_alphanumeric() => Some(ch),
            _ => None,
        })
        .collect()
}

/// Render chat Markdown with line breaks and bare conversation links.
pub fn conversation_html(source: &str) -> MarkdownHtml {
    let source = remuda::document::markdown::pipe_tables(source);
    let parser = Parser::new_ext(&source, remuda::document::markdown::options());
    let mut protected = 0;
    let events = TextMergeStream::new(parser).flat_map(|event| match event {
        Event::Start(
            Tag::Link { .. } | Tag::Image { .. } | Tag::CodeBlock(_) | Tag::MetadataBlock(_),
        ) => {
            protected += 1;
            vec![event]
        }
        Event::End(TagEnd::Link | TagEnd::Image | TagEnd::CodeBlock | TagEnd::MetadataBlock(_)) => {
            protected -= 1;
            vec![event]
        }
        Event::Text(text) if protected == 0 => linkify_text(text),
        _ => vec![event],
    });
    let mut inside_link = false;
    let mut linked_image = false;
    let events = events.flat_map(|event| match &event {
        Event::Start(Tag::Link { .. }) => {
            inside_link = true;
            vec![event]
        }
        Event::End(TagEnd::Link) => {
            inside_link = false;
            vec![event]
        }
        Event::Start(Tag::Image { dest_url, .. })
            if !inside_link && matches!(Target::parse(dest_url), Some(Target::Drive(_))) =>
        {
            linked_image = true;
            vec![
                Event::Start(Tag::Link {
                    link_type: LinkType::Inline,
                    dest_url: dest_url.clone(),
                    title: "".into(),
                    id: "".into(),
                }),
                event,
            ]
        }
        Event::End(TagEnd::Image) if linked_image => {
            linked_image = false;
            vec![event, Event::End(TagEnd::Link)]
        }
        _ => vec![event],
    });
    render_markdown(events, true)
}

fn in_plain_text(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let separator = |ch: char| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '`');
    let mut offset = 0;
    text.split_inclusive(separator).filter_map(move |word| {
        let start = offset;
        offset += word.len();
        let word = word.trim_end_matches(separator);
        let candidate = word.trim_start_matches(['(', '[', '\'', '“', '‘']);
        let prefix = word.len() - candidate.len();
        let uri = trim_sentence_end(candidate);
        matches!(Target::parse(uri), Some(Target::Drive(_) | Target::Web(_)))
            .then_some(start + prefix..start + prefix + uri.len())
    })
}

fn trim_sentence_end(mut uri: &str) -> &str {
    loop {
        uri = uri.trim_end_matches(['.', ',', '!', '?', ':', ';', '\'', '”', '’']);
        let (open, close) = match uri.as_bytes().last() {
            Some(b')') => (b'(', b')'),
            Some(b']') => (b'[', b']'),
            _ => return uri,
        };
        if uri.bytes().filter(|&ch| ch == close).count()
            <= uri.bytes().filter(|&ch| ch == open).count()
        {
            return uri;
        }
        uri = &uri[..uri.len() - 1];
    }
}

fn linkify_text(text: CowStr<'_>) -> Vec<Event<'_>> {
    if !text.contains("://") {
        return vec![Event::Text(text)];
    }
    let mut events = Vec::new();
    let mut end_of_link = 0;
    for range in in_plain_text(&text) {
        if end_of_link < range.start {
            events.push(Event::Text(
                text[end_of_link..range.start].to_owned().into(),
            ));
        }
        let uri = &text[range.clone()];
        events.push(Event::Start(Tag::Link {
            link_type: LinkType::Autolink,
            dest_url: uri.to_owned().into(),
            title: "".into(),
            id: "".into(),
        }));
        events.push(Event::Text(uri.to_owned().into()));
        events.push(Event::End(TagEnd::Link));
        end_of_link = range.end;
    }
    if events.is_empty() {
        return vec![Event::Text(text)];
    }
    if end_of_link < text.len() {
        events.push(Event::Text(text[end_of_link..].to_owned().into()));
    }
    events
}

fn render_markdown<'a>(
    events: impl Iterator<Item = Event<'a>>,
    keep_line_breaks: bool,
) -> MarkdownHtml {
    let mut body = String::new();
    let mut formatted = false;
    let mut images = Vec::new();
    html::push_html(
        &mut body,
        events.map(|event| match event {
            Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
            Event::SoftBreak if keep_line_breaks => Event::HardBreak,
            Event::Start(Tag::MetadataBlock(_)) => {
                formatted = true;
                Event::Html(CowStr::Borrowed("<pre class=\"metadata\">"))
            }
            Event::End(TagEnd::MetadataBlock(_)) => Event::Html(CowStr::Borrowed("</pre>")),
            other => {
                if matches!(&other, Event::Start(tag) if !matches!(tag, Tag::Paragraph))
                    || matches!(&other, Event::Rule | Event::HardBreak | Event::Code(_))
                {
                    formatted = true;
                }
                if let Event::Start(Tag::Image { dest_url, .. }) = &other {
                    if images.len() < 4
                        && !images.iter().any(|uri| uri == dest_url.as_ref())
                        && matches!(Target::parse(dest_url), Some(Target::Drive(_)))
                    {
                        images.push(dest_url.to_string());
                    }
                }
                other
            }
        }),
    );
    MarkdownHtml {
        body,
        formatted,
        images,
    }
}

pub enum Navigation {
    Page,
    Drive(DriveLink),
    External(Url),
    Deny,
}

pub struct Origin {
    document: Option<VfsUri>,
    url: Url,
    windows_https: bool,
}

impl Origin {
    pub fn new(uri: &str, scheme: &str, windows_https: bool) -> Option<Self> {
        Self::with_document(Some(VfsUri::parse(uri).ok()?), scheme, windows_https)
    }

    /// Generated previews have no Drive context or external navigation.
    pub fn isolated(scheme: &str, windows_https: bool) -> Option<Self> {
        Self::with_document(None, scheme, windows_https)
    }

    fn with_document(document: Option<VfsUri>, scheme: &str, windows_https: bool) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let name = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = document
            .as_ref()
            .map_or(ISOLATED_PAGE_PATH, |uri| uri.path.as_str());
        let mut url = Url::parse(&format!("{scheme}://document-{name}.invalid/")).ok()?;
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(path.split('/'));
        Some(Self {
            document,
            url,
            windows_https,
        })
    }

    #[cfg(any(test, not(target_os = "android")))]
    pub fn url(&self) -> &Url {
        &self.url
    }

    #[cfg(any(windows, target_os = "android", test))]
    pub fn https_url(&self) -> Option<Url> {
        if !self.windows_https {
            return None;
        }
        Url::parse(&format!(
            "https://{}.{}{}",
            self.url.scheme(),
            self.url.host_str()?,
            &self.url[url::Position::BeforePath..],
        ))
        .ok()
    }

    fn path(&self, url: &Url) -> Option<String> {
        let host = self.url.host_str()?;
        let matches = (url.scheme() == self.url.scheme() && url.host_str() == Some(host))
            || (self.windows_https
                && url.scheme() == "https"
                && url.host_str() == Some(format!("{}.{host}", self.url.scheme()).as_str()));
        if !matches
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return None;
        }
        decoded_path(url.path_segments()?)
    }

    pub fn resolve(&self, target: &str) -> Navigation {
        let Ok(url) = Url::parse(target) else {
            return Navigation::Deny;
        };
        let path = self.path(&url);
        let Some(document) = &self.document else {
            return if path.as_deref() == Some(ISOLATED_PAGE_PATH) {
                Navigation::Page
            } else {
                Navigation::Deny
            };
        };
        if let Some(path) = path {
            return if document.path == path {
                Navigation::Page
            } else {
                Navigation::Drive(DriveLink {
                    document: VfsUri {
                        cluster: document.cluster.clone(),
                        path,
                    },
                    fragment: url.fragment().map(str::to_owned),
                    evidence: None,
                })
            };
        }
        if url.scheme() == "remuda" {
            return match Target::parse(target) {
                Some(Target::Drive(link)) => Navigation::Drive(link),
                _ => Navigation::Deny,
            };
        }
        if matches!(url.scheme(), "http" | "https")
            && url
                .host_str()
                .is_some_and(|host| !host.ends_with(".invalid"))
            && url.username().is_empty()
            && url.password().is_none()
        {
            return Navigation::External(url);
        }
        Navigation::Deny
    }

    pub fn is_page(&self, url: &str) -> bool {
        matches!(self.resolve(url), Navigation::Page)
    }

    pub fn asset(&self, url: &str) -> Option<(&'static str, String)> {
        let document = self.document.as_ref()?;
        let path = self.path(&Url::parse(url).ok()?)?;
        let directory = document
            .path
            .rsplit_once('/')
            .map_or("", |(directory, _)| directory);
        if !directory.is_empty()
            && !path
                .strip_prefix(directory)
                .is_some_and(|suffix| suffix.starts_with('/'))
        {
            return None;
        }
        Some((
            asset_type(&path)?,
            VfsUri::format(document.cluster.as_deref().unwrap_or(""), &path),
        ))
    }

    pub fn policy(&self, page: &Page) -> String {
        let origin = if self.windows_https {
            format!(
                "https://{}.{}",
                self.url.scheme(),
                self.url.host_str().unwrap()
            )
        } else {
            format!("{}://{}", self.url.scheme(), self.url.host_str().unwrap())
        };
        let external = if page.allows_external_assets() {
            " https:"
        } else {
            ""
        };
        let scripts = match &page.scripts {
            Scripts::ImageViewer | Scripts::HtmlDocument => {
                format!("{origin}{external} 'unsafe-inline'")
            }
            Scripts::Mermaid(nonce) => format!("'nonce-{nonce}'"),
            Scripts::None => "'none'".into(),
        };
        format!(
            "default-src 'none'; script-src {scripts}; style-src {origin}{external} 'unsafe-inline'; img-src {origin} data:; font-src {origin}{external}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_preview_loads_relative_assets_from_the_csp_origin() {
        let origin = Origin::new(
            "remuda://cluster/reports/한 글/index.html",
            "remuda-preview",
            true,
        )
        .unwrap();
        let page = origin.https_url().unwrap();
        let script = page.join("app.js").unwrap();
        assert!(origin.is_page(page.as_str()));
        assert_eq!(
            origin.asset(script.as_str()).unwrap().1,
            "remuda://cluster/reports/한 글/app.js"
        );
        assert!(origin
            .policy(&prepare("index.html", b"").unwrap())
            .contains(&page.origin().ascii_serialization()));
    }

    #[test]
    fn only_html_documents_can_load_https_scripts_styles_and_fonts() {
        for https in [false, true] {
            let origin =
                Origin::new("remuda:///reports/index.html", "remuda-preview", https).unwrap();
            let url = origin.https_url().unwrap_or_else(|| origin.url().clone());
            let source = &url[..url::Position::BeforePath];
            let html = prepare("index.html", b"<div>Preview</div>").unwrap();
            let policy = origin.policy(&html);
            assert!(html.allows_external_assets());
            assert!(policy.contains(&format!("script-src {source} https: 'unsafe-inline';")));
            assert!(policy.contains(&format!("style-src {source} https: 'unsafe-inline';")));
            assert!(policy.contains(&format!("font-src {source} https:;")));
            assert!(policy.contains("default-src 'none';"));
            assert!(policy.contains("form-action 'none';"));
            assert_eq!(
                policy
                    .split([' ', ';'])
                    .filter(|source| *source == "https:")
                    .count(),
                3,
            );

            for path in ["note.md", "note.txt", "image.png"] {
                let page = prepare(path, b"content").unwrap();
                assert!(!page.allows_external_assets(), "{path}");
                assert!(
                    !origin
                        .policy(&page)
                        .split([' ', ';'])
                        .any(|source| source == "https:"),
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn markdown_preview_generates_unique_heading_anchors() {
        let content = "[Jump](#next-단계)\n\n## Next *단계*!\n\n## Next 단계\n\n## Custom {#custom-id onclick=bad}";
        let page = prepare("notes.md", content.as_bytes()).unwrap();
        let html = String::from_utf8(page.bytes).unwrap();
        assert!(
            html.contains(r##"href="#next-%EB%8B%A8%EA%B3%84""##),
            "{html}"
        );
        assert!(
            html.contains(r#"<h2 id="next-단계">Next <em>단계</em>!</h2>"#),
            "{html}"
        );
        assert!(html.contains(r#"<h2 id="next-단계-1">"#), "{html}");
        assert!(html.contains(r#"<h2 id="custom-id">Custom</h2>"#), "{html}");
        assert!(!html.contains("onclick"));
    }

    #[test]
    fn drive_fragments_survive_relative_and_absolute_navigation() {
        for windows_https in [false, true] {
            let origin = Origin::new(
                "remuda://team/guide/index.md",
                "remuda-preview",
                windows_https,
            )
            .unwrap();
            let page = origin.https_url().unwrap_or_else(|| origin.url().clone());
            assert!(origin.is_page(page.join("#intro").unwrap().as_str()));
            let relative = page.join("../issue%232.html#next%20steps").unwrap();
            for target in [
                relative.as_str(),
                "remuda://team/issue%232.html#next%20steps",
            ] {
                let Navigation::Drive(link) = origin.resolve(target) else {
                    panic!("expected Drive navigation for {target}");
                };
                assert_eq!(link.uri(), "remuda://team/issue#2.html");
                assert_eq!(link.fragment.as_deref(), Some("next%20steps"));
            }
            assert!(matches!(
                origin.resolve("https://example.org/guide#intro"),
                Navigation::External(target) if target.fragment() == Some("intro")
            ));
        }
    }

    #[test]
    fn both_table_spellings_render_semantic_headers_and_cells() {
        for source in [
            "|col1|col2|\n|val1|val2|",
            "|col1|col2|\n|--|--|\n|val1|val2|",
        ] {
            let page = prepare("notes.md", source.as_bytes()).unwrap();
            let html = String::from_utf8(page.bytes).unwrap();
            assert!(html.contains("<th>col1</th><th>col2</th>"), "{html}");
            assert!(html.contains("<td>val1</td><td>val2</td>"), "{html}");
            assert!(matches!(page.scripts, Scripts::None));
        }
    }

    #[test]
    fn preserves_fences_and_escapes_raw_html_in_markdown() {
        let html = markdown_html(
            "~~~text\n|col1|col2|\n|val1|val2|\n~~~\n\n| prose |\n\n<script>alert(1)</script>\n\n[next](remuda:///guide.md)",
        ).body;
        assert!(!html.contains("<table>"));
        assert!(!html.contains("<script>"));
        assert!(html.contains("href=\"remuda:///guide.md\""));
    }

    #[test]
    fn conversation_markup_shares_table_html_and_collects_only_explicit_drive_images() {
        let content = markdown_html(
            "**Ready**\n\n| Test | Result |\n|---|---|\n| Scope | Pass |\n\n\
             ![Preview](remuda:///preview.png) ![Duplicate](remuda:///preview.png)\n\n\
             ![External](https://example.org/pixel.png) ![Local](file:///private.png)\n\n\
             <script>alert(1)</script>",
        );
        assert!(content.formatted);
        assert!(content.body.contains("<strong>Ready</strong>"));
        assert!(content.body.contains("<table>"));
        assert!(content.body.contains("<td>Scope</td>"));
        assert!(!content.body.contains("<script>"));
        assert_eq!(content.images, ["remuda:///preview.png"]);
        assert!(!markdown_html("Plain message\nwith a line break.").formatted);
    }

    #[test]
    fn chat_links_bare_uris_without_linkifying_code_or_nested_labels() {
        let html = conversation_html(
            "See (https://example.org/wiki/Topic_(guide)?a=1&b=2), http://example.org.\n\
             Read **remuda:///notes/my_plan.md**! `remuda:///literal`\n\n\
             [https://example.org/label](https://example.org/actual)\n\n\
             ```text\nhttps://example.org/sample\n```\n\n\
             file:///private.txt remuda:///../escape",
        )
        .body;
        for href in [
            "https://example.org/wiki/Topic_(guide)?a=1&amp;b=2",
            "http://example.org",
            "remuda:///notes/my_plan.md",
            "https://example.org/actual",
        ] {
            assert!(html.contains(&format!("href=\"{href}\"")), "{html}");
        }
        assert_eq!(html.matches("<a ").count(), 4, "{html}");
        assert!(html.contains("<br"), "{html}");
        assert!(html.contains("<code>remuda:///literal</code>"), "{html}");
    }

    #[test]
    fn conversation_drive_images_link_to_the_full_resolution_document() {
        let html = conversation_html(
            "![Chart](remuda:///charts/summary.png)\n\n\
             [![Linked](remuda:///other.png)](https://example.org)\n\n\
             ![Remote](https://example.org/chart.png)",
        )
        .body;
        assert!(
            html.contains("<a href=\"remuda:///charts/summary.png\"><img"),
            "{html}"
        );
        assert!(
            html.contains("<a href=\"https://example.org\"><img"),
            "{html}"
        );
        assert!(!html.contains("href=\"https://example.org/chart.png\""));
    }

    #[test]
    fn image_view_serves_the_original_bytes_and_type() {
        let original = b"image fixture";
        let page = prepare("picture.png", original).unwrap();
        assert!(page.is_image());
        assert_eq!(
            page.response("https://document-1.invalid/picture.png").0,
            HTML
        );
        assert_eq!(
            page.response("https://document-1.invalid/picture.png?remuda-image"),
            ("image/png", original.as_slice())
        );
    }

    #[test]
    fn navigation_and_resources_keep_the_granted_origin_separate() {
        let origin = Origin::new("remuda://team/guide/index.md", "https", false).unwrap();
        let url = |path: &str| origin.url().join(path).unwrap().to_string();
        assert!(origin.is_page(&url("#note")));
        assert!(matches!(
            origin.resolve("remuda://team/guide/%ED%95%9C%EA%B8%80%20notes.md"),
            Navigation::Drive(link) if link.document.cluster.as_deref() == Some("team") && link.document.path == "guide/한글 notes.md"
        ));
        assert!(matches!(
            origin.resolve("remuda://team/%2e%2e/secret.md"),
            Navigation::Deny
        ));
        assert!(
            matches!(origin.resolve(&url("../next.md")), Navigation::Drive(link) if link.document.cluster.as_deref() == Some("team") && link.document.path == "next.md")
        );
        assert!(matches!(
            origin.resolve("https://github.com/warmblood-kr/remuda"),
            Navigation::External(_)
        ));
        assert!(matches!(
            origin.resolve("file:///etc/passwd"),
            Navigation::Deny
        ));
        assert!(matches!(
            origin.resolve("https://document-999.invalid/next.md"),
            Navigation::Deny
        ));
        assert!(origin.asset(&url("../secret.png")).is_none());
        assert_eq!(
            origin.asset(&url("picture.png")).unwrap().1,
            "remuda://team/guide/picture.png"
        );
    }
}
