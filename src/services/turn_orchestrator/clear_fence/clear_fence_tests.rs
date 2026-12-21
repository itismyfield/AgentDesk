use crate::services::turn_orchestrator::pending_queue_persistence::{
    load_channel_pending_dispatch_marker_checked, load_channel_pending_queue_checked,
};
use crate::services::turn_orchestrator::*;
use poise::serenity_prelude::{ChannelId, UserId};

fn run(future: impl std::future::Future<Output = ()>) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future);
}

fn context() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "clear-preserve", None)
}

fn item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(id),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("waiting {id}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

async fn claim(handle: &ChannelMailboxHandle, id: u64) -> bool {
    handle
        .try_start_turn_kinded_with_persistence(
            Arc::new(CancelToken::new()),
            UserId::new(7),
            MessageId::new(id),
            ActiveTurnKind::UserOrAgent,
            TurnAdmissionOrder::Immediate,
            context(),
        )
        .await
        .started
}

#[test]
fn preserve_discards_waiting_inputs_without_releasing_the_actual_active_turn() {
    run(async {
        let channel = ChannelId::new(7_186_801);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        let mut active = item(801);
        active.source_message_ids.push(MessageId::new(800));
        assert!(handle.enqueue(active, context()).await.enqueued);
        let active_lease = handle
            .take_next_soft(context())
            .await
            .dispatch_lease
            .unwrap();
        assert!(claim(&handle, 801).await, "actual actor admission control");
        let before = handle.snapshot().await;
        assert!(handle.enqueue(item(802), context()).await.enqueued);
        let inflight = crate::config::runtime_root()
            .unwrap()
            .join("runtime/discord_inflight/claude")
            .join(format!("{}.json", channel.get()));
        std::fs::create_dir_all(inflight.parent().unwrap()).unwrap();
        std::fs::write(&inflight, b"the original execution evidence").unwrap();
        let result = handle.discard_waiting_or_refused(context()).await.unwrap();
        let after = handle.snapshot().await;
        assert!(result.removed_token.is_none());
        assert!(result.discarded_message_ids.contains(&MessageId::new(802)));
        assert!(!result.discarded_message_ids.contains(&MessageId::new(801)));
        assert_eq!(
            result.persistence.not_waiting,
            [MessageId::new(801), MessageId::new(800)]
        );
        assert!(!active_lease.superseded_by_clear());
        assert!(result.persistence.failed.is_empty());
        assert!(after.intervention_queue.is_empty());
        assert!(Arc::ptr_eq(
            before.cancel_token.as_ref().unwrap(),
            after.cancel_token.as_ref().unwrap()
        ));
        assert!(
            !after
                .cancel_token
                .as_ref()
                .unwrap()
                .cancelled
                .load(Ordering::Acquire)
        );
        assert_eq!(after.active_request_owner, before.active_request_owner);
        assert_eq!(after.active_user_message_id, before.active_user_message_id);
        assert_eq!(
            after.active_absorbed_source_ids,
            before.active_absorbed_source_ids
        );
        assert_eq!(after.active_turn_nonce, before.active_turn_nonce);
        assert_eq!(after.active_turn_kind, before.active_turn_kind);
        assert_eq!(after.turn_started_at, before.turn_started_at);
        assert_eq!(after.recovery_started_at, before.recovery_started_at);
        assert_eq!(after.claim_observation, before.claim_observation);
        assert_eq!(
            std::fs::read(inflight).unwrap(),
            b"the original execution evidence"
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(10),
                registry.turn_finished(channel).wait()
            )
            .await
            .is_err(),
            "Preserve must not publish turn completion"
        );
        assert!(!handle.recovery_done.is_latched_for_tests());
        assert!(
            load_channel_pending_queue_checked(&ProviderKind::Claude, "clear-preserve", channel)
                .unwrap()
                .0
                .is_empty()
        );
    });
}

