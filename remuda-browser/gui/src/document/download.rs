//! Save the original document and hand it to a platform file handler on request.

use gpui::{App, Task, Window};
use std::{path::Path, sync::Arc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Save,
    Open,
}

impl Action {
    pub(super) fn opens_file(self) -> bool {
        self == Self::Open
    }

    pub(super) fn open_label() -> &'static str {
        if cfg!(target_os = "ios") {
            "Open in an app"
        } else {
            "Download and open"
        }
    }
}

#[cfg(target_os = "android")]
pub(super) fn start(
    action: Action,
    filename: String,
    bytes: Arc<[u8]>,
    _: &Window,
    cx: &App,
) -> Task<Option<String>> {
    let destination = cx
        .try_global::<super::webview::Documents>()
        .ok_or_else(|| "Android file picker is unavailable".to_string())
        .and_then(|host| host.0.save(&filename, &bytes, action.opens_file()));
    cx.spawn(async move |_| {
        let result = match destination {
            Ok(receiver) => receiver
                .recv()
                .await
                .unwrap_or_else(|_| Err("The save dialog closed unexpectedly.".into())),
            Err(error) => Err(error),
        };
        match result {
            Ok(true) => Some(format!("Saved {filename}")),
            Ok(false) => None,
            Err(error) => Some(error),
        }
    })
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
pub(super) struct DownloadOpener(pub(super) fn(&std::path::Path) -> Result<(), String>);

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
impl gpui::Global for DownloadOpener {}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) fn start(
    action: Action,
    filename: String,
    bytes: Arc<[u8]>,
    _: &Window,
    cx: &App,
) -> Task<Option<String>> {
    let home = std::env::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let downloads = home.join("Downloads");
    let directory = if downloads.is_dir() {
        &downloads
    } else {
        &home
    };
    let destination = cx.prompt_for_new_path(directory, Some(&filename));
    let open: fn(&Path) -> Result<(), String> = open_saved;
    #[cfg(test)]
    let open = cx
        .try_global::<DownloadOpener>()
        .map_or(open, |opener| opener.0);
    cx.spawn(async move |cx| match destination.await {
        Ok(Ok(Some(path))) => Some(
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = save(&path, &bytes) {
                        return format!("Could not save document: {error}");
                    }
                    let saved = format!("Saved {}", path.display());
                    if !action.opens_file() {
                        return saved;
                    }
                    if !can_open(&path) {
                        return format!("{saved}. Choose a document file type to open it.");
                    }
                    match open(&path) {
                        Ok(()) => saved,
                        Err(error) => format!("Could not open the saved file: {error}"),
                    }
                })
                .await,
        ),
        Ok(Ok(None)) => None,
        Ok(Err(error)) => Some(format!("Could not open save dialog: {error}")),
        Err(_) => Some("The save dialog closed unexpectedly.".into()),
    })
}

#[cfg(target_os = "ios")]
pub(super) fn start(
    action: Action,
    filename: String,
    bytes: Arc<[u8]>,
    window: &Window,
    cx: &App,
) -> Task<Option<String>> {
    window.spawn(cx, async move |cx| {
        let result = cx
            .background_executor()
            .spawn({
                let filename = filename.clone();
                async move {
                    let directory = tempfile::tempdir()?;
                    let path = directory.path().join(filename);
                    save(&path, &bytes)?;
                    Ok::<_, std::io::Error>((directory, path))
                }
            })
            .await;
        // Keep the staging directory alive until UIKit finishes exporting or handing off.
        let (_directory, path) = match result {
            Ok(staged) => staged,
            Err(error) => return Some(format!("Could not prepare document: {error}")),
        };
        match cx.update(|window, _| ios::present(window, &path, action)) {
            Ok(Ok(done)) => match done.recv().await {
                Ok(true) if !action.opens_file() => Some(format!("Saved {filename}")),
                Ok(_) => None,
                Err(error) => Some(format!("Could not use the file: {error}")),
            },
            Ok(Err(error)) => Some(error),
            Err(error) => Some(error.to_string()),
        }
    })
}

