use super::TEST_EVENT_ID;
use async_channel::{Receiver, Sender};
use std::ffi::{c_char, c_int, c_void, CString};

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Check,
    Enable,
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    NotBundled,
    AskPermission,
    Off,
    BannersOff,
    Ready,
    TestSubmitted,
    Failed,
    SettingsFailed,
}

impl Status {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NotBundled => {
                "Run remuda app browser upgrade and reopen Remuda to enable macOS notifications."
            }
            Self::AskPermission => "Remuda Browser has not asked for notification permission yet.",
            Self::Off => "Allow notifications for Remuda Browser in System Settings.",
            Self::BannersOff => "Enable Desktop banners for Remuda Browser in System Settings.",
            Self::Ready => "macOS banners are enabled for Remuda Browser.",
            Self::TestSubmitted => "Test sent to macOS. If no banner appears, check Focus.",
            Self::Failed => "macOS could not complete the notification request.",
            Self::SettingsFailed => "Open System Settings → Notifications → Remuda Browser.",
        }
    }
}

extern "C" {
    fn remuda_macos_notification_action(
        request_permission: bool,
        test_id: *const c_char,
        context: *mut c_void,
        complete: extern "C" fn(*mut c_void, c_int),
    );
    fn remuda_macos_post_pairing(context: *mut c_void, done: extern "C" fn(*mut c_void, bool));
    fn remuda_macos_open_notification_settings() -> bool;
}

pub(crate) fn run(action: Action) -> Receiver<Status> {
    let (sender, receiver) = async_channel::bounded(1);
    let context = Box::into_raw(Box::new(sender)).cast();
    let test_id = matches!(action, Action::Test)
        .then(|| CString::new(TEST_EVENT_ID).expect("static notification ID"));
    // Objective-C copies the ID before returning and completes exactly once.
    unsafe {
        remuda_macos_notification_action(
            !matches!(action, Action::Check),
            test_id.as_ref().map_or(std::ptr::null(), |id| id.as_ptr()),
            context,
            complete,
        );
    }
    receiver
}

extern "C" fn complete(context: *mut c_void, status: c_int) {
    let sender = unsafe { Box::from_raw(context.cast::<Sender<Status>>()) };
    let status = match status {
        0 => Status::NotBundled,
        1 => Status::AskPermission,
        2 => Status::Off,
        3 => Status::BannersOff,
        4 => Status::Ready,
        5 => Status::TestSubmitted,
        _ => Status::Failed,
    };
    let _ = sender.try_send(status);
}

pub(crate) fn open_settings() -> bool {
    unsafe { remuda_macos_open_notification_settings() }
}

pub(crate) fn post_pairing() -> Receiver<bool> {
    let (sender, receiver) = async_channel::bounded(1);
    let context = Box::into_raw(Box::new(sender)).cast();
    unsafe { remuda_macos_post_pairing(context, pairing_posted) };
    receiver
}

extern "C" fn pairing_posted(context: *mut c_void, posted: bool) {
    let sender = unsafe { Box::from_raw(context.cast::<Sender<bool>>()) };
    let _ = sender.try_send(posted);
}
