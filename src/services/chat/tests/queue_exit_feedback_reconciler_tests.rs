use super::*;

fn queue_exit_intervention(message_id: MessageId) -> Intervention {
    use crate::services::turn_orchestrator::test_support::queue_input;
    queue_input(
        message_id.get(),
        7,
        91,
        "queued text",
        std::time::Instant::now,
    )
}

#[tokio::test]
async fn apply_queue_exit_feedback_adds_feedback_reaction_through_reconciler() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let _ = shared
        .http
        .cached_bot_token
        .set("Bot test-token".to_string());
    let channel_id = ChannelId::new(100_000_000_000_231);
    let cases = [
        (
            MessageId::new(100_000_000_000_232),
            QueueExitKind::Cancelled,
        ),
        (
            MessageId::new(100_000_000_000_234),
            QueueExitKind::Superseded,
        ),
        (MessageId::new(100_000_000_000_235), QueueExitKind::Overflow),
    ];

    for (message_id, kind) in cases {
        let event = QueueExitEvent {
            intervention: queue_exit_intervention(message_id),
            kind,
        };
        apply_queue_exit_feedback(&shared, channel_id, &[event]).await;
        let emoji = queue_exit_feedback_emoji(kind);

        assert!(
            shared.turn_view_reconciler.ops().iter().any(|op| {
                op.target.channel_id == channel_id
                    && op.target.message_id == message_id
                    && op.add
                    && op.emoji == emoji
            }),
            "{emoji} queue-exit feedback must route through the reconciler"
        );
    }
}
