use super::*;
use crate::services::discord::queue_io::cancel_backstop_test_support::{
    self as wakes, KickoffCompletion,
};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};

fn runtime() -> Arc<SharedData> {
    let mut shared = make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake = |_, channel| {
        wakes::record_owner_wake(channel);
    };
    shared
}

async fn queued(
    shared: &SharedData,
    channel: ChannelId,
    id: u64,
) -> (ChannelMailboxHandle, PendingQueueItem) {
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(
            &shared.queue_persistence_context(&ProviderKind::Claude),
            channel,
        )
        .await
        .unwrap();
    let item: PendingQueueItem = serde_json::from_value(serde_json::json!({
        "author_id": 7, "message_id": id, "source_message_ids": [id],
        "channel_id": channel.get(), "queued_generation": 17, "text": "held original"
    }))
    .unwrap();
    mailbox
        .v2_admit_ticket(item.clone(), format!("ticket-{id}"))
        .await
        .unwrap();
    (mailbox, item)
}

async fn actual_claim(mailbox: &ChannelMailboxHandle, finish: bool) -> Option<PendingQueueItem> {
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let Some(front) = owner.front() else {
                return Ok(None);
            };
            assert!(owner.grant_front(&front)?);
            assert!(owner.claim_turn(front.1.message_id, &front).is_some());
            if finish {
                owner
                    .complete_claimed_locally(
                        (&front, owner.claim_number()),
                        owner.followers().len(),
                    )
                    .map_err(String::from)?;
            } else {
                owner.hold_front(&front)?;
            }
            Ok(Some(front.1))
        })
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn deferred_kickoff_coalesces_per_channel_while_task_is_live() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(4_024_280);
    let done = KickoffCompletion::install(channel);
    let (_mailbox, _) = queued(&shared, channel, 4_024_281).await;
    schedule_deferred_idle_queue_kickoff(
        shared.clone(),
        provider.clone(),
        channel,
        "coalesce-test",
    );
    schedule_deferred_idle_queue_kickoff(shared.clone(), provider, channel, "coalesce-test");
    assert_eq!(
        shared
            .restart
            .deferred_hook_backlog
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert!(shared.restart.deferred_hook_channels.contains_key(&channel));
    done.processed(0, Duration::from_secs(1)).await;
    assert_eq!(done.started_requests(), 2);
    assert_eq!(wakes::owner_wakes(channel), usize::from(cfg!(unix)));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn completion_kicks_a_held_queue_only_on_release() {
    held_until_release(4_048_201, true).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn deferred_kick_leaves_a_held_queue_until_release() {
    held_until_release(4_024_290, false).await;
}

async fn held_until_release(id: u64, completion: bool) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(id);
    let done = KickoffCompletion::install(channel);
    let active = Arc::new(CancelToken::new());
    assert!(
        mailbox_try_start_turn(
            &shared,
            channel,
            active.clone(),
            UserId::new(7),
            MessageId::new(id + 2)
        )
        .await
    );
    let (mailbox, item) = queued(&shared, channel, id + 1).await;
    if completion {
        spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
        done.listener_ready(Duration::from_secs(1)).await;
        super::super::turn_completion_events::publish_turn_completion_event(
            &shared,
            super::super::turn_completion_events::TurnCompletionEvent::mailbox_released(
                channel,
                Some(id + 2),
            ),
        );
    }
    tokio::time::advance(Duration::from_secs(120)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        wakes::owner_wakes(channel),
        0,
        "neither a premature completion nor a timer wakes the owner"
    );
    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
    assert!(!active.cancelled.load(std::sync::atomic::Ordering::Relaxed));

    let release = if completion {
        None
    } else {
        let (release, changed) = tokio::sync::oneshot::channel();
        QueueReleaseWatch::observe(&shared, &provider, channel).arm_until(
            async move {
                changed.await.unwrap();
            },
            "source_released",
        );
        Some(release)
    };
    let result = mailbox
        .finish_turn(shared.queue_persistence_context(&provider))
        .await;
    assert!(result.removed_token.is_some() && result.has_pending);
    if let Some(release) = release {
        release.send(()).unwrap();
        #[cfg(unix)]
        crate::test_support::wait::poll_within(
            async || {
                (wakes::owner_wakes(channel) == 1)
                    .then_some(())
                    .ok_or_else(|| "owner has not been woken".into())
            },
            Duration::from_secs(1),
            "source release wakes owner",
        )
        .await
        .unwrap();
        done.processed(0, Duration::from_secs(1)).await;
    } else {
        super::super::turn_completion_events::publish_turn_completion_event(
            &shared,
            super::super::turn_completion_events::TurnCompletionEvent::queue_eligible(
                channel,
                Some(id + 2),
            ),
        );
        done.processed(1, Duration::from_secs(1)).await;
    }
    assert_eq!(wakes::owner_wakes(channel), usize::from(cfg!(unix)));
    let taken = actual_claim(&mailbox, true).await.unwrap();
    assert_eq!(
        (taken.message_id, taken.text, taken.queued_generation),
        (item.message_id, item.text, item.queued_generation)
    );
    assert!(actual_claim(&mailbox, true).await.is_none());
    tokio::time::advance(Duration::from_secs(120)).await;
    assert_eq!(
        wakes::owner_wakes(channel),
        usize::from(cfg!(unix)),
        "no periodic V1 kick survives the owner wake"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn hosted_tui_followup_busy_retry_release_then_enqueue_redelivers_active_message_4107() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let channel = ChannelId::new(4_107_300);
    let id = 4_107_301;
    let provider = ProviderKind::Claude;
    let (mailbox, original) = queued(&shared, channel, id).await;
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert!(owner.grant_front(&front)?);
            owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("front claim lost".into())
        })
        .await
        .unwrap();
    let started = mailbox
        .try_start_owner_front(
            (Arc::new(CancelToken::new()), UserId::new(7)),
            front.clone(),
            shared.queue_persistence_context(&provider),
        )
        .await;
    assert!(started.started);
    mailbox
        .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
        .await
        .unwrap();
    assert!(
        mailbox
            .finish_turn(shared.queue_persistence_context(&provider))
            .await
            .removed_token
            .is_some()
    );
    mailbox
        .v2_admit_ticket(original.clone(), format!("ticket-{id}"))
        .await
        .unwrap();
    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
    let done = KickoffCompletion::install(channel);
    schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, "proven_no_key");
    done.processed(0, Duration::from_secs(1)).await;
    assert_eq!(wakes::owner_wakes(channel), usize::from(cfg!(unix)));
    assert_eq!(actual_claim(&mailbox, true).await.unwrap().message_id, id);
    assert!(actual_claim(&mailbox, true).await.is_none());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn race_loss_recheck_fences_on_transition_without_parking_a_waiter_5170() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(4_794_210);
    let (mailbox, item) = queued(&shared, channel, 4_794_211).await;
    let transition = shared
        .session_transition_locks
        .lock(channel)
        .lock_owned()
        .await;
    let done = KickoffCompletion::install(channel);
    for _ in 0..2 {
        kick_after_transition(&shared, &provider, channel, channel, "transition_release");
    }
    tokio::task::yield_now().await;
    assert_eq!(shared.restart.queue_transition_waiters.len(), 1);
    assert_eq!(wakes::owner_wakes(channel), 0);
    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
    drop(transition);
    #[cfg(unix)]
    crate::test_support::wait::poll_within(
        async || {
            (wakes::owner_wakes(channel) == 1)
                .then_some(())
                .ok_or_else(|| "owner has not been woken".into())
        },
        Duration::from_secs(1),
        "transition release wakes owner",
    )
    .await
    .unwrap();
    done.processed(0, Duration::from_secs(1)).await;
    assert_eq!(wakes::owner_wakes(channel), usize::from(cfg!(unix)));
    assert!(shared.restart.queue_transition_waiters.is_empty());
    assert_eq!(
        actual_claim(&mailbox, true).await.unwrap().message_id,
        item.message_id
    );
    assert!(actual_claim(&mailbox, true).await.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn promote_defer_requeue_converges_no_oscillation_across_cycles_4270() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let channel = ChannelId::new(4_270_410);
    let (mailbox, item) = queued(&shared, channel, 4_270_411).await;
    for _ in 0..3 {
        let held = actual_claim(&mailbox, false).await.unwrap();
        assert_eq!(
            (held.message_id, held.queued_generation, &held.text),
            (item.message_id, item.queued_generation, &item.text)
        );
        mailbox
            .v2_admit_ticket(item.clone(), format!("ticket-{}", item.message_id))
            .await
            .unwrap();
        assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
    }
    assert_eq!(
        actual_claim(&mailbox, true).await.unwrap().message_id,
        item.message_id
    );
    assert!(actual_claim(&mailbox, true).await.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn idle_drain_after_promote_defer_dispatches_exactly_once_4270() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let channel = ChannelId::new(4_270_412);
    let (mailbox, item) = queued(&shared, channel, 4_270_413).await;
    assert_eq!(
        actual_claim(&mailbox, false).await.unwrap().message_id,
        item.message_id
    );
    let (path, namespace) = crate::services::turn_orchestrator::v2_queue(
        &shared.queue_persistence_context(&ProviderKind::Claude),
        channel,
    )
    .unwrap();
    mailbox
        .v2_request(|slot| {
            assert!(slot.take().is_some());
            Ok(())
        })
        .await
        .unwrap();
    mailbox.v2_ensure(path, namespace).await.unwrap();
    let taken = actual_claim(&mailbox, true).await.unwrap();
    assert_eq!(
        (taken.message_id, taken.queued_generation, taken.text),
        (item.message_id, item.queued_generation, item.text)
    );
    assert!(actual_claim(&mailbox, true).await.is_none());
}
