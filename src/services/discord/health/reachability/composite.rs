//! Tier A obligation↔receipt verdict, its health-detail report, and the 4987 §5.1 polarity switch.

use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::config::RelayVerdictSource;
use crate::services::discord::outbound::delivery_record::delivery_record_path;
use crate::services::discord::outbound::receipt_index::{
    CoverageProvenance, ReceiptIndex, ReceiptIndexRead, read_receipt_index_at,
};
use crate::services::discord::relay_health::RelayHealthSnapshot;
use crate::services::provider::ProviderKind;

use super::super::session_enrichment::ExecutorWitness;
use super::coverage::{CoverageProvenanceCounts, CoverageReport};
use super::discovery::TranscriptStat;
use super::divergence::{CoordinateObservation, RowCoordinateDivergence, divergence};
use super::ledger::{
    LedgerIncarnation, LedgerObligation, ReachabilityLedger, ledger_file_exists, ledger_path,
    read_ledger_snapshot_at,
};
use super::ledger_ttl::{EXPIRED_REASON, expired_without_a_producer};
use super::observation::REACHABILITY_OBSERVATION_INTERVAL_SECS;
use super::verdict::{
    NotAliveObligationState, ReachabilityUnknownReason, ReachabilityVerdict,
    TransportUnknownEvidence,
};

/// Obligation age at which composition stops reporting `Reachable`. Chosen,
/// not measured: four ticks of `health::STALL_WATCHDOG_INTERVAL_SECS`, the
/// shortest gap a missing receipt can't still be tick-alignment noise (4987
/// §-1.4 counterexample 6).
const OBLIGATION_WARN_BOUND_SECS: u64 = 120;

/// Obligation age at which composition reports `Unreachable`, unless a
/// transport trace demotes it to `TransportUnknown` (4987 §-1.3b). Chosen,
/// not measured: above the longest single provider turn tolerated before
/// calling a relay lost (4987 §7).
const OBLIGATION_FAIL_BOUND_SECS: u64 = 600;

/// Turn age past which a reconfirmed token-without-row stops passing health
/// (4987 §6.3 row 1): two observation ticks. Deliberately not the stall
/// classifier's `UNPAIRED_ACTIVE_TOKEN_GRACE_SECS` — that one decides when to
/// call the shape stuck, this one how long health may vouch for a turn with
/// no durable row.
pub(in crate::services::discord) const ROWLESS_REACHABILITY_GRACE_SECS: u64 =
    2 * REACHABILITY_OBSERVATION_INTERVAL_SECS;

/// Which tier decided the verdict. Only the in-band tier remains, so the wire
/// value is always `"in_band"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::services::discord) enum RelayVerdictTier {
    InBand,
}

/// The Tier A verdict plus the coverage telemetry its sweep produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) struct RelayVerdict {
    in_band: ReachabilityVerdict,
    coverage: CoverageReport,
}

/// Severity rank used to let a rowless-turn `Unknown` yield to a stronger
/// ladder verdict. Spelled per variant so a reordered enum cannot reorder it.
fn in_band_rank(verdict: &ReachabilityVerdict) -> u8 {
    match verdict {
        // `Expired` claims no loss; `permits_health` is still false for it.
        ReachabilityVerdict::Reachable | ReachabilityVerdict::Expired { .. } => 0,
        ReachabilityVerdict::Degraded { .. } => 1,
        ReachabilityVerdict::TransportUnknown { .. } | ReachabilityVerdict::Unknown { .. } => 2,
        ReachabilityVerdict::Unreachable { .. } => 3,
    }
}

/// Wrap a Tier A verdict with an empty coverage report.
pub(in crate::services::discord) fn compose_relay_verdict(
    in_band: ReachabilityVerdict,
) -> RelayVerdict {
    RelayVerdict {
        in_band,
        coverage: CoverageReport::new(None, None),
    }
}

impl RelayVerdict {
    pub(in crate::services::discord) fn in_band(&self) -> &ReachabilityVerdict {
        &self.in_band
    }

    pub(in crate::services::discord) fn decided_by(&self) -> RelayVerdictTier {
        RelayVerdictTier::InBand
    }

    /// Whether this verdict permits a GREEN health polarity (4987 §4.1).
    pub(in crate::services::discord) fn permits_health(&self) -> bool {
        self.in_band.permits_health()
    }

    /// Whether this verdict withdraws from the health polarity rather than deciding it.
    pub(in crate::services::discord) fn abstains_from_health_polarity(&self) -> bool {
        self.in_band.abstains_from_health_polarity()
    }

    /// Whether an alarm must carry §-1.3b's "do not redeliver by hand" notice.
    pub(in crate::services::discord) fn requires_manual_redelivery_ban_notice(&self) -> bool {
        self.in_band.requires_manual_redelivery_ban_notice()
    }

