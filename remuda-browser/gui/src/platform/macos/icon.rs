use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::{MainThreadMarker, NSData};

fn image(mtm: MainThreadMarker, png: &[u8]) -> Option<Retained<NSImage>> {
    NSImage::initWithData(mtm.alloc(), &NSData::with_bytes(png))
}

pub(crate) fn install() {
    if let Some(mtm) = MainThreadMarker::new() {
        if let Some(icon) = image(mtm, include_bytes!("../../../assets/remuda.png")) {
            let app = NSApplication::sharedApplication(mtm);
            // AppKit retains the image and this function runs on the main thread.
            unsafe { app.setApplicationIconImage(Some(&icon)) };
        }
    }
}
