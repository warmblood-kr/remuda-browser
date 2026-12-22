//! Reachability presentation for a peer catalog observation.

use std::time::SystemTime;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum Reachability {
    Reachable,
    Connecting,
    Offline,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) struct PeerStatus {
    pub(in crate::workspace) state: Reachability,
    pub(in crate::workspace) last_updated_at: Option<SystemTime>,
}
