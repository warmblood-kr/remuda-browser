//! Native HTML preview backed by a document-scoped, read-only Drive origin.

#[cfg(not(target_os = "ios"))]
use gpui::IntoElement;
use gpui::{AnyElement, App, AppContext, Entity, Window};
#[cfg(target_os = "ios")]
mod ios;
use crate::document::web::{Navigation, Origin, Page};
use gpui_webview::WebView;
use std::{
    borrow::Cow,
    sync::{
        atomic::{AtomicU8, Ordering},
        mpsc, Arc,
    },
};
#[cfg(windows)]
use wry::WebViewBuilderExtWindows;
use wry::{
    http::{Method, Response, StatusCode},
    NewWindowResponse, PageLoadEvent, RequestAsyncResponder, WebViewBuilder,
};

const SCHEME: &str = "remuda-preview";
const QUEUE_DEPTH: usize = 16;

pub(crate) use super::preview_protocol::{enabled, ReadAsset};
use super::preview_protocol::{fragment_script, interaction_script, read, Source};

#[cfg(windows)]
pub(crate) fn configure_platform() {
    if enabled() {
        // GPUI's DirectComposition target can cover the child WebView2 HWND.
        // Configure GPUI before creating the platform and any of its windows.
        std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1");
    }
}

fn clicked_link(origin: &Origin, key: &str, page: &str, message: &str) -> Option<Navigation> {
    if !origin.is_page(page) {
        return None;
    }
    match origin.resolve(message.strip_prefix(key)?.strip_prefix(' ')?) {
        intent @ (Navigation::Drive(_) | Navigation::External(_)) => Some(intent),
        Navigation::Page | Navigation::Deny => None,
    }
}

type Reply = Response<Cow<'static, [u8]>>;

fn error(status: StatusCode) -> Reply {
    Response::builder()
        .status(status)
        .body(Cow::Borrowed(&[][..]))
        .unwrap()
}

pub(crate) struct Preview {
    view: Entity<WebView>,
    loaded: std::rc::Rc<std::cell::Cell<bool>>,
    observation: Arc<AtomicU8>,
    links: mpsc::Receiver<Navigation>,
    is_image: bool,
    applied_zoom: std::cell::Cell<f32>,
    #[cfg(target_os = "ios")]
    framed: std::rc::Rc<std::cell::Cell<bool>>,
}

