mod task_space;
use crate::theme::theme;
use crate::workspace::session::Selection;
use gpui::{
    div, prelude::*, px, rgb, AnyElement, App, Bounds, ClipboardItem, Context, FocusHandle,
    KeyDownEvent, PathPromptOptions, Window,
};
#[cfg(any(test, not(target_os = "android")))]
use gpui::{WindowBounds, WindowOptions};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Button, Scrollbar, ScrollbarMode, Tab, Tabs};
#[cfg(any(test, not(target_os = "android")))]
use remuda::cluster::operator::browser::ssh_arguments;
use remuda::cluster::operator::browser::{Client, Operation};
use remuda::workspace::presentation_policy::{DriveIntent, ReviewLayout, ReviewPresentation};
#[cfg(any(test, not(target_os = "android")))]
use remuda::CommandBuilder;
use remuda::PtyAgent;
use remuda_client_core::document::wire::{self, Reply};
use remuda_client_core::document::{
    self as delivery, DocumentRequest, DocumentSource, Outcome, Receipt,
};
use remuda_client_core::drive_chunk::DriveReadError;
use remuda_client_core::drive_chunk::EvidenceDigest;
use remuda_client_core::drive_listing::{DriveEntry, DriveListing};
use remuda_client_core::terminal_links::{DriveLink, Target};
use remuda_core::session::agent::AgentProcess;
#[cfg(any(test, not(target_os = "android")))]
use remuda_core::session::agent::Size;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{mpsc, Arc},
};

use super::download::{self, Action as DownloadAction};
use super::media as browser_media;
#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
use super::webview as native_document;
#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
use crate::document::web::{self, Navigation};
use crate::terminal::view::{self as terminal_view, Screen, Viewport};
use crate::workspace::layout::DocumentSplit;

const SPLIT_WIDTH: f32 = 1120.;
const SIDEBAR_WIDTH: f32 = 208.;

pub(crate) type ReadInlineImage = Arc<dyn Fn(&str) -> Option<Arc<gpui::RenderImage>> + Send + Sync>;

struct Document {
    uri: String,
    fragment: Option<String>,
    source_node: Option<String>,
    revision: String,
    media: browser_media::Document,
    original: Arc<[u8]>,
    request: Option<DocumentRequest>,
    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    web_page: Option<Arc<web::Page>>,
}

enum DriveSource {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Paired(remuda::cluster::operator::pairing::PairedConnection),
    Remote(Arc<Client>),
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    Local,
    #[cfg(any(test, not(target_os = "android")))]
    Workspace(DeliveryConnection),
}

impl DriveSource {
    fn upload(&self, path: &std::path::Path, directory: Option<&str>) -> Result<String, String> {
        #[cfg(any(test, not(target_os = "android")))]
        use remuda_core::protocol::WorkspaceDocumentOp;
        match self {
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(connection) => connection.upload_drive(path, directory),
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => {
                remuda_client_core::drive_upload::upload_file(path, directory, |upload| {
                    DeliveryConnection::Local.workspace_request(WorkspaceDocumentOp::Upload(upload))
                })
            }
            #[cfg(any(test, not(target_os = "android")))]
            Self::Workspace(connection) => {
                remuda_client_core::drive_upload::upload_file(path, directory, |upload| {
                    connection.workspace_request(WorkspaceDocumentOp::Upload(upload))
                })
            }
            Self::Remote(_) => Err(
                "This document connection cannot send terminal input or upload to Drive.".into(),
            ),
        }
    }

    fn read(&self, uri: &str) -> Result<Vec<u8>, String> {
        self.read_evidence(uri, remuda::drive::store::MAX_BLOB_BYTES, None)
    }

    fn read_link(&self, uri: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
        let Some(Target::Drive(link)) = Target::parse(uri) else {
            return Err("Invalid Drive link".into());
        };
        self.read_evidence(&link.uri(), max_bytes, link.evidence.as_ref())
    }

    fn read_evidence(
        &self,
        uri: &str,
        max_bytes: u64,
        expected: Option<&EvidenceDigest>,
    ) -> Result<Vec<u8>, String> {
        match self {
            #[cfg(any(test, not(target_os = "android")))]
            Self::Workspace(connection) => {
                remuda_client_core::document::wire::read_workspace_evidence(
                    uri,
                    max_bytes,
                    expected,
                    |op| connection.workspace_request(op),
                )
            }
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(drive) => {
                return drive
                    .read_drive_evidence(uri, max_bytes, expected)
                    .map_err(|error| error.to_string())
            }
            Self::Remote(client) => client.read_file_evidence(uri, max_bytes, expected),
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => remuda::cluster::operator::browser::read_local_drive_evidence(
                uri, max_bytes, expected,
            ),
        }
        .map_err(|error| error.to_string())
    }
    fn list(
        &self,
        directory: Option<String>,
        after: Option<String>,
    ) -> Result<DriveListing, String> {
        match self {
            #[cfg(any(test, not(target_os = "android")))]
            Self::Workspace(connection) => {
                let op = remuda_core::protocol::WorkspaceDocumentOp::List { directory, after };
                match connection.workspace_request(op) {
                    Ok(Reply::Directory(listing)) => Ok(listing),
                    _ => Err("Drive listing is unavailable on the connected node.".into()),
                }
            }
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(drive) => match drive.list_drive(directory, after) {
                Ok(Reply::Directory(listing)) => Ok(listing),
                Ok(Reply::Denied) => Err("Drive requires terminal input permission.".into()),
                Ok(_) => Err("Could not load Drive.".into()),
                Err(error) => Err(error.to_string()),
            },
            Self::Remote(client) => list(
                client,
                match after {
                    Some(after) => Operation::ListMore { directory, after },
                    None => Operation::List { directory },
                },
            ),
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => remuda::cluster::operator::browser::list_local_drive(
                directory.as_deref(),
                after.as_deref(),
            )
            .map_err(|error| error.to_string()),
        }
    }
}

#[derive(Clone)]
enum FileLinkOrigin {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Paired(remuda::cluster::operator::pairing::BoundPairedSession),
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    Local,
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    ClusterPeer {
        peer: String,
        session: String,
        instance: String,
    },
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    LocalSession {
        node: String,
        session: String,
        instance: String,
    },
    #[cfg(any(test, not(target_os = "android")))]
    BrowserPeer {
        workspace: crate::connection::ssh::SshWorkspace,
        session: String,
        instance: String,
    },
    WorkspacePeer {
        connection: DeliveryConnection,
        peer: String,
        session: String,
        instance: String,
    },
    Unavailable,
}

#[derive(Clone)]
enum DriveAction {
    Tasks(task_space::Action),
    List(Option<String>),
    More(Option<String>, String),
    Open {
        uri: String,
        fragment: Option<String>,
        evidence: Option<EvidenceDigest>,
        from_sidebar: bool,
        drive_intent: DriveIntent,
        review: bool,
    },
    OpenFile(url::Url, FileLinkOrigin),
    Refresh(Vec<RefreshDirectory>),
    Upload {
        path: std::path::PathBuf,
        directory: Option<String>,
    },
}

#[derive(Clone)]
struct RefreshDirectory {
    directory: Option<String>,
    parent: Option<String>,
    loaded_entries: usize,
}

enum DriveResult {
    Tasks(task_space::Page),
    Directory(DriveListing, bool),
    Document(Box<Document>),
    Refreshed(HashMap<Option<String>, DriveListing>),
    Uploaded,
}

impl DriveResult {
    fn document(document: Document) -> Self {
        Self::Document(Box::new(document))
    }
}

const CONCURRENT_DOCUMENT_OPENS: usize = 2;
type DriveRequest = (u64, DriveAction);
type DriveReply = (u64, Result<DriveResult, String>);

impl DriveAction {
    fn opens_document(&self) -> bool {
        matches!(self, Self::Open { .. } | Self::OpenFile(..))
    }

    fn run(self, source: &DriveSource) -> Result<DriveResult, String> {
        match self {
            Self::Tasks(action) => action.run(source),
            Self::List(directory) => source
                .list(directory, None)
                .map(|listing| DriveResult::Directory(listing, false)),
            Self::More(directory, after) => source
                .list(directory, Some(after))
                .map(|listing| DriveResult::Directory(listing, true)),
            Self::Refresh(directories) => refresh_drive(directories, |directory, after| {
                source.list(directory, after)
            })
            .map(DriveResult::Refreshed),
            Self::Upload { path, directory } => source
                .upload(&path, directory.as_deref())
                .map(|_| DriveResult::Uploaded),
            Self::Open { uri, evidence, .. } => {
                let path = remuda_core::drive::VfsUri::parse(&uri)
                    .map_err(|error| error.to_string())?
                    .path;
                let bytes = source.read_evidence(
                    &uri,
                    remuda::drive::store::MAX_BLOB_BYTES,
                    evidence.as_ref(),
                )?;
                let revision = evidence.map_or_else(
                    || remuda::drive::store::sha256_hex(&bytes),
                    |digest| digest.as_str().to_owned(),
                );
                Ok(DriveResult::document(decode_document_at(
                    &path, uri, bytes, None, revision,
                )))
            }
            Self::OpenFile(url, origin) => read_linked_file(url, origin).map(DriveResult::document),
        }
    }
}

struct DriveWorker {
    actions: mpsc::SyncSender<DriveRequest>,
    pending: Option<DriveRequest>,
}

impl DriveWorker {
    fn spawn(
        run: impl Fn(DriveAction) -> Result<DriveResult, String> + Send + 'static,
        results: mpsc::Sender<DriveReply>,
    ) -> mpsc::SyncSender<DriveRequest> {
        let (actions, incoming) = mpsc::sync_channel::<DriveRequest>(1);
        std::thread::spawn(move || {
            while let Ok((id, action)) = incoming.recv() {
                if results.send((id, run(action))).is_err() {
                    break;
                }
            }
        });
        actions
    }

    fn new(actions: mpsc::SyncSender<DriveRequest>) -> Self {
        Self {
            actions,
            pending: None,
        }
    }

    fn finish(&mut self, id: u64) -> Option<DriveAction> {
        if self
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| *pending == id)
        {
            self.pending.take().map(|(_, action)| action)
        } else {
            None
        }
    }
}

enum DriveUpdate {
    Changed,
    Document {
        document: Box<Document>,
        foreground: bool,
        from_sidebar: bool,
        drive_intent: DriveIntent,
        review: bool,
    },
    OpenFailed(String),
    ReviewFailed(String),
}

struct Drive {
    watching: Option<u64>,
    watch_count: u8,
    watch_due: Option<std::time::Instant>,
    task_target: Option<(String, String, std::time::Instant)>,
    task_editor: Option<task_space::continuity::Editor>,
    task_rule: Option<String>,
    task_more: bool,
    team_options_for: Option<String>,
    task_title: Option<gpui::Entity<gpui_kit::base::input::InputState>>,
    tasks: Option<task_space::Page>,
    parked_tasks: Option<task_space::Page>,
    directory: DriveWorker,
    opens: [DriveWorker; CONCURRENT_DOCUMENT_OPENS],
    results: mpsc::Receiver<DriveReply>,
    listings: HashMap<Option<String>, DriveListing>,
    expanded: HashSet<String>,
    selected: Option<String>,
    retry: Option<DriveAction>,
    call: u64,
    latest_open: Option<u64>,
    error: Option<String>,
}

impl Drive {
    fn new(source: Arc<DriveSource>) -> Self {
        Self::with_reader(move |action| action.run(&source))
    }

    fn with_reader(
        run: impl Fn(DriveAction) -> Result<DriveResult, String> + Clone + Send + 'static,
    ) -> Self {
        let (result, results) = mpsc::channel();
        let opens = std::array::from_fn(|_| DriveWorker::spawn(run.clone(), result.clone()));
        Self::with_workers(DriveWorker::spawn(run, result), opens, results)
    }

    fn with_workers(
        directory: mpsc::SyncSender<DriveRequest>,
        opens: [mpsc::SyncSender<DriveRequest>; CONCURRENT_DOCUMENT_OPENS],
        results: mpsc::Receiver<DriveReply>,
    ) -> Self {
        Self {
            watching: None,
            watch_count: 0,
            watch_due: None,
            task_target: None,
            task_editor: None,
            task_rule: None,
            task_more: false,
            team_options_for: None,
            task_title: None,
            tasks: None,
            parked_tasks: None,
            directory: DriveWorker::new(directory),
            opens: opens.map(DriveWorker::new),
            results,
            listings: HashMap::new(),
            expanded: HashSet::new(),
            selected: None,
            retry: None,
            call: 0,
            latest_open: None,
            error: None,
        }
    }

    fn can_open(&self) -> bool {
        self.opens.iter().any(|worker| worker.pending.is_none())
    }

    fn directory_pending(&self) -> bool {
        self.directory.pending.is_some()
    }

    fn pending_action(&self) -> Option<&DriveAction> {
        self.opens
            .iter()
            .chain(std::iter::once(&self.directory))
            .find_map(|worker| worker.pending.as_ref().map(|(_, action)| action))
    }

    fn send(&mut self, action: DriveAction) -> bool {
        let opens_document = action.opens_document();
        let worker = if opens_document {
            self.opens
                .iter_mut()
                .find(|worker| worker.pending.is_none())
        } else {
            Some(&mut self.directory).filter(|worker| worker.pending.is_none())
        };
        let Some(worker) = worker else {
            return false;
        };
        self.call = self.call.wrapping_add(1);
        let accepted = worker.actions.try_send((self.call, action.clone())).is_ok();
        if accepted {
            worker.pending = Some((self.call, action.clone()));
        }
        if opens_document {
            if accepted {
                self.latest_open = Some(self.call);
            }
        } else {
            self.error = (!accepted).then(|| "Drive is busy. Try again.".into());
            self.retry = (!accepted).then_some(action);
        }
        accepted
    }

    fn poll(&mut self, review_current: bool) -> Option<DriveUpdate> {
        while let Ok((id, result)) = self.results.try_recv() {
            let Some(action) = self
                .opens
                .iter_mut()
                .chain(std::iter::once(&mut self.directory))
                .find_map(|worker| worker.finish(id))
            else {
                continue;
            };
            if self.watching == Some(id) {
                self.watching = None;
                if self.call != id || self.task_editor.is_some() {
                    continue;
                }
                match result {
                    Ok(DriveResult::Tasks(page @ task_space::Page::Index { .. }))
                        if matches!(&self.tasks, Some(task_space::Page::Index { .. }))
                            && self.task_title.is_none() =>
                    {
                        self.tasks = Some(page)
                    }
                    Ok(DriveResult::Tasks(page)) if matches!((&self.tasks,&page),(Some(task_space::Page::Detail{id:a,..}),task_space::Page::Detail{id:b,..}) if a==b) => {
                        self.tasks = Some(page)
                    }
                    Err(_) => {
                        self.error = Some("Could not check replies. Refresh to retry.".into())
                    }
                    _ => continue,
                }
                return Some(DriveUpdate::Changed);
            }
            let foreground = self.latest_open == Some(id);
            if matches!(action, DriveAction::Open { review: true, .. }) {
                if !foreground || !review_current {
                    continue;
                }
                if let Err(error) = result {
                    return Some(DriveUpdate::ReviewFailed(error));
                }
            }
            match (action, result) {
                (DriveAction::Tasks(action), Ok(DriveResult::Tasks(page))) => {
                    self.task_target = action
                        .target(&page)
                        .map(|(name, id)| (name, id, std::time::Instant::now()));
                    self.task_editor = None;
                    self.task_title = None;
                    self.task_rule = None;
                    self.task_more = false;
                    self.parked_tasks = None;
                    self.watch_due = None;
                    self.watch_count = 0;
                    self.tasks = Some(page)
                }
                (
                    DriveAction::List(directory) | DriveAction::More(directory, _),
                    Ok(DriveResult::Directory(mut listing, append)),
                ) => {
                    if append {
                        if let Some(mut previous) = self.listings.remove(&directory) {
                            previous.append_page(listing);
                            listing = previous;
                        }
                    }
                    self.listings.insert(directory, listing);
                }
                (DriveAction::Refresh(_), Ok(DriveResult::Refreshed(listings))) => {
                    self.expanded
                        .retain(|uri| listings.contains_key(&Some(uri.clone())));
                    self.listings = listings;
                    if self.selected.as_ref().is_some_and(|selected| {
                        !self
                            .listings
                            .values()
                            .any(|page| page.entries.iter().any(|entry| &entry.uri == selected))
                    }) {
                        self.selected = None;
                    }
                }
                (DriveAction::Upload { directory, .. }, Ok(DriveResult::Uploaded)) => {
                    if let Some(folder) = directory {
                        if (remuda::workspace::presentation_policy::Navigation::Uploaded {
                            expanded: self.expanded.contains(&folder),
                        })
                        .choose()
                        {
                            self.expanded.insert(folder);
                        }
                    }
                    self.refresh();
                }
                (action, Ok(DriveResult::Document(mut document))) => {
                    let (from_sidebar, drive_intent, review) = if let DriveAction::Open {
                        fragment,
                        from_sidebar,
                        drive_intent,
                        review,
                        ..
                    } = action
                    {
                        document.fragment = fragment;
                        (from_sidebar, drive_intent, review)
                    } else {
                        (false, DriveIntent::Native, false)
                    };
                    return Some(DriveUpdate::Document {
                        document,
                        foreground,
                        from_sidebar,
                        drive_intent,
                        review,
                    });
                }
                (action, Err(error)) if action.opens_document() => {
                    if foreground {
                        return Some(DriveUpdate::OpenFailed(error));
                    }
                }
                (action, Err(error)) => {
                    self.retry =
                        (!matches!(action, DriveAction::Upload { .. } | DriveAction::Tasks(_)))
                            .then_some(action);
                    self.error = Some(error);
                }
                _ => {}
            }
            return Some(DriveUpdate::Changed);
        }
        None
    }

    fn request_listing(&mut self, directory: Option<String>, after: Option<String>) {
        if self.directory_pending() {
            return;
        }
        self.send(match after {
            Some(after) => DriveAction::More(directory, after),
            None => DriveAction::List(directory),
        });
    }

    fn refresh(&mut self) {
        if self.directory_pending() {
            return;
        }
        let mut directories = vec![RefreshDirectory {
            directory: None,
            parent: None,
            loaded_entries: self
                .listings
                .get(&None)
                .map_or(0, |page| page.entries.len()),
        }];
        directories.extend(self.rows().into_iter().filter_map(|(parent, _, entry)| {
            if !entry.is_directory || !self.expanded.contains(&entry.uri) {
                return None;
            }
            let directory = Some(entry.uri);
            let loaded_entries = self
                .listings
                .get(&directory)
                .map_or(0, |page| page.entries.len());
            Some(RefreshDirectory {
                directory,
                parent,
                loaded_entries,
            })
        }));
        self.send(DriveAction::Refresh(directories));
    }

