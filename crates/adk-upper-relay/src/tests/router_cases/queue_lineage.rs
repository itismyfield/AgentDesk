use adk_engine::services::discord::busy_followup_retry_store as store;
use adk_engine::services::turn_orchestrator::{self as queue, Intervention};
use adk_runtime::config::{TestEnvVarGuard, shared_test_env_lock};
use adk_runtime::services::provider::ProviderKind;
use poise::serenity_prelude as serenity;

#[test]
fn actual_merge_persistence_restores_canonical_retry_lineage_4888() {
    let _lock = shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::tempdir().expect("runtime root");
    let _env =
        TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
    let provider = ProviderKind::Claude;
    let channel_id = serenity::ChannelId::new(4_888_201);
    let source_a = serenity::MessageId::new(4_888_202);
    let merged_head_b = serenity::MessageId::new(4_888_203);
    let notice = serenity::MessageId::new(4_888_204);
    let token_hash = "busy-retry-lineage-4888";

    store::bind_notice_if_absent(&provider, channel_id.get(), source_a.get(), notice.get())
        .expect("bind source retry notice");
    for _ in 0..store::MAX_BUSY_RETRY_COUNT {
        store::record_busy_retry(&provider, channel_id.get(), source_a.get(), notice.get())
            .expect("record source retry");
    }

    let intervention = |message_id: serenity::MessageId, text: &str| Intervention {
        author_id: serenity::UserId::new(4_888_205),
        author_is_bot: false,
        message_id,
        queued_generation: 7,
        source_message_ids: vec![message_id],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: queue::InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: true,
        pending_uploads: Vec::new(),
    };
    let mut queue = Vec::new();
    assert!(
        queue::enqueue_intervention(&mut queue, intervention(source_a, "source A"), None,).enqueued
    );
    let merged =
        queue::enqueue_intervention(&mut queue, intervention(merged_head_b, "head B"), None);
    assert!(merged.enqueued && merged.merged);
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].message_id, merged_head_b);
    assert_eq!(queue[0].source_message_ids, vec![source_a, merged_head_b]);

    queue::save_channel_queue(&provider, token_hash, channel_id, &queue, None)
        .expect("persist merged queue");
    let (restored, failures) = queue::load_pending_queues(&provider, token_hash);
    assert!(failures.is_empty());
    let restored = &restored[&channel_id][0];
    assert_eq!(restored.message_id, merged_head_b);
    assert_eq!(restored.source_message_ids, vec![source_a, merged_head_b]);

    let retry_identity = store::resolve_identity(
        &provider,
        channel_id.get(),
        restored.message_id.get(),
        &restored.source_message_ids,
    );
    assert_eq!(retry_identity.user_msg_id, source_a.get());
    let retry_state = retry_identity.state.expect("source A retry state");
    assert_eq!(retry_state.notice_message_id, notice.get());
    assert!(
        store::state_is_capped(Some(retry_state)),
        "merged head B must inherit source A's aggregate retry cap"
    );
}
