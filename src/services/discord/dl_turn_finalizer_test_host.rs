//! DL `turn_finalizer`·`queue_io` 시험 가운데 ROOT 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "queue_io/decision_drain_tests.rs"]
mod decision_drain_tests;

#[path = "turn_finalizer/finalize/tests/residue_tests.rs"]
mod residue_tests;

#[cfg(unix)]
#[path = "queue_io/input_owner/claude_handoff/tests/actual_close_tests.rs"]
mod claude_handoff_tests;

#[path = "queue_io/input_owner/closed_tests.rs"]
mod input_owner_closed_tests;

#[cfg(test)]
mod row_retirement_admission_tests {
    // Turns admitted around a drifted-row retirement.

    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use poise::serenity_prelude::ChannelId;
    use serenity::model::id::{MessageId, UserId};

    use crate::services::discord::SharedData;
    use crate::services::discord::inflight::{
        self, GuardedSaveOutcome, InflightTurnState, load_inflight_state, save_inflight_state,
    };
    use crate::services::discord::turn_finalizer::episode::row_retirement::set_before_cas;
    use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
    use crate::services::discord::turn_finalizer::{FinalizeOutcome, TurnKey};
    use crate::services::provider::{CancelToken, ProviderKind};

    const TMUX: &str = "adk-codex-retire";

