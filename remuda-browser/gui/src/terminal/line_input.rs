use crate::platform::ComposerControls;
use gpui::{App, AppContext, Entity, EntityInputHandler, KeyBinding, NoAction, Window};
use gpui_kit::base::input::{
    BufferPoint, MoveLeft, MoveRight, MoveToEnd, MoveToStart, Paste, RopeExt, SelectAll,
    TextareaState,
};
use remuda_client_core::input::MAX_BATCH;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

#[cfg(any(target_os = "ios", test))]
pub(crate) mod dictation;

const HISTORY_LIMIT: usize = 100;
pub(crate) type LineHistory = Rc<RefCell<VecDeque<String>>>;

gpui::actions!(composer, [KillLine]);

struct Initialized;
impl gpui::Global for Initialized {}

fn init(cx: &mut App) {
    if cx.has_global::<Initialized>() {
        return;
    }
    crate::widgets::init_kit(cx);
    // Keep Kit's Home/End and Command shortcuts. Override the macOS Ctrl+A/E
    // defaults only inside the terminal's editor.
    let terminal_input = Some("TerminalComposer > Input");
    cx.bind_keys([
        KeyBinding::new("ctrl-a", SelectAll, terminal_input),
        KeyBinding::new("ctrl-e", NoAction, terminal_input),
        KeyBinding::new("ctrl-home", MoveToStart, terminal_input),
        KeyBinding::new("ctrl-end", MoveToEnd, terminal_input),
        KeyBinding::new("ctrl-f", MoveRight, Some("Input")),
        KeyBinding::new("ctrl-b", MoveLeft, Some("Input")),
        KeyBinding::new("ctrl-k", KillLine, Some("Input")),
        KeyBinding::new("ctrl-shift-v", Paste, Some("Input")),
    ]);
    cx.set_global(Initialized);
}

struct HistoryRecall {
    index: usize,
    draft: String,
    cursor: usize,
}

enum ImageUpload {
    Uploading,
    Ready(String),
}

pub(crate) struct LineInput {
    pub(crate) state: Entity<TextareaState>,
    history: LineHistory,
    recall: Option<HistoryRecall>,
    controls: ComposerControls,
    image_upload: Option<ImageUpload>,
}

pub(crate) const MOBILE_COMPOSER_BUTTON_HEIGHT: f32 = 32.;

