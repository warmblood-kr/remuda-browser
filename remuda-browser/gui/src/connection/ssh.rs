//! The GUI catalog and preview presentation for a shared SSH workspace.

use crate::terminal::view::Screen;
use crate::workspace::session::{session_rows, Selection, Session, SESSION_VIEW_WIDTH};
use remuda_client_core::{preview::CaptureFailure, ssh_wire::WorkspacePeerSessionOp};
use remuda_core::protocol::{Request, Response};
use std::{
    io,
    ops::Deref,
    sync::{atomic::AtomicBool, Arc},
};

pub(crate) use remuda_client_core::ssh::{BootstrapFailure, AUTHENTICATED_SSH_OPTIONS};
use remuda_client_core::ssh::{SshInput, SshWorkspace as Workspace};

#[derive(Clone)]
pub(crate) struct SshWorkspace(Workspace);

impl Deref for SshWorkspace {
    type Target = Workspace;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl SshWorkspace {
    pub(crate) fn connect(destination: &str) -> Result<Self, BootstrapFailure> {
        Workspace::connect(destination).map(Self)
    }

    pub(crate) fn input_transport(
        self,
        peer: Option<String>,
        cancelled: Arc<AtomicBool>,
    ) -> io::Result<SshInput> {
        self.0.input_transport(peer, cancelled)
    }

    pub(crate) fn sessions(&self) -> Result<Vec<Session>, String> {
        Self::session_rows(self.request(&Request::List), || {
            self.request(&Request::RenderedSessionList {
                width: SESSION_VIEW_WIDTH,
            })
        })
    }

    pub(crate) fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String> {
        Self::session_rows(
            self.request_peer(peer, WorkspacePeerSessionOp::List),
            || {
                self.request_peer(
                    peer,
                    WorkspacePeerSessionOp::RenderedList {
                        width: SESSION_VIEW_WIDTH,
                    },
                )
            },
        )
    }

    fn session_rows(
        list: io::Result<Response>,
        view: impl FnOnce() -> io::Result<Response>,
    ) -> Result<Vec<Session>, String> {
        let rows = match list {
            Ok(Response::Sessions(rows)) => rows,
            _ => return Err("SSH workspace session list unavailable".into()),
        };
        let view = match view() {
            Ok(Response::RenderedSessionList(view)) => Some(view),
            _ => None,
        };
        Ok(session_rows(rows, view))
    }

    pub(crate) fn preview(
        &self,
        selection: &Selection,
        resize: Option<remuda_core::session::agent::Size>,
        scrollback: usize,
    ) -> Result<Screen, CaptureFailure> {
        use remuda::session::preview::{decode_capture, CaptureIdentity, PreviewOutput};
        let scrollback = scrollback.min(10_000);
        let expected = Some(selection.instance.as_str());
        let resize_refused = resize.is_some_and(|size| !self.resize(selection, size));
        let response = self.capture_session(
            selection.peer.as_deref(),
            &selection.name,
            &selection.instance,
            scrollback,
        );
        let frame = decode_capture(
            response,
            expected,
            CaptureIdentity::Exact,
            PreviewOutput::Compact,
            true,
        );
        let mut screen = frame
            .map_err(|error| error.failure)
            .and_then(crate::terminal::view::styled)?;
        screen.resize_refused = resize_refused;
        Ok(screen)
    }

    fn resize(&self, selection: &Selection, size: remuda_core::session::agent::Size) -> bool {
        matches!(
            self.resize_session(
                selection.peer.as_deref(),
                &selection.name,
                &selection.instance,
                size,
            ),
            Ok(Response::Ok)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated OpenSSH fixture with a pinned host key and one running session"]
    fn isolated_ssh_workspace_reads_previews_and_sends_instance_bound_input() {
        use remuda_client_core::input::{InputResult, StrictInput};
        let destination = std::env::var("REMUDA_SSH_WORKSPACE_FIXTURE").unwrap();
        let workspace = SshWorkspace::connect(&destination).unwrap();
        let rows = workspace.sessions().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(row.alive);
        let mut selection = Selection {
            peer: None,
            name: row.name.clone(),
            instance: "obsolete-instance".into(),
        };
        assert!(workspace.preview(&selection, None, 0).is_err());
        selection.instance = row.instance_id.clone().unwrap();
        let size = remuda_core::session::agent::Size::for_viewport(93, 35);
        let screen = workspace.preview(&selection, Some(size), 0).unwrap();
        assert!(!screen.resize_refused);
        let transport = workspace
            .clone()
            .input_transport(None, Arc::new(AtomicBool::new(true)))
            .unwrap();
        let mut detached = StrictInput::new(
            transport,
            selection.name.clone(),
            selection.instance.clone(),
        )
        .unwrap();
        assert_eq!(detached.send(b"x"), InputResult::NotAcknowledged);
        let transport = workspace
            .input_transport(None, Arc::new(AtomicBool::new(false)))
            .unwrap();
        let mut input = StrictInput::new(transport, selection.name, selection.instance).unwrap();
        assert_eq!(input.send(b"x"), InputResult::Applied);
    }
}
