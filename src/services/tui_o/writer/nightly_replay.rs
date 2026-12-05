//! Offline replay of Claude transcripts through the writer's parser and seals.

use std::fmt;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::shadow::capture::{SourceCapture, file_identity};
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, MAX_READ_BYTES, ShadowProvider, SourceId,
};

const LOOKBACK: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NightlyReplaySummary {
    /// Transcripts with a usable replay verdict, including blocked transcripts.
    pub scanned: usize,
    pub blocked: usize,
    pub read_failed: usize,
}

impl fmt::Display for NightlyReplaySummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "claude_transcript_replay scanned={} blocked={}/{} read_failed={}",
            self.scanned, self.blocked, self.scanned, self.read_failed
        )
    }
}

/// Scans caller-supplied Claude transcript paths with mtimes in the seven days ending at `as_of`,
/// inclusive. Missing or unreadable candidates count as read failures even if their age is unknown.
pub fn scan_claude_transcripts(
    candidates: impl IntoIterator<Item = impl AsRef<Path>>,
    as_of: SystemTime,
) -> NightlyReplaySummary {
    let mut summary = NightlyReplaySummary::default();
    for path in candidates {
        match replay_candidate(path.as_ref(), as_of) {
            Ok(Some(blocked)) => {
                summary.scanned += 1;
                summary.blocked += usize::from(blocked);
            }
            Ok(None) => {}
            Err(_) => summary.read_failed += 1,
        }
    }
    summary
}

/// `None` means the candidate is outside the time window. A verdict requires a stable source.
fn replay_candidate(path: &Path, as_of: SystemTime) -> io::Result<Option<bool>> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if !as_of
        .duration_since(meta.modified()?)
        .is_ok_and(|age| age <= LOOKBACK)
    {
        return Ok(None);
    }
    let end = meta.len();
    let (dev, ino) = file_identity(&meta);
    let source = SourceId {
        session_id: String::new(),
        path: path.to_owned(),
        dev,
        ino,
    };
    let mut capture = SourceCapture::open_snapshot(source, end)?;
    let mut deriver = UnitDeriver::new(0, ShadowProvider::Claude);
    let mut blocked = false;
    while !blocked && capture.read_through() < end {
        let cursor = capture.read_through();
        let CaptureOutcome::Batch(batch) = capture.poll((end - cursor).min(MAX_READ_BYTES)) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        if capture.read_through() == cursor {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        blocked = batch.records.iter().any(|record| {
            deriver
                .derive(record)
                .into_iter()
                .any(|item| matches!(item, Derived::Blocked { .. }))
        });
    }
    // Recheck the path and tail guard after derivation, including when it ended early on Blocked.
    if capture.file_len()? < end || matches!(capture.poll(0), CaptureOutcome::Anomaly(_)) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(blocked))
}
