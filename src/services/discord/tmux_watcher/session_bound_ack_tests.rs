//! #3479 Phase-1 rank-1: tests for the session-bound terminal-ACK half. PURE MOVE
//! from `tmux_watcher.rs`'s `#[cfg(test)] mod tests` (zero logic change). Kept in
//! a sibling `*_tests.rs` so the production module stays within the
//! `src/services/discord/tmux_watcher/**` namespace LoC cap (test files are
//! excluded from the cap by the audit's `production_rust_files()` filter).

use super::*;

#[test]
fn relay_slot_guard_release_is_idempotent_and_does_not_clobber_reacquire() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let slot = Arc::new(AtomicU64::new(7));
    let mut guard = RelaySlotGuard::new(slot.clone());
    guard.release();
    assert_eq!(
        slot.load(Ordering::Acquire),
        0,
        "explicit release frees slot"
    );

    // After the explicit release, another watcher may legitimately acquire
    // the slot. The first guard's trailing Drop must NOT reset that token to
    // 0 — the idempotent `released` flag guarantees it.
    slot.store(99, Ordering::Release);
    drop(guard);
    assert_eq!(
        slot.load(Ordering::Acquire),
        99,
        "Drop after explicit release must not clobber a re-acquired slot"
    );
}

#[test]
fn resolve_time_drop_span_degrades_delivered_terminal_ownership() {
    let metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    let target = SessionBoundRelayAckTarget {
        metrics: metrics.clone(),
        sequence: 12,
        turn_start_offset: Some(100),
    };
    metrics.record_terminal_committed_sequence_for_test(12);

    let mut turn_fully_mirrored = true;
    let ack_outcome = session_bound_ack_outcome_after_resolve_time_mirror_check(
        SessionBoundRelayAckOutcome::Delivered,
        &mut turn_fully_mirrored,
        Some(&target),
        Some(9),
    );
    assert_eq!(ack_outcome, SessionBoundRelayAckOutcome::Delivered);
    assert!(turn_fully_mirrored);
    assert!(
        turn_fully_mirrored && matches!(ack_outcome, SessionBoundRelayAckOutcome::Delivered),
        "no drop in the forwarded span leaves the terminal-owning decision unchanged"
    );

    // Model the ACK-wait window: the sink has already recorded this terminal
    // frame as Delivered, but a later enqueue evicted an earlier frame from the
    // same turn before the watcher resolves ownership.
    metrics.record_dropped_sequence_for_test(10);
    let mut turn_fully_mirrored = true;
    let ack_outcome = session_bound_ack_outcome_after_resolve_time_mirror_check(
        SessionBoundRelayAckOutcome::Delivered,
        &mut turn_fully_mirrored,
        Some(&target),
        Some(9),
    );
    assert_eq!(
        ack_outcome,
        SessionBoundRelayAckOutcome::Dropped,
        "a delivered terminal ACK is forced through fallback when the turn span lost a frame"
    );
    assert!(
        !turn_fully_mirrored,
        "resolve-time span drop degrades fully_mirrored before final ownership"
    );
    assert!(
        !(turn_fully_mirrored && matches!(ack_outcome, SessionBoundRelayAckOutcome::Delivered)),
        "the session-bound relay must not own terminal delivery after span eviction"
    );
}

#[test]
fn resolve_time_drop_span_ignores_prior_turn_drops() {
    let metrics =
        std::sync::Arc::new(crate::services::cluster::stream_relay::RelayMetrics::default());
    let target = SessionBoundRelayAckTarget {
        metrics: metrics.clone(),
        sequence: 12,
        turn_start_offset: Some(100),
    };
    metrics.record_terminal_committed_sequence_for_test(12);
    metrics.record_dropped_sequence_for_test(8);

    let mut turn_fully_mirrored = true;
    let ack_outcome = session_bound_ack_outcome_after_resolve_time_mirror_check(
        SessionBoundRelayAckOutcome::Delivered,
        &mut turn_fully_mirrored,
        Some(&target),
        Some(9),
    );

    assert_eq!(ack_outcome, SessionBoundRelayAckOutcome::Delivered);
    assert!(turn_fully_mirrored);
    assert!(
        turn_fully_mirrored && matches!(ack_outcome, SessionBoundRelayAckOutcome::Delivered),
        "a drop before this turn's first forwarded sequence leaves ownership unchanged"
    );
}

