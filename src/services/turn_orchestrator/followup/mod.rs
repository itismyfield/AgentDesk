use super::*;

fn should_publish_queue_marker(outcome: &crate::services::discord::MailboxEnqueueOutcome) -> bool {
    !matches!(
        outcome.refusal_reason,
        Some(
            crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued
                | crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdPendingOrActive
        )
    )
}

fn retry_present_or_accepted(outcome: &crate::services::discord::MailboxEnqueueOutcome) -> bool {
    outcome.enqueued
        || matches!(
            outcome.refusal_reason,
            Some(
                crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued
                    | crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdPendingOrActive
                    | crate::services::turn_orchestrator::EnqueueRefusalReason::LastItemDedup
            )
        )
}

#[derive(Clone, Copy)]
pub struct FollowupRequeueOutcome {
    pub requeued: bool,
    pub retry_capped: bool,
    pub(super) notice_message_id: Option<MessageId>,
    pub preparation_held: bool,
}

pub(super) struct TerminalProjectionSettled {
    _private: (),
}

impl TerminalProjectionSettled {
    pub(super) async fn after<F, T>(projection: F) -> (Self, T)
    where
        F: std::future::Future<Output = T>,
    {
        let output = projection.await;
        (Self { _private: () }, output)
    }

    pub(super) fn release_completion_admission(
        self,
        completion_guard: &crate::services::discord::turn_bridge::guards::CompletionGuard,
        outcome: Option<FollowupRequeueOutcome>,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel_id: ChannelId,
        reason: &'static str,
    ) -> bool {
        let queue_eligible = outcome.is_none_or(|outcome| {
            outcome.requeued && !outcome.retry_capped && !outcome.preparation_held
        });
        completion_guard.note_terminal_projection_settled(true);
        completion_guard.note_terminal_disposition_settled(queue_eligible);
        schedule_retry_if_eligible(outcome, shared, provider, channel_id, reason)
    }
}

fn schedule_retry_if_eligible(
    outcome: Option<FollowupRequeueOutcome>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) -> bool {
    let Some(outcome) = outcome else {
        return false;
    };
    if !outcome.requeued || outcome.retry_capped || outcome.preparation_held {
        return false;
    }
    super::schedule_deferred_idle_queue_kickoff(
        shared.clone(),
        provider.clone(),
        channel_id,
        reason,
    );
    true
}

#[derive(Clone, Copy)]
pub struct BusyAttempt<'a> {
    pub turn_id: &'a str,
    pub cost: std::time::Duration,
}

pub async fn requeue_if_needed(
    outcome: &mut Option<FollowupRequeueOutcome>,
    flags: (bool, bool),
    context: (&Arc<SharedData>, &ProviderKind, ChannelId),
    inflight_state: &InflightTurnState,
    dispatch_id: Option<&str>,
    adk_session_key: Option<&str>,
    attempt: BusyAttempt<'_>,
) {
    let (requeue_candidate, already_pending) = flags;
    let (shared_owned, provider, channel_id) = context;
    if !requeue_candidate
        || already_pending
        || inflight_state
            .managed_submission
            .as_ref()
            .is_some_and(|record| !record.is_waiting())
        || inflight_state
            .managed_submission_capability()
            .is_some_and(|cap| cap.idle_stash_entered())
    {
        return;
    }
    *outcome = Some(
        requeue_claude_tui_followup_pre_submit_timeout(
            shared_owned,
            provider,
            channel_id,
            inflight_state,
            dispatch_id,
            adk_session_key,
            attempt,
        )
        .await,
    );
}

