use super::*;
use crate::services::discord::outbound::completed_turn_ledger;
use crate::services::turn_orchestrator::{
    SourceMessageQueuedGeneration, TakeNextSoftResult, load_channel_pending_queue_for_tests,
};

const HANDOFF_BODY: &str = "[family-counsel → project-agentdesk 핸드오프] 제안 수용";

struct ScopedRuntimeRoot {
    _lock: std::sync::MutexGuard<'static, ()>,
    temp: tempfile::TempDir,
    prev: Option<std::ffi::OsString>,
}

impl Drop for ScopedRuntimeRoot {
    fn drop(&mut self) {
        unsafe {
            match self.prev.take() {
                Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
            }
        }
    }
}

fn scoped_runtime_root() -> ScopedRuntimeRoot {
    let lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
    let temp = tempfile::tempdir().expect("temp runtime root");
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    ScopedRuntimeRoot {
        _lock: lock,
        temp,
        prev,
    }
}

fn queued(id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: true,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration::new(
            MessageId::new(id),
            crate::services::discord::runtime_store::process_generation(),
        )],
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

async fn enqueue(shared: &Arc<SharedData>, channel_id: ChannelId, item: Intervention) {
    let outcome = with_post_enqueue_idle_queue_kick_suppressed(mailbox_enqueue_intervention(
        shared,
        &ProviderKind::Claude,
        channel_id,
        item,
    ))
    .await;
    assert!(outcome.enqueued, "fixture enqueue refused: {outcome:?}");
}

async fn actor_take(shared: &Arc<SharedData>, channel_id: ChannelId) -> TakeNextSoftResult {
    shared
        .mailbox(channel_id)
        .take_next_soft(queue_persistence_context(
            shared,
            &ProviderKind::Claude,
            channel_id,
        ))
        .await
}

fn disk_queue_ids(shared: &SharedData, channel_id: ChannelId) -> Vec<u64> {
    load_channel_pending_queue_for_tests(&ProviderKind::Claude, &shared.token_hash, channel_id)
        .0
        .iter()
        .map(|item| item.message_id.get())
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn released_mailbox_delivers_a_same_body_new_id() {
    let _root = scoped_runtime_root();
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(6_288_100);
    let handoff = MessageId::new(6_288_102);
    let occupant = MessageId::new(6_288_101);
    let token = Arc::new(CancelToken::new());
    assert!(mailbox_try_start_turn(&shared, channel_id, token, UserId::new(1), occupant).await);
    enqueue(&shared, channel_id, queued(handoff.get(), HANDOFF_BODY)).await;

    let while_occupied = idle_queue_take_next_soft_if_ready(&shared, &provider, channel_id).await;
    assert!(while_occupied.intervention.is_none());
    assert_eq!(disk_queue_ids(&shared, channel_id), vec![handoff.get()]);

    mailbox_finish_turn(&shared, &provider, channel_id).await;
    let drained = idle_queue_take_next_soft_if_ready(&shared, &provider, channel_id).await;
    assert!(drained.persistence_error.is_none());
    let first = drained.intervention.as_ref().unwrap();
    assert_eq!(
        (first.message_id, first.text.as_str()),
        (handoff, HANDOFF_BODY)
    );
    let token = Arc::new(CancelToken::new());
    assert!(mailbox_try_start_turn(&shared, channel_id, token, UserId::new(1), handoff).await);
    drop(drained);
    mailbox_finish_turn(&shared, &provider, channel_id).await;
    assert!(disk_queue_ids(&shared, channel_id).is_empty());

    let fresh = MessageId::new(6_288_103);
    enqueue(&shared, channel_id, queued(fresh.get(), HANDOFF_BODY)).await;
    let result = idle_queue_take_next_soft_if_ready(&shared, &provider, channel_id).await;
    assert!(result.persistence_error.is_none());
    let delivered = result.intervention.unwrap();
    assert_eq!(delivered.message_id, fresh);
    assert_eq!(delivered.text, HANDOFF_BODY);
}

#[tokio::test(flavor = "current_thread")]
async fn absent_or_unreadable_ledger_settles_nothing() {
    let root = scoped_runtime_root();
    let provider = ProviderKind::Claude;
    let absent = 6_288_400;
    let corrupt = 6_288_410;
    let path = root
        .temp
        .path()
        .join("runtime/discord_completed_turn_ledger/claude")
        .join(format!("{corrupt}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"{").unwrap();
    for channel in [absent, corrupt] {
        assert!(completed_turn_ledger::read_ledger(&provider, channel).is_none());
        assert!(completed_turn_ledger::settled_user_msg_ids(&provider, channel).is_empty());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn clock_sample_preserves_original_source_time() {
    for human in [false, true] {
        let _root = scoped_runtime_root();
        let shared = make_shared_data_for_tests();
        let channel = ChannelId::new(6_289_900);
        let h = 6_289_901;
        let mut item = queued(h, "new episode");
        item.source_message_queued_generations = vec![if human {
            SourceMessageQueuedGeneration::user_instruction(
                MessageId::new(h),
                item.queued_generation,
            )
        } else {
            SourceMessageQueuedGeneration::new(MessageId::new(h), item.queued_generation)
        }];
        let source_time = Some(1_700_000_000_000_001);
        item.source_message_queued_generations[0].enqueued_at_epoch_us = source_time;
        let called = std::rc::Rc::new(std::cell::Cell::new(false));
        let hook_called = called.clone();
        Intervention::source_clock_sample_hook_for_tests(move || hook_called.set(true));
        enqueue(&shared, channel, item).await;
        assert!(called.get());
        let result = actor_take(&shared, channel).await;
        assert!(result.queue_exit_events.is_empty());
        let dispatched = result.intervention.unwrap();
        assert_eq!(dispatched.message_id.get(), h);
        assert_eq!(
            dispatched.source_message_queued_generations[0].enqueued_at_epoch_us,
            source_time
        );
    }
}
