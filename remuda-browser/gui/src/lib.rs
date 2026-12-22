mod connection;
mod document;
mod platform;
mod terminal;
mod theme;
mod widgets;
mod workspace;

#[cfg(target_os = "android")]
pub use document::webview::{AndroidDocument, AndroidDocumentHost, AndroidDocumentSurface};
#[cfg(target_os = "android")]
pub use remuda_client_core::pairing::{OperatorGateway, PairedProfile};

/// Device-owned storage for saved cluster profiles and client credentials.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub trait PairingCredentials: Send + Sync + 'static {
    fn read(&self, account: &str) -> std::io::Result<Option<zeroize::Zeroizing<Vec<u8>>>>;
    fn write(&self, account: &str, data: &[u8]) -> std::io::Result<()>;
    fn remove(&self, account: &str) -> std::io::Result<()>;
}

/// Platform navigation events received by the shared mobile workspace.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub enum MobileEvent {
    OpenUrl(String),
    ScannedInvitation(remuda::net::paired_workspace::PairedInvitation),
    #[cfg(target_os = "android")]
    Back,
    #[cfg(target_os = "android")]
    ViewportChanged,
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub fn submit_invitation_scan(events: &async_channel::Sender<MobileEvent>, value: &str) -> bool {
    remuda::net::paired_workspace::PairedInvitation::decode_browser_link(value).is_ok_and(
        |invite| {
            events
                .try_send(MobileEvent::ScannedInvitation(invite))
                .is_ok()
        },
    )
}

#[cfg(target_os = "android")]
pub use platform::notifications::NotificationHooks;

/// Dispatch an Android system notification through the workspace's activation path.
#[cfg(target_os = "android")]
pub fn activate_notification(id: String) {
    platform::notifications::activate(id);
}

/// Run the shared paired workspace on an Android host's GPUI application.
#[cfg(target_os = "android")]
pub fn run_android(
    application: gpui::Application,
    credentials: std::sync::Arc<dyn PairingCredentials>,
    events: async_channel::Receiver<MobileEvent>,
    documents: std::rc::Rc<dyn AndroidDocumentHost>,
    viewport: fn(&gpui::Window) -> gpui::Bounds<gpui::Pixels>,
    notifications: NotificationHooks,
    scan_invitation: platform::InvitationScanner,
) {
    workspace::run_paired(
        application,
        credentials,
        events,
        platform::WorkspacePlatform::touch(viewport)
            .with_notifications(notifications)
            .with_invitation_scanner(scan_invitation),
        |cx| {
            platform::mobile_font::register_ui_fallback(cx);
            platform::mobile_font::register_terminal_font(cx);
            cx.set_global(document::webview::Documents(documents));
        },
    );
}

/// Preserve an existing Android pairing when the shared workspace is opened.
#[cfg(target_os = "android")]
pub fn import_android_pairing(
    credentials: &dyn PairingCredentials,
    profile: PairedProfile,
    key: &[u8],
) -> std::io::Result<()> {
    workspace::import_paired_profile(credentials, profile, key)
}

#[cfg(not(target_os = "android"))]
pub fn run() {
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some("--internal-font-check") {
        gpui_kit::platform::headless().run(|app| {
            let has_fonts = !app.text_system().all_font_names().is_empty();
            if !has_fonts {
                eprintln!("GPUI macOS text backend did not enumerate any fonts");
            }
            std::process::exit(i32::from(!has_fonts));
        });
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if matches!(
        std::env::args().nth(1).as_deref(),
        None | Some("--browser-auto")
    ) {
        use remuda::workspace::onboarding::{self, LocalNode};
        let node = onboarding::local_node(
            &remuda_client_core::ipc::socket_path("default"),
            onboarding::desktop_cli().as_deref(),
        );
        if !matches!(node, LocalNode::Running(_)) {
            platform::tray::pick_workspace(node);
            return;
        }
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--browser-picker")) {
        platform::tray::pick_browser();
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--browser-invite")) {
        platform::tray::invite_window();
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--updates")) {
        platform::tray::updates_window();
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--tray-about")) {
        if let Some(details) = std::env::args_os()
            .nth(2)
            .and_then(|value| value.into_string().ok())
        {
            platform::tray::about_window(details);
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--tray")) {
        #[cfg(any(target_os = "macos", windows))]
        std::process::exit(platform::tray::main());
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            eprintln!("The Remuda tray is available on macOS and Windows");
            std::process::exit(2);
        }
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-build-id") {
        use std::io::Write;
        if std::env::args().len() != 2 {
            std::process::exit(2);
        }
        let status = writeln!(
            std::io::stdout().lock(),
            "{}",
            remuda::distribution::BUILD_VERSION
        );
        std::process::exit(i32::from(status.is_err()));
    }
    workspace::run();
}
