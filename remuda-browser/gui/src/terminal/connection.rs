//! Terminal transport and preview lifetime configured when the workspace opens.

#[cfg(any(test, not(target_os = "android")))]
use crate::connection::ssh::SshWorkspace;
use crate::terminal::live_session::LiveSession;
use crate::terminal::preview::{self, ViewportPolicy};
use crate::theme::Theme;
use crate::workspace::session::Selection;
use remuda_core::workspace::refresh::RefreshCadence;
use std::borrow::Cow;
use std::io;
use std::time::{Duration, Instant};

enum Connection {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    Native,
    #[cfg(any(test, not(target_os = "android")))]
    Ssh(SshWorkspace),
    #[cfg(any(test, not(target_os = "android")))]
    Disconnected(String),
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Paired(remuda::cluster::operator::pairing::PairedConnection),
}

pub(crate) struct WorkspaceTerminal {
    connection: Connection,
    pub(crate) viewport: ViewportPolicy,
    preview: PreviewSchedule,
}

impl WorkspaceTerminal {
    fn new(connection: Connection, viewport: ViewportPolicy, retry: Option<PreviewRetry>) -> Self {
        Self {
            connection,
            viewport,
            preview: PreviewSchedule {
                cadence: RefreshCadence::immediate(),
                retry,
                retry_due: None,
            },
        }
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    pub(crate) fn native() -> Self {
        Self::new(Connection::Native, ViewportPolicy::ResizeSession, None)
    }

    #[cfg(any(test, not(target_os = "android")))]
    pub(crate) fn ssh(connection: SshWorkspace) -> Self {
        Self::new(
            Connection::Ssh(connection),
            ViewportPolicy::ResizeSession,
            None,
        )
    }

    #[cfg(any(test, not(target_os = "android")))]
    pub(crate) fn disconnected(destination: String) -> Self {
        Self::new(
            Connection::Disconnected(destination),
            ViewportPolicy::ResizeSession,
            None,
        )
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn paired(connection: remuda::cluster::operator::pairing::PairedConnection) -> Self {
        Self::new(
            Connection::Paired(connection),
            ViewportPolicy::Reflow,
            Some(PreviewRetry {
                delay: Duration::from_secs(2),
                keep_frame_for: Duration::from_secs(8),
            }),
        )
    }

    pub(crate) fn primary_name(&self) -> Cow<'_, str> {
        match &self.connection {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Connection::Native => "This device".into(),
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Ssh(connection) => connection.destination().into(),
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Disconnected(destination) => destination.as_str().into(),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Connection::Paired(connection) => connection
                .primary_label()
                .unwrap_or_else(|| "Cluster".into())
                .into(),
        }
    }

    pub(crate) fn primary_ready_label(&self, palette: &Theme) -> (&'static str, u32) {
        match &self.connection {
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Ssh(_) => ("Online", palette.success),
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Disconnected(_) => ("Offline", palette.unavailable),
            _ => ("Local", palette.subtle),
        }
    }

    pub(crate) fn device_clipboard(&self, tree_peer: Option<&str>) -> bool {
        self.publishes_drive_attachments() && tree_peer.is_none()
    }

    pub(crate) fn publishes_drive_attachments(&self) -> bool {
        match &self.connection {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Connection::Native => true,
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Ssh(_) | Connection::Disconnected(_) => false,
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Connection::Paired(_) => false,
        }
    }

    pub(crate) fn input(&self, selection: &Selection, compose: bool) -> io::Result<LiveSession> {
        match &self.connection {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Connection::Native => LiveSession::new(selection, compose),
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Ssh(connection) => LiveSession::ssh(connection.clone(), selection, compose),
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Disconnected(_) => Err(io::Error::other("Terminal route unavailable")),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Connection::Paired(connection) => {
                let transport = selection
                    .peer
                    .as_deref()
                    .and_then(|node| {
                        connection.bind(Some(node), &selection.name, &selection.instance)
                    })
                    .ok_or_else(|| io::Error::other("Paired terminal route unavailable"))?;
                LiveSession::paired(transport, selection, compose)
            }
        }
    }

    pub(crate) fn preview_source(&self, _selection: &Selection) -> preview::Source {
        match &self.connection {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Connection::Native => preview::Source::Worker,
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Ssh(connection) => preview::Source::Ssh(connection.clone()),
            #[cfg(any(test, not(target_os = "android")))]
            Connection::Disconnected(_) => preview::Source::Unavailable,
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Connection::Paired(connection) => _selection
                .peer
                .as_deref()
                .and_then(|node| {
                    connection.bind(Some(node), &_selection.name, &_selection.instance)
                })
                .map_or(preview::Source::Unavailable, preview::Source::Paired),
        }
    }

    pub(crate) fn start_preview(&mut self) {
        self.preview.cadence.request_now();
    }

    pub(crate) fn clear_preview_retry(&mut self) {
        self.preview.retry_due = None;
    }

    pub(crate) fn preview_due(
        &mut self,
        now: Instant,
        busy: bool,
        live_period: Option<Duration>,
    ) -> bool {
        if busy {
            return false;
        }
        if let Some(retry_due) = self.preview.retry_due {
            if now < retry_due {
                return false;
            }
            self.preview.retry_due = None;
            return true;
        }
        live_period.is_some_and(|period| self.preview.cadence.take(now, period, false))
    }

    pub(crate) fn preview_failed(
        &mut self,
        error: preview::Failure,
        received: Option<Instant>,
        now: Instant,
    ) -> PreviewFailure {
        use remuda_client_core::preview::CaptureFailure;

        let Some(retry) = &self.preview.retry else {
            return PreviewFailure::Unavailable;
        };
        if error == CaptureFailure::Replaced.into() {
            return PreviewFailure::ReplaceSelection;
        }
        if error.is_transient() {
            self.preview.retry_due = Some(now + retry.delay);
            if received.is_some_and(|at| now.saturating_duration_since(at) < retry.keep_frame_for) {
                return PreviewFailure::KeepRecentFrame;
            }
        }
        PreviewFailure::Unavailable
    }
}

struct PreviewSchedule {
    cadence: RefreshCadence<Instant>,
    retry: Option<PreviewRetry>,
    retry_due: Option<Instant>,
}

struct PreviewRetry {
    delay: Duration,
    keep_frame_for: Duration,
}

pub(crate) enum PreviewFailure {
    ReplaceSelection,
    KeepRecentFrame,
    Unavailable,
}
