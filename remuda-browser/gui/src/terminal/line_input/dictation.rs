//! Apply a speech recognizer's revisable segment to the terminal draft.
use super::{allowed, LineInput, MAX_BATCH};
use gpui::{App, Context, Entity, EntityInputHandler, Window};
use gpui_kit::base::input::TextareaState;
use std::ops::Range;

pub(crate) struct DictatedText {
    editor: Entity<TextareaState>,
    marked: Option<MarkedTranscript>,
}

struct MarkedTranscript {
    range: Range<usize>,
    original: String,
    preview: String,
}

impl MarkedTranscript {
    fn still_current(
        &self,
        state: &mut TextareaState,
        window: &mut Window,
        cx: &mut Context<TextareaState>,
    ) -> bool {
        state.marked_text_range(window, cx).as_ref() == Some(&self.range)
            && state
                .text_for_range(self.range.clone(), &mut None, window, cx)
                .as_deref()
                == Some(self.preview.as_str())
    }
}

impl DictatedText {
    pub(crate) fn new(editor: &LineInput, cx: &App) -> Result<Self, &'static str> {
        if editor.is_composing(cx) {
            return Err("Finish composing text before starting dictation.");
        }
        Ok(Self {
            editor: editor.state.clone(),
            marked: None,
        })
    }

    pub(crate) fn update(
        &mut self,
        text: &str,
        final_result: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<(), &'static str> {
        let text: String = text.chars().filter(|&ch| allowed(ch)).collect();
        if text.is_empty() {
            if final_result {
                self.keep_preview(window, cx);
            }
            return Ok(());
        }
        let marked = &mut self.marked;
        self.editor.update(cx, |state, cx| {
            const EDITED: &str = "Dictation stopped because the draft was edited.";
            let (range, replaced_len) = if let Some(segment) = marked {
                if !segment.still_current(state, window, cx) {
                    return Err(EDITED);
                }
                (segment.range.clone(), segment.preview.len())
            } else {
                if state.is_composing() {
                    return Err("Dictation stopped because keyboard composition started.");
                }
                let selection = state.selected_text_range(false, window, cx).ok_or(EDITED)?;
                (selection.range, state.selected_range().len())
            };

            if state.text().len() - replaced_len + text.len() >= MAX_BATCH {
                return Err("The transcript would exceed the draft limit.");
            }
            if final_result {
                state.replace_text_in_range(Some(range), &text, window, cx);
                *marked = None;
            } else if marked
                .as_ref()
                .is_none_or(|segment| segment.preview != text)
            {
                let original = match marked.take() {
                    Some(segment) => segment.original,
                    None => state
                        .text_for_range(range.clone(), &mut None, window, cx)
                        .unwrap_or_default(),
                };
                let end = text.encode_utf16().count();
                let start = range.start;
                state.replace_and_mark_text_in_range(
                    Some(range),
                    &text,
                    Some(end..end),
                    window,
                    cx,
                );
                *marked = Some(MarkedTranscript {
                    range: start..start + end,
                    original,
                    preview: text,
                });
            }
            Ok(())
        })
    }

    pub(crate) fn cancel(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(segment) = self.marked.take() {
            self.editor.update(cx, |state, cx| {
                if segment.still_current(state, window, cx) {
                    state.replace_text_in_range(Some(segment.range), &segment.original, window, cx);
                }
            });
        }
    }

    pub(crate) fn keep_preview(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(segment) = self.marked.take() {
            self.editor.update(cx, |state, cx| {
                if segment.still_current(state, window, cx) {
                    state.unmark_text(window, cx);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::ComposerControls;
    use gpui::TestAppContext;

    #[gpui::test]
    fn dictation_updates_the_selected_text_and_commits_each_language_segment_once(
        cx: &mut TestAppContext,
    ) {
        let (editor, cx) = cx.add_window_view(|window, cx| {
            LineInput::with_history(Default::default(), ComposerControls::SendButton, window, cx)
        });
        editor.update_in(cx, |editor, window, cx| {
            let prefix = "앞 🌿 ";
            editor.insert(&format!("{prefix}old 뒤"), window, cx);
            editor.state.update(cx, |state, cx| {
                state.set_selected_range(prefix.len()..prefix.len() + "old".len(), cx);
            });
            let mut draft = DictatedText::new(editor, cx).unwrap();

            draft.update("한", false, window, cx).unwrap();
            assert_eq!(editor.state.read(cx).value().as_ref(), "앞 🌿 한 뒤");
            assert!(editor.is_composing(cx));
            draft.update("한국 🌱", false, window, cx).unwrap();
            assert_eq!(editor.state.read(cx).value().as_ref(), "앞 🌿 한국 🌱 뒤");
            draft.update("한국어 ", true, window, cx).unwrap();
            assert!(!editor.is_composing(cx));

            draft.update("Hel", false, window, cx).unwrap();
            draft.update("Hello", true, window, cx).unwrap();
            assert!(!editor.is_composing(cx));
            assert_eq!(
                editor.bytes(cx).unwrap(),
                "앞 🌿 한국어 Hello 뒤\r".as_bytes()
            );
        });
    }

    #[gpui::test]
    fn cancellation_restores_the_replaced_text_and_does_not_overwrite_an_edit(
        cx: &mut TestAppContext,
    ) {
        let (editor, cx) = cx.add_window_view(|window, cx| {
            LineInput::with_history(Default::default(), ComposerControls::SendButton, window, cx)
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.insert("before old after", window, cx);
            editor.state.update(cx, |state, cx| {
                state.set_selected_range(7..10, cx);
            });
            let mut draft = DictatedText::new(editor, cx).unwrap();
            draft.update("temporary", false, window, cx).unwrap();
            draft.cancel(window, cx);
            assert!(!editor.is_composing(cx));
            assert_eq!(editor.state.read(cx).value().as_ref(), "before old after");

            editor.state.update(cx, |state, cx| {
                state.set_selected_range(7..10, cx);
            });
            draft.update("temporary", false, window, cx).unwrap();
            editor.insert("manual", window, cx);
            assert!(draft
                .update("delayed recognition", true, window, cx)
                .is_err());
            draft.keep_preview(window, cx);
            assert_eq!(
                editor.state.read(cx).value().as_ref(),
                "before manual after"
            );
        });
    }
}
