use super::*;
use crate::services::turn_orchestrator::PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER;
use std::sync::atomic::Ordering;
use std::time::Instant;

const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

struct EnvGuard;

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
    }
}

fn user_intervention(message_id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(message_id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(message_id)],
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

#[tokio::test(flavor = "current_thread")]
async fn session_transition_preserves_queued_head_order_until_release() {
    let tmp = tempfile::tempdir().unwrap();
    let _env_guard = crate::config::set_agentdesk_root_for_test(tmp.path());

    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_794_200);
    let first = user_intervention(4_794_201, "first");
    let second = user_intervention(4_794_202, "second");
    shared
        .mailbox(channel_id)
        .replace_queue(
            vec![first.clone(), second.clone()],
            queue_persistence_context(&shared, &provider, channel_id),
        )
        .await;

    let transition_guard = shared
        .session_transition_locks
        .lock(channel_id)
        .lock_owned()
        .await;
    let blocked = idle_queue_take_next_soft_if_ready(&shared, &provider, channel_id).await;
    assert!(
        blocked.intervention.is_none(),
        "transition ownership must defer kickoff before dequeue"
    );
    let blocked_snapshot = mailbox_snapshot(&shared, channel_id).await;
    assert_eq!(
        blocked_snapshot
            .intervention_queue
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        vec![first.message_id, second.message_id],
        "deferred kickoff must preserve FIFO without tail requeue"
    );
    assert_eq!(blocked_snapshot.pending_user_dispatch, None);

    drop(transition_guard);
    let released = idle_queue_take_next_soft_if_ready(&shared, &provider, channel_id).await;
    assert_eq!(
        released.intervention.as_ref().map(|item| item.message_id),
        Some(first.message_id),
        "the original head must dequeue first after transition release"
    );
    assert_eq!(
        mailbox_snapshot(&shared, channel_id)
            .await
            .intervention_queue
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        vec![second.message_id]
    );
}

// SAFETY (await_holding_lock): the test-env Mutex is held across awaits to
// serialize the process-global `AGENTDESK_ROOT_DIR` env mutation against
// other tests in this crate. #3167 B3: this MUST be the single crate-wide
// `test_support` lock shared with the turn_orchestrator env tests — a local
// per-module Mutex would not serialize against them and would recreate the
// parallel env-race. Test-only.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn queued_user_message_is_kickable_under_background_turn_and_cancels_token() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(3_167_900);

    // A background turn (monitor relay / TUI loop) holds the slot.
    let background_token = Arc::new(CancelToken::new());
    assert!(
        mailbox_ops::mailbox_try_start_turn_kinded(
            &shared,
            channel_id,
            background_token.clone(),
            UserId::new(1),
            MessageId::new(1),
            ActiveTurnKind::Background,
        )
        .await
    );

    // Queue an external user intervention behind it.
    shared
        .mailbox(channel_id)
        .replace_queue(
            vec![user_intervention(900, "user reply while loop runs")],
            queue_persistence_context(&shared, &provider, channel_id),
        )
        .await;

    // #3167 — the kickoff gate must treat the background turn as
    // non-blocking and report a kickable backlog.
    let snapshot = mailbox_snapshot(&shared, channel_id).await;
    assert!(
        idle_queue_snapshot_has_kickable_backlog(&shared, &provider, channel_id, &snapshot),
        "#3167: a queued user message must be kickable under a background turn"
    );

    // The dequeue gate detects the background turn still holding the slot,
    // cancels its token, and defers (returns no intervention this pass).
    let outcome = idle_queue_take_next_soft_if_ready(&shared, &provider, channel_id).await;
    assert!(
        outcome.intervention.is_none(),
        "#3167: the supersede pass defers the dequeue until the background slot releases"
    );
    assert!(
        background_token.cancelled.load(Ordering::Relaxed),
        "#3167: the background token must be cancelled so the slot is released"
    );
}

#[test]
fn stale_marker_only_dispatch_reservation_is_kickable() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(3_167_901);
            let head = user_intervention(901, "task died before claim");
            shared
                .mailbox(channel_id)
                .replace_queue(
                    vec![head],
                    queue_persistence_context(&shared, &provider, channel_id),
                )
                .await;
            let taken = shared
                .mailbox(channel_id)
                .take_next_soft(queue_persistence_context(&shared, &provider, channel_id))
                .await;
            assert_eq!(
                taken.intervention.as_ref().map(|item| item.message_id),
                Some(MessageId::new(901))
            );
            drop(taken);
            shared
                .mailbox(channel_id)
                .age_inbound_waits_for_test(
                    PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER
                        + std::time::Duration::from_secs(1),
                )
                .await;

            let snapshot = mailbox_snapshot(&shared, channel_id).await;

            assert!(
                idle_queue_snapshot_has_kickable_backlog(
                    &shared, &provider, channel_id, &snapshot
                ),
                "stale marker-only reservations must wake the drain loop so TakeNextSoft can self-heal"
            );
        });
}