    async fn busy(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        nonce: Option<&str>,
    ) -> Arc<CancelToken> {
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(
            nonce.map(str::to_owned),
        ));
        shared
            .mailbox(channel)
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(123))
            .await;
        shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
        token
    }

    /// The episode's row with its finalizer id drifted from the mailbox key 123.
    fn drifted_row(channel: ChannelId, nonce: Option<&str>) -> InflightTurnState {
        let mut row = InflightTurnState::new(
            ProviderKind::Codex,
            channel.get(),
            None,
            7,
            124,
            124,
            "prompt".to_string(),
            None,
            Some(TMUX.to_string()),
            None,
            None,
            0,
        );
        row.turn_nonce = nonce.map(str::to_owned);
        save_inflight_state(&row).expect("seed row");
        load_inflight_state(&ProviderKind::Codex, channel.get()).expect("seeded row")
    }

    fn row_path(channel: ChannelId) -> std::path::PathBuf {
        inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Codex,
            channel.get(),
        )
    }

    fn row_bytes(channel: ChannelId) -> Option<Vec<u8>> {
        std::fs::read(row_path(channel)).ok()
    }

    fn key(shared: &SharedData, channel: ChannelId, nonce: Option<&str>) -> TurnKey {
        TurnKey::new(channel, 123, shared.restart.current_generation).with_episode_nonce(nonce)
    }

    /// An intake turn's start up to its row create; `None` once that create met a durable row.
    async fn start_turn(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        message: u64,
    ) -> (Arc<CancelToken>, InflightTurnState, bool) {
        let token = Arc::new(CancelToken::new());
        let id = MessageId::new(message);
        let claimed = crate::services::discord::mailbox_try_start_turn(
            shared,
            channel,
            token.clone(),
            UserId::new(7),
            id,
        )
        .await;
        assert!(claimed, "the mailbox admits turn {message}");
        let mut state = InflightTurnState::new(
            ProviderKind::Codex,
            channel.get(),
            None,
            7,
            message,
            0,
            "turn b".to_string(),
            None,
            None,
            None,
            None,
            0,
        );
        state.turn_nonce = token.turn_nonce().map(str::to_owned);
        state.source_message_ids = vec![message];
        state.busy_followup_retry_user_msg_id = message;
        state.set_followup_requeue_context(None, false, false, Vec::new(), true);
        let created = inflight::save_inflight_state_create_new(&state).is_ok();
        (token, state, created)
    }

    /// B admitted between A's release and retirement is deferred once (headless: Conflict) and
    /// then starts once; a B admitted after it is untouched by A's late duplicate.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn turns_admitted_around_the_retirement_keep_their_input_and_row() {
        with_isolated_runtime_root(|| async {
            for (index, headless) in [false, true].into_iter().enumerate() {
                let shared =
                    crate::services::discord::make_shared_data_for_tests_with_storage(None);
                let provider = ProviderKind::Codex;
                let channel = ChannelId::new(648_540 + index as u64);
                busy(&shared, channel, Some("episode-a")).await;
                drifted_row(channel, Some("episode-a"));
                let deferred = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let (hook_shared, hook_deferred) = (shared.clone(), deferred.clone());
                let runtime = tokio::runtime::Handle::current();
                set_before_cas(
                    channel.get(),
                    Box::new(move || {
                        tokio::task::block_in_place(|| {
                            runtime.block_on(async {
                                let (token, state, created) =
                                    start_turn(&hook_shared, channel, 648_601).await;
                                assert!(!created, "A's row still holds the channel");
                                if headless {
                                    crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                                    &hook_shared,
                                    channel,
                                    &token,
                                )
                                .await;
                                    return;
                                }
                                let reason = "foreign_row_start_deferred";
                                let queued =
                                    crate::services::discord::live_bridge::defer_unstarted_turn(
                                        &hook_shared,
                                        &ProviderKind::Codex,
                                        &state,
                                        &token,
                                        true,
                                        reason,
                                    )
                                    .await;
                                assert!(queued);
                                hook_deferred.fetch_add(1, Ordering::Relaxed);
                            })
                        })
                    }),
                );
                let key = key(&shared, channel, Some("episode-a"));
                shared
                    .turn_finalizer
                    .submit_stale_busy_cancel(
                        key,
                        provider.clone(),
                        Some("episode-a".to_string()),
                        TMUX.to_string(),
                        shared.clone(),
                    )
                    .await;
                assert_eq!(row_bytes(channel), None, "A's row retired");
                let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel).await;
                assert!(snapshot.cancel_token.is_none(), "B's claim was released");
                if headless {
                    assert!(
                        snapshot.intervention_queue.is_empty(),
                        "the caller keeps the input"
                    );
                    continue;
                }
                assert_eq!(deferred.load(Ordering::Relaxed), 1);
                let taken = crate::services::discord::idle_queue_take_next_soft_if_ready(
                    &shared, &provider, channel,
                )
                .await;
                let (item, _, _lease) = taken.into_intervention().expect("B requeued");
                assert_eq!(item.message_id.get(), 648_601);
                let (b_token, mut b_row, created) = start_turn(&shared, channel, 648_601).await;
                assert!(created, "B starts once after the retirement");
                let entry = b_row.clone();
                assert_eq!(
                    inflight::patch_bridge_entry_state_if_identity_unchanged(
                        &entry, &mut b_row, "test"
                    ),
                    GuardedSaveOutcome::Saved
                );
                let b_bytes = row_bytes(channel);
                let late = shared
                    .turn_finalizer
                    .submit_stale_busy_cancel(
                        key,
                        provider.clone(),
                        Some("episode-a".to_string()),
                        TMUX.to_string(),
                        shared.clone(),
                    )
                    .await;
                assert!(matches!(late, FinalizeOutcome::AlreadyFinalized));
                let live = crate::services::discord::mailbox_snapshot(&shared, channel).await;
                assert!(Arc::ptr_eq(live.cancel_token.as_ref().unwrap(), &b_token));
                assert!(!b_token.cancelled.load(Ordering::Acquire));
                assert_eq!(row_bytes(channel), b_bytes, "B's row bytes unchanged");
                assert!(live.intervention_queue.is_empty());
            }
        })
        .await;
    }
}

#[cfg(test)]
mod idle_queue_backlog_tests {
    // Idle queue kicks and backstops that read the queued head.

    use std::sync::Arc;
    use std::time::Instant;

    use serenity::model::id::{ChannelId, MessageId, UserId};

    use crate::config::TestEnvVarGuard;
    use crate::services::discord::queue_io::backstop::DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY;
    use crate::services::discord::queue_io::{
        arm_event_backstop_after_no_start_if_queue_nonempty,
        arm_slow_idle_queue_backstop_if_queue_nonempty, cancel_backstop_test_support,
        idle_queue_backstop_delay_for_tests, idle_queue_backstop_fires_for_tests,
        schedule_deferred_idle_queue_kickoff_immediate,
        schedule_race_loss_requeue_post_enqueue_idle_recheck, set_idle_queue_kick_hook_for_tests,
        spawn_turn_completion_idle_queue_listener, with_post_enqueue_idle_queue_kick_suppressed,
    };
    use crate::services::discord::turn_completion_events::{
        TURN_COMPLETION_EVENT_BUS_CAPACITY, TurnCompletionEvent, publish_turn_completion_event,
    };
    use crate::services::discord::{
        IdleQueueKickoffChannelOutcome, SharedData, busy_followup_retry_store,
        idle_queue_snapshot_has_kickable_backlog, inflight, mailbox_abandon_pending_dispatch,
        mailbox_abandon_unclaimed_dispatch_after_success, mailbox_enqueue_intervention,
        mailbox_finish_turn, mailbox_snapshot, mailbox_take_next_automatic_intervention,
        mailbox_take_next_soft_intervention, mailbox_try_start_turn, mailbox_try_start_turn_kinded,
        make_shared_data_for_tests, placeholder_cleanup, queue_persistence_context,
    };
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{ActiveTurnKind, Intervention, InterventionMode};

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

