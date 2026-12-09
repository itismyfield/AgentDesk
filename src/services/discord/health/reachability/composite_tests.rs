//! Regression and delivery-contract tests for relay reachability.

use tempfile::tempdir;

#[path = "coverage_tests.rs"]
mod coverage_tests;

use super::*;
use crate::services::discord::health::reachability::discovery::TranscriptFileId;
use crate::services::discord::health::reachability::ledger::{
    LedgerIncarnation, LedgerObligation, ReachabilityLedger,
};
use crate::services::discord::health::reachability::ledger_ttl::LEDGER_OBSERVATION_TTL_SECS;
use crate::services::discord::health::session_enrichment::ExecutorWitness;
use crate::services::discord::health::snapshot::HealthStatus;
use crate::services::discord::outbound::delivery_record::{
    ConfirmedDeliveryReceipt, DeliveredCommit, DeliveryRecord, ExactJsonlSourceIdentity,
};
use crate::services::discord::relay_health::RelayHealthSnapshot;

static RELAY_VERDICT_SOURCE_OVERRIDE: std::sync::Mutex<Option<RelayVerdictSource>> =
    std::sync::Mutex::new(None);

type RelayVerdictSourceGuard =
    crate::services::discord::health::test_support::TestOverrideGuard<RelayVerdictSource>;

pub(super) fn relay_verdict_source_override() -> Option<RelayVerdictSource> {
    RelayVerdictSourceGuard::current(&RELAY_VERDICT_SOURCE_OVERRIDE)
}

pub(in crate::services::discord) fn set_relay_verdict_source_for_tests(
    source: RelayVerdictSource,
) -> RelayVerdictSourceGuard {
    RelayVerdictSourceGuard::replace(&RELAY_VERDICT_SOURCE_OVERRIDE, source)
}

fn classify_reachability(inputs: ReachabilityInputs<'_>) -> ReachabilityVerdict {
    evaluate_reachability(inputs).0
}

const NOW_MS: u64 = 10_000_000;
const PROCESS_STARTED_MS: u64 = 9_000_000;
const GENERATION: i64 = 1_700_491_601;
const SESSION: &str = "AgentDesk-claude-b6";

fn provider() -> ProviderKind {
    ProviderKind::Claude
}

/// An incarnation with a spawn nonce — the additional witness that makes
/// receipt coverage under the `(provider, session, generation)` key
/// attributable to THIS incarnation.
fn proven_incarnation() -> LedgerIncarnation {
    LedgerIncarnation::new(
        SESSION.to_string(),
        GENERATION,
        Some("nonce-b6".to_string()),
        TranscriptFileId { dev: 7, ino: 11 },
    )
}

fn ledger_with(
    obligations: Vec<LedgerObligation>,
    incarnation: LedgerIncarnation,
) -> ReachabilityLedger {
    ReachabilityLedger {
        schema_version: 1,
        incarnation,
        cursor_offset: 4_000,
        bootstrap_offset: 0,
        last_observed_len: 4_000,
        obligations,
        counters: Default::default(),
    }
}

fn obligation(start: u64, end: u64, age_secs: u64) -> LedgerObligation {
    LedgerObligation {
        start,
        end,
        first_observed_at_epoch_ms: NOW_MS - age_secs * 1_000,
    }
}

fn receipt(range: (u64, u64), generation: i64) -> ConfirmedDeliveryReceipt {
    ConfirmedDeliveryReceipt {
        source: ExactJsonlSourceIdentity {
            provider: "claude".to_string(),
            tmux_session_name: SESSION.to_string(),
            turn_nonce: "turn-b6".to_string(),
            range,
            generation_mtime_ns: generation,
            offset_authority_channel_id: 41,
            delivery_channel_id: 42,
        },
        delivery_channel_id: 42,
        message_id: 99,
    }
}

/// Project a delivery record through the SAME reader the runtime uses, so these
/// fixtures exercise the production coverage path rather than a hand-built
/// index. The temp dir is returned so the caller keeps it alive.
fn read_index(record: &DeliveryRecord) -> (ReceiptIndexRead, tempfile::TempDir) {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("record.json");
    std::fs::write(&path, serde_json::to_string(record).expect("serialize")).expect("write");
    (read_receipt_index_at(&path), dir)
}

/// One confirmed receipt covering `[start, end)` under `generation`.
fn receipts_covering(
    start: u64,
    end: u64,
    generation: i64,
) -> (ReceiptIndexRead, tempfile::TempDir) {
    read_index(&DeliveryRecord {
        confirmed_deliveries: vec![receipt((start, end), generation)],
        ..DeliveryRecord::default()
    })
}

struct Case {
    divergence: RowCoordinateDivergence,
    ledger: Option<ReachabilityLedger>,
    ledger_present: bool,
    ledger_observed_at_epoch_ms: Option<u64>,
    executor: ExecutorWitness,
    receipts: ReceiptIndexRead,
    transcript: TranscriptLiveness,
    read_truncated: bool,
    rowless_turn: RowlessTurn,
    placeholder_present: bool,
}

impl Default for Case {
    fn default() -> Self {
        Self {
            divergence: RowCoordinateDivergence::SameFile,
            ledger: Some(ledger_with(Vec::new(), proven_incarnation())),
            ledger_present: true,
            // Observed on this very tick, with a live producer: the default
            // case is a channel nothing has expired and nothing may.
            ledger_observed_at_epoch_ms: Some(NOW_MS),
            executor: ExecutorWitness::Present,
            receipts: ReceiptIndexRead::Absent,
            transcript: TranscriptLiveness::Resolved {
                eof: 4_800,
                alive: true,
            },
            read_truncated: false,
            rowless_turn: RowlessTurn::None,
            placeholder_present: false,
        }
    }
}

