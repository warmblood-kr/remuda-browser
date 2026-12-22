use crate::platform::ios::dictation::{self, Event};
use crate::terminal::line_input::{
    dictation::DictatedText, LineInput, MOBILE_COMPOSER_BUTTON_HEIGHT,
};
use crate::workspace::LocalGui;
use gpui::{AnyElement, App, Context, Window};

use super::dictation_controls::{self, State};

#[derive(Default)]
pub(in crate::workspace) struct Dictation {
    engine: dictation::Dictation,
    draft: Option<DictatedText>,
    notice: String,
}

impl Dictation {
    pub(in crate::workspace) fn active(&self) -> bool {
        self.engine.active()
    }

    fn toggle(&mut self, editor: &LineInput, window: &mut Window, cx: &mut App) {
        if self.engine.stopping() {
            return;
        }
        if self.active() {
            self.notice = "Transcribing…".into();
        } else {
            match DictatedText::new(editor, cx) {
                Ok(draft) => self.draft = Some(draft),
                Err(error) => {
                    self.notice = error.into();
                    return;
                }
            }
            self.notice = "Starting microphone…".into();
            window.dismiss_virtual_keyboard();
        }
        self.engine.toggle();
    }

    pub(in crate::workspace) fn discard(&mut self) {
        self.engine.cancel();
        self.draft = None;
        self.notice.clear();
    }

    pub(in crate::workspace) fn cancel(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(draft) = &mut self.draft {
            draft.cancel(window, cx);
        }
        self.discard();
    }

    pub(in crate::workspace) fn keep_preview_and_stop(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(draft) = &mut self.draft {
            draft.keep_preview(window, cx);
            self.discard();
        }
    }

    pub(in crate::workspace) fn tick(&mut self, window: &mut Window, cx: &mut Context<LocalGui>) {
        while let Some(event) = self.engine.poll() {
            match event {
                Event::Recording if !self.engine.stopping() => self.notice = "Recording…".into(),
                Event::Partial(text) => self.update_draft(&text, false, window, cx),
                Event::Final(text) => self.update_draft(&text, true, window, cx),
                Event::Error(error) => {
                    self.keep_preview_and_stop(window, cx);
                    self.notice = error;
                }
                Event::Recording | Event::Switched => {}
            }
            cx.notify();
        }
    }

    fn update_draft(&mut self, text: &str, final_result: bool, window: &mut Window, cx: &mut App) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        if let Err(error) = draft.update(text, final_result, window, cx) {
            self.keep_preview_and_stop(window, cx);
            self.notice = error.into();
        } else if final_result && !self.active() {
            self.draft = None;
            self.notice.clear();
        }
    }
}

pub(super) fn controls(
    state: &Dictation,
    cx: &Context<LocalGui>,
) -> (Option<AnyElement>, AnyElement) {
    dictation_controls::view(
        State {
            language: state.engine.language_label(),
            active: state.active(),
            stopping: state.engine.stopping(),
            notice: &state.notice,
        },
        MOBILE_COMPOSER_BUTTON_HEIGHT,
        cx.listener(|gui, _, window, cx| {
            if let Some(editor) = gui.line_input.as_ref().filter(|_| gui.selection.is_some()) {
                gui.dictation.toggle(editor, window, cx);
                cx.notify();
            }
        }),
        cx.listener(|gui, _, _, cx| {
            gui.dictation.engine.cycle_language();
            gui.dictation.notice = if gui.dictation.active() {
                "Switching language…".into()
            } else {
                String::new()
            };
            cx.notify();
        }),
    )
}
