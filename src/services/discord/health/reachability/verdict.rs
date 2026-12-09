//! The `ReachabilityVerdict` type set — 4987 §-1.3b and §4.1. Vocabulary and
//! polarity only: no threshold, no clock read, no I/O. `!= Reachable` ⇒ not
//! GREEN, but `Reachable` additionally needs positive incarnation-alive
//! evidence (§-1.4). `TransportUnknown` grants neither health nor redelivery and
//! alone carries the manual-redelivery ban; no variant grants destructive action.

/// The reachability verdict, 4987 §-1.3b (which extends §4.1 with
/// `TransportUnknown`). Payload fields are the ones 4987 names; they are
/// carried, never interpreted, here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) enum ReachabilityVerdict {
    /// Every obligation in the incarnation range is covered by a confirmed
    /// and committed receipt. 4987 §4.1's zero-obligation case still needs
    /// §-1.4's positive incarnation-alive evidence — "nothing observed" is
    /// never GREEN.
    Reachable,
    /// Unsatisfied obligations passed `warn_bound` but not `fail_bound`.
    Degraded {
        oldest_unsatisfied_age_secs: u64,
        uncovered_ranges: u32,
    },
    /// No receipt, but positive empirical evidence the transport happened
    /// (an unreleased delivery lease, a restart boundary crossed mid-turn, a
    /// live placeholder). 4987 §-1.3b: **not** `Unreachable`; "do not
    /// redeliver by hand".
    TransportUnknown {
        since_secs: u64,
        evidence: TransportUnknownEvidence,
    },
    /// No receipt and no trace of a transport, past `fail_bound`.
    Unreachable {
        oldest_unsatisfied_age_secs: u64,
        uncovered_ranges: u32,
    },
    /// The obligation set could not be produced at all. 4987 §4.1: this is
    /// **not** `Reachable` — an unobservable relay is not a healthy one.
    Unknown {
        reason: ReachabilityUnknownReason,
        since_secs: u64,
    },
    /// The ledger outlived every producer that could ever resolve it (#5942):
    /// no commit for longer than the TTL, execution owner positively
    /// witnessed absent, nothing outstanding. **Not** a health claim — it
    /// withdraws instead of pinning non-GREEN forever; see
    /// [`ReachabilityVerdict::abstains_from_health_polarity`].
    Expired {
        /// Time since the last observation commit.
        unobserved_for_secs: u64,
    },
}

/// Why a `TransportUnknown` believes a transport occurred (4987 §-1.3b).
/// Every variant is an observation of a *trace*, never of a receipt: a
/// receipt would have made the range `Reachable` instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum TransportUnknownEvidence {
    /// A delivery lease for this incarnation was taken and never released.
    UnreleasedDeliveryLease,
    /// The uncovered range spans a dcserver restart boundary (the crash window §-1.3b exists for).
    RestartBoundaryCrossed,
    /// A placeholder for the turn exists while its terminal receipt does not.
    PlaceholderPresent,
}

/// Which of the two obligation states accompanied a not-alive incarnation
/// (#5071 relay-tail S1, I-5): "nothing was ever owed" vs. "something is
/// owed and still inside its grace".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum NotAliveObligationState {
    /// Every obligation retired, or none was ever framed.
    NoneOutstanding,
    /// An obligation is outstanding and younger than the warn bound, so it is
    /// not yet evidence of anything.
    WithinGrace,
}

