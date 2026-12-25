use std::time::Instant;

use poise::serenity_prelude::ChannelId;

use crate::services::turn_orchestrator::MAX_INTERVENTIONS_PER_CHANNEL;

use super::super::SharedData;

const CATCH_UP_RETRY_QUEUE_THRESHOLD: usize = MAX_INTERVENTIONS_PER_CHANNEL / 2;
pub const CATCH_UP_RETRY_FETCH_FAILURE_LIMIT: u8 = 4;
pub const CATCH_UP_RETRY_DEFERRED_REARM_LIMIT: u8 = 8;

const HOLD_TTL: std::time::Duration = std::time::Duration::from_secs(86_400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatchUpRetryState {
    pub checkpoint: u64,
    pub fetch_failures: u8,
    pub deferred_rearms: u8,
    pub armed_at: Instant,
    pub phase2_range: Option<(u64, u64)>,
}

impl CatchUpRetryState {
    pub fn is_exhausted_hold(self) -> bool {
        self.deferred_rearms > CATCH_UP_RETRY_DEFERRED_REARM_LIMIT
    }

    pub fn hold_expired_at(self, now: Instant) -> bool {
        self.is_exhausted_hold() && now.saturating_duration_since(self.armed_at) >= HOLD_TTL
    }

    pub fn new_at(checkpoint: u64, armed_at: Instant) -> Self {
        Self {
            checkpoint,
            fetch_failures: 0,
            deferred_rearms: 0,
            armed_at,
            phase2_range: None,
        }
    }

    pub fn after_fetch_failure(self) -> Option<Self> {
        let fetch_failures = self.fetch_failures.saturating_add(1);
        (fetch_failures <= CATCH_UP_RETRY_FETCH_FAILURE_LIMIT).then_some(Self {
            checkpoint: self.checkpoint,
            fetch_failures,
            deferred_rearms: self.deferred_rearms,
            armed_at: self.armed_at,
            phase2_range: self.phase2_range,
        })
    }

    pub fn after_deferred_rearm(self, checkpoint: u64) -> Option<Self> {
        let deferred_rearms = self.deferred_rearms.saturating_add(1);
        (deferred_rearms <= CATCH_UP_RETRY_DEFERRED_REARM_LIMIT).then_some(Self {
            checkpoint,
            fetch_failures: self.fetch_failures,
            deferred_rearms,
            armed_at: self.armed_at,
            phase2_range: self.phase2_range,
        })
    }
}

pub(in crate::services::discord) fn should_trigger_catch_up_retry(queue_len: usize) -> bool {
    queue_len <= CATCH_UP_RETRY_QUEUE_THRESHOLD
}

pub fn take_catch_up_retry_checkpoint_after_queue_drain(
    shared: &SharedData,
    channel_id: ChannelId,
    queue_len_after: usize,
) -> Option<CatchUpRetryState> {
    if !should_trigger_catch_up_retry(queue_len_after) {
        return None;
    }
    if !shared
        .catch_up_retry_pending
        .get(&channel_id)
        .is_some_and(|state| !state.is_exhausted_hold())
    {
        return None;
    }
    let mut slot = shared
        .catch_up_scan_in_progress
        .entry(channel_id)
        .or_insert((false, None));
    if slot.0 || slot.1.is_some() {
        return None;
    }
    let retry = shared
        .catch_up_retry_pending
        .remove_if(&channel_id, |_, state| !state.is_exhausted_hold())
        .map(|(_, state)| state);
    slot.1 = retry;
    drop(slot);
    if retry.is_none() {
        shared
            .catch_up_scan_in_progress
            .remove_if(&channel_id, |_, slot| !slot.0 && slot.1.is_none());
    }
    retry
}
