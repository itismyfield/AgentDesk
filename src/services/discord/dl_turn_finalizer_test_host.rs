#[path = "queue_io/decision_drain_tests.rs"]
mod decision_drain_tests;

#[cfg(test)]
mod idle_queue_backlog_tests {
    // Idle queue kicks and backstops that read the queued head.

    use std::sync::Arc;
    use std::time::Instant;

    use serenity::model::id::{ChannelId, MessageId, UserId};

    use crate::config::TestEnvVarGuard;
    use crate::services::discord::queue_io::DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY;
    use crate::services::discord::queue_io::{
        cancel_backstop_test_support, schedule_deferred_idle_queue_kickoff_immediate,
        schedule_race_loss_requeue_post_enqueue_idle_recheck, set_idle_queue_kick_hook_for_tests,
        spawn_turn_completion_idle_queue_listener, with_post_enqueue_idle_queue_kick_suppressed,
    };
    use crate::services::discord::turn_completion_events::{
        TURN_COMPLETION_EVENT_BUS_CAPACITY, TurnCompletionEvent, publish_turn_completion_event,
    };
    use crate::services::discord::{
        IdleQueueKickoffChannelOutcome, busy_followup_retry_store,
        mailbox_abandon_unclaimed_dispatch_after_success, mailbox_enqueue_intervention,
        mailbox_finish_turn, mailbox_snapshot, mailbox_take_next_automatic_intervention,
        mailbox_take_next_soft_intervention, mailbox_try_start_turn, mailbox_try_start_turn_kinded,
        make_shared_data_for_tests, queue_persistence_context,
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
        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let observed = ChannelId::new(4_048_299);
        shared.mailbox(observed);
        spawn_turn_completion_idle_queue_listener(shared.clone(), provider);

        for offset in 0..=TURN_COMPLETION_EVENT_BUS_CAPACITY {
            publish_turn_completion_event(
                shared.as_ref(),
                TurnCompletionEvent::new(ChannelId::new(4_048_300 + offset as u64)),
            );
        }
        crate::test_support::wait::poll_within(
            async || {
                (cancel_backstop_test_support::listener_completed_reconciles(observed) >= 2)
                    .then_some(())
                    .ok_or_else(|| "startup or lagged receive did not reconcile".into())
            },
            std::time::Duration::from_secs(1),
            "completion lag",
        )
        .await
        .unwrap();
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

        yield_backstop_tasks().await;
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

        yield_backstop_tasks().await;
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
        assert_eq!(kick_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            dispatched.lock().expect("dispatch observations").is_empty(),
            "the released reservation must not redispatch capped A"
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