    fn rows(&self) -> Vec<(Option<String>, usize, DriveEntry)> {
        fn append(
            drive: &Drive,
            directory: Option<String>,
            depth: usize,
            rows: &mut Vec<(Option<String>, usize, DriveEntry)>,
        ) {
            if depth >= 64 {
                return;
            }
            if let Some(listing) = drive.listings.get(&directory) {
                for entry in &listing.entries {
                    rows.push((directory.clone(), depth, entry.clone()));
                    if entry.is_directory && drive.expanded.contains(&entry.uri) {
                        append(drive, Some(entry.uri.clone()), depth + 1, rows);
                    }
                }
            }
        }
        let mut rows = Vec::new();
        append(self, None, 0, &mut rows);
        rows
    }
}

fn refresh_drive(
    directories: Vec<RefreshDirectory>,
    mut list: impl FnMut(Option<String>, Option<String>) -> Result<DriveListing, String>,
) -> Result<HashMap<Option<String>, DriveListing>, String> {
    let mut refreshed: HashMap<Option<String>, DriveListing> = HashMap::new();
    for RefreshDirectory {
        directory,
        parent,
        loaded_entries,
    } in directories
    {
        if let Some(uri) = &directory {
            let still_visible = refreshed.get(&parent).is_some_and(|page| {
                page.entries
                    .iter()
                    .any(|entry| entry.is_directory && &entry.uri == uri)
            });
            if !still_visible {
                continue;
            }
        }
        let mut page = list(directory.clone(), None)?;
        while page.entries.len() < loaded_entries {
            let Some(after) = page.next.take() else { break };
            let next = list(directory.clone(), Some(after.clone()))?;
            if next.next.as_ref() == Some(&after) || next.entries.is_empty() {
                return Err("Drive pagination did not advance".into());
            }
            page.append_page(next);
        }
        refreshed.insert(directory, page);
    }
    Ok(refreshed)
}

fn list(client: &Client, operation: Operation) -> Result<DriveListing, String> {
    match client.send(&operation) {
        Ok(Reply::Directory(listing)) => Ok(listing),
        Ok(Reply::Denied) => Err("Drive access was denied".into()),
        _ => Err("Could not load this Drive folder".into()),
    }
}

type AssetJob = (u64, browser_media::Document);

struct Assets {
    requests: mpsc::SyncSender<AssetJob>,
    results: mpsc::Receiver<AssetJob>,
}

impl Assets {
    fn new(source: Arc<DriveSource>) -> Self {
        let (requests, input) = mpsc::sync_channel::<AssetJob>(1);
        let (output, results) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            while let Ok((generation, mut media)) = input.recv() {
                media.load_assets(|path| source.read(&format!("remuda:///{path}")).ok());
                if output.send((generation, media)).is_err() {
                    break;
                }
            }
        });
        Self { requests, results }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Content {
    Terminal,
    Document,
}

#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
#[derive(Default)]
struct NativeDocument {
    selected: bool,
    failed: bool,
    opening: bool,
    fragment: Option<String>,
    preview: Option<native_document::Preview>,
    receipt_deadline: Option<Instant>,
}

#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
impl NativeDocument {
    fn hide(&mut self, cx: &App) {
        self.opening = false;
        if let Some(preview) = &mut self.preview {
            preview.hide(cx);
        }
    }
}

struct DocumentTab {
    generation: u64,
    document: Document,
    pending_presentations: Vec<DocumentRequest>,
    painted: Rc<Cell<bool>>,
    scroll: gpui::ScrollHandle,
    zoom: f32,
    pan_start: Option<(gpui::Point<gpui::Pixels>, gpui::Point<gpui::Pixels>)>,
    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    native_preview: NativeDocument,
}

impl DocumentTab {
    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    fn native_text_active(&self) -> bool {
        self.native_preview.selected
            && self
                .document
                .web_page
                .as_ref()
                .is_some_and(|page| !page.is_image())
    }

    fn unseen(&self) -> bool {
        !self.pending_presentations.is_empty() && !self.painted.get()
    }

    fn request_presentation(&mut self, request: DocumentRequest) {
        if self.pending_presentations.contains(&request) {
            return;
        }
        // Requests for the same unpainted revision can share its pending frame.
        if !self.unseen() {
            self.pending_presentations.clear();
            self.painted = Default::default();
        }
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        if self.native_preview.selected {
            self.native_preview.receipt_deadline = Some(Instant::now() + delivery::DELIVERY_TTL);
        }
        delivery::trace_request(&request.id, format_args!("opened tab {}", self.generation));
        self.pending_presentations.push(request);
    }
}

struct DocumentTabTooltip {
    name: crate::widgets::FullName,
    native_top: Rc<Cell<Option<gpui::Pixels>>>,
}

impl Render for DocumentTabTooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let bubble = self.name.bubble();
        let Some(top) = self.native_top.get() else {
            return bubble.into_any_element();
        };
        // Native child views sit above the GPUI scene. Keep this tooltip in
        // the chrome above the child while GPUI handles hover and dismissal.
        let width = (window.viewport_size().width - px(12.)).max(px(0.));
        div()
            .child(
                gpui::anchored()
                    .anchor(gpui::Anchor::BottomLeft)
                    .position(gpui::point(window.mouse_position().x, top - px(4.)))
                    .snap_to_window_with_margin(gpui::Edges::all(px(6.)))
                    .child(bubble.max_w(width.min(px(640.)))),
            )
            .into_any_element()
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum DriveOpen {
    None,
    Sidebar,
    FocusDocument,
    Review,
    ReviewChat,
    ReviewFailed(String),
}

impl DriveOpen {
    pub(crate) fn opened(&self) -> bool {
        matches!(self, Self::Sidebar | Self::FocusDocument)
    }
}

pub(crate) struct Browser {
    confirm_web: bool,
    drive_open_policy: remuda::workspace::presentation_policy::Policy,
    _refresh_task: Option<gpui::Task<()>>,
    access: DocumentAccess,
    platform: crate::platform::WorkspacePlatform,
    destination: String,
    embedded: bool,
    documents: mpsc::Receiver<Document>,
    displayed: mpsc::Sender<Receipt>,
    document_tabs: Vec<DocumentTab>,
    document_index: usize,
    document_tab_scroll: gpui::ScrollHandle,
    document_native_top: Rc<Cell<Option<gpui::Pixels>>>,
    link_error: Option<String>,
    download_pending: bool,
    download_status: Option<String>,
    active: Content,
    show_drive: bool,
    drive: Option<Drive>,
    drive_picker_open: bool,
    assets: Option<Assets>,
    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    native_source: Option<Arc<DriveSource>>,
    document_generation: u64,
    drive_scroll: gpui::ScrollHandle,
    last_input: Option<Instant>,
    document_split: DocumentSplit,
    terminal: Option<PtyAgent>,
    screen: Screen,
    terminal_scroll: terminal_view::HistoryScroll,
    terminal_selection: terminal_view::TextSelection,
    panel_bounds: Rc<Cell<Option<Bounds<gpui::Pixels>>>>,
    viewport: Viewport,
    focus: FocusHandle,
    document_focus: FocusHandle,
    workspace_document_origin: Option<FocusHandle>,
    pub(crate) review_split: Option<(bool, u8)>,
    drive_focus: FocusHandle,
    split: bool,
    maximized: Option<Content>,
}

#[cfg(any(test, not(target_os = "android")))]
pub fn open(
    app: &mut App,
    bounds: Bounds<gpui::Pixels>,
    destination: String,
    client: Option<Client>,
) {
    let mut command = CommandBuilder::new("ssh");
    command.args(
        crate::connection::ssh::AUTHENTICATED_SSH_OPTIONS
            .iter()
            .copied(),
    );
    command.args(ssh_arguments(&destination));
    command.env("TERM", "xterm-256color");
    command.env_remove("REMUDA_BROWSER_CLIENT");
    let (terminal, screen) = match PtyAgent::spawn(command, Size::new(100, 30)) {
        Ok(terminal) => (Some(terminal), Screen::default()),
        Err(error) => (
            None,
            Screen {
                text: format!("Could not connect to {destination}: {error}"),
                ..Screen::default()
            },
        ),
    };
    let opening = app.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        move |window, app| {
            window.set_window_title("Remuda Browser");
            #[cfg(windows)]
            crate::platform::windows::icon::install(window);
            #[cfg(target_os = "macos")]
            crate::platform::macos::lifecycle::install_window(
                window,
                app,
                crate::platform::macos::lifecycle::WindowKind::Browser,
            );
            crate::workspace::apply_theme(window, app);
            let focus = app.focus_handle();
            focus.focus(window, app);
            let handle = window.window_handle();
            app.new(|cx: &mut Context<Browser>| {
                cx.observe_window_activation(window, |_, _, cx| cx.notify())
                    .detach();
                let mut browser = Browser::new(
                    destination,
                    DocumentAccess::new(DeliveryConnection::Unsupported, client),
                    terminal,
                    screen,
                    focus,
                    cx,
                );
                browser._refresh_task = Some(crate::workspace::refresh_window(
                    handle,
                    cx,
                    Duration::from_millis(100),
                    |browser, window, cx| {
                        browser.tick(window, cx);
                    },
                ));
                browser
            })
        },
    );
    crate::workspace::activate_when_opened(app, opening, |app, error| {
        eprintln!("remuda gui: cannot open the Browser window: {error}");
        app.quit();
    });
}

