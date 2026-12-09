//! Unreferenced retired evidence expires after the retention window, or immediately if its
//! transcript is missing.
use super::*;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

/// How long unreferenced retired evidence remains eligible for replay.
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

/// Whether no queue, native settlement, receipt or cleanup still owns the entry.
fn retired(passive: &Passive) -> bool {
    passive.state != "retained"
        && passive.registration.as_ref().is_none_or(|registration| {
            registration
                .native_settlement
                .as_ref()
                .is_none_or(|s| s.outcome.is_some() && s.cleanup_complete)
        })
}

impl Snapshot {
    /// Removes retired passive entries once their unreferenced interval expires or their
    /// unreferenced transcript is missing. Returns the number removed.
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
        let mut paths = HashMap::new();
        let before = self.passive.len();
        self.passive.retain_mut(|passive| {
            let path = transcript(passive);
            if !retired(passive) || path.is_some_and(|path| read.contains(path)) {
                if passive.retired_at.take().is_some() {
                    passive.encoded = None;
                }
                return true;
            }
            if let Some(path) = path {
                let status = paths.entry(path.to_path_buf()).or_insert_with(|| {
                    std::fs::metadata(path)
                        .map(|_| ())
                        .map_err(|error| error.kind())
                });
                match status {
                    Ok(()) => {}
                    Err(std::io::ErrorKind::NotFound) => return false,
                    Err(_) => return true,
                }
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
