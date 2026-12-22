use crate::{submit_invitation_scan, MobileEvent};
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::{c_char, c_void, CStr},
    io,
    sync::OnceLock,
};

static EVENTS: OnceLock<async_channel::Sender<MobileEvent>> = OnceLock::new();

extern "C" {
    fn remuda_ios_scan_invitation(
        view: *mut c_void,
        scanned: extern "C" fn(*const c_char) -> bool,
    ) -> bool;
}

pub(crate) fn install(events: async_channel::Sender<MobileEvent>) {
    let _ = EVENTS.set(events);
}

extern "C" fn scanned(value: *const c_char) -> bool {
    // The bridge supplies a non-null UTF-8 string for the duration of this callback.
    let value = unsafe { CStr::from_ptr(value) }.to_str();
    matches!((EVENTS.get(), value), (Some(events), Ok(value)) if submit_invitation_scan(events, value))
}

pub(crate) fn open(window: &Window) -> io::Result<()> {
    let handle = HasWindowHandle::window_handle(window).map_err(io::Error::other)?;
    let RawWindowHandle::UiKit(handle) = handle.as_raw() else {
        return Err(io::Error::other("The camera requires an iOS window."));
    };
    if unsafe { remuda_ios_scan_invitation(handle.ui_view.as_ptr(), scanned) } {
        Ok(())
    } else {
        Err(io::Error::other("Close the current dialog and try again."))
    }
}
