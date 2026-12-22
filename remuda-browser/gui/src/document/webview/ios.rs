//! Wry's iOS child uses the parent frame at creation and does not implement set_bounds.
use gpui::{canvas, prelude::*, AnyElement, Entity};
use gpui_webview::WebView;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use std::{cell::Cell, rc::Rc};
use wry::WebViewExtIOS;

pub(super) fn element(view: Entity<WebView>, framed: Rc<Cell<bool>>) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, app| {
            let view = view.read(app);
            let frame = bounds.intersect(&window.content_mask().bounds);
            let show = view.visible() && !frame.is_empty();
            framed.set(show);
            let native = view.raw().webview();
            // The WebView is a child of GPUI's UIKit view and both share logical points.
            unsafe {
                let _: () = objc2::msg_send![&*native, setHidden: !show];
                if show {
                    let frame = CGRect::new(
                        CGPoint::new(f64::from(frame.origin.x), f64::from(frame.origin.y)),
                        CGSize::new(f64::from(frame.size.width), f64::from(frame.size.height)),
                    );
                    let _: () = objc2::msg_send![&*native, setFrame: frame];
                }
            }
        },
    )
    .size_full()
    .into_any_element()
}

pub(super) fn print(view: &WebView, title: &str) -> Result<(), String> {
    use objc2::{rc::Retained, MainThreadMarker};
    use objc2_foundation::NSString;
    use objc2_ui_kit::{UIPrintFormatter, UIPrintInfo, UIPrintInteractionController, UIView};

    let main_thread = MainThreadMarker::new().ok_or("Printing requires the main thread.")?;
    let native = view.raw().webview();
    let host: Option<Retained<UIView>> = unsafe { objc2::msg_send![&*native, superview] };
    let host = host.ok_or("The document is not attached to its window.")?;
    let formatter: Retained<UIPrintFormatter> =
        unsafe { objc2::msg_send![&*native, viewPrintFormatter] };
    let frame: CGRect = unsafe { objc2::msg_send![&*native, frame] };
    let print_info = UIPrintInfo::printInfo(main_thread);
    print_info.setJobName(&NSString::from_str(title));
    let controller = UIPrintInteractionController::sharedPrintController(main_thread);
    controller.setPrintInfo(Some(&print_info));
    controller.setPrintFormatter(Some(&formatter));
    let presented = unsafe {
        controller.presentFromRect_inView_animated_completionHandler(
            frame,
            &host,
            true,
            std::ptr::null_mut(),
        )
    };
    if !presented {
        return Err("Print options are unavailable.".into());
    }
    Ok(())
}
