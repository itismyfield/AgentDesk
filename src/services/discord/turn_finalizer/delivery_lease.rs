//! #3479 r9 — delivery-lease handler split out of `turn_finalizer.rs`.
//!
//! PURE MOVE (no logic change): the three dormant `DeliveryLeaseCell`
//! handler wrappers (`handle_acquire_delivery` / `handle_commit_delivery` /
//! `handle_release_delivery`) and their state-machine unit tests. The parent
//! re-imports the handlers (`use self::delivery_lease::{...}`) so the actor
//! call sites stay byte-identical.

use super::*;

// #3041 §2-§3 — delivery-lease handlers: thin wrappers over the
// `DeliveryLeaseCell` state machine (mod.rs), run in the actor task. DORMANT
// after the R2 revert (the watcher works the cell INLINE); kept + unit-tested
// for the sink/bridge wiring (P1-2..).

/// CAS-acquire for `(key, [start,end))` on behalf of `holder`. #3041, dormant
/// in the non-test build (the watcher acquires the cell directly, B4).
#[allow(dead_code)] // #3041: AcquireDelivery actor arm dormant until sink/bridge wiring.
pub(super) fn handle_acquire_delivery(
    lease: &DeliveryLeaseCell,
    key: DeliveryLeaseKey,
    holder: LeaseHolder,
    start: u64,
    end: u64,
    deadline_ms: u64,
) -> bool {
    lease.try_acquire(key, holder, start, end, deadline_ms)
}

/// Three-way commit; full `(holder, key, [start,end))` mismatch = no-op. #3041
/// P1-1: a successful `Delivered` commit advances the channel's
/// `confirmed_end_offset` watermark to `end` (§5.2), gated on the lease having
/// actually committed (so a rejected stale/duplicate commit never touches the
/// offset) and via `advance_watcher_confirmed_end`'s monotonic CAS (never a
/// double-advance). `NotDelivered`/`Unknown` never advance: an ambiguous
/// terminal must not claim bytes as delivered.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_commit_delivery(
    lease: &DeliveryLeaseCell,
    key: DeliveryLeaseKey,
    holder: LeaseHolder,
    start: u64,
    end: u64,
    outcome: LeaseOutcome,
    provider: &ProviderKind,
    tmux_session_name: &str,
    shared: &SharedData,
) -> bool {
    let committed = lease.commit(holder, key.clone(), start, end, outcome);
    // `mod tmux` is `#[cfg(unix)]`; non-unix commits the lease without an
    // advance and consumes the otherwise-unused unix-only params.
    #[cfg(unix)]
    if committed && outcome == LeaseOutcome::Delivered {
        crate::services::discord::tmux::advance_watcher_confirmed_end(
            shared,
            provider,
            key.channel_id(),
            tmux_session_name,
            end,
            "src/services/discord/turn_finalizer.rs:commit_delivery_advance",
        );
    }
    #[cfg(not(unix))]
    let _ = (shared, provider, tmux_session_name);
    committed
}

/// Compare-and-release; full `(holder, key, [start,end))` match only. #3041.
#[allow(dead_code)] // #3041 P1-0: dormant, wired in P1-1..
pub(super) fn handle_release_delivery(
    lease: &DeliveryLeaseCell,
    key: DeliveryLeaseKey,
    holder: LeaseHolder,
    start: u64,
    end: u64,
) -> bool {
    lease.release(holder, key, start, end)
}

#[cfg(test)]
mod tests {
    use crate::services::discord::{
        DeliveryLeaseCell, DeliveryLeaseKey, LeaseHolder, LeaseOutcome, LeaseSnapshot,
    };
    use serenity::model::id::ChannelId;

    fn cell() -> DeliveryLeaseCell {
        DeliveryLeaseCell::new(ChannelId::new(42))
    }

    fn key(channel_id: ChannelId, user_msg_id: u64, generation: u64) -> DeliveryLeaseKey {
        DeliveryLeaseKey::new(
            channel_id,
            generation,
            user_msg_id,
            Some("2026-07-03 06:00:00"),
            Some(0),
        )
    }

    fn id0_key(channel_id: ChannelId, started_at: &str, start_offset: u64) -> DeliveryLeaseKey {
        DeliveryLeaseKey::new(channel_id, 0, 0, Some(started_at), Some(start_offset))
    }

    #[test]
    fn id0_turns_with_distinct_start_offsets_have_distinct_lease_identities() {
        let ch = ChannelId::new(42);
        let holder = LeaseHolder::Sink;
        let turn_a = id0_key(ch, "2026-07-03 06:00:00", 0);
        let turn_b = id0_key(ch, "2026-07-03 06:00:00", 128);
        assert_ne!(turn_a, turn_b);

        let c = cell();
        assert!(c.try_acquire(turn_a.clone(), holder, 0, 64, 10));
        assert!(c.reclaim_if_expired(10));
        assert!(c.try_acquire(turn_b.clone(), holder, 0, 64, 1_000));

        assert!(!c.commit(holder, turn_a.clone(), 0, 64, LeaseOutcome::Delivered));
        assert!(!c.release(holder, turn_a, 0, 64));
        assert!(matches!(
            c.read(),
            LeaseSnapshot::Leased { key, .. } if key == turn_b
        ));
        assert!(c.commit(holder, turn_b.clone(), 0, 64, LeaseOutcome::Delivered));
        assert!(c.release(holder, turn_b, 0, 64));
    }

    #[rustfmt::skip]
    #[test]
    fn same_key_range_stale_bridge_attempt_cannot_touch_successor() {
        let c = cell(); let t = key(ChannelId::new(7), 400, 0);
        let stale = LeaseHolder::Bridge { attempt_id: 41 }; let successor = LeaseHolder::Bridge { attempt_id: 42 };
        assert!(c.try_acquire(t.clone(), stale, 0, 12, 10)); assert!(c.reclaim_if_expired(10));
        assert!(c.try_acquire(t.clone(), successor, 0, 12, 1_000));
        assert!(!c.renew(stale, t.clone(), 2_000)); assert!(!c.commit(stale, t.clone(), 0, 12, LeaseOutcome::Delivered));
        assert!(!c.release(stale, t.clone(), 0, 12));
        match c.read() {
            LeaseSnapshot::Leased { holder, key, start, end, .. } => { assert_eq!(holder, successor); assert_eq!(key, t); assert_eq!((start, end), (0, 12)); }
            other => panic!("successor lease must survive stale bridge attempt, got {other:?}"),
        }
        assert!(c.renew(successor, t.clone(), 2_000)); assert!(c.commit(successor, t.clone(), 0, 12, LeaseOutcome::Delivered));
        assert!(c.release(successor, t, 0, 12)); assert!(matches!(c.read(), LeaseSnapshot::Unleased));
    }
}