impl Case {
    fn classify(&self) -> ReachabilityVerdict {
        self.classify_at(NOW_MS)
    }

    /// `classify` against a caller-supplied wall clock, so a test that reads a
    /// REAL file's timestamp can compare it against real `now` instead of the
    /// synthetic [`NOW_MS`] the rest of the battery runs on.
    fn classify_at(&self, now_epoch_ms: u64) -> ReachabilityVerdict {
        let provider = provider();
        classify_reachability(ReachabilityInputs {
            provider: &provider,
            divergence: self.divergence,
            ledger: self.ledger.as_ref(),
            ledger_present: self.ledger_present,
            ledger_observed_at_epoch_ms: self.ledger_observed_at_epoch_ms,
            executor: self.executor,
            receipts: &self.receipts,
            transcript: self.transcript,
            read_truncated: self.read_truncated,
            rowless_turn: self.rowless_turn,
            placeholder_present: self.placeholder_present,
            now_epoch_ms,
            process_started_at_epoch_ms: PROCESS_STARTED_MS,
        })
    }
}

/// The table's shared prohibition, asserted separately from each case's exact
/// expectation so a regression that lands on some OTHER wrong variant still
/// reports which half broke.
fn assert_not_unreachable(verdict: &ReachabilityVerdict, case: &str) {
    assert!(
        !matches!(verdict, ReachabilityVerdict::Unreachable { .. }),
        "4987 §-1.4 counterexample {case} forbids Unreachable, got {verdict:?}"
    );
}

// ---------------------------------------------------------------------------
// 4987 §-1.4 counterexample table
// ---------------------------------------------------------------------------

/// #1 — POST succeeded, the receipt write did not survive the crash window.
/// The obligation predates this process, so the restart boundary is the
/// transport trace §-1.3b demotes on. Expected `TransportUnknown`, not
/// `Unreachable`.
#[test]
fn counterexample_1_crash_window_is_transport_unknown_not_unreachable() {
    let stale_age = (NOW_MS - PROCESS_STARTED_MS) / 1_000 + 60;
    let case = Case {
        ledger: Some(ledger_with(
            vec![obligation(1_000, 2_000, stale_age)],
            proven_incarnation(),
        )),
        ..Case::default()
    };
    let verdict = case.classify();
    assert_not_unreachable(&verdict, "1");
    assert!(
        matches!(
            verdict,
            ReachabilityVerdict::TransportUnknown {
                evidence: TransportUnknownEvidence::RestartBoundaryCrossed,
                ..
            }
        ),
        "expected a restart-boundary TransportUnknown, got {verdict:?}"
    );
    assert!(
        verdict.requires_manual_redelivery_ban_notice(),
        "the crash window must carry the do-not-redeliver notice"
    );
}

/// #2 — the table's ONE true positive. Receipts exist, but only under a
/// different generation, so generation gating refuses them and the obligation
/// ages out uncovered. Expected `Unreachable`.
#[test]
fn counterexample_2_foreign_generation_receipts_stay_unreachable() {
    let (foreign, _foreign_dir) = receipts_covering(0, 9_000, GENERATION - 1);
    let case = Case {
        ledger: Some(ledger_with(
            vec![obligation(1_000, 2_000, OBLIGATION_FAIL_BOUND_SECS + 30)],
            proven_incarnation(),
        )),
        receipts: foreign,
        ..Case::default()
    };
    let verdict = case.classify();
    assert!(
        matches!(
            verdict,
            ReachabilityVerdict::Unreachable {
                uncovered_ranges: 1,
                ..
            }
        ),
        "generation gating must hold, got {verdict:?}"
    );

    // The control: the identical range under the CURRENT generation retires.
    // Without this the assertion above would also pass if `covers` ignored
    // receipts entirely.
    let (current, _current_dir) = receipts_covering(0, 9_000, GENERATION);
    let covered = Case {
        ledger: Some(ledger_with(
            vec![obligation(1_000, 2_000, OBLIGATION_FAIL_BOUND_SECS + 30)],
            proven_incarnation(),
        )),
        receipts: current,
        ..Case::default()
    };
    assert_eq!(covered.classify(), ReachabilityVerdict::Reachable);
}

/// #4 — the row's coordinate and the independently resolved one name different
/// files. §-1.4's point is that equal SIZE cannot mask this, and here that holds
/// structurally rather than by fixture: `TranscriptFileId` carries `dev` and
/// `ino` and no length at all, so there is no size for these two to agree on and
/// none for the comparison to consult. Expected
/// `Unknown{TranscriptCoordinateDivergence}`.
#[test]
fn counterexample_4_same_size_different_inode_is_divergence() {
    let same_size_different_inode = divergence(
        CoordinateObservation::Resolved(TranscriptFileId { dev: 7, ino: 11 }),
        CoordinateObservation::Resolved(TranscriptFileId { dev: 7, ino: 12 }),
    );
    assert_eq!(same_size_different_inode, RowCoordinateDivergence::Diverged);

    let case = Case {
        divergence: same_size_different_inode,
        ..Case::default()
    };
    let verdict = case.classify();
    assert_not_unreachable(&verdict, "4");
    assert_eq!(
        verdict.unknown_reason(),
        Some(ReachabilityUnknownReason::TranscriptCoordinateDivergence)
    );
}

