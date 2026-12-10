use super::*;
use crate::services::session_host::HostLiveness;

/// Only the boot restore arms a runtime; source discovery alone has no restore authority.
/// #7651 D11: a Codex source discovered after this scan is bound by the source tick and woken
/// through its queue owner; it never re-attaches a legacy watcher.
pub async fn restore_tmux_watchers(http: &Arc<serenity::Http>, shared: &Arc<SharedData>) {
    super::restore_selected_tmux_watchers(http, shared).await;
}

/// A tmux session found not live at startup, with the pane liveness that found it.
pub(super) struct DeadSessionCleanup {
    pub(super) channel_id: u64,
    pub(super) channel_name: String,
    pub(super) session_name: String,
    pub(super) observed: HostLiveness,
}
