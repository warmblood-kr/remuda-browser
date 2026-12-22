//! Drive, document display and native previews.
pub(crate) mod browser;
pub(crate) mod diagram;
mod download;
mod media;
#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
mod preview_protocol;
pub(crate) mod web;
#[cfg(any(target_os = "macos", windows, target_os = "ios"))]
pub(crate) mod webview;
#[cfg(target_os = "android")]
#[path = "document/webview_android.rs"]
pub(crate) mod webview;