#[test]
fn clear_rejects_late_queue_and_marker_restore_without_dropping_a_current_input() {
    run(async {
        let channel = ChannelId::new(7_186_804);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        let old = item(831);
        assert!(handle.enqueue(old.clone(), context()).await.enqueued);
        let cleared = handle.discard_waiting_or_refused(context()).await.unwrap();
        assert!(cleared.persistence.failed.is_empty());
        assert!(handle.enqueue(item(832), context()).await.enqueued);
        save_channel_pending_dispatch_marker(
            &ProviderKind::Claude,
            "clear-preserve",
            channel,
            &old,
            None,
        )
        .unwrap();
        assert_eq!(
            load_channel_pending_dispatch_marker_checked(
                &ProviderKind::Claude,
                "clear-preserve",
                channel,
            )
            .unwrap()
            .unwrap()
            .0
            .message_id,
            old.message_id
        );
        let merged = handle
            .merge_restored_dispatch_marker(old.clone(), None, context())
            .await;
        assert!(merged.persistence_error.is_none());
        assert_eq!(merged.absorbed, 0);
        save_channel_queue(
            &ProviderKind::Claude,
            "clear-preserve",
            channel,
            std::slice::from_ref(&old),
            None,
        )
        .unwrap();
        let loaded = handle.hydrate_pending_queue_from_disk(context()).await;
        assert_eq!(
            loaded.absorbed, 0,
            "a late disk snapshot must not restore the discarded source"
        );
        let snapshot = handle.snapshot().await;
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(
            snapshot.intervention_queue[0].message_id,
            MessageId::new(832)
        );
        save_channel_pending_dispatch_marker(
            &ProviderKind::Claude,
            "clear-preserve",
            channel,
            &old,
            None,
        )
        .unwrap();
        let next = handle.take_next_soft(context()).await;
        assert_eq!(
            next.intervention.unwrap().message_id,
            MessageId::new(832),
            "a late discarded marker must not mint a new dispatch lease or block the current input"
        );
    });
}

#[test]
fn dispatch_lease_drop_wakes_consecutive_m1_m2() {
    run(async {
        let channel = ChannelId::new(7_186_910);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        for id in [901, 902] {
            assert!(handle.enqueue(item(id), context()).await.enqueued);
        }
        let (events, mut wakes) = tokio::sync::mpsc::unbounded_channel();
        for expected in [901, 902] {
            let tx = events.clone();
            let mut take = handle
                .take_soft_matching_or_refused(
                    context(),
                    None,
                    TakeHeadCondition::Unchecked,
                    move || {
                        tx.send(expected).unwrap();
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                take.intervention.unwrap().message_id,
                MessageId::new(expected)
            );
            let lease = take.dispatch_lease.take().unwrap();
            let remaining = lease.clone();
            drop(lease);
            assert_eq!(
                handle.snapshot().await.pending_user_dispatch,
                Some(MessageId::new(expected))
            );
            assert!(wakes.try_recv().is_err());
            drop(remaining);
            assert_eq!(
                tokio::time::timeout(std::time::Duration::from_secs(1), wakes.recv())
                    .await
                    .unwrap(),
                Some(expected)
            );
            let tx = events.clone();
            let retake = handle
                .take_soft_matching_or_refused(
                    context(),
                    None,
                    TakeHeadCondition::Unchecked,
                    move || {
                        tx.send(0).unwrap();
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                retake.intervention.unwrap().message_id,
                MessageId::new(expected)
            );
            assert!(claim(&handle, expected).await);
            drop(retake.dispatch_lease);
            assert!(handle.finish_turn(context()).await.removed_token.is_some());
            assert!(wakes.try_recv().is_err());
        }
        assert!(handle.snapshot().await.intervention_queue.is_empty());
    });
}

#[test]
fn abandon_queued_start_marker_unlink_fail_no_rejected_restore() {
    run(async {
        let channel = ChannelId::new(7_186_920);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        assert!(handle.enqueue(item(921), context()).await.enqueued);
        let take = handle.take_next_soft(context()).await;
        let original = take.intervention.unwrap();
        let id = original.message_id;
        let lease = take.dispatch_lease.unwrap();
        ChannelMailboxRegistry::fail_next_marker_settle(channel);
        assert!(
            !handle
                .abandon_pending_dispatch_if_lease_matches(id, lease.clone(), context())
                .await
        );
        assert!(
            load_channel_pending_dispatch_marker_checked(
                &ProviderKind::Claude,
                "clear-preserve",
                channel
            )
            .unwrap()
            .is_some()
        );
        assert_eq!(handle.snapshot().await.pending_user_dispatch, Some(id));
        assert!(
            handle
                .restore_dequeued_head(original, context(), lease)
                .await
                .enqueued
        );
        let head = handle.take_next_soft(context()).await;
        assert_eq!(head.intervention.unwrap().message_id, id);
        assert!(!head.has_more);
    });
}
