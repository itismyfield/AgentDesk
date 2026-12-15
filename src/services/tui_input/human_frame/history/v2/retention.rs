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
            digest: None,
            registered_at: record.registered_at,
        })
    }
}

impl Registry {
    pub fn project(&self, snapshot: &Value) -> Result<(), String> {
        let namespace = snapshot["namespace"]
            .as_str()
            .ok_or("missing queue namespace")?;
        self.transaction(|state| {
            let disposition = |r: &Registration| -> Option<&'static str> {
                if r.namespace != namespace {
                    return None;
                }
                let same = |input: &Value| {
                    input["identity"] == r.key["identity"] && input["attempt"] == r.key["attempt"]
                };
                if same(&snapshot["head_injection"]) {
                    return None;
                }
                if let Some(retained) = snapshot["retained_inputs"]
                    .as_array()
                    .and_then(|xs| xs.iter().find(|x| same(&x["input"])))
                {
                    let abandoned = retained["disposition"] == "known_not_sent"
                        && retained["input"]["phase"] == "reserved";
                    return Some(if abandoned {
                        collision::ABANDONED
                    } else {
                        "retained"
                    });
                }
                if snapshot["refused_inputs"]
                    .as_array()
                    .is_some_and(|xs| xs.iter().any(|x| same(&x["input"])))
                {
                    return Some(collision::ABANDONED);
                }
                if snapshot["terminal_identities"]
                    .as_array()
                    .is_some_and(|xs| xs.iter().any(|x| x["identity"] == r.key["identity"]))
                {
                    return Some("settled");
                }
                Some("retained")
            };
            let mut live = Vec::new();
            for bound in state.live.drain(..) {
                if let Some(status) = disposition(&bound.registration) {
                    let mut passive = Passive {
                        registration: Some(bound.registration),
                        entry: Some(bound.entry),
                        state: status.into(),
                        retired_at: None,
                    };
                    passive.compact();
                    state.passive.push(passive.into());
                } else {
                    live.push(bound);
                }
            }
            state.live = live.into();
            let mut planned = Vec::new();
            for registration in state.planned.drain(..) {
                if let Some(status) = disposition(&registration) {
                    let mut passive = Passive {
                        registration: Some(registration),
                        entry: None,
                        state: status.into(),
                        retired_at: None,
                    };
                    passive.compact();
                    state.passive.push(passive.into());
                } else {
                    planned.push(registration);
                }
            }
            state.planned = planned.into();
            let rank = |state: &str| {
                ["retained", collision::ABANDONED, "settled"]
                    .iter()
                    .position(|s| *s == state)
            };
            let advanced: Vec<_> = (state.passive.iter().enumerate())
                .filter_map(|(at, passive)| {
                    let next = disposition(passive.registration.as_ref()?)?;
                    (rank(next) > rank(&passive.state)).then_some((at, next))
                })
                .collect();
            for (at, next) in advanced {
                let mut passive = state.passive.item_mut(at);
                passive.state = next.into();
                passive.compact();
            }
            Ok(())
        })
    }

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

fn native_held(passive: &Passive) -> bool {
    passive
        .registration
        .as_ref()
        .and_then(|r| r.native_settlement.as_ref())
        .is_some_and(|s| s.outcome.is_none() || !s.cleanup_complete)
}

fn retired(passive: &Passive) -> bool {
    passive.state != "retained" && !native_held(passive)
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
        for path in self
            .passive
            .iter()
            .filter(|p| p.state != "retained" && !native_held(p) && !executed(p))
            .filter_map(transcript)
        {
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
            passive.state == "retained"
                || native_held(passive)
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
        let mut read: HashMap<PathBuf, bool> = (self.live.iter().map(|b| b.entry.path.clone()))
            .chain(
                (self.planned.iter())
                    .filter_map(|r| r.source.as_ref().map(|s| s.transcript.clone())),
            )
            .map(|path| (path, true))
            .collect();
        for passive in self.passive.iter().filter(|p| !retired(p)) {
            if let Some(path) = transcript(passive) {
                *read.entry(path.to_path_buf()).or_default() |= retained_held(passive);
            }
        }
        let mut retained = HashMap::new();
        let mut paths = HashMap::new();
        let mut readers = None;
        let before = self.passive.len();
        self.passive.retain_mut(|passive| {
            if passive.state == "retained" {
                if passive.retired_at.is_some() {
                    passive.retired_at = None;
                }
                if passive
                    .registered_at
                    .is_some_and(|at| epoch.saturating_sub(at.get()) <= RETENTION.as_secs())
                {
                    return true;
                }
                let Some((path, file)) = retained_source(passive) else {
                    return true;
                };
                if read.get(path) == Some(&true) {
                    return true;
                }
                let stale_file = match retained.get(path) {
                    Some(found) => *found,
                    None => {
                        let found = std::fs::symlink_metadata(path).ok().and_then(|metadata| {
                            (metadata.is_file()
                                && now.duration_since(metadata.modified().ok()?).ok()? > RETENTION)
                                .then(|| file_id(&metadata))
                        });
                        retained.insert(path.to_path_buf(), found);
                        found
                    }
                };
                if file[1] != 0 && stale_file == Some(file) {
                    let owners = readers.get_or_insert_with(reader_paths);
                    return owners.as_ref().is_none_or(|owners| owners.contains(path));
                }
                return true;
            }
            let path = transcript(passive);
            if !retired(passive) || path.is_some_and(|path| read.contains_key(path)) {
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