/// The frontier EOF clamp, at the consumer. A stale-high same-generation
/// frontier claims bytes past the end of the transcript it was stamped against
/// (#4188). `ReceiptIndex::covers` has no EOF input of its own, so if this
/// classifier stops clamping, the frontier retires an obligation over bytes
/// that no longer exist and the aged range reads GREEN.
#[test]
fn a_stale_high_frontier_does_not_retire_an_obligation_past_the_transcript_eof() {
    let (receipts, _dir) = read_index(&DeliveryRecord {
        delivered_frontier: Some(DeliveredCommit {
            range: (0, 9_000),
            generation_mtime_ns: GENERATION,
            attempts: 1,
            panel_msg_id: None,
            panel_channel_id: None,
        }),
        ..DeliveryRecord::default()
    });
    let aged_beyond_eof = vec![obligation(5_000, 6_000, OBLIGATION_FAIL_BOUND_SECS + 60)];

    // A transcript still long enough for the frontier: nothing to clamp, the
    // obligation retires.
    let long_enough = Case {
        ledger: Some(ledger_with(aged_beyond_eof.clone(), proven_incarnation())),
        receipts: receipts.clone(),
        transcript: TranscriptLiveness::Resolved {
            eof: 9_000,
            alive: true,
        },
        ..Case::default()
    };
    assert_eq!(long_enough.classify(), ReachabilityVerdict::Reachable);

    // The same frontier over a transcript that is now 4000 bytes long. Clamped,
    // it cannot reach 5000..6000, so the obligation stays unsatisfied.
    let shortened = Case {
        ledger: Some(ledger_with(aged_beyond_eof, proven_incarnation())),
        receipts,
        transcript: TranscriptLiveness::Resolved {
            eof: 4_000,
            alive: true,
        },
        ..Case::default()
    };
    let verdict = shortened.classify();
    assert!(
        !verdict.permits_health(),
        "an unclamped stale-high frontier reported GREEN, got {verdict:?}"
    );
}

/// The unproven-generation rule. Without a spawn nonce the projection key
/// cannot separate this incarnation from a same-generation predecessor on the
/// bump-failure path, so coverage under it may not retire an aged obligation
/// into GREEN — and equally may not push it to `Unreachable`, because a receipt
/// does exist.
#[test]
fn coverage_under_an_unproven_generation_is_not_promoted_to_green() {
    let unproven = LedgerIncarnation::new(
        SESSION.to_string(),
        GENERATION,
        None,
        TranscriptFileId { dev: 7, ino: 11 },
    );
    let (receipts, _dir) = receipts_covering(0, 9_000, GENERATION);
    let aged = |incarnation: LedgerIncarnation| Case {
        ledger: Some(ledger_with(
            vec![obligation(1_000, 2_000, OBLIGATION_FAIL_BOUND_SECS + 60)],
            incarnation,
        )),
        receipts: receipts.clone(),
        ..Case::default()
    };

    // With the witness, the same coverage retires the obligation.
    assert_eq!(
        aged(proven_incarnation()).classify(),
        ReachabilityVerdict::Reachable
    );

    let verdict = aged(unproven).classify();
    assert!(
        !verdict.permits_health(),
        "unproven coverage must not reach GREEN, got {verdict:?}"
    );
    assert_not_unreachable(&verdict, "unproven generation");
    assert!(
        matches!(verdict, ReachabilityVerdict::Degraded { .. }),
        "a held-but-covered obligation caps at Degraded, got {verdict:?}"
    );
}

// ---------------------------------------------------------------------------
// #5942: the ledger TTL
//
// A routine thread's producer lives for a few minutes and then exits. The
// ledger it leaves behind has no tmux session to resolve its transcript
// against, so every later tick reads `unknown{transcript_unresolved}`, which
// `permits_health()` refuses — and with no expiry path the node is pinned
// `ok=false` for as long as the file exists. These cases pin the expiry that
// ends that, and — the larger half of the battery — the five separate
// conditions that must hold before anything may expire at all.
// ---------------------------------------------------------------------------

/// The shape a dead routine thread leaves behind: a ledger owing nothing, with
/// no producer left, last written well outside the TTL.
fn abandoned_ledger_case() -> Case {
    Case {
        ledger: Some(ledger_with(Vec::new(), proven_incarnation())),
        ledger_observed_at_epoch_ms: Some(NOW_MS - (LEDGER_OBSERVATION_TTL_SECS + 60) * 1_000),
        executor: ExecutorWitness::Absent,
        // The production shape: with the session gone the registry resolves no
        // transcript, which is what makes the entry permanently unknown today.
        transcript: TranscriptLiveness::Unresolved,
        ..Case::default()
    }
}

/// The verdict an unexpired version of the same channel produces. Named once so
/// every guard below asserts "still THIS", not merely "not expired" — a guard
/// that let the classifier fall through to some other wrong answer would
/// otherwise pass.
fn unexpired_verdict() -> ReachabilityVerdict {
    ReachabilityVerdict::unknown(ReachabilityUnknownReason::TranscriptUnresolved, 0)
}

