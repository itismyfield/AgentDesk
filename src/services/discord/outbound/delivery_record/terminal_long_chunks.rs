use super::{self as dr, WatcherDeliveryTarget};
use crate::services::discord::SharedData;
use poise::serenity_prelude::{ChannelId, MessageId};

/// Lease-captured immutable identity for a watcher terminal delivery commit.
/// Exact receipts still require a matching fresh inflight row; the pinned user
/// message id is used only for post-persist completed-turn settlement.
#[derive(Clone, Copy)]
pub struct WatcherDeliveryIdentity {
    pub generation_mtime_ns: i64,
    pub(in crate::services::discord) lease_reset_incarnation: u64,
    pub(in crate::services::discord) ledger_user_msg_id: Option<u64>,
}

pub fn watcher_delivery_identity(
    source_generation_mtime_ns: i64,
    source_reset_incarnation: u64,
    lease_key: Option<&crate::services::discord::DeliveryLeaseKey>,
) -> WatcherDeliveryIdentity {
    WatcherDeliveryIdentity {
        generation_mtime_ns: source_generation_mtime_ns,
        lease_reset_incarnation: source_reset_incarnation,
        ledger_user_msg_id: lease_key
            .map(|key| key.user_msg_id)
            .filter(|user_msg_id| *user_msg_id != 0),
    }
}

pub struct WatcherDeliveryMutation {
    _guard: crate::services::discord::RelayFrontierMutationGuard,
    identity: WatcherDeliveryIdentity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardedWatcherDeliveryResult {
    Persisted,
    AdvancedWithoutProof,
    LandedStale,
    LandedUnrecorded,
}

pub(in crate::services::discord) struct WatcherTerminalDeliveryProof {
    pub(in crate::services::discord) anchor_msg_id: Option<MessageId>,
    pub(in crate::services::discord) raw_body: String,
}

/// Admit a delivery epilogue for the captured source identity.
///
/// #4911 R10: the returned guard is an admission counter, not mutual exclusion —
/// it keeps a frontier RESET from rewinding underneath an in-flight delivery, and
/// nothing more. Two concurrent deliveries are serialized by the record flock in
/// `delivery_record.rs`, not here, so this must not be read as "the epilogue runs
/// atomically". Admission gates on the source incarnation only; a concurrent
/// advance of `committed_offset` is harmless and must not reject a live delivery.
pub fn begin_watcher_delivery_mutation(
    shared: &SharedData,
    channel_id: ChannelId,
    tmux_session_name: &str,
    identity: WatcherDeliveryIdentity,
) -> Option<WatcherDeliveryMutation> {
    if dr::current_generation_mtime_ns(tmux_session_name) != identity.generation_mtime_ns {
        return None;
    }
    let guard = shared.acquire_relay_frontier_mutation_for_incarnation(
        channel_id,
        identity.lease_reset_incarnation,
    )?;
    // Re-read under the guard: a reset can no longer land, so an unchanged
    // generation here holds for the rest of this epilogue.
    (dr::current_generation_mtime_ns(tmux_session_name) == identity.generation_mtime_ns).then_some(
        WatcherDeliveryMutation {
            _guard: guard,
            identity,
        },
    )
}

impl WatcherDeliveryMutation {
    pub fn advance(
        &self,
        target: WatcherDeliveryTarget<'_>,
        end: u64,
        context: &'static str,
    ) -> bool {
        super::advance_watcher_confirmed_end_for_generation(
            target,
            end,
            self.identity.generation_mtime_ns,
            context,
        )
    }