impl Browser {
    fn new(
        destination: String,
        access: DocumentAccess,
        terminal: Option<PtyAgent>,
        screen: Screen,
        focus: FocusHandle,
        cx: &mut App,
    ) -> Self {
        let (send_document, documents) = mpsc::sync_channel(1);
        let (displayed, results) = mpsc::channel();
        if access.subscribes() {
            delivery::subscribe(access.clone(), send_document, results);
        }
        let source = access.drive_source().map(Arc::new);
        let drive = source.clone().map(Drive::new);
        let assets = source.clone().map(Assets::new);
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let native_source = source.filter(|_| native_document::enabled());
        let platform = crate::platform::WorkspacePlatform::current();
        Self {
            _refresh_task: None,
            embedded: access.embedded(),
            access,
            platform,
            destination,
            documents,
            displayed,
            document_tabs: Vec::new(),
            document_index: 0,
            document_tab_scroll: Default::default(),
            document_native_top: Default::default(),
            link_error: None,
            download_pending: false,
            download_status: None,
            active: Content::Terminal,
            show_drive: false,
            drive,
            drive_picker_open: false,
            assets,
            #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
            native_source,
            document_generation: 0,
            drive_scroll: Default::default(),
            last_input: None,
            document_split: DocumentSplit::new(platform.touch_dividers),
            terminal,
            screen,
            terminal_scroll: Default::default(),
            terminal_selection: Default::default(),
            panel_bounds: Default::default(),
            viewport: Default::default(),
            focus,
            confirm_web: remuda::workspace::presentation_policy::Policy::layout()
                .view_preferences(platform.touch_dividers)
                .confirm_web,
            drive_open_policy: remuda::workspace::presentation_policy::Policy::from_variable(
                "REMUDA_BROWSER_DRIVE_OPEN_LUA",
            ),
            document_focus: cx.focus_handle(),
            workspace_document_origin: None,
            review_split: None,
            drive_focus: cx.focus_handle(),
            split: false,
            maximized: None,
        }
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    pub(crate) fn local(client: Option<Client>, focus: FocusHandle, cx: &mut App) -> Self {
        Self::new(
            String::new(),
            DocumentAccess::new(DeliveryConnection::Local, client),
            None,
            Screen::default(),
            focus,
            cx,
        )
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn paired(
        drive: remuda::cluster::operator::pairing::PairedConnection,
        focus: FocusHandle,
        cx: &mut App,
    ) -> Self {
        Self::new(
            String::new(),
            DocumentAccess::new(DeliveryConnection::Paired(drive), None),
            None,
            Screen::default(),
            focus,
            cx,
        )
    }

    #[cfg(any(test, not(target_os = "android")))]
    pub(crate) fn ssh(
        workspace: crate::connection::ssh::SshWorkspace,
        client: Option<Client>,
        focus: FocusHandle,
        cx: &mut App,
    ) -> Self {
        Self::new(
            String::new(),
            DocumentAccess::new(DeliveryConnection::Ssh(workspace), client),
            None,
            Screen::default(),
            focus,
            cx,
        )
    }

    #[cfg(test)]
    pub(crate) fn drive_request_count(&self) -> u64 {
        self.drive.as_ref().unwrap().call
    }

    #[cfg(test)]
    pub(crate) fn with_review_fixture(focus: FocusHandle, cx: &mut App) -> Self {
        let mut browser = Self::local(None, focus, cx);
        browser.drive = Some(Drive::with_reader(|action| match action {
            DriveAction::Open {
                uri, review: true, ..
            } => read(|_| Ok(b"# Review document".to_vec()), uri, None).map(DriveResult::document),
            _ => Err("Unexpected test action".into()),
        }));
        browser
    }

    #[cfg(test)]
    pub(crate) fn with_queued_drive_result(focus: FocusHandle, cx: &mut App) -> Self {
        let mut browser = Self::new(
            String::new(),
            DocumentAccess::new(DeliveryConnection::Unsupported, None),
            None,
            Screen::default(),
            focus,
            cx,
        );
        let (actions, commands) = mpsc::sync_channel(2);
        let (loaded, results) = mpsc::channel();
        let mut drive = Drive::with_workers(
            actions.clone(),
            std::array::from_fn(|_| actions.clone()),
            results,
        );
        let uri = "remuda:///fixture/document.md".to_owned();
        assert!(drive.send(DriveAction::Open {
            uri: uri.clone(),
            fragment: None,
            evidence: None,
            from_sidebar: true,
            drive_intent: DriveIntent::Native,
            review: false,
        }));
        let (ticket, _) = commands.try_recv().unwrap();
        let document = read(|_| Ok(b"# Opened from Drive".to_vec()), uri, None).unwrap();
        loaded
            .send((ticket, Ok(DriveResult::document(document))))
            .unwrap();
        browser.drive = Some(drive);
        browser
    }

    #[cfg(test)]
    pub(crate) fn seed_test_document(&mut self, window: &mut Window, cx: &mut App) {
        let uri = "remuda:///pilot/plan.md".to_owned();
        self.open_document(
            read(|_| Ok(b"# Design plan".to_vec()), uri, None).unwrap(),
            true,
            window,
            cx,
        );
    }

    pub(crate) fn mark_terminal_input(&mut self) {
        self.last_input = Some(Instant::now());
    }

    pub(crate) fn showing_document(&self) -> bool {
        self.maximized.unwrap_or(self.active) == Content::Document
    }
    pub(crate) fn has_document(&self) -> bool {
        !self.document_tabs.is_empty()
    }
    pub(crate) fn unseen_document(&self) -> bool {
        self.document_tabs.iter().any(DocumentTab::unseen)
    }
    pub(crate) fn current_generation(&self) -> Option<u64> {
        self.document_tab().map(|tab| tab.generation)
    }
    fn document_tab(&self) -> Option<&DocumentTab> {
        self.document_tabs.get(self.document_index)
    }
    fn document_tab_mut(&mut self) -> Option<&mut DocumentTab> {
        self.document_tabs.get_mut(self.document_index)
    }
    fn switch_document_tab(&mut self, index: usize, cx: &App) {
        if index != self.document_index {
            self.review_split = None;
            self.hide_native_document(cx);
            self.document_index = index;
        }
        self.document_tab_scroll.scroll_to_item(index);
    }
    pub(crate) fn owns_document_focus(&self, window: &Window, cx: &App) -> bool {
        self.document_focus.contains_focused(window, cx)
    }
    pub(crate) fn select_terminal(&mut self, cx: &App) {
        self.active = Content::Terminal;
        self.review_split = None;
        self.maximized = None;
        self.hide_native_document(cx);
    }
    pub(crate) fn dismiss_workspace_document(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if !self.showing_document()
            && !(self.has_document()
                && self.split_requested()
                && self.owns_document_focus(window, cx))
        {
            return false;
        }
        self.select_terminal(cx);
        self.split = false;
        if let Some(origin) = self.workspace_document_origin.take() {
            origin.focus(window, cx);
        }
        true
    }

    fn remember_document_origin(&mut self, window: &Window, cx: &App) {
        if !self.showing_document() {
            self.workspace_document_origin = window.focused(cx);
        }
    }

    pub(crate) fn focus_terminal_for_input(&mut self, window: &Window, cx: &App) {
        self.active = Content::Terminal;
        if self.maximized.is_some() {
            self.maximized = Some(Content::Terminal);
        }
        if !Self::wide(window) || !self.split_requested() {
            self.hide_native_document(cx);
        }
    }

    pub(crate) fn select_document(&mut self, window: &mut Window, cx: &mut App) {
        self.remember_document_origin(window, cx);
        self.active = Content::Document;
        self.maximized = None;
        self.document_focus.focus(window, cx);
    }
    pub(crate) fn select_drive(&mut self, window: &mut Window, cx: &mut App) {
        self.show_drive = true;
        self.drive_focus.focus(window, cx);
        if let Some(drive) = &mut self.drive {
            if !drive.listings.contains_key(&None) {
                drive.request_listing(None, None);
            }
        }
    }
    pub(crate) fn split_requested(&self) -> bool {
        self.split && self.maximized.is_none()
    }
    pub(crate) fn maximized(&self) -> Option<Content> {
        self.maximized
    }
    pub(crate) fn toggle_pane(&mut self, pane: Content, window: &mut Window, cx: &mut App) {
        if !self.has_document() {
            return;
        }
        self.split = true;
        self.maximized = if self.maximized == Some(pane) {
            None
        } else {
            Some(pane)
        };
        self.active = pane;
        match pane {
            Content::Terminal => {
                self.hide_native_document(cx);
                self.focus.focus(window, cx);
            }
            Content::Document => self.document_focus.focus(window, cx),
        }
    }

    pub(crate) fn wide(window: &Window) -> bool {
        f32::from(window.viewport_size().width) >= SPLIT_WIDTH
    }

    /// Reports a completed user open from the Drive navigation.
    pub(crate) fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> DriveOpen {
        self.tick_with_review(window, cx, None)
    }

    pub(crate) fn tick_with_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        review_presentation: Option<&ReviewPresentation>,
    ) -> DriveOpen {
        if self.show_drive && self.access.local_tasks() {
            if let Some(drive) = &mut self.drive {
                drive.watch_task(std::time::Instant::now());
            }
        }
        let mut opened_from_drive = DriveOpen::None;
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        if let Some(intent) = self
            .document_tab()
            .and_then(|tab| tab.native_preview.preview.as_ref()?.take_navigation())
        {
            match intent {
                Navigation::Drive(link) => {
                    self.open_drive_target(link);
                    cx.notify();
                }
                Navigation::External(url) => cx.open_url(url.as_str()),
                Navigation::Page | Navigation::Deny => {}
            }
        }
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        if let Some(tab) = self.document_tab_mut() {
            let native = &mut tab.native_preview;
            if let Some((preview, fragment)) =
                native.preview.as_ref().zip(native.fragment.as_deref())
            {
                if preview.navigate_fragment(fragment, cx) {
                    native.fragment = None;
                }
            }
        }
        for (index, tab) in self.document_tabs.iter_mut().enumerate() {
            if tab.painted.get() && !tab.pending_presentations.is_empty() {
                tab.pending_presentations.clear();
                cx.notify();
            }
            #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
            if tab.native_preview.selected && tab.unseen() {
                if tab
                    .native_preview
                    .receipt_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    tab.pending_presentations.clear();
                    cx.notify();
                } else if index == self.document_index && tab.native_preview.preview.is_some() {
                    // Check the native view on the next real Document paint.
                    window.refresh();
                }
            }
            #[cfg(not(any(
                target_os = "macos",
                windows,
                target_os = "ios",
                target_os = "android"
            )))]
            let _ = index;
        }
        if let Ok(document) = self.documents.try_recv() {
            let terminal_maximized = self.maximized == Some(Content::Terminal);
            let typing = terminal_maximized
                || ((self.embedded || self.focus.is_focused(window))
                    && self
                        .last_input
                        .is_some_and(|last| last.elapsed() < Duration::from_secs(2)));
            if !typing && !window.is_window_active() {
                cx.activate(true);
                window.activate_window();
            }
            if typing && Self::wide(window) && !self.showing_document() {
                self.split = true;
            }
            let selected_tab = self.document_index;
            self.open_document(document, !typing, window, cx);
            if terminal_maximized {
                self.document_index = selected_tab;
            }
            cx.notify();
            window.refresh();
        }
        while let Some(update) = self
            .drive
            .as_mut()
            .and_then(|drive| drive.poll(review_presentation.is_some()))
        {
            match update {
                DriveUpdate::Changed => {
                    if let Some(drive) = self.drive.as_mut().filter(|_| self.show_drive) {
                        drive.offer_first_task(window, cx);
                    }
                }
                DriveUpdate::Document {
                    document,
                    foreground: true,
                    from_sidebar,
                    drive_intent,
                    review,
                } => {
                    let drive_had_focus = self.drive_focus.is_focused(window);
                    let focus_document = drive_intent != DriveIntent::Native && drive_had_focus;
                    if from_sidebar {
                        opened_from_drive = if focus_document {
                            DriveOpen::FocusDocument
                        } else {
                            DriveOpen::Sidebar
                        };
                    }
                    if review {
                        self.maximized = None;
                        opened_from_drive = DriveOpen::Review;
                    }
                    let layout = review_presentation
                        .filter(|_| review)
                        .map(ReviewPresentation::ready);
                    let (layout, split) = match layout {
                        Some(ReviewLayout::Split {
                            vertical,
                            chat_percent,
                            focus_chat,
                        }) => (
                            Some(if focus_chat {
                                ReviewLayout::FocusConversation
                            } else {
                                ReviewLayout::FocusDocument
                            }),
                            Some((vertical, chat_percent)),
                        ),
                        other => (other, None),
                    };
                    if layout == Some(ReviewLayout::FocusConversation) {
                        opened_from_drive = DriveOpen::ReviewChat;
                    }
                    self.open_document(*document, true, window, cx);
                    self.review_split = split;
                    if (focus_document
                        && drive_intent == DriveIntent::DocumentOnly
                        && self.maximized != Some(Content::Document))
                        || layout == Some(ReviewLayout::DocumentOnly)
                        || self.maximized == Some(Content::Terminal)
                    {
                        self.toggle_pane(Content::Document, window, cx);
                    }
                    if focus_document || layout == Some(ReviewLayout::FocusDocument) {
                        self.document_focus.focus(window, cx);
                    } else if drive_had_focus {
                        self.drive_focus.focus(window, cx);
                    }
                }
                DriveUpdate::Document { document, .. } => {
                    self.store_document(*document, false, window, cx);
                }
                DriveUpdate::OpenFailed(error) => self.show_file_error(error),
                DriveUpdate::ReviewFailed(error) => {
                    opened_from_drive = DriveOpen::ReviewFailed(error)
                }
            }
            cx.notify();
        }
        if let Some(assets) = &self.assets {
            while let Ok((generation, media)) = assets.results.try_recv() {
                if let Some(tab) = self
                    .document_tabs
                    .iter_mut()
                    .find(|tab| tab.generation == generation)
                {
                    tab.document.media = media;
                    cx.notify();
                }
            }
        }
        if Self::wide(window) || self.active == Content::Terminal {
            self.refresh_terminal(cx);
        }
        opened_from_drive
    }

    fn open_document(
        &mut self,
        document: Document,
        focus: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.link_error = None;
        self.review_split = None;
        self.split = true;
        self.store_document(document, true, window, cx);
        if focus {
            self.remember_document_origin(window, cx);
            self.active = Content::Document;
            if !Self::wide(window) {
                self.document_focus.focus(window, cx);
            }
        }
    }

    fn store_document(
        &mut self,
        document: Document,
        select: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut document = document;
        let request = document.request.take();
        let fragment = document.fragment.take();
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let native_enabled = self.native_source.is_some();
        let existing = self.document_tabs.iter().position(|tab| {
            tab.document.uri == document.uri && tab.document.source_node == document.source_node
        });
        // An earlier open can add a tab, but may have fetched an older revision
        // of a file that the user already opened more recently.
        if !select && existing.is_some() {
            return;
        }
        let index = existing.unwrap_or(self.document_tabs.len());
        if existing.is_some() && self.document_tabs[index].document.revision == document.revision {
            self.switch_document_tab(index, cx);
        } else {
            if select {
                self.hide_native_document(cx);
                self.document_index = index;
                self.document_tab_scroll.scroll_to_item(index);
            }
            self.document_generation = self.document_generation.wrapping_add(1);
            if document.uri.starts_with("remuda://")
                && document.media.asset_paths().next().is_some()
            {
                if let Some(assets) = &self.assets {
                    let _ = assets
                        .requests
                        .try_send((self.document_generation, document.media.clone()));
                }
            }
            #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
            let native_preview = NativeDocument {
                selected: document.web_page.is_some() && native_enabled,
                ..NativeDocument::default()
            };
            let tab = DocumentTab {
                generation: self.document_generation,
                document,
                pending_presentations: Vec::new(),
                painted: Default::default(),
                scroll: Default::default(),
                zoom: 1.,
                pan_start: None,
                #[cfg(any(
                    target_os = "macos",
                    windows,
                    target_os = "ios",
                    target_os = "android"
                ))]
                native_preview,
            };
            if existing.is_some() {
                let previous = std::mem::replace(&mut self.document_tabs[index], tab);
                previous.document.media.release_images(window);
            } else {
                self.document_tabs.push(tab);
            }
        }
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        {
            self.document_tabs[index].native_preview.fragment = fragment;
        }
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let _ = fragment;
        if let Some(request) = request {
            self.document_tabs[index].request_presentation(request);
        }
    }

    fn close_document_at(&mut self, index: usize, window: &mut Window, cx: &mut App) {
        if index >= self.document_tabs.len() {
            return;
        }
        if index != self.document_index {
            self.review_split = None;
            let closed = self.document_tabs.remove(index);
            closed.document.media.release_images(window);
            if index < self.document_index {
                self.document_index -= 1;
            }
            self.document_focus.focus(window, cx);
            return;
        }
        self.hide_native_document(cx);
        let closed = self.document_tabs.remove(self.document_index);
        closed.document.media.release_images(window);
        if self.document_tabs.is_empty() {
            self.maximized = None;
            self.split = false;
            self.document_index = 0;
            self.active = Content::Terminal;
            self.focus.focus(window, cx);
        } else {
            let previous = remuda::workspace::presentation_policy::Navigation::CloseTab {
                has_next: index < self.document_tabs.len(),
            }
            .choose();
            self.document_index = if previous {
                index.saturating_sub(1)
            } else {
                index.min(self.document_tabs.len() - 1)
            };
            self.document_tab_scroll.scroll_to_item(self.document_index);
            self.document_focus.focus(window, cx);
        }
    }

    fn refresh_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some(terminal) = self.terminal.as_mut() {
            if let Some(size) = self.viewport.get() {
                if terminal.size() != size && terminal.is_alive() {
                    let _ = terminal.resize(size);
                }
            }
            let scroll = self.terminal_scroll.offset;
            if let Ok(mut screen) = terminal
                .screen_cells_at(scroll)
                .map_err(|e| e.to_string())
                .and_then(Screen::from_cells)
            {
                screen.wrapped = terminal.row_wrapped_at(scroll).unwrap_or_default();
                if screen != self.screen {
                    self.screen = screen;
                    cx.notify();
                }
            }
        }
    }

    fn scroll_terminal(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        use remuda_client_core::terminal_mouse::{route_mouse_event, MouseAction, SgrMouse};
        use remuda_core::session::agent::MouseMode;

        let Some(terminal) = &mut self.terminal else {
            return;
        };
        let lines = self.terminal_scroll.wheel_lines(event.delta);
        if lines == 0 {
            return;
        }
        let mouse = terminal.mouse_state();
        if mouse.mode != MouseMode::None && self.terminal_scroll.offset == 0 {
            if let Some(bounds) = self.panel_bounds.get() {
                let size = terminal.size();
                let cell = |relative: gpui::Pixels, extent: gpui::Pixels, count: u16| {
                    (f32::from(relative) / f32::from(extent) * f32::from(count))
                        .clamp(0., f32::from(count.saturating_sub(1))) as u16
                        + 1
                };
                let wheel = SgrMouse {
                    button: if lines > 0 { 64 } else { 65 },
                    x: cell(
                        event.position.x - bounds.left(),
                        bounds.size.width,
                        size.cols(),
                    ),
                    y: cell(
                        event.position.y - bounds.top(),
                        bounds.size.height,
                        size.rows(),
                    ),
                    release: false,
                };
                if let MouseAction::Forward(input) = route_mouse_event(wheel, mouse, true, 0) {
                    for _ in 0..lines.unsigned_abs().min(8) {
                        let _ = terminal.write(&input);
                    }
                }
            }
        } else if self.terminal_scroll.shift(lines, terminal.scrollback_len()) {
            self.refresh_terminal(cx);
        }
        cx.stop_propagation();
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self
            .terminal_selection
            .copy(&event.keystroke, Some(&self.screen), cx)
        {
            cx.stop_propagation();
            return;
        }
        if let Some(input) = crate::terminal::live_session::key_bytes(&event.keystroke) {
            if let Some(terminal) = self.terminal.as_mut() {
                self.last_input = Some(Instant::now());
                if let Err(error) = terminal.write(&input) {
                    self.screen = Screen {
                        text: error.to_string(),
                        ..Screen::default()
                    };
                    cx.notify();
                }
                cx.stop_propagation();
            }
        }
    }

    /// Open an explicit VFS link through the same scoped reader as the Drive list.
    pub(crate) fn open_drive_link(&mut self, uri: &str) {
        if let Some(Target::Drive(link)) = Target::parse(uri) {
            self.open_drive_target(link);
        }
    }

    pub(crate) fn review_pending(&self) -> bool {
        self.drive.as_ref().is_some_and(|drive| {
            drive.opens.iter().any(|worker| {
                worker.pending.as_ref().is_some_and(|(ticket, action)| {
                    drive.latest_open == Some(*ticket)
                        && matches!(action, DriveAction::Open { review: true, .. })
                })
            })
        })
    }

    pub(crate) fn open_review_link(&mut self, uri: &str) -> bool {
        let (Some(drive), Some(Target::Drive(link))) = (&mut self.drive, Target::parse(uri)) else {
            return false;
        };
        drive.send(DriveAction::Open {
            uri: link.uri(),
            fragment: link.fragment,
            evidence: link.evidence,
            from_sidebar: false,
            drive_intent: DriveIntent::Native,
            review: true,
        })
    }

    fn open_drive_target(&mut self, link: DriveLink) {
        let error = match &self.drive {
            None => "This connection cannot read Drive documents.",
            Some(drive) if !drive.can_open() => "Two documents are already loading. Try again.",
            Some(_) => {
                self.visit_document(link.uri(), link.fragment, false, link.evidence);
                return;
            }
        };
        self.show_file_error(error.into());
    }

    pub(crate) fn inline_image_reader(&self) -> Option<ReadInlineImage> {
        const INLINE_BYTES: u64 = 4 * 1024 * 1024;
        let drive = self.access.drive_source()?;
        Some(Arc::new(move |uri| {
            let bytes = drive.read_link(uri, INLINE_BYTES).ok()?;
            browser_media::conversation_image(&bytes)
        }))
    }

    fn show_file_error(&mut self, error: String) {
        self.link_error = Some(error);
        self.active = Content::Document;
        self.maximized = None;
        self.split = false;
    }

    fn visit(&mut self, uri: String, directory: bool, from_sidebar: bool) {
        if !directory {
            self.visit_document(uri, None, from_sidebar, None);
            return;
        }
        if let Some(drive) = &mut self.drive {
            drive.selected = Some(uri.clone());
            if !drive.expanded.remove(&uri) {
                let key = Some(uri.clone());
                if !drive.listings.contains_key(&key) && drive.directory_pending() {
                    return;
                }
                drive.expanded.insert(uri);
                if !drive.listings.contains_key(&key) {
                    drive.request_listing(key, None);
                }
            }
        }
    }

    fn visit_document(
        &mut self,
        uri: String,
        fragment: Option<String>,
        from_sidebar: bool,
        evidence: Option<EvidenceDigest>,
    ) {
        if let Some(drive) = &mut self.drive {
            if drive.send(DriveAction::Open {
                uri: uri.clone(),
                fragment,
                evidence,
                from_sidebar,
                drive_intent: if from_sidebar {
                    self.drive_open_policy.drive_open()
                } else {
                    DriveIntent::Native
                },
                review: false,
            }) {
                drive.selected = Some(uri);
            } else if !from_sidebar {
                self.show_file_error("Drive is busy. Try again.".into());
            }
        }
    }

    fn drive_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.drive_focus.is_focused(window) {
            return;
        }
        let Some(drive) = &mut self.drive else {
            return;
        };
        let rows = drive.rows();
        if rows.is_empty() {
            return;
        }
        let index = rows
            .iter()
            .position(|(_, _, row)| Some(&row.uri) == drive.selected.as_ref());
        let current = index.unwrap_or_default();
        match event.keystroke.key.as_str() {
            "up" | "down" | "home" | "end" => {
                let next = match event.keystroke.key.as_str() {
                    "up" => current.saturating_sub(1),
                    "down" => index.map_or(0, |i| (i + 1).min(rows.len() - 1)),
                    "end" => rows.len() - 1,
                    _ => 0,
                };
                drive.selected = Some(rows[next].2.uri.clone());
            }
            "left" => {
                let (parent, _, entry) = &rows[current];
                if !drive.expanded.remove(&entry.uri) {
                    drive.selected = parent.clone();
                }
            }
            "right" => {
                let (_, _, entry) = &rows[current];
                if entry.is_directory {
                    if drive.expanded.contains(&entry.uri) {
                        if let Some((Some(parent), _, child)) = rows.get(current + 1) {
                            if parent == &entry.uri {
                                drive.selected = Some(child.uri.clone());
                            }
                        }
                    } else {
                        self.visit(entry.uri.clone(), true, true);
                    }
                }
            }
            "enter" => {
                let entry = &rows[current].2;
                self.visit(entry.uri.clone(), entry.is_directory, true);
            }
            _ => return,
        }
        if let Some(next) = self.drive.as_ref().and_then(|drive| {
            rows.iter()
                .position(|(_, _, row)| Some(&row.uri) == drive.selected.as_ref())
        }) {
            self.drive_scroll.scroll_to_item(next);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let switcher = Tabs::new("browser-sidebar-tabs")
            .flex()
            .gap_1()
            .p_2()
            .child(
                tab("sessions-mode", "Sessions", !self.show_drive).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.show_drive = false;
                        this.focus.focus(window, cx);
                        cx.notify();
                    },
                )),
            )
            .child(
                tab("drive-mode", "Drive", self.show_drive).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.select_drive(window, cx);
                        cx.notify();
                    },
                )),
            );
        let body = if self.show_drive {
            self.drive_listing(cx)
        } else {
            div()
                .p_2()
                .child(
                    button("connected-session", self.destination.clone(), true)
                        .truncate()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.active = Content::Terminal;
                            this.focus.focus(window, cx);
                            cx.notify();
                        })),
                )
                .into_any_element()
        };
        div()
            .id("browser-sidebar")
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme().sidebar))
            .text_color(rgb(theme().fg))
            .text_sm()
            .child(switcher)
            .child(body)
            .into_any_element()
    }

    fn choose_drive_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drive) = self
            .drive
            .as_ref()
            .filter(|drive| !drive.directory_pending())
        else {
            return;
        };
        if self.drive_picker_open {
            return;
        }
        let directory = drive
            .rows()
            .into_iter()
            .find_map(|(_, _, entry)| {
                (Some(&entry.uri) == drive.selected.as_ref()).then_some(entry)
            })
            .and_then(|entry| entry.upload_directory().map(str::to_owned));
        let task = match &drive.tasks {
            Some(task_space::Page::Detail { id, state, .. }) if state == "open" => Some(id.clone()),
            Some(_) => return,
            None => None,
        };
        self.drive_picker_open = true;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Upload file to Drive".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let selection = picked
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result.map_err(|error| error.to_string()));
            let _ = view.update_in(cx, |this, _, cx| {
                this.drive_picker_open = false;
                if let Some(drive) = this.drive.as_mut() {
                    match selection {
                        Ok(Some(paths)) => {
                            if let Some(path) = paths.into_iter().next() {
                                let action = match task {
                                    Some(id) => {
                                        DriveAction::Tasks(task_space::Action::Upload(id, path))
                                    }
                                    None => DriveAction::Upload { path, directory },
                                };
                                if !drive.send(action) {
                                    drive.error = Some("Drive is busy. Try again.".into());
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(error) => drive.error = Some(error),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn drive_listing(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(drive) = &self.drive else {
            return div()
                .p_3()
                .child("Drive connection is not configured.")
                .into_any_element();
        };
        if let Some(page) = &drive.tasks {
            return self.tasks_view(page, drive, cx);
        }
        let rows = drive.rows();
        let pages = drive
            .listings
            .iter()
            .filter_map(|(directory, page)| {
                if directory.as_ref().is_some_and(|uri| {
                    !drive.expanded.contains(uri) || !rows.iter().any(|(_, _, row)| &row.uri == uri)
                }) {
                    return None;
                }
                Some((
                    directory.clone(),
                    page.next.clone()?,
                    page.directory.clone(),
                ))
            })
            .collect::<Vec<_>>();
        let entries = div()
            .id("drive-entries")
            .track_scroll(&self.drive_scroll)
            .track_focus(&self.drive_focus)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .on_key_down(cx.listener(Self::drive_key))
            .children(rows.iter().map(|(_, depth, entry)| {
                let uri = entry.uri.clone();
                let directory = entry.is_directory;
                let folder_state = if drive.expanded.contains(&uri) {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                let selected = drive.selected.as_ref() == Some(&uri);
                let full_name = uri.clone();
                let row_id = format!("drive:{uri}");
                div()
                    .id(gpui::SharedString::from(row_id.clone()))
                    .debug_selector(move || row_id.clone())
                    .ml(px((*depth).min(12) as f32 * 12.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .hover(|row| row.bg(rgb(theme().control_hover)))
                    .when(selected, |row| row.bg(rgb(theme().selected)))
                    .child(
                        div()
                            .w(px(13.))
                            .flex_none()
                            .when(directory, |d| d.child(folder_state)),
                    )
                    .child(drive_icon(entry))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(entry.name.clone()),
                    )
                    .when_some(entry.size.filter(|_| !directory), |d, size| {
                        d.child(
                            div()
                                .flex_none()
                                .text_color(rgb(theme().muted))
                                .child(drive_file_size(size)),
                        )
                    })
                    .tooltip(move |_, cx| {
                        cx.new(|_| crate::widgets::FullName(full_name.clone()))
                            .into()
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.drive_focus.focus(window, cx);
                        this.visit(uri.clone(), directory, true);
                        cx.notify();
                    }))
            }))
            .children(pages.into_iter().map(|(directory, after, name)| {
                let id = gpui::SharedString::from(format!("drive-more:{after}:{directory:?}"));
                button(
                    id,
                    name.map_or_else(
                        || "Load more".into(),
                        |uri| format!("Load more · {}", uri.rsplit('/').next().unwrap_or_default()),
                    ),
                    false,
                )
                .truncate()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.drive_focus.focus(window, cx);
                    if let Some(drive) = &mut this.drive {
                        drive.request_listing(directory.clone(), Some(after.clone()));
                    }
                    cx.notify();
                }))
            }))
            .when(
                !drive.directory_pending() && drive.error.is_none() && rows.is_empty(),
                |d| d.child(div().p_2().child("No documents")),
            )
            .when_some(drive.error.clone(), |d, error| {
                d.child(
                    div()
                        .p_2()
                        .child(error)
                        .when(drive.retry.is_some(), |status| {
                            status.child(
                                action_button("drive-retry", "Retry")
                                    .justify_start()
                                    .disabled(drive.directory_pending() || drive.retry.is_none())
                                    .on_click(cx.listener(|this, event, window, cx| {
                                        let Some(drive) = this
                                            .drive
                                            .as_mut()
                                            .filter(|drive| !drive.directory_pending())
                                        else {
                                            return;
                                        };
                                        let Some(action) = drive.retry.clone() else {
                                            return;
                                        };
                                        if drive.send(action)
                                            || !matches!(event, gpui::ClickEvent::Keyboard(_))
                                        {
                                            this.drive_focus.focus(window, cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                        }),
                )
            });
        let refresh = icon_button("drive-refresh", IconName::RefreshCw, "Refresh Drive")
            .disabled(drive.directory_pending())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(drive) = &mut this.drive {
                    drive.refresh();
                    cx.notify();
                }
            }));
        let upload = icon_button("drive-upload", IconName::Upload, "Upload file to Drive")
            .disabled(drive.directory_pending() || self.drive_picker_open)
            .on_click(cx.listener(|this, _, window, cx| this.choose_drive_upload(window, cx)));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_2()
                    .flex()
                    .child(refresh)
                    .when(self.access.local_tasks(), |bar| {
                        bar.child(self.task_button("tasks", "Tasks", task_space::Action::Index, cx))
                    })
                    .when(
                        self.access.client.is_none() && self.access.embedded(),
                        |toolbar| toolbar.child(upload),
                    ),
            )
            .child(crate::widgets::scroll_area(
                &self.drive_scroll,
                ScrollbarMode::Always,
                theme(),
                entries,
            ))
            .into_any_element()
    }

    pub(crate) fn drive_status(
        &self,
        window: &Window,
        platform: crate::platform::WorkspacePlatform,
    ) -> Option<AnyElement> {
        let label = match self.drive.as_ref()?.pending_action()? {
            DriveAction::List(_) | DriveAction::More(..) => "Loading folder…",
            DriveAction::Open { .. } | DriveAction::OpenFile(..) => "Opening document…",
            DriveAction::Refresh(_) => "Refreshing Drive…",
            DriveAction::Tasks(_) => "Loading task…",
            DriveAction::Upload { .. } => "Uploading to Drive…",
        };
        let (right, bottom) = if platform.inset_workspace {
            let viewport = platform.viewport(window);
            let size = window.viewport_size();
            (
                size.width - viewport.right(),
                size.height - viewport.bottom(),
            )
        } else {
            (px(0.), px(0.))
        };
        Some(
            gpui::deferred(
                div()
                    .id("drive-status")
                    .debug_selector(|| "drive-status".into())
                    .absolute()
                    .right(right + px(12.))
                    .bottom(bottom + px(52.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(theme().border))
                    .bg(rgb(theme().surface))
                    .text_color(rgb(theme().fg))
                    .text_xs()
                    .child(label),
            )
            .into_any_element(),
        )
    }

    pub(crate) fn terminal_link_handler(
        browser: gpui::WeakEntity<Self>,
        selection: Option<&Selection>,
    ) -> terminal_view::LinkHandler {
        let selection = selection.cloned();
        std::rc::Rc::new(move |uri, window, cx| match Target::parse(uri) {
            Some(Target::Drive(link)) => {
                let _ = browser.update(cx, |this, cx| {
                    this.open_drive_target(link);
                    cx.notify();
                });
            }
            Some(Target::Web(url)) => {
                let Some(owner) = browser.upgrade() else {
                    return;
                };
                if !owner.read(cx).confirm_web {
                    cx.open_url(url.as_str());
                    return;
                }
                let answer = window.prompt(
                    gpui::PromptLevel::Info,
                    "Open this link in your browser?",
                    Some(url.as_str()),
                    &[
                        gpui::PromptButton::cancel("Cancel"),
                        gpui::PromptButton::ok("Open"),
                    ],
                    cx,
                );
                let weak = browser.clone();
                cx.spawn(async move |cx| {
                    if answer.await.ok() == Some(1) && weak.upgrade().is_some() {
                        cx.update(|cx| cx.open_url(url.as_str()));
                    }
                })
                .detach();
            }
            Some(Target::File(url)) => {
                let _ = browser.update(cx, |this, cx| {
                    let origin = this.access.terminal_origin(selection.as_ref());
                    let error = match (&mut this.drive, origin) {
                        (_, FileLinkOrigin::Unavailable) | (None, _) => Some(
                            "This connection cannot read files from the session's host.".into(),
                        ),
                        (Some(drive), _) if !drive.can_open() => {
                            Some("Two documents are already loading. Try again.".into())
                        }
                        (Some(drive), origin) => (!drive.send(DriveAction::OpenFile(url, origin)))
                            .then(|| "Drive is busy. Try again.".into()),
                    };
                    if let Some(error) = error {
                        this.show_file_error(error);
                    }
                    cx.notify();
                });
            }
            None => {}
        })
    }

    fn terminal_with_layout(&self, layout_controls: bool, cx: &mut Context<Self>) -> AnyElement {
        let terminal = self.terminal_panel(cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(layout_controls, |pane| {
                pane.child(
                    div().flex().justify_end().child(
                        pane_layout_button(
                            "terminal-layout",
                            self.maximized == Some(Content::Terminal),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_pane(Content::Terminal, window, cx);
                            cx.notify();
                        })),
                    ),
                )
            })
            .child(terminal)
            .into_any_element()
    }

    fn terminal_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel_bounds = self.panel_bounds.clone();
        let open = Self::terminal_link_handler(cx.entity().downgrade(), None);
        div()
            .id("browser-terminal")
            .debug_selector(|| "browser-terminal".into())
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.active = Content::Terminal;
                    this.focus.focus(window, cx);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(Self::key_down))
            .on_scroll(cx.listener(|this, event, _, cx| this.scroll_terminal(event, cx)))
            .child(
                gpui::canvas(
                    move |bounds, _, _| panel_bounds.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(terminal_view::measure(self.viewport.clone()))
            .child(self.screen.view(&self.terminal_selection, Some(open)))
            .into_any_element()
    }

    pub(crate) fn hide_native_document(&mut self, cx: &App) {
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        if let Some(tab) = self.document_tab_mut() {
            tab.native_preview.hide(cx);
        }
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let _ = cx;
    }

    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    fn native_panel(
        tab: &DocumentTab,
        native_top: Rc<Cell<Option<gpui::Pixels>>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.weak_entity();
        let generation = tab.generation;
        let painted = tab.painted.clone();
        let element = tab
            .native_preview
            .preview
            .as_ref()
            .map(|preview| preview.element(cx, tab.zoom));
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .children(element)
            .child(
                gpui::canvas(
                    move |bounds, _, _| native_top.set(Some(bounds.top())),
                    move |bounds, _, window, app| {
                        if bounds.intersect(&window.content_mask().bounds).is_empty() {
                            return;
                        }
                        let _ = view.update(app, |this, cx| {
                            let Some(tab) = this.document_tab_mut().filter(|tab| {
                                tab.generation == generation && tab.native_preview.selected
                            }) else {
                                return;
                            };
                            if let Some(preview) = &tab.native_preview.preview {
                                if tab.unseen() && preview.observe_presentation(cx) {
                                    this.acknowledge_document(generation, &painted);
                                }
                                return;
                            }
                            if tab.native_preview.opening {
                                return;
                            }
                            tab.native_preview.opening = true;
                            let view = view.clone();
                            window.on_next_frame(move |window, app| {
                                let _ = view.update(app, |this, cx| {
                                    let Some(source) = this.native_source.clone() else {
                                        return;
                                    };
                                    let Some(tab) = this
                                        .document_tab_mut()
                                        .filter(|tab| tab.generation == generation)
                                    else {
                                        return;
                                    };
                                    if !std::mem::take(&mut tab.native_preview.opening) {
                                        return;
                                    }
                                    let Some(page) = tab.document.web_page.clone() else {
                                        return;
                                    };
                                    let from_drive = tab.document.uri.starts_with("remuda://");
                                    let uri = if from_drive {
                                        tab.document.uri.clone()
                                    } else {
                                        format!(
                                            "remuda:///file-preview/{}.html",
                                            tab.document.revision
                                        )
                                    };
                                    let asset: native_document::ReadAsset = Arc::new(move |uri| {
                                        if !from_drive {
                                            return None;
                                        }
                                        if uri.contains("?sha256=") {
                                            return source
                                                .read_link(
                                                    uri,
                                                    remuda::drive::store::MAX_BLOB_BYTES,
                                                )
                                                .ok();
                                        }
                                        source.read(uri).ok()
                                    });
                                    match native_document::Preview::open(
                                        window,
                                        cx,
                                        page,
                                        super::preview_protocol::Source::Document {
                                            uri: &uri,
                                            asset,
                                        },
                                    ) {
                                        Ok(preview) => tab.native_preview.preview = Some(preview),
                                        Err(error) => {
                                            eprintln!("remuda: native document preview: {error}");
                                            tab.native_preview.selected = false;
                                            tab.native_preview.failed = true;
                                            // The Reader can acknowledge the document after its own paint.
                                            tab.painted = Default::default();
                                        }
                                    }
                                    cx.notify();
                                });
                            });
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .into_any_element()
    }

    fn acknowledge_document(&self, generation: u64, painted: &Rc<Cell<bool>>) {
        let Some(tab) = self.document_tab().filter(|tab| {
            tab.generation == generation && Rc::ptr_eq(&tab.painted, painted) && tab.unseen()
        }) else {
            return;
        };
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let renderer = if tab.native_preview.selected {
            "native"
        } else {
            "reader"
        };
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let renderer = "reader";
        for request in tab.pending_presentations.iter().filter(|request| {
            request.uri == tab.document.uri
                && tab.document.source_node.as_ref().is_none_or(|node| {
                    request
                        .origin
                        .as_ref()
                        .is_some_and(|origin| &origin.node == node)
                })
        }) {
            painted.set(true);
            delivery::trace_request(
                &request.id,
                format_args!("presented tab {generation} using {renderer}"),
            );
            let _ = self.displayed.send((request.clone(), Outcome::Displayed));
        }
    }

    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    fn print_document(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.document_tab().filter(|tab| tab.native_text_active()) else {
            return;
        };
        let result = tab.native_preview.preview.as_ref().map_or_else(
            || Err("Wait for the document to finish loading.".into()),
            |preview| {
                let filename = document_filename(&tab.document.uri);
                let title = std::path::Path::new(&filename)
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&filename);
                preview.print(title, cx)
            },
        );
        self.download_status = result.err();
        cx.notify();
    }

    fn download_panel(&self, reason: &str, document: &Document, cx: &Context<Self>) -> AnyElement {
        let filename = document_filename(&document.uri);
        let show_open = download::can_open(std::path::Path::new(&filename));
        div()
            .id("document-without-preview")
            .debug_selector(|| "document-without-preview".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Preview unavailable"),
            )
            .child(
                div()
                    .text_color(rgb(theme().doc_muted))
                    .child(reason.to_owned()),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        action_button("download-original-file", "Download")
                            .max_w_full()
                            .min_w_0()
                            .disabled(self.download_pending)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.download_document(DownloadAction::Save, window, cx);
                            })),
                    )
                    .when(show_open, |actions| {
                        actions.child(
                            action_button("download-and-open-file", DownloadAction::open_label())
                                .max_w_full()
                                .min_w_0()
                                .disabled(self.download_pending)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.download_document(DownloadAction::Open, window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn download_document(
        &mut self,
        action: DownloadAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.download_pending {
            return;
        }
        let Some(tab) = self.document_tab() else {
            return;
        };
        let document = &tab.document;
        let bytes = document.original.clone();
        let filename = document_filename(&document.uri);
        if action.opens_file() && !download::can_open(std::path::Path::new(&filename)) {
            return;
        }
        self.download_pending = true;
        self.download_status = None;
        cx.notify();

        let task = download::start(action, filename, bytes, window, cx);
        cx.spawn(async move |view, cx| {
            let status = task.await;
            let _ = view.update(cx, |this, cx| this.finish_download(status, cx));
        })
        .detach();
    }

    fn finish_download(&mut self, status: Option<String>, cx: &mut Context<Self>) {
        self.download_pending = false;
        self.download_status = status;
        cx.notify();
    }

    fn copy_review_evidence(&self, cx: &mut App) {
        let Some(tab) = self.document_tab() else {
            return;
        };
        let Ok(document) = remuda_core::drive::VfsUri::parse(&tab.document.uri) else {
            return;
        };
        let evidence = EvidenceDigest::parse(&tab.document.revision);
        let link = DriveLink {
            document,
            fragment: None,
            evidence,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(format!(
            "{}{}\n\n",
            remuda::document::decisions::DECISION,
            link.share_uri(),
        )));
    }

    fn document_tab_bar(&self, layout_controls: bool, cx: &mut Context<Self>) -> AnyElement {
        let count = self.document_tabs.len();
        let tabs = Tabs::new("document-tabs")
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&self.document_tab_scroll)
            .debug_selector(|| "document-tabs-scroll".into())
            .gap_1()
            .px_2()
            .pb(px(6.))
            .bg(rgb(theme().doc_bar))
            .children(self.document_tabs.iter().enumerate().map(|(index, tab)| {
                let generation = tab.generation;
                let selected = index == self.document_index;
                let title = tab.document.media.title.clone();
                let mut full_name = format!("{}\n{}", title, tab.document.uri);
                if let Some(node) = &tab.document.source_node {
                    full_name.push('\n');
                    full_name.push_str(node);
                }
                let close_label = format!("Close {title}");
                let native_top = self.document_native_top.clone();
                let label = if tab.unseen() {
                    format!("{title} •")
                } else {
                    title
                };
                let tab = Tab::new(("document-tab", generation as usize))
                    .debug_selector(move || format!("document-tab-{generation}"))
                    .selected(selected)
                    .accessibility_label(full_name.clone())
                    .set_position(index + 1, count)
                    .pl_2()
                    .pr_1()
                    .py_1()
                    .max_w(px(176.))
                    .flex_none()
                    .rounded_sm()
                    .cursor_pointer()
                    .focus_visible(|d| {
                        d.bg(rgb(theme().doc_hover))
                            .text_color(rgb(theme().on_selected))
                    })
                    .child(div().truncate().child(label))
                    .tooltip(move |_, cx| {
                        cx.new(|_| DocumentTabTooltip {
                            name: crate::widgets::FullName(full_name.clone()),
                            native_top: native_top.clone(),
                        })
                        .into()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(index) = this
                            .document_tabs
                            .iter()
                            .position(|tab| tab.generation == generation)
                        {
                            this.switch_document_tab(index, cx);
                            cx.notify();
                        }
                    }));
                let close = Button::new(("close-document-tab", generation as usize))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .line_height(gpui::TextStyle::default().line_height)
                    .cursor_pointer()
                    .focus_visible(|d| {
                        d.bg(rgb(theme().doc_hover))
                            .text_color(rgb(theme().on_selected))
                    })
                    .debug_selector(move || {
                        if selected {
                            "close-document".into()
                        } else {
                            format!("close-document-{generation}")
                        }
                    })
                    .flex_none()
                    .accessibility_label(close_label)
                    .child(IconName::Close);
                div()
                    .id(("document-tab-group", generation as usize))
                    .debug_selector(move || format!("document-tab-group-{generation}"))
                    .flex()
                    .items_center()
                    .flex_none()
                    .rounded_sm()
                    .bg(rgb(if selected {
                        theme().doc_selected
                    } else {
                        theme().doc_tab
                    }))
                    .text_color(rgb(if selected {
                        theme().on_selected
                    } else {
                        theme().doc_ink
                    }))
                    .when(!selected, |group| {
                        group.hover(|style| {
                            style
                                .bg(rgb(theme().doc_hover))
                                .text_color(rgb(theme().on_selected))
                        })
                    })
                    .child(tab)
                    .child(close.on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(index) = this
                            .document_tabs
                            .iter()
                            .position(|tab| tab.generation == generation)
                        {
                            this.close_document_at(index, window, cx);
                            cx.notify();
                        }
                    })))
            }));
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let print = self
            .document_tab()
            .is_some_and(DocumentTab::native_text_active)
            .then(|| {
                icon_button("print-document", IconName::Printer, "Print or save as PDF")
                    .disabled(self.download_pending)
                    .on_click(cx.listener(|this, _, _, cx| this.print_document(cx)))
            });
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let print = None::<Button>;
        div()
            .id("document-tab-bar")
            .debug_selector(|| "document-tab-bar".into())
            .flex()
            .flex_none()
            .items_center()
            .bg(rgb(theme().doc_bar))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .child(tabs)
                    .child(
                        Scrollbar::horizontal(&self.document_tab_scroll)
                            .mode(ScrollbarMode::Always)
                            .styles(|styles| {
                                styles
                                    .track(|track| track.width(px(6.)))
                                    .thumb(|thumb| {
                                        thumb
                                            .width(px(4.))
                                            .inset(px(1.))
                                            .bg(rgb(theme().thumb_hover))
                                    })
                                    .thumb_hover(|thumb| {
                                        thumb.width(px(4.)).inset(px(1.)).bg(rgb(theme().muted))
                                    })
                                    .thumb_active(|thumb| {
                                        thumb.width(px(4.)).inset(px(1.)).bg(rgb(theme().info))
                                    })
                            }),
                    ),
            )
            .children(print)
            .when(
                self.document_tab()
                    .is_some_and(|tab| tab.document.uri.starts_with("remuda://")),
                |bar| {
                    bar.child(
                        icon_button(
                            "copy-review-evidence",
                            IconName::Link,
                            "Copy decision evidence",
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.copy_review_evidence(cx))),
                    )
                },
            )
            .child(
                icon_button("download-document", IconName::Download, "Download original")
                    .disabled(self.download_pending)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.download_document(DownloadAction::Save, window, cx);
                    })),
            )
            .when(layout_controls, |bar| {
                bar.child(
                    pane_layout_button(
                        "document-layout",
                        self.maximized == Some(Content::Document),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_pane(Content::Document, window, cx);
                        cx.notify();
                    })),
                )
            })
            .into_any_element()
    }

    pub(crate) fn document_panel(
        &mut self,
        pane_width: f32,
        dragging: bool,
        layout_controls: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.document_native_top.set(None);
        // The OS-owned HTML surface receives pointer events. Hide it while
        // dragging so the GPUI divider can follow the pointer over the pane.
        if dragging {
            self.hide_native_document(cx);
        }
        if let Some(error) = self.link_error.clone() {
            self.hide_native_document(cx);
            return div()
                .flex_1()
                .p_6()
                .child(error)
                .child(
                    action_button("dismiss-file-link-error", "Dismiss").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.link_error = None;
                            if !this.has_document() {
                                this.select_terminal(cx);
                            }
                            cx.notify();
                        },
                    )),
                )
                .into_any_element();
        }
        let Some(tab) = self.document_tab() else {
            return div()
                .flex_1()
                .p_6()
                .child("Open a document from Drive")
                .into_any_element();
        };
        let document = &tab.document;
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let is_image = document.media.is_image()
            || (tab.native_preview.selected
                && document
                    .web_page
                    .as_ref()
                    .is_some_and(|page| page.is_image()));
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let is_image = document.media.is_image();
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let page_zoom = tab.native_text_active();
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let page_zoom = false;
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let reader_active = !tab.native_preview.selected;
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let reader_active = true;
        let presentation = (reader_active && tab.unseen()).then(|| {
            let view = cx.weak_entity();
            let generation = tab.generation;
            let painted = tab.painted.clone();
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, app| {
                    if !bounds.intersect(&window.content_mask().bounds).is_empty() {
                        let _ = view.update(app, |this, _| {
                            this.acknowledge_document(generation, &painted)
                        });
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        });
        let view = cx.weak_entity();
        let can_open_drive_links = document.uri.starts_with("remuda://");
        let fallback = || {
            let body = document.media.render(
                (pane_width - 48.).max(100.),
                tab.zoom,
                move |path, _, app| {
                    if !can_open_drive_links {
                        return;
                    }
                    let _ = view.update(app, |this, cx| {
                        this.visit(format!("remuda:///{path}"), false, false);
                        cx.notify();
                    });
                },
                |reason| self.download_panel(reason, document, cx),
            );
            crate::widgets::scroll_area(
                &tab.scroll,
                ScrollbarMode::Always,
                theme(),
                div()
                    .id(gpui::SharedString::from(format!(
                        "document:{}",
                        document.uri
                    )))
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .track_scroll(&tab.scroll)
                    .debug_selector(|| "browser-document-scroll".into())
                    .when(document.media.is_image() && tab.zoom > 1., |panel| {
                        panel
                            .cursor(if tab.pan_start.is_some() {
                                gpui::CursorStyle::ClosedHand
                            } else {
                                gpui::CursorStyle::OpenHand
                            })
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                                    if let Some(tab) = this.document_tab_mut() {
                                        let extent = tab.scroll.max_offset();
                                        if extent.x > px(0.) || extent.y > px(0.) {
                                            tab.pan_start =
                                                Some((event.position, tab.scroll.offset()));
                                            cx.notify();
                                        }
                                    }
                                }),
                            )
                            .on_mouse_move(cx.listener(
                                |this, event: &gpui::MouseMoveEvent, _, cx| {
                                    let Some(tab) = this.document_tab_mut() else {
                                        return;
                                    };
                                    let Some((start, scroll)) = tab.pan_start else {
                                        return;
                                    };
                                    if event.pressed_button == Some(gpui::MouseButton::Left) {
                                        let offset = scroll + (event.position - start);
                                        let max = tab.scroll.max_offset();
                                        tab.scroll.set_offset(gpui::point(
                                            offset.x.clamp(-max.x, px(0.)),
                                            offset.y.clamp(-max.y, px(0.)),
                                        ));
                                    } else {
                                        tab.pan_start = None;
                                    }
                                    cx.notify();
                                },
                            ))
                            .on_mouse_up(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(tab) = this.document_tab_mut() {
                                        tab.pan_start = None;
                                        cx.notify();
                                    }
                                }),
                            )
                    })
                    .when_else(
                        document.media.unavailable_reason().is_some(),
                        |panel| panel.px(px((pane_width * 0.06).clamp(6., 24.))).py_4(),
                        |panel| panel.p_6(),
                    )
                    .child(body),
            )
            .into_any_element()
        };
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        let body = if tab.native_preview.selected {
            if dragging {
                div().flex_1().into_any_element()
            } else {
                Self::native_panel(tab, self.document_native_top.clone(), cx)
            }
        } else {
            fallback()
        };
        #[cfg(not(any(target_os = "macos", windows, target_os = "ios", target_os = "android")))]
        let body = fallback();

        div()
            .id("browser-document")
            .debug_selector(|| "browser-document-body".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme().doc_paper))
            .text_color(rgb(theme().doc_ink))
            .relative()
            .track_focus(&self.document_focus)
            .child(self.document_tab_bar(layout_controls, cx))
            .when_some(self.download_status.clone(), |pane, status| {
                pane.child(div().px_2().py_1().text_sm().truncate().child(status))
            })
            .when(is_image || page_zoom, |pane| {
                let min_zoom = if is_image { 0.25 } else { 0.5 };
                let max_zoom = if is_image { 8. } else { 3. };
                pane.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .p_2()
                        .bg(rgb(theme().doc_bar))
                        .justify_end()
                        .child(
                            icon_button("zoom-out", IconName::ZoomOut, "Zoom out").on_click(
                                cx.listener(move |this, event, window, cx| {
                                    if let Some(tab) = this.document_tab_mut() {
                                        tab.zoom = (tab.zoom / 1.25).max(min_zoom);
                                    }
                                    if !matches!(event, gpui::ClickEvent::Keyboard(_)) {
                                        this.document_focus.focus(window, cx);
                                    }
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            icon_button("zoom-in", IconName::ZoomIn, "Zoom in").on_click(
                                cx.listener(move |this, event, window, cx| {
                                    if let Some(tab) = this.document_tab_mut() {
                                        tab.zoom = (tab.zoom * 1.25).min(max_zoom);
                                    }
                                    if !matches!(event, gpui::ClickEvent::Keyboard(_)) {
                                        this.document_focus.focus(window, cx);
                                    }
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            (if is_image {
                                icon_button("zoom-fit", IconName::Image, "Fit image to pane")
                            } else {
                                action_button("zoom-reset", "100%")
                                    .accessibility_label("Reset zoom to 100%")
                            })
                            .on_click(cx.listener(
                                |this, event, window, cx| {
                                    if let Some(tab) = this.document_tab_mut() {
                                        tab.zoom = 1.;
                                        tab.pan_start = None;
                                    }
                                    if !matches!(event, gpui::ClickEvent::Keyboard(_)) {
                                        this.document_focus.focus(window, cx);
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                )
            })
            .when(
                {
                    #[cfg(any(
                        target_os = "macos",
                        windows,
                        target_os = "ios",
                        target_os = "android"
                    ))]
                    {
                        tab.native_preview.failed
                    }
                    #[cfg(not(any(
                        target_os = "macos",
                        windows,
                        target_os = "ios",
                        target_os = "android"
                    )))]
                    {
                        false
                    }
                },
                |panel| panel.child(div().px_3().py_2().child("Native preview unavailable")),
            )
            .child(body)
            .when_some(presentation, |d, marker| d.child(marker))
            .into_any_element()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(terminal) = self.terminal.as_mut() {
            let _ = terminal.terminate();
        }
    }
}

#[derive(Clone)]
enum DeliveryConnection {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Paired(remuda::cluster::operator::pairing::PairedConnection),
    #[cfg(any(test, not(target_os = "android")))]
    Unsupported,
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    Local,
    #[cfg(any(test, not(target_os = "android")))]
    Ssh(crate::connection::ssh::SshWorkspace),
    Peer {
        via: Arc<DeliveryConnection>,
        fingerprint: String,
        poll_gate: Arc<std::sync::Mutex<()>>,
    },
}

struct OpenReadError {
    outcome: Outcome,
    message: String,
}

impl From<String> for OpenReadError {
    fn from(message: String) -> Self {
        let outcome = if message == DriveReadError::TooLarge.to_string() {
            Outcome::TooLarge
        } else {
            Outcome::ReadFailed
        };
        Self { outcome, message }
    }
}

impl DeliveryConnection {
    fn needs_serial_poll(&self) -> bool {
        match self {
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(_) => true,
            _ => false,
        }
    }

    fn workspace_request(
        &self,
        op: remuda_core::protocol::WorkspaceDocumentOp,
    ) -> std::io::Result<Reply> {
        use remuda_core::protocol::Request;
        let response = match self {
            Self::Peer {
                via,
                fingerprint,
                poll_gate,
            } => {
                let _guard = if via.needs_serial_poll()
                    && matches!(op, remuda_core::protocol::WorkspaceDocumentOp::Poll { .. })
                {
                    match poll_gate.try_lock() {
                        Ok(guard) => Some(guard),
                        Err(_) => return Ok(Reply::Event(None)),
                    }
                } else {
                    None
                };
                via.request(&Request::WorkspacePeerDocument {
                    peer: fingerprint.clone(),
                    operation: op,
                })
            }
            _ => self.request(&Request::WorkspaceDocument(op)),
        }?;
        wire::decode_reply(response)
    }

    fn request(
        &self,
        request: &remuda_core::protocol::Request,
    ) -> std::io::Result<remuda_core::protocol::Response> {
        match self {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => remuda_client_core::local::request_with_timeout(
                remuda::distribution::BUILD_VERSION,
                &remuda_client_core::ipc::socket_path("default"),
                request,
                Duration::from_secs(3),
            ),
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(workspace) => workspace.request(request),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(drive) => drive.workspace_request(request),
            _ => Err(std::io::Error::other("workspace is not connected")),
        }
    }

    fn read(
        &self,
        client: Option<&Client>,
        request: DocumentRequest,
    ) -> Result<Document, OpenReadError> {
        if !request.uri.starts_with("file://") {
            use remuda::cluster::operator::browser::read_workspace_open_document;
            let bytes = match client {
                Some(client) => client.read_open_document(&request.uri),
                None => read_workspace_open_document(&request.uri, |op| self.workspace_request(op)),
            }
            .map_err(|error| OpenReadError {
                outcome: if error == DriveReadError::TooLarge {
                    Outcome::TooLarge
                } else {
                    Outcome::ReadFailed
                },
                message: error.to_string(),
            })?;
            return Ok(read(|_| Ok(bytes), request.uri.clone(), Some(request))?);
        }
        let Some(origin) = request.origin.as_ref() else {
            return Err(String::from("Document source is missing.").into());
        };
        let session = origin.session.clone();
        let instance = origin.instance_id.clone();
        let origin = match self {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local
                if origin.node == "local"
                    || remuda::cluster::membership::nodes::load()
                        .ok()
                        .flatten()
                        .is_some_and(|(local, _)| local.node_fp == origin.node) =>
            {
                FileLinkOrigin::LocalSession {
                    node: origin.node.clone(),
                    session,
                    instance,
                }
            }
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => FileLinkOrigin::ClusterPeer {
                peer: origin.node.clone(),
                session,
                instance,
            },
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(workspace) if workspace.source_node() == Some(&origin.node) => {
                FileLinkOrigin::BrowserPeer {
                    workspace: workspace.clone(),
                    session,
                    instance,
                }
            }
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Peer {
                via, fingerprint, ..
            } if fingerprint == &origin.node && matches!(via.as_ref(), Self::Paired(_)) => {
                let Self::Paired(drive) = via.as_ref() else {
                    unreachable!()
                };
                drive
                    .bind_document(origin)
                    .map(FileLinkOrigin::Paired)
                    .ok_or_else(|| String::from("Document source is not connected."))?
            }
            Self::Peer { fingerprint, .. } if fingerprint == &origin.node => {
                FileLinkOrigin::WorkspacePeer {
                    connection: self.clone(),
                    peer: fingerprint.clone(),
                    session,
                    instance,
                }
            }
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(drive) => drive
                .bind_document(origin)
                .map(FileLinkOrigin::Paired)
                .ok_or_else(|| String::from("Document source is not connected."))?,
            _ => return Err(String::from("Document source is not connected.").into()),
        };
        let Some(remuda_client_core::terminal_links::Target::File(url)) =
            remuda_client_core::terminal_links::Target::parse(&request.uri)
        else {
            return Err(String::from("Invalid source file URI.").into());
        };
        let mut document = read_linked_file(url, origin)?;
        document.uri.clone_from(&request.uri);
        document.request = Some(request);
        Ok(document)
    }
}

#[derive(Clone)]
struct DocumentAccess {
    connection: DeliveryConnection,
    client: Option<Arc<Client>>,
    poll_gate: Arc<std::sync::Mutex<()>>,
}

impl DocumentAccess {
    fn new(connection: DeliveryConnection, client: Option<Client>) -> Self {
        Self {
            connection,
            client: client.map(Arc::new),
            poll_gate: Arc::default(),
        }
    }

    fn embedded(&self) -> bool {
        match &self.connection {
            #[cfg(any(test, not(target_os = "android")))]
            DeliveryConnection::Unsupported => false,
            _ => true,
        }
    }

    fn subscribes(&self) -> bool {
        self.client.is_some()
            || (!cfg!(test)
                && match &self.connection {
                    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
                    DeliveryConnection::Local => true,
                    #[cfg(any(test, not(target_os = "android")))]
                    DeliveryConnection::Ssh(_) => true,
                    #[cfg(any(target_os = "ios", target_os = "android"))]
                    DeliveryConnection::Paired(drive) => drive.is_operator(),
                    _ => false,
                })
    }

    fn local_tasks(&self) -> bool {
        #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
        return matches!(self.drive_source(), Some(DriveSource::Local));
        #[cfg(all(not(test), any(target_os = "ios", target_os = "android")))]
        false
    }

    fn drive_source(&self) -> Option<DriveSource> {
        if let Some(client) = &self.client {
            return Some(DriveSource::Remote(client.clone()));
        }
        match &self.connection {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            DeliveryConnection::Local => Some(DriveSource::Local),
            #[cfg(any(test, not(target_os = "android")))]
            DeliveryConnection::Ssh(_) => Some(DriveSource::Workspace(self.connection.clone())),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            DeliveryConnection::Paired(drive) => Some(DriveSource::Paired(drive.clone())),
            _ => None,
        }
    }

    fn terminal_origin(&self, selection: Option<&Selection>) -> FileLinkOrigin {
        let Some(selection) = selection else {
            return FileLinkOrigin::Unavailable;
        };
        let peer = selection.peer.as_deref();
        let name = &selection.name;
        let id = &selection.instance;
        match (&self.connection, peer) {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            (DeliveryConnection::Local, None) => FileLinkOrigin::Local,
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            (DeliveryConnection::Local, Some(peer)) => FileLinkOrigin::ClusterPeer {
                peer: peer.to_owned(),
                session: name.clone(),
                instance: id.clone(),
            },
            #[cfg(any(test, not(target_os = "android")))]
            (DeliveryConnection::Ssh(workspace), None) => FileLinkOrigin::BrowserPeer {
                workspace: workspace.clone(),
                session: name.clone(),
                instance: id.clone(),
            },
            #[cfg(any(test, not(target_os = "android")))]
            (DeliveryConnection::Ssh(_), Some(peer)) => FileLinkOrigin::WorkspacePeer {
                connection: self.peer_connection(peer.to_owned()),
                peer: peer.to_owned(),
                session: name.clone(),
                instance: id.clone(),
            },
            #[cfg(any(target_os = "ios", target_os = "android"))]
            (DeliveryConnection::Paired(drive), Some(node)) => drive
                .bind(Some(node), name, id)
                .map_or(FileLinkOrigin::Unavailable, FileLinkOrigin::Paired),
            _ => FileLinkOrigin::Unavailable,
        }
    }

    fn peer_connection(&self, fingerprint: String) -> DeliveryConnection {
        DeliveryConnection::Peer {
            via: Arc::new(self.connection.clone()),
            fingerprint,
            poll_gate: self.poll_gate.clone(),
        }
    }
}

impl DocumentSource for DocumentAccess {
    type Document = Document;

    fn poll(&self, instance: &str) -> std::io::Result<Option<DocumentRequest>> {
        self.poll_excluding(instance, &[])
    }

    fn poll_excluding(
        &self,
        instance: &str,
        in_flight: &[DocumentRequest],
    ) -> std::io::Result<Option<DocumentRequest>> {
        match &self.client {
            Some(client) => client
                .send(&Operation::Poll {
                    instance: instance.to_owned(),
                })
                .map(Reply::into_polled_document)
                .map_err(std::io::Error::other),
            None => wire::poll_excluding(instance, in_flight, |operation| {
                self.connection.workspace_request(operation)
            }),
        }
    }

    fn finish(&self, instance: &str, receipt: Receipt) -> std::io::Result<()> {
        match &self.client {
            Some(client) => {
                let (request, outcome) = receipt;
                client
                    .send(&Operation::Finish {
                        instance: instance.to_owned(),
                        request,
                        outcome,
                    })
                    .map_err(std::io::Error::other)
                    .and_then(Reply::confirm_receipt)
            }
            None => wire::finish(instance, receipt, |operation| {
                self.connection.workspace_request(operation)
            }),
        }
    }

    fn read(&self, request: DocumentRequest) -> Result<Document, Outcome> {
        let id = request.id.clone();
        self.connection
            .read(self.client.as_deref(), request)
            .map_err(|error| {
                eprintln!("remuda: Open Document {}: {}", id, error.message);
                error.outcome
            })
    }

    fn discover(&self) -> std::io::Result<Vec<String>> {
        if self.client.is_some() {
            return Ok(Vec::new());
        }
        wire::peers(|operation| self.connection.workspace_request(operation))
    }

    fn peer(&self, fingerprint: String) -> Option<Self> {
        Some(Self {
            connection: self.peer_connection(fingerprint),
            client: None,
            poll_gate: self.poll_gate.clone(),
        })
    }
}

fn read_linked_file(url: url::Url, origin: FileLinkOrigin) -> Result<Document, String> {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    use std::io::Read as _;
    let (source_node, bytes) = match origin {
        #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
        FileLinkOrigin::Local => {
            let path = url.to_file_path().map_err(|_| "Invalid local file path")?;
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NONBLOCK);
            }
            if !std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                return Err("The link does not point to a readable regular file.".into());
            }
            let file = options.open(path).map_err(|error| error.to_string())?;
            if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
                return Err("The link does not point to a regular file.".into());
            }
            let mut bytes = Vec::new();
            file.take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| error.to_string())?;
            if bytes.len() > 1024 * 1024 {
                return Err("The linked file exceeds the 1 MiB preview limit.".into());
            }
            (None, bytes)
        }
        #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
        FileLinkOrigin::LocalSession {
            node,
            session,
            instance,
        } => {
            let socket = remuda_client_core::ipc::socket_path("default");
            let bytes = remuda::cluster::operator::browser::read_session_file_using(
                &session,
                &instance,
                url.as_str(),
                |request| remuda::connection::local::request(&socket, &request),
            )
            .map_err(|error| error.to_string())?;
            (Some(node), bytes)
        }
        #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
        FileLinkOrigin::ClusterPeer {
            peer,
            session,
            instance,
        } => {
            let bytes = remuda::cluster::operator::browser::read_cluster_session_file(
                &peer,
                &session,
                &instance,
                url.as_str(),
            )
            .map_err(|error| error.to_string())?;
            (Some(peer), bytes)
        }
        #[cfg(any(test, not(target_os = "android")))]
        FileLinkOrigin::BrowserPeer {
            workspace,
            session,
            instance,
        } => {
            let bytes = remuda::cluster::operator::browser::read_session_file_using(
                &session,
                &instance,
                url.as_str(),
                |request| workspace.request(&request),
            )
            .map_err(|error| error.to_string())?;
            let source = workspace
                .source_node()
                .unwrap_or_else(|| workspace.destination());
            (Some(source.to_owned()), bytes)
        }
        FileLinkOrigin::WorkspacePeer {
            connection,
            peer,
            session,
            instance,
        } => {
            use remuda_core::protocol::{Request, WorkspaceDocumentOp};
            let DeliveryConnection::Peer { via, .. } = connection else {
                return Err(String::from("Document source is not connected."));
            };
            let bytes = remuda::cluster::operator::browser::read_session_file_using(
                &session,
                &instance,
                url.as_str(),
                |request| {
                    let Request::ReadSessionFile {
                        name,
                        instance_id,
                        uri,
                        offset,
                        revision,
                    } = request
                    else {
                        return Err(std::io::Error::other("unexpected session file request"));
                    };
                    via.request(&Request::WorkspacePeerDocument {
                        peer: peer.clone(),
                        operation: WorkspaceDocumentOp::ReadSessionChunk {
                            name,
                            instance_id,
                            uri,
                            offset,
                            revision,
                        },
                    })
                },
            )
            .map_err(|error| error.to_string())?;
            (Some(peer), bytes)
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        FileLinkOrigin::Paired(transport) => (
            Some(transport.source_node().to_owned()),
            transport
                .read_session_file(url.as_str())
                .map_err(|error| error.to_string())?,
        ),
        FileLinkOrigin::Unavailable => return Err("No file access to the session's host.".into()),
    };
    let mut document = decode_document(url.path(), url.to_string(), bytes, None);
    document.source_node = source_node;
    Ok(document)
}

