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

/// #3151: the deterministic decision seam for the in-flight sink-delivery
/// marker gate (`watcher_terminal_resend_action_gated`). Table-drives the gate
/// over every lease-snapshot variant and asserts the reclaim side-effect flag.
/// The decision fn is PURE (no cell mutation) so the side effect is testable in
/// isolation; the integration tests below exercise the actual `reclaim_if_expired`.
mod inflight_sink_marker_gate {
    use super::super::{
        WatcherTerminalResendAction, watcher_terminal_resend_action_gated,
    };
    use crate::services::discord::turn_finalizer::TurnKey;
    use crate::services::discord::{
        DeliveryLeaseCell, DeliveryLeaseKey, LeaseHolder, LeaseOutcome, LeaseSnapshot, lease_now_ms,
    };
    use serenity::model::id::ChannelId;

    const START: u64 = 100;
    const END: u64 = 200;
    // `committed < end` so the underlying reconciliation would choose SendFull.
    const COMMITTED_BELOW_END: u64 = 100;
    const NOW: u64 = 50_000;

    fn turn() -> DeliveryLeaseKey {
        DeliveryLeaseKey::from(TurnKey::new(ChannelId::new(7201), 9, 0))
    }

    /// #3159 BUG 1 belt-and-suspenders: even a Delivered-labelled commit with
    /// committed < end (which the fixed producer no longer emits, since Delivered
    /// is committed only after a real advance) re-sends — the committed offset is
    /// the SOLE delivered-test, not the outcome label. No black-hole regardless.
    #[test]
    fn committed_sink_below_end_sends_full_regardless_of_label() {
        let snap = LeaseSnapshot::Committed {
            holder: LeaseHolder::Sink,
            key: turn(),
            start: START,
            end: END,
            outcome: LeaseOutcome::Delivered,
        };
        let (action, reclaim) =
            watcher_terminal_resend_action_gated(&snap, COMMITTED_BELOW_END, START, END, NOW);
        assert_eq!(action, WatcherTerminalResendAction::SendFull);
        assert!(!reclaim);
    }

    /// (b) Integration: a DEAD/STALE sink marker on a real cell is reclaimed by
    /// the gate's `reclaim_if_expired` side effect, then the watcher re-acquires
    /// and SendFulls — NO black-hole. Drives the actual cell, not just the flag.
    #[test]
    fn dead_sink_marker_reclaimed_then_resent_no_blackhole() {
        let ch = ChannelId::new(7202);
        let cell = DeliveryLeaseCell::new(ch);
        let sink_turn = DeliveryLeaseKey::from(TurnKey::new(ch, 9, 0));
        let now = lease_now_ms();
        let deadline = now.saturating_add(10);
        // Sink set the marker then "died" (no heartbeat renews it).
        assert!(cell.try_acquire(sink_turn.clone(), LeaseHolder::Sink, START, END, deadline));

        // The gate, observed at a time PAST the deadline, decides reclaim+SendFull.
        let past = deadline.saturating_add(1);
        let snap = cell.read();
        let (action, reclaim) =
            watcher_terminal_resend_action_gated(&snap, COMMITTED_BELOW_END, START, END, past);
        assert_eq!(action, WatcherTerminalResendAction::SendFull);
        assert!(reclaim);

        // The caller performs the reclaim → the dead marker clears → a
        // replacement watcher re-acquires and re-delivers (no black-hole).
        assert!(cell.reclaim_if_expired(past));
        assert!(matches!(cell.read(), LeaseSnapshot::Unleased));
        let watcher_turn = DeliveryLeaseKey::from(TurnKey::new(ch, 9, 0));
        assert!(
            cell.try_acquire(
                watcher_turn,
                LeaseHolder::Watcher { instance_id: 1 },
                START,
                END,
                past.saturating_add(10_000),
            ),
            "the reclaimed cell is re-acquirable by the watcher (no black-hole)"
        );
    }

    /// (c) reclaim-races-with-late-sink-success cannot corrupt the lease: after a
    /// dead sink's marker is reclaimed and the watcher re-acquires, the zombie
    /// sink's late `commit`/`release` (full-identity-gated) NO-OP against the
    /// watcher's lease — no wrong-holder advance, no stolen release.
    #[test]
    fn reclaim_then_late_sink_commit_cannot_corrupt_lease() {
        let ch = ChannelId::new(7203);
        let cell = DeliveryLeaseCell::new(ch);
        let sink_turn = DeliveryLeaseKey::from(TurnKey::new(ch, 9, 0));
        let now = lease_now_ms();
        let deadline = now.saturating_add(10);
        assert!(cell.try_acquire(sink_turn.clone(), LeaseHolder::Sink, START, END, deadline));

        // Watcher reclaims the expired sink marker and re-acquires the SAME range.
        let past = deadline.saturating_add(1);
        assert!(cell.reclaim_if_expired(past));
        let watcher_holder = LeaseHolder::Watcher { instance_id: 1 };
        assert!(cell.try_acquire(
            sink_turn.clone(),
            watcher_holder,
            START,
            END,
            past.saturating_add(10_000),
        ));

        // The zombie sink's LATE commit/release target Sink+sink_turn; the cell
        // is now held by the Watcher → both no-op (false). No corruption.
        assert!(
            !cell.commit(
                LeaseHolder::Sink,
                sink_turn.clone(),
                START,
                END,
                LeaseOutcome::Delivered
            ),
            "a late sink commit must NOT act on the watcher's lease"
        );
        assert!(
            !cell.release(LeaseHolder::Sink, sink_turn.clone(), START, END),
            "a late sink release must NOT free the watcher's lease"
        );
        // The watcher's lease is intact and committable by its true holder.
        assert!(cell.commit(
            watcher_holder,
            sink_turn,
            START,
            END,
            LeaseOutcome::Delivered
        ));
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