/// Why the obligation set could not be produced (4987 §4.1). Equality includes
/// `RowlessActiveTurn`'s counts; dedupe on the discriminant, not the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum ReachabilityUnknownReason {
    /// The registry transcript coordinate did not resolve to an existing file.
    TranscriptUnresolved,
    /// No ledger was ever written for this channel — 4987 §-1.4: "not
    /// observed" is not `Reachable`, and no coordinate was ever framed.
    NeverObserved,
    /// No provider owns this channel, so no coordinate can be located.
    ProviderUnresolved,
    /// The ladder resolved and the incarnation is not witnessed alive (the producer is the unknown here, not the transcript).
    IncarnationNotAliveWitnessed(NotAliveObligationState),
    /// Two independently resolved coordinates name different files, or the
    /// file under an established cursor changed identity.
    TranscriptCoordinateDivergence,
    /// The mailbox reports an active turn with no inflight row, carrying what
    /// the coverage sweep saw (#5946 O1).
    ///
    /// **The counts are INCARNATION-scoped and cannot isolate one turn.** Receipt
    /// coverage never subtracts from
    /// [`super::ledger::ReachabilityLedger::live_obligations`], and neither the
    /// ledger nor the receipt index key carries a turn identifier. From the
    /// second turn onward, a turn that framed nothing yet and a turn whose
    /// obligations are all covered both publish `uncovered_ranges: 0`; reading
    /// that as "this turn's answer landed" retires a turn that has not answered.
    /// These are telemetry; `Unknown` grants nothing whatever the payload says.
    RowlessActiveTurn {
        /// Obligations the ledger holds for this INCARNATION. The ledger's own
        /// words are "observed and not yet subtracted", not "undelivered":
        /// covered ones stay in the set.
        incarnation_live_obligations: u32,
        /// Of those, the ones no receipt and no frontier covers.
        uncovered_ranges: u32,
        /// Of those, the ones covered under a generation key with no additional
        /// witness. An incarnation-wide switch, not a per-range property:
        /// `sweep_coverage` is handed `ledger.incarnation.spawn_nonce.is_some()`,
        /// so a nonce-less incarnation sends EVERY covered obligation here.
        unproven_ranges: u32,
    },
    /// The bounded per-tick read hit its cap; see
    /// [`super::tail::TAIL_READ_CAP_BYTES`].
    ReadTruncated,
    /// The receipt store could not be read — a malformed ledger is
    /// `Unknown`, never `Unreachable` (4987 §-1.4 counterexample 7).
    ReceiptStoreUnreadable,
}

impl ReachabilityVerdict {
    /// Whether this verdict permits a GREEN final health verdict — 4987 §4.1.
    pub(in crate::services::discord) fn permits_health(&self) -> bool {
        match self {
            Self::Reachable => true,
            Self::Degraded { .. }
            | Self::TransportUnknown { .. }
            | Self::Unreachable { .. }
            | Self::Unknown { .. }
            // #5942: expiry withdraws the entry; it never promotes it.
            | Self::Expired { .. } => false,
        }
    }

    /// Whether an alarm for this verdict must carry the explicit "do not
    /// redeliver by hand" notice (4987 §-1.3b): `TransportUnknown` only, since
    /// the crash window looks like a loss and is not one.
    pub(in crate::services::discord) fn requires_manual_redelivery_ban_notice(&self) -> bool {
        matches!(self, Self::TransportUnknown { .. })
    }

    /// Whether this verdict withdraws from the health polarity instead of
    /// deciding it (#5942). `Expired` only — a THIRD answer, not a loosening
    /// of [`ReachabilityVerdict::permits_health`]: it loses its vote, not
    /// its non-GREEN status. Spelled as an exhaustive match so a new variant
    /// must claim an answer here before it compiles.
    pub(in crate::services::discord) fn abstains_from_health_polarity(&self) -> bool {
        match self {
            Self::Expired { .. } => true,
            Self::Reachable
            | Self::Degraded { .. }
            | Self::TransportUnknown { .. }
            | Self::Unreachable { .. }
            | Self::Unknown { .. } => false,
        }
    }

    /// The `Unknown` reason, when this is an `Unknown`.
    pub(in crate::services::discord) fn unknown_reason(&self) -> Option<ReachabilityUnknownReason> {
        match self {
            Self::Unknown { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    /// Build an `Unknown`; `since_secs` comes from the caller.
    pub(in crate::services::discord) fn unknown(
        reason: ReachabilityUnknownReason,
        since_secs: u64,
    ) -> Self {
        Self::Unknown { reason, since_secs }
    }
}
