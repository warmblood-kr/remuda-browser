use crate::cluster::operator::browser::{
    read_cluster_session_file_limit, read_session_file_using_limit,
};
use crate::document::delivery::wire::{self, Reply};
use crate::document::delivery::{self, DocumentRequest, DocumentSource, Outcome, Receipt};
use crate::drive::chunk::DriveReadError;
use crate::drive::listing::DriveListing;
use crossterm::event::KeyCode;
use remuda_client_core::{
    document::wire::{read_workspace, read_workspace_evidence},
    terminal_links::DriveLink,
};
use remuda_core::protocol::{Request, WorkspaceDocumentOp};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const MAX_TEXT_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Local,
    Cluster,
}

pub(crate) struct Subscription {
    documents: mpsc::Receiver<(DocumentRequest, String)>,
    receipts: mpsc::Sender<Receipt>,
    discover_peers: Arc<AtomicBool>,
}

impl Subscription {
    pub(crate) fn new(socket: &Path, scope: Scope) -> Self {
        Self::subscribe(TerminalConnection::Daemon(socket.to_path_buf()), scope)
    }

    pub(crate) fn subscribe(connection: TerminalConnection, scope: Scope) -> Self {
        let (loaded, documents) = mpsc::sync_channel(1);
        let (receipts, results) = mpsc::channel();
        let discover_peers = Arc::new(AtomicBool::new(scope == Scope::Cluster));
        delivery::subscribe(
            TerminalDocuments {
                connection,
                peer: None,
                discover_peers: Arc::clone(&discover_peers),
            },
            loaded,
            results,
        );
        Self {
            documents,
            receipts,
            discover_peers,
        }
    }

    pub(crate) fn set_scope(&self, scope: Scope) {
        self.discover_peers
            .store(scope == Scope::Cluster, Ordering::Release);
    }

    pub(crate) fn next(&self) -> Option<(DocumentRequest, String)> {
        self.documents.try_recv().ok()
    }

    /// Call only after a renderer has flushed a visible document frame.
    pub(crate) fn presented(&self, request: &mut Option<DocumentRequest>, rows: u16) {
        if let Some(request) = request.take_if(|_| rows > HEADER_ROWS) {
            let _ = self.receipts.send((request, Outcome::Displayed));
        }
    }
}

const HEADER_ROWS: u16 = 2;

pub(crate) fn filename(uri: &str) -> String {
    uri.rsplit('/').next().unwrap_or(uri).to_owned()
}

pub(crate) fn lines(title: &str, body: &str, offset: usize, cols: u16, rows: u16) -> Vec<String> {
    fn clip(text: &str, cols: u16) -> String {
        use unicode_width::UnicodeWidthChar;

        let mut remaining = usize::from(cols);
        crate::terminal::text::strip_terminal_controls(text)
            .chars()
            .take_while(|ch| match remaining.checked_sub(ch.width().unwrap_or(0)) {
                Some(width) => {
                    remaining = width;
                    true
                }
                None => false,
            })
            .collect()
    }

    let height = usize::from(rows.saturating_sub(HEADER_ROWS));
    let offset = offset.min(body.lines().count().saturating_sub(height));
    let mut frame = vec![clip(title, cols), String::new()];
    frame.extend(
        body.lines()
            .skip(offset)
            .take(height)
            .map(|line| clip(line, cols)),
    );
    frame.truncate(usize::from(rows));
    frame
}

pub(crate) fn scroll(body: &str, offset: usize, key: KeyCode, rows: u16) -> usize {
    let page = usize::from(rows.saturating_sub(HEADER_ROWS)).max(1);
    let maximum = body.lines().count().saturating_sub(page);
    match key {
        KeyCode::Up => offset.saturating_sub(1),
        KeyCode::Down => offset.saturating_add(1).min(maximum),
        KeyCode::PageUp => offset.saturating_sub(page),
        KeyCode::PageDown => offset.saturating_add(page).min(maximum),
        _ => offset,
    }
}

