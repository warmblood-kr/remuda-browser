use crate::with_activity;
use jni::{
    errors::ThrowRuntimeExAndDefault,
    jni_sig, jni_str,
    objects::{JByteArray, JClass, JObjectArray, JString, JValue},
    EnvUnowned,
};
use remuda_browser::{AndroidDocument, AndroidDocumentHost, AndroidDocumentSurface};
use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, Mutex,
    },
};

type SaveResult = Result<bool, String>;
static SAVE_RESULT: Mutex<Option<async_channel::Sender<SaveResult>>> = Mutex::new(None);

static NEXT_ID: AtomicI64 = AtomicI64::new(1);
static DOCUMENTS: Mutex<Option<HashMap<i64, Arc<AndroidDocument>>>> = Mutex::new(None);

pub(crate) struct WebViews;

impl AndroidDocumentHost for WebViews {
    fn open(
        &self,
        document: Arc<AndroidDocument>,
    ) -> Result<Rc<dyn AndroidDocumentSurface>, String> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        DOCUMENTS
            .lock()
            .map_err(|_| "Android document storage unavailable")?
            .get_or_insert_with(HashMap::new)
            .insert(id, document.clone());
        let opened = with_activity(|env, host| {
            let url = env.new_string(document.url())?;
            let policy = env.new_string(document.content_policy())?;
            let interactions = env.new_string(document.interaction_script())?;
            env.call_method(
                host,
                jni_str!("openDocument"),
                jni_sig!("(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;ZZ)V"),
                &[
                    JValue::Long(id),
                    JValue::Object(&url),
                    JValue::Object(&policy),
                    JValue::Object(&interactions),
                    JValue::Bool(document.is_diagram()),
                    JValue::Bool(document.allows_external_assets()),
                ],
            )?;
            Ok(())
        });
        let view = Rc::new(Surface {
            id,
            frame: Cell::new(None),
        });
        opened.map_err(|error| error.to_string())?;
        Ok(view)
    }

    fn save(
        &self,
        filename: &str,
        bytes: &[u8],
        open_after_save: bool,
    ) -> Result<async_channel::Receiver<SaveResult>, String> {
        let (sender, receiver) = async_channel::bounded(1);
        {
            let mut pending = SAVE_RESULT.lock().map_err(|error| error.to_string())?;
            if pending.is_some() {
                return Err("A document save is already open".into());
            }
            *pending = Some(sender);
        }
        if let Err(error) = with_activity(|env, host| {
            let filename = env.new_string(filename)?;
            let bytes = env.byte_array_from_slice(bytes)?;
            env.call_method(
                host,
                jni_str!("saveDocument"),
                jni_sig!("(Ljava/lang/String;[BZ)V"),
                &[
                    JValue::Object(&filename),
                    JValue::Object(&bytes),
                    JValue::Bool(open_after_save),
                ],
            )?;
            Ok(())
        }) {
            finish_save(Err(error.to_string()));
        }
        Ok(receiver)
    }
}

fn finish_save(result: SaveResult) {
    if let Ok(mut pending) = SAVE_RESULT.lock() {
        if let Some(sender) = pending.take() {
            let _ = sender.try_send(result);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_MainActivity_nativeSaveResult<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    saved: jni::sys::jboolean,
    error: JString<'a>,
) {
    env.with_env(|_| {
        finish_save(if error.is_null() {
            Ok(saved)
        } else {
            Err(error.to_string())
        });
        Ok::<(), jni::errors::Error>(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}

struct Surface {
    id: i64,
    frame: Cell<Option<[f32; 4]>>,
}

impl AndroidDocumentSurface for Surface {
    fn frame(&self, x: f32, y: f32, width: f32, height: f32) {
        let frame = Some([x, y, width, height]);
        if self.frame.replace(frame) == frame {
            return;
        }
        let _ = with_activity(|env, host| {
            env.call_method(
                host,
                jni_str!("frameDocument"),
                jni_sig!("(JFFFF)V"),
                &[
                    JValue::Long(self.id),
                    JValue::Float(x),
                    JValue::Float(y),
                    JValue::Float(width),
                    JValue::Float(height),
                ],
            )?;
            Ok(())
        });
    }

    fn hide(&self) {
        if self.frame.take().is_some() {
            document_command(self.id, jni_str!("hideDocument"));
        }
    }

    fn print(&self, title: &str) -> Result<(), String> {
        with_activity(|env, host| {
            let title = env.new_string(title)?;
            env.call_method(
                host,
                jni_str!("printDocument"),
                jni_sig!("(JLjava/lang/String;)V"),
                &[JValue::Long(self.id), JValue::Object(&title)],
            )?;
            Ok(())
        })
        .map_err(|error| error.to_string())
    }

    fn evaluate(&self, script: &str) -> bool {
        with_activity(|env, host| {
            let script = env.new_string(script)?;
            env.call_method(
                host,
                jni_str!("evaluateDocument"),
                jni_sig!("(JLjava/lang/String;)V"),
                &[JValue::Long(self.id), JValue::Object(&script)],
            )?;
            Ok(())
        })
        .is_ok()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Ok(mut documents) = DOCUMENTS.lock() {
            if let Some(documents) = documents.as_mut() {
                documents.remove(&self.id);
            }
        }
        document_command(self.id, jni_str!("closeDocument"));
    }
}

fn document_command(id: i64, method: &jni::strings::JNIStr) {
    let _ = with_activity(|env, host| {
        env.call_method(host, method, jni_sig!("(J)V"), &[JValue::Long(id)])?;
        Ok(())
    });
}

fn document(id: i64) -> Option<Arc<AndroidDocument>> {
    DOCUMENTS.lock().ok()?.as_ref()?.get(&id).cloned()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_DocumentWebView_nativeDiagramResult<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    id: i64,
    result: JString<'a>,
) {
    env.with_env(|_| {
        if let Some(document) = document(id).filter(|document| document.is_diagram()) {
            document.submit_diagram(&result.to_string());
        }
        Ok::<(), jni::errors::Error>(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_DocumentWebView_nativeResource<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    id: i64,
    url: JString<'a>,
    head: jni::sys::jboolean,
    content_type: JObjectArray<'a, JString<'a>>,
) -> JByteArray<'a> {
    env.with_env(|env| {
        let result = document(id).and_then(|document| document.resource(&url.to_string()));
        let Some((mime, bytes)) = result else {
            return Ok::<_, jni::errors::Error>(JByteArray::null());
        };
        let mime = env.new_string(mime)?;
        content_type.set_element(env, 0, &mime)?;
        env.byte_array_from_slice(if head { &[] } else { &bytes })
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_DocumentWebView_nativeNavigate<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    id: i64,
    url: JString<'a>,
    gesture: jni::sys::jboolean,
) -> jni::sys::jboolean {
    env.with_env(|_| {
        Ok::<_, jni::errors::Error>(
            document(id).is_some_and(|document| document.navigate(&url.to_string(), gesture)),
        )
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_DocumentWebView_nativeLoaded<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    id: i64,
    url: JString<'a>,
) {
    env.with_env(|_| {
        if let Some(document) = document(id) {
            document.mark_loaded(&url.to_string());
        }
        Ok::<(), jni::errors::Error>(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}