mod attempt;
pub(in crate::services::discord) mod preparation_notice;
pub use attempt::requeue_claude_tui_followup_pre_submit_timeout;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TestRuntimeRootGuard;
    use crate::services::discord::queue_dispatch::busy_followup_retry::requeue_inflight_for_followup_retry;

    fn attempt(turn_id: &str) -> BusyAttempt<'_> {
        BusyAttempt {
            turn_id,
            cost: std::time::Duration::ZERO,
        }
    }

    fn scoped_runtime_root() -> TestRuntimeRootGuard {
        TestRuntimeRootGuard::new()
    }

    fn inflight(channel_id: ChannelId, message_id: MessageId) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Claude,
            channel_id.get(),
            Some("adk-cc".to_string()),
            42,
            message_id.get(),
            message_id.get() + 1,
            "queued follow-up".to_string(),
            Some("session-4248".to_string()),
            Some("AgentDesk-claude-4248".to_string()),
            Some("/tmp/agentdesk-4248.jsonl".to_string()),
            None,
            0,
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_anchorless_busy_requeue_charges_a_cardless_budget_and_requeues() {
        use super::super::busy_followup_retry_store as retries;
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_007_507_001);
        let message_id = MessageId::new(100_000_007_507_002);
        let mut state = inflight(channel_id, message_id);
        state.current_msg_id = 0;
        let mut capped = Vec::new();
        for attempt_index in 1..=retries::MAX_BUSY_RETRY_COUNT {
            let outcome = requeue_claude_tui_followup_pre_submit_timeout(
                &shared,
                &provider,
                channel_id,
                &state,
                None,
                None,
                attempt("turn-anchorless"),
            )
            .await;
            assert!(outcome.requeued, "attempt {attempt_index} requeued");
            assert_eq!(outcome.notice_message_id, None);
            capped.push(outcome.retry_capped);
            let budget = retries::load(&provider, channel_id.get(), message_id.get())
                .expect("the budget reloads");
            assert_eq!(
                budget.busy_retry_count, attempt_index,
                "charged once per attempt"
            );
            assert!(
                !budget.notice_bound && budget.notice_message_id == 0,
                "no card bound"
            );
        }
        assert_eq!(
            capped.last(),
            Some(&true),
            "the cap still applies: {capped:?}"
        );
        assert!(capped[..capped.len() - 1].iter().all(|capped| !capped));
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        assert!(
            snapshot
                .intervention_queue
                .iter()
                .any(|item| item.message_id == message_id),
            "the input stays queued"
        );
    }

    #[test]
    fn already_queued_refusal_preserves_existing_merged_marker() {
        let outcome = crate::services::discord::MailboxEnqueueOutcome {
            refusal_reason: Some(
                crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued,
            ),
            ..Default::default()
        };

        assert!(
            !should_publish_queue_marker(&outcome),
            "duplicate refusal must not rewrite the live queue entry's merged/standalone marker"
        );
        assert!(
            retry_present_or_accepted(&outcome),
            "existing queue entry makes the retry safe to report"
        );
    }

    #[test]
    fn persistence_failure_is_not_reported_as_requeued() {
        let outcome = crate::services::discord::MailboxEnqueueOutcome {
            persistence_error: Some("pending queue write failed".to_string()),
            ..Default::default()
        };

        assert!(
            !retry_present_or_accepted(&outcome),
            "a failed queue write must preserve inflight rather than report requeue success"
        );
    }

    async fn pre_submit_queue_reaction(
        channel: ChannelId,
        message: MessageId,
        turn_id: &str,
        fail_delivery: bool,
    ) -> Arc<SharedData> {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        if fail_delivery {
            use crate::services::discord::turn_view_reconciler::{
                TurnViewDelivery, TurnViewReconciler,
            };
            Arc::get_mut(&mut shared)
                .expect("fresh shared data")
                .turn_view_reconciler =
                TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::Failed]);
        }
        shared
            .http
            .cached_bot_token
            .set("Bot test-token".to_string())
            .expect("test bot token");
        assert!(
            requeue_claude_tui_followup_pre_submit_timeout(
                &shared,
                &ProviderKind::Claude,
                channel,
                &inflight(channel, message),
                None,
                None,
                attempt(turn_id),
            )
            .await
            .requeued
        );
        shared
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pre_submit_retry_reaction_failure_emits_exactly_one_referenced_fallback() {
        let root = TestRuntimeRootGuard::new();
        assert!(
            crate::services::discord::outbound::reaction_control::take_test_reply_deliveries()
                .is_empty()
        );
        pre_submit_queue_reaction(
            ChannelId::new(100_000_004_248_003),
            MessageId::new(100_000_004_248_004),
            "turn-4248-reaction-failure",
            true,
        )
        .await;
        assert_eq!(
            crate::services::discord::outbound::reaction_control::take_test_reply_deliveries(),
            vec![crate::services::discord::outbound::reaction_control::ReactionControlReplyReason::QueueReactionFailed],
            "failed follow-up requeue reaction must emit exactly one referenced fallback"
        );
        drop(root);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn uncapped_retry_arms_only_after_terminal_projection_settles_4888() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_004_888_101);
        let message_id = MessageId::new(100_000_004_888_102);
        let inflight = inflight(channel_id, message_id);

        let outcome = requeue_claude_tui_followup_pre_submit_timeout(
            &shared,
            &provider,
            channel_id,
            &inflight,
            None,
            None,
            attempt("turn-4888-delivery-order"),
        )
        .await;
        assert!(outcome.requeued);
        assert!(!outcome.retry_capped);
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "requeue alone must not expose the successor before terminal projection settles"
        );
        let mut completion_events =
            super::super::turn_completion_events::subscribe_turn_completion_events(&shared);
        super::super::turn_completion_events::publish_turn_completion_event(
            &shared,
            super::super::turn_completion_events::TurnCompletionEvent::mailbox_released(
                channel_id,
                Some(message_id.get()),
            ),
        );
        assert!(
            !completion_events
                .try_recv()
                .expect("mailbox release event")
                .queue_is_eligible(),
            "mailbox release must not make the successor queue-eligible"
        );
        let (delivery_tx, delivery_rx) = tokio::sync::oneshot::channel::<()>();
        let boundary = TerminalProjectionSettled::after(async move {
            let _ = delivery_rx.await;
        });
        tokio::pin!(boundary);
        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(
            matches!(
                std::future::Future::poll(boundary.as_mut(), &mut cx),
                std::task::Poll::Pending
            ),
            "the settled token must remain unavailable while the final projection is pending"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "neither direct nor listener kickoff may run before the edit completes"
        );
        delivery_tx.send(()).expect("release final edit");
        let (boundary, ()) = boundary.await;
        let completion_guard =
            crate::services::discord::turn_bridge::guards::CompletionGuard::for_completion_test(
                shared.clone(),
                channel_id,
                message_id.get(),
            );
        assert!(boundary.release_completion_admission(
            &completion_guard,
            Some(outcome),
            &shared,
            &provider,
            channel_id,
            "test_busy_retry_after_completion_postlude_projection",
        ));
        assert!(
            completion_events.try_recv().is_err(),
            "retry scheduling must not fabricate queue admission"
        );
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "the delivery completion edge arms exactly one successor kickoff"
        );
        assert!(
            shared
                .restart
                .deferred_hook_channels
                .contains_key(&channel_id)
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn non_watcher_strict_plan_waits_for_capped_retry_veto_after_projection_4893() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_004_893_001);
        let message_id = MessageId::new(100_000_004_893_002);
        let key = super::super::turn_finalizer::TurnKey::new(
            channel_id,
            message_id.get(),
            shared.restart.current_generation,
        );
        let token = Arc::new(crate::services::provider::CancelToken::new());
        shared
            .mailbox(channel_id)
            .restore_active_turn(token, serenity::model::id::UserId::new(7), message_id)
            .await;
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::Relaxed);
        shared
            .turn_finalizer
            .register_start_with_completion_admission(
                key,
                provider.clone(),
                super::super::inflight::RelayOwnerKind::None,
                super::super::turn_finalizer::CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
                &shared,
            );
        let mut completion_events =
            super::super::turn_completion_events::subscribe_turn_completion_events(&shared);

        let finalized = shared
            .turn_finalizer
            .submit_terminal(
                key,
                provider.clone(),
                super::super::turn_finalizer::TerminalEvent::Complete,
                super::super::turn_finalizer::FinalizeContext::bridge(),
                shared.clone(),
            )
            .await;
        assert!(matches!(
            finalized,
            super::super::turn_finalizer::FinalizeOutcome::Finalized { .. }
        ));
        let mailbox_release = completion_events
            .try_recv()
            .expect("mailbox release must remain a non-eligible edge for a strict plan");
        assert!(!mailbox_release.queue_is_eligible());
        assert!(completion_events.try_recv().is_err());

        let (projection_tx, projection_rx) = tokio::sync::oneshot::channel::<()>();
        let boundary = TerminalProjectionSettled::after(async move {
            projection_rx.await.expect("release projection boundary");
        });
        tokio::pin!(boundary);
        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(matches!(
            std::future::Future::poll(boundary.as_mut(), &mut cx),
            std::task::Poll::Pending
        ));
        assert!(completion_events.try_recv().is_err());

        projection_tx.send(()).expect("settle terminal projection");
        let (boundary, ()) = boundary.await;
        let completion_guard =
            crate::services::discord::turn_bridge::guards::CompletionGuard::for_completion_test(
                shared.clone(),
                channel_id,
                message_id.get(),
            );
        let capped = FollowupRequeueOutcome {
            preparation_held: false,
            requeued: true,
            retry_capped: true,
            notice_message_id: Some(message_id),
        };
        assert!(
            !boundary.release_completion_admission(
                &completion_guard,
                Some(capped),
                &shared,
                &provider,
                channel_id,
                "test_non_watcher_strict_plan_capped_retry",
            ),
            "the capped disposition must veto retry scheduling"
        );
        tokio::task::yield_now().await;
        assert!(
            completion_events.try_recv().is_err(),
            "projection must settle before the capped disposition, and its false verdict must permanently veto QueueEligible"
        );
        completion_guard.note_terminal_disposition_settled(true);
        tokio::task::yield_now().await;
        assert!(
            completion_events.try_recv().is_err(),
            "a duplicate allow verdict must not upgrade the first capped-retry veto"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retry_cap_preserves_entry_and_stops_auto_kickoff_4888() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_004_888_001);
        let message_id = MessageId::new(100_000_004_888_002);
        let inflight = inflight(channel_id, message_id);

        super::super::busy_followup_retry_store::bind_notice_if_absent(
            &provider,
            channel_id.get(),
            message_id.get(),
            inflight.current_msg_id,
        )
        .expect("bind busy notice");
        for _ in 1..super::super::busy_followup_retry_store::MAX_BUSY_RETRY_COUNT {
            let decision = super::super::busy_followup_retry_store::record_busy_retry(
                &provider,
                channel_id.get(),
                message_id.get(),
                inflight.current_msg_id,
            )
            .expect("seed retry budget");
            assert!(!decision.capped);
        }

        let outcome = requeue_claude_tui_followup_pre_submit_timeout(
            &shared,
            &provider,
            channel_id,
            &inflight,
            None,
            None,
            attempt("turn-4888-cap"),
        )
        .await;
        assert!(outcome.requeued);
        assert!(outcome.retry_capped);
        let (boundary, ()) = TerminalProjectionSettled::after(async {}).await;
        let completion_guard =
            crate::services::discord::turn_bridge::guards::CompletionGuard::for_completion_test(
                shared.clone(),
                channel_id,
                message_id.get(),
            );
        assert!(
            !boundary.release_completion_admission(
                &completion_guard,
                Some(outcome),
                &shared,
                &provider,
                channel_id,
                "test_capped_busy_retry_after_terminal_projection",
            ),
            "a capped retry must not arm a successor after terminal delivery"
        );
        assert_eq!(
            outcome.notice_message_id,
            Some(MessageId::new(inflight.current_msg_id))
        );
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(snapshot.intervention_queue[0].message_id, message_id);
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the cap-reaching call itself must not schedule an automatic kickoff"
        );
        assert!(
            !shared
                .restart
                .deferred_hook_channels
                .contains_key(&channel_id),
            "the cap-reaching call itself must not register a deferred kickoff task"
        );
        let retry = super::super::busy_followup_retry_store::load(
            &provider,
            channel_id.get(),
            message_id.get(),
        )
        .expect("retry state");
        assert_eq!(
            retry.busy_retry_count,
            super::super::busy_followup_retry_store::MAX_BUSY_RETRY_COUNT
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_requeue_charges_its_attempt_cost_and_nothing_for_the_wait() {
        use crate::services::discord::busy_followup_retry_store as retries;
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_006_897_201);
        let (waited, slow) = (
            MessageId::new(100_000_006_897_202),
            MessageId::new(100_000_006_897_203),
        );
        let t0 = 1_800_000_000_000;
        let mut capped = Vec::new();
        for (id, secs, now) in [
            (waited, 45, t0),
            (waited, 45, t0 + 6 * 60_000),
            (slow, 80, t0),
            (slow, 80, t0),
            (slow, 80, t0),
            (slow, 80, t0),
        ] {
            retries::set_clock_for_tests(Some(now));
            let cost = std::time::Duration::from_secs(secs);
            let attempt = BusyAttempt {
                turn_id: "turn-6897",
                cost,
            };
            let state = inflight(channel_id, id);
            let outcome = requeue_claude_tui_followup_pre_submit_timeout(
                &shared, &provider, channel_id, &state, None, None, attempt,
            )
            .await;
            assert!(outcome.requeued);
            capped.push(outcome.retry_capped);
        }
        retries::set_clock_for_tests(None);
        assert_eq!(capped, [false, false, false, false, false, true]);
        let after_wait = retries::load(&provider, channel_id.get(), waited.get()).unwrap();
        assert_eq!(
            (after_wait.busy_retry_count, after_wait.active_retry_ms),
            (2, 90_000)
        );
        let spent = retries::load(&provider, channel_id.get(), slow.get()).unwrap();
        assert_eq!(spent.active_retry_ms, 320_000);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_unrecorded_failure_keeps_the_inflight_turn_instead_of_requeueing() {
        use crate::services::discord::busy_followup_retry_store as retries;
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(100_000_006_897_301);
        let (unsaved, unreadable) = (100_000_006_897_302, 100_000_006_897_303);
        let root = crate::services::discord::runtime_store::discord_busy_followup_retries_root();
        let dir = root.unwrap().join(format!("claude/{}", channel_id.get()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{unreadable}.json")), "{").unwrap();
        for (id, fail_saves) in [(unsaved, true), (unreadable, false)] {
            retries::fail_saves_for_tests(fail_saves);
            let state = inflight(channel_id, MessageId::new(id));
            let outcome = requeue_claude_tui_followup_pre_submit_timeout(
                &shared,
                &provider,
                channel_id,
                &state,
                None,
                None,
                attempt("turn-6897-unrecorded"),
            )
            .await;
            retries::fail_saves_for_tests(false);
            assert!(!outcome.requeued && !outcome.retry_capped, "{id}");
            let reason = "test_unrecorded_busy_retry";
            let kicked =
                schedule_retry_if_eligible(Some(outcome), &shared, &provider, channel_id, reason);
            assert!(!kicked, "{id}");
        }
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        assert!(snapshot.intervention_queue.is_empty());
        assert_eq!(
            std::fs::read(dir.join(format!("{unreadable}.json"))).unwrap(),
            b"{"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pre_submit_retry_adds_queue_reaction_immediately_through_reconciler() {
        let _root = scoped_runtime_root();
        let channel_id = ChannelId::new(100_000_004_248_001);
        let message_id = MessageId::new(100_000_004_248_002);
        let shared = pre_submit_queue_reaction(channel_id, message_id, "turn-4248", false).await;

        let ops = shared.turn_view_reconciler.ops();
        assert!(
            !ops.iter()
                .any(|op| { op.target.message_id == message_id && op.add && op.emoji == '⏳' }),
            "queued retry must publish only its queue-kind marker"
        );
        assert!(ops.iter().any(|op| {
            op.target.message_id == message_id
                && op.add
                && op.emoji
                    == crate::services::discord::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
        }));
        assert!(
            ops.iter().all(|op| op.identity == "intake"),
            "retry queue reaction must retain one reconciler-owned intake identity"
        );
        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        assert!(snapshot.intervention_queue.iter().any(|intervention| {
            intervention.message_id == message_id
                || intervention.source_message_ids.contains(&message_id)
        }));
    }
}
