//! Retired evidence expires when its unreferenced transcript goes missing or grows stale; passive
//! evidence whose transcript is gone is dropped unless a native settlement still owns it.
use super::*;
use crate::services::tui_prompt_dedupe::{binding_events, try_peek_transcript_paths};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

/// How long unreferenced retired evidence remains eligible for replay.
pub(super) const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A blocking transaction prunes at most this often; a handle's first transaction always does.
const EVERY: Duration = Duration::from_secs(60 * 60);

impl Registry {
    /// Gives an idle V2 ledger a pruning opportunity without migrating V1 or creating a ledger.
    pub fn prune_idle() -> Result<(), String> {
        let path = path()?;
        if !path.try_exists().map_err(|error| error.to_string())? {
            return Ok(());
        }
        Self::shared(path).locked(true, |_| Ok(()), |_| Ok(()))
    }

    /// Prunes retired evidence inside a blocking transaction once the last prune is old enough.
    pub(super) fn prune_due(&self, state: &mut Snapshot) {
        let mut pruned = self.state.pruned.lock().unwrap_or_else(|e| e.into_inner());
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

fn reader_paths() -> Option<HashSet<PathBuf>> {
    let resumes = binding_events::resume_transcript_paths().ok()?;
    let readers = try_peek_transcript_paths().ok()?;
    Some(resumes.into_iter().chain(readers).collect())
}

/// The transcript holding the entry's rows; `None` when it names none.
fn transcript(passive: &Digested<Passive>) -> Option<&Path> {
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

fn executed(passive: &Passive) -> bool {
    passive
        .registration
        .as_ref()
        .and_then(|r| r.native_settlement.as_ref())
        .and_then(|s| s.outcome.as_ref())
        .is_some_and(|o| o.disposition == native::Disposition::Executed)
}

impl Snapshot {
    pub(super) fn drop_lost(&mut self) {
        let mut seen = HashMap::new();
        for path in self.passive.iter().filter_map(transcript) {
            seen.entry(path).or_insert_with(|| {
                std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            });
        }
        let gone: HashSet<PathBuf> = seen
            .into_iter()
            .filter(|(_, gone)| *gone)
            .map(|(path, _)| path.to_path_buf())
            .collect();
        if gone.is_empty() {
            return;
        }
        self.passive.retain(|passive| {
            let owned = (passive.registration.as_ref())
                .and_then(|r| r.native_settlement.as_ref())
                .is_some_and(|s| s.outcome.is_none() || !s.cleanup_complete);
            owned
                || executed(passive)
                || transcript(passive).is_none_or(|path| !gone.contains(path))
        });
    }

    /// Removes retired passive entries with no reader after the transcript goes missing or
    /// both the entry and the transcript have aged out. Returns the number removed.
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
        let mut readers = None;
        let before = self.passive.len();
        self.passive.retain_mut(|passive| {
            let path = transcript(passive);
            if !retired(passive) || path.is_some_and(|path| read.contains(path)) {
                if passive.retired_at.is_some() {
                    passive.retired_at = None;
                }
                return true;
            }
            let expired = passive
                .retired_at
                .is_some_and(|at| epoch.saturating_sub(at) >= RETENTION.as_secs());
            if let Some(path) = path {
                let stale = *paths.entry(path.to_path_buf()).or_insert_with(|| {
                    std::fs::metadata(path)
                        .and_then(|meta| meta.modified())
                        .map(|mtime| now.duration_since(mtime).is_ok_and(|age| age >= RETENTION))
                        .map_err(|error| error.kind())
                });
                let candidate = match stale {
                    Ok(stale) => stale && expired,
                    Err(std::io::ErrorKind::NotFound) => return executed(passive),
                    Err(_) => return true,
                };
                if candidate {
                    let owners = readers.get_or_insert_with(reader_paths);
                    return owners.as_ref().is_none_or(|owners| owners.contains(path));
                }
            } else if expired {
                return false;
            }
            if passive.retired_at.is_none() {
                passive.retired_at = Some(epoch);
            }
            true
        });
        before - self.passive.len()
    }
}
