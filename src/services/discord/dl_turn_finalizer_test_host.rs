#[path = "queue_io/decision_drain_tests.rs"]
mod decision_drain_tests;

#[cfg(test)]
mod idle_queue_backlog_tests {
    use crate::services::discord::make_shared_data_for_tests;
    use crate::services::discord::queue_io::schedule_deferred_idle_queue_kickoff_immediate;
    use crate::services::discord::queue_io::{
        cancel_backstop_test_support, spawn_turn_completion_idle_queue_listener,
    };
    use crate::services::discord::turn_completion_events::{
        TURN_COMPLETION_EVENT_BUS_CAPACITY, TurnCompletionEvent, publish_turn_completion_event,
    };
    use crate::services::discord::{mailbox_finish_turn, mailbox_try_start_turn};
    use crate::services::provider::CancelToken;
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{PendingQueueItem, v2_queue};
    use serenity::model::id::ChannelId;
    use serenity::model::id::{MessageId, UserId};
    use std::sync::Arc;
    use std::time::Duration;

    fn shared_with_wake() -> Arc<crate::services::discord::SharedData> {
        let mut shared = make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake = |_, channel| {
            cancel_backstop_test_support::record_owner_wake(channel);
            assert!(cancel_backstop_test_support::run_owner_wake_for_tests(
                channel
            ));
        };
        shared
    }

    async fn backlog(shared: &crate::services::discord::SharedData, channel: ChannelId, id: u64) {
        let handle = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(&ProviderKind::Claude);
        let (path, namespace) = v2_queue(&persistence, channel).unwrap();
        handle.v2_adopt(path, namespace).await.unwrap();
        let item: PendingQueueItem = serde_json::from_value(serde_json::json!({
            "author_id":7,"message_id":id,"source_message_ids":[id],"channel_id":channel.get(),
            "queued_generation":5,"text":"queued before completion"
        }))
        .unwrap();
        handle
            .v2_admit_ticket(item, format!("t-{id}"))
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn completion_event_empty_queue_does_not_arm_backstop() {
        let shared = make_shared_data_for_tests();
        let channel = ChannelId::new(4_048_200);
        spawn_turn_completion_idle_queue_listener(shared.clone(), ProviderKind::Claude);
        publish_turn_completion_event(shared.as_ref(), TurnCompletionEvent::new(channel));
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn race_loss_requeue_does_not_rekick_until_holding_turn_completes_4078() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = shared_with_wake();
        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(4_078_200);
        assert!(
            mailbox_try_start_turn(
                &shared,
                channel,
                Arc::new(CancelToken::new()),
                UserId::new(7),
                MessageId::new(4_078_201)
            )
            .await
        );
        backlog(&shared, channel, 4_078_202).await;
        let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
        let wakes = Arc::new(tokio::sync::Notify::new());
        let signal = wakes.clone();
        let saved = cancel_backstop_test_support::set_owner_wake_for_tests(
            channel,
            Some(Arc::new(move || signal.notify_one())),
        );
        let baseline = cancel_backstop_test_support::owner_wakes(channel);
        spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
        completion.listener_ready(Duration::from_secs(5)).await;
        let handle = shared.mailbox(channel);
        let front = handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let front = owner.front().ok_or("no front")?;
                assert!(owner.grant_front(&front)?);
                owner
                    .claim_turn(front.1.message_id, &front)
                    .ok_or("front claim lost".into())
            })
            .await
            .unwrap();
        let ctx = shared.queue_persistence_context(&provider);
        assert!(
            !handle
                .try_start_owner_front(
                    (Arc::new(CancelToken::new()), UserId::new(7)),
                    front.clone(),
                    ctx.clone()
                )
                .await
                .started
        );
        assert_eq!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items[0].message_id))
                .await
                .unwrap(),
            4_078_202
        );
        handle
            .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
            .await
            .unwrap();
        assert_eq!(cancel_backstop_test_support::owner_wakes(channel), baseline);
        let finished = mailbox_finish_turn(&shared, &provider, channel).await;
        assert!(finished.has_pending);
        #[cfg(unix)]
        tokio::time::timeout(Duration::from_secs(5), wakes.notified())
            .await
            .unwrap();
        completion.processed(1, Duration::from_secs(5)).await;
        assert_eq!(
            cancel_backstop_test_support::owner_wakes(channel),
            baseline + usize::from(cfg!(unix))
        );
        cancel_backstop_test_support::set_owner_wake_for_tests(channel, saved);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn race_loss_requeue_idle_recheck_kicks_after_missed_completion_4078() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = shared_with_wake();
        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(4_078_300);
        shared.mailbox(channel);
        let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
        spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
        completion.listener_ready(Duration::from_secs(5)).await;
        publish_turn_completion_event(shared.as_ref(), TurnCompletionEvent::new(channel));
        completion.processed(1, Duration::from_secs(5)).await;
        backlog(&shared, channel, 4_078_302).await;
        let wakes = Arc::new(tokio::sync::Notify::new());
        let signal = wakes.clone();
        let saved = cancel_backstop_test_support::set_owner_wake_for_tests(
            channel,
            Some(Arc::new(move || signal.notify_one())),
        );
        let baseline = cancel_backstop_test_support::owner_wakes(channel);
        schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider,
            channel,
            "late_owner",
        );
        #[cfg(unix)]
        tokio::time::timeout(Duration::from_secs(5), wakes.notified())
            .await
            .unwrap();
        completion.processed(1, Duration::from_secs(5)).await;
        assert_eq!(
            cancel_backstop_test_support::owner_wakes(channel),
            baseline + usize::from(cfg!(unix))
        );
        assert_eq!(
            shared
                .mailbox(channel)
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items[0].message_id))
                .await
                .unwrap(),
            4_078_302
        );
        cancel_backstop_test_support::set_owner_wake_for_tests(channel, saved);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn lagged_completion_receiver_warns_and_full_reconciles() {
        let shared = make_shared_data_for_tests();
        let observed = ChannelId::new(4_048_299);
        shared.mailbox(observed);
        spawn_turn_completion_idle_queue_listener(shared.clone(), ProviderKind::Claude);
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
            Duration::from_secs(1),
            "completion lag",
        )
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn normal_event_path_drains_before_backstop_records_zero_fires() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(4_024_292);
        backlog(&shared, channel, 4_024_293).await;
        let handle = shared.mailbox(channel);
        #[cfg(unix)]
        {
            let capture = handle.try_capture_v2().await.unwrap().unwrap();
            let purge = handle
                .try_purge_queue_if_unchanged(shared.queue_persistence_context(&provider), capture)
                .await
                .unwrap();
            assert!(purge.failed.is_none());
            assert_eq!(purge.receipt.len(), 1);
        }
        #[cfg(not(unix))]
        {
            let cleared = handle
                .v2_request(|slot| slot.as_mut().unwrap().clear_waiting())
                .await
                .unwrap();
            assert_eq!(cleared.queued.len(), 1);
        }
        let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
        let wakes = Arc::new(tokio::sync::Notify::new());
        let signal = wakes.clone();
        let saved = cancel_backstop_test_support::set_owner_wake_for_tests(
            channel,
            Some(Arc::new(move || signal.notify_one())),
        );
        schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider,
            channel,
            "normal-event",
        );
        completion.processed(0, Duration::from_secs(5)).await;
        assert_eq!(completion.pending_requests(), 0);
        tokio::task::yield_now().await;
        assert_eq!(
            shared
                .restart
                .deferred_hook_backlog
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_none()))
                .await
                .unwrap()
        );
        cancel_backstop_test_support::set_owner_wake_for_tests(channel, saved);
    }
}
