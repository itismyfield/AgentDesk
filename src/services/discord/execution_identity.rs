//! Execution-identity read model for the #5071 T3 identity/fence series.
//!
//! This module is a READ MODEL: the authority for every destruction decision
//! lives downstream (T3-A1 and later), and this module only observes and
//! compares. Nothing here cancels a watcher, kills a tmux session or a process,
//! removes a registry entry, or writes any marker.
//!
//! The only backing store is the per-spawn `.spawn_nonce` marker that
//! `tmux_common::spawn_markers` already writes at each provider spawn. This slice adds
//! no durable row, no new marker file, and no new file format — it reuses
//! `read_spawn_nonce` verbatim. The `.generation` mtime identity conjunct keeps
//! its existing reader (`read_generation_file_mtime_ns`) and is deliberately
//! NOT folded in here: the T3 read model is `(tmux_session_name, spawn_nonce?)`
//! only.
//!
//! T3-A0 landed this model with no destructive consumer. T3-A1 wires the first
//! one: [`destruction_permitted_under_identity`] is the single decision point
//! the two H6 watcher-registry CAS sites consult, so `Enforce` now changes
//! runtime behaviour — but only on those two automatic paths, and only by
//! REFUSING. Nothing here cancels, kills, or removes anything itself.
//!
//! What this is NOT: an emission lease. A `Match` says the tmux session name
//! still denotes the spawn that was captured; it says nothing about a terminal
//! delivery the SAME incarnation may have in flight, and there is no shared lock
//! between the marker read and a concurrent spawn's rename.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::ExecutionIdentityMode;

use crate::services::session_host::resolve_session_temp_path;
use crate::services::tmux_common::spawn_markers::SPAWN_NONCE_SUFFIX;

/// Read the per-spawn nonce from the `.spawn_nonce` marker CONTENT. Returns
/// `None` when the marker is missing/unreadable/empty in BOTH the canonical
/// persistent location and the legacy `/tmp/` fallback. Unlike a missing mtime
/// (which the prior design folded into a `#0` key that COLLIDED across
/// respawns of the same tmux session name), a missing nonce yields `None` so
/// the key is simply unavailable — never a colliding key that would suppress a
/// real reset (#3087 Edge 3).
pub(in crate::services::discord) fn read_spawn_nonce(tmux_session_name: &str) -> Option<String> {
    #[cfg(any(test, feature = "test-support"))]
    tally_spawn_nonce_read(tmux_session_name);
    let path = resolve_session_temp_path(tmux_session_name, SPAWN_NONCE_SUFFIX)?;
    let raw = std::fs::read_to_string(&path).ok()?;
    let nonce = raw.trim();
    if nonce.is_empty() {
        return None;
    }
    Some(nonce.to_string())
}

/// #5399: per-session tally of `read_spawn_nonce` entries, so a test can assert
/// that a mode which would discard the answer makes no marker read at all.
///
/// Keyed by session name rather than kept as one process-wide counter: the lib
/// suite runs tests in parallel and other marker readers do not hold the shared
/// test env lock, so a global tally would drift under an unrelated test. Every
/// entry is counted, including one whose path does not resolve — the assertion
/// is about the attempt, not about finding a marker.
#[cfg(any(test, feature = "test-support"))]
static SPAWN_NONCE_READS_BY_SESSION: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(any(test, feature = "test-support"))]
fn tally_spawn_nonce_read(tmux_session_name: &str) {
    *SPAWN_NONCE_READS_BY_SESSION
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .entry(tmux_session_name.to_string())
        .or_default() += 1;
}

/// How many times `read_spawn_nonce` has been entered for `tmux_session_name`
/// in this process.
#[cfg(any(test, feature = "test-support"))]
pub fn spawn_nonce_reads_for(tmux_session_name: &str) -> u64 {
    SPAWN_NONCE_READS_BY_SESSION
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(tmux_session_name)
        .copied()
        .unwrap_or(0)
}

// Herdr executions compare the stored hosted record, not a `.spawn_nonce` marker.
#[path = "execution_identity/herdr_observation.rs"]
pub(crate) mod herdr_observation;

/// One tmux session's execution identity as the on-disk markers describe it.
///
/// `spawn_nonce` is `None` whenever the marker is missing, unreadable, or empty
/// — the same three cases `read_spawn_nonce` folds together. A `None` is an
/// absence of evidence and is never widened into a wildcard match; see
/// [`compare_spawn_nonce`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) struct SessionIncarnationRef {
    tmux_session_name: String,
    spawn_nonce: Option<String>,
}