fn document_filename(uri: &str) -> String {
    let name = if let Ok(uri) = remuda_core::drive::VfsUri::parse(uri) {
        uri.path.rsplit('/').next().map(str::to_owned)
    } else {
        url::Url::parse(uri)
            .ok()
            .filter(|url| url.scheme() == "file")
            .and_then(|url| {
                let segment = url.path_segments()?.next_back()?;
                remuda_client_core::terminal_links::decoded_path(std::iter::once(segment))
            })
    };
    download::safe_filename(&name.unwrap_or_default())
}

fn read(
    load: impl FnOnce(&str) -> Result<Vec<u8>, String>,
    uri: String,
    request: Option<DocumentRequest>,
) -> Result<Document, String> {
    let path = remuda_core::drive::VfsUri::parse(&uri)
        .map_err(|error| error.to_string())?
        .path;
    let bytes = load(&uri)?;
    Ok(decode_document(&path, uri, bytes, request))
}

fn decode_document(
    path: &str,
    uri: String,
    bytes: Vec<u8>,
    request: Option<DocumentRequest>,
) -> Document {
    let revision = remuda::drive::store::sha256_hex(&bytes);
    decode_document_at(path, uri, bytes, request, revision)
}

fn decode_document_at(
    path: &str,
    uri: String,
    bytes: Vec<u8>,
    request: Option<DocumentRequest>,
    revision: String,
) -> Document {
    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    let web_page = web::prepare(path, &bytes).ok().map(Arc::new);
    let media = browser_media::decode(path, &bytes).unwrap_or_else(|reason| {
        browser_media::Document::without_preview(document_filename(&uri), reason)
    });
    let original: Arc<[u8]> = Arc::from(bytes);
    // The same Drive URI can resolve to different content on different nodes.
    let source_node = request
        .as_ref()
        .and_then(|request| request.origin.as_ref())
        .map(|origin| origin.node.clone());
    Document {
        uri,
        fragment: None,
        source_node,
        revision,
        media,
        original,
        request,
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        web_page,
    }
}