    /// The wire spelling of the verdict, for the health detail surface.
    pub(in crate::services::discord) fn label(&self) -> &'static str {
        match self.in_band {
            ReachabilityVerdict::Reachable => "reachable",
            ReachabilityVerdict::Degraded { .. } => "degraded",
            ReachabilityVerdict::TransportUnknown { .. } => "transport_unknown",
            ReachabilityVerdict::Unknown { .. } => "unknown",
            ReachabilityVerdict::Unreachable { .. } => "unreachable",
            ReachabilityVerdict::Expired { .. } => "expired",
        }
    }
}

/// The 4987 §4.4 `reachability { verdict, oldest_unsatisfied_age_secs,
/// uncovered_ranges, reason }` object, published in BOTH switch modes —
/// and, through `MailboxHealthSnapshot`, on `GET /api/health/detail`. Every
/// field here is an external wire surface whatever its Rust visibility says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(in crate::services::discord) struct RelayVerdictReport {
    pub verdict: &'static str,
    pub coverage: CoverageReport,
    pub decided_by: RelayVerdictTier,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_unsatisfied_age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncovered_ranges: Option<u32>,
    /// Incarnation-scoped telemetry; [`ReachabilityUnknownReason::RowlessActiveTurn`]
    /// explains why it cannot speak for the current turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incarnation_live_obligations: Option<u32>,
    /// Covered under a generation key with no additional witness; a nonce-less
    /// incarnation reports every covered obligation here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unproven_ranges: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// How long an `expired` entry's ledger went without an observation commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unobserved_for_secs: Option<u64>,
    /// Withdrew from the health polarity instead of deciding it — separate
    /// from `governs_health_polarity` (the §5.1 switch).
    pub health_polarity_abstained: bool,
    /// Whether this value was allowed to change the health polarity of the
    /// entry it sits on. False under `RelayVerdictSource::Structural` and on a channel O owns.
    pub governs_health_polarity: bool,
    /// 4987 §-1.3b's ban notice: don't redeliver a non-GREEN entry by hand.
    pub manual_redelivery_banned: bool,
}

impl RelayVerdictReport {
    pub(in crate::services::discord) fn of(
        verdict: &RelayVerdict,
        governs_health_polarity: bool,
    ) -> Self {
        let mut unobserved_for_secs = None;
        let mut incarnation_live_obligations = None;
        let mut unproven_ranges = None;
        let (oldest_unsatisfied_age_secs, uncovered_ranges, reason) = match verdict.in_band() {
            ReachabilityVerdict::Reachable => (None, None, None),
            ReachabilityVerdict::Expired {
                unobserved_for_secs: unobserved,
            } => {
                unobserved_for_secs = Some(*unobserved);
                (None, None, Some(EXPIRED_REASON))
            }
            ReachabilityVerdict::Degraded {
                oldest_unsatisfied_age_secs,
                uncovered_ranges,
            }
            | ReachabilityVerdict::Unreachable {
                oldest_unsatisfied_age_secs,
                uncovered_ranges,
            } => (
                Some(*oldest_unsatisfied_age_secs),
                Some(*uncovered_ranges),
                None,
            ),
            ReachabilityVerdict::TransportUnknown {
                since_secs,
                evidence,
            } => (
                Some(*since_secs),
                None,
                Some(transport_evidence_str(*evidence)),
            ),
            ReachabilityVerdict::Unknown {
                reason:
                    reason @ ReachabilityUnknownReason::RowlessActiveTurn {
                        incarnation_live_obligations: live,
                        uncovered_ranges: uncovered,
                        unproven_ranges: unproven,
                    },
                since_secs,
            } => {
                incarnation_live_obligations = Some(*live);
                unproven_ranges = Some(*unproven);
                // An age only exists when something is actually held. With
                // nothing held there is no oldest unsatisfied obligation, and
                // publishing `0` would read as one a second old.
                let held = *uncovered + *unproven;
                (
                    (held > 0).then_some(*since_secs),
                    Some(*uncovered),
                    Some(unknown_reason_str(*reason)),
                )
            }
            ReachabilityVerdict::Unknown {
                reason,
                since_secs: _,
            } => (None, None, Some(unknown_reason_str(*reason))),
        };
        Self {
            verdict: verdict.label(),
            coverage: verdict.coverage.clone(),
            decided_by: verdict.decided_by(),
            oldest_unsatisfied_age_secs,
            uncovered_ranges,
            incarnation_live_obligations,
            unproven_ranges,
            reason,
            unobserved_for_secs,
            health_polarity_abstained: verdict.abstains_from_health_polarity(),
            governs_health_polarity,
            manual_redelivery_banned: verdict.requires_manual_redelivery_ban_notice(),
        }
    }
}

