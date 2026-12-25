use super::{
    ChannelId, QueueExitEvent, QueueExitKind, SharedData, queue_marker, queue_overflow_dlq,
};

pub fn queue_exit_feedback_emoji(kind: QueueExitKind) -> char {
    match kind {
        QueueExitKind::Cancelled => '🚫',
        QueueExitKind::Superseded | QueueExitKind::Overflow => '⏏',
    }
}

pub async fn apply_queue_exit_feedback(
    shared: &SharedData,
    channel_id: ChannelId,
    queue_exit_events: &[QueueExitEvent],
) {
    let queue_exit_events: Vec<&QueueExitEvent> = queue_exit_events
        .iter()
        .filter(|event| event.intervention.author_id.get() > 1)
        .collect();
    if queue_exit_events.is_empty() {
        return;
    }

    super::queue_io::clear_exited_early(shared, channel_id, &queue_exit_events).await;

    queue_overflow_dlq::record_queue_overflow_dead_letters(shared, channel_id, &queue_exit_events);
    queue_overflow_dlq::maybe_notify_queue_overflow(shared, channel_id, &queue_exit_events);

    let Some(http) = shared.serenity_http_or_token_fallback() else {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(target: "agentdesk::services::discord",
            "  [{ts}] ⚠ QUEUE-FEEDBACK: skipped {} queue exit reaction(s) in channel {} (no Http source)",
            queue_exit_events.len(),
            channel_id,
        );
        return;
    };

    queue_marker::drain_queue_exit_markers(shared, &http, channel_id, &queue_exit_events).await;
    for event in queue_exit_events {
        let message_id = event.intervention.message_id;
        let emoji = queue_exit_feedback_emoji(event.kind);
        queue_marker::note_exit_feedback_added(shared, &http, channel_id, message_id, emoji).await;
    }
}
