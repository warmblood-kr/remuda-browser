//! Android activities and credentials for the shared GPUI Browser.

#![cfg(target_os = "android")]

mod documents;

use async_channel::{Receiver, Sender};
use gpui_mobile::android::jni as activity;
use gpui_mobile::gpui::{point, px, size, Bounds, Pixels, Window};
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JByteArray, JClass, JObject, JString, JValue};
use jni::{jni_sig, jni_str, Env, EnvUnowned};
use remuda_browser::{MobileEvent, OperatorGateway, PairedProfile, PairingCredentials};
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use zeroize::Zeroizing;

static INSETS: Mutex<[f32; 5]> = Mutex::new([0., 0., 0., 0., -1.]);
static EVENTS: OnceLock<(Sender<MobileEvent>, Receiver<MobileEvent>)> = OnceLock::new();

fn events() -> &'static (Sender<MobileEvent>, Receiver<MobileEvent>) {
    EVENTS.get_or_init(|| async_channel::bounded(8))
}

#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_tag("RemudaBrowser"));
    activity::install_panic_hook();
    let _ = activity::init_platform(&app);
    let Some(platform) = activity::shared_platform() else {
        log::error!("Could not initialize the Android Browser platform");
        return;
    };
    let credentials = Arc::new(AndroidCredentials);
    if let Err(error) = credentials.migrate_legacy() {
        log::warn!("Could not restore the previous Android pairing: {error}");
    }
    let application = gpui_mobile::gpui::Application::with_platform(platform.into_rc());
    let notifications = remuda_browser::NotificationHooks {
        enable: enable_notifications,
        show: notify,
    };
    remuda_browser::run_android(
        application,
        credentials,
        events().1.clone(),
        std::rc::Rc::new(documents::WebViews),
        usable_bounds,
        notifications,
        scan_invitation,
    );
}