/// One published string per `Unknown` reason, so the report says which branch
/// answered.
fn unknown_reason_str(reason: ReachabilityUnknownReason) -> &'static str {
    match reason {
        ReachabilityUnknownReason::TranscriptUnresolved => "transcript_unresolved",
        ReachabilityUnknownReason::NeverObserved => "never_observed",
        ReachabilityUnknownReason::ProviderUnresolved => "provider_unresolved",
        ReachabilityUnknownReason::IncarnationNotAliveWitnessed(
            NotAliveObligationState::NoneOutstanding,
        ) => "incarnation_not_alive_no_obligations",
        ReachabilityUnknownReason::IncarnationNotAliveWitnessed(
            NotAliveObligationState::WithinGrace,
        ) => "incarnation_not_alive_within_grace",
        ReachabilityUnknownReason::TranscriptCoordinateDivergence => {
            "transcript_coordinate_divergence"
        }
        ReachabilityUnknownReason::RowlessActiveTurn { .. } => "rowless_active_turn",
        ReachabilityUnknownReason::ReadTruncated => "read_truncated",
        ReachabilityUnknownReason::ReceiptStoreUnreadable => "receipt_store_unreadable",
    }
}

fn transport_evidence_str(evidence: TransportUnknownEvidence) -> &'static str {
    match evidence {
        TransportUnknownEvidence::UnreleasedDeliveryLease => "unreleased_delivery_lease",
        TransportUnknownEvidence::RestartBoundaryCrossed => "restart_boundary_crossed",
        TransportUnknownEvidence::PlaceholderPresent => "placeholder_present",
    }
}

/// Whether the ledger's incarnation could be read at all, and the §-1.4
/// positive incarnation-alive evidence for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum TranscriptLiveness {
    /// The registry transcript did not resolve, or no observation has ever
    /// run for this channel.
    Unresolved,
    /// Resolved to a file of this length. `alive` is 4987 §-1.4's positive
    /// evidence (file grew since last observation, or the pane was confirmed
    /// idle); both false is never GREEN.
    Resolved { eof: u64, alive: bool },
}

/// A mailbox turn with no inflight row, split at [`ROWLESS_REACHABILITY_GRACE_SECS`].
/// Inside it the rowless shape is the normal turn-boundary window of 4987 §6.3
/// row 1 and takes the obligation ladder; past it the turn is `Unknown` unless
/// the ladder has something stronger to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum RowlessTurn {
    None,
    WithinGrace,
    OutlivedGrace,
}

impl RowlessTurn {
    pub(in crate::services::discord) fn of(health: &RelayHealthSnapshot) -> Self {
        if !(health.unpaired_active_token_reconfirmed
            && health.mailbox_has_cancel_token
            && !health.bridge_inflight_present)
        {
            return Self::None;
        }
        match health.mailbox_turn_age_secs {
            Some(age) if age < ROWLESS_REACHABILITY_GRACE_SECS => Self::WithinGrace,
            // An unreadable turn age cannot place the turn inside the grace.
            _ => Self::OutlivedGrace,
        }
    }
}

/// The Tier A materials one classification consumes; nothing here opens a file.
pub(in crate::services::discord) struct ReachabilityInputs<'a> {
    pub provider: &'a ProviderKind,
    /// Row ↔ independently-resolved coordinate comparison.
    pub divergence: RowCoordinateDivergence,
    /// The durable ledger for this channel, or `None` when unreadable.
    /// `ledger_present` distinguishes "never written" from "will not parse"
    /// (4987 §-1.4 counterexample 7).
    pub ledger: Option<&'a ReachabilityLedger>,
    pub ledger_present: bool,
    /// When the ledger file was last committed; `None` never expires a ledger.
    pub ledger_observed_at_epoch_ms: Option<u64>,
    /// The channel's execution owner; only [`ExecutorWitness::Absent`] can
    /// expire a ledger.
    pub executor: ExecutorWitness,
    /// The receipt projection read.
    pub receipts: &'a ReceiptIndexRead,
    pub transcript: TranscriptLiveness,
    /// The bounded per-tick read did not see the whole tail.
    pub read_truncated: bool,
    /// The mailbox reports an active turn with no in-flight row.
    pub rowless_turn: RowlessTurn,
    /// A placeholder exists for the turn while its terminal receipt does not.
    pub placeholder_present: bool,
    pub now_epoch_ms: u64,
    /// This dcserver process's start time — an obligation first observed
    /// before it spans a restart boundary (4987 §-1.3b's crash window).
    pub process_started_at_epoch_ms: u64,
}