    async fn yield_backstop_tasks() {
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
    }

    fn cleanup_retry_inflight_state(
        provider: &ProviderKind,
        channel_id: ChannelId,
        message_id: MessageId,
    ) -> inflight::InflightTurnState {
        inflight::InflightTurnState::new(
            provider.clone(),
            channel_id.get(),
            None,
            4_048_210,
            4_048_211,
            message_id.get(),
            "cleanup retry gate".to_string(),
            Some("cleanup-retry-session".to_string()),
            Some(format!("tmux-cleanup-retry-{}", channel_id.get())),
            Some(format!("/tmp/cleanup-retry-{}.jsonl", channel_id.get())),
            None,
            0,
        )
    }

    fn record_terminal_cleanup_outcome(
        shared: &SharedData,
        provider: ProviderKind,
        channel_id: ChannelId,
        message_id: MessageId,
        outcome: placeholder_cleanup::PlaceholderCleanupOutcome,
    ) {
        shared
            .ui
            .placeholder_cleanup
            .record(placeholder_cleanup::PlaceholderCleanupRecord {
                provider,
                channel_id,
                message_id,
                tmux_session_name: Some(format!("tmux-cleanup-retry-{}", channel_id.get())),
                operation: placeholder_cleanup::PlaceholderCleanupOperation::DeleteTerminal,
                outcome,
                source: "queue_io_test",
            });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn completion_event_empty_queue_does_not_arm_backstop() {
        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_048_200);

        spawn_turn_completion_idle_queue_listener(shared.clone(), provider);
        publish_turn_completion_event(shared.as_ref(), TurnCompletionEvent::new(channel_id));
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "completion-event drain path arms no backstop when the channel queue is empty"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn backstop_rearms_after_cleanup_retry_gate_then_next_fire_starts_queue() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmp = tempfile::tempdir().expect("temp runtime root");
        let _env =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", tmp.path());

        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_048_210);
        let cleanup_msg = MessageId::new(4_048_211);
        shared
            .mailbox(channel_id)
            .replace_queue(
                vec![user_intervention(4_048_212, "queued behind cleanup retry")],
                queue_persistence_context(&shared, &provider, channel_id),
            )
            .await;
        let inflight = cleanup_retry_inflight_state(&provider, channel_id, cleanup_msg);
        inflight::save_inflight_state(&inflight).expect("save inflight gate");
        record_terminal_cleanup_outcome(
            &shared,
            provider.clone(),
            channel_id,
            cleanup_msg,
            placeholder_cleanup::PlaceholderCleanupOutcome::failed("http 500"),
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(
            !idle_queue_snapshot_has_kickable_backlog(&shared, &provider, channel_id, &snapshot),
            "the failed terminal-cleanup retry record blocks the actual kickoff"
        );

        let kick_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook_calls = kick_calls.clone();
        let _hook = set_idle_queue_kick_hook_for_tests(std::sync::Arc::new(
            move |shared, provider, channel, _reason| {
                let hook_calls = hook_calls.clone();
                Box::pin(async move {
                    if channel != channel_id {
                        return None;
                    }
                    let call = hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let snapshot = mailbox_snapshot(&shared, channel).await;
                    if call == 0 {
                        assert!(
                            !idle_queue_snapshot_has_kickable_backlog(
                                &shared, &provider, channel, &snapshot,
                            ),
                            "the first fire sees the cleanup retry gate and cannot start"
                        );
                        return Some(IdleQueueKickoffChannelOutcome { started: false });
                    }

                    assert!(
                        idle_queue_snapshot_has_kickable_backlog(
                            &shared, &provider, channel, &snapshot,
                        ),
                        "the successor fire runs after the cleanup gate clears"
                    );
                    shared
                        .mailbox(channel)
                        .replace_queue(
                            Vec::new(),
                            queue_persistence_context(&shared, &provider, channel),
                        )
                        .await;
                    let started = mailbox_try_start_turn(
                        &shared,
                        channel,
                        std::sync::Arc::new(CancelToken::new()),
                        UserId::new(4_048_213),
                        MessageId::new(4_048_212),
                    )
                    .await;
                    Some(IdleQueueKickoffChannelOutcome { started })
                })
            },
        ));
        let before_warns = idle_queue_backstop_fires_for_tests();

        let armed = arm_event_backstop_after_no_start_if_queue_nonempty(
            &shared,
            &provider,
            channel_id,
            IdleQueueKickoffChannelOutcome { started: false },
            "cleanup-retry-gate-test",
        )
        .await;
        assert!(armed, "the event no-start path arms the first backstop");

        yield_backstop_tasks().await;
        tokio::time::advance(idle_queue_backstop_delay_for_tests()).await;
        yield_backstop_tasks().await;

        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the first backstop fire attempts exactly one kick"
        );
        assert!(
            shared
                .restart
                .deferred_hook_channels
                .contains_key(&channel_id),
            "release-before-rearm must leave a successor backstop registered"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "the successor backstop replaces the fired guard instead of coalescing away"
        );