/// The fix: a ledger past its TTL with no producer and nothing owed leaves the
/// health judgement — as an `Expired` that is still published, never as a
/// `Reachable` and never as silence.
#[test]
fn an_abandoned_ledger_past_its_ttl_expires_out_of_the_health_judgment() {
    let verdict = abandoned_ledger_case().classify();
    assert!(
        matches!(verdict, ReachabilityVerdict::Expired { .. }),
        "an abandoned ledger past its TTL must expire, got {verdict:?}"
    );
    assert!(
        !verdict.permits_health(),
        "expiry must not be dressed up as health"
    );
    assert!(
        verdict.abstains_from_health_polarity(),
        "an expired ledger must withdraw from the polarity, not decide it"
    );

    let composed = compose_relay_verdict(verdict);
    let mut degraded_reasons = Vec::new();
    let mut expired = Vec::new();
    let mut status = HealthStatus::Healthy;
    apply_relay_verdict_polarity(
        true,
        &composed,
        "claude",
        1_519_100_943_889_727_641,
        &mut degraded_reasons,
        &mut expired,
        &mut status,
    );
    assert!(
        degraded_reasons.is_empty(),
        "#5942: an expired ledger must stop producing degraded reasons, got {degraded_reasons:?}"
    );
    assert_eq!(
        status,
        HealthStatus::Healthy,
        "an expired ledger must not pin the node non-GREEN"
    );
    assert_eq!(
        expired,
        vec!["relay_verdict_expired_claude_1519100943889727641".to_string()],
        "expiry must stay observable under its own name"
    );
}

/// Over-expiry guard 4 — an outstanding obligation. This is the one that keeps
/// the TTL from eating a real loss: bytes were owed when the producer died, and
/// that is a delivery failure, not an abandoned ledger.
#[test]
fn an_outstanding_obligation_blocks_expiry_of_a_stale_ledger() {
    let case = Case {
        ledger: Some(ledger_with(
            vec![obligation(1_000, 2_000, OBLIGATION_FAIL_BOUND_SECS + 30)],
            proven_incarnation(),
        )),
        ..abandoned_ledger_case()
    };
    let verdict = case.classify();
    assert!(
        !matches!(verdict, ReachabilityVerdict::Expired { .. }),
        "an unsatisfied obligation must survive the TTL, got {verdict:?}"
    );
    assert_eq!(verdict, unexpired_verdict());
}

/// Expiry must be READABLE, not merely quiet: the detail surface names the
/// verdict, its reason, its age, and the fact that it abstained.
#[test]
fn the_expired_report_publishes_its_age_and_its_abstention() {
    let composed = compose_relay_verdict(abandoned_ledger_case().classify());
    let report = RelayVerdictReport::of(&composed, true);
    assert_eq!(report.verdict, "expired");
    assert_eq!(report.reason, Some("ledger_unobserved_past_ttl"));
    assert_eq!(
        report.unobserved_for_secs,
        Some(LEDGER_OBSERVATION_TTL_SECS + 60)
    );
    assert!(report.health_polarity_abstained);
    assert!(
        report.governs_health_polarity,
        "the §5.1 switch was live; abstention is this entry's own answer, not the switch's"
    );
    assert!(!report.manual_redelivery_banned);

    // And the pair is not published on anything else.
    let unexpired = compose_relay_verdict(unexpired_verdict());
    let unexpired_report = RelayVerdictReport::of(&unexpired, true);
    assert_eq!(unexpired_report.unobserved_for_secs, None);
    assert!(!unexpired_report.health_polarity_abstained);
}

