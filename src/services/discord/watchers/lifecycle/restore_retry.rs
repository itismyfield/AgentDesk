use super::*;
use crate::services::session_host::HostLiveness;

/// A tmux session found not live at startup, with the pane liveness that found it.
pub(super) struct DeadSessionCleanup {
    pub(super) channel_id: u64,
    pub(super) channel_name: String,
    pub(super) session_name: String,
    pub(super) observed: HostLiveness,
}