impl LineInput {
    pub(crate) fn with_history(
        history: LineHistory,
        controls: ComposerControls,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        init(cx);
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 7)
                .placeholder(controls.placeholder())
                .submit_on_enter(controls.submit_on_enter())
        });
        Self {
            state,
            history,
            recall: None,
            controls,
            image_upload: None,
        }
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    pub(crate) fn is_composing(&self, cx: &App) -> bool {
        self.state.read(cx).is_composing()
    }

    pub(crate) fn insert(&self, text: &str, window: &mut Window, cx: &mut App) -> bool {
        let text: String = text.chars().filter(|&ch| allowed(ch)).collect();
        self.state.update(cx, |state, cx| {
            if state.text().len() - state.selected_range().len() + text.len() < MAX_BATCH {
                state.replace_text_in_range(None, &text, window, cx);
                true
            } else {
                false
            }
        })
    }

    pub(crate) fn start_image_upload(&mut self) -> bool {
        if self.image_upload.is_some() {
            return false;
        }
        self.image_upload = Some(ImageUpload::Uploading);
        true
    }

    pub(crate) fn complete_image_upload(&mut self, uri: Option<String>) {
        self.image_upload = uri.map(ImageUpload::Ready);
    }

    pub(crate) fn insert_uploaded_image(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool, &'static str> {
        let Some(upload) = &self.image_upload else {
            return Ok(false);
        };
        let ImageUpload::Ready(uri) = upload else {
            return Err("Uploading image to Drive…");
        };
        if self.is_composing(cx) {
            return Ok(false);
        }
        let state = self.state.read(cx);
        let text = state.value();
        let separator = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let suffix = format!("{separator}{uri}");
        if text.len() + suffix.len() >= MAX_BATCH {
            return Err("Draft is too long to add the image · draft retained");
        }
        let end = text.encode_utf16().count();
        let selection = state.selected_range();
        self.state.update(cx, |state, cx| {
            state.replace_text_in_range(Some(end..end), &suffix, window, cx);
            state.set_selected_range(selection, cx);
        });
        self.image_upload = None;
        Ok(true)
    }

    pub(crate) fn bytes(&self, cx: &App) -> Result<Vec<u8>, &'static str> {
        let text = self.state.read(cx).value();
        if text.len() >= MAX_BATCH {
            return Err("Draft is too long · draft retained");
        }
        if !text.chars().all(allowed) {
            return Err("Draft contains unsupported characters · draft retained");
        }
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\r');
        Ok(bytes)
    }

    pub(crate) fn acknowledge(&mut self, bytes: &[u8], window: &mut Window, cx: &mut App) {
        let Some(text) = bytes
            .strip_suffix(b"\r")
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
        else {
            return;
        };
        let mut history = self.history.borrow_mut();
        if !text.trim().is_empty() && history.back().is_none_or(|last| last != text) {
            if history.len() == HISTORY_LIMIT {
                history.pop_front();
            }
            history.push_back(text.to_string());
        }
        if !self.is_composing(cx) && self.state.read(cx).value().as_ref() == text {
            self.state
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.recall = None;
        }
    }

    pub(crate) fn history_key(&mut self, up: bool, window: &mut Window, cx: &mut App) -> bool {
        if self.is_composing(cx) {
            return false;
        }
        let state = self.state.read(cx);
        let cursor = state.cursor();
        let point = state.text().offset_to_point(cursor);
        let map = state.display_map();
        let row = map
            .buffer_pos_to_display_pos(BufferPoint::new(point.row, point.column))
            .row;
        if (up && row > 0) || (!up && row + 1 < map.display_row_count()) {
            return false;
        }
        let history = self.history.borrow();
        if history.is_empty() {
            return false;
        }
        let (text, cursor) = match (&mut self.recall, up) {
            (None, false) => return false,
            (None, true) => {
                let index = history.len() - 1;
                self.recall = Some(HistoryRecall {
                    index,
                    draft: state.value().to_string(),
                    cursor,
                });
                (history[index].clone(), history[index].len())
            }
            (Some(recall), true) => {
                if recall.index == 0 {
                    return true;
                }
                recall.index -= 1;
                (history[recall.index].clone(), history[recall.index].len())
            }
            (Some(recall), false) if recall.index + 1 < history.len() => {
                recall.index += 1;
                (history[recall.index].clone(), history[recall.index].len())
            }
            (Some(_), false) => {
                let recall = self.recall.take().unwrap();
                (recall.draft, recall.cursor)
            }
        };
        self.state.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(cursor..cursor, cx);
        });
        true
    }

    pub(crate) fn kill_line(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| {
            if state.is_composing() {
                return;
            }
            let text = state.value();
            let cursor = state.cursor();
            let end = text[cursor..]
                .find('\n')
                .map_or(text.len(), |offset| cursor + offset);
            let end = if cursor == end {
                (end + 1).min(text.len())
            } else {
                end
            };
            let start_utf16 = text[..cursor].encode_utf16().count();
            let end_utf16 = text[..end].encode_utf16().count();
            state.replace_text_in_range(Some(start_utf16..end_utf16), "", window, cx);
        });
    }

    pub(crate) fn submit_on_enter(&self) -> bool {
        self.controls.submit_on_enter()
    }
}

