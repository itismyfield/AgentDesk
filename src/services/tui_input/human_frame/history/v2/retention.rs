use super::transcript_evidence::{self, MAX_IDLE};
use super::*;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

/// How long unreferenced retired evidence remains eligible for replay.
pub(super) const RETENTION: Duration = MAX_IDLE;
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
            digest: None,
            registered_at: record.registered_at,
        })
    }
}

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

fn held(passive: &Passive) -> bool {
    passive.registration.as_ref().is_some_and(|registration| {
        registration
            .native_settlement
            .as_ref()
            .map_or(passive.state == "retained", |settlement| {
                settlement.outcome.is_none() || !settlement.cleanup_complete
            })
    }) || passive
        .entry
        .as_ref()
        .is_some_and(|entry| entry.append.is_some() && append::unbound(entry))
}

fn identity(passive: &Passive) -> Result<Option<(&Path, [u64; 2])>, ()> {
    let source = passive
        .registration
        .as_ref()
        .and_then(|r| r.source.as_ref());
    let entry = passive.entry.as_ref();
    let (path, file) = match (entry, source) {
        (Some(e), Some(s)) if e.path != s.transcript || e.file != s.file => return Err(()),
        (Some(e), _) => (e.path.as_path(), e.file),
        (None, Some(s)) => (s.transcript.as_path(), s.file),
        (None, None) => return Ok(None),
    };
    Ok((!path.as_os_str().is_empty()).then_some((path, file)))
}

fn registration_path(registration: &Registration) -> Option<&Path> {
    if let Some(source) = registration.source.as_ref() {
        return Some(source.transcript.as_path());
    }
    registration
        .key
        .pointer("/attempt/source/expected_transcript")?
        .as_str()
        .map(Path::new)
}

fn executed(passive: &Passive) -> bool {
    passive
        .registration
        .as_ref()
        .and_then(|r| r.native_settlement.as_ref())
        .and_then(|s| s.outcome.as_ref())
        .is_some_and(|o| o.disposition == native::Disposition::Executed)
}

fn protection(paths: &HashSet<PathBuf>) -> Option<(HashSet<PathBuf>, HashSet<[u64; 2]>)> {
    let mut readers = transcript_evidence::protected_paths().ok()?;
    readers.extend(paths.iter().cloned());
    let mut identities = HashSet::new();
    for path in &readers {
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => {
                identities.insert(file_id(&metadata));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some((readers, identities))
}

impl Snapshot {
    pub(super) fn prune_retired(&mut self, now: SystemTime) -> usize {
        self.sweep(now, false)
    }

    pub(super) fn drop_lost(&mut self) {
        self.sweep(SystemTime::now(), true);
    }

    fn sweep(&mut self, now: SystemTime, missing_only: bool) -> usize {
        let epoch = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |at| at.as_secs());
        let active: HashSet<PathBuf> = self
            .live
            .iter()
            .map(|bound| bound.entry.path.clone())
            .chain(
                self.live
                    .iter()
                    .filter_map(|bound| registration_path(&bound.registration))
                    .map(Path::to_path_buf),
            )
            .chain(
                self.planned
                    .iter()
                    .filter_map(registration_path)
                    .map(Path::to_path_buf),
            )
            .chain(
                self.passive
                    .iter()
                    .filter(|passive| held(passive))
                    .flat_map(|passive| {
                        [
                            passive.entry.as_ref().map(|entry| entry.path.clone()),
                            passive
                                .registration
                                .as_ref()
                                .and_then(registration_path)
                                .map(Path::to_path_buf),
                        ]
                        .into_iter()
                        .flatten()
                    }),
            )
            .collect();
        let mut observed = HashMap::new();
        let mut readers = None;
        let before = self.passive.len();
        self.passive.retain_mut(|passive| {
            if held(passive) {
                if !missing_only && passive.retired_at.is_some() {
                    passive.retired_at = None;
                }
                return true;
            }
            let retained = passive.state == "retained";
            if !retained && !matches!(passive.state.as_str(), "settled" | collision::ABANDONED) {
                return true;
            }
            let Ok(source) = identity(passive) else {
                return true;
            };
            let age_from = if retained {
                passive.registered_at.map(NonZeroU64::get)
            } else {
                None
            }
            .or(passive.retired_at);
            let grace_elapsed = age_from.is_some_and(|at| {
                let age = epoch.saturating_sub(at);
                if retained {
                    age > RETENTION.as_secs()
                } else {
                    age >= RETENTION.as_secs()
                }
            });
            let retain_unknown = |passive: &mut Digested<Passive>| {
                if !missing_only && age_from.is_none() {
                    passive.retired_at = Some(epoch);
                }
                true
            };
            let Some((path, file)) = source else {
                return if !missing_only && grace_elapsed {
                    false
                } else {
                    retain_unknown(passive)
                };
            };
            if active.contains(path) || (missing_only && (retained || executed(passive))) {
                return true;
            }
            let candidate = match observed
                .entry(path.to_owned())
                .or_insert_with(|| transcript_evidence::inspect(path, now))
            {
                Ok(None) => grace_elapsed || (!retained && !executed(passive)),
                Ok(Some(obs)) => {
                    !missing_only
                        && obs.expired
                        && (grace_elapsed || (retained && age_from.is_none() && file[1] != 0))
                        && (cfg!(not(unix)) || (file[1] != 0 && file_id(&obs.metadata) == file))
                }
                Err(_) => false,
            };
            if !candidate {
                return retain_unknown(passive);
            }
            readers
                .get_or_insert_with(|| protection(&active))
                .as_ref()
                .is_none_or(|(paths, identities)| {
                    paths.contains(path) || (file[1] != 0 && identities.contains(&file))
                })
        });
        before - self.passive.len()
    }
}