#[test]
fn consume_without_claim_cleanup_clears_marker_and_unblocks_next_head() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(3_167_902);
            let consumed = user_intervention(902, "/goal done");
            let next = user_intervention(903, "next queued user reply");
            shared
                .mailbox(channel_id)
                .replace_queue(
                    vec![consumed.clone(), next.clone()],
                    queue_persistence_context(&shared, &provider, channel_id),
                )
                .await;
            let mut first = shared
                .mailbox(channel_id)
                .take_next_soft(queue_persistence_context(&shared, &provider, channel_id))
                .await;
            let dispatch_lease = first
                .dispatch_lease
                .take()
                .expect("dequeued consumed head should carry a lease");
            assert_eq!(
                first.intervention.as_ref().map(|item| item.message_id),
                Some(consumed.message_id)
            );
            assert_eq!(
                load_channel_pending_dispatch_marker(&provider, &shared.token_hash, channel_id)
                    .map(|(marker, _)| marker.message_id),
                Some(consumed.message_id)
            );

            mailbox_abandon_unclaimed_dispatch_after_success(
                &shared,
                &provider,
                channel_id,
                consumed.message_id,
                dispatch_lease.clone(),
            )
            .await;

            assert_eq!(
                std::sync::Arc::strong_count(&dispatch_lease),
                1,
                "post-success abandon releases the actor-held lease"
            );
            let snapshot = mailbox_snapshot(&shared, channel_id).await;
            assert_eq!(snapshot.pending_user_dispatch, None);
            assert!(
                load_channel_pending_dispatch_marker(&provider, &shared.token_hash, channel_id)
                    .is_none(),
                "consumed-without-claim head marker must be cleared"
            );
            let hydrate = shared
                .mailbox(channel_id)
                .hydrate_pending_queue_from_disk(queue_persistence_context(
                    &shared, &provider, channel_id,
                ))
                .await;
            assert_eq!(hydrate.absorbed, 0);
            let second = shared
                .mailbox(channel_id)
                .take_next_soft(queue_persistence_context(&shared, &provider, channel_id))
                .await;
            assert_eq!(
                second.intervention.as_ref().map(|item| item.message_id),
                Some(next.message_id),
                "next queued head should dispatch instead of starving behind consumed head"
            );
            assert_eq!(
                load_channel_pending_dispatch_marker(&provider, &shared.token_hash, channel_id)
                    .map(|(marker, _)| marker.message_id),
                Some(next.message_id),
                "next head receives the only remaining marker"
            );
        });
}

#[test]
fn stale_success_cleanup_cannot_abandon_same_identity_successor_lease() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(4_797_904);
            let intervention = user_intervention(4_797_905, "same identity successor");
            let persistence = queue_persistence_context(&shared, &provider, channel_id);
            shared
                .mailbox(channel_id)
                .replace_queue(vec![intervention.clone()], persistence.clone())
                .await;

            let first = shared
                .mailbox(channel_id)
                .take_next_soft(persistence.clone())
                .await;
            let stale_lease = first
                .dispatch_lease
                .expect("first dequeue must carry lease L1");
            let restored = shared
                .mailbox(channel_id)
                .restore_dequeued_head(
                    first.intervention.expect("first dequeue must return head"),
                    persistence.clone(),
                    stale_lease.clone(),
                )
                .await;
            assert!(restored.enqueued);

            let second = shared.mailbox(channel_id).take_next_soft(persistence).await;
            let successor_lease = second
                .dispatch_lease
                .expect("successor dequeue must carry lease L2");
            assert_eq!(
                second.intervention.as_ref().map(|item| item.message_id),
                Some(intervention.message_id)
            );

            mailbox_abandon_unclaimed_dispatch_after_success(
                &shared,
                &provider,
                channel_id,
                intervention.message_id,
                stale_lease,
            )
            .await;

            let snapshot = mailbox_snapshot(&shared, channel_id).await;
            assert_eq!(
                snapshot.pending_user_dispatch,
                Some(intervention.message_id)
            );
            assert_eq!(
                load_channel_pending_dispatch_marker(&provider, &shared.token_hash, channel_id)
                    .map(|(marker, _)| marker.message_id),
                Some(intervention.message_id),
                "stale L1 cleanup must preserve L2's durable marker"
            );
            assert_eq!(
                Arc::strong_count(&successor_lease),
                2,
                "stale L1 cleanup must preserve the actor-held L2 reservation"
            );
        });
}
