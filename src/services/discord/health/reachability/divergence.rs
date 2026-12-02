//! Row coordinate ↔ independently resolved coordinate comparison — 4987 §-1.5 divergence, S4 (#5071 T4-B4). #4986 형상1 was one channel whose in-flight row and live watcher registry named different transcripts; this module compares file **identity** ([`TranscriptFileId`], the `(dev, ino)` pair) rather than path strings, so equal-size different-inode files differ and the same file reached via a symlink or `..` alias agrees.
//!
//! Every outcome is descriptive only (4987 §9.2 S4): nothing here produces a `ReachabilityVerdict`, feeds `RelayStallState`, or authorizes recovery, redelivery, or any destructive action — [`RowCoordinateDivergence::unknown_reason`] only names the [`ReachabilityUnknownReason`] the T4-B6 composition may spell from a non-GREEN outcome, and `obligation`/`ledger` must never depend on this module.
//!
//! Two fail-closed shapes, not one: when the independently resolved side (or both sides) fails to stat, no identity is comparable and the outcome is silent [`RowCoordinateDivergence::Unknown`] (`discovery`'s fail-closed discipline). When the row side fails to stat while the independent side is alive, that is the designed detection, not a retreat — [`RowCoordinateDivergence::RowPathUnresolvableWhileRegistryLive`], mapping to `TranscriptCoordinateDivergence` and firing `reachability_row_coordinate_divergence`. `stat_transcript` answers `None` uniformly for ENOENT, a directory, a broken symlink, and EACCES, so this comparison offers no permission-vs-absence distinction.

use crate::services::discord::idle_relay_drift::{DRIFT_STATE_TTL, DriftState, decide_drift_warn};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

type LogState = ((CoordinateObservation, CoordinateObservation), DriftState);
static LOGS: LazyLock<Mutex<HashMap<(String, u64), LogState>>> = LazyLock::new(Mutex::default);

use super::discovery::{TranscriptFileId, stat_transcript};
use super::verdict::ReachabilityUnknownReason;

/// One comparison operand, as data: what a single stat observed. Produced by
/// [`CoordinateObservation::observe`] (the I/O adapter) and consumed by
/// [`divergence`] (the pure comparison), so the §9.4 pure/I-O split is a
/// module seam rather than a convention inside one function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum CoordinateObservation {
    /// The caller had no path to offer for this operand.
    NotOffered,
    /// A path was offered but did not stat to an existing regular file
    /// (missing, EACCES, a directory, a broken symlink). Readability is not
    /// part of this — see [`stat_transcript`].
    Unresolvable,
    /// The path resolved to a regular file with this identity.
    Resolved(TranscriptFileId),
}

impl CoordinateObservation {
    /// Stat one operand. Blank and whitespace-only paths are `NotOffered` —
    /// the reading `resolve_bound_selector` gives them: a row that never
    /// carried a path is not a row whose path failed to stat.
    pub(in crate::services::discord) fn observe(path: Option<&str>) -> Self {
        let Some(path) = path.map(str::trim).filter(|path| !path.is_empty()) else {
            return Self::NotOffered;
        };
        match stat_transcript(Path::new(path)) {
            Some(stat) => Self::Resolved(stat.file_id),
            None => Self::Unresolvable,
        }
    }
}

/// The outcome of comparing the in-flight row's transcript coordinate against
/// the independently resolved one. Descriptive only — see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum RowCoordinateDivergence {
    /// No row coordinate was offered. Not a defect for this comparison:
    /// obligation production is row-independent (I14), and a live turn with no
    /// row at all is `RowlessActiveTurn`'s business, not divergence's.
    NoRowCoordinate,
    /// A row coordinate was offered but no independently resolved coordinate
    /// was (typically: no live watcher binding). Nothing to compare against.
    NoIndependentCoordinate,
    /// Both coordinates name the same file identity. The path strings may
    /// still differ (symlink, `..` alias) — that is agreement, not divergence.
    SameFile,
    /// Both coordinates resolved, to different files: the #4986 형상1
    /// contradiction observed directly, immune to the equal-size mask of
    /// §-1.4 counterexample 4 because size is not part of identity.
    Diverged,
    /// The row's path does not stat while the independently resolved
    /// transcript is alive — #4986 형상1's exact shape, 4987 §-1.4's
    /// `RowPathUnresolvableWhileRegistryLive` derived signal.
    RowPathUnresolvableWhileRegistryLive,
    /// The independently resolved side (or both sides) failed to stat, so no
    /// comparison could be made. Never asserted as divergence.
    Unknown,
}