fn tab(id: &'static str, label: &'static str, selected: bool) -> Tab {
    Tab::new(id)
        .debug_selector(move || id.into())
        .selected(selected)
        .styles(|style| {
            style.selected(|style| {
                style
                    .bg(rgb(theme().doc_selected))
                    .text_color(rgb(theme().on_selected))
            })
        })
        .px_2()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .hover(|d| {
            d.bg(rgb(theme().doc_hover))
                .text_color(rgb(theme().on_selected))
        })
        .focus_visible(|d| {
            d.bg(rgb(theme().doc_hover))
                .text_color(rgb(theme().on_selected))
        })
        .child(label)
}

pub(crate) fn pane_layout_button(id: &'static str, maximized: bool) -> Button {
    if maximized {
        icon_button(id, IconName::Minimize, "Restore split")
    } else {
        icon_button(id, IconName::Maximize, "Maximize pane")
    }
}

pub(crate) fn icon_button(id: &'static str, icon: IconName, label: &'static str) -> Button {
    styled_action_button(Button::new(id).debug_selector(move || id.into()))
        .flex_none()
        .accessibility_label(label)
        .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(label.into())).into())
        .child(icon)
}

fn action_button(id: &'static str, label: &'static str) -> Button {
    styled_action_button(Button::new(id).debug_selector(move || id.into())).child(label)
}

