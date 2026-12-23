use super::*;

const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

struct EnvGuard;

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
    }
}

fn sidecar_path(root: &std::path::Path, subdir: &str, channel_id: ChannelId) -> std::path::PathBuf {
    // Mirrors queued_placeholders_store's
    // `<AGENTDESK_ROOT>/runtime/<subdir>/<provider>/<token_hash>/<channel>.json`
    // layout for the values `make_shared_data_for_tests` constructs
    // (`ProviderKind::Claude`, `token_hash == "test-token-hash"`).
    root.join("runtime")
        .join(subdir)
        .join("claude")
        .join("test-token-hash")
        .join(format!("{}.json", channel_id.get()))
}

// Build a current-thread tokio runtime so the async cluster methods can be
// driven from a synchronous `#[test]`. Keeping the test fn synchronous means
// the `test_support` env lock (a `std::sync::Mutex` guard) is never held
// across an `.await` in this scope, so it needs no
// `#[allow(clippy::await_holding_lock)]` and does not move the ratchet.
fn test_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn insert_remove_queued_placeholder_round_trip_with_sidecar() {
    // #3167 B3: serialize the process-global `AGENTDESK_ROOT_DIR` mutation via
    // the single crate-wide `test_support` lock (no local per-module Mutex).
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    let shared = make_shared_data_for_tests();
    let channel_id = ChannelId::new(3_038_100);
    let user_msg_id = MessageId::new(11);
    let placeholder_msg_id = MessageId::new(22);

    let path = sidecar_path(tmp.path(), "discord_queued_placeholders", channel_id);
    let removed = test_rt().block_on(async {
        // The locked insert variant runs under a caller-held persist lock.
        let persist_lock = shared.queued_placeholders_persist_lock(channel_id);
        {
            let _guard = persist_lock.lock().await;
            shared.insert_queued_placeholder_locked(channel_id, user_msg_id, placeholder_msg_id);
        }

        // Memory: the mapping is owned by exactly the placeholder we inserted.
        assert!(shared.queued_placeholder_still_owned(channel_id, user_msg_id, placeholder_msg_id));

        // Sidecar: the channel file mirrors the mapping.
        let contents = std::fs::read_to_string(&path).expect("sidecar must exist after insert");
        assert!(contents.contains("\"user_message_id\": 11"));
        assert!(contents.contains("\"placeholder_message_id\": 22"));

        // Remove (write-through) returns the placeholder id and clears memory + sidecar.
        shared
            .remove_queued_placeholder(channel_id, user_msg_id)
            .await
    });
    assert_eq!(removed, Some(placeholder_msg_id));
    assert!(!shared.queued_placeholder_still_owned(channel_id, user_msg_id, placeholder_msg_id));
    assert!(!path.exists(), "empty channel sidecar must be removed");
}

#[test]
fn queued_placeholder_still_owned_branches() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    let shared = make_shared_data_for_tests();
    let channel_id = ChannelId::new(3_038_200);
    let user_msg_id = MessageId::new(31);
    let placeholder_msg_id = MessageId::new(32);
    let other_placeholder = MessageId::new(33);

    // Absent mapping → not owned.
    assert!(!shared.queued_placeholder_still_owned(channel_id, user_msg_id, placeholder_msg_id));

    test_rt().block_on(async {
        let persist_lock = shared.queued_placeholders_persist_lock(channel_id);
        let _guard = persist_lock.lock().await;
        shared.insert_queued_placeholder_locked(channel_id, user_msg_id, placeholder_msg_id);
    });

    // Owned by our placeholder, not by a different one.
    assert!(shared.queued_placeholder_still_owned(channel_id, user_msg_id, placeholder_msg_id));
    assert!(!shared.queued_placeholder_still_owned(channel_id, user_msg_id, other_placeholder));
}

#[test]
fn queue_exit_placeholder_clears_round_trip_with_sidecar() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    let shared = make_shared_data_for_tests();
    let channel_id = ChannelId::new(3_038_300);
    let user_msg_id = MessageId::new(41);
    let placeholder_msg_id = MessageId::new(42);

    let path = sidecar_path(
        tmp.path(),
        "discord_queue_exit_placeholder_clears",
        channel_id,
    );
    test_rt().block_on(async {
        shared
            .add_pending_queue_exit_placeholder_clear_one(
                channel_id,
                user_msg_id,
                placeholder_msg_id,
            )
            .await;

        let pending = shared.pending_queue_exit_placeholder_clears();
        assert_eq!(pending, vec![(channel_id, user_msg_id, placeholder_msg_id)]);

        let contents = std::fs::read_to_string(&path).expect("clears sidecar must exist");
        assert!(contents.contains("\"user_message_id\": 41"));
        assert!(contents.contains("\"placeholder_message_id\": 42"));

        shared
            .remove_pending_queue_exit_placeholder_clears(
                channel_id,
                &[(user_msg_id, placeholder_msg_id)],
            )
            .await;
    });

    assert!(shared.pending_queue_exit_placeholder_clears().is_empty());
    assert!(!path.exists(), "empty clears sidecar must be removed");
}