/// What the coverage sweep could and could not retire.
struct CoverageSweep {
    provenance: CoverageProvenanceCounts,
    /// Ages of obligations no receipt and no frontier covers.
    uncovered_ages_secs: Vec<u64>,
    /// Ages of obligations that ARE covered, but under a generation key with no
    /// additional witness. See [`classify_with_coverage`].
    unproven_ages_secs: Vec<u64>,
    /// The oldest obligation that could not be retired, whatever the reason.
    oldest_first_observed_at_epoch_ms: Option<u64>,
}

pub(super) fn age_secs(now_epoch_ms: u64, first_observed_at_epoch_ms: u64) -> u64 {
    now_epoch_ms.saturating_sub(first_observed_at_epoch_ms) / 1_000
}

/// Sweep the live obligations against the receipt projection. The index is
/// clamped to the transcript EOF first (a stale-high frontier would otherwise
/// retire byte ranges that no longer exist). `generation_proven` splits
/// covered obligations in two: a bump failure can let a new incarnation
/// publish its predecessor's `generation_mtime_ns`, so the spawn-nonce
/// witness decides retirable vs. held; [`classify_with_coverage`] caps what a
/// held obligation produces.
fn sweep_coverage(
    obligations: &[LedgerObligation],
    index: Option<ReceiptIndex>,
    provider: &ProviderKind,
    tmux_session_name: &str,
    generation_mtime_ns: i64,
    generation_proven: bool,
    now_epoch_ms: u64,
) -> CoverageSweep {
    let mut sweep = CoverageSweep {
        provenance: CoverageProvenanceCounts::default(),
        uncovered_ages_secs: Vec::new(),
        unproven_ages_secs: Vec::new(),
        oldest_first_observed_at_epoch_ms: None,
    };
    for obligation in obligations {
        let provenance = index.as_ref().and_then(|index| {
            index.coverage_provenance(
                provider,
                tmux_session_name,
                generation_mtime_ns,
                (obligation.start, obligation.end),
            )
        });
        match provenance {
            Some(CoverageProvenance::ExactReceipt) => sweep.provenance.exact_receipt_ranges += 1,
            Some(CoverageProvenance::FrontierPrefix) => {
                sweep.provenance.frontier_prefix_ranges += 1
            }
            Some(CoverageProvenance::Mixed) => sweep.provenance.mixed_ranges += 1,
            None => {}
        }
        let covered = provenance.is_some();
        if covered && generation_proven {
            continue;
        }
        let age = age_secs(now_epoch_ms, obligation.first_observed_at_epoch_ms);
        if covered {
            sweep.unproven_ages_secs.push(age);
        } else {
            sweep.uncovered_ages_secs.push(age);
        }
        sweep.oldest_first_observed_at_epoch_ms = Some(
            sweep
                .oldest_first_observed_at_epoch_ms
                .map_or(obligation.first_observed_at_epoch_ms, |held| {
                    held.min(obligation.first_observed_at_epoch_ms)
                }),
        );
    }
    sweep
}

fn evaluate_reachability(inputs: ReachabilityInputs<'_>) -> (ReachabilityVerdict, CoverageReport) {
    let mut coverage = CoverageReport::new(inputs.ledger, inputs.ledger_observed_at_epoch_ms);
    let verdict = classify_with_coverage(inputs, &mut coverage);
    (verdict, coverage)
}