fn styled_action_button(button: Button) -> Button {
    button
        .px_2()
        .py_1()
        .rounded_sm()
        .line_height(gpui::TextStyle::default().line_height)
        .cursor_pointer()
        .styles(|style| style.disabled(|style| style.opacity(0.55)))
        .hover(|d| {
            d.bg(rgb(theme().doc_hover))
                .text_color(rgb(theme().on_selected))
        })
        .focus_visible(|d| {
            d.bg(rgb(theme().doc_hover))
                .text_color(rgb(theme().on_selected))
        })
}

fn drive_icon(entry: &DriveEntry) -> IconName {
    if entry.is_directory {
        return IconName::Folder;
    }
    match entry
        .name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("md" | "txt" | "rst") => IconName::FileText,
        Some("html" | "htm" | "css" | "js" | "json") => IconName::FileCode,
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tiff" | "svg") => {
            IconName::FileImage
        }
        _ => IconName::File,
    }
}

fn drive_file_size(size: u64) -> String {
    if size >= 1024 * 1024 {
        format!("{:.1} MiB", size as f64 / (1024. * 1024.))
    } else if size >= 1024 {
        format!("{:.1} KiB", size as f64 / 1024.)
    } else {
        format!("{size} B")
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .when(selected, |d| {
            d.bg(rgb(theme().doc_selected))
                .text_color(rgb(theme().on_selected))
        })
        .hover(|d| {
            d.bg(rgb(theme().doc_hover))
                .text_color(rgb(theme().on_selected))
        })
        .child(label.into())
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = Self::wide(window)
            && self.has_document()
            && self.terminal.is_some()
            && self.split_requested();
        let has_unseen = self.unseen_document();
        let layout_controls = Self::wide(window) && self.has_document() && self.terminal.is_some();
        let available = f32::from(window.viewport_size().width) - SIDEBAR_WIDTH;
        let (terminal_width, document_width) = if wide {
            self.document_split.widths(available)
        } else {
            self.document_split.stop();
            (available, available)
        };
        let mut content = div().flex().flex_1().min_w_0().min_h_0().flex_col().when(
            !Self::wide(window),
            |content| {
                content.child(
                    Tabs::new("browser-content-tabs")
                        .flex()
                        .gap_2()
                        .p_2()
                        .bg(rgb(theme().doc_bar))
                        .child(
                            tab("terminal-tab", "Terminal", self.active == Content::Terminal)
                                .debug_selector(|| "browser-terminal-tab".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.select_terminal(cx);
                                    this.focus.focus(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            tab(
                                "document-tab",
                                if has_unseen {
                                    "Document •"
                                } else {
                                    "Document"
                                },
                                self.active == Content::Document,
                            )
                            .debug_selector(|| "browser-document-tab".into())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.select_document(window, cx);
                                    cx.notify();
                                },
                            )),
                        ),
                )
            },
        );
        if wide {
            let terminal = self.terminal_with_layout(layout_controls, cx);
            let document = self.document_panel(
                document_width,
                self.document_split.dragging(),
                layout_controls,
                cx,
            );
            content = content.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .min_h_0()
                            .w(px(terminal_width))
                            .flex_none()
                            .child(terminal),
                    )
                    .child(self.document_split.divider().on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                            this.document_split
                                .start(f32::from(event.position.x), available);
                            this.hide_native_document(cx);
                            cx.notify();
                        }),
                    ))
                    .child(document),
            );
        } else if self.showing_document() {
            content = content.child(self.document_panel(
                document_width,
                self.document_split.dragging(),
                layout_controls,
                cx,
            ));
        } else {
            self.hide_native_document(cx);
            content = content.child(self.terminal_with_layout(layout_controls, cx));
        }
        div()
            .flex()
            .size_full()
            .relative()
            .when(self.platform.inset_workspace, |root| {
                let visible = self.platform.viewport(window);
                let top = visible.origin.y;
                let bottom = window.viewport_size().height - visible.bottom();
                root.pt(top).pb(bottom)
            })
            .text_color(rgb(theme().doc_ink))
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    if this.document_split.mouse_move(event, available) {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.document_split.stop() {
                        cx.notify();
                    }
                }),
            )
            // Leave the PTY's plain Tab and Shift+Tab handling intact.
            .capture_key_down(|event, window, cx| {
                crate::widgets::workspace_tab_navigation(event, window, cx, true)
            })
            .on_key_down(|event, window, cx| {
                crate::widgets::workspace_tab_navigation(event, window, cx, false)
            })
            .child(self.sidebar(cx))
            .child(content)
            .when_some(self.drive_status(window, self.platform), |root, status| {
                root.child(status)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_file_link_reads_a_document_without_falling_back_for_remote_sessions() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("linked file.md");
        std::fs::write(&source, "# Linked document").unwrap();
        let uri = url::Url::from_file_path(source).unwrap();
        let local = DocumentAccess::new(DeliveryConnection::Local, None);
        let disconnected = DocumentAccess::new(DeliveryConnection::Unsupported, None);
        let local_selection = Selection {
            peer: None,
            name: "session".into(),
            instance: "instance".into(),
        };
        let document =
            read_linked_file(uri.clone(), local.terminal_origin(Some(&local_selection))).unwrap();
        assert_eq!(document.media.title, "Linked document");
        assert!(
            read_linked_file(uri, disconnected.terminal_origin(Some(&local_selection))).is_err()
        );
        let peer_selection = Selection {
            peer: Some("peer".into()),
            ..local_selection
        };
        assert!(matches!(
            local.terminal_origin(Some(&peer_selection)),
            FileLinkOrigin::ClusterPeer { peer, session, instance }
                if peer == "peer" && session == "session" && instance == "instance"
        ));
        assert!(matches!(
            local.terminal_origin(None),
            FileLinkOrigin::Unavailable
        ));
    }

    #[test]
    fn refresh_reloads_visible_folders_and_uses_fresh_pagination() {
        let folder = "remuda:///folder".to_owned();
        let removed = "remuda:///gone".to_owned();
        let new_file = "remuda:///folder/new.md".to_owned();
        let entry = |uri: &str, is_directory| DriveEntry {
            name: uri.rsplit('/').next().unwrap().into(),
            uri: uri.into(),
            is_directory,
            size: None,
        };
        let plan = vec![
            RefreshDirectory {
                directory: None,
                parent: None,
                loaded_entries: 2,
            },
            RefreshDirectory {
                directory: Some(folder.clone()),
                parent: None,
                loaded_entries: 1,
            },
            RefreshDirectory {
                directory: Some(removed.clone()),
                parent: None,
                loaded_entries: 1,
            },
        ];
        let listings = refresh_drive(plan, |directory, after| {
            let (entries, next) = match (directory.as_deref(), after.as_deref()) {
                (None, None) => (vec![entry("remuda:///a.md", false)], Some("fresh".into())),
                (None, Some("fresh")) => (vec![entry(&folder, true)], None),
                (Some(uri), None) if uri == folder => (vec![entry(&new_file, false)], None),
                other => panic!("unexpected refresh request {other:?}"),
            };
            Ok(DriveListing {
                directory,
                entries,
                complete: next.is_none(),
                next,
            })
        })
        .unwrap();
        assert_eq!(listings[&None].entries.len(), 2);
        assert!(listings[&None].complete);
        assert_eq!(listings[&Some(folder)].entries[0].uri, new_file);
        assert!(!listings.contains_key(&Some(removed)));
    }

    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    #[test]
    fn drive_and_bus_preserve_html_for_native_preview() {
        let html = b"<title>Document</title><p id='counter'>0</p>";
        let uri = "remuda:///pilot/example.html";
        let request = DocumentRequest {
            id: "example".into(),
            uri: uri.into(),
            origin: None,
        };
        for source in [None, Some(request)] {
            let result = read(|_| Ok(html.to_vec()), uri.into(), source.clone()).unwrap();
            assert_eq!(
                result.web_page.as_ref().map(|page| page.bytes.as_slice()),
                Some(html.as_slice())
            );
            assert_eq!(result.request, source);
        }
    }

    #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
    #[test]
    fn native_preview_retains_html_that_exceeds_the_reader_limit() {
        let start = "<html><p>Plan</p><!--";
        let end = "--></html>";
        let html = format!(
            "{start}{}{end}",
            "a".repeat(10_000_000 - start.len() - end.len())
        );
        let uri = "remuda:///pilot/large.html";
        assert!(browser_media::decode("large.html", html.as_bytes()).is_err());
        let document = read(|_| Ok(html.as_bytes().to_vec()), uri.into(), None).unwrap();
        assert_eq!(
            document.web_page.as_ref().map(|page| page.bytes.as_slice()),
            Some(html.as_bytes())
        );
        assert!(document.media.unavailable_reason().is_some());
    }

    #[gpui::test]
    #[ignore = "launched by the isolated two-listener document acceptance"]
    fn daemonless_receipt_acceptance(cx: &mut gpui::TestAppContext) {
        let client = Client::from_env()
            .unwrap()
            .expect("isolated Browser credentials");
        cx.update(|app| {
            let bounds = Bounds::centered(None, gpui::size(px(1000.), px(650.)), app);
            open(app, bounds, "fixture".into(), Some(client));
        });
        let end = Instant::now() + Duration::from_secs(45);
        while Instant::now() < end {
            cx.background_executor
                .advance_clock(Duration::from_millis(120));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[gpui::test]
    #[ignore = "launched by the isolated session workdir Browser acceptance"]
    fn daemonless_workdir_receipt_acceptance(cx: &mut gpui::TestAppContext) {
        cx.update(crate::widgets::init_kit);
        let workspace = crate::connection::ssh::SshWorkspace::connect("fixture").unwrap();
        let client = Client::from_env().unwrap().unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let browser = Browser::ssh(workspace, Some(client), focus, cx);
            // GPUI's test window can paint the Reader but does not host a visible OS WebView.
            #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
            let browser = {
                let mut browser = browser;
                browser.native_source = None;
                browser
            };
            browser
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));
        let end = Instant::now() + Duration::from_secs(40);
        while Instant::now() < end {
            cx.background_executor
                .advance_clock(Duration::from_millis(120));
            cx.run_until_parked();
            view.update_in(cx, |browser, window, cx| {
                browser.tick(window, cx);
                if let Some(tab) = browser.document_tab() {
                    assert_eq!(browser.document_tabs.len(), 1);
                    assert_eq!(tab.document.media.title, "GUI project preview");
                }
            });
            cx.update(|window, app| window.draw(app).clear(app));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn document(request: Option<DocumentRequest>) -> Document {
        read(
            |_| Ok(b"# Design plan\n\nMake it readable.".to_vec()),
            "remuda:///pilot/plan.md".into(),
            request,
        )
        .unwrap()
    }

    #[gpui::test]
    fn multi_origin_documents_keep_their_own_tabs_and_paint_receipts(
        cx: &mut gpui::TestAppContext,
    ) {
        use remuda_core::protocol::BrowserDocumentOrigin;

        cx.update(crate::widgets::init_kit);
        let (loaded, documents) = mpsc::sync_channel(1);
        let (displayed, receipts) = mpsc::channel();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut browser = Browser::new(
                String::new(),
                DocumentAccess::new(DeliveryConnection::Unsupported, None),
                None,
                Screen::default(),
                cx.focus_handle(),
                cx,
            );
            browser.documents = documents;
            browser.displayed = displayed;
            browser.maximized = Some(Content::Terminal);
            browser
        });
        cx.simulate_resize(gpui::size(px(600.), px(500.)));
        let publication = |node: &str| DocumentRequest {
            id: "same-id".into(),
            uri: "remuda:///pilot/plan.md".into(),
            origin: Some(BrowserDocumentOrigin {
                node: node.into(),
                session: "publisher".into(),
                instance_id: "publisher-instance".into(),
            }),
        };
        let alpha = publication("alpha");
        let beta = publication("beta");
        for (request, title) in [(&alpha, "Alpha's plan"), (&beta, "Beta's plan")] {
            let doc = read(
                |_| Ok(format!("# {title}\n").into_bytes()),
                request.uri.clone(),
                Some(request.clone()),
            )
            .unwrap();
            loaded.send(doc).unwrap();
            view.update_in(cx, |browser, window, cx| browser.tick(window, cx));
            assert!(
                receipts.try_recv().is_err(),
                "hidden document has no paint receipt"
            );
        }
        view.update_in(cx, |browser, window, cx| {
            assert_eq!(browser.document_tabs.len(), 2);
            browser.switch_document_tab(1, cx);
            browser.select_document(window, cx);
            cx.notify();
        });
        assert!(cx.debug_bounds("browser-document-body").is_some());
        assert_eq!(receipts.try_recv().unwrap(), (beta, Outcome::Displayed));
        assert!(receipts.try_recv().is_err());
        view.update_in(cx, |browser, _, cx| {
            browser.switch_document_tab(0, cx);
            assert_eq!(
                browser.document_tab().unwrap().document.media.title,
                "Alpha's plan"
            );
            cx.notify();
        });
        assert_eq!(receipts.try_recv().unwrap(), (alpha, Outcome::Displayed));
        assert!(receipts.try_recv().is_err());
    }

    #[test]
    fn binary_conversation_attachment_keeps_the_original_for_download() {
        let bytes = vec![0xff, 0xfe, 0xfd, 0x00];
        let hash = remuda::drive::store::sha256_hex(&bytes);
        let uri = format!("remuda:///conversation-attachments/{hash}/artifact.bin");
        let document = read(|_| Ok(bytes.clone()), uri, None).unwrap();
        assert_eq!(document.original.as_ref(), bytes);
    }

    #[test]
    fn files_without_preview_keep_the_original_for_download() {
        let archive = b"PK\x03\x04\0archive".to_vec();
        let readable_pdf = b"%PDF-1.0\n1 0 obj\n<<>>\nendobj\n%%EOF".to_vec();
        let large_text = vec![b'a'; 1024 * 1024 + 1];
        for (name, bytes) in [
            ("archive.zip", archive),
            ("report.pdf", readable_pdf),
            ("large.txt", large_text),
        ] {
            let uri = format!("remuda:///pilot/{name}");
            let document = read(|_| Ok(bytes.clone()), uri, None).unwrap();
            assert_eq!(document.media.title, name);
            assert_eq!(document.original.as_ref(), bytes);
            assert!(document.media.unavailable_reason().is_some());
            #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
            assert!(document.web_page.is_none());
        }
        assert_eq!(
            document_filename("file:///home/operator/design%20notes.pdf"),
            "design notes.pdf",
        );
        assert_eq!(
            document_filename("file:///C:/Work/design%20notes.pdf"),
            "design notes.pdf",
        );
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[gpui::test]
    fn unavailable_preview_saves_before_opening_in_the_host(cx: &mut gpui::TestAppContext) {
        const BYTES: &[u8] = b"%PDF-1.0\n%%EOF";
        cx.update(|app| {
            crate::widgets::init_kit(app);
            app.set_global(download::DownloadOpener(|path| {
                assert_eq!(std::fs::read(path).unwrap(), BYTES);
                std::fs::write(path.with_extension("opened"), b"opened").unwrap();
                Err("No associated app".into())
            }));
        });
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            Browser::new(
                String::new(),
                DocumentAccess::new(DeliveryConnection::Unsupported, None),
                None,
                Screen::default(),
                focus,
                cx,
            )
        });
        view.update_in(cx, |browser, window, cx| {
            let doc = read(
                |_| Ok(BYTES.to_vec()),
                "remuda:///pilot/report.pdf".into(),
                None,
            )
            .unwrap();
            browser.open_document(doc, true, window, cx);
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(320.), px(480.)));
        cx.run_until_parked();
        let panel = cx.debug_bounds("document-without-preview").unwrap();
        let scroll = cx.debug_bounds("browser-document-scroll").unwrap();
        let save = cx.debug_bounds("download-original-file").unwrap();
        assert!(
            scroll.contains(&save.center()),
            "{scroll:?} {panel:?} {save:?}"
        );
        let click_open = |cx: &mut gpui::VisualTestContext| {
            let open = cx.debug_bounds("download-and-open-file").unwrap();
            let scroll = cx.debug_bounds("browser-document-scroll").unwrap();
            assert!(scroll.contains(&open.center()), "{scroll:?} {open:?}");
            cx.simulate_mouse_move(open.center(), None, gpui::Modifiers::none());
            cx.simulate_click(open.center(), gpui::Modifiers::none());
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.pdf");

        cx.simulate_mouse_move(save.center(), None, gpui::Modifiers::none());
        cx.simulate_click(save.center(), gpui::Modifiers::none());
        assert!(
            view.read_with(cx, |browser, _| browser.download_pending),
            "the download button was not clicked: {scroll:?} {panel:?} {save:?}"
        );
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        assert_eq!(std::fs::read(&path).unwrap(), BYTES);
        assert!(!path.with_extension("opened").exists());

        click_open(cx);
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert!(!path.with_extension("opened").exists());

        let executable = path.with_extension("CMD");
        click_open(cx);
        cx.simulate_new_path_selection(|_| Some(executable.clone()));
        cx.run_until_parked();
        assert_eq!(std::fs::read(executable).unwrap(), BYTES);
        assert!(!path.with_extension("opened").exists());

        click_open(cx);
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        assert!(path.with_extension("opened").exists());
        view.read_with(cx, |browser, _| {
            assert!(!browser.download_pending);
            assert!(browser
                .download_status
                .as_ref()
                .unwrap()
                .starts_with("Could not open the saved file"));
            assert!(browser
                .download_status
                .as_ref()
                .unwrap()
                .ends_with("No associated app"));
        });
    }

    #[gpui::test]
    fn terminal_web_confirmation_can_cancel_without_leaving_the_workspace(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            let mut browser = Browser::local(None, focus, cx);
            browser.confirm_web = true;
            browser
        });
        let handler = Browser::terminal_link_handler(view.downgrade(), None);
        cx.update(|window, app| handler("https://example.org/", window, app));
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
    }

    #[gpui::test]
    fn drive_open_policy_pins_focus_to_the_foreground_request(cx: &mut gpui::TestAppContext) {
        let path = tempfile::tempdir().unwrap();
        let policy = path.path().join("drive.lua");
        let (actions, commands) = mpsc::sync_channel(3);
        let (loaded, results) = mpsc::channel();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            let mut browser = Browser::local(None, focus, cx);
            browser.drive_open_policy =
                remuda::workspace::presentation_policy::Policy::new(Some(policy.clone()));
            browser.drive = Some(Drive::with_workers(
                actions.clone(),
                std::array::from_fn(|_| actions.clone()),
                results,
            ));
            browser
        });
        cx.simulate_resize(gpui::size(px(1200.), px(650.)));
        let uri = "remuda:///fixture/document.md";
        let result =
            || read(|_| Ok(b"# Document".to_vec()), uri.into(), None).map(DriveResult::document);

        view.update_in(cx, |browser, window, cx| {
            browser.drive_focus.focus(window, cx);
            std::fs::write(&policy, "return 'document.focus'").unwrap();
            browser.visit_document(uri.into(), None, true, None);
            let (focused, _) = commands.try_recv().unwrap();

            std::fs::write(&policy, "return 'default'").unwrap();
            loaded.send((focused, result())).unwrap();
            assert!(browser.tick(window, cx) == DriveOpen::FocusDocument);
            assert!(browser.document_focus.is_focused(window));
            assert!(browser.split_requested());

            browser.drive_focus.focus(window, cx);
            browser.visit_document(uri.into(), None, true, None);
            let (native, _) = commands.try_recv().unwrap();
            loaded.send((native, result())).unwrap();
            assert!(browser.tick(window, cx) == DriveOpen::Sidebar);
            assert!(browser.drive_focus.is_focused(window));

            std::fs::write(&policy, "return 'document.focus'").unwrap();
            browser.visit_document(uri.into(), None, true, None);
            let (stale, _) = commands.try_recv().unwrap();
            browser.visit_document(uri.into(), None, false, None);
            let (newer, _) = commands.try_recv().unwrap();
            loaded.send((newer, Err("Read refused".into()))).unwrap();
            loaded.send((stale, result())).unwrap();
            assert!(!browser.tick(window, cx).opened());
            assert!(browser.drive_focus.is_focused(window));

            std::fs::write(
                &policy,
                "if event.from_sidebar then return 'document.only' end",
            )
            .unwrap();
            browser.visit_document(uri.into(), None, true, None);
            let (only, _) = commands.try_recv().unwrap();
            loaded.send((only, result())).unwrap();
            assert!(browser.tick(window, cx) == DriveOpen::FocusDocument);
            assert!(browser.maximized == Some(Content::Document));
            browser.toggle_pane(Content::Document, window, cx);
            browser.drive_focus.focus(window, cx);
            let other = "remuda:///fixture/review.md";
            assert!(browser.open_review_link(other));
            let (review, _) = commands.try_recv().unwrap();
            let review_result = || {
                read(|_| Ok(b"# Review".to_vec()), other.into(), None).map(DriveResult::document)
            };
            loaded.send((review, review_result())).unwrap();
            assert!(browser.tick_with_review(window, cx, None) == DriveOpen::None);
            assert!(browser
                .document_tabs
                .iter()
                .all(|tab| tab.document.uri != other));

            assert!(browser.open_review_link(other));
            let (refused, _) = commands.try_recv().unwrap();
            loaded.send((refused, Err("Denied".into()))).unwrap();
            assert!(matches!(
                browser.tick_with_review(window, cx, Some(&ReviewPresentation::default())),
                DriveOpen::ReviewFailed(error) if error == "Denied"
            ));
            assert!(browser
                .document_tabs
                .iter()
                .all(|tab| tab.document.uri != other));
        });
    }

    #[test]
    fn blocked_file_reader_leaves_the_other_reader_available() {
        let (started, slow_started) = mpsc::sync_channel(1);
        let (release, blocked) = mpsc::channel();
        let blocked = Arc::new(std::sync::Mutex::new(blocked));
        let timeout = Duration::from_secs(5);
        let mut drive = Drive::with_reader(move |action| {
            let DriveAction::Open { uri, .. } = action else {
                unreachable!()
            };
            if uri.ends_with("/slow.md") {
                started.send(()).unwrap();
                blocked.lock().unwrap().recv_timeout(timeout).unwrap();
            }
            read(|_| Ok(b"# Example".to_vec()), uri, None).map(DriveResult::document)
        });
        let open = |name| DriveAction::Open {
            evidence: None,
            uri: format!("remuda:///pilot/{name}.md"),
            fragment: None,
            from_sidebar: true,
            drive_intent: DriveIntent::Native,
            review: false,
        };
        assert!(drive.send(open("slow")));
        slow_started.recv_timeout(timeout).unwrap();
        assert!(drive.send(open("fast")));
        assert!(!drive.send(open("third")));
        let (_, fast) = drive.results.recv_timeout(timeout).unwrap();
        assert!(matches!(fast, Ok(DriveResult::Document(doc)) if doc.uri.ends_with("/fast.md")));
        release.send(()).unwrap();
        let (_, slow) = drive.results.recv_timeout(timeout).unwrap();
        assert!(matches!(slow, Ok(DriveResult::Document(doc)) if doc.uri.ends_with("/slow.md")));
    }

    #[cfg(any(target_os = "macos", windows))]
    #[gpui::test]
    fn document_tab_tooltip_stays_above_native_preview(cx: &mut gpui::TestAppContext) {
        let executor = cx.executor();
        cx.update(crate::widgets::init_kit);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            Browser::new(
                String::new(),
                DocumentAccess::new(DeliveryConnection::Unsupported, None),
                None,
                Screen::default(),
                focus,
                cx,
            )
        });
        view.update_in(cx, |browser, window, cx| {
            let uri = "remuda:///planning/design review/next browser iteration with an unusually long document filename.html";
            let document = read(|_| Ok(b"<h1>Design review</h1>".to_vec()), uri.into(), None)
                .unwrap();
            browser.open_document(document, true, window, cx);
            browser.document_tab_mut().unwrap().native_preview.selected = true;
            cx.notify();
        });

        for width in [px(520.), px(1240.)] {
            cx.simulate_resize(gpui::size(width, px(480.)));
            let tab = cx.debug_bounds("document-tab-1").unwrap();
            let native_top = view
                .read_with(cx, |browser, _| browser.document_native_top.get())
                .expect("the native preview slot has been laid out");
            cx.simulate_mouse_move(tab.center(), None, gpui::Modifiers::none());
            cx.update(|window, app| {
                window.draw(app).clear(app);
                window.simulate_next_frame(app);
            });
            executor.advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            cx.update(|window, app| window.draw(app).clear(app));
            let tooltip = cx.debug_bounds("full-name-tooltip").unwrap();
            assert!(
                tooltip.top() >= px(0.) && tooltip.bottom() < native_top,
                "{tooltip:?}, native child starts at {native_top}"
            );
            assert!(
                tooltip.left() >= px(0.) && tooltip.right() <= width,
                "{tooltip:?}"
            );

            cx.simulate_mouse_move(
                gpui::point(tab.left(), native_top + px(12.)),
                None,
                gpui::Modifiers::none(),
            );
            assert!(cx.debug_bounds("full-name-tooltip").is_none());
        }
    }

    #[gpui::test]
    fn overflowing_document_tabs_show_a_draggable_scrollbar(cx: &mut gpui::TestAppContext) {
        cx.update(crate::widgets::init_kit);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            Browser::new(
                String::new(),
                DocumentAccess::new(DeliveryConnection::Unsupported, None),
                None,
                Screen::default(),
                focus,
                cx,
            )
        });
        cx.simulate_resize(gpui::size(px(520.), px(600.)));
        view.update_in(cx, |browser, window, cx| {
            browser.open_document(document(None), true, window, cx);
            cx.notify();
        });
        assert_eq!(
            view.read_with(cx, |browser, _| browser.document_tab_scroll.max_offset().x),
            px(0.)
        );

        view.update_in(cx, |browser, window, cx| {
            for index in 0..10 {
                let title = format!("# Design notes for workspace {index}");
                let uri = format!("remuda:///pilot/notes-{index}.md");
                let document = read(|_| Ok(title.as_bytes().to_vec()), uri, None).unwrap();
                browser.open_document(document, true, window, cx);
            }
            cx.notify();
        });
        let viewport = cx.debug_bounds("document-tabs-scroll").unwrap();
        let selected = cx.debug_bounds("document-tab-group-11").unwrap();
        let (offset, extent) = view.read_with(cx, |browser, _| {
            let scroll = &browser.document_tab_scroll;
            (scroll.offset().x, scroll.max_offset().x)
        });
        assert!(
            selected.left() >= viewport.left() && selected.right() <= viewport.right(),
            "selected {selected:?}, viewport {viewport:?}, offset {offset:?}, extent {extent:?}"
        );
        assert!(offset < px(0.));
        let start = cx
            .update(|window, _| {
                let scale = window.scale_factor();
                window
                    .painted_quads()
                    .into_iter()
                    .find(|quad| {
                        quad.background == rgb(theme().thumb_hover).into()
                            && quad.bounds.size.height == px(4.).scale(scale)
                            && quad.bounds.bottom() <= viewport.bottom().scale(scale)
                    })
                    .map(|thumb| {
                        let center = thumb.bounds.center();
                        gpui::point(px(center.x.as_f32() / scale), px(center.y.as_f32() / scale))
                    })
            })
            .expect("the overflowing strip paints a horizontal scrollbar thumb");
        let end = gpui::point(start.x - px(100.), start.y);
        let modifiers = gpui::Modifiers::none();
        cx.simulate_mouse_down(start, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_move(end, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_up(end, gpui::MouseButton::Left, modifiers);
        view.read_with(cx, |browser, _| {
            assert!(browser.document_tab_scroll.offset().x > offset);
            assert_eq!(browser.document_index, 10);
        });
    }

    #[gpui::test]
    fn drive_upload_picks_a_local_file_and_refreshes_the_selected_folder(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(crate::widgets::init_kit);
        let (actions, commands) = mpsc::sync_channel(1);
        let (reply, results) = mpsc::channel();
        let folder = "remuda:///design";
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut browser = Browser::local(None, cx.focus_handle(), cx);
            let mut drive = Drive::with_workers(
                actions.clone(),
                std::array::from_fn(|_| actions.clone()),
                results,
            );
            drive.listings.insert(
                None,
                DriveListing {
                    directory: None,
                    entries: vec![DriveEntry {
                        name: "design".into(),
                        uri: folder.into(),
                        is_directory: true,
                        size: None,
                    }],
                    complete: true,
                    next: None,
                },
            );
            drive.selected = Some(folder.into());
            browser.drive = Some(drive);
            browser.select_drive(window, cx);
            browser
        });
        let upload = cx.debug_bounds("drive-upload").unwrap();
        cx.simulate_click(upload.center(), gpui::Modifiers::none());
        assert!(cx.did_prompt_for_paths());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("design notes.md");
        std::fs::write(&file, b"Accepted by the node").unwrap();
        let path = file.clone();
        cx.simulate_path_prompt_response(move |options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec![path])
        });
        cx.run_until_parked();
        let (id, action) = commands.try_recv().unwrap();
        assert!(matches!(
            action,
            DriveAction::Upload { path, directory: Some(directory) }
                if directory == folder && path == file
        ));
        assert!(cx.debug_bounds("drive-status").is_some());
        reply.send((id, Ok(DriveResult::Uploaded))).unwrap();
        view.update_in(cx, |browser, window, cx| browser.tick(window, cx));
        let (_, action) = commands.try_recv().unwrap();
        assert!(matches!(action, DriveAction::Refresh(directories)
            if directories.iter().any(|item| item.directory.as_deref() == Some(folder))));
    }

    #[gpui::test]
    fn drive_and_bus_open_the_same_reader_across_layouts(cx: &mut gpui::TestAppContext) {
        let (actions, drive_commands) = mpsc::sync_channel(2);
        let (send_drive_result, results) = mpsc::channel();
        let (send_document, documents) = mpsc::sync_channel(1);
        let (displayed, receipt) = mpsc::channel();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Browser {
                _refresh_task: None,
                access: DocumentAccess::new(DeliveryConnection::Unsupported, None),
                platform: crate::platform::WorkspacePlatform::current(),
                destination: "pilot".into(),
                embedded: false,
                documents,
                displayed,
                document_tabs: Vec::new(),
                document_index: 0,
                document_tab_scroll: Default::default(),
                document_native_top: Default::default(),
                link_error: None,
                download_pending: false,
                download_status: None,
                active: Content::Terminal,
                show_drive: false,
                drive_picker_open: false,
                drive: Some(Drive::with_workers(
                    actions.clone(),
                    std::array::from_fn(|_| actions.clone()),
                    results,
                )),
                assets: None,
                #[cfg(any(
                    target_os = "macos",
                    windows,
                    target_os = "ios",
                    target_os = "android"
                ))]
                native_source: None,
                document_generation: 0,
                drive_scroll: Default::default(),
                last_input: None,
                document_split: Default::default(),
                terminal: None,
                screen: Screen::default(),
                terminal_scroll: Default::default(),
                terminal_selection: Default::default(),
                panel_bounds: Default::default(),
                viewport: Default::default(),
                focus,
                confirm_web: false,
                drive_open_policy: remuda::workspace::presentation_policy::Policy::new(None),
                document_focus: cx.focus_handle(),
                workspace_document_origin: None,
                review_split: None,
                drive_focus: cx.focus_handle(),
                split: false,
                maximized: None,
            }
        });
        cx.simulate_resize(gpui::size(px(800.), px(600.)));
        assert!(cx.debug_bounds("browser-terminal-tab").is_some());
        assert!(cx.debug_bounds("browser-document-tab").is_some());
        assert!(cx.debug_bounds("browser-document-body").is_none());
        cx.update(|window, app| window.draw(app).clear(app));
        cx.simulate_keystrokes("ctrl-tab end");
        assert!(view.read_with(cx, |browser, _| !browser.show_drive));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(view.read_with(cx, |browser, _| browser.show_drive));
        let (listing_id, listing) = drive_commands.try_recv().unwrap();
        assert!(matches!(listing, DriveAction::List(None)));
        let status = cx.debug_bounds("drive-status").unwrap();
        assert!(status.left() > px(SIDEBAR_WIDTH));
        assert!(status.bottom() > px(500.));
        send_drive_result
            .send((
                listing_id,
                Ok(DriveResult::Directory(
                    DriveListing {
                        directory: None,
                        entries: Vec::new(),
                        complete: true,
                        next: None,
                    },
                    false,
                )),
            ))
            .unwrap();
        view.update_in(cx, |browser, window, cx| browser.tick(window, cx));
        assert!(cx.debug_bounds("drive-status").is_none());
        let sessions = cx.debug_bounds("sessions-mode").unwrap();
        cx.simulate_click(sessions.center(), gpui::Modifiers::none());
        assert!(view.read_with(cx, |browser, _| !browser.show_drive));

        let request = DocumentRequest {
            id: "requested-plan".into(),
            uri: document(None).uri,
            origin: None,
        };
        let second_request = DocumentRequest {
            id: "also-requested-plan".into(),
            ..request.clone()
        };
        send_document
            .send(document(Some(request.clone())))
            .ok()
            .unwrap();
        view.update_in(cx, |browser, window, cx| {
            browser.last_input = Some(Instant::now());
            assert!(!browser.tick(window, cx).opened());
            assert!(browser.active == Content::Terminal);
            let tab = browser.document_tab().unwrap();
            assert_eq!(tab.pending_presentations, std::slice::from_ref(&request));
            let generation = tab.generation;
            let painted = tab.painted.clone();
            browser.acknowledge_document(generation.wrapping_sub(1), &painted);
            browser.acknowledge_document(generation, &Rc::new(Cell::new(false)));
            browser.document_tab_mut().unwrap().pending_presentations[0].uri =
                "remuda:///old".into();
            browser.acknowledge_document(generation, &painted);
            browser.document_tab_mut().unwrap().pending_presentations[0] = request.clone();
            for request in [second_request.clone(), second_request.clone()] {
                send_document.send(document(Some(request))).unwrap();
                assert!(!browser.tick(window, cx).opened());
                assert_eq!(browser.document_tabs.len(), 1);
            }
        });
        assert!(
            receipt.try_recv().is_err(),
            "hidden content cannot report displayed"
        );

        view.update_in(cx, |browser, _window, cx| {
            browser.show_drive = true;
            browser.screen =
                Screen::from_cells(vec![vec![remuda_core::session::agent::StyledCell {
                    text: "Design plan".into(),
                    hyperlink: Some(format!("{}#details", request.uri)),
                    ..Default::default()
                }]])
                .unwrap();
            cx.notify();
        });
        let link = cx.debug_bounds("terminal-link-0-0").unwrap();
        cx.simulate_click(link.center(), gpui::Modifiers::none());
        view.update_in(cx, |browser, window, cx| {
            let (id, action) = drive_commands.try_recv().unwrap();
            assert!(matches!(action,
                DriveAction::Open { ref uri, ref fragment, from_sidebar: false, .. }
                    if uri == &request.uri && fragment.as_deref() == Some("details")));
            send_drive_result
                .send((id, Ok(DriveResult::document(document(None)))))
                .ok()
                .unwrap();
            assert!(!browser.tick(window, cx).opened());
            assert!(browser.active == Content::Document);
            let tab = browser.document_tab().unwrap();
            assert_eq!(tab.document.uri, request.uri);
            #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
            assert_eq!(tab.native_preview.fragment.as_deref(), Some("details"));
            assert_eq!(browser.document_tabs.len(), 1);
        });
        assert!(cx.debug_bounds("browser-document-body").is_some());
        assert_eq!(
            receipt.try_recv().ok(),
            Some((request.clone(), Outcome::Displayed))
        );
        assert_eq!(
            receipt.try_recv().ok(),
            Some((second_request, Outcome::Displayed))
        );
        assert!(cx.debug_bounds("print-document").is_none());
        #[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
        {
            view.update_in(cx, |browser, _, cx| {
                browser.document_tab_mut().unwrap().native_preview.selected = true;
                cx.notify();
            });
            let print = cx.debug_bounds("print-document").unwrap();
            cx.simulate_click(print.center(), gpui::Modifiers::none());
            view.update_in(cx, |browser, _, cx| {
                assert_eq!(
                    browser.download_status.as_deref(),
                    Some("Wait for the document to finish loading.")
                );
                browser.document_tab_mut().unwrap().native_preview.selected = false;
                browser.download_status = None;
                cx.notify();
            });
        }
        let terminal = cx.debug_bounds("browser-terminal-tab").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("browser-document-body").is_none());
        cx.simulate_keystrokes("ctrl-shift-tab end space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert!(cx.debug_bounds("browser-document-body").is_some());
        assert!(
            receipt.try_recv().is_err(),
            "switching tabs cannot report a duplicate receipt"
        );

        cx.simulate_resize(gpui::size(px(1420.), px(720.)));
        view.update_in(cx, |browser, window, cx| {
            assert!(Browser::wide(window));
            assert_eq!(browser.document_tab().unwrap().document.uri, request.uri);
            cx.notify();
        });
        let document_bounds = cx.debug_bounds("browser-document-body").unwrap();
        assert!(
            document_bounds.size.width > px(1000.),
            "{document_bounds:?}"
        );

        view.update_in(cx, |browser, window, cx| {
            let markdown = (0..90)
                .map(|line| format!("Paragraph {line}\n\n"))
                .collect::<String>();
            browser.open_document(
                read(
                    |_| Ok(markdown.into_bytes()),
                    "remuda:///pilot/long.md".into(),
                    None,
                )
                .unwrap(),
                true,
                window,
                cx,
            );
            cx.notify();
        });
        let reader = cx.debug_bounds("browser-document-scroll").unwrap();
        cx.simulate_event(gpui::ScrollEvent {
            position: reader.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -6.)),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        assert!(cx.read(|app| view.read(app).document_tab().unwrap().scroll.offset().y < px(0.)));

        let folder = "remuda:///pilot/sub".to_owned();
        view.update_in(cx, |browser, window, cx| {
            browser.drive.as_mut().unwrap().listings.insert(
                None,
                DriveListing {
                    directory: Some("remuda:///pilot".into()),
                    entries: vec![DriveEntry {
                        name: "sub".into(),
                        uri: folder.clone(),
                        is_directory: true,
                        size: None,
                    }],
                    complete: true,
                    next: None,
                },
            );
            browser.select_drive(window, cx);
            cx.notify();
        });
        cx.simulate_keystrokes("down right");
        let (id, command) = drive_commands.try_recv().unwrap();
        assert!(matches!(command, DriveAction::List(Some(uri)) if uri == folder));
        send_drive_result
            .send((id, Err("Temporary failure".into())))
            .unwrap();
        view.update_in(cx, |browser, window, cx| browser.tick(window, cx));
        view.update(cx, |browser, cx| {
            browser.drive.as_mut().unwrap().directory.pending =
                Some((id, DriveAction::List(Some(folder.clone()))));
            cx.notify();
        });
        let retry = cx.debug_bounds("drive-retry").unwrap();
        cx.simulate_click(retry.center(), gpui::Modifiers::none());
        assert!(drive_commands.try_recv().is_err());
        view.update_in(cx, |browser, window, cx| {
            browser.drive.as_mut().unwrap().directory.pending = None;
            browser.drive_focus.focus(window, cx);
            cx.notify();
        });
        cx.simulate_keystrokes("tab enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        let (id, command) = drive_commands.try_recv().unwrap();
        assert!(drive_commands.try_recv().is_err());
        assert!(matches!(command, DriveAction::List(Some(uri)) if uri == folder));
        send_drive_result
            .send((
                id,
                Ok(DriveResult::Directory(
                    DriveListing {
                        directory: Some(folder.clone()),
                        entries: vec![DriveEntry {
                            name: "plan.md".into(),
                            uri: format!("{folder}/plan.md"),
                            is_directory: false,
                            size: Some(12),
                        }],
                        complete: true,
                        next: None,
                    },
                    false,
                )),
            ))
            .ok()
            .unwrap();
        view.update_in(cx, |browser, window, cx| browser.tick(window, cx));
        cx.simulate_keystrokes("down");
        assert!(cx.read(|app| {
            let drive = view.read(app).drive.as_ref().unwrap();
            drive.rows().len() == 2
                && drive.selected.as_deref() == Some("remuda:///pilot/sub/plan.md")
        }));
        cx.simulate_keystrokes("left left");
        assert_eq!(
            cx.read(|app| view.read(app).drive.as_ref().unwrap().rows().len()),
            1
        );

        // At 125%, this raster overflows the document viewport on both axes.
        let image = image::DynamicImage::new_rgba8(1600, 1000);
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        view.update_in(cx, |browser, window, cx| {
            browser.open_document(
                read(
                    |_| Ok(png.into_inner()),
                    "remuda:///pilot/image.png".into(),
                    None,
                )
                .unwrap(),
                true,
                window,
                cx,
            );
            browser.document_focus.focus(window, cx);
            cx.notify();
        });
        let zoom = cx.debug_bounds("zoom-in").unwrap();
        cx.simulate_click(zoom.center(), gpui::Modifiers::none());
        assert_eq!(
            view.read_with(cx, |browser, _| browser.document_tab().unwrap().zoom),
            1.25
        );
        let extent = view.read_with(cx, |browser, _| {
            browser.document_tab().unwrap().scroll.max_offset()
        });
        assert!(extent.x > px(0.) && extent.y > px(0.), "{extent:?}");
        let image_panel = cx.debug_bounds("browser-document-scroll").unwrap();
        let from = image_panel.center();
        let to = gpui::point(from.x - px(48.), from.y - px(48.));
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: from,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseMoveEvent {
            pressed_button: Some(gpui::MouseButton::Left),
            position: to,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: to,
            ..Default::default()
        });
        assert_eq!(
            view.read_with(cx, |browser, _| browser
                .document_tab()
                .unwrap()
                .scroll
                .offset()),
            gpui::point(-extent.x.min(px(48.)), -extent.y.min(px(48.))),
        );
        let first = cx.debug_bounds("document-tab-1").unwrap();
        let third = cx.debug_bounds("document-tab-3").unwrap();
        cx.simulate_click(first.center(), gpui::Modifiers::none());
        assert_eq!(
            view.read_with(cx, |browser, _| browser
                .document_tab()
                .unwrap()
                .document
                .uri
                .clone()),
            request.uri
        );
        cx.simulate_click(third.center(), gpui::Modifiers::none());
        assert_eq!(
            view.read_with(cx, |browser, _| browser.document_tab().unwrap().zoom),
            1.25
        );
        let fit = cx.debug_bounds("zoom-fit").unwrap();
        cx.simulate_click(fit.center(), gpui::Modifiers::none());
        assert_eq!(
            view.read_with(cx, |browser, _| browser.document_tab().unwrap().zoom),
            1.
        );
        view.update_in(cx, |browser, window, cx| {
            assert!(browser.owns_document_focus(window, cx))
        });

        let download_dir = tempfile::tempdir().unwrap();
        let destination = download_dir.path().join("snapshot.png");
        let original = view.read_with(cx, |browser, _| {
            browser.document_tab().unwrap().document.original.clone()
        });
        let download = cx.debug_bounds("download-document").unwrap();
        cx.simulate_click(download.center(), gpui::Modifiers::none());
        cx.simulate_new_path_selection(|_| Some(destination.clone()));
        cx.run_until_parked();
        assert_eq!(std::fs::read(&destination).unwrap(), original.as_ref());
        assert!(view.read_with(cx, |browser, _| !browser.download_pending));

        cx.simulate_click(download.center(), gpui::Modifiers::none());
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert!(view.read_with(cx, |browser, _| !browser.download_pending));

        let close = cx.debug_bounds("close-document").unwrap();
        cx.simulate_click(close.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("browser-document-body").is_some());
        assert!(view.read_with(cx, |browser, _| {
            let tab = browser.document_tab().unwrap();
            browser.document_tabs.len() == 2 && tab.scroll.offset().y < px(0.)
        }));
        let first_group = cx.debug_bounds("document-tab-group-1").unwrap();
        let inactive_close = cx.debug_bounds("close-document-1").unwrap();
        assert!(first_group.contains(&first.center()));
        assert!(first_group.contains(&inactive_close.center()));
        cx.simulate_click(inactive_close.center(), gpui::Modifiers::none());
        assert!(view.read_with(cx, |browser, _| {
            browser.document_tabs.len() == 1 && browser.document_tab().unwrap().generation == 2
        }));
        let close = cx.debug_bounds("close-document").unwrap();
        cx.simulate_click(close.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("browser-document-body").is_none());
        view.update_in(cx, |browser, window, _| {
            assert!(browser.focus.is_focused(window))
        });

        let update = DocumentRequest {
            id: "updated-plan".into(),
            uri: request.uri.clone(),
            origin: None,
        };
        let superseded = DocumentRequest {
            id: "superseded-plan".into(),
            ..update.clone()
        };
        view.update_in(cx, |browser, window, cx| {
            browser.open_document(document(Some(superseded)), true, window, cx);
            let first = browser.document_tab().unwrap();
            let generation = first.generation;
            let painted = first.painted.clone();
            let refreshed = read(
                |_| Ok(b"# Revised plan\n\nNew content.".to_vec()),
                update.uri.clone(),
                Some(update.clone()),
            )
            .unwrap();
            browser.open_document(refreshed, true, window, cx);
            browser.acknowledge_document(generation, &painted);
            assert!(receipt.try_recv().is_err());
            assert_eq!(browser.document_tabs.len(), 1);
            let current = browser.document_tab().unwrap();
            assert_ne!(current.generation, generation);
            assert_eq!(current.document.media.title, "Revised plan");
            cx.notify();
        });
        assert_eq!(receipt.try_recv().ok(), Some((update, Outcome::Displayed)));
        assert!(receipt.try_recv().is_err());

        view.update_in(cx, |browser, window, cx| {
            let slow = "remuda:///pilot/slow.md";
            let fast = "remuda:///pilot/fast.md";
            assert!(browser.showing_document());
            browser.visit(slow.into(), false, true);
            let (slow_id, action) = drive_commands.try_recv().unwrap();
            assert!(
                matches!(action, DriveAction::Open { uri, from_sidebar: true, .. } if uri == slow)
            );

            // A second open must reach the reader while the first is still running.
            browser.open_drive_link(fast);
            let (fast_id, action) = drive_commands.try_recv().unwrap();
            assert!(
                matches!(action, DriveAction::Open { uri, from_sidebar: false, .. } if uri == fast)
            );
            let fast_document =
                read(|_| Ok(b"# Fast document".to_vec()), fast.into(), None).unwrap();
            send_drive_result
                .send((fast_id, Ok(DriveResult::document(fast_document))))
                .unwrap();
            browser.tick(window, cx);
            assert_eq!(browser.document_tab().unwrap().document.uri, fast);
            assert!(browser.drive_status(window, browser.platform).is_some());

            let slow_document =
                read(|_| Ok(b"# Slow document".to_vec()), slow.into(), None).unwrap();
            send_drive_result
                .send((slow_id, Ok(DriveResult::document(slow_document))))
                .unwrap();
            assert!(!browser.tick(window, cx).opened());
            assert_eq!(browser.document_tab().unwrap().document.uri, fast);
            assert!(browser
                .document_tabs
                .iter()
                .any(|tab| tab.document.uri == slow));
            assert!(browser.drive_status(window, browser.platform).is_none());
        });
    }
}
