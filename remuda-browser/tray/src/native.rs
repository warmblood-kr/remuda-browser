//! The native desktop tray is a client of the local Node and the installed Browser.
//! Node commands keep their regular CLI and service boundaries.
use remuda::cluster::operator::pairing::PairedInvitation;
use remuda::daemon;
use remuda::distribution::{self, browser, tray_login as login, BUILD_VERSION, TRAY_CLI_ENV};
use remuda::platform::fs::lock::{self, Outcome};
use remuda::workspace::onboarding::{self, LocalNode, UpdateStatus};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex, Once,
};
use std::time::Duration;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
use macos as native;
#[cfg(windows)]
use windows as native;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Action {
    Open = 1,
    Connect,
    Status,
    Start,
    Stop,
    Invite,
    UpgradeNode,
    Updates,
    UpgradeBrowser,
    EnableLogin,
    DisableLogin,
    About,
    Quit,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open Remuda",
            Self::Connect => "Connect to another device…",
            Self::Status => "Node status…",
            Self::Start => "Start Node",
            Self::Stop => "Stop Node…",
            Self::Invite => "Invite Remuda Browser…",
            Self::UpgradeNode => "Update Node…",
            Self::Updates if updates_available() => "Updates available…",
            Self::Updates => "Updates…",
            Self::UpgradeBrowser => "Update Browser",
            Self::EnableLogin => "Start tray at login",
            Self::DisableLogin => "Remove tray login registration",
            Self::About => "About Remuda",
            Self::Quit => "Quit Tray",
        }
    }

    fn from_id(id: usize) -> Option<Self> {
        ACTIONS
            .iter()
            .copied()
            .find(|action| *action as usize == id)
    }
}

const ACTIONS: &[Action] = &[
    Action::Open,
    Action::Connect,
    Action::Status,
    Action::Start,
    Action::Stop,
    Action::Invite,
    Action::UpgradeNode,
    Action::Updates,
    Action::UpgradeBrowser,
    Action::EnableLogin,
    Action::DisableLogin,
    Action::About,
    Action::Quit,
];

#[derive(Clone, Copy)]
enum MenuEntry {
    Action(Action),
    Separator,
    Submenu(&'static str, &'static [Action]),
}

const NODE_CONTROLS: &[Action] = &[Action::Start, Action::Stop, Action::UpgradeNode];
const TRAY_SETTINGS: &[Action] = &[Action::EnableLogin, Action::DisableLogin, Action::About];

fn menu_entries(components: Components) -> Vec<MenuEntry> {
    use MenuEntry::*;
    let groups: &[&[MenuEntry]] = &[
        &[Action(self::Action::Open), Action(self::Action::Updates)],
        &[
            Action(self::Action::Connect),
            Action(self::Action::Status),
            Action(self::Action::Invite),
            Submenu("Manage Node", NODE_CONTROLS),
        ],
        &[Action(self::Action::UpgradeBrowser)],
        &[
            Submenu("Tray settings", TRAY_SETTINGS),
            Action(self::Action::Quit),
        ],
    ];
    let mut entries = Vec::new();
    for group in groups {
        let visible = group
            .iter()
            .copied()
            .filter(|entry| match entry {
                Action(action) => components.shows(*action),
                Submenu(_, actions) => actions.iter().any(|action| components.shows(*action)),
                Separator => false,
            })
            .collect::<Vec<_>>();
        if !visible.is_empty() {
            if !entries.is_empty() {
                entries.push(Separator);
            }
            entries.extend(visible);
        }
    }
    entries
}