/// Tier A verdict: divergence, store readability, never-observed, truncation, expiry, transcript,
/// then the obligation ladder; a rowless active turn is graded last and yields to a stronger one.
fn classify_with_coverage(
    inputs: ReachabilityInputs<'_>,
    coverage: &mut CoverageReport,
) -> ReachabilityVerdict {
    if let Some(reason) = inputs.divergence.unknown_reason() {
        return ReachabilityVerdict::unknown(reason, 0);
    }
    if matches!(inputs.receipts, ReceiptIndexRead::Unknown(_))
        || (inputs.ledger.is_none() && inputs.ledger_present)
    {
        coverage.observation_state = "unreadable";
        // 4987 §-1.4 counterexample 7: a store that exists and won't parse is
        // `Unknown`, never `Unreachable` — coverage is unknown, not absent.
        return ReachabilityVerdict::unknown(ReachabilityUnknownReason::ReceiptStoreUnreadable, 0);
    }
    let Some(ledger) = inputs.ledger else {
        coverage.observation_state = "never_observed";
        // Never observed: not `Reachable`, and not an unresolved transcript
        // either — no coordinate was ever framed.
        return ReachabilityVerdict::unknown(ReachabilityUnknownReason::NeverObserved, 0);
    };
    // Every fault arm runs before the timer: a clock must not retire a fault.
    if inputs.read_truncated {
        coverage.observation_state = "lagging";
        return ReachabilityVerdict::unknown(ReachabilityUnknownReason::ReadTruncated, 0);
    }
    // Checked before the transcript arm (a producerless ledger can never pass
    // it), but must not preempt a `Reachable` verdict — `expired_without_a_producer`
    // refuses to expire over §-1.4's positive alive evidence.
    if let Some(unobserved_for_secs) = expired_without_a_producer(&inputs, ledger) {
        coverage.observation_state = "expired";
        return ReachabilityVerdict::Expired {
            unobserved_for_secs,
        };
    }
    let TranscriptLiveness::Resolved { eof, alive } = inputs.transcript else {
        return ReachabilityVerdict::unknown(ReachabilityUnknownReason::TranscriptUnresolved, 0);
    };

    let index = match inputs.receipts {
        ReceiptIndexRead::Ready(index) => Some(index.clone().with_frontier_clamped_to_eof(eof)),
        // A genuinely absent store covers nothing — not a fault.
        ReceiptIndexRead::Absent => None,
        // Already answered above; re-answered rather than `unreachable!` so a
        // guard reorder costs a conservative verdict, not the polling task.
        ReceiptIndexRead::Unknown(_) => {
            return ReachabilityVerdict::unknown(
                ReachabilityUnknownReason::ReceiptStoreUnreadable,
                0,
            );
        }
    };
    let sweep = sweep_coverage(
        ledger.live_obligations(),
        index,
        inputs.provider,
        &ledger.incarnation.tmux_session_name,
        ledger.incarnation.generation_mtime_ns,
        ledger.incarnation.spawn_nonce.is_some(),
        inputs.now_epoch_ms,
    );

    coverage.observation_state = if ledger.cursor_offset > eof || ledger.last_observed_len > eof {
        "unresolved"
    } else if ledger.counters.incomplete_observations > 0 {
        // Cumulative gaps have no resolution witness; reaching EOF cannot
        // prove that skipped records were observed.
        "incomplete"
    } else if ledger.cursor_offset < ledger.last_observed_len || ledger.cursor_offset < eof {
        "lagging"
    } else {
        "current"
    };
    coverage.record(
        &sweep.uncovered_ages_secs,
        &sweep.unproven_ages_secs,
        sweep.provenance.clone(),
    );

    let oldest_uncovered = sweep.uncovered_ages_secs.iter().copied().max();
    let oldest_unproven = sweep.unproven_ages_secs.iter().copied().max();
    let held_ranges = (sweep.uncovered_ages_secs.len() + sweep.unproven_ages_secs.len()) as u32;
    let oldest_held = oldest_uncovered.max(oldest_unproven);

    let ladder = match oldest_held {
        // Every obligation retired, or none was ever framed (4987 §4.1); §-1.4
        // gates this on positive alive evidence, not its absence.
        None => {
            if alive {
                ReachabilityVerdict::Reachable
            } else {
                ReachabilityVerdict::unknown(
                    ReachabilityUnknownReason::IncarnationNotAliveWitnessed(
                        NotAliveObligationState::NoneOutstanding,
                    ),
                    0,
                )
            }
        }
        Some(oldest) if oldest < OBLIGATION_WARN_BOUND_SECS => {
            // 4987 §-1.4 counterexample 6: inside the grace, not yet evidence.
            if alive {
                ReachabilityVerdict::Reachable
            } else {
                ReachabilityVerdict::unknown(
                    ReachabilityUnknownReason::IncarnationNotAliveWitnessed(
                        NotAliveObligationState::WithinGrace,
                    ),
                    oldest,
                )
            }
        }
        Some(oldest) => {
            let past_fail = oldest_uncovered.is_some_and(|age| age >= OBLIGATION_FAIL_BOUND_SECS);
            if !past_fail {
                ReachabilityVerdict::Degraded {
                    oldest_unsatisfied_age_secs: oldest,
                    uncovered_ranges: held_ranges,
                }
            } else {
                // Past `fail_bound` with a genuinely uncovered range: a transport
                // trace demotes to `TransportUnknown` (4987 §-1.3b); without one
                // it's the §-1.4 counterexample 2 true positive.
                match transport_evidence(
                    &sweep,
                    inputs.placeholder_present,
                    inputs.process_started_at_epoch_ms,
                ) {
                    Some(evidence) => ReachabilityVerdict::TransportUnknown {
                        since_secs: oldest,
                        evidence,
                    },
                    None => ReachabilityVerdict::Unreachable {
                        oldest_unsatisfied_age_secs: oldest,
                        uncovered_ranges: held_ranges,
                    },
                }
            }
        }
    };

    // Graded after the sweep so it publishes the coverage it saw. The counts
    // are the INCARNATION's (covered obligations are never subtracted); see
    // `ReachabilityUnknownReason::RowlessActiveTurn`.
    if inputs.rowless_turn != RowlessTurn::OutlivedGrace {
        return ladder;
    }
    let rowless = ReachabilityVerdict::unknown(
        ReachabilityUnknownReason::RowlessActiveTurn {
            incarnation_live_obligations: ledger.live_obligations().len() as u32,
            uncovered_ranges: sweep.uncovered_ages_secs.len() as u32,
            unproven_ranges: sweep.unproven_ages_secs.len() as u32,
        },
        oldest_held.unwrap_or(0),
    );
    // A stuck turn's own prose can age past `fail_bound` only after the turn
    // outlived the grace, so a strictly stronger ladder verdict must win here.
    // An equal-rank verdict carrying the manual redelivery ban also wins, so the
    // rowless reason never strips the duplicate-send warning.
    if in_band_rank(&ladder) > in_band_rank(&rowless)
        || ladder.requires_manual_redelivery_ban_notice()
    {
        ladder
    } else {
        rowless
    }
}