// A document action must not act as a program launcher. Download remains
// available, including for bundles, executables, and shortcuts.
pub(super) fn can_open(name: &Path) -> bool {
    let extension = name
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .trim_end_matches(['.', ' '])
        .to_ascii_lowercase();
    let launchable = [
        "apk",
        "apks",
        "app",
        "appref-ms",
        "bat",
        "cmd",
        "com",
        "command",
        "cpl",
        "desktop",
        "exe",
        "gadget",
        "hta",
        "inf",
        "ins",
        "isp",
        "jar",
        "js",
        "jse",
        "lnk",
        "msc",
        "msi",
        "msp",
        "pif",
        "pkg",
        "ps1",
        "reg",
        "scf",
        "scr",
        "sh",
        "url",
        "vb",
        "vbe",
        "vbs",
        "webloc",
        "ws",
        "wsc",
        "wsf",
        "wsh",
        "xapk",
    ];
    !extension.is_empty() && !launchable.contains(&extension.as_str())
}

pub(super) fn safe_filename(name: &str) -> String {
    let name = name.replace(['/', '\\', ':', '<', '>', '"', '|', '?', '*'], "_");
    let name = name.trim_matches(|c: char| c.is_control() || c == '.' || c == ' ');
    if name.is_empty() || name.chars().any(char::is_control) {
        return "document".into();
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        upper.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    }) {
        return format!("_{name}");
    }
    name.into()
}

#[cfg(not(target_os = "android"))]
fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(windows)]
fn open_saved(path: &Path) -> Result<(), String> {
    use std::{os::windows::ffi::OsStrExt as _, ptr::null};
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let operation: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    // Shell document associations can use apartment-threaded COM extensions.
    let initialized =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() };
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if initialized {
        unsafe { CoUninitialize() };
    }
    match result {
        0..=32 => Err(format!(
            "Windows could not open the file with its associated app (error {result})."
        )),
        _ => Ok(()),
    }
}

#[cfg(not(any(windows, target_os = "ios", target_os = "android")))]
fn open_saved(path: &Path) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let result = std::process::Command::new(opener)
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;
    if result.status.success() {
        Ok(())
    } else {
        let error = String::from_utf8_lossy(&result.stderr);
        let error = error.trim();
        Err(if error.is_empty() {
            "There is no app available to open this file.".into()
        } else {
            error.to_owned()
        })
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::Action;
    use gpui::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::{c_char, c_void, CString};

    type Completion = async_channel::Sender<bool>;

    extern "C" {
        fn remuda_ios_document_action(
            view: *mut c_void,
            path: *const c_char,
            open: bool,
            context: *mut c_void,
            completion: extern "C" fn(*mut c_void, bool),
        ) -> bool;
    }

    extern "C" fn complete(context: *mut c_void, saved: bool) {
        let sender = unsafe { Box::from_raw(context.cast::<Completion>()) };
        let _ = sender.try_send(saved);
    }

    pub(super) fn present(
        window: &Window,
        path: &std::path::Path,
        action: Action,
    ) -> Result<async_channel::Receiver<bool>, String> {
        let handle = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
        let RawWindowHandle::UiKit(handle) = handle.as_raw() else {
            return Err("iOS document controls are unavailable.".into());
        };
        let path =
            CString::new(path.as_os_str().as_encoded_bytes()).map_err(|error| error.to_string())?;
        let (sender, receiver) = async_channel::bounded(1);
        let context = Box::into_raw(Box::new(sender)).cast();
        // UIKit retains the callback context only after successfully presenting.
        let presented = unsafe {
            remuda_ios_document_action(
                handle.ui_view.as_ptr(),
                path.as_ptr(),
                action.opens_file(),
                context,
                complete,
            )
        };
        if presented {
            Ok(receiver)
        } else {
            unsafe { drop(Box::from_raw(context.cast::<Completion>())) };
            Err(if action.opens_file() {
                "No app is available to open this file. You can still download it.".into()
            } else {
                "The Files picker is unavailable.".into()
            })
        }
    }
}