impl RowCoordinateDivergence {
    pub(in crate::services::discord) const fn as_str(self) -> &'static str {
        match self {
            Self::NoRowCoordinate => "no_row_coordinate",
            Self::NoIndependentCoordinate => "no_independent_coordinate",
            Self::SameFile => "same_file",
            Self::Diverged => "diverged",
            Self::RowPathUnresolvableWhileRegistryLive => {
                "row_path_unresolvable_while_registry_live"
            }
            Self::Unknown => "unknown",
        }
    }

    /// Whether this outcome is one of the two 4987 §-1.4 non-GREEN shapes.
    /// It marks; it does not act — `true` is not permission for redelivery,
    /// recovery, or any destructive step (4987 §7.1 / I15).
    pub(in crate::services::discord) const fn is_non_green_signal(self) -> bool {
        // Spelled out rather than collapsed so a new variant must choose a
        // side here before it compiles (`authorizes_redelivery`'s device).
        match self {
            Self::Diverged | Self::RowPathUnresolvableWhileRegistryLive => true,
            Self::NoRowCoordinate
            | Self::NoIndependentCoordinate
            | Self::SameFile
            | Self::Unknown => false,
        }
    }

    /// The [`ReachabilityUnknownReason`] a non-GREEN outcome maps to when the
    /// T4-B6 composition spells it. The two shapes arrive here on different
    /// warrants, and only one of them is named by a test in the design:
    /// `RowPathUnresolvableWhileRegistryLive` is the shape 4987 §6.2's
    /// mutation test (:926-936) writes out — an unresolvable row path beside a
    /// live resolved transcript, expecting
    /// `Unknown{TranscriptCoordinateDivergence}`. `Diverged` appears in no
    /// test there; it maps to the same reason on the strength of the enum
    /// definition (4987:705), which defines the reason as
    /// `행 좌표 ≠ 독립 해결 좌표`. Comparison failures map to nothing: an
    /// unobservable operand is not a divergence claim, and
    /// `TranscriptUnresolved` belongs to `discovery`, not to this comparison.
    pub(in crate::services::discord) const fn unknown_reason(
        self,
    ) -> Option<ReachabilityUnknownReason> {
        match self {
            Self::Diverged | Self::RowPathUnresolvableWhileRegistryLive => {
                Some(ReachabilityUnknownReason::TranscriptCoordinateDivergence)
            }
            Self::NoRowCoordinate
            | Self::NoIndependentCoordinate
            | Self::SameFile
            | Self::Unknown => None,
        }
    }
}

/// The pure comparison — 4987 §6.2's
/// `divergence(row_coordinate, independently_resolved_coordinate)`. Reads no
/// clock and opens no file. Every observation pair is named, with no wildcard
/// arm, so a new [`CoordinateObservation`] variant fails to compile here until
/// someone decides its rows.
pub(in crate::services::discord) fn divergence(
    row_coordinate: CoordinateObservation,
    independently_resolved_coordinate: CoordinateObservation,
) -> RowCoordinateDivergence {
    use CoordinateObservation as Obs;

    match (row_coordinate, independently_resolved_coordinate) {
        (Obs::NotOffered, Obs::NotOffered | Obs::Unresolvable | Obs::Resolved(_)) => {
            RowCoordinateDivergence::NoRowCoordinate
        }
        (Obs::Unresolvable | Obs::Resolved(_), Obs::NotOffered) => {
            RowCoordinateDivergence::NoIndependentCoordinate
        }
        (Obs::Unresolvable, Obs::Resolved(_)) => {
            RowCoordinateDivergence::RowPathUnresolvableWhileRegistryLive
        }
        (Obs::Unresolvable | Obs::Resolved(_), Obs::Unresolvable) => {
            RowCoordinateDivergence::Unknown
        }
        (Obs::Resolved(row), Obs::Resolved(resolved)) => {
            // Limit of the identity being compared: `TranscriptFileId` is
            // `(dev, ino)` and nothing else — no generation number, no birth
            // time — so this equality cannot distinguish "the same file" from
            // "an inode number the OS handed out again". A transcript deleted
            // and recreated onto the same `(dev, ino)` reads as `SameFile`.
            if row == resolved {
                RowCoordinateDivergence::SameFile
            } else {
                RowCoordinateDivergence::Diverged
            }
        }
    }
}

/// Compare the two sequential stats; only logging is deduplicated by their identities.
/// Changed pairs warn immediately, repeats summarize every ten minutes, and clearing is logged.
pub(in crate::services::discord) fn observe_row_coordinate_divergence(
    provider: &str,
    channel_id: u64,
    row_output_path: Option<&str>,
    registry_output_path: Option<&str>,
) -> RowCoordinateDivergence {
    let row = CoordinateObservation::observe(row_output_path);
    let registry = CoordinateObservation::observe(registry_output_path);
    let identities = (row, registry);
    let outcome = divergence(row, registry);
    let now = tokio::time::Instant::now().into_std();
    let mut logs = LOGS.lock().unwrap_or_else(|e| e.into_inner());
    logs.retain(|_, (_, log)| now.saturating_duration_since(log.last_touched_at) < DRIFT_STATE_TTL);
    let key = (provider.to_owned(), channel_id);
    if !outcome.is_non_green_signal() {
        if logs.remove(&key).is_some() {
            tracing::info!(
                provider,
                channel_id,
                outcome = outcome.as_str(),
                "reachability_row_coordinate_divergence_cleared"
            );
        }
        return outcome;
    }
    let state = logs
        .entry(key)
        .or_insert_with(|| (identities, DriftState::new(now)));
    if state.0 != identities {
        *state = (identities, DriftState::new(now));
    }
    let decision = decide_drift_warn(&mut state.1, now, std::time::Duration::from_secs(600));
    if decision.emit {
        tracing::warn!(
            counter = "reachability_row_coordinate_divergence",
            provider,
            channel_id,
            row_output_path = row_output_path.unwrap_or(""),
            registry_output_path = registry_output_path.unwrap_or(""),
            outcome = outcome.as_str(),
            since_previous_log_secs = decision.since_previous_log_secs,
            "in-flight row and independently resolved transcript disagree by file identity; \
             descriptive signal only — no verdict changes here and no redelivery or \
             destructive action is authorized (4987 S4) (suppressed {} times since previous log)",
            decision.suppressed_count
        );
    }
    outcome
}

#[cfg(test)]
mod tests {
    #[path = "log_flood_tests.rs"]
    mod log_flood_tests;
}