mod confirmed_fresh_delivery {
    use super::super::{
        SessionBoundRelayAckOutcome, SessionBoundRelayAckTarget,
        session_bound_relay_ack_snapshot_outcome,
        watcher_should_direct_send_after_session_bound_ack,
    };
    use crate::services::cluster::stream_relay::{DeliveryOutcome, RelayMetrics};
    use std::sync::Arc;

    fn target(metrics: Arc<RelayMetrics>, sequence: u64) -> SessionBoundRelayAckTarget {
        SessionBoundRelayAckTarget {
            metrics,
            sequence,
            turn_start_offset: Some(100),
        }
    }

    #[test]
    fn exact_fresh_resolution_suppresses_same_process_fallback_for_all_metadata_shapes() {
        for (sequence, committed_to, persistence_recorded) in [
            (41, Some(200), true),
            (42, Some(200), false),
            (43, None, true),
            (44, None, false),
        ] {
            let metrics = Arc::new(RelayMetrics::default());
            metrics.record_terminal_outcome_for_test(
                sequence,
                DeliveryOutcome::FreshDelivered {
                    committed_to,
                    persistence_recorded,
                },
            );
            let ack = session_bound_relay_ack_snapshot_outcome(Some(&target(metrics, sequence)))
                .expect("fresh resolution must resolve its exact ACK");
            assert_eq!(
                ack,
                SessionBoundRelayAckOutcome::FreshDelivered {
                    committed_to,
                    persistence_recorded,
                }
            );
            assert!(
                !watcher_should_direct_send_after_session_bound_ack(true, ack, true),
                "confirmed fresh transport must suppress SendFull even without a frontier or persistence record"
            );
        }
    }

    #[test]
    fn fresh_resolution_is_exact_sequence_and_does_not_suppress_neighbors() {
        let metrics = Arc::new(RelayMetrics::default());
        metrics.record_terminal_outcome_for_test(
            50,
            DeliveryOutcome::FreshDelivered {
                committed_to: None,
                persistence_recorded: false,
            },
        );
        metrics.record_terminal_outcome_for_test(51, DeliveryOutcome::NotDelivered);

        assert!(matches!(
            session_bound_relay_ack_snapshot_outcome(Some(&target(metrics.clone(), 50))),
            Some(SessionBoundRelayAckOutcome::FreshDelivered { .. })
        ));
        let neighbor = session_bound_relay_ack_snapshot_outcome(Some(&target(metrics, 51)))
            .expect("neighbor resolution");
        assert_eq!(neighbor, SessionBoundRelayAckOutcome::NotDelivered);
        assert!(watcher_should_direct_send_after_session_bound_ack(
            true, neighbor, true
        ));
    }
}

mod inflight_sink_marker_gate {
    use super::super::{WatcherTerminalResendAction, watcher_terminal_resend_action_gated};
    use crate::services::discord::turn_finalizer::TurnKey;
    use crate::services::discord::{
        DeliveryLeaseCell, DeliveryLeaseKey, LeaseHolder, LeaseOutcome, LeaseSnapshot,
    };
    use serenity::model::id::ChannelId;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    const START: u64 = 100;
    const END: u64 = 200;
    const COMMITTED_BELOW_END: u64 = 100;

    fn fixture(channel: u64) -> (DeliveryLeaseCell, DeliveryLeaseKey, Arc<AtomicU64>) {
        let ch = ChannelId::new(channel);
        let now = Arc::new(AtomicU64::new(0));
        let turn = DeliveryLeaseKey::from(TurnKey::new(ch, 9, 0));
        (
            DeliveryLeaseCell::with_clock_for_test(ch, Arc::clone(&now)),
            turn,
            now,
        )
    }

    fn action(snap: &LeaseSnapshot) -> WatcherTerminalResendAction {
        watcher_terminal_resend_action_gated(snap, COMMITTED_BELOW_END, START, END)
    }

    #[test]
    fn committed_sink_below_end_sends_full_regardless_of_label() {
        let (_, key, _) = fixture(7201);
        let snap = LeaseSnapshot::Committed {
            holder: LeaseHolder::Sink,
            key,
            start: START,
            end: END,
            outcome: LeaseOutcome::Delivered,
        };
        assert_eq!(action(&snap), WatcherTerminalResendAction::SendFull);
    }

