//! Android WebView as a native surface inside the shared document pane.

use crate::document::web::{Navigation, Origin, Page};
use gpui::{canvas, prelude::*, AnyElement, App, Window};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

use super::preview_protocol::Source;
pub(crate) use super::preview_protocol::{enabled, ReadAsset};

/// A document-scoped origin supplied to the Android WebView.
pub struct AndroidDocument {
    origin: Origin,
    url: url::Url,
    page: Arc<Page>,
    asset: ReadAsset,
    links: mpsc::SyncSender<Navigation>,
    loaded: AtomicBool,
    diagram: Option<super::diagram::Reply>,
}

impl AndroidDocument {
    pub fn is_diagram(&self) -> bool {
        self.diagram.is_some()
    }

    pub fn submit_diagram(&self, result: &str) {
        if let Some(reply) = &self.diagram {
            reply.submit(result);
        }
    }

    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    pub fn content_policy(&self) -> String {
        self.origin.policy(&self.page)
    }

    pub fn allows_external_assets(&self) -> bool {
        self.page.allows_external_assets()
    }

    pub fn interaction_script(&self) -> String {
        super::preview_protocol::interaction_script("null", !self.page.is_image())
    }

    pub fn resource(&self, url: &str) -> Option<(&'static str, Vec<u8>)> {
        super::preview_protocol::read(&self.origin, url, &self.page, &self.asset)
    }

    pub fn navigate(&self, url: &str, user_gesture: bool) -> bool {
        match self.origin.resolve(url) {
            Navigation::Page => true,
            intent @ (Navigation::Drive(_) | Navigation::External(_)) if user_gesture => {
                let _ = self.links.try_send(intent);
                false
            }
            _ => false,
        }
    }

    pub fn mark_loaded(&self, url: &str) {
        self.loaded
            .store(self.origin.is_page(url), Ordering::Release);
    }
}

/// Position and visibility are driven by the common GPUI layout.
pub trait AndroidDocumentSurface {
    fn frame(&self, x: f32, y: f32, width: f32, height: f32);
    fn hide(&self);
    fn print(&self, title: &str) -> Result<(), String>;
    fn evaluate(&self, script: &str) -> bool;
}

/// Opens an Android WebView without owning any Remuda navigation or layout.
pub trait AndroidDocumentHost {
    fn open(
        &self,
        document: Arc<AndroidDocument>,
    ) -> Result<Rc<dyn AndroidDocumentSurface>, String>;

    fn save(
        &self,
        filename: &str,
        bytes: &[u8],
        open_after_save: bool,
    ) -> Result<async_channel::Receiver<Result<bool, String>>, String>;
}

pub(crate) struct Documents(pub(crate) Rc<dyn AndroidDocumentHost>);
impl gpui::Global for Documents {}

pub(crate) struct Preview {
    document: Arc<AndroidDocument>,
    surface: Rc<dyn AndroidDocumentSurface>,
    presented: Rc<Cell<bool>>,
    links: mpsc::Receiver<Navigation>,
    zoom: Cell<f32>,
}

impl Preview {
    pub(crate) fn open(
        _: &mut Window,
        cx: &mut App,
        page: Arc<Page>,
        source: Source<'_>,
    ) -> Result<Self, String> {
        let host = cx
            .try_global::<Documents>()
            .ok_or("Android document surface is unavailable")?;
        let (origin, asset, diagram) = source.prepare("remuda-preview", true)?;
        let url = origin
            .https_url()
            .ok_or("Invalid Android document origin")?;
        let (send, links) = mpsc::sync_channel(4);
        let document = Arc::new(AndroidDocument {
            origin,
            url,
            page,
            asset,
            links: send,
            loaded: AtomicBool::new(false),
            diagram,
        });
        let surface = host.0.open(document.clone())?;
        Ok(Self {
            document,
            surface,
            links,
            presented: Default::default(),
            zoom: Cell::new(1.),
        })
    }

    pub(crate) fn navigate_fragment(&self, fragment: &str, _: &App) -> bool {
        self.presented.get()
            && self.document.loaded.load(Ordering::Acquire)
            && self
                .surface
                .evaluate(&super::preview_protocol::fragment_script(fragment))
    }

    pub(crate) fn print(&self, title: &str, _: &App) -> Result<(), String> {
        if !self.presented.get() || !self.document.loaded.load(Ordering::Acquire) {
            return Err("Wait for the document to finish loading.".into());
        }
        self.surface
            .print(title)
            .map_err(|error| format!("Could not open the print dialog: {error}"))
    }

    pub(crate) fn take_navigation(&self) -> Option<Navigation> {
        self.links.try_recv().ok()
    }

    pub(crate) fn observe_presentation(&self, _: &App) -> bool {
        self.presented.get() && self.document.loaded.load(Ordering::Acquire)
    }

    pub(crate) fn element(&self, _: &App, zoom: f32) -> AnyElement {
        if self.document.loaded.load(Ordering::Acquire) && self.zoom.get() != zoom {
            let script = if self.document.page.is_image() {
                format!("window.remudaImageZoom({zoom})")
            } else {
                let page_zoom = include_str!("page_zoom.js");
                format!("(() => {{ {page_zoom}\nsetPreviewPageZoom({zoom}); }})()")
            };
            if self.surface.evaluate(&script) {
                self.zoom.set(zoom);
            }
        }
        let surface = self.surface.clone();
        let presented = self.presented.clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let frame = bounds.intersect(&window.content_mask().bounds);
                let visible = !frame.is_empty();
                presented.set(visible);
                if visible {
                    surface.frame(
                        f32::from(frame.origin.x),
                        f32::from(frame.origin.y),
                        f32::from(frame.size.width),
                        f32::from(frame.size.height),
                    );
                } else {
                    surface.hide();
                }
            },
        )
        .size_full()
        .into_any_element()
    }

    pub(crate) fn hide(&mut self, _: &App) {
        self.presented.set(false);
        self.surface.hide();
        while self.links.try_recv().is_ok() {}
    }
}