/// Which trace, if any, says the transport happened without a receipt.
///
/// Restart-boundary first: the window §-1.3b was created for (a POST that
/// succeeded, a receipt write that didn't survive the crash), with different
/// alarm wording. A placeholder is the weaker trace — a turn started, not that
/// its bytes reached Discord — so it only answers when the boundary doesn't.
fn transport_evidence(
    sweep: &CoverageSweep,
    placeholder_present: bool,
    process_started_at_epoch_ms: u64,
) -> Option<TransportUnknownEvidence> {
    if sweep
        .oldest_first_observed_at_epoch_ms
        .is_some_and(|first_observed| first_observed < process_started_at_epoch_ms)
    {
        return Some(TransportUnknownEvidence::RestartBoundaryCrossed);
    }
    if placeholder_present {
        return Some(TransportUnknownEvidence::PlaceholderPresent);
    }
    None
}

/// What the live health path knows about one channel when it asks for a
/// composed verdict.
pub(in crate::services::discord) struct RelayVerdictProbe<'a> {
    /// `None` when the health registry could not resolve the provider name —
    /// nothing here is readable without one, so this composes to `Unknown`.
    pub provider: Option<&'a ProviderKind>,
    pub channel_id: u64,
    /// The in-flight row's transcript path, handed to `super::divergence` as a
    /// comparison operand and nothing else (I14).
    pub row_output_path: Option<&'a str>,
    /// The registry's independently resolved transcript path.
    pub registry_output_path: Option<&'a str>,
    /// 4987 §-1.4's second alive witness: pane up with nothing pending, so a
    /// non-growing transcript is idle rather than dead.
    pub pane_idle_confirmed: bool,
    pub rowless_turn: RowlessTurn,
    /// A placeholder message is outstanding for this channel.
    pub placeholder_present: bool,
    /// #5942: caller-owned since establishing it costs a tmux round trip
    /// against a shared budget this file must not spend.
    pub executor: ExecutorWitness,
    pub now_epoch_ms: u64,
    pub process_started_at_epoch_ms: u64,
}

/// Read the ledger and receipts without mutation or locks.
pub(in crate::services::discord) fn observe_relay_verdict(
    probe: RelayVerdictProbe<'_>,
) -> RelayVerdict {
    observe_relay_health(probe).0
}

pub(in crate::services::discord) enum CoveredIdleSource {
    Watched(TranscriptStat),
    Retired {
        channel: u64,
        log: std::path::PathBuf,
        incarnation: LedgerIncarnation,
        observed: u64,
        receipts: Box<ReceiptIndexRead>,
    },
}

impl CoveredIdleSource {
    pub(in crate::services::discord) fn confirms_inactive(
        self,
        provider: &ProviderKind,
        path: Option<&str>,
    ) -> bool {
        use crate::services::discord::{
            host_defer_gate::TmuxMirrorEpoch, terminal_delivery_custody,
        };
        use crate::services::tui_prompt_dedupe::binding_events;
        use crate::services::tui_turn_state::jsonl_relay_inactive;

        let age = Duration::from_secs(REACHABILITY_OBSERVATION_INTERVAL_SECS);
        match (self, path) {
            (Self::Watched(stat), Some(path)) => jsonl_relay_inactive(
                provider,
                Path::new(path),
                (stat.file_id.dev, stat.file_id.ino),
                age,
                |eof| eof > 0 && eof == stat.len,
            ),
            (
                Self::Retired {
                    channel,
                    log,
                    incarnation,
                    observed,
                    receipts,
                },
                None,
            ) => {
                let Some(nonce) = incarnation.spawn_nonce.as_deref() else {
                    return false;
                };
                let name = &incarnation.tmux_session_name;
                let Some(source) = binding_events::single_execution_source(
                    &log,
                    channel,
                    provider.as_str(),
                    name,
                    nonce,
                ) else {
                    return false;
                };
                let id = (incarnation.transcript_dev, incarnation.transcript_ino);
                let generation = incarnation.generation_mtime_ns;
                (source.dev, source.ino) == id
                    && terminal_delivery_custody::retains_channel(channel) == Ok(false)
                    && jsonl_relay_inactive(provider, &source.path, id, age, |eof| {
                        eof >= observed
                            && receipts.settles_transcript(provider, name, generation, eof)
                    })
                    && TmuxMirrorEpoch::matches_retired_execution(name, generation, nonce)
            }
            _ => false,
        }
    }
}

