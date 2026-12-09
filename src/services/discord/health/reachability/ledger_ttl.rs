//! The reachability ledger's time-to-live (#5942): the TTL, the last-commit
//! clock, and the conditions that must ALL hold before a ledger that outlived
//! its producer may be expired. Produces an age, never a verdict, and removes
//! nothing; expiry is recomputed every tick, so a returning producer
//! un-expires its channel with no state to undo.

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

/// How long this ledger has been abandoned, or `None` if it has not been. The
/// TTL is the detection; every other condition guards against over-expiry:
///
/// 1. execution owner positively witnessed ABSENT (`Unwitnessed` is not a finding);
/// 2. the ledger owes nothing — outstanding bytes stay a delivery failure;
/// 3. no placeholder outstanding for this channel;
/// 4. no rowless active turn;
/// 5. transcript not positively alive, so expiry never preempts the ladder;
/// 6. commit time known AND older than [`LEDGER_OBSERVATION_TTL_SECS`].
pub(in crate::services::discord) fn expired_without_a_producer(
    inputs: &ReachabilityInputs<'_>,
    ledger: &ReachabilityLedger,
) -> Option<u64> {
    if !matches!(inputs.executor, ExecutorWitness::Absent) {
        return None;
    }
    if !ledger.live_obligations().is_empty() {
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