    pub fn persist(
        self,
        target: WatcherDeliveryTarget<'_>,
        range: (u64, u64),
        terminal_anchor_msg_id: Option<u64>,
        delivered_body: &str,
    ) -> bool {
        let WatcherDeliveryTarget {
            shared,
            provider,
            channel_id,
            tmux_session_name,
        } = target;
        dr::record_watcher_terminal_delivery(
            shared,
            provider,
            channel_id,
            tmux_session_name,
            dr::WatcherDeliveryRecordAuthority {
                lease_reset_incarnation: self.identity.lease_reset_incarnation,
                generation_mtime_ns: self.identity.generation_mtime_ns,
                ledger_user_msg_id: self.identity.ledger_user_msg_id,
            },
            range,
            terminal_anchor_msg_id,
            delivered_body,
        )
    }
}

pub(in crate::services::discord) fn advance_watcher_terminal_delivery(
    target: WatcherDeliveryTarget<'_>,
    identity: WatcherDeliveryIdentity,
    end: u64,
) -> GuardedWatcherDeliveryResult {
    let Some(mutation) = begin_watcher_delivery_mutation(
        target.shared,
        target.channel_id,
        target.tmux_session_name,
        identity,
    ) else {
        return GuardedWatcherDeliveryResult::LandedStale;
    };
    if mutation.advance(
        target,
        end,
        "src/services/discord/tmux_watcher/terminal_long_chunks.rs:guarded_watcher_advance_without_proof",
    ) {
        GuardedWatcherDeliveryResult::AdvancedWithoutProof
    } else {
        GuardedWatcherDeliveryResult::LandedStale
    }
}

/// Record only after watcher transport, lease commit, and in-memory advance all
/// succeed. The mutation guard prevents a reset from crossing the lease-time
/// identity snapshot and durable record mutation.
pub fn record_watcher_terminal_delivery(
    target: WatcherDeliveryTarget<'_>,
    identity: WatcherDeliveryIdentity,
    range: (u64, u64),
    last_chunk_anchor_msg_id: Option<u64>,
    delivered_body: &str,
) -> GuardedWatcherDeliveryResult {
    let Some(mutation) = begin_watcher_delivery_mutation(
        target.shared,
        target.channel_id,
        target.tmux_session_name,
        identity,
    ) else {
        tracing::warn!(
            provider = target.provider.as_str(),
            channel_id = target.channel_id.get(),
            range = ?range,
            "watcher frontier reset after delivery lease capture"
        );
        return GuardedWatcherDeliveryResult::LandedStale;
    };
    if !mutation.advance(
        target,
        range.1,
        "src/services/discord/tmux_watcher/terminal_long_chunks.rs:guarded_watcher_advance",
    ) {
        tracing::warn!(
            provider = target.provider.as_str(),
            channel_id = target.channel_id.get(),
            range = ?range,
            "watcher frontier changed before durable record"
        );
        return GuardedWatcherDeliveryResult::LandedStale;
    }
    if mutation.persist(target, range, last_chunk_anchor_msg_id, delivered_body) {
        GuardedWatcherDeliveryResult::Persisted
    } else {
        GuardedWatcherDeliveryResult::LandedUnrecorded
    }
}

/// #5071 T1 S3a: returns the guarded result rather than a bare bool so the caller
/// can both keep its legacy `frontier_committed` decision (via
/// [`legacy_watcher_delivery_committed`]) and journal the honest distinction
/// between a durably recorded delivery and a proof-less advance.
pub(in crate::services::discord) fn commit_legacy_watcher_delivery(
    target: WatcherDeliveryTarget<'_>,
    identity: WatcherDeliveryIdentity,
    range: (u64, u64),
    proof: Option<&WatcherTerminalDeliveryProof>,
) -> GuardedWatcherDeliveryResult {
    proof.map_or_else(
        || advance_watcher_terminal_delivery(target, identity, range.1),
        |proof| {
            record_watcher_terminal_delivery(
                target,
                identity,
                range,
                proof.anchor_msg_id.map(|anchor| anchor.get()),
                &proof.raw_body,
            )
        },
    )
}

/// The legacy frontier-committed predicate, unchanged in meaning: both a durable
/// record and a proof-less advance moved the watermark.
pub(in crate::services::discord) fn legacy_watcher_delivery_committed(
    result: GuardedWatcherDeliveryResult,
) -> bool {
    matches!(
        result,
        GuardedWatcherDeliveryResult::Persisted
            | GuardedWatcherDeliveryResult::AdvancedWithoutProof
    )
}
