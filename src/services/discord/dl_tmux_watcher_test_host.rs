//! DL `tmux_watcher`·`watchers` 시험 가운데 ROOT 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[cfg(unix)]
#[path = "tmux_watcher/adopted_run_first_output_tests.rs"]
#[cfg(test)]
mod adopted_run_first_output_tests;

#[cfg(unix)]
#[cfg(test)]
#[path = "tmux_watcher/judged_stop_harness_tests.rs"]
mod judged_stop_harness_tests;

#[cfg(unix)]
#[path = "tmux_watcher/o_seed_install_tests.rs"]
#[cfg(test)]
mod o_seed_install_tests;

#[cfg(unix)]
#[path = "tmux_watcher/o_capsule_origin_tests.rs"]
#[cfg(test)]
mod o_capsule_origin_tests;

#[cfg(unix)]
#[path = "tmux_watcher/read_source_switch_tests.rs"]
#[cfg(test)]
mod read_source_switch_tests;

#[cfg(unix)]
#[path = "tmux_watcher/receipt_watcher_harness_tests.rs"]
#[cfg(test)]
mod receipt_watcher_harness_tests;

#[cfg(unix)]
#[path = "tmux_watcher/terminal_commit_epilogue/synthetic_mailbox_release_tests.rs"]
#[cfg(test)]
mod synthetic_mailbox_release_tests;

#[cfg(unix)]
#[path = "tmux_watcher/streaming_status_tick/native_collector_tests.rs"]
#[cfg(test)]
mod native_collector_tests;

#[cfg(unix)]
#[path = "watchers/lifecycle/watcher_install_fixture_tests.rs"]
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) mod watcher_install_fixture;
#[cfg(unix)]
#[path = "watchers/lifecycle/watcher_install_fixture_tests.rs"]
#[cfg(feature = "test-support")]
pub mod watcher_install_fixture;

#[cfg(test)]
#[cfg(unix)]
mod finalize_queue_tests {
    // Restored-turn finalize entries that release the mailbox and keep the queued follow-up.

    use serenity::all::{ChannelId, MessageId, UserId};

    use crate::config::TestEnvVarGuard;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::InflightTurnState;
    use crate::services::discord::tmux::finish_restored_watcher_active_turn;
    use crate::services::discord::tmux::tmux_watcher::TuiCompletionGateOutcome;
    use crate::services::discord::tmux::tmux_watcher::commit_decisions::{
        mark_watcher_terminal_delivery_committed, watcher_terminal_commit_side_effects_for_test,
    };
    use crate::services::discord::{
        mailbox_enqueue_intervention, mailbox_snapshot, mailbox_take_next_soft_intervention,
        mailbox_try_start_turn,
    };
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{Intervention, InterventionMode};

