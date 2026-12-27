use super::*;
use crate::services::discord::turn_completion_events::{
    TurnCompletionEvent, publish_queue_eligible_completion_event, publish_turn_completion_event,
};

pub(super) async fn settle(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    token: Arc<CancelToken>,
) -> (Option<Arc<CancelToken>>, Option<String>) {
    let result = episode::claim(shared, provider, key, token).await;
    if result.0.is_some() {
        cleanup::schedule_input_reaction(shared, key, "turn_finalizer_cleanup");
        let (channel, message) = (key.channel_id, Some(key.user_msg_id));
        publish_turn_completion_event(
            shared,
            TurnCompletionEvent::mailbox_released(channel, message),
        );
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
        publish_queue_eligible_completion_event(shared, channel, message);
    }
    result
}