        record_terminal_cleanup_outcome(
            &shared,
            provider.clone(),
            channel_id,
            cleanup_msg,
            placeholder_cleanup::PlaceholderCleanupOutcome::Succeeded,
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(
            idle_queue_snapshot_has_kickable_backlog(&shared, &provider, channel_id, &snapshot),
            "committing the cleanup record clears the transient retry gate without publishing a wake edge"
        );

        tokio::time::advance(idle_queue_backstop_delay_for_tests()).await;
        yield_backstop_tasks().await;

        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the successor backstop fires and kicks the channel"
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(
            snapshot.cancel_token.is_some(),
            "the successor kick starts the queued foreground work"
        );
        assert!(
            snapshot.intervention_queue.is_empty(),
            "the queued work is consumed by the successor kick"
        );
        assert!(
            !shared
                .restart
                .deferred_hook_channels
                .contains_key(&channel_id),
            "a successful successor kick does not arm another backstop"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "no backstop guard remains after the successor starts work"
        );
        assert!(
            idle_queue_backstop_fires_for_tests() >= before_warns + 2,
            "each backstop fire emits the slow-path warn"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn backstop_no_rearm_when_fire_observes_real_foreground_turn() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmp = tempfile::tempdir().expect("temp runtime root");
        let _env =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", tmp.path());

        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_048_220);
        shared
            .mailbox(channel_id)
            .replace_queue(
                vec![user_intervention(4_048_221, "queued behind real turn")],
                queue_persistence_context(&shared, &provider, channel_id),
            )
            .await;

        let kick_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook_calls = kick_calls.clone();
        let _hook = set_idle_queue_kick_hook_for_tests(std::sync::Arc::new(
            move |_shared, _provider, channel, _reason| {
                let hook_calls = hook_calls.clone();
                Box::pin(async move {
                    if channel != channel_id {
                        return None;
                    }
                    hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Some(IdleQueueKickoffChannelOutcome { started: false })
                })
            },
        ));

        assert!(
            arm_event_backstop_after_no_start_if_queue_nonempty(
                &shared,
                &provider,
                channel_id,
                IdleQueueKickoffChannelOutcome { started: false },
                "real-turn-no-rearm-test",
            )
            .await
        );

        yield_backstop_tasks().await;
        let live_token = Arc::new(CancelToken::new());
        assert!(
            mailbox_try_start_turn(
                &shared,
                channel_id,
                live_token.clone(),
                UserId::new(4_048_222),
                MessageId::new(4_048_222),
            )
            .await,
            "a real foreground turn becomes the future wake edge before the backstop fires"
        );

        let queue_before = format!(
            "{:?}",
            mailbox_snapshot(&shared, channel_id)
                .await
                .intervention_queue
        );
        let completed_before = cancel_backstop_test_support::completed_fires(channel_id);
        tokio::time::advance(idle_queue_backstop_delay_for_tests()).await;
        yield_backstop_tasks().await;

        assert!(cancel_backstop_test_support::completed_fires(channel_id) > completed_before);
        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a live foreground turn is evaluated before kickoff so guard-skip cannot re-arm this task"
        );
        assert!(
            !shared
                .restart
                .deferred_hook_channels
                .contains_key(&channel_id),
            "a real foreground active turn suppresses the successor backstop"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "no successor guard remains while a real foreground turn owns the wake edge"
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(
            snapshot
                .cancel_token
                .as_ref()
                .is_some_and(|token| Arc::ptr_eq(token, &live_token))
        );
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(format!("{:?}", snapshot.intervention_queue), queue_before);
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn race_loss_requeue_does_not_rekick_until_holding_turn_completes_4078() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmp = tempfile::tempdir().expect("temp runtime root");
        let _env =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", tmp.path());

        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_078_200);
        let holder_msg = MessageId::new(4_078_201);
        let queued_msg = MessageId::new(4_078_202);

        spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert!(
            mailbox_try_start_turn_kinded(
                &shared,
                channel_id,
                Arc::new(CancelToken::new()),
                UserId::new(4_078_201),
                holder_msg,
                ActiveTurnKind::Background,
            )
            .await,
            "seed the mailbox-holding background turn"
        );

        let kick_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook_calls = kick_calls.clone();
        let _hook = set_idle_queue_kick_hook_for_tests(Arc::new(
            move |shared, provider, channel, reason| {
                let hook_calls = hook_calls.clone();
                Box::pin(async move {
                    if channel != channel_id {
                        return None;
                    }
                    let call = hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let taken = shared
                        .mailbox(channel)
                        .take_next_soft(queue_persistence_context(&shared, &provider, channel))
                        .await;
                    let intervention = taken
                        .intervention
                        .expect("kick should dequeue the queued message");
                    assert_eq!(intervention.message_id, queued_msg);

                    if call == 0 {
                        assert_eq!(reason, "post_enqueue_idle_snapshot");
                        let started = mailbox_try_start_turn(
                            &shared,
                            channel,
                            Arc::new(CancelToken::new()),
                            intervention.author_id,
                            intervention.message_id,
                        )
                        .await;
                        assert!(
                            !started,
                            "the mailbox holder has not completed, so the dequeued turn loses the race"
                        );
                        let requeue = shared
                            .mailbox(channel)
                            .return_dequeued_head(
                                intervention,
                                queue_persistence_context(&shared, &provider, channel),
                                taken
                                    .dispatch_lease
                                    .expect("the taken head owns its return"),
                            )
                            .await;
                        assert!(requeue.enqueued, "race-loss owner returns the message");
                        schedule_race_loss_requeue_post_enqueue_idle_recheck(
                            shared.clone(),
                            provider.clone(),
                            channel,
                        );
                        return Some(IdleQueueKickoffChannelOutcome { started });
                    }

                    assert_eq!(reason, "turn_completion_event");
                    let started = mailbox_try_start_turn(
                        &shared,
                        channel,
                        Arc::new(CancelToken::new()),
                        intervention.author_id,
                        intervention.message_id,
                    )
                    .await;
                    assert!(
                        started,
                        "the completion-event kick must start the requeued message after the holder finishes"
                    );
                    Some(IdleQueueKickoffChannelOutcome { started })
                })
            },
        ));

