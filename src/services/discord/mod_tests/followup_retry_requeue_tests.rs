use super::*;

const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

struct EnvGuard {
    previous: Option<String>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.previous.as_deref() {
            Some(value) => unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, value) },
            None => unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) },
        }
    }
}

fn followup_inflight(
    channel_id: ChannelId,
    user_msg_id: MessageId,
    preserve_on_cancel: bool,
) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        channel_id.get(),
        Some("adk-cc".to_string()),
        42,
        user_msg_id.get(),
        user_msg_id.get() + 1,
        "please continue".to_string(),
        Some("session-3752".to_string()),
        Some("AgentDesk-claude-3752".to_string()),
        Some("/tmp/agentdesk-3752.jsonl".to_string()),
        None,
        0,
    );
    state.set_followup_requeue_context(
        Some("reply context".to_string()),
        true,
        false,
        vec![
            crate::services::cluster::attachment_transfer::uploads::Upload::from("attachment-a"),
            crate::services::cluster::attachment_transfer::uploads::Upload::from("attachment-b"),
        ],
        preserve_on_cancel,
    );
    state
}

#[test]
fn pre_submit_requeue_preserves_context_and_returns_enqueue_outcome() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _guard = EnvGuard {
        previous: std::env::var(AGENTDESK_ROOT_DIR_ENV).ok(),
    };
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path()) };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut shared = make_shared_data_for_tests();
        let generation = 91;
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = generation;
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(3_752_001);
        let user_msg_id = MessageId::new(3_752_101);
        let retry_user_msg_id = MessageId::new(3_752_100);
        let mut state = followup_inflight(channel_id, user_msg_id, false);
        state.busy_followup_retry_user_msg_id = retry_user_msg_id.get();

        let outcome =
            mailbox_requeue_inflight_for_followup_retry(&shared, &provider, channel_id, &state)
                .await;

        assert!(outcome.enqueued);
        assert!(!outcome.merged);
        assert_eq!(outcome.refusal_reason, None);
        assert_eq!(outcome.persistence_error, None);

        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(snapshot.intervention_queue.len(), 1);
        let intervention = &snapshot.intervention_queue[0];
        assert_eq!(intervention.author_id, UserId::new(42));
        assert_eq!(intervention.message_id, user_msg_id);
        assert_eq!(intervention.queued_generation, generation);
        let source_generations: Vec<_> = intervention
            .source_message_queued_generations
            .iter()
            .map(|source| (source.message_id, source.queued_generation))
            .collect();
        assert_eq!(
            source_generations,
            vec![(user_msg_id, generation), (retry_user_msg_id, generation)]
        );
        assert_eq!(
            intervention.source_message_ids,
            vec![user_msg_id, retry_user_msg_id],
            "retry requeue must preserve the canonical source identity across another drain"
        );
        assert_eq!(intervention.text, "please continue");
        assert_eq!(intervention.reply_context.as_deref(), Some("reply context"));
        assert!(intervention.has_reply_boundary);
        assert!(!intervention.merge_consecutive);
        assert_eq!(
            intervention.pending_uploads,
            vec![
                crate::services::cluster::attachment_transfer::uploads::Upload::from(
                    "attachment-a"
                ),
                crate::services::cluster::attachment_transfer::uploads::Upload::from(
                    "attachment-b"
                )
            ]
        );
    });
}

/// #4247 FIX 2 (mutation-provable): a PRE-submit busy-timeout requeue of a
/// genuine-human turn whose `followup_preserve_on_cancel` decision was
/// stored as `true` must reconstruct a MARKED `Intervention` (non-empty
/// `source_message_queued_generations`, `preserve_on_cancel() == true`).
/// Mutating `mailbox_requeue_inflight_for_followup_retry` back to the
/// unconditional `Vec::new()` this fix replaced makes this assertion fail
/// (not a compile error).
#[test]
fn pre_submit_requeue_of_marked_followup_reconstructs_marked_intervention() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _guard = EnvGuard {
        previous: std::env::var(AGENTDESK_ROOT_DIR_ENV).ok(),
    };
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path()) };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(3_752_003);
        let user_msg_id = MessageId::new(3_752_103);
        let state = followup_inflight(channel_id, user_msg_id, true);

        let outcome =
            mailbox_requeue_inflight_for_followup_retry(&shared, &provider, channel_id, &state)
                .await;
        assert!(outcome.enqueued);

        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(snapshot.intervention_queue.len(), 1);
        let intervention = &snapshot.intervention_queue[0];
        assert!(
            !intervention.source_message_queued_generations.is_empty(),
            "a marked followup requeue must not reconstruct an unmarked (empty) intervention"
        );
        assert!(
            intervention.preserve_on_cancel(),
            "a marked followup requeue must carry preserve_on_cancel() == true"
        );
    });
}

#[test]
fn inflight_retry_restores_earlier_message_without_reversing_fifo_4797() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _guard = EnvGuard {
        previous: std::env::var(AGENTDESK_ROOT_DIR_ENV).ok(),
    };
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path()) };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_797_001);
        let first_id = MessageId::new(4_797_101);
        let later_id = MessageId::new(4_797_102);
        let state = followup_inflight(channel_id, first_id, false);
        let later = Intervention {
            author_id: UserId::new(43),
            author_is_bot: true,
            message_id: later_id,
            queued_generation: shared.restart.current_generation,
            source_message_ids: vec![later_id],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: "later bot B".to_string(),
            mode: crate::services::turn_orchestrator::InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        };
        mailbox_enqueue_intervention(&shared, &provider, channel_id, later.clone()).await;

        let retry =
            mailbox_requeue_inflight_for_followup_retry(&shared, &provider, channel_id, &state)
                .await;
        assert!(retry.enqueued);

        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        let order: Vec<_> = snapshot
            .intervention_queue
            .iter()
            .map(|item| item.message_id)
            .collect();
        assert_eq!(order, vec![first_id, later_id]);
        assert!(!snapshot.intervention_queue[0].author_is_bot);
        assert!(snapshot.intervention_queue[1].author_is_bot);

        let duplicate =
            mailbox_requeue_inflight_for_followup_retry(&shared, &provider, channel_id, &state)
                .await;
        assert!(!duplicate.enqueued);
        assert_eq!(
            duplicate.refusal_reason,
            Some(crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued)
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(
            snapshot.intervention_queue.len(),
            2,
            "duplicate inflight retry must not create a second queued prompt"
        );
    });
}