impl Preview {
    pub(crate) fn open(
        window: &mut Window,
        cx: &mut App,
        page: Arc<Page>,
        source: Source<'_>,
    ) -> Result<Self, String> {
        let (origin, asset, diagram) = source.prepare(SCHEME, cfg!(windows))?;
        let origin = Arc::new(origin);
        let hidden = diagram.is_some();
        let (send, receive) =
            mpsc::sync_channel::<(String, bool, RequestAsyncResponder)>(QUEUE_DEPTH);
        let worker_origin = origin.clone();
        let is_image = page.is_image();
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|err| err.to_string())?;
        let key = remuda::drive::store::sha256_hex(&random);
        // The bound native pipe and per-view key stay in the document-start
        // closure. Page scripts can call IPC, but cannot authenticate a click.
        let pipe = if cfg!(windows) {
            "window.chrome.webview"
        } else {
            "window.webkit.messageHandlers.ipc"
        };
        let open_link = format!(
            "(pipe => {{ const post = pipe.postMessage.bind(pipe); return url => post('{key} ' + url); }})({pipe})"
        );
        let script = interaction_script(&open_link, !page.is_image());
        std::thread::Builder::new()
            .name("remuda-webview-assets".into())
            .spawn(move || {
                let policy = worker_origin.policy(&page);
                while let Ok((url, head, responder)) = receive.recv() {
                    let reply = match read(&worker_origin, &url, &page, &asset) {
                        Some((mime, bytes)) => Response::builder()
                            .header("Content-Type", mime)
                            .header("Content-Security-Policy", &policy)
                            .header("X-Content-Type-Options", "nosniff")
                            .header("Cache-Control", "no-store")
                            .header("X-DNS-Prefetch-Control", "off")
                            .header("Referrer-Policy", "no-referrer")
                            .body(Cow::Owned(if head { Vec::new() } else { bytes }))
                            .unwrap(),
                        None => error(StatusCode::NOT_FOUND),
                    };
                    responder.respond(reply);
                }
            })
            .map_err(|err| err.to_string())?;
        let (send_link, links) = mpsc::sync_channel(4);
        let navigation_origin = origin.clone();
        let click_origin = origin.clone();
        let original = origin.clone();
        let loaded = std::rc::Rc::new(std::cell::Cell::new(false));
        let page_load = loaded.clone();
        let builder = WebViewBuilder::new()
            .with_incognito(true)
            .with_focused(false)
            .with_visible(!hidden)
            .with_initialization_script(script)
            .with_ipc_handler(move |request| {
                if let Some(reply) = &diagram {
                    if click_origin.is_page(&request.uri().to_string()) {
                        if let Some(result) = request.body().strip_prefix("diagram ") {
                            reply.submit(result);
                        }
                    }
                    return;
                }
                if let Some(intent) = clicked_link(
                    &click_origin,
                    &key,
                    &request.uri().to_string(),
                    request.body(),
                ) {
                    let _ = send_link.try_send(intent);
                }
            })
            .with_navigation_handler(move |url| navigation_origin.is_page(&url))
            .with_on_page_load_handler(move |event, url| {
                page_load.set(matches!(event, PageLoadEvent::Finished) && original.is_page(&url));
            })
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_asynchronous_custom_protocol(SCHEME.to_owned(), move |_, request, response| {
                let head = request.method() == Method::HEAD;
                if !head && request.method() != Method::GET {
                    return response.respond(error(StatusCode::METHOD_NOT_ALLOWED));
                }
                if let Err(err) = send.try_send((request.uri().to_string(), head, response)) {
                    let (mpsc::TrySendError::Full((_, _, responder))
                    | mpsc::TrySendError::Disconnected((_, _, responder))) = err;
                    responder.respond(error(StatusCode::SERVICE_UNAVAILABLE));
                }
            })
            .with_url(origin.url().as_str());
        let builder = if hidden {
            builder.with_bounds(wry::Rect {
                position: wry::dpi::LogicalPosition::new(0, 0).into(),
                size: wry::dpi::LogicalSize::new(960, 640).into(),
            })
        } else {
            builder
        };
        #[cfg(windows)]
        let builder = builder.with_https_scheme(true);
        let view = WebView::build(builder, window, cx).map_err(|err| err.to_string())?;
        #[cfg(target_os = "ios")]
        let _ = view.set_visible(false);
        let view = cx.new(|_| view);
        Ok(Self {
            view,
            loaded,
            observation: Arc::new(AtomicU8::new(0)),
            links,
            is_image,
            applied_zoom: std::cell::Cell::new(1.),
            #[cfg(target_os = "ios")]
            framed: Default::default(),
        })
    }

    pub(crate) fn navigate_fragment(&self, fragment: &str, cx: &App) -> bool {
        let view = self.view.read(cx);
        self.loaded.get()
            && view.visible()
            && view
                .raw()
                .evaluate_script(&fragment_script(fragment))
                .is_ok()
    }

    pub(crate) fn print(&self, title: &str, cx: &App) -> Result<(), String> {
        let view = self.view.read(cx);
        if !self.loaded.get() || !view.visible() {
            return Err("Wait for the document to finish loading.".into());
        }
        #[cfg(target_os = "ios")]
        let result = ios::print(view, title);
        #[cfg(not(target_os = "ios"))]
        let result = print_preview(view, title);
        result.map_err(|error| format!("Could not open the print dialog: {error}"))
    }

    pub(crate) fn take_navigation(&self) -> Option<Navigation> {
        self.links.try_recv().ok()
    }

    /// Called after the Document canvas was painted with a visible child.
    /// WebView2's completion event can also represent a navigation error, so
    /// require a live, visible DOM before reporting completion to the bus.
    pub(crate) fn observe_presentation(&self, cx: &App) -> bool {
        let view = self.view.read(cx);
        #[cfg(target_os = "ios")]
        let framed = self.framed.get();
        #[cfg(not(target_os = "ios"))]
        let framed = !view.bounds().is_empty();
        if !view.visible() || !framed || !self.loaded.get() {
            return false;
        }
        match self.observation.load(Ordering::Acquire) {
            2 => return true,
            1 => return false,
            _ => {}
        }
        let observation = self.observation.clone();
        observation.store(1, Ordering::Release);
        if view.raw().evaluate_script_with_callback(
            "document.readyState === 'complete' && document.visibilityState === 'visible' && document.body !== null",
            move |result| { observation.store(if result.trim() == "true" { 2 } else { 0 }, Ordering::Release); },
        ).is_err() {
            self.observation.store(0, Ordering::Release);
        }
        false
    }

    pub(crate) fn element(&self, cx: &App, zoom: f32) -> AnyElement {
        let view = self.view.read(cx);
        if !view.visible() {
            let _ = view.set_visible(true);
        }
        if self.loaded.get() && self.applied_zoom.get() != zoom {
            let applied = if self.is_image {
                view.raw()
                    .evaluate_script(&format!("window.remudaImageZoom({zoom})"))
            } else {
                view.raw().zoom(f64::from(zoom))
            };
            if applied.is_ok() {
                self.applied_zoom.set(zoom);
            }
        }
        #[cfg(not(target_os = "ios"))]
        return self.view.clone().into_any_element();
        #[cfg(target_os = "ios")]
        ios::element(self.view.clone(), self.framed.clone())
    }

    pub(crate) fn hide(&mut self, cx: &App) {
        let view = self.view.read(cx);
        while self.links.try_recv().is_ok() {}
        #[cfg(target_os = "ios")]
        self.framed.set(false);
        if view.visible() {
            let _ = view.set_visible(false);
            // Discard any callback started before the view was hidden.
            self.observation = Arc::new(AtomicU8::new(0));
        }
    }
}

