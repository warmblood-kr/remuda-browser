//! OS notification presentation is independent of workspace event delivery.

#[cfg(target_os = "macos")]
pub(crate) mod macos;

#[derive(Clone, Copy)]
pub struct NotificationHooks {
    #[cfg(not(target_os = "macos"))]
    pub enable: fn(),
    pub show: fn(&str, &str, &str, bool),
}

impl Default for NotificationHooks {
    fn default() -> Self {
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        return Self {
            #[cfg(target_os = "ios")]
            enable: apple::enable,
            show: apple::show,
        };
        #[cfg(target_os = "windows")]
        return Self {
            enable: super::windows::notifications::enable,
            show: super::windows::notifications::show,
        };
        #[cfg(not(any(target_os = "ios", target_os = "macos", target_os = "windows")))]
        Self {
            enable: || {},
            show: |_, _, _, _| {},
        }
    }
}

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

const TEST_EVENT_ID: &str = "remuda-notification-test";
const OPEN_REMUDA: &str = "Open Remuda to view.";
type Activations = VecDeque<(String, Instant)>;
static ACTIVATIONS: Mutex<Activations> = Mutex::new(VecDeque::new());
static REPLY_SOUND: AtomicBool = AtomicBool::new(false);

pub(crate) fn reply_sound() -> bool {
    REPLY_SOUND.load(Ordering::Relaxed)
}

pub(crate) fn toggle_reply_sound() {
    REPLY_SOUND.fetch_xor(true, Ordering::Relaxed);
}

pub(crate) fn activate(id: String) {
    if id.len() > 128 || id.is_empty() {
        return;
    }
    let mut pending = ACTIVATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if pending.len() == 16 {
        pending.pop_front();
    }
    pending.push_back((id, Instant::now()));
}

pub(crate) fn take_activation_for(has_event: impl Fn(&str) -> bool) -> Option<Option<String>> {
    let mut pending = ACTIVATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    pending.retain(|(_, at)| at.elapsed() < Duration::from_secs(30));
    if let Some(index) = pending
        .iter()
        .position(|(id, _)| id == TEST_EVENT_ID || has_event(id))
    {
        let (id, _) = pending.remove(index)?;
        return Some((id != TEST_EVENT_ID).then_some(id));
    }
    if pending
        .front()
        .is_some_and(|(_, at)| at.elapsed() >= Duration::from_secs(15))
    {
        pending.pop_front();
        return Some(None);
    }
    None
}

pub(super) fn initialize() {
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    apple::initialize();
    #[cfg(target_os = "windows")]
    super::windows::notifications::enable();
}

#[cfg(not(target_os = "macos"))]
pub(super) fn test_notification(hooks: NotificationHooks) {
    (hooks.show)(TEST_EVENT_ID, "Remuda test notification", OPEN_REMUDA, true);
}

pub(super) fn present(
    hooks: NotificationHooks,
    event: &remuda_core::workspace::events::Event,
    activation_id: &str,
) {
    #[cfg(target_os = "macos")]
    if !apple::available() {
        return;
    }
    static DELIVERED: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
    {
        let mut delivered = DELIVERED.lock().unwrap_or_else(|error| error.into_inner());
        if delivered.contains(&event.id) {
            return;
        }
        delivered.push_back(event.id.clone());
        if delivered.len() > 256 {
            delivered.pop_front();
        }
    }
    if !claim_desktop_event(&event.id) {
        return;
    }
    let (title, body, sound) = content(&event.kind);
    (hooks.show)(activation_id, &title, body, sound);
}

fn content(kind: &remuda_core::workspace::events::Kind) -> (String, &str, bool) {
    use remuda_core::workspace::events::Kind;
    let title = crate::workspace::events::title(kind);
    match kind {
        Kind::SessionAttention { session, .. } | Kind::AutoReviewDenied { session, .. } => {
            let session: String = session
                .chars()
                .filter(|ch| !ch.is_control())
                .take(80)
                .collect();
            (format!("{title} · {session}"), OPEN_REMUDA, true)
        }
        Kind::ChatReply {
            subject, preview, ..
        } => {
            let body = [preview.as_str(), subject.as_str()]
                .into_iter()
                .find(|value| !value.is_empty())
                .unwrap_or(OPEN_REMUDA);
            (title, body, reply_sound())
        }
    }
}

#[cfg(test)]
#[test]
fn native_chat_alert_uses_preview_then_subject() {
    use remuda_core::workspace::events::Kind;

    let reply = |preview: &str| Kind::ChatReply {
        thread_id: "thread".into(),
        sender: "builder".into(),
        subject: "Re: build".into(),
        preview: preview.into(),
    };
    let alert = reply("Tests passed.");
    let (title, body, _) = content(&alert);
    assert_eq!(title, "New chat reply · builder");
    assert_eq!(body, "Tests passed.");
    assert_eq!(content(&reply("")).1, "Re: build");
}

// The tray may open the same workspace in multiple processes. Claim only
// the event ID, with no message text or route, within the user's cache.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn claim_desktop_event(id: &str) -> bool {
    use std::{fs, io, path::PathBuf};
    if !(16..=64).contains(&id.len()) || !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return true;
    }
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches"))
            })
    };
    let Some(directory) = base
        .filter(|base| base.is_absolute())
        .map(|base| base.join("remuda/workspace-notification-delivery"))
    else {
        return true;
    };
    if fs::create_dir_all(&directory).is_err() {
        return true;
    }
    static LAST_CLEAN: Mutex<Option<Instant>> = Mutex::new(None);
    let cleanup = {
        let mut last = LAST_CLEAN.lock().unwrap_or_else(|error| error.into_inner());
        if last.is_none_or(|at| at.elapsed() > Duration::from_secs(900)) {
            *last = Some(Instant::now());
            true
        } else {
            false
        }
    };
    if cleanup {
        for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
            if entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|changed| {
                    changed
                        .elapsed()
                        .is_ok_and(|age| age > Duration::from_secs(3600))
                })
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    !matches!(
        fs::OpenOptions::new().write(true).create_new(true).open(directory.join(id)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists
    )
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn claim_desktop_event(_: &str) -> bool {
    true
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple {
    use std::ffi::{c_char, CStr, CString};

    extern "C" {
        #[cfg(target_os = "macos")]
        fn remuda_notifications_available() -> bool;
        fn remuda_notifications_initialize();
        #[cfg(target_os = "ios")]
        fn remuda_notifications_enable();
        fn remuda_notifications_show(
            id: *const c_char,
            title: *const c_char,
            body: *const c_char,
            sound: bool,
        );
    }

    #[cfg(target_os = "macos")]
    pub(super) fn available() -> bool {
        unsafe { remuda_notifications_available() }
    }

    pub(super) fn initialize() {
        unsafe { remuda_notifications_initialize() };
    }

    #[cfg(target_os = "ios")]
    pub(super) fn enable() {
        unsafe { remuda_notifications_enable() };
    }

    #[unsafe(no_mangle)]
    extern "C" fn remuda_notification_activate(id: *const c_char) {
        // Foundation keeps the UTF-8 pointer valid for this call.
        if !id.is_null() {
            if let Ok(id) = unsafe { CStr::from_ptr(id) }.to_str() {
                super::activate(id.into());
            }
        }
    }

    pub(super) fn show(id: &str, title: &str, body: &str, sound: bool) {
        if let (Ok(id), Ok(title), Ok(body)) =
            (CString::new(id), CString::new(title), CString::new(body))
        {
            unsafe { remuda_notifications_show(id.as_ptr(), title.as_ptr(), body.as_ptr(), sound) };
        }
    }
}
