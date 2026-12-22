//! Resource policy shared by native document surfaces.

use crate::document::web::{self, Navigation, Origin, Page};
use remuda::drive::store::MAX_BLOB_BYTES;
use std::sync::Arc;

pub(crate) type ReadAsset = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

pub(crate) enum Source<'a> {
    Document { uri: &'a str, asset: ReadAsset },
    Diagram(super::diagram::Reply),
}

impl Source<'_> {
    pub(super) fn prepare(
        self,
        scheme: &str,
        https: bool,
    ) -> Result<(Origin, ReadAsset, Option<super::diagram::Reply>), &'static str> {
        match self {
            Self::Document { uri, asset } => Ok((
                Origin::new(uri, scheme, https).ok_or("Invalid preview origin")?,
                asset,
                None,
            )),
            Self::Diagram(reply) => Ok((
                Origin::isolated(scheme, https).ok_or("Invalid diagram origin")?,
                Arc::new(|_| None),
                Some(reply),
            )),
        }
    }
}

pub(crate) fn interaction_script(open_link: &str, show_images: bool) -> String {
    let pan = web::IMAGE_PAN_SCRIPT;
    let interactions = include_str!("preview_interactions.js");
    format!("(() => {{ {pan}\n{interactions}\ninstallPreviewInteractions({open_link}, {show_images}); }})()")
}

pub(super) fn fragment_script(fragment: &str) -> String {
    let hash = serde_json::to_string(&format!("#{fragment}")).expect("serialize fragment");
    format!(
        r#"(() => {{
            const hash = {hash};
            const target = new URL(location.href);
            target.hash = hash;
            if (target.href !== location.href) {{
                location.hash = hash;
                return;
            }}
            // A repeated link should return to the anchor after manual scrolling.
            let id = hash.slice(1);
            try {{ id = decodeURIComponent(id); }} catch {{}}
            const element = document.getElementById(id) || document.getElementsByName(id)[0];
            if (element) element.scrollIntoView();
            else if (!id || id.toLowerCase() === 'top') window.scrollTo(0, 0);
        }})()"#
    )
}

pub(crate) fn enabled() -> bool {
    !std::env::var("REMUDA_NATIVE_DOCUMENT_WEBVIEW")
        .is_ok_and(|value| value == "false" || value == "0")
}

pub(crate) fn read(
    origin: &Origin,
    url: &str,
    page: &Page,
    asset: &ReadAsset,
) -> Option<(&'static str, Vec<u8>)> {
    if origin.is_page(url) {
        if let Some(reference) = page.inline_image(url) {
            let Navigation::Drive(link) = origin.resolve(reference) else {
                return None;
            };
            let mime =
                web::asset_type(&link.document.path).filter(|mime| mime.starts_with("image/"))?;
            let uri = if link.evidence.is_some() {
                link.share_uri()
            } else {
                link.uri()
            };
            return read_asset(asset, mime, &uri);
        }
        let (mime, bytes) = page.response(url);
        return Some((mime, bytes.to_vec()));
    }
    let (mime, uri) = origin.asset(url)?;
    read_asset(asset, mime, &uri)
}

fn read_asset(asset: &ReadAsset, mime: &'static str, uri: &str) -> Option<(&'static str, Vec<u8>)> {
    let bytes = asset(uri)?;
    (bytes.len() as u64 <= MAX_BLOB_BYTES).then_some((mime, bytes))
}

#[cfg(test)]
#[test]
fn native_inline_evidence_keeps_its_digest() {
    let origin = Origin::new("remuda:///index.md", "remuda-preview", true).unwrap();
    let reference = format!("remuda:///chart.png?sha256={}", "f".repeat(64));
    let page = web::prepare("index.md", format!("![Chart]({reference})").as_bytes()).unwrap();
    let url = origin
        .https_url()
        .unwrap()
        .join("?remuda-inline-image=0")
        .unwrap();
    let read_image: ReadAsset = Arc::new(move |uri| {
        assert_eq!(uri, reference);
        None
    });
    assert!(read(&origin, url.as_str(), &page, &read_image).is_none());
}

#[cfg(test)]
#[test]
fn only_declared_absolute_drive_images_are_mapped_to_the_view_origin() {
    let origin = Origin::new("remuda:///reports/index.md", "remuda-preview", true).unwrap();
    let page = web::prepare(
        "reports/index.md",
        b"![Chart](remuda:///charts/summary.png)\n\n[Text](remuda:///charts/summary.md)",
    )
    .unwrap();
    assert!(origin.policy(&page).contains("script-src 'none'"));
    let html = String::from_utf8_lossy(&page.bytes);
    assert!(html.contains("src=\"?remuda-inline-image=0\""));
    assert!(html.contains("href=\"remuda:///charts/summary.md\""));
    let read_image: ReadAsset = Arc::new(|uri| {
        assert_eq!(uri, "remuda:///charts/summary.png");
        Some(b"chart".to_vec())
    });
    let url = origin.https_url().unwrap();
    let mapped = url.join("?remuda-inline-image=0").unwrap();
    assert_eq!(
        read(&origin, mapped.as_str(), &page, &read_image),
        Some(("image/png", b"chart".to_vec()))
    );
    let no_access: ReadAsset = Arc::new(|_| None);
    assert!(read(&origin, mapped.as_str(), &page, &no_access).is_none());
    let bypass = url
        .join("/charts/summary.png?remuda-inline-image=0")
        .unwrap();
    assert!(read(&origin, bypass.as_str(), &page, &read_image).is_none());
}