/// The outcome of comparing a captured incarnation against the live one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum IncarnationObservation {
    /// Both sides carry a readable nonce and the two are byte-equal.
    Match,
    /// Both sides carry a readable nonce and the two differ: the session name
    /// now denotes a DIFFERENT spawn than the one that was captured.
    Mismatch,
    /// At least one side has no readable nonce, so the two spawns cannot be
    /// related at all. This is distinct from `Match`: an `Enforce` consumer must
    /// treat it as a deny, not as an identity proof.
    Unknown,
}

/// Compare a captured spawn nonce against the one read at observation time.
///
/// A readable nonce on BOTH sides is the only way to reach `Match`. Either side
/// being `None` yields `Unknown`, so a missing marker can never be mistaken for
/// proof that the captured spawn is still the live one — that widening is
/// exactly the `{name}#0` collision `.spawn_nonce` was introduced to avoid.
pub(in crate::services::discord) fn compare_spawn_nonce(
    captured: Option<&str>,
    current: Option<&str>,
) -> IncarnationObservation {
    match (captured, current) {
        (Some(captured), Some(current)) if captured == current => IncarnationObservation::Match,
        (Some(_), Some(_)) => IncarnationObservation::Mismatch,
        _ => IncarnationObservation::Unknown,
    }
}

impl SessionIncarnationRef {
    /// Capture the identity of `tmux_session_name` by reading the existing
    /// `.spawn_nonce` marker once. Reading is the whole operation: no marker is
    /// created, refreshed, or removed, so capturing is safe on any path.
    pub(in crate::services::discord) fn capture(tmux_session_name: &str) -> Self {
        Self {
            spawn_nonce: read_spawn_nonce(tmux_session_name),
            tmux_session_name: tmux_session_name.to_string(),
        }
    }

    /// Build a ref from an already-read nonce, for callers that captured the
    /// marker earlier in their own flow and only need the comparison.
    pub(in crate::services::discord) fn from_parts(
        tmux_session_name: &str,
        spawn_nonce: Option<String>,
    ) -> Self {
        Self {
            tmux_session_name: tmux_session_name.to_string(),
            spawn_nonce,
        }
    }

    pub(in crate::services::discord) fn tmux_session_name(&self) -> &str {
        &self.tmux_session_name
    }

    pub(in crate::services::discord) fn spawn_nonce(&self) -> Option<&str> {
        self.spawn_nonce.as_deref()
    }

    /// Re-read the marker for the same session name and compare it against the
    /// captured value.
    ///
    /// There is no shared lock between this read and a concurrent spawn's
    /// rename, so the answer describes the moment of the read and not a
    /// linearizable window; the design records that limit as a non-guarantee
    /// rather than papering over it with a retry loop.
    pub(in crate::services::discord) fn observe_current(&self) -> IncarnationObservation {
        let current = read_spawn_nonce(&self.tmux_session_name);
        compare_spawn_nonce(self.spawn_nonce.as_deref(), current.as_deref())
    }
}

#[derive(Debug)]
struct IncarnationObservationCounters {
    matched: AtomicU64,
    mismatched: AtomicU64,
    unknown: AtomicU64,
}

impl Default for IncarnationObservationCounters {
    fn default() -> Self {
        Self {
            matched: AtomicU64::new(0),
            mismatched: AtomicU64::new(0),
            unknown: AtomicU64::new(0),
        }
    }
}

static OBSERVATION_COUNTERS: OnceLock<IncarnationObservationCounters> = OnceLock::new();

fn counters() -> &'static IncarnationObservationCounters {
    OBSERVATION_COUNTERS.get_or_init(IncarnationObservationCounters::default)
}

