use crate::terminal::view::{styled, Screen};
#[cfg(any(test, not(target_os = "android")))]
use crate::workspace::catalog::peer_is_unique;
#[cfg(any(test, not(target_os = "android")))]
use crate::workspace::catalog::worker::discover_peers;
use crate::workspace::session::Selection;
#[cfg(any(test, not(target_os = "android")))]
use crate::workspace::worker::{self as provider, worker_deadline, WORKER_ABI};
use crate::workspace::STALE_HELPER;
#[cfg(any(test, not(target_os = "android")))]
use remuda::session::port::{RemotePort, SessionPort};
use remuda::session::preview::{capture_failure, decode_capture};
use remuda_client_core::preview::{CaptureFailure, CaptureIdentity, PreviewOutput};
#[cfg(any(test, not(target_os = "android")))]
use remuda_core::protocol::Request;
use remuda_core::session::agent::Size;
use std::borrow::Cow;
#[cfg(any(test, not(target_os = "android")))]
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default)]
pub(crate) enum ViewportPolicy {
    #[default]
    ResizeSession,
    #[cfg(any(target_os = "ios", target_os = "android", test))]
    Reflow,
}

impl ViewportPolicy {
    pub(crate) fn session_resize(self, size: Option<Size>) -> Option<Size> {
        match self {
            Self::ResizeSession => size,
            #[cfg(any(target_os = "ios", target_os = "android", test))]
            Self::Reflow => None,
        }
    }

    pub(crate) fn display(self, screen: &Screen, size: Option<Size>) -> Cow<'_, Screen> {
        match (self, size) {
            #[cfg(any(target_os = "ios", target_os = "android", test))]
            (Self::Reflow, Some(size)) => Cow::Owned(screen.reflow(usize::from(size.cols()))),
            _ => Cow::Borrowed(screen),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Terminal(CaptureFailure),
    StaleHelper,
}

impl Failure {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Terminal(failure) => failure.message(),
            Self::StaleHelper => STALE_HELPER,
        }
    }

    pub(crate) const fn is_transient(self) -> bool {
        match self {
            Self::Terminal(failure) => failure.is_transient(),
            Self::StaleHelper => false,
        }
    }

    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    fn from_provider(message: &str) -> Self {
        match message {
            "" => Self::StaleHelper,
            "Provider output limit exceeded" => CaptureFailure::TooLarge.into(),
            crate::workspace::worker::TIMEOUT_ERROR
            | "Provider response: timed out waiting on channel" => CaptureFailure::TimedOut.into(),
            _ => CaptureFailure::Unavailable.into(),
        }
    }
}

impl From<CaptureFailure> for Failure {
    fn from(failure: CaptureFailure) -> Self {
        Self::Terminal(failure)
    }
}

pub(crate) enum Source {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    Worker,
    #[cfg(any(test, not(target_os = "android")))]
    Ssh(crate::connection::ssh::SshWorkspace),
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Paired(remuda::cluster::operator::pairing::BoundPairedSession),
    Unavailable,
}

impl Source {
    pub(crate) fn read(
        self,
        selection: &Selection,
        resize: Option<Size>,
        scroll: usize,
    ) -> Result<Screen, Failure> {
        #[cfg(all(target_os = "android", not(test)))]
        let _ = (selection, resize);
        match self {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Worker => worker_preview(selection, resize, scroll),
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(ssh) => ssh.preview(selection, resize, scroll).map_err(Into::into),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(transport) => {
                let reply = transport
                    .capture(scroll)
                    .map_err(|error| capture_failure(&error))?;
                decode_capture(
                    Ok(reply),
                    Some(transport.instance_id()),
                    CaptureIdentity::Exact,
                    PreviewOutput::Compact,
                    true,
                )
                .map_err(|error| error.failure)
                .and_then(styled)
                .map_err(Into::into)
            }
            Self::Unavailable => Err(CaptureFailure::Unavailable.into()),
        }
    }
}

#[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
fn worker_preview(
    selection: &Selection,
    resize: Option<Size>,
    scroll: usize,
) -> Result<Screen, Failure> {
    let peer = selection.peer.as_deref().unwrap_or("");
    let kind = if selection.peer.is_some() {
        "peer"
    } else {
        "local"
    };
    let size = resize
        .map(|size| format!("{}x{}", size.cols(), size.rows()))
        .unwrap_or_default();
    let path = std::env::current_exe().map_err(|error| capture_failure(&error))?;
    let bytes = crate::workspace::worker::output(
        &path,
        &[
            "--internal-preview-worker",
            kind,
            peer,
            &selection.name,
            &selection.instance,
            &size,
            &scroll.to_string(),
            PREVIEW_ABI,
        ],
        crate::workspace::worker::TIMEOUT,
    )
    .map_err(|error| Failure::from_provider(&error))?;
    provider::read_worker_reply_with_abi::<Result<Screen, CaptureFailure>>(&bytes, PREVIEW_ABI)
        .map_err(|_| Failure::StaleHelper)?
        .map_err(Into::into)
}

