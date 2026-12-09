//! Settled evidence is dropped once no reader can meet its transcript rows again: the transcript is
//! gone, or no live entry reads it and it has not changed for the retention window. A path-less
//! entry names no transcript, so it goes that long after it was first seen retired.
use super::*;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

/// How long a transcript nobody wrote keeps its injected-frame evidence.
pub(super) const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A blocking transaction prunes at most this often; a handle's first transaction always does.
const EVERY: Duration = Duration::from_secs(60 * 60);

impl Registry {
    /// Prunes retired evidence inside a blocking transaction once the last prune is old enough.
    pub(super) fn prune_due(&self, state: &mut Snapshot) {
        let mut pruned = self.pruned.lock().unwrap_or_else(|e| e.into_inner());
        if pruned.is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        *pruned = Some(Instant::now());
        drop(pruned);
        let removed = state.prune_retired(SystemTime::now());
        if removed > 0 {
            tracing::info!(removed, path = %self.path.display(), "retired frame evidence pruned");
        }
    }
}

/// The transcript holding the entry's rows; `None` when it names none.
fn transcript(passive: &Passive) -> Option<&Path> {
    let entry = passive.entry.as_ref().map(|e| e.path.as_path());
    let source = (passive.registration.as_ref())
        .and_then(|r| r.source.as_ref())
        .map(|s| s.transcript.as_path());
    entry
        .filter(|path| !path.as_os_str().is_empty())
        .or(source.filter(|path| !path.as_os_str().is_empty()))
}

/// Whether no queue, native settlement or cleanup still owns the entry. A keyless V1 entry's
/// state only says whether it ever saw a receipt.
fn retired(passive: &Passive) -> bool {
    let Some(registration) = &passive.registration else {
        return true;
    };
    passive.state != "retained"
        && (registration.native_settlement.as_ref())
            .is_none_or(|s| s.outcome.is_some() && s.cleanup_complete)
}

/// A transcript is unread once it is gone or has not changed for the retention window; any other
/// stat failure keeps its evidence.
fn unread(path: &Path, now: SystemTime) -> bool {
    match std::fs::metadata(path) {
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        Ok(meta) => (meta.modified().ok())
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|idle| idle >= RETENTION),
    }
}

impl Snapshot {
    /// Removes retired passive entries whose transcript is unread and not read by any live,
    /// planned or still-owned entry; returns how many went.
    pub(super) fn prune_retired(&mut self, now: SystemTime) -> usize {
        let epoch = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |at| at.as_secs());
        let read: HashSet<PathBuf> = (self.live.iter().map(|b| b.entry.path.clone()))
            .chain(
                (self.planned.iter())
                    .filter_map(|r| r.source.as_ref().map(|s| s.transcript.clone())),
            )
            .chain(
                (self.passive.iter())
                    .filter(|p| !retired(p))
                    .filter_map(|p| transcript(p).map(Path::to_path_buf)),
            )
            .collect();
        let mut stale = HashMap::<PathBuf, bool>::new();
        let before = self.passive.len();
        self.passive.retain_mut(|passive| {
            if !retired(passive) {
                return true;
            }
            if let Some(path) = transcript(passive) {
                if read.contains(path) {
                    return true;
                }
                return !*(stale.entry(path.to_path_buf())).or_insert_with(|| unread(path, now));
            }
            match passive.retired_at {
                Some(at) => epoch.saturating_sub(at) < RETENTION.as_secs(),
                None => {
                    passive.retired_at = Some(epoch);
                    passive.encoded = None;
                    true
                }
            }
        });
        before - self.passive.len()
    }
}