    #[test]
    fn dead_sink_marker_reclaimed_then_resent_no_blackhole() {
        let (cell, turn, now) = fixture(7202);
        let take = |holder, deadline| cell.acquire(turn.clone(), holder, START, END, deadline);
        assert!(take(LeaseHolder::Sink, 10).is_some());
        assert_eq!(
            action(&cell.read()),
            WatcherTerminalResendAction::WaitInFlight
        );
        now.store(10, Ordering::Release);
        assert_eq!(action(&cell.read()), WatcherTerminalResendAction::SendFull);
        assert!(take(LeaseHolder::Watcher { instance_id: 1 }, 20).is_some());
    }

    #[test]
    fn reclaim_then_late_sink_commit_cannot_corrupt_lease() {
        let (cell, turn, now) = fixture(7203);
        let take = |holder, deadline| cell.acquire(turn.clone(), holder, START, END, deadline);
        let sink = take(LeaseHolder::Sink, 10).unwrap();
        now.store(10, Ordering::Release);
        let watcher = take(LeaseHolder::Watcher { instance_id: 1 }, 20).unwrap();
        assert!(!cell.commit(sink, LeaseOutcome::Delivered));
        assert!(!cell.release(sink));
        assert!(cell.commit(watcher, LeaseOutcome::Delivered));
    }
}

/// Korean is ~3 UTF-8 bytes per character, so the old `relay_text.len() >
/// DISCORD_MSG_LIMIT` byte check in
/// `watcher_should_send_ordered_new_chunks_for_terminal_fallback` fired at ~667
/// characters and routed a single-message answer down the ordered-chunk
/// fallback instead of the in-place edit. (It did not split the body:
/// `split_message` already counts characters and returns one chunk here.)
/// The predicate must count characters, like `split_message` does. (The
/// `#3089` A0 characterization in
/// `tmux_watcher/tests.rs` is ASCII-only, where the byte and character counts
/// agree, so it cannot see this.)
#[test]
fn korean_answer_under_the_character_limit_stays_one_message() {
    use super::watcher_should_send_ordered_new_chunks_for_terminal_fallback as should_send;

    let body = "한".repeat(900);
    assert!(
        body.len() > crate::domain::message_split::DISCORD_MSG_LIMIT,
        "2700 bytes, over the byte limit"
    );
    assert!(!should_send(true, &body));

    let overflowing = "한".repeat(2100);
    assert!(should_send(true, &overflowing));
    assert!(!should_send(false, &overflowing));
}

/// #3579: the `NotAttempted` vs `MissingTarget` sentinel split. `NotAttempted`
/// is the watcher-owned NON-attempt (the ack-wait block was skipped); it must
/// stay DISTINCT from the genuine `MissingTarget` failure (the ack-wait ran but
/// had no target) so the flight recorder / metrics can exclude the former as
/// benign — yet both must fold to the SAME resend decision so delivery behavior
/// is unchanged.
mod not_attempted_sentinel {
    use super::super::SessionBoundRelayAckOutcome;

    /// The watcher-owned non-attempt sentinel is a DISTINCT enum value from the
    /// real `MissingTarget` failure — they must never compare equal, or the
    /// recorder's benign-vs-failure classification collapses (#3579 regression).
    #[test]
    fn not_attempted_is_distinct_from_missing_target() {
        assert_ne!(
            SessionBoundRelayAckOutcome::NotAttempted,
            SessionBoundRelayAckOutcome::MissingTarget,
            "the benign non-attempt must not equal the real target-none failure"
        );
        // The Debug labels the flight recorder logs as `frame_ack_outcome` must
        // also differ, so log-grep / audit aggregation can tell them apart.
        assert_ne!(
            format!("{:?}", SessionBoundRelayAckOutcome::NotAttempted),
            format!("{:?}", SessionBoundRelayAckOutcome::MissingTarget),
        );
        assert_eq!(
            format!("{:?}", SessionBoundRelayAckOutcome::NotAttempted),
            "NotAttempted"
        );
    }
}

#[test]
fn relay_slot_guard_releases_on_drop() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Simulate a watcher acquiring the slot (CAS 0 -> non-zero token).
    let slot = Arc::new(AtomicU64::new(0));
    slot.store(42, Ordering::Release);
    {
        let _guard = RelaySlotGuard::new(slot.clone());
        assert_eq!(slot.load(Ordering::Acquire), 42, "slot held inside scope");
    }
    // #2840: dropping without an explicit release (panic / `?` / abort) must
    // still free the slot so a replacement watcher is not wedged.
    assert_eq!(slot.load(Ordering::Acquire), 0, "Drop released the slot");
}
