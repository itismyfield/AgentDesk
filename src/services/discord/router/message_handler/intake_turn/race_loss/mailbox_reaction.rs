use super::*;

pub(super) async fn note_queue_pending(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    user_msg_id: MessageId,
    source: &'static str,
) {
    let emoji = crate::services::discord::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION;
    let delivered = crate::services::discord::queue_marker::note_added_current(
        shared,
        http,
        channel_id,
        user_msg_id,
        emoji,
        source,
    )
    .await;
    crate::services::discord::outbound::reaction_control::ensure_queue_reaction_or_fallback_http(
        http,
        channel_id,
        shared,
        user_msg_id,
        delivered,
    )
    .await;
}