/// Count and log one captured-vs-current comparison.
///
/// `Legacy` records nothing, matching the switch semantics where the nonce is
/// not consulted at all. `Observe` and `Enforce` both count; neither decides
/// anything here, because this module has no destructive branch to gate.
pub(in crate::services::discord) fn record_incarnation_observation(
    mode: ExecutionIdentityMode,
    site: &'static str,
    session_ref: &SessionIncarnationRef,
    observed: IncarnationObservation,
) {
    if !mode.records_identity_observations() {
        return;
    }
    let session_key = session_ref.tmux_session_name();
    match observed {
        IncarnationObservation::Match => {
            counters().matched.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(
                counter = "execution_identity_nonce_match",
                site,
                session_key,
                "captured spawn nonce still matches the live marker"
            );
        }
        IncarnationObservation::Mismatch => {
            counters().mismatched.fetch_add(1, Ordering::Relaxed);
            tracing::info!(
                counter = "execution_identity_nonce_mismatch",
                site,
                session_key,
                "spawn nonce changed under the same tmux session name"
            );
        }
        IncarnationObservation::Unknown => {
            counters().unknown.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(
                counter = "execution_identity_nonce_unknown",
                site,
                session_key,
                "no readable spawn nonce on one side; identity is unproven"
            );
        }
    }
}

/// Capture the live `.spawn_nonce` of `tmux_session_name` for a later re-read.
///
/// Reading is the whole operation, so capturing is safe on any path. `None`
/// means the marker is missing, unreadable, or empty — an absence of evidence
/// that [`compare_spawn_nonce`] never widens into a match.
pub fn capture_spawn_nonce(tmux_session_name: &str) -> Option<String> {
    SessionIncarnationRef::capture(tmux_session_name)
        .spawn_nonce()
        .map(str::to_string)
}

/// Re-read `tmux_session_name`'s marker, record the captured-vs-live comparison,
/// and answer whether a destructive registry removal may proceed under `mode`.
///
/// This is the #5071 T3-A1 decision point, and the only one. `Enforce` requires
/// a readable nonce on BOTH sides that compares equal, so a missing marker and a
/// changed marker are the same answer: deny (T3-R2). `Legacy` and `Observe`
/// always permit and differ only in whether the outcome moves a counter, which
/// keeps the pre-existing `(session, output_path, cancel pointer)` CAS as the
/// whole check outside `Enforce`.
///
/// #5399: a mode that neither counts nor refuses returns before the re-read, so
/// `Legacy` does no marker I/O here. That is a cost change, not an answer
/// change — the comparison it skips could only have been discarded.
///
/// The re-read runs inside the watcher-registry lock at both call sites, which
/// orders it against other registry mutations. It is NOT ordered against a
/// concurrent spawn's marker rename — no lock is shared with the spawn path — so
/// this re-check is not a linearizable fence and not an emission lease.
pub(in crate::services::discord) fn destruction_permitted_under_identity(
    mode: ExecutionIdentityMode,
    site: &'static str,
    tmux_session_name: &str,
    captured_spawn_nonce: Option<&str>,
) -> bool {
    if !mode.consults_spawn_nonce() {
        return true;
    }
    let captured = SessionIncarnationRef::from_parts(
        tmux_session_name,
        captured_spawn_nonce.map(str::to_string),
    );
    let observed = captured.observe_current();
    record_incarnation_observation(mode, site, &captured, observed);
    !mode.denies_on_incarnation_mismatch() || observed == IncarnationObservation::Match
}

