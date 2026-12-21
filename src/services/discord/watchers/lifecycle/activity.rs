use crate::services::provider::ProviderKind;
use super::super::WATCHER_ACTIVITY_HEARTBEAT_INTERVAL;
pub use crate::services::discord::turn_bridge::activity_heartbeat::{
    HeartbeatRefreshMatch, HeartbeatRefreshOutcome, refresh_session_heartbeat_from_tmux_output,
    refresh_session_heartbeat_from_tmux_output_detailed, touch_session_activity,
};

pub(in crate::services::discord::tmux) async fn maybe_refresh_watcher_activity_heartbeat(
    pg_pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    tmux_session_name: &str,
    thread_channel_id: Option<u64>,
    last_heartbeat_at: &mut Option<std::time::Instant>,
) {
    let now = std::time::Instant::now();
    if last_heartbeat_at
        .is_some_and(|last| now.duration_since(last) < WATCHER_ACTIVITY_HEARTBEAT_INTERVAL)
    {
        return;
    }

    if refresh_session_heartbeat_from_tmux_output(
        pg_pool,
        token_hash,
        provider,
        tmux_session_name,
        thread_channel_id,
    )
    .await
    {
        *last_heartbeat_at = Some(now);
    }
}
