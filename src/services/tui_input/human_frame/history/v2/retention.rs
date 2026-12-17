use super::*;
use crate::services::tui_prompt_dedupe::{binding_events, try_peek_transcript_paths};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

/// How long unreferenced retired evidence remains eligible for replay.
pub(super) const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A blocking transaction prunes at most this often; a handle's first transaction always does.
const EVERY: Duration = Duration::from_secs(60 * 60);

#[derive(Serialize, Deserialize)]
struct PassiveRecord<R, E, S> {
    registration: R,
    entry: E,
    state: S,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    registered_at: Option<NonZeroU64>,
}
impl Serialize for Digested<Passive> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PassiveRecord {
            registration: &self.registration,
            entry: &self.entry,
            state: &self.state,
            retired_at: self.retired_at,
            registered_at: self.registered_at,
        }
        .serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for Digested<Passive> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let record = PassiveRecord::deserialize(deserializer)?;
        Ok(Self {
            value: Passive {
                registration: record.registration,
                entry: record.entry,
                state: record.state,
                retired_at: record.retired_at,
            },
            #[cfg(unix)]
            digest: None,
            registered_at: record.registered_at,
        })
    }
}

impl Registry {
    pub fn prune_idle() -> Result<(), String> {
        let path = path()?;
        if !path.try_exists().map_err(|error| error.to_string())? {
            return Ok(());
        }
        Self::shared(path).locked(true, |_| Ok(()), |_| Ok(()))
    }

    /// Prunes retired evidence inside a blocking transaction once the last prune is old enough.
    pub(super) fn prune_due(&self, state: &mut Snapshot) -> bool {
        let mut pruned = self.pruned.lock().unwrap_or_else(|e| e.into_inner());
        if pruned.is_some_and(|at| at.elapsed() < EVERY) {
            return false;
        }
        *pruned = Some(Instant::now());
        drop(pruned);
        let removed = state.prune_retired(SystemTime::now());
        if removed > 0 {
            tracing::info!(removed, path = %self.path.display(), "retired frame evidence pruned");
        }
        true
    }
}

fn reader_paths() -> Option<HashSet<PathBuf>> {
    let resumes = binding_events::resume_transcript_paths().ok()?;
    let readers = try_peek_transcript_paths().ok()?;
    Some(resumes.into_iter().chain(readers).collect())
}

fn native_held(passive: &Passive) -> bool {
    passive
        .registration
        .as_ref()
        .and_then(|r| r.native_settlement.as_ref())
        .is_some_and(|s| !s.closed_episode_acked() && (s.outcome.is_none() || !s.cleanup_complete))
}

fn retained_held(passive: &Passive) -> bool {
    native_held(passive)
        || passive
            .registration
            .as_ref()
            .is_some_and(|r| r.native_settlement.is_none())
        || passive
            .entry
            .as_ref()
            .is_some_and(|entry| entry.append.is_some() && append::unbound(entry))
}

fn retained_source(passive: &Passive) -> Option<(&Path, [u64; 2])> {
    let source = passive
        .registration
        .as_ref()
        .and_then(|r| r.source.as_ref());
    let entry = passive.entry.as_ref();
    let (path, file) = match (entry, source) {
        (Some(e), Some(s)) if e.path != s.transcript || e.file != s.file => return None,
        (Some(e), _) => (e.path.as_path(), e.file),
        (None, Some(s)) => (s.transcript.as_path(), s.file),
        (None, None) => return None,
    };
    (!path.as_os_str().is_empty()).then_some((path, file))
}

impl Snapshot {
    pub(super) fn prune_retired(&mut self, now: SystemTime) -> usize {
        let epoch = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |at| at.as_secs());
        let registered_path = |r: &Registration| {
            r.source
                .as_ref()
                .map(|source| source.transcript.clone())
                .or_else(|| {
                    r.key["attempt"]["source"]["expected_transcript"]
                        .as_str()
                        .map(PathBuf::from)
                })
        };
        let held: HashSet<_> = self
            .live
            .iter()
            .map(|b| b.entry.path.clone())
            .chain(self.planned.iter().filter_map(registered_path))
            .chain(
                self.passive
                    .iter()
                    .filter(|p| {
                        native_held(p)
                            || p.state == "retained" && retained_held(p)
                            || !matches!(
                                p.state.as_str(),
                                "retained" | "settled" | collision::ABANDONED
                            )
                    })
                    .flat_map(|p| {
                        [
                            p.entry.as_ref().map(|entry| entry.path.clone()),
                            p.registration.as_ref().and_then(registered_path),
                        ]
                        .into_iter()
                        .flatten()
                    }),
            )
            .collect();
        let mut paths = HashMap::new();
        let mut readers = None;
        let before = self.passive.len();
        self.passive.retain(|passive| {
            if !matches!(
                passive.state.as_str(),
                "retained" | "settled" | collision::ABANDONED
            ) || native_held(passive)
                || passive.state == "retained"
                    && (retained_held(passive)
                        || passive.registered_at.is_some_and(|at| {
                            epoch.saturating_sub(at.get()) <= RETENTION.as_secs()
                        }))
            {
                return true;
            }
            let Some((path, file)) = retained_source(passive) else {
                return true;
            };
            if held.contains(path) || file[1] == 0 {
                return true;
            }
            let stale = *paths.entry(path.to_path_buf()).or_insert_with(|| {
                std::fs::symlink_metadata(path).ok().and_then(|metadata| {
                    (metadata.is_file()
                        && now.duration_since(metadata.modified().ok()?).ok()? > RETENTION)
                        .then(|| file_id(&metadata))
                })
            });
            if stale != Some(file) {
                return true;
            }
            let owners = readers.get_or_insert_with(reader_paths);
            owners.as_ref().is_none_or(|owners| owners.contains(path))
        });
        before - self.passive.len()
    }
}