fn scan_invitation(_: &Window) -> io::Result<()> {
    with_activity(|env, host| {
        env.call_method(host, jni_str!("scanInvitation"), jni_sig!("()V"), &[])?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_InvitationScannerActivity_nativeScannedInvitation<
    'a,
>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    url: JString<'a>,
) -> jni::sys::jboolean {
    env.with_env(|_| {
        Ok::<_, jni::errors::Error>(remuda_browser::submit_invitation_scan(
            &events().0,
            &url.to_string(),
        ))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

fn enable_notifications() {
    let _ = with_activity(|env, host| {
        env.call_method(host, jni_str!("enableNotifications"), jni_sig!("()V"), &[])?;
        Ok(())
    });
}

fn notify(event_id: &str, title: &str, body: &str, sound: bool) {
    let _ = with_activity(|env, host| {
        let event_id = env.new_string(event_id)?;
        let title = env.new_string(title)?;
        let body = env.new_string(body)?;
        env.call_method(
            host,
            jni_str!("showNotification"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Z)V"),
            &[
                JValue::Object(&event_id),
                JValue::Object(&title),
                JValue::Object(&body),
                JValue::Bool(sound),
            ],
        )?;
        Ok(())
    });
}

fn usable_bounds(window: &Window) -> Bounds<Pixels> {
    let [left, top, right, bottom, keyboard_top] = INSETS
        .lock()
        .map(|value| *value)
        .unwrap_or([0., 0., 0., 0., -1.]);
    let viewport = window.viewport_size();
    let visible_bottom = if keyboard_top >= 0. {
        viewport.height.min(px(keyboard_top))
    } else {
        viewport.height - px(bottom)
    };
    Bounds {
        origin: point(px(left), px(top)),
        size: size(
            (viewport.width - px(left + right)).max(px(0.)),
            (visible_bottom - px(top)).max(px(0.)),
        ),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_MainActivity_nativeOpenLink<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    url: JString<'a>,
) {
    env.with_env(|_| {
        let url = url.to_string();
        if url.starts_with("remuda-browser://pair") {
            let _ = events().0.try_send(MobileEvent::OpenUrl(url));
        }
        Ok::<(), jni::errors::Error>(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_MainActivity_nativeNotificationActivate<'a>(
    mut env: EnvUnowned<'a>,
    _: JClass<'a>,
    id: JString<'a>,
) {
    env.with_env(|_| {
        remuda_browser::activate_notification(id.to_string());
        Ok::<(), jni::errors::Error>(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_MainActivity_nativeBack(
    _: EnvUnowned<'_>,
    _: JClass<'_>,
) {
    let _ = events().0.try_send(MobileEvent::Back);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_remuda_browser_MainActivity_nativeInsets(
    _: EnvUnowned<'_>,
    _: JClass<'_>,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    keyboard_top: f32,
) {
    let next = [left, top, right, bottom, keyboard_top];
    if let Ok(mut insets) = INSETS.lock() {
        if *insets != next {
            *insets = next;
            let _ = events().0.try_send(MobileEvent::ViewportChanged);
        }
    }
}

struct AndroidCredentials;

impl PairingCredentials for AndroidCredentials {
    fn read(&self, account: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        with_activity(|env, host| {
            let account = env.new_string(account)?;
            let result = env
                .call_method(
                    host,
                    jni_str!("readCredential"),
                    jni_sig!("(Ljava/lang/String;)[B"),
                    &[JValue::Object(&account)],
                )?
                .l()?;
            read_bytes(env, result)
        })
    }

    fn write(&self, account: &str, data: &[u8]) -> io::Result<()> {
        with_activity(|env, host| {
            let account = env.new_string(account)?;
            let bytes = env.byte_array_from_slice(data)?;
            env.call_method(
                host,
                jni_str!("writeCredential"),
                jni_sig!("(Ljava/lang/String;[B)V"),
                &[JValue::Object(&account), JValue::Object(&bytes)],
            )?;
            Ok(())
        })
    }

    fn remove(&self, account: &str) -> io::Result<()> {
        with_activity(|env, host| {
            let account = env.new_string(account)?;
            env.call_method(
                host,
                jni_str!("removeCredential"),
                jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(&account)],
            )?;
            Ok(())
        })
    }
}

impl AndroidCredentials {
    fn migrate_legacy(&self) -> io::Result<()> {
        if self.read("cluster-profiles-v1")?.is_some() {
            return Ok(());
        }
        let profile = with_activity(|env, host| {
            let value = env
                .call_method(
                    host,
                    jni_str!("legacyProfile"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            if value.is_null() {
                return Ok(None);
            }
            Ok(Some(JString::cast_local(env, value)?.to_string()))
        })?;
        let Some(profile) = profile else {
            return Ok(());
        };
        #[derive(serde::Deserialize)]
        struct StoredProfile {
            address: SocketAddr,
            issuer: String,
            issuer_key: [u8; 32],
            standby: Option<OperatorGateway>,
            standby_fingerprint: Option<String>,
        }
        let saved: StoredProfile = serde_json::from_str(&profile)?;
        let key = with_activity(|env, host| {
            let result = env
                .call_method(host, jni_str!("legacyKey"), jni_sig!("()[B"), &[])?
                .l()?;
            read_bytes(env, result)
        })?
        .ok_or_else(|| io::Error::other("Saved Android client key is unavailable."))?;
        remuda_browser::import_android_pairing(
            self,
            PairedProfile {
                address: saved.address,
                issuer: saved.issuer,
                issuer_key: saved.issuer_key,
                standby: saved.standby,
                standby_fingerprint: saved.standby_fingerprint,
            },
            &key,
        )
    }
}

fn with_activity<T>(
    f: impl for<'a> FnOnce(&mut Env<'a>, &JObject<'a>) -> jni::errors::Result<T>,
) -> io::Result<T> {
    activity::with_env(|env| {
        let host = activity::activity(env)?;
        f(env, &host).map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .map_err(io::Error::other)
}

fn read_bytes<'a>(
    env: &mut Env<'a>,
    value: JObject<'a>,
) -> jni::errors::Result<Option<Zeroizing<Vec<u8>>>> {
    if value.is_null() {
        return Ok(None);
    }
    let value = JByteArray::cast_local(env, value)?;
    let bytes = Zeroizing::new(env.convert_byte_array(&value)?);
    value.set_region(env, 0, &vec![0; bytes.len()])?;
    Ok(Some(bytes))
}