#[derive(Clone)]
struct TerminalDocuments {
    connection: TerminalConnection,
    peer: Option<String>,
    discover_peers: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(crate) enum TerminalConnection {
    Daemon(PathBuf),
    Ssh {
        workspace: crate::connection::ssh::SshWorkspace,
        peer_poll: Arc<Mutex<()>>,
    },
}

impl TerminalConnection {
    pub(crate) fn ssh(workspace: crate::connection::ssh::SshWorkspace) -> Self {
        Self::Ssh {
            workspace,
            peer_poll: Arc::new(Mutex::new(())),
        }
    }

    fn workspace(&self, peer: Option<&str>, operation: WorkspaceDocumentOp) -> io::Result<Reply> {
        let _poll = match (self, peer, &operation) {
            (Self::Ssh { peer_poll, .. }, Some(_), WorkspaceDocumentOp::Poll { .. }) => {
                match peer_poll.try_lock() {
                    Ok(guard) => Some(guard),
                    Err(_) => return Ok(Reply::Event(None)),
                }
            }
            _ => None,
        };
        let polling = matches!(operation, WorkspaceDocumentOp::Poll { .. });
        let request = match peer {
            Some(peer) => Request::WorkspacePeerDocument {
                peer: peer.to_owned(),
                operation,
            },
            None => Request::WorkspaceDocument(operation),
        };
        match self.request(&request) {
            Err(error) if polling && remuda_client_core::ssh::is_queue_refusal(&error) => {
                // The peer was never contacted. Keep the ordinary poll cadence
                // so local contention cannot expire the live subscription.
                Ok(Reply::Event(None))
            }
            result => wire::decode_reply(result?),
        }
    }

    pub(crate) fn list_drive(
        &self,
        directory: Option<&str>,
        after: Option<&str>,
    ) -> Result<DriveListing, DriveReadError> {
        match self {
            Self::Daemon(_) => {
                crate::cluster::operator::browser::list_local_drive(directory, after)
            }
            Self::Ssh { .. } => match self.workspace(
                None,
                WorkspaceDocumentOp::List {
                    directory: directory.map(ToOwned::to_owned),
                    after: after.map(ToOwned::to_owned),
                },
            ) {
                Ok(Reply::Directory(listing)) => Ok(listing),
                Ok(Reply::Denied) => Err(DriveReadError::Denied),
                _ => Err(DriveReadError::Unavailable),
            },
        }
    }

    pub(crate) fn upload_drive(
        &self,
        path: &Path,
        directory: Option<&str>,
    ) -> Result<String, String> {
        remuda_client_core::drive_upload::upload_file(path, directory, |upload| {
            self.workspace(None, WorkspaceDocumentOp::Upload(upload))
        })
    }

    pub(crate) fn read_drive(&self, link: &DriveLink) -> Result<Vec<u8>, DriveReadError> {
        let uri = link.uri();
        let expected = link.evidence.as_ref();
        match self {
            Self::Daemon(_) => crate::cluster::operator::browser::read_local_drive_evidence(
                &uri,
                MAX_TEXT_BYTES,
                expected,
            ),
            Self::Ssh { .. } => {
                read_workspace_evidence(&uri, MAX_TEXT_BYTES, expected, |operation| {
                    self.workspace(None, operation)
                })
            }
        }
    }

    pub(crate) fn read_peer_file(
        &self,
        peer: &str,
        name: &str,
        instance: &str,
        uri: &str,
        max: u64,
    ) -> Result<Vec<u8>, DriveReadError> {
        match self {
            Self::Daemon(_) => read_cluster_session_file_limit(peer, name, instance, uri, max),
            Self::Ssh { .. } => {
                read_session_file_using_limit(name, instance, uri, max, |request| {
                    let Request::ReadSessionFile {
                        name,
                        instance_id,
                        uri,
                        offset,
                        revision,
                    } = request
                    else {
                        return Err(io::Error::other("unexpected linked-file request"));
                    };
                    self.request(&Request::WorkspacePeerDocument {
                        peer: peer.to_owned(),
                        operation: WorkspaceDocumentOp::ReadSessionChunk {
                            name,
                            instance_id,
                            uri,
                            offset,
                            revision,
                        },
                    })
                })
            }
        }
    }