pub(in crate::services::discord) enum IdleOutputEvidence {
    Unproved,
    NotObserved,
    Covered(CoveredIdleSource),
}

pub(in crate::services::discord) fn outbound_quiet_long_enough(
    now_epoch_ms: u64,
    last_outbound_activity_ms: Option<i64>,
) -> bool {
    last_outbound_activity_ms.is_none_or(|at| {
        i64::try_from(now_epoch_ms)
            .unwrap_or(i64::MAX)
            .saturating_sub(at)
            >= 1000 * REACHABILITY_OBSERVATION_INTERVAL_SECS as i64
    })
}

pub(in crate::services::discord) fn reachability_ledger_operand_exists(
    provider: &ProviderKind,
    channel_id: u64,
) -> bool {
    ledger_path(provider, channel_id)
        .as_deref()
        .is_some_and(ledger_file_exists)
}

pub(in crate::services::discord) fn observe_relay_health(
    probe: RelayVerdictProbe<'_>,
) -> (RelayVerdict, IdleOutputEvidence) {
    let divergence_outcome = divergence(
        CoordinateObservation::observe(probe.row_output_path),
        CoordinateObservation::observe(probe.registry_output_path),
    );

    let Some(provider) = probe.provider else {
        // No provider owns this channel, so nothing can even be located.
        return (
            compose_relay_verdict(ReachabilityVerdict::unknown(
                ReachabilityUnknownReason::ProviderUnresolved,
                0,
            )),
            IdleOutputEvidence::Unproved,
        );
    };

    let ledger_path = ledger_path(provider, probe.channel_id);
    let (ledger, ledger_present, ledger_observed_at_epoch_ms) = ledger_path
        .as_deref()
        .map_or((None, false, None), read_ledger_snapshot_at);

    let receipt_path = delivery_record_path(provider, probe.channel_id);
    let receipts = receipt_path
        .as_deref()
        .map_or(ReceiptIndexRead::Absent, read_receipt_index_at);

    let transcript = ledger
        .as_ref()
        .map_or(TranscriptLiveness::Unresolved, |ledger| {
            transcript_liveness(
                probe.registry_output_path,
                ledger,
                probe.pane_idle_confirmed,
            )
        });

    let (in_band, coverage) = evaluate_reachability(ReachabilityInputs {
        provider,
        divergence: divergence_outcome,
        ledger: ledger.as_ref(),
        ledger_present,
        ledger_observed_at_epoch_ms,
        executor: probe.executor,
        receipts: &receipts,
        transcript,
        // The observation task records its own truncation in the ledger it
        // writes; this reader doesn't tail, so it has none of its own.
        read_truncated: false,
        rowless_turn: probe.rowless_turn,
        placeholder_present: probe.placeholder_present,
        now_epoch_ms: probe.now_epoch_ms,
        process_started_at_epoch_ms: probe.process_started_at_epoch_ms,
    });

    let idle = if ledger_path.is_some() && receipt_path.is_some() && receipts.no_pending_delivery()
    {
        match in_band.unknown_reason() {
            Some(ReachabilityUnknownReason::NeverObserved) => IdleOutputEvidence::NotObserved,
            Some(ReachabilityUnknownReason::TranscriptUnresolved)
                if matches!(probe.executor, ExecutorWitness::Absent)
                    && probe.registry_output_path.is_none() =>
            {
                retired_source_for_idle(probe.channel_id, ledger, receipts)
            }
            Some(ReachabilityUnknownReason::IncarnationNotAliveWitnessed(
                NotAliveObligationState::NoneOutstanding,
            )) if coverage.observation_state == "current" => {
                covered_source_for_idle(provider, ledger.as_ref(), transcript, &receipts)
            }
            _ => IdleOutputEvidence::Unproved,
        }
    } else {
        IdleOutputEvidence::Unproved
    };
    (RelayVerdict { in_band, coverage }, idle)
}