#[cfg(test)]
#[test]
fn svg_assets_use_the_existing_vector_image_routes_and_permissions() {
    let original = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path d="M4 4 L60 60"/></svg>"#;
    let svg = web::prepare("reports/diagram.SVG", original).unwrap();
    let image_url = "https://document-1.invalid/diagram.SVG?remuda-image";
    assert!(svg.is_image());
    assert_eq!(
        svg.response(image_url),
        ("image/svg+xml", original.as_slice())
    );

    let origin = Origin::new("remuda:///reports/index.html", "remuda-preview", true).unwrap();
    let url = origin.https_url().unwrap();
    let html = web::prepare("reports/index.html", b"<img src=diagram.SVG>").unwrap();
    let svg_asset = url.join("diagram.SVG").unwrap();
    let read_svg: ReadAsset = Arc::new(|uri| {
        assert_eq!(uri, "remuda:///reports/diagram.SVG");
        Some(original.to_vec())
    });
    assert_eq!(
        read(&origin, svg_asset.as_str(), &html, &read_svg),
        Some(("image/svg+xml", original.to_vec()))
    );
    let origin = Origin::new("remuda:///reports/index.md", "remuda-preview", true).unwrap();
    let md = web::prepare(
        "reports/index.md",
        b"![Diagram](remuda:///reports/diagram.SVG)",
    )
    .unwrap();
    assert!(origin.policy(&md).contains("script-src 'none'"));
    let mapped = origin
        .https_url()
        .unwrap()
        .join("?remuda-inline-image=0")
        .unwrap();
    assert_eq!(
        read(&origin, mapped.as_str(), &md, &read_svg),
        Some(("image/svg+xml", original.to_vec()))
    );
    let no_access: ReadAsset = Arc::new(|_| None);
    assert!(read(&origin, mapped.as_str(), &md, &no_access).is_none());
}

#[cfg(test)]
#[test]
fn mermaid_preview_permits_only_its_app_script_and_keeps_markdown_code() {
    let plain = web::prepare("plain.md", b"~~~text\nmermaid\n~~~").unwrap();
    let plain_origin = Origin::new("remuda:///plain.md", "remuda-preview", true).unwrap();
    assert!(plain_origin.policy(&plain).contains("script-src 'none'"));

    let source = b"~~~mermaid\nflowchart LR\n A --> B\n~~~\n\n<script src=bad.js></script>";
    let diagram = web::prepare("diagram.md", source).unwrap();
    let origin = Origin::new("remuda:///diagram.md", "remuda-preview", true).unwrap();
    let rendered = String::from_utf8_lossy(&diagram.bytes);
    assert!(rendered.contains("class=\"language-mermaid\""));
    assert!(rendered.contains("&lt;script src=bad.js&gt;"));
    let nonce = rendered
        .split_once("<script nonce=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    assert!(origin
        .policy(&diagram)
        .contains(&format!("script-src 'nonce-{nonce}';")));
    let another = web::prepare("diagram.md", source).unwrap();
    assert!(!origin.policy(&another).contains(nonce));
    let bundle = origin.https_url().unwrap().join("?remuda-mermaid").unwrap();
    let no_drive_access: ReadAsset = Arc::new(|_| panic!("app bundle is not a Drive read"));
    let (mime, js) = read(&origin, bundle.as_str(), &diagram, &no_drive_access).unwrap();
    assert_eq!(mime, "text/javascript; charset=utf-8");
    assert!(js.ends_with(include_bytes!("web/mermaid_preview.js")));
    assert!(read(&plain_origin, bundle.as_str(), &plain, &no_drive_access).is_none());
}

#[cfg(test)]
#[test]
fn generated_diagrams_have_no_drive_or_external_navigation() {
    let page = web::diagram_page("flowchart LR\n A[&<B>] --> C", true).unwrap();
    let html = std::str::from_utf8(&page.bytes).unwrap();
    assert!(html.contains("data-remuda-diagram=\"dark\""));
    assert!(html.contains(" A[&amp;&lt;B&gt;] --&gt; C"));
    let no_assets: ReadAsset = Arc::new(|_| panic!("generated diagram has no asset reader"));
    for https in [false, true] {
        let origin = Origin::isolated("remuda-preview", https).unwrap();
        let url = origin.https_url().unwrap_or_else(|| origin.url().clone());
        assert_eq!(
            read(&origin, url.as_str(), &page, &no_assets).unwrap().1,
            page.bytes
        );
        let script = url.join("?remuda-mermaid").unwrap();
        assert_eq!(
            read(&origin, script.as_str(), &page, &no_assets).unwrap().0,
            "text/javascript; charset=utf-8"
        );
        for target in [
            url.join("private.png").unwrap().to_string(),
            "remuda:///private.png".into(),
            "https://example.org/".into(),
        ] {
            assert!(matches!(origin.resolve(&target), Navigation::Deny));
            assert!(read(&origin, &target, &page, &no_assets).is_none());
        }
    }
}
