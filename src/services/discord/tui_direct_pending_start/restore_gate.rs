use std::sync::Arc;

use super::super::SharedData;
use super::TuiDirectPendingStart;

pub(super) type ProviderIdleProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[cfg(any(test, feature = "test-support"))]
pub(super) fn idle_unconfirmed(_: &str) -> bool {
    false
}

/// Checked at each claim instant: a previous-process record whose provider is proven
/// idle has no output left to own, so it is retired instead of claimed.
pub(super) async fn already_finished(
    shared: &Arc<SharedData>,
    record: &TuiDirectPendingStart,
    provider_idle: &ProviderIdleProbe,
) -> bool {
    if record.generation == 0
        || record.generation == shared.restart.current_generation
        || record.captured_source.is_some()
    {
        return false;
    }
    let tmux_session_name = record.tmux_session_name.clone();
    let provider_idle = provider_idle.clone();
    let idle = tokio::task::spawn_blocking(move || provider_idle(&tmux_session_name))
        .await
        .unwrap_or(false);
    idle && super::retire_completed(record.key(), &record.tmux_session_name)
}