fn retired_source_for_idle(
    channel: u64,
    ledger: Option<ReachabilityLedger>,
    receipts: ReceiptIndexRead,
) -> IdleOutputEvidence {
    use crate::services::tui_prompt_dedupe::binding_events;

    if let Some(ledger) = ledger
        && ledger.incarnation.generation_mtime_ns > 0
        && ledger.cursor_offset == ledger.last_observed_len
        && ledger.bootstrap_offset <= ledger.cursor_offset
        && ledger.counters.incomplete_observations == 0
        && ledger.counters.retired_classified_drop == 0
        && ledger
            .live_obligations()
            .iter()
            .all(|r| r.start < r.end && r.end <= ledger.cursor_offset)
        && let Ok(Some(log)) = binding_events::log_path(channel)
    {
        return IdleOutputEvidence::Covered(CoveredIdleSource::Retired {
            channel,
            log,
            incarnation: ledger.incarnation,
            observed: ledger.last_observed_len,
            receipts: Box::new(receipts),
        });
    }
    IdleOutputEvidence::Unproved
}

fn covered_source_for_idle(
    provider: &ProviderKind,
    ledger: Option<&ReachabilityLedger>,
    transcript: TranscriptLiveness,
    receipts: &ReceiptIndexRead,
) -> IdleOutputEvidence {
    let (Some(ledger), TranscriptLiveness::Resolved { eof, .. }) = (ledger, transcript) else {
        return IdleOutputEvidence::Unproved;
    };
    if ledger.cursor_offset != eof
        || ledger.last_observed_len != eof
        || ledger.counters.retired_classified_drop != 0
        || (ledger.bootstrap_offset != 0
            && !matches!(receipts, ReceiptIndexRead::Ready(index) if index.clone().with_frontier_clamped_to_eof(eof).covers(
                provider, &ledger.incarnation.tmux_session_name, ledger.incarnation.generation_mtime_ns, (0, ledger.bootstrap_offset),
            )))
    {
        return IdleOutputEvidence::Unproved;
    }
    IdleOutputEvidence::Covered(CoveredIdleSource::Watched(TranscriptStat {
        file_id: ledger.incarnation.identity(),
        len: eof,
    }))
}

/// Resolve the registry's transcript and decide 4987 §-1.4's alive question.
/// Growth is measured against the ledger's `last_observed_len`, stamped each
/// tick by the observation task. Equal lengths aren't a claim it died — that's
/// what `pane_idle_confirmed` answers instead.
fn transcript_liveness(
    registry_output_path: Option<&str>,
    ledger: &ReachabilityLedger,
    pane_idle_confirmed: bool,
) -> TranscriptLiveness {
    let Some(path) = registry_output_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        return TranscriptLiveness::Unresolved;
    };
    let Ok(metadata) = std::fs::metadata(Path::new(path)) else {
        return TranscriptLiveness::Unresolved;
    };
    if !metadata.is_file() {
        return TranscriptLiveness::Unresolved;
    }
    let eof = metadata.len();
    TranscriptLiveness::Resolved {
        eof,
        alive: eof > ledger.last_observed_len || pane_idle_confirmed,
    }
}

/// The only place the §5.1 switch changes polarity (never under `Structural`): one reason per
/// non-green channel, `Degraded` and never `Unhealthy`, since it has no HTTP-readiness authority.
pub(in crate::services::discord) fn apply_relay_verdict_polarity(
    composite_governs_polarity: bool,
    relay_verdict: &RelayVerdict,
    provider: &str,
    channel_id: u64,
    degraded_reasons: &mut Vec<String>,
    expired_relay_ledgers: &mut Vec<String>,
    status: &mut super::super::snapshot::HealthStatus,
) {
    if !composite_governs_polarity || relay_verdict.permits_health() {
        return;
    }
    let entry = format!(
        "relay_verdict_{}_{provider}_{channel_id}",
        relay_verdict.label(),
    );
    // An expired entry is recorded in its own vector, so the channel stays
    // visible without pinning the node non-GREEN forever.
    if relay_verdict.abstains_from_health_polarity() {
        expired_relay_ledgers.push(entry);
        return;
    }
    degraded_reasons.push(entry);
    *status = status.worsen(super::super::snapshot::HealthStatus::Degraded);
}

/// The live 4987 §5.1 switch. Same shape as `execution_identity_mode`: a live
/// `agentdesk.yaml` edit applies on next read without a restart, and an
/// unreadable config falls back to the compiled default (`Structural`).
pub(in crate::services::discord) fn relay_verdict_source() -> RelayVerdictSource {
    #[cfg(test)]
    if let Some(source) = composite_tests::relay_verdict_source_override() {
        return source;
    }
    crate::config_live_reload::current()
        .map(|config| config.runtime.relay_verdict_source)
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "composite_tests.rs"]
mod composite_tests;
#[cfg(test)]
pub(in crate::services::discord) use composite_tests::set_relay_verdict_source_for_tests;
