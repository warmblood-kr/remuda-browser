use gpui::{point, px, Bounds, Pixels, Window};
use objc2_ui_kit::UIView;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

fn ui_view(window: &Window) -> Option<&UIView> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::UiKit(handle) = handle.as_raw() else {
        return None;
    };
    // GPUI supplies its live UIView for this handle. Rendering and UIKit
    // layout queries both run on the main thread.
    Some(unsafe { handle.ui_view.cast::<UIView>().as_ref() })
}

fn safe_area(window: &Window, view: &UIView) -> Bounds<Pixels> {
    let safe = view.safeAreaInsets();
    let viewport = window.viewport_size();
    let top = px(safe.top as f32).max(px(0.)).min(viewport.height);
    let left = px(safe.left as f32).max(px(0.)).min(viewport.width);
    let right = (viewport.width - px(safe.right as f32)).max(left);
    let bottom = (viewport.height - px(safe.bottom as f32)).max(top);
    Bounds::from_corners(point(left, top), point(right, bottom))
}

pub(crate) fn usable_bounds(window: &Window) -> Bounds<Pixels> {
    let Some(view) = ui_view(window) else {
        return window.fully_visible_bounds();
    };
    let safe = safe_area(window, view);
    // UIKit's default guide tracks a docked keyboard and falls back to the
    // safe area when the keyboard floats over the content.
    let frame = view.keyboardLayoutGuide().layoutFrame();
    if frame.size.width <= 0. {
        return safe;
    }
    let bottom =
        px((frame.origin.y - view.bounds().origin.y) as f32).clamp(safe.top(), safe.bottom());
    Bounds::from_corners(safe.origin, point(safe.right(), bottom))
}
