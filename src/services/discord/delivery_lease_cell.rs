use super::LeaseToken;
#[cfg(any(test, feature = "test-support"))]
pub use crate::services::discord::health::relay_state::lease::payload_lock_entries_for_test;
pub use crate::services::discord::health::relay_state::lease::{
    DeliveryLeaseCell, LeaseHolder, LeaseOutcome, LeaseSnapshot, assert_payload_not_held,
    lease_now_ms,
};

use super::{ChannelId, DeliveryLeaseKey};
use std::sync::Arc;

// KE owns `DeliveryLeaseKey`, so these constructors hang off the Discord types they read.
impl super::inflight::InflightTurnState {
    #[track_caller]
    pub fn delivery_lease_key(
        &self,
        channel_id: ChannelId,
        generation: u64,
        site: &'static str,
    ) -> DeliveryLeaseKey {
        DeliveryLeaseKey::new_for_site(
            channel_id,
            generation,
            self.user_msg_id,
            Some(&self.started_at),
            self.turn_start_offset,
            site,
        )
    }
}

#[cfg(any(test, feature = "test-support"))]
impl From<super::turn_finalizer::TurnKey> for DeliveryLeaseKey {
    #[track_caller]
    fn from(turn: super::turn_finalizer::TurnKey) -> Self {
        Self::new_for_site(
            turn.channel_id,
            turn.generation,
            turn.user_msg_id,
            None,
            None,
            "delivery_lease_key.turn",
        )
    }
}

impl super::SharedData {
    /// #3041 P1-1: the LIVE per-channel delivery-lease cell, created on first
    /// access alongside the relay coord. The watcher acquires/commits through
    /// this to make terminal delivery + offset advance a single-holder unit
    /// (§5.2). The returned `Arc` is shared across all watcher instances for the
    /// channel so a replacement watcher sees the live holder and skips the
    /// duplicate send (B2).
    pub fn delivery_lease(&self, channel_id: ChannelId) -> Arc<DeliveryLeaseCell> {
        self.tmux_relay_coord(channel_id).delivery_lease.clone()
    }
}

#[cfg(test)]
#[path = "delivery_lease_cell/exact_lease_tests.rs"]
mod exact_lease;
#[cfg(unix)]
pub mod source_epoch_observer;

#[cfg(all(test, unix))]
mod publication_coordinate_tests {
    #[test]
    #[rustfmt::skip]
    fn source_epoch_adopts_once_and_bumps_only_on_witness_change() {
        use crate::services::cluster::stream_relay::{GenerationSourceIdentity, SourceFileIdentity, SourceWitness};
        let session = format!("epoch-observer-{}", uuid::Uuid::new_v4().simple());
        let stamp = |generation_ino, nonce, file_dev, file_ino| super::source_epoch_observer::source_stamp(
            &session,
            SourceWitness { generation: Some(GenerationSourceIdentity::Unix { mtime_ns: 10, dev: 1, ino: generation_ino }), spawn_nonce_hash: Some([nonce; 32]) },
            SourceFileIdentity::Unix { dev: file_dev, ino: file_ino },
        ).expect("complete Unix source identity is stamp-eligible");
        let empty = SourceWitness { generation: None, spawn_nonce_hash: None };
        assert!(super::source_epoch_observer::source_stamp(&session, empty, SourceFileIdentity::Unix { dev: 2, ino: 99 }).is_none());
        assert!(super::source_epoch_observer::source_stamp(&session, SourceWitness { spawn_nonce_hash: Some([1; 32]), ..empty }, SourceFileIdentity::Unavailable).is_none());
        let adopted = stamp(11, 1, 2, 99); assert_eq!(stamp(11, 1, 2, 99).epoch, adopted.epoch);
        let payload_file_changed = stamp(11, 1, 3, 100); assert!(payload_file_changed.epoch > adopted.epoch);
        let generation_changed = stamp(12, 1, 3, 100); assert!(generation_changed.epoch > payload_file_changed.epoch);
        let nonce_changed = stamp(12, 2, 3, 100); assert!(nonce_changed.epoch > generation_changed.epoch);
        super::source_epoch_observer::assert_bounded_cache_eviction();
    }
}

/// #3041 P1-1/P1-2: delivery-lease acquire deadline shared by BOTH the watcher
/// and the bridge terminal-delivery paths. The deadline is a HOLDER-LIVENESS
/// signal, NOT a hard cap on delivery duration — while a send future is in
/// flight the holder keeps the lease alive with a background HEARTBEAT that
/// `renew()`s the deadline every [`DELIVERY_LEASE_HEARTBEAT_MS`]. Because a LIVE
/// holder always re-extends within one interval, a long multi-chunk send (which
/// can exceed any FIXED deadline) is NEVER reclaimed mid-flight; a genuinely
/// DEAD holder stops renewing, so the lease expires and a replacement reclaims
/// it within ~one deadline. Picked as 3× the heartbeat (15s = 3 × 5s): one tick
/// can be skipped entirely and the lease still survives to the next, while
/// dead-holder recovery is ~15s. P1-2 reuses this so the WATCHER and the BRIDGE
/// share one deadline against the one per-channel cell — whoever holds it blocks
/// the other's acquire (cross-actor duplicate prevention).
pub const DELIVERY_LEASE_DEADLINE_MS: u64 = 15_000;

/// #3041 P1-1/P1-2: how often an in-flight holder renews its delivery lease.
/// Must be strictly less than (and a small fraction of)
/// [`DELIVERY_LEASE_DEADLINE_MS`] so a live holder always re-extends before
/// expiry even if one tick is delayed (the deadline is 3× this).
pub(in crate::services::discord) const DELIVERY_LEASE_HEARTBEAT_MS: u64 = 5_000;

pub struct DeliveryLeaseHeartbeat {
    handle: tokio::task::JoinHandle<()>,
}

impl DeliveryLeaseHeartbeat {
    pub fn spawn(cell: std::sync::Arc<DeliveryLeaseCell>, epoch: LeaseToken) -> Self {
        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(
                DELIVERY_LEASE_HEARTBEAT_MS,
            ));
            // Skip the immediate tick `interval` emits at t=0; the acquire just
            // set a fresh deadline, so the first renew is one interval later.
            interval.tick().await;
            loop {
                interval.tick().await;
                let renewed = cell.heartbeat(epoch, DELIVERY_LEASE_DEADLINE_MS);
                if !renewed {
                    // Lease is no longer ours (committed/released/reclaimed):
                    // nothing left to keep alive.
                    break;
                }
            }
        });
        Self { handle }
    }

    /// Stop the heartbeat. Idempotent. Called BEFORE the inline commit so the
    /// renew loop is guaranteed not to race the commit.
    pub(in crate::services::discord) fn stop(self) {
        self.handle.abort();
    }
}

impl Drop for DeliveryLeaseHeartbeat {
    fn drop(&mut self) {
        // Safety net: if the send path returns early / panics before an explicit
        // `stop()`, aborting on drop guarantees the heartbeat cannot outlive the
        // owning holder frame.
        self.handle.abort();
    }
}