#[cfg(test)]
fn observation_counts() -> (u64, u64, u64) {
    (
        counters().matched.load(Ordering::Relaxed),
        counters().mismatched.load(Ordering::Relaxed),
        counters().unknown.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tmux_common::spawn_markers::write_spawn_nonce;

    fn isolated_runtime_root() -> (tempfile::TempDir, crate::config::TestEnvVarGuard) {
        let root = tempfile::tempdir().expect("isolated runtime root");
        let env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
        (root, env)
    }

    fn unique_session(label: &str) -> String {
        format!("AgentDesk-5071-{label}-{}", uuid::Uuid::new_v4().simple())
    }

    #[cfg(unix)]
    #[test]
    fn readonly_marker_probes_never_create_sessions_or_normalize_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (root, _env) = isolated_runtime_root();
        let name = unique_session("readonly-source");
        let marker = std::path::PathBuf::from(
            crate::services::session_host::session_temp_path_read_only(&name, SPAWN_NONCE_SUFFIX),
        );
        let sessions = marker.parent().unwrap();
        assert_eq!(read_spawn_nonce(&name), None);
        assert!(!root.path().join("runtime").exists());
        std::fs::create_dir_all(sessions).unwrap();
        std::fs::set_permissions(sessions, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&marker, b"captured\n").unwrap();
        assert_eq!(read_spawn_nonce(&name).as_deref(), Some("captured"));
        assert_eq!(std::fs::read(&marker).unwrap(), b"captured\n");
        assert_eq!(
            std::fs::metadata(sessions).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(std::fs::read_dir(sessions).unwrap().count(), 1);
    }

    /// Fixed mutation gate (a): rewriting the absent-nonce arm of
    /// `compare_spawn_nonce` to `IncarnationObservation::Match` must fail here.
    /// Absence of evidence is not evidence of the same incarnation, so every
    /// shape that lacks a readable nonce on either side stays `Unknown`.
    #[test]
    fn absent_spawn_nonce_is_never_observed_as_a_match() {
        assert_eq!(
            compare_spawn_nonce(None, None),
            IncarnationObservation::Unknown
        );
        assert_eq!(
            compare_spawn_nonce(Some("a1b2"), None),
            IncarnationObservation::Unknown
        );
        assert_eq!(
            compare_spawn_nonce(None, Some("a1b2")),
            IncarnationObservation::Unknown
        );

        let (_root, _env) = isolated_runtime_root();
        let session = unique_session("absent-nonce");
        let captured = SessionIncarnationRef::capture(&session);
        assert_eq!(captured.spawn_nonce(), None);
        assert_eq!(captured.tmux_session_name(), session);
        assert_eq!(captured.observe_current(), IncarnationObservation::Unknown);

        // A nonce appearing only AFTER the capture is still not a match: the
        // captured side has nothing to compare against.
        write_spawn_nonce(&session).expect("write nonce after capture");
        assert_eq!(captured.observe_current(), IncarnationObservation::Unknown);
    }

    /// Fixed mutation gate (b): deleting the `captured == current` comparison in
    /// `compare_spawn_nonce` (so any two readable nonces report `Match`) must
    /// fail here. A respawn reuses the tmux session NAME, so the nonce is the
    /// only thing that separates the two incarnations.
    #[test]
    fn spawn_nonce_mismatch_under_the_same_session_name_is_observed_as_mismatch() {
        assert_eq!(
            compare_spawn_nonce(Some("a1b2"), Some("a1b2")),
            IncarnationObservation::Match
        );
        assert_eq!(
            compare_spawn_nonce(Some("a1b2"), Some("c3d4")),
            IncarnationObservation::Mismatch
        );

        let (_root, _env) = isolated_runtime_root();
        let session = unique_session("respawn-nonce");
        let first = write_spawn_nonce(&session).expect("first spawn nonce");
        let captured = SessionIncarnationRef::capture(&session);
        assert_eq!(captured.spawn_nonce(), Some(first.as_str()));
        assert_eq!(captured.observe_current(), IncarnationObservation::Match);

        let second = write_spawn_nonce(&session).expect("respawn nonce");
        assert_ne!(first, second, "each spawn mints a fresh nonce");
        assert_eq!(captured.observe_current(), IncarnationObservation::Mismatch);
    }

    /// `Legacy` does not consult the nonce, so it must not move any counter;
    /// `Observe` and `Enforce` both record. Counters are process-global, so this
    /// single test owns all three of them and asserts deltas — and it holds the
    /// shared env guard so the other counter-moving tests in this module cannot
    /// interleave.
    #[test]
    fn observation_counters_record_only_outside_legacy_mode() {
        let (_root, _env) = isolated_runtime_root();
        let session_ref = SessionIncarnationRef::from_parts("counter-probe", Some("a1b2".into()));
        let (matched_before, mismatched_before, unknown_before) = observation_counts();

        for observed in [
            IncarnationObservation::Match,
            IncarnationObservation::Mismatch,
            IncarnationObservation::Unknown,
        ] {
            record_incarnation_observation(
                ExecutionIdentityMode::Legacy,
                "t3a0_test",
                &session_ref,
                observed,
            );
        }
        assert_eq!(
            observation_counts(),
            (matched_before, mismatched_before, unknown_before),
            "Legacy must leave every observation counter untouched"
        );

        for mode in [
            ExecutionIdentityMode::Observe,
            ExecutionIdentityMode::Enforce,
        ] {
            for observed in [
                IncarnationObservation::Match,
                IncarnationObservation::Mismatch,
                IncarnationObservation::Unknown,
            ] {
                record_incarnation_observation(mode, "t3a0_test", &session_ref, observed);
            }
        }
        assert_eq!(
            observation_counts(),
            (
                matched_before + 2,
                mismatched_before + 2,
                unknown_before + 2
            ),
            "Observe and Enforce must each record one of every outcome"
        );
    }

    /// #5071 T3-A1: `destruction_permitted_under_identity` is the ONLY place a
    /// nonce turns into a refusal, so the whole mode x observation matrix is
    /// pinned here. Making the `Enforce` arm permit a `Mismatch`/`Unknown`, or
    /// making `Legacy`/`Observe` deny, must fail this test.
    #[test]
    fn only_enforce_denies_and_only_on_a_non_matching_incarnation() {
        let (_root, _env) = isolated_runtime_root();
        let live_session = unique_session("gate-matrix");
        let live = write_spawn_nonce(&live_session).expect("live spawn nonce");
        let absent_session = unique_session("gate-matrix-absent");
        assert_eq!(capture_spawn_nonce(&absent_session), None);

        // (session, captured nonce, shape) x mode -> permitted?
        for (session, captured, shape, matches) in [
            (&live_session, Some(live.as_str()), "match", true),
            (&live_session, Some("stale-nonce"), "mismatch", false),
            (&live_session, None, "captured-absent", false),
            (&absent_session, Some(live.as_str()), "live-absent", false),
        ] {
            for mode in [
                ExecutionIdentityMode::Legacy,
                ExecutionIdentityMode::Observe,
            ] {
                assert!(
                    destruction_permitted_under_identity(mode, "t3a1_test", session, captured),
                    "{mode:?} never denies ({shape})"
                );
            }
            assert_eq!(
                destruction_permitted_under_identity(
                    ExecutionIdentityMode::Enforce,
                    "t3a1_test",
                    session,
                    captured,
                ),
                matches,
                "Enforce permits only an exact captured/live nonce match ({shape})"
            );
        }
    }

    /// #5399: `Legacy` discards the comparison, so it must not pay for the
    /// marker read that produces it. Deleting the mode short-circuit at the top
    /// of `destruction_permitted_under_identity` moves this session's read
    /// tally and fails the first assertion; the `Observe`/`Enforce` arms are the
    /// control that the short-circuit did not silence the read for the modes
    /// that consume it.
    ///
    /// The tally is keyed by session name, so this test needs no exclusive hold
    /// on the process-global observation counters.
    #[test]
    fn legacy_makes_no_marker_read_at_the_decision_point() {
        let (_root, _env) = isolated_runtime_root();
        let session = unique_session("legacy-dead-io");
        let nonce = write_spawn_nonce(&session).expect("spawn nonce");
        let baseline = spawn_nonce_reads_for(&session);

        for _ in 0..3 {
            assert!(
                destruction_permitted_under_identity(
                    ExecutionIdentityMode::Legacy,
                    "t3a1_test",
                    &session,
                    Some(nonce.as_str()),
                ),
                "Legacy permits regardless of the nonce, exactly as before #5399"
            );
        }
        assert_eq!(
            spawn_nonce_reads_for(&session),
            baseline,
            "Legacy must not read a marker whose comparison it throws away"
        );

        for (mode, reads_after) in [
            (ExecutionIdentityMode::Observe, baseline + 1),
            (ExecutionIdentityMode::Enforce, baseline + 2),
        ] {
            assert!(
                destruction_permitted_under_identity(
                    mode,
                    "t3a1_test",
                    &session,
                    Some(nonce.as_str()),
                ),
                "{mode:?} still permits a matching nonce"
            );
            assert_eq!(
                spawn_nonce_reads_for(&session),
                reads_after,
                "{mode:?} consumes the comparison, so it must still re-read the marker"
            );
        }
    }

    /// T3-A0 landed the read model with no destructive consumer. The compiled-in
    /// default stays `Legacy` after T3-A1 wires the first one, so an untouched
    /// config still reads no nonce and records no observation.
    #[test]
    fn execution_identity_modes_keep_a0_non_destructive() {
        assert_eq!(
            ExecutionIdentityMode::default(),
            ExecutionIdentityMode::Legacy
        );
        assert!(!ExecutionIdentityMode::Legacy.records_identity_observations());
        assert!(ExecutionIdentityMode::Observe.records_identity_observations());
        assert!(ExecutionIdentityMode::Enforce.records_identity_observations());
        assert!(!ExecutionIdentityMode::Legacy.denies_on_incarnation_mismatch());
        assert!(!ExecutionIdentityMode::Observe.denies_on_incarnation_mismatch());
        assert!(ExecutionIdentityMode::Enforce.denies_on_incarnation_mismatch());
    }
}
