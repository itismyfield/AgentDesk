//! Row-independent transcript resolution — 4987 §-1.3 (#5071 T4-B1).
//!
//! The transcript is resolved from the watcher registry's `output_path`, never
//! from the inflight row, and compared by file **identity** rather than path
//! string, because #4986 형상1 had one live file and one ENOENT under names a
//! string comparison cannot separate. A path that does not resolve is
//! [`ReachabilityUnknownReason::TranscriptUnresolved`] — `Unknown`, never
//! `Reachable`. Nothing here reads a clock or produces a verdict.

use std::path::{Path, PathBuf};

use super::verdict::ReachabilityUnknownReason;

/// A transcript file's identity: the file itself, never the path that led to
/// it (4987 §-1.3 — `transcript_file_id: (dev, ino)`).
///
/// Size is deliberately NOT part of identity. 4987 §-1.4 counterexample 4 is a
/// wrapper and a native transcript of *equal size* and different inode; folding
/// size in would let that pair compare equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) struct TranscriptFileId {
    pub(in crate::services::discord) dev: u64,
    pub(in crate::services::discord) ino: u64,
}

/// One stat of a transcript: its identity plus the length observed at that
/// moment. Length is not identity; it is the "file is advancing" half of the
/// positive incarnation-alive evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) struct TranscriptStat {
    pub(in crate::services::discord) file_id: TranscriptFileId,
    pub(in crate::services::discord) len: u64,
}

/// The registry transcript the observation task resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) struct ResolvedTranscript {
    pub(in crate::services::discord) path: PathBuf,
    pub(in crate::services::discord) stat: TranscriptStat,
}

/// Stat one candidate path, returning `None` for anything that is not an
/// existing regular file (missing, a directory, a broken symlink, or a stat
/// that fails outright — e.g. EACCES from an unsearchable parent directory).
///
/// Readability is NOT checked, and nothing downstream may assume it: `metadata`
/// needs no read permission on the file itself, so a mode-000 transcript stats
/// clean and comes back `Some` (measured). Whether the tail can actually be
/// read is the reader's problem, not this ladder's.
pub(in crate::services::discord) fn stat_transcript(path: &Path) -> Option<TranscriptStat> {
    // `metadata` follows symlinks on purpose: a transcript reached through a
    // symlink is the same file, and identity is taken from the target.
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(TranscriptStat {
        file_id: file_id_of(&meta),
        len: meta.len(),
    })
}

/// Extract `(dev, ino)` from an already-taken `Metadata`.
///
/// Unix-only, which is why the whole module is `#[cfg(unix)]` at its
/// declaration site: Windows exposes no stable file index through
/// `std::fs::Metadata`, and a synthesized identity would be a lie in exactly
/// the comparison this file exists to make.
pub(in crate::services::discord) fn file_id_of(meta: &std::fs::Metadata) -> TranscriptFileId {
    use std::os::unix::fs::MetadataExt;

    TranscriptFileId {
        dev: meta.dev(),
        ino: meta.ino(),
    }
}

/// Resolve the watcher registry's `output_path`, fail-closed to
/// `TranscriptUnresolved` when it is not an existing regular file.
pub(in crate::services::discord) fn resolve_registry_transcript(
    path: &Path,
) -> Result<ResolvedTranscript, ReachabilityUnknownReason> {
    let stat = stat_transcript(path).ok_or(ReachabilityUnknownReason::TranscriptUnresolved)?;
    Ok(ResolvedTranscript {
        path: path.to_path_buf(),
        stat,
    })
}