    fn request(&self, request: &Request) -> io::Result<remuda_core::protocol::Response> {
        match self {
            Self::Daemon(socket) => wire::daemon_request(socket, request),
            Self::Ssh { workspace, .. } => {
                let deadline = Instant::now() + Duration::from_millis(250);
                loop {
                    match workspace.request(request) {
                        Err(error)
                            if remuda_client_core::ssh::is_queue_refusal(&error)
                                && Instant::now() < deadline =>
                        {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        result => return result,
                    }
                }
            }
        }
    }

    fn owns_origin(&self, origin: &str) -> bool {
        if origin == "local" {
            return true;
        }
        match self {
            Self::Daemon(_) => crate::cluster::membership::nodes::load()
                .ok()
                .flatten()
                .is_some_and(|(identity, _)| identity.node_fp == origin),
            Self::Ssh { workspace, .. } => workspace.source_node() == Some(origin),
        }
    }
}

impl TerminalDocuments {
    fn workspace(&self, operation: WorkspaceDocumentOp) -> io::Result<Reply> {
        self.connection.workspace(self.peer.as_deref(), operation)
    }

    fn read_file(&self, request: &DocumentRequest) -> Result<Vec<u8>, DriveReadError> {
        let Some(origin) = &request.origin else {
            return Err(DriveReadError::Denied);
        };
        if let Some(peer) = &self.peer {
            if peer != &origin.node {
                return Err(DriveReadError::Denied);
            }
            return self.connection.read_peer_file(
                peer,
                &origin.session,
                &origin.instance_id,
                &request.uri,
                MAX_TEXT_BYTES,
            );
        }
        if !self.connection.owns_origin(&origin.node) {
            return Err(DriveReadError::Denied);
        }
        read_session_file_using_limit(
            &origin.session,
            &origin.instance_id,
            &request.uri,
            MAX_TEXT_BYTES,
            |request| self.connection.request(&request),
        )
    }
}

impl DocumentSource for TerminalDocuments {
    type Document = (DocumentRequest, String);

    fn poll(&self, instance: &str) -> io::Result<Option<DocumentRequest>> {
        wire::poll(instance, |operation| self.workspace(operation))
    }

    fn poll_excluding(
        &self,
        instance: &str,
        in_flight: &[DocumentRequest],
    ) -> io::Result<Option<DocumentRequest>> {
        wire::poll_excluding(instance, in_flight, |operation| self.workspace(operation))
    }

    fn finish(&self, instance: &str, receipt: Receipt) -> io::Result<()> {
        wire::finish(instance, receipt, |operation| self.workspace(operation))
    }

    fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome> {
        let bytes = if request.uri.starts_with("file://") {
            self.read_file(&request)
        } else {
            read_workspace(&request.uri, MAX_TEXT_BYTES, |operation| {
                self.workspace(operation)
            })
        }
        .map_err(|error| match error {
            DriveReadError::TooLarge => Outcome::TooLarge,
            _ => Outcome::ReadFailed,
        })?;
        let text = String::from_utf8(bytes).map_err(|_| Outcome::ReadFailed)?;
        if text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
        {
            return Err(Outcome::ReadFailed);
        }
        Ok((request, text))
    }

    fn discover(&self) -> io::Result<Vec<String>> {
        if !self.discover_peers.load(Ordering::Acquire) {
            return Ok(Vec::new());
        }
        remuda_client_core::document::wire::peers(|operation| self.workspace(operation))
    }

    fn peer(&self, fingerprint: String) -> Option<Self> {
        Some(Self {
            connection: self.connection.clone(),
            peer: Some(fingerprint),
            discover_peers: Arc::clone(&self.discover_peers),
        })
    }
}