#[cfg(target_os = "macos")]
fn print_preview(view: &WebView, title: &str) -> Result<(), String> {
    use objc2::{rc::Retained, runtime::NSObjectProtocol as _};
    use objc2_app_kit::{NSPrintInfo, NSPrintOperation, NSPrintingPaginationMode};
    use objc2_foundation::{NSCopying as _, NSString};
    use wry::WebViewExtMacOS as _;

    let native = view.raw().webview();
    if !native.respondsToSelector(objc2::sel!(printOperationWithPrintInfo:)) {
        return Err("WebView printing is unavailable on this version of macOS.".into());
    }
    let window = native
        .window()
        .ok_or("The document is not attached to its window.")?;
    if window.attachedSheet().is_some() {
        return Err("Close the current dialog before printing.".into());
    }
    let bounds = native.bounds();
    if bounds.size.width <= 0. || bounds.size.height <= 0. {
        return Err("The document is not visible yet.".into());
    }
    let info = NSPrintInfo::sharedPrintInfo().copy();
    info.setHorizontalPagination(NSPrintingPaginationMode::Fit);
    info.setVerticalPagination(NSPrintingPaginationMode::Automatic);
    let operation: Option<Retained<NSPrintOperation>> =
        unsafe { objc2::msg_send![&*native, printOperationWithPrintInfo: &*info] };
    let operation = operation.ok_or("The document could not be prepared for printing.")?;
    let print_view = operation
        .view()
        .ok_or("The document has no printable view.")?;
    // WebKit can leave its print view at zero size. Give AppKit the live view's
    // bounds and run the sheet asynchronously so WebKit can paginate it.
    print_view.setFrame(bounds);
    operation.setJobTitle(Some(&NSString::from_str(title)));
    operation.setCanSpawnSeparateThread(true);
    unsafe {
        operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
            &window,
            None,
            None,
            std::ptr::null_mut(),
        );
    }
    Ok(())
}

#[cfg(windows)]
fn print_preview(view: &WebView, _: &str) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_16, COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER,
    };
    use windows_core::Interface as _;
    use wry::WebViewExtWindows as _;

    // Go directly through WebView2. Page scripts cannot replace this action.
    let core: ICoreWebView2_16 = view
        .raw()
        .webview()
        .cast()
        .map_err(|error| error.to_string())?;
    unsafe { core.ShowPrintUI(COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER) }
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_links_require_the_document_click_ticket() {
        let origin = Origin::new("remuda:///reports/index.html", SCHEME, cfg!(windows)).unwrap();
        let current = origin.https_url().unwrap_or_else(|| origin.url().clone());
        let link = "https://example.org/guide";
        let ticket = "fixture-key";
        let click = format!("{ticket} {link}");
        assert!(clicked_link(&origin, ticket, current.as_str(), link).is_none());
        assert!(clicked_link(&origin, ticket, "https://other.example/", &click).is_none());
        assert!(matches!(
            clicked_link(&origin, ticket, current.as_str(), &click),
            Some(Navigation::External(url)) if url.as_str() == link
        ));
        assert!(matches!(
            clicked_link(&origin, ticket, current.as_str(), "fixture-key remuda:///other/note.md#details"),
            Some(Navigation::Drive(link)) if link.uri() == "remuda:///other/note.md" && link.fragment.as_deref() == Some("details")
        ));
        assert!(clicked_link(
            &origin,
            ticket,
            current.as_str(),
            "fixture-key file:///private.png"
        )
        .is_none());
    }

    #[test]
    fn only_same_directory_drive_resources_are_passed_to_the_granted_reader() {
        let origin = Origin::new(
            "remuda://cluster/reports/한 글/index.html",
            SCHEME,
            cfg!(windows),
        )
        .unwrap();
        let mut url = origin.url().clone();
        let page = crate::document::web::prepare("index.html", b"<html>").unwrap();
        let read: ReadAsset = Arc::new(|uri| {
            assert_eq!(uri, "remuda://cluster/reports/한 글/app.js");
            Some(b"console.log('ready')".to_vec())
        });
        assert_eq!(
            super::read(&origin, url.as_str(), &page, &read).unwrap().1,
            b"<html>"
        );
        url = url.join("app.js?revision=3").unwrap();
        assert_eq!(
            super::read(&origin, url.as_str(), &page, &read).unwrap().0,
            "text/javascript; charset=utf-8"
        );
        for invalid in [
            url.join("../secret.js").unwrap(),
            url.join("a%2Fb.js").unwrap(),
            url.join("nested.html").unwrap(),
            url::Url::parse("https://example.invalid/app.js").unwrap(),
        ] {
            assert!(super::read(&origin, invalid.as_str(), &page, &read).is_none());
        }
    }
}
