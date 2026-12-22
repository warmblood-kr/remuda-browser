use std::ffi::{c_char, CStr};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, Sender},
    Mutex,
};

type Reply = (i32, String);
static CALLBACK: Mutex<Option<(u64, Sender<Reply>)>> = Mutex::new(None);
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

extern "C" {
    fn remuda_dictation_start(token: u64, locale: *const c_char);
    fn remuda_dictation_stop(token: u64);
    fn remuda_dictation_cancel(token: u64);
}

#[no_mangle]
unsafe extern "C" fn remuda_dictation_event(token: u64, status: i32, text: *const c_char) {
    let Ok(callback) = CALLBACK.lock() else {
        return;
    };
    if let Some((_, sender)) = callback.as_ref().filter(|(active, _)| *active == token) {
        // The Objective-C bridge supplies a live UTF-8 string for this call.
        let text = if text.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        };
        let _ = sender.send((status, text));
    }
}

#[derive(Default)]
pub(crate) struct Dictation {
    capture: Option<Capture>,
    language: Language,
}

#[derive(Default)]
enum Language {
    #[default]
    Korean,
    English,
}

impl Language {
    fn locale(&self) -> &'static CStr {
        match self {
            Self::Korean => c"ko-KR",
            Self::English => c"en-US",
        }
    }
}

struct Capture {
    token: u64,
    reply: Receiver<Reply>,
    stopping: bool,
    switching: bool,
}

pub(crate) enum Event {
    Recording,
    Partial(String),
    Final(String),
    Switched,
    Error(String),
}

impl Dictation {
    pub(crate) fn language_label(&self) -> &'static str {
        match self.language {
            Language::Korean => "한국어",
            Language::English => "English",
        }
    }

    pub(crate) fn cycle_language(&mut self) {
        if self.stopping() {
            return;
        }
        self.language = match self.language {
            Language::Korean => Language::English,
            Language::English => Language::Korean,
        };
        if let Some(capture) = &mut self.capture {
            capture.switching = true;
            capture.stopping = true;
            unsafe { remuda_dictation_stop(capture.token) };
        }
    }

    pub(crate) fn toggle(&mut self) {
        if let Some(capture) = &mut self.capture {
            if !capture.stopping {
                capture.stopping = true;
                unsafe { remuda_dictation_stop(capture.token) };
            }
            return;
        }
        self.start();
    }

    fn start(&mut self) {
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        let (sender, reply) = mpsc::channel();
        let Ok(mut callback) = CALLBACK.lock() else {
            return;
        };
        *callback = Some((token, sender));
        drop(callback);
        self.capture = Some(Capture {
            token,
            reply,
            stopping: false,
            switching: false,
        });
        unsafe { remuda_dictation_start(token, self.language.locale().as_ptr()) };
    }

    pub(crate) fn active(&self) -> bool {
        self.capture.is_some()
    }

    pub(crate) fn stopping(&self) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|capture| capture.stopping)
    }

    pub(crate) fn poll(&mut self) -> Option<Event> {
        let (status, text) = self.capture.as_ref()?.reply.try_recv().ok()?;
        match status {
            0 => return Some(Event::Recording),
            4 => return Some(Event::Partial(text)),
            _ => {}
        }
        let switching = self.capture.as_ref()?.switching;
        self.cancel();
        if switching && matches!(status, 1 | 3) {
            self.start();
            return Some(if status == 1 {
                Event::Final(format!("{text} "))
            } else {
                Event::Switched
            });
        }
        Some(if status == 1 {
            Event::Final(text)
        } else {
            Event::Error(text)
        })
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(capture) = self.capture.take() {
            if let Ok(mut callback) = CALLBACK.lock() {
                if callback
                    .as_ref()
                    .is_some_and(|(token, _)| *token == capture.token)
                {
                    *callback = None;
                }
            }
            unsafe { remuda_dictation_cancel(capture.token) };
        }
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        self.cancel();
    }
}
