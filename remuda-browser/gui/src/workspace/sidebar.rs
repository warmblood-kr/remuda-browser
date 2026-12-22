//! The same navigation panel can overlay the workspace or share its width.

use std::time::Duration;

use gpui::{App, FocusHandle, Window};
use gpui_kit::base::{MotionStatus, Transition, TransitionState};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarPlacement {
    Full,
    Overlay,
    Docked,
}

impl SidebarPlacement {
    pub(super) fn for_width(width: f32) -> Self {
        if width < 600. {
            Self::Full
        } else if width < 800. {
            Self::Overlay
        } else {
            Self::Docked
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarGesture {
    Open,
    Close,
}

struct Drag {
    kind: SidebarGesture,
    from: f32,
    progress: f32,
}

pub(super) struct SidebarFrame {
    pub(super) progress: f32,
    pub(super) present: bool,
    pub(super) docked: bool,
}

#[derive(Default)]
pub(super) struct SidebarNavigation {
    open: Option<bool>,
    motion: TransitionState<f32>,
    progress: f32,
    docked: bool,
    drag: Option<Drag>,
    pub(super) restore_focus: Option<FocusHandle>,
    pub(super) restore_after_exit: Option<(Option<FocusHandle>, FocusHandle)>,
}

impl SidebarNavigation {
    pub(super) fn visible(&self, placement: SidebarPlacement, mobile: bool) -> bool {
        self.open
            .unwrap_or(!mobile && placement == SidebarPlacement::Docked)
    }

    pub(super) fn set_open(&mut self, open: bool) {
        self.open = Some(open);
        self.drag = None;
    }

    pub(super) fn frame(
        &mut self,
        placement: SidebarPlacement,
        mobile: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> SidebarFrame {
        let open = self.visible(placement, mobile);
        let (target, duration) = self.drag.as_ref().map_or(
            (if open { 1. } else { 0. }, Duration::from_millis(180)),
            |drag| (drag.progress, Duration::ZERO),
        );
        #[cfg(target_os = "ios")]
        let duration = if objc2_ui_kit::UIAccessibilityIsReduceMotionEnabled() {
            Duration::ZERO
        } else {
            duration
        };
        let sample = self
            .motion
            .sample(target, Transition::new(duration), window, cx);
        self.progress = sample.value;
        let resting = self.drag.is_none()
            && !matches!(sample.status, MotionStatus::Delayed | MotionStatus::Running);
        let present = open || !resting;
        // Keep the body at its existing width until docking or undocking is complete.
        self.docked =
            placement == SidebarPlacement::Docked && present && (self.docked || (open && resting));
        SidebarFrame {
            progress: sample.value,
            present,
            docked: self.docked,
        }
    }

    pub(super) fn gesture(&self) -> Option<SidebarGesture> {
        self.drag.as_ref().map(|drag| drag.kind)
    }

    pub(super) fn begin_gesture(&mut self, kind: SidebarGesture) {
        self.drag = Some(Drag {
            kind,
            from: self.progress,
            progress: self.progress,
        });
    }

    pub(super) fn follow_gesture(&mut self, delta: f32, window: &mut Window, cx: &mut App) {
        if let Some(drag) = &mut self.drag {
            drag.progress = (drag.from + delta).clamp(0., 1.);
            self.motion
                .sample(drag.progress, Transition::new(Duration::ZERO), window, cx);
        }
    }

    pub(super) fn cancel_gesture(&mut self) {
        self.drag = None;
    }
}
