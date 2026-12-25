use super::*;

pub(super) async fn settle(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    token: Arc<CancelToken>,
) -> (Option<Arc<CancelToken>>, Option<String>) {
    let result = episode::claim(shared, provider, key, token).await;
    if result.0.is_some() {
        cleanup::schedule_input_reaction(shared, key, "turn_finalizer_cleanup");
        episode::publish_released(shared, key);
        let decremented = crate::services::discord::saturating_decrement_global_active(shared);
        let global_active = shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::Relaxed);
        tracing::debug!(
            target: "agentdesk::global_active",
            channel_id = key.channel_id.get(),
            user_msg_id = key.user_msg_id,
            global_active,
            decremented,
            "global_active decrement"
        );
        episode::publish_queue_eligible(shared, key);
    }
    result
}