#[test]
fn queued_placeholders_persist_lock_identity() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    let shared = make_shared_data_for_tests();
    let channel_a = ChannelId::new(3_038_400);
    let channel_b = ChannelId::new(3_038_401);

    let lock_a1 = shared.queued_placeholders_persist_lock(channel_a);
    let lock_a2 = shared.queued_placeholders_persist_lock(channel_a);
    let lock_b = shared.queued_placeholders_persist_lock(channel_b);

    assert!(
        Arc::ptr_eq(&lock_a1, &lock_a2),
        "same channel must reuse the same lock"
    );
    assert!(
        !Arc::ptr_eq(&lock_a1, &lock_b),
        "different channels must get distinct locks"
    );
}

// #3089 A0 — characterization of the `LeaseOutcome` failure-signal
// representation and its I2 invariant (design §5 A0 item 3, signal #1 of 5).
// The dormant `DeliveryLeaseCell` state machine is already pinned by
// `turn_finalizer::tests::delivery_lease`; this pins the load-bearing I2
// datum the controller must preserve — `commit` RECORDS the three-way
// outcome verbatim and never collapses NotDelivered/Unknown into Delivered,
// so the caller can refuse to advance the offset for the ambiguous arms.
mod a0_failure_signal_characterization_tests {
    use super::super::delivery_lease_cell::LeaseSnapshot;
    use super::super::turn_finalizer::TurnKey;
    use super::super::{DeliveryLeaseCell, DeliveryLeaseKey, LeaseHolder, LeaseOutcome};
    use serenity::model::id::ChannelId;

    fn turn() -> DeliveryLeaseKey {
        DeliveryLeaseKey::from(TurnKey::new(ChannelId::new(7), 11, 0))
    }

    #[test]
    fn a0_lease_outcome_has_exactly_three_distinct_arms() {
        assert_ne!(LeaseOutcome::Delivered, LeaseOutcome::NotDelivered);
        assert_ne!(LeaseOutcome::Delivered, LeaseOutcome::Unknown);
        assert_ne!(LeaseOutcome::NotDelivered, LeaseOutcome::Unknown);
    }

    #[test]
    fn a0_commit_records_each_outcome_verbatim_without_collapsing() {
        for outcome in [
            LeaseOutcome::Delivered,
            LeaseOutcome::NotDelivered,
            LeaseOutcome::Unknown,
        ] {
            let cell = DeliveryLeaseCell::new(ChannelId::new(7));
            let holder = LeaseHolder::Bridge;
            let epoch = cell
                .acquire(turn(), holder, 100, 200, u64::MAX)
                .expect("lease");
            assert!(
                cell.commit(epoch, outcome),
                "identity-matched commit of {outcome:?} succeeds"
            );
            match cell.read() {
                LeaseSnapshot::Committed {
                    outcome: got,
                    start,
                    end,
                    ..
                } => {
                    assert_eq!(got, outcome, "committed outcome is recorded verbatim");
                    assert_eq!((start, end), (100, 200), "range is preserved on commit");
                }
                other => panic!("expected Committed{{{outcome:?}}}, got {other:?}"),
            }
        }
    }

    #[test]
    fn a0_unknown_and_not_delivered_are_distinguishable_after_commit() {
        // This pins ONLY that `DeliveryLeaseCell::commit` preserves each
        // distinct outcome (so the caller can tell them apart). The I2
        // advance rule itself — committed offset advances ONLY on Delivered
        // — is characterized against the REAL production advance path in
        // `turn_bridge::terminal_delivery`'s
        // `a0_i2_advance_characterization_tests` (driving
        // `BridgeDeliveryLease::commit_and_advance`), NOT a local closure.
        let delivered = committed_outcome_of(LeaseOutcome::Delivered);
        let not_delivered = committed_outcome_of(LeaseOutcome::NotDelivered);
        let unknown = committed_outcome_of(LeaseOutcome::Unknown);

        assert_eq!(delivered, LeaseOutcome::Delivered);
        assert_eq!(not_delivered, LeaseOutcome::NotDelivered);
        assert_eq!(unknown, LeaseOutcome::Unknown);
    }

    fn committed_outcome_of(outcome: LeaseOutcome) -> LeaseOutcome {
        let cell = DeliveryLeaseCell::new(ChannelId::new(7));
        let holder = LeaseHolder::Sink;
        let epoch = cell.acquire(turn(), holder, 0, 5, u64::MAX).expect("lease");
        assert!(cell.commit(epoch, outcome));
        match cell.read() {
            LeaseSnapshot::Committed { outcome, .. } => outcome,
            other => panic!("expected Committed, got {other:?}"),
        }
    }
}
