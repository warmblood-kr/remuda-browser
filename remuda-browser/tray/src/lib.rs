//! Shared desktop Tray presentation for the standalone launcher.

#[cfg(any(target_os = "macos", windows))]
mod native;

#[cfg(any(target_os = "macos", windows))]
pub use native::{run, show_error, update_lock, updates_available, watch_updates};
