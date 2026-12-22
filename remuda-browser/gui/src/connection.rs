//! Authenticated connections used by the GUI workspace.
#[cfg(any(test, not(target_os = "android")))]
pub(crate) mod ssh;
