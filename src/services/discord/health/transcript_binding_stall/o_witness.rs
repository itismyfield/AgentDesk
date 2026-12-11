//! O's side of the stall verdicts. When O posts a channel's TUI body, the Legacy inflight row,
//! capture offsets and watcher frontier say nothing about delivery; O's own position does.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use tokio::time::Instant;

use crate::services::discord::relay_health::{
    RelayHealthSnapshot, RelayStallClassifier, RelayStallState,
};
use crate::services::discord::turn_evidence::Delivery;
#[cfg(test)]
use crate::services::tui_o::writer::progress::{self, ChannelProgress};

/// What health can see of the actor that posts an O-owned channel's body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum OWitness {
    /// O owns the channel, but no running actor published a position.
    Unwitnessed,
    /// The actor's latest position, and how long its ledger serial has stood still as this
    /// process saw it. A position first seen now has stood still for zero seconds.
    Seen {
        debt: usize,
        unsealed: bool,
        still_secs: u64,
    },
}

/// The serial each channel last showed and when this process first saw it there.
type Serial = (u64, u64);
static STILL_SINCE: Mutex<Option<HashMap<u64, (Serial, Instant)>>> = Mutex::new(None);

/// The relay stall state recovery acts on. O posts an owned channel's body while the watcher
/// frontier stays put, so that lag is no dead relay; O's own stall verdict judges the turn.
pub(in crate::services::discord) fn classify_relay_stall(
    relay_health: &RelayHealthSnapshot,
) -> RelayStallState {
    if !crate::services::discord::turn_evidence::o_owns(relay_health.channel_id) {
        return RelayStallClassifier::classify(relay_health);
    }
    // `desynced` feeds only the watcher-relay branch; every other state classifies as it would.
    RelayStallClassifier::classify(&RelayHealthSnapshot {
        desynced: false,
        ..relay_health.clone()
    })
}

pub(super) fn observe(channel: u64, delivery: Option<&Delivery>) -> OWitness {
    let Some(delivery) = delivery else {
        return OWitness::Unwitnessed;
    };
    OWitness::Seen {
        debt: delivery.debt,
        unsealed: delivery.unsealed,
        still_secs: still_secs(channel, (delivery.actor, delivery.serial), Instant::now())
            .min(delivery.idle_secs),
    }
}

fn still_secs(channel: u64, serial: Serial, now: Instant) -> u64 {
    let mut guard = STILL_SINCE.lock().unwrap_or_else(PoisonError::into_inner);
    let entry = guard
        .get_or_insert_with(HashMap::new)
        .entry(channel)
        .or_insert((serial, now));
    if entry.0 != serial {
        *entry = (serial, now);
    }
    now.saturating_duration_since(entry.1).as_secs()
}

/// Makes `channel`'s position at `serial` look first seen `secs` ago, as a long-running
/// process would have seen it.
#[cfg(test)]
pub(in crate::services::discord) fn backdate_for_tests(channel: u64, serial: u64, secs: u64) {
    let actor = progress::read_position(channel).map_or(0, |position| position.actor);
    let since = Instant::now()
        .checked_sub(std::time::Duration::from_secs(secs))
        .expect("process clock covers the backdate");
    let mut guard = STILL_SINCE.lock().unwrap_or_else(PoisonError::into_inner);
    guard
        .get_or_insert_with(HashMap::new)
        .insert(channel, ((actor, serial), since));
}

#[cfg(test)]
pub(super) fn witness_for_tests(
    channel: u64,
    position: Option<ChannelProgress>,
    now: Instant,
) -> OWitness {
    let Some(position) = position else {
        return OWitness::Unwitnessed;
    };
    let actor = progress::read_position(channel).map_or(0, |position| position.actor);
    OWitness::Seen {
        debt: position.debt,
        unsealed: position.unsealed,
        still_secs: still_secs(channel, (actor, position.serial), now),
    }
}