fn allowed(ch: char) -> bool {
    ch == '\n'
        || ch == '\t'
        || (!ch.is_control() && !remuda_core::protocol::is_secret_prompt_format_or_separator(ch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{prelude::*, size, Context, TestAppContext};
    use gpui_kit::base::input::Textarea;

    impl gpui::Render for LineInput {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Textarea::new(&self.state)
        }
    }

    #[gpui::test]
    fn korean_preedit_commits_once_with_utf8_and_no_extra_line_break(cx: &mut TestAppContext) {
        let (editor, cx) = cx.add_window_view(|window, cx| {
            LineInput::with_history(Default::default(), ComposerControls::Keyboard, window, cx)
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.state.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ㅎ", Some(1..1), window, cx);
                state.replace_and_mark_text_in_range(None, "한", Some(1..1), window, cx);
            });
            assert!(editor.is_composing(cx));
            editor.state.update(cx, |state, cx| {
                state.replace_text_in_range(None, "한", window, cx);
            });
            assert!(!editor.is_composing(cx));
            editor.insert("글 🌿", window, cx);
            assert_eq!(editor.bytes(cx).unwrap(), "한글 🌿\r".as_bytes());
        });
    }

    #[gpui::test]
    fn wrapped_draft_prefers_native_movement_before_history(cx: &mut TestAppContext) {
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let history = Rc::new(RefCell::new(VecDeque::from(["previous".into()])));
            LineInput::with_history(history, ComposerControls::Keyboard, window, cx)
        });
        cx.simulate_resize(size(gpui::px(220.), gpui::px(220.)));
        let draft = "한글 🌿 ".repeat(25);
        editor.update_in(cx, |editor, window, cx| {
            editor.insert(&draft, window, cx);
        });
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.state.read(cx).display_map().display_row_count() > 1);
            assert!(!editor.history_key(true, window, cx));
            assert_eq!(editor.bytes(cx).unwrap(), format!("{draft}\r").as_bytes());
            editor
                .state
                .update(cx, |state, cx| state.set_selected_range(0..0, cx));
            assert!(editor.history_key(true, window, cx));
            assert_eq!(editor.bytes(cx).unwrap(), b"previous\r");
            assert!(editor.history_key(false, window, cx));
            assert_eq!(editor.state.read(cx).cursor(), 0);
        });
    }

    #[gpui::test]
    fn uploaded_image_reference_keeps_the_draft_selection_and_preedit(cx: &mut TestAppContext) {
        let (editor, cx) = cx.add_window_view(|window, cx| {
            LineInput::with_history(Default::default(), ComposerControls::Keyboard, window, cx)
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.insert("한글 notes", window, cx);
            let start = "한".len();
            let end = "한글".len();
            editor
                .state
                .update(cx, |state, cx| state.set_selected_range(start..end, cx));
            assert!(editor.start_image_upload());
            assert!(!editor.start_image_upload());
            assert!(editor.insert_uploaded_image(window, cx).is_err());
            let uri = "remuda:///attachments/abc/clipboard.png";
            editor.complete_image_upload(Some(uri.into()));
            assert_eq!(editor.insert_uploaded_image(window, cx), Ok(true));
            assert_eq!(editor.state.read(cx).selected_range(), start..end);
            assert_eq!(
                editor.bytes(cx).unwrap(),
                format!("한글 notes\n{uri}\r").as_bytes()
            );
            assert_eq!(editor.insert_uploaded_image(window, cx), Ok(false));

            assert!(editor.start_image_upload());
            editor.state.update(cx, |state, cx| {
                let end = state.value().len();
                state.set_selected_range(end..end, cx);
                state.replace_and_mark_text_in_range(None, "ㅎ", Some(1..1), window, cx);
            });
            editor.complete_image_upload(Some(uri.into()));
            assert_eq!(editor.insert_uploaded_image(window, cx), Ok(false));
            assert!(editor.is_composing(cx));
            editor.state.update(cx, |state, cx| {
                state.replace_text_in_range(None, "한", window, cx);
            });
            assert_eq!(editor.insert_uploaded_image(window, cx), Ok(true));
            assert_eq!(
                editor.bytes(cx).unwrap(),
                format!("한글 notes\n{uri}한\n{uri}\r").as_bytes()
            );
        });
    }

    #[gpui::test]
    fn submission_bound_still_preserves_the_edit_buffer(cx: &mut TestAppContext) {
        let (editor, cx) = cx.add_window_view(|window, cx| {
            LineInput::with_history(Default::default(), ComposerControls::Keyboard, window, cx)
        });
        editor.update_in(cx, |editor, window, cx| {
            let oversized = "x".repeat(MAX_BATCH);
            editor
                .state
                .update(cx, |state, cx| state.set_value(oversized, window, cx));
            assert!(editor.bytes(cx).is_err());
            assert_eq!(editor.state.read(cx).value().len(), MAX_BATCH);
        });
    }
}
