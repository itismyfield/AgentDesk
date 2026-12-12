use super::*;

pub(super) async fn thread_guard_release_stale_thread(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    _now_unix_secs: i64,
) -> bool {
    let refusal = crate::services::discord::admin_host_guard::turn_release_refusal;
    let Some(reason) = refusal(shared, provider, channel_id).await else {
        return false;
    };
    #[cfg(unix)]
    {
        let release = crate::services::discord::recovery_engine::herdr_stale_turn::release_if_idle;
        if release(shared, provider, channel_id, _now_unix_secs).await {
            return true;
        }
    }
    tracing::warn!(channel_id = channel_id.get(), %reason, "stale turn release refused");
    false
}

pub(super) async fn mailbox_has_live_active_turn_or_cleanup_stale_proof(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> bool {
    if !mailbox_has_active_turn(shared, channel_id).await {
        return restarted_row_holds(shared, provider, channel_id).await;
    }
    if thread_guard_release_stale_thread(
        shared,
        provider,
        channel_id,
        chrono::Utc::now().timestamp(),
    )
    .await
    {
        return mailbox_has_active_turn(shared, channel_id).await
            || restarted_row_holds(shared, provider, channel_id).await;
    }
    true
}

/// A prior process's Herdr row, or a row on a replaced herdr server, would refuse a start, so
/// intake queues behind it as behind a turn; the queue's hold then asks its owner to end it.
async fn restarted_row_holds(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> bool {
    #[cfg(unix)]
    let held = {
        use crate::services::discord::recovery_engine::{
            herdr_row_end::owner, herdr_server_replaced,
        };
        let current = shared.restart.current_generation;
        if owner::restarted_herdr_hold(provider, channel_id.get(), current).is_some() {
            // Start the server while the input waits for its drain; the hold stays as it is.
            herdr_server_replaced::demand(shared, channel_id.get());
            true
        } else {
            owner::server_replaced_hold(shared, provider, channel_id)
                .await
                .is_some()
        }
    };
    #[cfg(not(unix))]
    let held = {
        let _ = (shared, provider, channel_id);
        false
    };
    held
}

#[cfg(test)]
pub(in crate::services::discord) mod thread_guard_test_api {
    use super::*;
    pub(in crate::services::discord) async fn queue_guard_active(
        shared: &std::sync::Arc<SharedData>,
        provider: &ProviderKind,
        channel: serenity::ChannelId,
    ) -> bool {
        mailbox_has_live_active_turn_or_cleanup_stale_proof(shared, provider, channel).await
    }
}