#[cfg(any(test, not(target_os = "android")))]
fn fetch(s: &Selection, scroll: usize) -> Result<Screen, CaptureFailure> {
    let result = match &s.peer {
        None => decode_capture(
            remuda::connection::local::request(
                remuda_client_core::ipc::socket_path("default").as_path(),
                &Request::CaptureStyled {
                    name: s.name.clone(),
                    scrollback: scroll,
                },
            ),
            Some(&s.instance),
            CaptureIdentity::Exact,
            PreviewOutput::Compact,
            false,
        )
        .map_err(|error| error.failure)
        .and_then(styled)
        .map(|mut screen| {
            // Routing hint only: the input worker reads the mode again
            // before it encodes a wheel report.
            screen.mouse_reporting = crate::terminal::input_worker::mouse_state(&s.name)
                .is_some_and(|state| state.mode != remuda_core::session::agent::MouseMode::None);
            screen
        }),
        Some(fp) => {
            if !peer_is_unique(
                &discover_peers().map_err(|error| capture_failure(&error))?,
                fp,
            ) {
                return Err(CaptureFailure::Unavailable);
            }
            match remuda::cluster::queries::resolve_call(fp, None)
                .map_err(|error| capture_failure(&error))?
            {
                remuda::cluster::queries::ResolvedCall::Remote { fingerprint, .. }
                    if fingerprint == *fp => {}
                _ => return Err(CaptureFailure::Unavailable),
            }
            let port = RemotePort::system(fp).map_err(|error| capture_failure(&error))?;
            let deadline = Instant::now() + Duration::from_secs(4);
            let text = loop {
                match decode_capture(
                    port.capture_instance(&s.name, Some(&s.instance), scroll),
                    Some(&s.instance),
                    CaptureIdentity::Exact,
                    PreviewOutput::Compact,
                    true,
                )
                .map_err(|error| error.failure)
                .and_then(styled)
                {
                    Ok(text) => break Ok(text),
                    Err(error) if !error.is_transient() || Instant::now() >= deadline => {
                        break Err(error)
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            };
            if !peer_is_unique(
                &discover_peers().map_err(|error| capture_failure(&error))?,
                fp,
            ) {
                return Err(CaptureFailure::Unavailable);
            }
            text
        }
    };
    result
}

#[cfg(any(test, not(target_os = "android")))]
const PREVIEW_SCREEN_ABI: &str = "--remuda-gui-preview-abi-2";
#[cfg(any(test, not(target_os = "android")))]
const PREVIEW_ABI: &str = "--remuda-gui-preview-abi-3";

#[cfg(any(test, not(target_os = "android")))]
pub(crate) fn run_worker(mut args: Vec<String>) -> i32 {
    let abi = match (args.len(), args.last().map(String::as_str)) {
        (5, Some(WORKER_ABI)) => Some(WORKER_ABI),
        (6 | 7, Some(PREVIEW_SCREEN_ABI)) => Some(PREVIEW_SCREEN_ABI),
        (6 | 7, Some(PREVIEW_ABI)) => Some(PREVIEW_ABI),
        (4, _) => None,
        _ => return 1,
    };
    if abi.is_some() {
        args.pop();
    }
    worker(&args, abi)
}

#[cfg(any(test, not(target_os = "android")))]
fn worker(args: &[String], abi: Option<&str>) -> i32 {
    if !matches!(args.len(), 4..=6) || args[2].is_empty() || args[3].is_empty() {
        return 1;
    }
    let peer = match args[0].as_str() {
        "local" if args[1].is_empty() => None,
        "peer" if !args[1].is_empty() => Some(args[1].clone()),
        _ => return 1,
    };
    worker_deadline();
    let s = Selection {
        peer,
        name: args[2].clone(),
        instance: args[3].clone(),
    };
    let resize_refused = args
        .get(4)
        .filter(|value| !value.is_empty())
        .is_some_and(|value| !resize(&s, value));
    let scroll = match args.get(5).map(|value| value.parse::<usize>()) {
        Some(Ok(scroll)) => scroll.min(10_000),
        None => 0,
        Some(Err(_)) => return 1,
    };
    let result = fetch(&s, scroll).map(|mut screen| {
        screen.resize_refused = resize_refused;
        screen
    });
    match (abi, result) {
        (Some(PREVIEW_ABI), result) => provider::write_worker_reply_with_abi(&result, abi),
        (Some(PREVIEW_SCREEN_ABI), Ok(screen)) => {
            provider::write_worker_reply_with_abi(&screen, abi)
        }
        (_, Ok(screen)) => provider::write_worker_reply_with_abi(&screen.text, abi),
        (_, Err(_)) => 1,
    }
}

#[cfg(any(test, not(target_os = "android")))]
fn resize(selection: &Selection, dimensions: &str) -> bool {
    use remuda::session::input::{LocalInput, PeerInput};
    use remuda_client_core::input::InputTransport;
    use remuda_core::{
        protocol::{Request, Response},
        session::agent::Size,
    };

    let Some(size) = dimensions
        .split_once('x')
        .and_then(|(cols, rows)| Some(Size::for_viewport(cols.parse().ok()?, rows.parse().ok()?)))
    else {
        return false;
    };
    let request = Request::ResizeSession {
        name: selection.name.clone(),
        instance_id: selection.instance.clone(),
        size,
    };
    let response = match &selection.peer {
        Some(peer) => PeerInput::new(peer.clone()).and_then(|mut peer| peer.send(&request)),
        None => LocalInput(remuda_client_core::ipc::socket_path("default")).send(&request),
    };
    matches!(response, Ok(Response::Ok))
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_client_core::preview::PreviewFrame;
    use remuda_core::session::agent::{Color, Cursor, StyledCell};
    #[test]
    fn read_only_viewport_reflows_without_requesting_session_resize() {
        let screen = Screen::from_cells(vec![vec![StyledCell {
            text: "abcdef".into(),
            ..Default::default()
        }]])
        .unwrap();
        let size = Some(Size::for_viewport(4, 24));
        assert!(ViewportPolicy::Reflow.session_resize(size).is_none());
        assert_eq!(ViewportPolicy::Reflow.display(&screen, size).rows.len(), 2);
        assert_eq!(ViewportPolicy::ResizeSession.session_resize(size), size);
        assert!(matches!(
            ViewportPolicy::ResizeSession.display(&screen, size),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn paired_viewport_does_not_wrap_padding_into_extra_lines() {
        use remuda_core::protocol::{collapse_runs, Response};

        let rows = [
            "first",
            "",
            "  second",
            "abcdefghijklmnopqrst",
            "uvwxyz",
            "x  ",
        ]
        .into_iter()
        .map(|text| {
            let mut cells: Vec<_> = format!("{text:20}")
                .chars()
                .map(|ch| StyledCell {
                    text: ch.to_string(),
                    ..Default::default()
                })
                .collect();
            if text == "x  " {
                cells[1..3].fill_with(|| StyledCell {
                    text: " ".into(),
                    bg: Color::Idx(2),
                    ..Default::default()
                });
            }
            collapse_runs(&cells)
        })
        .collect();
        let frame = decode_capture(
            Ok(Response::StyledScreen {
                rows,
                wrapped: vec![false, false, false, true, false, false],
                cursor: Cursor {
                    row: 4,
                    col: 6,
                    visible: true,
                },
                scrollback_len: 0,
                scrollback_total: 0,
                instance_id: Some("session".into()),
                output_version: None,
            }),
            Some("session"),
            CaptureIdentity::Exact,
            PreviewOutput::Compact,
            true,
        )
        .unwrap();
        let screen = styled(frame).unwrap();
        let display = ViewportPolicy::Reflow.display(&screen, Some(Size::for_viewport(10, 24)));
        let text: Vec<String> = display
            .rows
            .iter()
            .map(|row| row.iter().map(|run| run.text.as_str()).collect())
            .collect();
        assert_eq!(
            text,
            [
                "first",
                "",
                "  second",
                "abcdefghij",
                "klmnopqrst",
                "uvwxyz",
                "x  "
            ]
        );
        assert_eq!(
            display.wrapped,
            [false, false, false, true, true, false, false]
        );
        assert_eq!(display.rows[6][1].bg, Color::Idx(2));
    }

    #[test]
    fn text_removes_controls_and_directional_formatting() {
        let frame = PreviewFrame {
            cells: vec![vec![StyledCell {
                text: "a\u{1b}\u{202e}b".into(),
                fg: Color::Idx(2),
                bg: Color::Rgb(0, 0, 32),
                ..Default::default()
            }]],
            wrapped: vec![],
            cursor: Cursor {
                row: 0,
                col: 0,
                visible: false,
            },
            scrollback_len: 0,
            scrollback_total: 0,
            instance_id: Some("1".into()),
            output_version: None,
        };
        let screen = styled(frame).unwrap();
        assert_eq!(screen.text, "ab\n");
        assert_eq!(screen.rows[0][0].fg, Color::Idx(2));
        assert_eq!(screen.rows[0][0].bg, Color::Rgb(0, 0, 32));
    }
}
