//! Ledger time-to-live: when a ledger that outlived its producer may expire. Produces an age,
//! never a verdict, removes nothing, and is recomputed every tick.

use super::super::session_enrichment::ExecutorWitness;
use super::composite::{ReachabilityInputs, RowlessTurn, TranscriptLiveness, age_secs};
use super::ledger::ReachabilityLedger;
use super::observation::REACHABILITY_OBSERVATION_INTERVAL_SECS;

/// Consecutive observation ticks a ledger may miss before it is treated as
/// having outlived its producer, counted in ticks of
/// [`REACHABILITY_OBSERVATION_INTERVAL_SECS`] rather than wall time.
pub(in crate::services::discord) const LEDGER_OBSERVATION_TTL_TICKS: u64 = 20;

/// How long a ledger may go unobserved before it is treated as having outlived
/// its producer. Derived from the observation cadence, not from a delivery bound.
pub(in crate::services::discord) const LEDGER_OBSERVATION_TTL_SECS: u64 =
    LEDGER_OBSERVATION_TTL_TICKS * REACHABILITY_OBSERVATION_INTERVAL_SECS;

/// Published `reason` for an expired entry. Not a `ReachabilityUnknownReason`:
/// expiry must not inherit `Unknown`'s polarity.
pub(in crate::services::discord) const EXPIRED_REASON: &str = "ledger_unobserved_past_ttl";

/// How long this ledger has been abandoned: owner witnessed absent, nothing owed, no placeholder,
/// no rowless turn, transcript not alive, and a known commit older than the TTL.
pub(in crate::services::discord) fn expired_without_a_producer(
    inputs: &ReachabilityInputs<'_>,
    ledger: &ReachabilityLedger,
) -> Option<u64> {
    if !matches!(inputs.executor, ExecutorWitness::Absent) {
        return None;
    }
    if !ledger.live_obligations().is_empty() || !inputs.receipts.no_pending_delivery() {
        return None;
    }
    if inputs.placeholder_present || inputs.rowless_turn != RowlessTurn::None {
        return None;
    }
    if matches!(
        inputs.transcript,
        TranscriptLiveness::Resolved { alive: true, .. }
    ) {
        return None;
    }
    let observed_at_epoch_ms = inputs.ledger_observed_at_epoch_ms?;
    // `age_secs` saturates, so a commit time in the future reads as age 0 and
    // expires nothing — the direction a clock skew must fail in.
    let unobserved_for_secs = age_secs(inputs.now_epoch_ms, observed_at_epoch_ms);
    (unobserved_for_secs > LEDGER_OBSERVATION_TTL_SECS).then_some(unobserved_for_secs)
}