/// Serialize desktop update commands for one installation, including separate Updates windows.
pub fn update_lock(cli: &Path) -> Result<std::fs::File, String> {
    let directory = cli
        .parent()
        .ok_or("Cannot locate the Remuda installation.")?;
    match lock::acquire(
        &directory.join(".remuda-desktop-update.lock"),
        &lock::info_line("desktop-update"),
    )
    .map_err(|error| format!("Cannot lock this installation for updates: {error}"))?
    {
        Outcome::Acquired(file) => Ok(file),
        Outcome::Held(_) => Err("An update is already running for this installation.".into()),
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct Components {
    browser: bool,
    managed: bool,
    node: bool,
    running: bool,
    can_start: bool,
    login: Option<bool>,
}

impl Components {
    fn shows(self, action: Action) -> bool {
        match action {
            Action::Open | Action::Connect => self.browser,
            Action::Updates | Action::UpgradeBrowser => self.browser && self.managed,
            Action::Status | Action::UpgradeNode => self.node,
            Action::Start => self.can_start,
            Action::Stop | Action::Invite => self.running,
            Action::EnableLogin => self.login == Some(false),
            Action::DisableLogin => self.login == Some(true),
            Action::About | Action::Quit => true,
        }
    }
}

const CLI: &str = if cfg!(windows) {
    "remuda.exe"
} else {
    "remuda"
};

#[derive(Clone)]
struct Discovery {
    cli: Option<PathBuf>,
    anchor: PathBuf,
    default_bin: Option<PathBuf>,
}

impl Discovery {
    fn observe(&self) -> Installation {
        let defaults = self.default_bin.as_deref();
        let cli = self
            .cli
            .iter()
            .cloned()
            .chain(defaults.map(|bin| bin.join(CLI)))
            .find(|path| path.is_absolute() && path.is_file());
        let sibling = self.anchor.with_file_name(browser::EXECUTABLE);
        let standalone_browser = std::iter::once(sibling)
            .chain(defaults.map(|bin| bin.join(browser::EXECUTABLE)))
            .find(|path| path.is_absolute() && path.is_file());
        Installation {
            cli,
            standalone_browser,
        }
    }
}

fn default_bin() -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("REMUDA_INSTALL_DIR").or_else(|| {
        if cfg!(windows) {
            absolute("LOCALAPPDATA").map(|base| base.join("Programs/remuda/bin"))
        } else {
            absolute("HOME").map(|home| home.join(".local/bin"))
        }
    })
}

#[derive(Clone)]
struct Installation {
    cli: Option<PathBuf>,
    standalone_browser: Option<PathBuf>,
}

impl Installation {
    fn browser(&self) -> Option<PathBuf> {
        self.cli
            .as_deref()
            .and_then(|cli| browser::launch_path(cli, BUILD_VERSION).ok().flatten())
            .filter(|path| path.is_file())
            .or_else(|| self.standalone_browser.clone())
    }

    fn components(&self) -> Components {
        let cli = self.cli.as_deref();
        let installed = cli.is_some_and(|cli| {
            daemon::executable::companion(cli).is_ok_and(|path| path.is_some())
                || cli
                    .with_file_name(if cfg!(windows) {
                        "remuda-session-host.exe"
                    } else {
                        "remuda-session-host"
                    })
                    .is_file()
        });
        let status = onboarding::local_node(&daemon::socket_path("default"), cli);
        let running = cli.is_some() && matches!(status, LocalNode::Running(_));
        Components {
            browser: self.browser().is_some(),
            managed: cli.is_some(),
            node: installed || running,
            running,
            can_start: installed && matches!(status, LocalNode::Stopped),
            login: cli.and_then(|cli| login::status(cli).ok()),
        }
    }

    fn open_browser(&self, args: &[&str]) -> Result<(), String> {
        let gui = self
            .browser()
            .ok_or("The Remuda Browser is not installed.")?;
        let mut command = background_command(&gui);
        command.args(args);
        if let Some(cli) = &self.cli {
            command.env(TRAY_CLI_ENV, cli);
        }
        launch(command)
    }

    fn cli(&self) -> Result<&Path, String> {
        self.cli
            .as_deref()
            .ok_or_else(|| "The Remuda CLI is not installed.".into())
    }

    fn command(&self, args: &[&str]) -> Result<std::process::Output, String> {
        let cli = self.cli()?;
        let mut command = background_command(cli);
        command.args(args);
        if let Some(directory) = cli.parent() {
            command.env("REMUDA_INSTALL_DIR", directory);
        }
        let output = command.output().map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(output)
        } else {
            let details = output_text(&output);
            Err(if details.is_empty() {
                format!("Remuda exited with {}", output.status)
            } else {
                details
            })
        }
    }
}