/// #5942 r4 (P1-3): the TTL runs on the ledger `observe_relay_verdict` LOCATES,
/// not on a number a test handed it.
///
/// Every other TTL test in this file builds [`ReachabilityInputs`] by hand
/// through [`Case`], and the closest one to production —
/// `the_ttl_clock_is_the_ledger_files_modification_time_not_its_access_time` —
/// still calls `ledger_committed_at_epoch_ms` ITSELF and passes the result in.
/// So the production wiring in `observe_relay_verdict` — resolving the path,
/// stamping the commit time onto the inputs, forwarding the caller's executor
/// witness — had no test at all, and an adversarial review killed it twice with
/// the whole 623-test suite green:
///
/// * `ledger_path…and_then(ledger_committed_at_epoch_ms)` → `.and(None)`, which
///   makes conjunct (6) unreachable and #5942 a permanent no-op;
/// * `executor: probe.executor` → `ExecutorWitness::Absent`, which discards
///   conjunct (1) and expires a stale ledger sitting next to a LIVE tmux.
///
/// This drives the real entry point against a real file at the canonical path
/// and asserts both directions, so neither mutant survives: the first dies on
/// the expiry, the second on the two witnesses that must refuse it.
#[test]
fn observe_relay_verdict_expires_a_backdated_ledger_it_located_itself() {
    let root = tempdir().expect("temp runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());

    let provider = provider();
    // Distinct from every other channel id in this binary: the test runtime
    // root is process-wide, so a shared id would let two tests read each
    // other's ledgers.
    let channel_id = 5_942_000_000_000_000_041_u64;
    let path = ledger_path(&provider, channel_id).expect("canonical ledger path");
    std::fs::create_dir_all(path.parent().expect("ledger parent"))
        .expect("create canonical ledger directory");
    std::fs::write(
        &path,
        serde_json::to_string(&ledger_with(Vec::new(), proven_incarnation()))
            .expect("serialize ledger"),
    )
    .expect("write ledger");

    let now = std::time::SystemTime::now();
    let now_ms = now
        .duration_since(std::time::UNIX_EPOCH)
        .expect("epoch")
        .as_millis() as u64;
    let stamp = |at: std::time::SystemTime| {
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open ledger for set_times")
            .set_times(std::fs::FileTimes::new().set_accessed(now).set_modified(at))
            .expect("set_times");
    };
    let observe = |executor| {
        observe_relay_verdict(RelayVerdictProbe {
            provider: Some(&provider),
            channel_id,
            // No coordinates and no transcript: the shape a routine leaves
            // behind once its tmux session is gone, which is the #5942
            // population.
            row_output_path: None,
            registry_output_path: None,
            pane_idle_confirmed: false,
            rowless_turn: RowlessTurn::None,
            placeholder_present: false,
            executor,
            now_epoch_ms: now_ms,
            process_started_at_epoch_ms: now_ms.saturating_sub(60_000),
        })
    };

    stamp(now - std::time::Duration::from_secs(LEDGER_OBSERVATION_TTL_SECS + 300));
    let expired = observe(ExecutorWitness::Absent);
    assert!(
        matches!(expired.in_band(), ReachabilityVerdict::Expired { .. }),
        "a witnessed-absent owner over a ledger whose FILE is {}s stale must expire; got {:?} — \
         the probe is not reading the ledger's commit time off disk",
        LEDGER_OBSERVATION_TTL_SECS + 300,
        expired.in_band()
    );
    assert!(
        expired.abstains_from_health_polarity(),
        "the composed verdict must withdraw from the polarity, not decide it"
    );

    for witness in [ExecutorWitness::Present, ExecutorWitness::Unwitnessed] {
        let verdict = observe(witness);
        assert!(
            !matches!(verdict.in_band(), ReachabilityVerdict::Expired { .. }),
            "{witness:?} must never expire the same backdated ledger; got {:?} — the probe's \
             executor witness is not reaching the gate",
            verdict.in_band()
        );
    }

    // The control that makes the expiry above an age rather than a constant:
    // the same file, the same call, stamped NOW.
    stamp(now);
    let fresh = observe(ExecutorWitness::Absent);
    assert!(
        !matches!(fresh.in_band(), ReachabilityVerdict::Expired { .. }),
        "a ledger stamped on this tick must not expire; got {:?}",
        fresh.in_band()
    );
}

/// #5942 r4 (P2-1): the FAULT arms really do run before the timer.
///
/// `classify_reachability` carries a comment claiming every fault arm precedes
/// the TTL gate, and r3 moved `read_truncated` above the gate to make the claim
/// true. Nothing asserted it: an adversarial review moved that arm back under
/// the gate and the suite stayed green, because `read_truncated` is hardcoded
/// `false` at the one production call site so no other test can reach the
/// ordering.
///
/// The claim is worth holding even so. A truncated read is a thing that went
/// WRONG, and the whole point of the ordering is that a clock must not retire
/// one — the moment a caller starts passing a real truncation flag, an arm
/// under the gate would answer `Expired` for a channel whose coverage is
/// unknown, which is exactly the "expire a real loss" failure conjunct (2)
/// exists to prevent.
#[test]
fn a_truncated_read_outranks_the_ttl_gate_even_when_every_expiry_conjunct_holds() {
    let expires = abandoned_ledger_case();
    assert!(
        matches!(expires.classify(), ReachabilityVerdict::Expired { .. }),
        "fixture must expire without the truncation, or the assertion below is vacuous"
    );

    let truncated = Case {
        read_truncated: true,
        ..abandoned_ledger_case()
    };
    let verdict = truncated.classify();
    assert_eq!(
        verdict.unknown_reason(),
        Some(ReachabilityUnknownReason::ReadTruncated),
        "a truncated read must outrank the TTL gate; got {verdict:?} — a fault was retired by a \
         clock"
    );
}

// ---------------------------------------------------------------------------
// #5946 O1 — a rowless active turn reports what the sweep saw
// ---------------------------------------------------------------------------

/// Ages every obligation below share: past `warn_bound`, short of `fail_bound`,
/// so the rowless-free control lands on `Degraded` and names an age.
const ROWLESS_OBLIGATION_AGE_SECS: u64 = 300;

/// An incarnation with NO spawn nonce: receipt coverage under its generation
/// key is not attributable to it, which is what `unproven_ranges` reports.
fn unproven_incarnation() -> LedgerIncarnation {
    LedgerIncarnation::new(
        SESSION.to_string(),
        GENERATION,
        None,
        TranscriptFileId { dev: 7, ino: 11 },
    )
}

/// Drive the REAL entry point — `observe_relay_verdict` — against real files at
/// the canonical paths, the way `snapshot.rs` calls it.
///
/// Every other rowless assertion in this file builds [`ReachabilityInputs`] by
/// hand through [`Case`], which calls `classify_reachability` directly and
/// therefore cannot notice if the production wiring stops forwarding the flag
/// or stops locating the receipt record. This reads both off disk instead, so
/// deleting `rowless_turn: probe.rowless_turn` or the
/// `delivery_record_path(...)` read turns these tests red.
fn observe_rowless_channel(
    channel_id: u64,
    obligations: Vec<LedgerObligation>,
    incarnation: LedgerIncarnation,
    confirmed_deliveries: Vec<ConfirmedDeliveryReceipt>,
    rowless_turn: RowlessTurn,
) -> RelayVerdict {
    let root = tempdir().expect("temp runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let provider = provider();

    let ledger_file = ledger_path(&provider, channel_id).expect("canonical ledger path");
    std::fs::create_dir_all(ledger_file.parent().expect("ledger parent"))
        .expect("create canonical ledger directory");
    std::fs::write(
        &ledger_file,
        serde_json::to_string(&ledger_with(obligations, incarnation)).expect("serialize ledger"),
    )
    .expect("write ledger");

    let record_file = delivery_record_path(&provider, channel_id).expect("canonical record path");
    std::fs::create_dir_all(record_file.parent().expect("record parent"))
        .expect("create canonical delivery record directory");
    std::fs::write(
        &record_file,
        serde_json::to_string(&DeliveryRecord {
            confirmed_deliveries,
            ..DeliveryRecord::default()
        })
        .expect("serialize record"),
    )
    .expect("write delivery record");

    // Longer than the ledger's `last_observed_len`, which is 4987 §-1.4's
    // growth witness — without it the transcript is not alive and a different
    // arm answers.
    let transcript = root.path().join("transcript.jsonl");
    std::fs::write(&transcript, vec![b'x'; 4_800]).expect("write transcript");

    observe_relay_verdict(RelayVerdictProbe {
        provider: Some(&provider),
        channel_id,
        row_output_path: None,
        registry_output_path: Some(transcript.to_str().expect("utf-8 transcript path")),
        pane_idle_confirmed: false,
        rowless_turn,
        placeholder_present: false,
        // Present: conjunct (1) of the #5942 TTL gate fails, so nothing below
        // is answered by an expiry instead.
        executor: ExecutorWitness::Present,
        now_epoch_ms: NOW_MS,
        process_started_at_epoch_ms: PROCESS_STARTED_MS,
    })
}

/// Two obligations, the first covered by a confirmed receipt and the second not.
fn one_covered_one_uncovered() -> Vec<LedgerObligation> {
    vec![
        obligation(4_000, 4_400, ROWLESS_OBLIGATION_AGE_SECS),
        obligation(4_400, 4_800, ROWLESS_OBLIGATION_AGE_SECS),
    ]
}

/// #5946 O1: the short-circuit now runs AFTER the sweep, so the verdict carries
/// the coverage the channel actually has.
///
/// Before this, `rowless_active_turn` returned above the receipt index and
/// `sweep_coverage`, so a rowless turn could never produce the evidence that
/// would say its prose was already delivered — `uncovered_ranges` was simply
/// absent from the published object. The 2026-09-18 adk-dash-cc capture is the
/// population: 12 minutes of `unknown / rowless_active_turn` with a reply that
/// had been delivered four minutes earlier and no field able to say so.
///
/// The control at the end is what makes this an ordering test rather than a
/// spelling test: the same files with `rowless_active_turn: false` must still
/// produce the ordinary `Degraded`, so moving the guard cannot be mistaken for
/// changing the ladder.
#[test]
fn a_rowless_active_turn_publishes_the_coverage_the_sweep_computed() {
    let verdict = observe_rowless_channel(
        5_946_000_000_000_000_001,
        one_covered_one_uncovered(),
        proven_incarnation(),
        vec![receipt((4_000, 4_400), GENERATION)],
        RowlessTurn::OutlivedGrace,
    );

    assert_eq!(
        verdict.in_band().unknown_reason(),
        Some(ReachabilityUnknownReason::RowlessActiveTurn {
            incarnation_live_obligations: 2,
            uncovered_ranges: 1,
            unproven_ranges: 0,
        }),
        "the rowless arm must report the sweep it now runs after; got {:?} — a coverage-free \
         verdict means the guard is back above `sweep_coverage`",
        verdict.in_band()
    );

    let report = RelayVerdictReport::of(&verdict, true);
    assert_eq!(report.verdict, "unknown");
    assert_eq!(report.reason, Some("rowless_active_turn"));
    assert_eq!(
        (
            report.uncovered_ranges,
            report.incarnation_live_obligations,
            report.unproven_ranges
        ),
        (Some(1), Some(2), Some(0)),
        "4987 §4.4's published object must carry the coverage, not drop it"
    );
    assert_eq!(
        report.oldest_unsatisfied_age_secs,
        Some(ROWLESS_OBLIGATION_AGE_SECS),
        "a held obligation has an age and the report must publish it"
    );

    // The ladder is unchanged: only the rowless flag differs.
    let control = observe_rowless_channel(
        5_946_000_000_000_000_002,
        one_covered_one_uncovered(),
        proven_incarnation(),
        vec![receipt((4_000, 4_400), GENERATION)],
        RowlessTurn::None,
    );
    assert_eq!(
        *control.in_band(),
        ReachabilityVerdict::Degraded {
            oldest_unsatisfied_age_secs: ROWLESS_OBLIGATION_AGE_SECS,
            uncovered_ranges: 1,
        },
        "the same channel without the rowless flag must still take the obligation ladder; got \
         {:?} — moving the guard changed a verdict it must not touch",
        control.in_band()
    );
}

/// One rowless turn aging on the production clock. Its own prose is framed
/// after the turn started, so the obligation reaches `fail_bound` only once the
/// turn is long past its grace — which is exactly when `Unreachable` must
/// surface instead of `rowless_active_turn`.
#[test]
fn a_rowless_turn_whose_own_prose_ages_past_fail_bound_reads_unreachable() {
    const FRAMED_AFTER_TURN_START_SECS: u64 = 5;
    let rowless = |obligation_age: u64| ReachabilityVerdict::Unknown {
        reason: ReachabilityUnknownReason::RowlessActiveTurn {
            incarnation_live_obligations: 1,
            uncovered_ranges: 1,
            unproven_ranges: 0,
        },
        since_secs: obligation_age,
    };
    let unreachable = |obligation_age: u64| ReachabilityVerdict::Unreachable {
        oldest_unsatisfied_age_secs: obligation_age,
        uncovered_ranges: 1,
    };
    let mut mismatches = Vec::new();
    for turn_age in [30, 59, 60, 300, 604, 605, 900] {
        let obligation_age = turn_age - FRAMED_AFTER_TURN_START_SECS;
        let health = RelayHealthSnapshot {
            mailbox_has_cancel_token: true,
            mailbox_turn_age_secs: Some(turn_age),
            unpaired_active_token_reconfirmed: true,
            ..RelayHealthSnapshot::test_snapshot()
        };
        let expected = match turn_age {
            0..60 => ReachabilityVerdict::Reachable,
            60..605 => rowless(obligation_age),
            _ => unreachable(obligation_age),
        };
        let verdict = Case {
            ledger: Some(ledger_with(
                vec![obligation(4_000, 4_400, obligation_age)],
                proven_incarnation(),
            )),
            rowless_turn: RowlessTurn::of(&health),
            ..Case::default()
        }
        .classify();
        if verdict != expected {
            mismatches.push(format!(
                "turn age {turn_age}s: expected {expected:?}, got {verdict:?}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// A transport trace shares a stuck rowless turn's rank but carries the manual
/// redelivery ban, so it keeps the verdict and the detail surface keeps the ban.
#[test]
fn a_stuck_rowless_turn_keeps_the_manual_redelivery_ban_of_an_equal_rank_transport_trace() {
    let past_fail = |rowless_turn| {
        Case {
            ledger: Some(ledger_with(
                vec![obligation(4_000, 4_400, OBLIGATION_FAIL_BOUND_SECS + 30)],
                proven_incarnation(),
            )),
            placeholder_present: true,
            rowless_turn,
            ..Case::default()
        }
        .classify()
    };
    for rowless_turn in [RowlessTurn::WithinGrace, RowlessTurn::OutlivedGrace] {
        let verdict = past_fail(rowless_turn);
        assert!(
            verdict.requires_manual_redelivery_ban_notice(),
            "{rowless_turn:?}: the manual redelivery ban must survive, got {verdict:?}"
        );
        assert!(
            matches!(verdict, ReachabilityVerdict::TransportUnknown { .. }),
            "{rowless_turn:?}: expected TransportUnknown, got {verdict:?}"
        );
        let report = RelayVerdictReport::of(&compose_relay_verdict(verdict), true);
        assert!(
            report.manual_redelivery_banned,
            "{rowless_turn:?}: /api/health/detail must keep manual_redelivery_banned"
        );
    }
}

/// Inside the row-acquisition grace a rowless turn is the normal turn-boundary
/// window, so it gets exactly the verdict a row-backed turn with the same files
/// gets — including `Reachable` on positive alive evidence with nothing held.
/// Only a turn that outlived the grace is reported as `rowless_active_turn`.
#[test]
fn a_rowless_turn_inside_its_grace_takes_the_ladder_a_row_backed_turn_takes() {
    let shapes: [(Vec<LedgerObligation>, Vec<ConfirmedDeliveryReceipt>); 3] = [
        (Vec::new(), Vec::new()),
        (
            one_covered_one_uncovered(),
            vec![receipt((4_000, 4_400), GENERATION)],
        ),
        (
            one_covered_one_uncovered(),
            vec![
                receipt((4_000, 4_400), GENERATION),
                receipt((4_400, 4_800), GENERATION),
            ],
        ),
    ];
    for (index, (obligations, confirmed)) in shapes.into_iter().enumerate() {
        let channel = 5_946_000_000_000_000_010 + 3 * index as u64;
        let observe = |channel_id: u64, rowless_turn: RowlessTurn| {
            observe_rowless_channel(
                channel_id,
                obligations.clone(),
                proven_incarnation(),
                confirmed.clone(),
                rowless_turn,
            )
        };
        let row_backed = observe(channel, RowlessTurn::None);
        let within_grace = observe(channel + 1, RowlessTurn::WithinGrace);
        assert_eq!(
            within_grace.in_band(),
            row_backed.in_band(),
            "shape {index}: a rowless turn inside its grace must not diverge from the ladder"
        );

        let stuck = observe(channel + 2, RowlessTurn::OutlivedGrace);
        assert!(
            matches!(
                stuck.in_band().unknown_reason(),
                Some(ReachabilityUnknownReason::RowlessActiveTurn { .. })
            ),
            "shape {index}: a stuck rowless turn must stay `rowless_active_turn`; got {:?}",
            stuck.in_band()
        );
        assert!(!stuck.permits_health(), "shape {index}");
    }
    assert_eq!(
        *observe_rowless_channel(
            5_946_000_000_000_000_019,
            Vec::new(),
            proven_incarnation(),
            Vec::new(),
            RowlessTurn::WithinGrace,
        )
        .in_band(),
        ReachabilityVerdict::Reachable,
        "an empty ledger with a growing transcript is the transition window, not a stall"
    );
}

// ---------------------------------------------------------------------------
// Goldens: the health-detail wire shape and the destructive-warrant operand
// ---------------------------------------------------------------------------

/// `/api/health/detail` publishes this object per mailbox. The bytes are pinned
/// per verdict shape: `decided_by` stays `"in_band"` and `external_lost_blocks`
/// never appears.
#[test]
fn the_reachability_report_wire_bytes_are_pinned_per_verdict_shape() {
    const COVERAGE: &str = concat!(
        r#""coverage":{"schema_version":1,"observation_state":"unresolved","#,
        r#""uncovered_ranges":null,"unproven_ranges":null,"pending_ranges":null,"#,
        r#""oldest_uncovered_age_secs":null,"oldest_unproven_age_secs":null,"#,
        r#""oldest_pending_age_secs":null,"age_basis":"first_observed","#,
        r#""cursor_offset":null,"observed_eof":null,"#,
        r#""observation_committed_at_epoch_ms":null,"provenance":null}"#,
    );
    let cases = [
        (
            ReachabilityVerdict::Reachable,
            false,
            r#""verdict":"reachable",{C},"decided_by":"in_band","health_polarity_abstained":false,"governs_health_polarity":false,"manual_redelivery_banned":false"#,
        ),
        (
            ReachabilityVerdict::Degraded {
                oldest_unsatisfied_age_secs: 300,
                uncovered_ranges: 2,
            },
            true,
            r#""verdict":"degraded",{C},"decided_by":"in_band","oldest_unsatisfied_age_secs":300,"uncovered_ranges":2,"health_polarity_abstained":false,"governs_health_polarity":true,"manual_redelivery_banned":false"#,
        ),
        (
            ReachabilityVerdict::TransportUnknown {
                since_secs: 700,
                evidence: TransportUnknownEvidence::RestartBoundaryCrossed,
            },
            true,
            r#""verdict":"transport_unknown",{C},"decided_by":"in_band","oldest_unsatisfied_age_secs":700,"reason":"restart_boundary_crossed","health_polarity_abstained":false,"governs_health_polarity":true,"manual_redelivery_banned":true"#,
        ),
        (
            ReachabilityVerdict::unknown(
                ReachabilityUnknownReason::RowlessActiveTurn {
                    incarnation_live_obligations: 2,
                    uncovered_ranges: 1,
                    unproven_ranges: 1,
                },
                300,
            ),
            true,
            r#""verdict":"unknown",{C},"decided_by":"in_band","oldest_unsatisfied_age_secs":300,"uncovered_ranges":1,"incarnation_live_obligations":2,"unproven_ranges":1,"reason":"rowless_active_turn","health_polarity_abstained":false,"governs_health_polarity":true,"manual_redelivery_banned":false"#,
        ),
        (
            ReachabilityVerdict::Expired {
                unobserved_for_secs: 660,
            },
            true,
            r#""verdict":"expired",{C},"decided_by":"in_band","reason":"ledger_unobserved_past_ttl","unobserved_for_secs":660,"health_polarity_abstained":true,"governs_health_polarity":true,"manual_redelivery_banned":false"#,
        ),
    ];
    for (verdict, governs, body) in cases {
        let expected = format!("{{{}}}", body.replace("{C}", COVERAGE));
        let wire = serde_json::to_string(&RelayVerdictReport::of(
            &compose_relay_verdict(verdict.clone()),
            governs,
        ))
        .expect("serialize report");
        assert_eq!(wire, expected, "{verdict:?}");
    }
}

/// `snapshot.rs` hands `observe_relay_verdict(..).in_band()` to
/// `destructive_warrant_bind`, whose `rule` picks PassLedger / RequireEpisode /
/// Deny from it. Pin that operand for each disk shape so the selection input
/// cannot drift.
#[test]
fn the_destructive_warrant_operand_is_pinned_per_disk_shape() {
    let shapes: [(
        u64,
        Vec<LedgerObligation>,
        Vec<ConfirmedDeliveryReceipt>,
        RowlessTurn,
        ReachabilityVerdict,
    ); 5] = [
        (
            8_705_000_000_000_000_001,
            Vec::new(),
            Vec::new(),
            RowlessTurn::None,
            ReachabilityVerdict::Reachable,
        ),
        (
            8_705_000_000_000_000_002,
            one_covered_one_uncovered(),
            vec![receipt((4_000, 4_400), GENERATION)],
            RowlessTurn::None,
            ReachabilityVerdict::Degraded {
                oldest_unsatisfied_age_secs: ROWLESS_OBLIGATION_AGE_SECS,
                uncovered_ranges: 1,
            },
        ),
        (
            8_705_000_000_000_000_003,
            vec![obligation(4_000, 4_800, 700)],
            Vec::new(),
            RowlessTurn::None,
            ReachabilityVerdict::Unreachable {
                oldest_unsatisfied_age_secs: 700,
                uncovered_ranges: 1,
            },
        ),
        (
            8_705_000_000_000_000_004,
            vec![obligation(4_000, 4_800, 1_100)],
            Vec::new(),
            RowlessTurn::None,
            ReachabilityVerdict::TransportUnknown {
                since_secs: 1_100,
                evidence: TransportUnknownEvidence::RestartBoundaryCrossed,
            },
        ),
        (
            8_705_000_000_000_000_005,
            one_covered_one_uncovered(),
            vec![receipt((4_000, 4_400), GENERATION)],
            RowlessTurn::OutlivedGrace,
            ReachabilityVerdict::unknown(
                ReachabilityUnknownReason::RowlessActiveTurn {
                    incarnation_live_obligations: 2,
                    uncovered_ranges: 1,
                    unproven_ranges: 0,
                },
                ROWLESS_OBLIGATION_AGE_SECS,
            ),
        ),
    ];
    for (channel_id, obligations, confirmed, rowless_turn, expected) in shapes {
        let observed = observe_rowless_channel(
            channel_id,
            obligations,
            proven_incarnation(),
            confirmed,
            rowless_turn,
        );
        assert_eq!(*observed.in_band(), expected, "channel {channel_id}");
        assert_eq!(observed.permits_health(), expected.permits_health());
    }

    let unowned = observe_relay_verdict(RelayVerdictProbe {
        provider: None,
        channel_id: 8_705_000_000_000_000_006,
        row_output_path: None,
        registry_output_path: None,
        pane_idle_confirmed: false,
        rowless_turn: RowlessTurn::None,
        placeholder_present: false,
        executor: ExecutorWitness::Present,
        now_epoch_ms: NOW_MS,
        process_started_at_epoch_ms: PROCESS_STARTED_MS,
    });
    assert_eq!(
        *unowned.in_band(),
        ReachabilityVerdict::unknown(ReachabilityUnknownReason::ProviderUnresolved, 0)
    );
}
