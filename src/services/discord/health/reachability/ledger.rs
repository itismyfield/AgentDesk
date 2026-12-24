//! The durable obligation ledger — 4987 S1 second half (#5071 T4-B2). One
//! JSON file per `(provider, channel_id)` holds the bound incarnation, the
//! byte cursor, and the obligations seen and not yet retired — on disk
//! because 4987 §2.2's "should have been delivered" term must outlive the
//! process, or every restart re-reads a fresh zero.
//!
//! Storage follows [`super::super::super::outbound::completed_turn_ledger`]
//! exactly: a dedicated `runtime/` subtree, `delivery_record::lock_record_path`
//! for the flock, `runtime_store::atomic_write` for the write. **No new lock
//! mechanism and no migration** (4987 §5.2). It is a host-local sidecar, NOT
//! a cluster authority (4987 §-1.5).
//!
//! Obligations leave only by incarnation retirement or a typed `ClassifiedDrop` at the cap;
//! receipts never subtract one, so a live obligation means "not yet subtracted", not "undelivered".

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::discovery::TranscriptFileId;
use crate::services::discord::runtime_store;
use crate::services::provider::ProviderKind;

/// Sidecar subtree, kept out of the old-binary reaper's scan set.
const REACHABILITY_LEDGER_DIR: &str = "discord_reachability_ledger";

/// Schema version of the on-disk file. A different version is rejected, not
/// migrated; mutation entry points error rather than replace it with an
/// empty claim.
const LEDGER_SCHEMA_VERSION: u32 = 1;

/// The incarnation a ledger is bound to — 4987 §-1.3's `IncarnationRange`
/// minus the byte range, which the individual obligations carry. A `None`
/// `spawn_nonce` is never treated as a match for a `Some` (4987 §-1.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::discord) struct LedgerIncarnation {
    pub tmux_session_name: String,
    pub generation_mtime_ns: i64,
    #[serde(default)]
    pub spawn_nonce: Option<String>,
    pub transcript_dev: u64,
    pub transcript_ino: u64,
}

impl LedgerIncarnation {
    pub(in crate::services::discord) fn identity(&self) -> TranscriptFileId {
        TranscriptFileId {
            dev: self.transcript_dev,
            ino: self.transcript_ino,
        }
    }
}

/// One unsatisfied obligation: the byte range and when it was first seen.
/// The timestamp is raw rather than pre-bucketed because 4987 §3.4 makes the
/// age histogram the OUTPUT of the 30-day observation, and pre-bucketing
/// would bake in the very thresholds §10 lists as NO-GO for this slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::discord) struct LedgerObligation {
    pub start: u64,
    pub end: u64,
    pub first_observed_at_epoch_ms: u64,
}

/// Cumulative observation history informs coverage completeness without
/// changing the reachability verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::discord) struct LedgerCounters {
    /// Ticks that reached the ledger for this channel.
    #[serde(default)]
    pub ticks: u64,
    /// Every obligation ever appended.
    #[serde(default)]
    pub total_obligations: u64,
    /// Obligations retired by each typed reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired_receipt_covered: Option<u64>,
    #[serde(default)]
    pub retired_classified_drop: u64,
    #[serde(default)]
    pub retired_incarnation: u64,
    /// Ticks whose tail read did not see a whole record.
    #[serde(default)]
    pub incomplete_observations: u64,
}

/// The per-channel durable ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::discord) struct ReachabilityLedger {
    pub schema_version: u32,
    pub incarnation: LedgerIncarnation,
    /// Where the tail cursor resumes.
    pub cursor_offset: u64,
    /// Where this incarnation's observation STARTED; bytes before it were never read, so their absence from `obligations` is evidence of nothing.
    pub bootstrap_offset: u64,
    /// Transcript length at the previous tick — the "file is advancing" half of 4987 §-1.4's positive incarnation-alive evidence.
    pub last_observed_len: u64,
    pub obligations: Vec<LedgerObligation>,
    #[serde(default)]
    pub counters: LedgerCounters,
}

impl ReachabilityLedger {
    /// The obligations this ledger currently holds: "observed and not yet
    /// subtracted", NOT "undelivered".
    pub(in crate::services::discord) fn live_obligations(&self) -> &[LedgerObligation] {
        &self.obligations
    }
}

fn ledger_root() -> Option<PathBuf> {
    runtime_store::runtime_root().map(|root| root.join(REACHABILITY_LEDGER_DIR))
}

/// `<runtime_root>/discord_reachability_ledger/<provider>/<channel_id>.json`.
pub(in crate::services::discord) fn ledger_path(
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<PathBuf> {
    ledger_root().map(|root| {
        root.join(provider.as_str())
            .join(format!("{channel_id}.json"))
    })
}

/// Read bytes and commit time from one open file so atomic replacement cannot mix observations.
pub(super) fn read_ledger_snapshot_at(
    path: &Path,
) -> (Option<ReachabilityLedger>, bool, Option<u64>) {
    match fs::File::open(path) {
        Ok(file) => read_ledger_snapshot_file(file),
        Err(error) => (None, error.kind() != std::io::ErrorKind::NotFound, None),
    }
}

pub(super) fn read_ledger_snapshot_file(
    mut file: fs::File,
) -> (Option<ReachabilityLedger>, bool, Option<u64>) {
    use std::io::Read;
    let committed_at = file
        .metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok());
    let mut content = String::new();
    let ledger = file
        .read_to_string(&mut content)
        .ok()
        .and_then(|_| serde_json::from_str::<ReachabilityLedger>(&content).ok())
        .filter(|ledger| ledger.schema_version == LEDGER_SCHEMA_VERSION);
    (ledger, true, committed_at)
}

/// Whether the file exists at all — distinguishes "no ledger yet" from "a
/// ledger that would not parse", which [`read_ledger_at`]'s `None` merges.
pub(in crate::services::discord) fn ledger_file_exists(path: &Path) -> bool {
    path.is_file()
}
