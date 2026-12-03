use super::*;
use crate::services::discord::test_fixtures::discord_http::MockDiscord;

struct EnvReset(Option<std::ffi::OsString>);

impl Drop for EnvReset {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn user_intervention(id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(id),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

fn lost_notices(mock: &MockDiscord, channel: ChannelId) -> usize {
    let lost = |request: &&String| request.contains("큐에 넣지 못해");
    mock.requests_for(channel.get()).iter().filter(lost).count()
}

#[tokio::test]
async fn owner_return_preserves_marker_rejects_wrong_lease_and_runs_once() {
    use crate::services::turn_orchestrator::{EnqueueRefusalReason, QueuePersistenceContext};
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(8_091_301);
    let other = ChannelId::new(8_091_311);
    let handle = shared.mailbox(channel);
    let ctx = QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
    let head = user_intervention(8_091_302, "owner return");
    assert!(handle.enqueue(head.clone(), ctx.clone()).await.enqueued);
    let taken = handle.take_next_soft(ctx.clone()).await;
    assert!(
        shared
            .mailbox(other)
            .enqueue(user_intervention(8_091_312, "other owner"), ctx.clone())
            .await
            .enqueued
    );
    let foreign = shared.mailbox(other).take_next_soft(ctx.clone()).await;
    let denied = handle
        .return_dequeued_head(head.clone(), ctx.clone(), foreign.dispatch_lease.unwrap())
        .await;
    assert_eq!(
        denied.refusal_reason,
        Some(EnqueueRefusalReason::SourceIdPendingOrActive)
    );
    let returned = handle
        .return_dequeued_head(head.clone(), ctx.clone(), taken.dispatch_lease.unwrap())
        .await;
    assert!(returned.enqueued && returned.persistence_error.is_none());
    assert!(
        crate::services::turn_orchestrator::load_channel_pending_dispatch_marker(
            &ProviderKind::Claude,
            &shared.token_hash,
            channel,
        )
        .is_some(),
        "return itself must not consume the marker"
    );
    let taken = handle.take_next_soft(ctx.clone()).await;
    let (returned, receipt) = tokio::join!(
        handle.return_dequeued_head(head.clone(), ctx.clone(), taken.dispatch_lease.unwrap()),
        handle.enqueue(head.clone(), ctx.clone()),
    );
    assert!(returned.enqueued && returned.persistence_error.is_none());
    assert!(!receipt.enqueued);
    assert!(matches!(
        receipt.refusal_reason,
        Some(
            EnqueueRefusalReason::SourceIdPendingOrActive
                | EnqueueRefusalReason::SourceIdAlreadyQueued
        )
    ));
    assert!(handle.snapshot().await.pending_user_dispatch.is_none());
    let replay = handle.enqueue(head.clone(), ctx.clone()).await;
    assert!(!replay.enqueued);
    assert_eq!(handle.snapshot().await.intervention_queue.len(), 1);
    let next = handle.take_next_soft(ctx.clone()).await;
    assert_eq!(next.intervention.unwrap().message_id, head.message_id);
    assert!(
        handle
            .try_start_turn(
                Arc::new(crate::services::provider::CancelToken::new()),
                head.author_id,
                head.message_id
            )
            .await
    );
    handle.finish_turn(ctx.clone()).await;
    assert!(handle.take_next_soft(ctx).await.intervention.is_none());
    shared.mailboxes.remove_fixture_for_test(channel);
    shared.mailboxes.remove_fixture_for_test(other);
}