        let enqueue = mailbox_enqueue_intervention(
            &shared,
            &provider,
            channel_id,
            user_intervention(queued_msg.get(), "queued behind background holder"),
        )
        .await;
        assert!(enqueue.enqueued);
        yield_backstop_tasks().await;
        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "fresh enqueue gets the initial post-enqueue kick"
        );

        tokio::time::advance(
            DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY + std::time::Duration::from_secs(1),
        )
        .await;
        yield_backstop_tasks().await;
        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "race-loss requeue must not schedule another immediate/deferred kick while the holder is live"
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(snapshot.cancel_token.is_some());
        assert_eq!(snapshot.active_user_message_id, Some(holder_msg));
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(snapshot.intervention_queue[0].message_id, queued_msg);

        let finish = mailbox_finish_turn(&shared, &provider, channel_id).await;
        assert!(
            finish.has_pending,
            "the holder completion observes the requeued message and publishes the wake edge"
        );
        yield_backstop_tasks().await;
        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "only the holder completion event produces the second kick"
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(snapshot.cancel_token.is_some());
        assert_eq!(snapshot.active_user_message_id, Some(queued_msg));
        assert!(
            snapshot.intervention_queue.is_empty(),
            "completion-event kick consumes the requeued message"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn race_loss_requeue_idle_recheck_kicks_after_missed_completion_4078() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmp = tempfile::tempdir().expect("temp runtime root");
        let _env =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", tmp.path());

        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_078_300);
        let holder_msg = MessageId::new(4_078_301);
        let queued_msg = MessageId::new(4_078_302);

        spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert!(
            mailbox_try_start_turn(
                &shared,
                channel_id,
                Arc::new(CancelToken::new()),
                UserId::new(4_078_301),
                holder_msg,
            )
            .await,
            "seed the mailbox holder before the missed-completion window"
        );

        let finish = mailbox_finish_turn(&shared, &provider, channel_id).await;
        assert!(
            !finish.has_pending,
            "holder completion must see the queue empty before the race-loss requeue lands"
        );
        yield_backstop_tasks().await;
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "empty completion-event drain must arm no backstop before the requeue"
        );

        let kick_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook_calls = kick_calls.clone();
        let _hook = set_idle_queue_kick_hook_for_tests(Arc::new(
            move |shared, provider, channel, reason| {
                let hook_calls = hook_calls.clone();
                Box::pin(async move {
                    if channel != channel_id {
                        return None;
                    }
                    hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(reason, "race_loss_requeue_idle_recheck");
                    let taken = shared
                        .mailbox(channel)
                        .take_next_soft(queue_persistence_context(&shared, &provider, channel))
                        .await;
                    let intervention = taken
                        .intervention
                        .expect("idle recheck kick should dequeue the missed race-loss requeue");
                    assert_eq!(intervention.message_id, queued_msg);
                    let started = mailbox_try_start_turn(
                        &shared,
                        channel,
                        Arc::new(CancelToken::new()),
                        intervention.author_id,
                        intervention.message_id,
                    )
                    .await;
                    assert!(
                        started,
                        "the channel is already idle, so the recheck kick must start the queued message"
                    );
                    Some(IdleQueueKickoffChannelOutcome { started })
                })
            },
        ));

        let requeue = with_post_enqueue_idle_queue_kick_suppressed(mailbox_enqueue_intervention(
            &shared,
            &provider,
            channel_id,
            user_intervention(queued_msg.get(), "missed completion race-loss requeue"),
        ))
        .await;
        assert!(requeue.enqueued, "race-loss requeue lands durably");
        let _ = mailbox_abandon_pending_dispatch(&shared, &provider, channel_id, queued_msg).await;
        schedule_race_loss_requeue_post_enqueue_idle_recheck(
            shared.clone(),
            provider.clone(),
            channel_id,
        );
        yield_backstop_tasks().await;

        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the post-enqueue idle recheck schedules exactly one missed-completion kick"
        );
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert!(snapshot.cancel_token.is_some());
        assert_eq!(snapshot.active_user_message_id, Some(queued_msg));
        assert!(
            snapshot.intervention_queue.is_empty(),
            "the recheck kick consumes and starts the requeued message"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "a successful recheck kick must not leave a slow backstop armed"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn lagged_completion_receiver_warns_and_full_reconciles() {
        let before = idle_queue_backstop_fires_for_tests();
        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        spawn_turn_completion_idle_queue_listener(shared.clone(), provider);

        for offset in 0..=TURN_COMPLETION_EVENT_BUS_CAPACITY {
            publish_turn_completion_event(
                shared.as_ref(),
                TurnCompletionEvent::new(ChannelId::new(4_048_300 + offset as u64)),
            );
        }
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert!(
            idle_queue_backstop_fires_for_tests() > before,
            "lagged broadcast receive must emit the warn target before full snapshot reconcile"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn normal_event_path_drains_before_backstop_records_zero_fires() {
        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_024_292);
        shared
            .mailbox(channel_id)
            .replace_queue(
                vec![user_intervention(4_024_293, "event drains")],
                queue_persistence_context(&shared, &provider, channel_id),
            )
            .await;

        schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider.clone(),
            channel_id,
            "normal-event-test",
        );
        tokio::task::yield_now().await;
        shared
            .mailbox(channel_id)
            .replace_queue(
                Vec::new(),
                queue_persistence_context(&shared, &provider, channel_id),
            )
            .await;

        tokio::time::advance(idle_queue_backstop_delay_for_tests()).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert!(
            !shared
                .restart
                .deferred_hook_channels
                .contains_key(&channel_id),
            "normal completion-event drain should leave no channel backstop guard after the delay"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "normal completion-event drain should leave no live backstop task"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn capped_retry_is_parked_while_unrelated_backlog_progresses_and_backstop_disarms_4893() {
        // The retry store re-reads AGENTDESK_ROOT_DIR on every call, so the env lock spans the body.
        let temp = tempfile::tempdir().expect("temp runtime root");
        let _root = crate::config::set_agentdesk_root_for_test(temp.path());
        let shared = make_shared_data_for_tests();

        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(4_893_310);
        let capped_id = MessageId::new(4_893_311);
        let eligible_id = MessageId::new(4_893_312);
        let notice_id = MessageId::new(4_893_313);
        busy_followup_retry_store::bind_notice_if_absent(
            &provider,
            channel_id.get(),
            capped_id.get(),
            notice_id.get(),
        )
        .expect("bind capped retry");
        for _ in 0..busy_followup_retry_store::MAX_BUSY_RETRY_COUNT {
            busy_followup_retry_store::record_busy_retry(
                &provider,
                channel_id.get(),
                capped_id.get(),
                notice_id.get(),
            )
            .expect("record capped retry");
        }
        shared
            .mailbox(channel_id)
            .replace_queue(
                vec![
                    user_intervention(capped_id.get(), "capped A"),
                    user_intervention(eligible_id.get(), "unrelated B"),
                ],
                queue_persistence_context(&shared, &provider, channel_id),
            )
            .await;

        let kick_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dispatched = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hook_calls = kick_calls.clone();
        let hook_dispatched = dispatched.clone();
        let _hook = set_idle_queue_kick_hook_for_tests(Arc::new(
            move |shared, provider, channel, _reason| {
                let hook_calls = hook_calls.clone();
                let hook_dispatched = hook_dispatched.clone();
                Box::pin(async move {
                    if channel != channel_id {
                        return None;
                    }
                    hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let taken =
                        mailbox_take_next_automatic_intervention(&shared, &provider, channel).await;
                    if let Some(intervention) = taken.intervention.as_ref() {
                        hook_dispatched
                            .lock()
                            .expect("dispatch observations")
                            .push(intervention.message_id);
                        mailbox_abandon_unclaimed_dispatch_after_success(
                            &shared,
                            &provider,
                            channel,
                            intervention.message_id,
                            taken
                                .dispatch_lease
                                .as_ref()
                                .expect("automatic dequeue lease")
                                .clone(),
                        )
                        .await;
                    }
                    Some(IdleQueueKickoffChannelOutcome {
                        started: taken.intervention.is_some(),
                    })
                })
            },
        ));

        assert!(
            arm_slow_idle_queue_backstop_if_queue_nonempty(
                &shared,
                &provider,
                channel_id,
                "prearmed-before-terminal-disposition",
            )
            .await,
            "mailbox release can pre-arm the slow backstop before cap settlement"
        );
        let direct = mailbox_take_next_automatic_intervention(&shared, &provider, channel_id).await;
        assert_eq!(
            direct.intervention.as_ref().map(|item| item.message_id),
            Some(eligible_id),
            "stale epilogue progression must skip capped A and select unrelated B"
        );
        mailbox_abandon_unclaimed_dispatch_after_success(
            &shared,
            &provider,
            channel_id,
            eligible_id,
            direct
                .dispatch_lease
                .as_ref()
                .expect("direct automatic dequeue lease")
                .clone(),
        )
        .await;

        tokio::time::advance(idle_queue_backstop_delay_for_tests()).await;
        yield_backstop_tasks().await;
        let snapshot = mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(
            snapshot
                .intervention_queue
                .iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>(),
            vec![capped_id],
            "capped A remains available for explicit operator recovery"
        );
        assert_eq!(
            kick_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the prearmed backstop must become a cap-aware no-op"
        );
        assert!(
            dispatched.lock().expect("dispatch observations").is_empty(),
            "the prearmed backstop must never redispatch capped A"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the capped-only queue must not rearm the backstop"
        );

        let manual = mailbox_take_next_soft_intervention(&shared, &provider, channel_id).await;
        assert_eq!(
            manual.intervention.as_ref().map(|item| item.message_id),
            Some(capped_id),
            "explicit/manual dequeue retains recovery authority"
        );
    }
}
