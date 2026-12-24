//! Offline replay of Claude transcripts through the writer's parser and seals.

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::shadow::capture::{SourceCapture, file_identity, stat};
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, MAX_READ_BYTES, ShadowProvider, SourceId,
};

const LOOKBACK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_BLOCKED_LOCATIONS: usize = 10;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NightlyReplaySummary {
    /// Transcripts with a usable replay verdict, including blocked transcripts.
    pub scanned: usize,
    pub blocked: usize,
    pub read_failed: usize,
    pub blocked_locations: Vec<(PathBuf, usize)>,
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

/// Scans transcript files updated within seven days of `as_of` (or after it, mid-scan), skipping
/// non-files and dangling symlinks; candidates of unknown age that cannot be read count as read failures.
pub fn scan_claude_transcripts(
    candidates: impl IntoIterator<Item = impl AsRef<Path>>,
    as_of: SystemTime,
) -> NightlyReplaySummary {
    let mut summary = NightlyReplaySummary::default();
    for path in candidates {
        match replay_candidate(path.as_ref(), as_of) {
            Ok(Some(verdict)) => {
                summary.scanned += 1;
                if let ReplayVerdict::Blocked(line) = verdict {
                    summary.blocked += 1;
                    if summary.blocked_locations.len() < MAX_BLOCKED_LOCATIONS {
                        summary
                            .blocked_locations
                            .push((path.as_ref().to_owned(), line));
                    }
                }
            }
            Ok(None) => {}
            Err(_) => summary.read_failed += 1,
        }
    }
    summary
}

/// `None` means the candidate was skipped. A verdict requires a stable source.
fn replay_candidate(path: &Path, as_of: SystemTime) -> io::Result<Option<ReplayVerdict>> {
    let meta = match stat::path(path) {
        Ok(meta) => meta,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && fs::symlink_metadata(path).is_ok_and(|entry| entry.is_symlink()) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !meta.is_file() || as_of.duration_since(meta.modified()?).unwrap_or_default() > LOOKBACK {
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
    let mut options = File::options();
    options.read(true);
    // A replacement FIFO must fail the regular-file check without waiting for a writer.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    let capture = SourceCapture::from_snapshot(source, file, end)?;
    replay_snapshot(capture, end).map(Some)
}

#[derive(Debug)]
pub(super) enum ReplayVerdict {
    Clean,
    Blocked(usize),
}

pub(super) fn replay_snapshot(mut capture: SourceCapture, end: u64) -> io::Result<ReplayVerdict> {
    let mut deriver = UnitDeriver::new(0, ShadowProvider::Claude);
    let mut blocked = false;
    let mut line = 0;
    while !blocked && capture.read_through() < end {
        let cursor = capture.read_through();
        let CaptureOutcome::Batch(batch) = capture.poll((end - cursor).min(MAX_READ_BYTES)) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        if capture.read_through() == cursor {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        blocked = batch.records.iter().any(|record| {
            line += 1;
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
    Ok(if blocked {
        ReplayVerdict::Blocked(line)
    } else {
        ReplayVerdict::Clean
    })
}
