use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use tokio::time::Instant;

use crate::services::discord::relay_health::{
    RelayHealthSnapshot, RelayStallClassifier, RelayStallState,
};
use crate::services::tui_o::writer::progress::{self, ChannelProgress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum OWitness {
    Unwitnessed,
    Seen {
        debt: usize,
        unsealed: bool,
        still_secs: u64,
    },
}

static STILL_SINCE: Mutex<Option<HashMap<u64, (u64, Instant)>>> = Mutex::new(None);

pub(in crate::services::discord) fn o_owns(channel: u64) -> bool {
    crate::services::tui_o::cutover::boot_ownership()
        .into_iter()
        .any(|(id, _, candidate)| id == channel && candidate.is_some_and(|c| c.peek().owned()))
}

pub(in crate::services::discord) fn classify_relay_stall(
    relay_health: &RelayHealthSnapshot,
) -> RelayStallState {
    if !o_owns(relay_health.channel_id) {
        return RelayStallClassifier::classify(relay_health);
    }
    RelayStallClassifier::classify(&RelayHealthSnapshot {
        desynced: false,
        ..relay_health.clone()
    })
}

pub(in crate::services::discord) fn observe(channel: u64) -> Option<OWitness> {
    if !o_owns(channel) {
        return None;
    }
    Some(witness_at(channel, progress::read(channel), Instant::now()))
}

fn witness_at(channel: u64, position: Option<ChannelProgress>, now: Instant) -> OWitness {
    let Some(position) = position else {
        return OWitness::Unwitnessed;
    };
    let mut guard = STILL_SINCE.lock().unwrap_or_else(PoisonError::into_inner);
    let entry = guard
        .get_or_insert_with(HashMap::new)
        .entry(channel)
        .or_insert((position.serial, now));
    if entry.0 != position.serial {
        *entry = (position.serial, now);
    }
    OWitness::Seen {
        debt: position.debt,
        unsealed: position.unsealed,
        still_secs: now.saturating_duration_since(entry.1).as_secs(),
    }
}

#[cfg(test)]
pub(super) fn witness_for_tests(
    channel: u64,
    position: Option<ChannelProgress>,
    now: Instant,
) -> OWitness {
    witness_at(channel, position, now)
}