struct Notice {
    title: &'static str,
    text: String,
    warning: bool,
    copy: Option<String>,
}

struct Tray {
    discovery: Discovery,
    components: Arc<Mutex<Components>>,
    notices: mpsc::Receiver<Notice>,
    sender: mpsc::Sender<Notice>,
    busy: Arc<AtomicBool>,
}

impl Tray {
    fn new(discovery: Discovery) -> Self {
        let initial = discovery.observe();
        let components = Arc::new(Mutex::new(initial.components()));
        let reader = discovery.clone();
        let state = Arc::clone(&components);
        std::thread::spawn(move || loop {
            let installation = reader.observe();
            *state.lock().expect("tray component state") = installation.components();
            if let Some(cli) = installation.cli.as_deref() {
                watch_updates(cli);
            }
            std::thread::sleep(Duration::from_secs(2));
        });
        let (sender, notices) = mpsc::channel();
        Self {
            discovery,
            components,
            notices,
            sender,
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    fn components(&self) -> Components {
        *self.components.lock().expect("tray component state")
    }

    fn show_notices(&self) {
        while let Ok(notice) = self.notices.try_recv() {
            native::show_notice(&notice);
        }
    }

    fn dispatch(&self, action: Action) {
        if !self.components().shows(action) {
            return;
        }
        if action == Action::Stop
            && !native::confirm_stop("Stop the local Node? This ends its running sessions.")
        {
            return;
        }
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let busy = Arc::clone(&self.busy);
        let installation = self.discovery.observe();
        let state = Arc::clone(&self.components);
        let notices = self.sender.clone();
        std::thread::spawn(move || {
            let notice = perform(&installation, action).unwrap_or_else(|text| {
                Some(Notice {
                    title: "Remuda",
                    text,
                    warning: true,
                    copy: None,
                })
            });
            if let Some(notice) = notice {
                let _ = notices.send(notice);
            }
            let snapshot = installation.components();
            *state.lock().expect("tray component state") = snapshot;
            busy.store(false, Ordering::Release);
        });
    }
}

fn perform(installation: &Installation, action: Action) -> Result<Option<Notice>, String> {
    let _update = matches!(action, Action::UpgradeNode | Action::UpgradeBrowser)
        .then(|| installation.cli().and_then(update_lock))
        .transpose()?;
    let (title, text) = match action {
        Action::Open => return installation.open_browser(&[]).map(|()| None),
        Action::Connect => {
            return installation
                .open_browser(&["--browser-picker"])
                .map(|()| None)
        }
        Action::Updates => return installation.open_browser(&["--updates"]).map(|()| None),
        Action::Start => (
            "Start Node",
            output_text(&installation.command(&["daemon", "start"])?),
        ),
        Action::Stop => (
            "Stop Node",
            output_text(&installation.command(&["stop", "--force"])?),
        ),
        Action::UpgradeNode => (
            "Update Node",
            output_text(&installation.command(&["daemon", "upgrade"])?),
        ),
        Action::UpgradeBrowser => {
            let output = installation.command(&["app", "browser", "upgrade"])?;
            installation.open_browser(&[])?;
            ("Update Browser", output_text(&output))
        }
        Action::Status => (
            "Node status",
            output_text(&installation.command(&["doctor"])?),
        ),
        Action::Invite if installation.browser().is_some() => {
            return installation
                .open_browser(&["--browser-invite"])
                .map(|()| None)
        }
        Action::Invite => {
            let output = installation.command(&["cluster", "invite", "--owner"])?;
            let encoded = std::str::from_utf8(&output.stdout)
                .map_err(|_| "The Node returned an invalid invitation.")?;
            let invitation = PairedInvitation::decode(encoded.trim())
                .map_err(|_| "The Node returned an invalid invitation.")?;
            let link = invitation
                .browser_link()
                .map_err(|error| error.to_string())?;
            return Ok(Some(Notice {
                title: "Invite Remuda Browser",
                text: "Copy the pairing link and open it on the device you want to pair.".into(),
                warning: false,
                copy: Some(link.as_str().into()),
            }));
        }
        Action::EnableLogin | Action::DisableLogin => {
            login::set(installation.cli()?, action == Action::EnableLogin)
                .map_err(|error| error.to_string())?;
            return Ok(None);
        }
        Action::About => {
            let status = onboarding::local_node(
                &daemon::socket_path("default"),
                installation.cli.as_deref(),
            );
            let cli = installation
                .command(&["--version"])
                .ok()
                .map(|output| output_text(&output))
                .unwrap_or_else(|| "Unavailable".into());
            let details = format!(
                "Running tray: {BUILD_VERSION}\nInstalled CLI: {cli}\nRunning daemon (default): {}\nUpdate channel: {}",
                status.description(), distribution::channel(),
            );
            if installation.browser().is_some() {
                return installation
                    .open_browser(&["--tray-about", &details])
                    .map(|()| None);
            }
            ("About Remuda", details)
        }
        Action::Quit => return Ok(None),
    };
    let text = if text.is_empty() {
        "Completed.".into()
    } else {
        text
    };
    Ok(Some(Notice {
        title,
        copy: Some(text.clone()),
        text,
        warning: false,
    }))
}

fn output_text(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

static UPDATE_AVAILABLE: AtomicBool = AtomicBool::new(false);

pub fn watch_updates(cli: &Path) {
    static WATCH: Once = Once::new();
    let installation = Installation {
        cli: Some(cli.into()),
        standalone_browser: None,
    };
    WATCH.call_once(|| {
        std::thread::spawn(move || loop {
            let available = installation
                .command(&["upgrade", "--status-json"])
                .ok()
                .and_then(|output| serde_json::from_slice::<UpdateStatus>(&output.stdout).ok())
                .is_some_and(|status| {
                    status
                        .components
                        .iter()
                        .any(|row| row.upgrade_args().is_some())
                });
            UPDATE_AVAILABLE.store(available, Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(30 * 60));
        });
    });
}

pub fn updates_available() -> bool {
    UPDATE_AVAILABLE.load(Ordering::Relaxed)
}

/// Report a desktop error when a Browser window could not be opened.
pub fn show_error(title: &'static str, message: String) {
    native::show_notice(&Notice {
        title,
        text: message,
        warning: true,
        copy: None,
    });
}

/// Run on the desktop main thread. An older CLI may still invoke Browser --tray.
pub fn run(cli: Option<&Path>, anchor: PathBuf) -> io::Result<()> {
    let runtime = lock_directory()?;
    std::fs::create_dir_all(&runtime)?;
    let _lock = match lock::acquire(&runtime.join("remuda-tray.lock"), &lock::info_line("tray"))? {
        Outcome::Acquired(lock) => lock,
        Outcome::Held(_) => return Ok(()),
    };
    native::run(Tray::new(Discovery {
        cli: cli.map(Path::to_path_buf),
        anchor,
        default_bin: default_bin(),
    }))
}

fn background_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn launch(mut command: Command) -> Result<(), String> {
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(target_os = "macos")]
fn lock_directory() -> io::Result<PathBuf> {
    Ok(remuda::connection::ipc::runtime_dir())
}

#[cfg(windows)]
fn lock_directory() -> io::Result<PathBuf> {
    // Match the legacy Browser tray lock, including on CLI/Browser version skew.
    let absolute = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_DATA_HOME")
        .or_else(|| absolute("LOCALAPPDATA"))
        .or_else(|| absolute("USERPROFILE").map(|profile| profile.join("AppData/Local")))
        .map(|base| base.join("remuda/tray"))
        .ok_or_else(|| io::Error::other("cannot find the Windows user data directory"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_installed_components_in_either_order_without_restarting() {
        let root = tempfile::tempdir().unwrap();
        let paths = root.path();
        let cli = paths.join(CLI);
        let gui = paths.join(browser::EXECUTABLE);
        for first in [&cli, &gui] {
            let discovery = Discovery {
                cli: None,
                anchor: paths.join("portable/tray"),
                default_bin: Some(paths.into()),
            };
            assert!(discovery.observe().cli.is_none());
            assert!(discovery.observe().standalone_browser.is_none());
            std::fs::write(first, []).unwrap();
            assert_eq!(discovery.observe().cli.is_some(), first == &cli);
            assert_eq!(
                discovery.observe().standalone_browser.is_some(),
                first == &gui
            );
            let other = if first == &cli { &gui } else { &cli };
            std::fs::write(other, []).unwrap();
            assert_eq!(discovery.observe().cli.as_deref(), Some(cli.as_path()));
            assert_eq!(
                discovery.observe().standalone_browser.as_deref(),
                Some(gui.as_path())
            );
            std::fs::remove_file(first).unwrap();
            std::fs::remove_file(other).unwrap();
        }
    }

    #[test]
    fn grouped_menu_keeps_each_eligible_action_and_no_empty_separators() {
        for browser in [false, true] {
            for (node, running, can_start) in [
                (false, false, false),
                (true, false, true),
                (true, true, false),
            ] {
                for login in [None, Some(false), Some(true)] {
                    let components = Components {
                        browser,
                        managed: node || login.is_some(),
                        node,
                        running,
                        can_start,
                        login,
                    };
                    let menu = menu_entries(components);
                    assert!(!matches!(menu.first(), Some(MenuEntry::Separator)));
                    assert!(!matches!(menu.last(), Some(MenuEntry::Separator)));
                    assert!(!menu
                        .windows(2)
                        .any(|pair| matches!(pair, [MenuEntry::Separator, MenuEntry::Separator])));
                    let mut actions = Vec::new();
                    for item in menu {
                        match item {
                            MenuEntry::Action(action) => actions.push(action),
                            MenuEntry::Submenu(_, members) => {
                                let before = actions.len();
                                actions.extend(
                                    members
                                        .iter()
                                        .copied()
                                        .filter(|action| components.shows(*action)),
                                );
                                assert!(actions.len() > before);
                            }
                            MenuEntry::Separator => {}
                        }
                    }
                    actions.sort_by_key(|action| *action as u8);
                    assert_eq!(
                        actions,
                        ACTIONS
                            .iter()
                            .copied()
                            .filter(|action| components.shows(*action))
                            .collect::<Vec<_>>()
                    );
                    assert!(actions
                        .iter()
                        .all(|action| Action::from_id(*action as usize) == Some(*action)));
                }
            }
        }
    }

    #[test]
    fn the_same_tray_exposes_only_the_installed_roles() {
        let node = Components {
            node: true,
            running: true,
            ..Components::default()
        };
        assert!(node.shows(Action::Status));
        assert!(node.shows(Action::Invite));
        assert!(node.shows(Action::UpgradeNode));
        assert!(!node.shows(Action::Open));
        assert!(!node.shows(Action::UpgradeBrowser));
        assert!(!node.shows(Action::Start));
        assert!(node.shows(Action::Stop));

        let browser = Components {
            browser: true,
            managed: true,
            ..Components::default()
        };
        assert!(browser.shows(Action::Open));
        assert!(browser.shows(Action::Connect));
        assert!(browser.shows(Action::UpgradeBrowser));
        assert!(!browser.shows(Action::Status));
        assert!(!browser.shows(Action::Stop));
        let portable = Components {
            managed: false,
            ..browser
        };
        assert!(portable.shows(Action::Connect));
        assert!(!portable.shows(Action::UpgradeBrowser));

        let desktop = Components {
            browser: true,
            node: true,
            can_start: true,
            ..Components::default()
        };
        assert!(desktop.shows(Action::Start));
        assert!(desktop.shows(Action::Connect));
        assert!(!desktop.shows(Action::Invite));
        assert!(desktop.shows(Action::Quit));
    }
}
