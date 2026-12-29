use async_channel::{Receiver, Sender};
use std::{
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
};

const PROGRESS_PREFIX: &str = "remuda-update-v1 ";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    Starting,
    Downloading { received: u64, total: Option<u64> },
    Verifying,
    Installing,
    Applying,
}

impl Phase {
    fn parse(event: &str) -> Option<Self> {
        let mut fields = event.split_ascii_whitespace();
        let phase = match fields.next()? {
            "download" => {
                let received = fields.next()?.parse().ok()?;
                let total = match fields.next()? {
                    "?" => None,
                    value => {
                        let total = value.parse().ok()?;
                        (total > 0 && received <= total).then_some(total)
                    }
                };
                Self::Downloading { received, total }
            }
            "verifying" => Self::Verifying,
            "installing" => Self::Installing,
            _ => return None,
        };
        fields.next().is_none().then_some(phase)
    }

    pub(super) fn description(self) -> String {
        match self {
            Self::Starting => "Updating…".into(),
            Self::Downloading {
                received,
                total: Some(total),
            } => {
                format!(
                    "Downloading · {} / {} · {}%",
                    bytes(received),
                    bytes(total),
                    received.saturating_mul(100) / total
                )
            }
            Self::Downloading {
                received: 0,
                total: None,
            } => "Downloading…".into(),
            Self::Downloading {
                received,
                total: None,
            } => format!("Downloading · {} received", bytes(received)),
            Self::Verifying => "Verifying download…".into(),
            Self::Installing => "Installing…".into(),
            Self::Applying => "Applying changes…".into(),
        }
    }

    pub(super) fn fraction(self) -> Option<f32> {
        match self {
            Self::Downloading {
                received,
                total: Some(total),
            } => Some(received as f32 / total as f32),
            _ => None,
        }
    }

    pub(super) fn failure(self) -> &'static str {
        match self {
            Self::Starting => "Update failed",
            Self::Downloading { .. } => "Download failed",
            Self::Verifying => "Verification failed",
            Self::Installing => "Installation failed",
            Self::Applying => "Could not apply changes",
        }
    }
}

fn bytes(count: u64) -> String {
    if count >= 1024 * 1024 {
        format!("{:.1} MiB", count as f64 / (1024. * 1024.))
    } else if count >= 1024 {
        format!("{:.0} KiB", count as f64 / 1024.)
    } else {
        format!("{count} B")
    }
}

pub(super) enum Action {
    Command(Vec<String>, Phase),
    Login(bool),
}

impl Action {
    pub(super) fn initial_phase(&self) -> Phase {
        match self {
            Self::Command(_, phase) => *phase,
            Self::Login(_) => Phase::Applying,
        }
    }
}

pub(super) struct Operation {
    pub progress: Receiver<Phase>,
    pub result: Receiver<Result<(), String>>,
}

impl Operation {
    pub(super) fn start(cli: PathBuf, action: Action) -> io::Result<Self> {
        let (progress_tx, progress) = async_channel::bounded(1);
        let (result_tx, result) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("remuda-update".into())
            .spawn(move || {
                let result = match action {
                    Action::Command(args, _) => command(&cli, &args, &progress_tx),
                    Action::Login(enabled) => {
                        super::super::login::set(&cli, enabled).map_err(|error| error.to_string())
                    }
                };
                let _ = result_tx.try_send(result);
            })?;
        Ok(Self { progress, result })
    }
}

fn command(cli: &Path, args: &[String], progress: &Sender<Phase>) -> Result<(), String> {
    let _guard = remuda_tray::update_lock(cli)?;
    let mut command =
        super::super::cli_command(cli, &args.iter().map(String::as_str).collect::<Vec<_>>());
    if let Some(directory) = cli.parent() {
        command.env("REMUDA_INSTALL_DIR", directory);
    }
    let mut child = command
        .env("REMUDA_UPDATE_PROGRESS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let stderr = child.stderr.take().expect("piped update diagnostics");
    let mut diagnostic = None;
    let mut read_error = None;
    for line in BufReader::new(stderr).split(b'\n') {
        match line {
            Ok(line) => {
                let line = String::from_utf8_lossy(&line);
                let line = line.trim();
                if let Some(event) = line.strip_prefix(PROGRESS_PREFIX) {
                    if let Some(phase) = Phase::parse(event) {
                        // Keep only the latest progress if the GUI has not drawn yet.
                        let _ = progress.force_send(phase);
                    }
                } else if !line.is_empty() {
                    diagnostic = Some(line.chars().take(512).collect());
                }
            }
            Err(error) => {
                read_error = Some(error.to_string());
                break;
            }
        }
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    if status.success() {
        return Ok(());
    }
    Err(diagnostic
        .or(read_error)
        .unwrap_or_else(|| format!("Remuda exited with {status}")))
}