    fn test_watcher_handle(tmux_session_name: &str) -> crate::services::discord::TmuxWatcherHandle {
        crate::services::discord::TmuxWatcherHandle {
            tmux_session_name: tmux_session_name.to_string(),
            output_path: format!("/tmp/{tmux_session_name}.jsonl"),
            paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resume_offset: std::sync::Arc::new(std::sync::Mutex::new(None)),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pause_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            turn_delivered: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_heartbeat_ts_ms: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(
                crate::services::discord::tmux_watcher_now_ms(),
            )),
        }
    }

    // SAFETY (await_holding_lock): see the inline comment — the process-wide
    // env-dir Mutex is held across awaits to serialize env-mutating tests, which
    // is sound on the current-thread test runtime. Test-only.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn terminal_delivery_timeout_cleanup_releases_mailbox_and_preserves_followup_queue() {
        // Serialize on the PROCESS-WIDE `AGENTDESK_ROOT_DIR` lock (shared with
        // standby_relay / turn_finalizer / config tests). The guard is held
        // across awaits, which is sound because `#[tokio::test]` runs on a
        // current-thread runtime (the future is never moved across threads).
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmp = tempfile::tempdir().expect("tempdir");
        let _root_guard =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", tmp.path());

        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(987_3000);
        let tmux_session_name = "AgentDesk-claude-adk-cc";
        assert!(
            mailbox_try_start_turn(
                &shared,
                channel_id,
                std::sync::Arc::new(CancelToken::new()),
                UserId::new(42),
                MessageId::new(1001),
            )
            .await
        );

        let enqueue = mailbox_enqueue_intervention(
            &shared,
            &provider,
            channel_id,
            Intervention {
                author_id: UserId::new(99),
                author_is_bot: false,
                message_id: MessageId::new(2001),
                queued_generation: crate::services::discord::runtime_store::process_generation(),
                source_message_ids: vec![MessageId::new(2001)],
                source_message_queued_generations: Vec::new(),
                source_text_segments: Vec::new(),
                text: "queued follow-up".to_string(),
                mode: InterventionMode::Soft,
                created_at: std::time::Instant::now(),
                reply_context: None,
                has_reply_boundary: false,
                merge_consecutive: false,
                pending_uploads: Vec::new(),
            },
        )
        .await;
        assert!(enqueue.enqueued);

        let mut state = InflightTurnState::new(
            provider.clone(),
            channel_id.get(),
            Some("adk-cc".to_string()),
            42,
            1001,
            1002,
            "prompt".to_string(),
            Some("session-2999".to_string()),
            Some(tmux_session_name.to_string()),
            Some("/tmp/agentdesk-2999-output.jsonl".to_string()),
            None,
            64,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        state.turn_start_offset = Some(64);
        crate::services::discord::inflight::save_inflight_state(&state).expect("save inflight");
        let identity = crate::services::discord::inflight::InflightTurnIdentity::from_state(&state);
        assert!(mark_watcher_terminal_delivery_committed(
            &provider,
            channel_id,
            tmux_session_name,
            (Some(&identity), false, false),
            "delivered response",
            64,
            Some(7),
            128,
            None,
        ));

        let side_effects = watcher_terminal_commit_side_effects_for_test(
            true,
            TuiCompletionGateOutcome::BusyObserved,
            true,
        );
        assert!(side_effects.clear_inflight);
        assert!(side_effects.finish_restored_turn);
        crate::services::discord::inflight::clear_inflight_state(&provider, channel_id.get());
        finish_restored_watcher_active_turn(
            &shared,
            &provider,
            channel_id,
            state.user_msg_id,
            true,  // finish_mailbox_on_completion (restore semantics)
            false, // normal_completion: this path is restore-gated
            false, // kickoff_queue
            None,  // claim_snapshot: not a synthetic-claim path
            "terminal_delivery_timeout_cleanup_test",
        )
        .await;

        assert!(
            crate::services::discord::inflight::load_inflight_state(&provider, channel_id.get())
                .is_none()
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(snapshot.cancel_token.is_none());
        assert_eq!(snapshot.intervention_queue.len(), 1);
        let next = mailbox_take_next_soft_intervention(&shared, &provider, channel_id)
            .await
            .into_intervention()
            .map(|(intervention, _, _)| intervention.text);
        assert_eq!(next.as_deref(), Some("queued follow-up"));
    }

    // The watchdog timeout calls the single finalize entry with the timeout argument shape; the
    // mailbox token is released once and the queued follow-up stays drainable.
    #[test]
    fn watchdog_timeout_path_releases_mailbox_via_finalizer_and_does_not_double_finalize() {
        // The env lock covers the whole async body; `block_on` keeps the std guard out of any await.
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmp = tempfile::tempdir().expect("tempdir");
        let _root_guard =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", tmp.path());

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime");
        runtime.block_on(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(987_3419);
        let tmux_session_name = "AgentDesk-claude-adk-cc-9873419";
        shared
            .tmux_watchers
            .insert(channel_id, test_watcher_handle(tmux_session_name));

        // Live active turn whose long run will "time out" (cancel token held).
        assert!(
            mailbox_try_start_turn(
                &shared,
                channel_id,
                std::sync::Arc::new(CancelToken::new()),
                UserId::new(42),
                MessageId::new(5001),
            )
            .await
        );
        // A queued follow-up that the wedge would have stranded forever.
        let enqueue = mailbox_enqueue_intervention(
            &shared,
            &provider,
            channel_id,
            Intervention {
                author_id: UserId::new(99),
                author_is_bot: false,
                message_id: MessageId::new(6001),
                queued_generation: crate::services::discord::runtime_store::process_generation(),
                source_message_ids: vec![MessageId::new(6001)],
                source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
                text: "post-timeout follow-up".to_string(),
                mode: InterventionMode::Soft,
                created_at: std::time::Instant::now(),
                reply_context: None,
                has_reply_boundary: false,
                merge_consecutive: false,
                pending_uploads: Vec::new(),
            },
        )
        .await;
        assert!(enqueue.enqueued);

        // The guard clears inflight inline before calling the helper; mirror that.
        crate::services::discord::inflight::clear_inflight_state(&provider, channel_id.get());
        let drove = finish_restored_watcher_active_turn(
            &shared,
            &provider,
            channel_id,
            5001,  // real user_msg_id captured pre-clear
            true,  // finish_mailbox_on_completion — release the watcher-owned token
            false, // normal_completion — a watchdog timeout is NOT a confirmed completion
            true,  // kickoff_queue — admit the next queued turn
            None,
            "watcher turn watchdog timeout (#3419)",
        )
        .await;
        assert!(
            drove,
            "timeout path must drive the finalizer (finish_mailbox_on_completion gate)"
        );

        // The wedge fix: the mailbox token is released so the advance gate opens.
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(
            snapshot.cancel_token.is_none(),
            "#3419: timeout finalize must release the mailbox cancel_token"
        );
        // The queued follow-up survived the finalize and is now drainable.
        assert_eq!(snapshot.intervention_queue.len(), 1);
        let next = mailbox_take_next_soft_intervention(&shared, &provider, channel_id)
            .await
            .into_intervention()
            .map(|(intervention, _, _)| intervention.text);
        assert_eq!(next.as_deref(), Some("post-timeout follow-up"));

        // Once-gate: a later normal-completion submit for the same turn is a no-op, and the
        // channel still accepts a new turn.
        finish_restored_watcher_active_turn(
            &shared,
            &provider,
            channel_id,
            5001,
            false,
            true,
            false,
            None,
            "watcher fresh ready-for-input idle (structural/pane-idle completion)",
        )
        .await;
        let snapshot_after = mailbox_snapshot(&shared, channel_id).await;
        assert!(
            snapshot_after.cancel_token.is_none(),
            "#3419: a second finalize must not re-arm the mailbox token (idempotent once-gate)"
        );
        // The channel is healthy: a brand-new turn can start (no wedge, no
        // counter corruption from the double submit).
        assert!(
            mailbox_try_start_turn(
                &shared,
                channel_id,
                std::sync::Arc::new(CancelToken::new()),
                UserId::new(43),
                MessageId::new(7001),
            )
            .await,
            "#3419: channel must accept a new turn after the timeout finalize + idempotent re-submit"
        );
        });
    }
}
