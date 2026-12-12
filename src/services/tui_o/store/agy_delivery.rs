use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use super::{ChannelStore, StoreError, damage, durable};
use crate::domain::file_sync::fsync_parent_dir;
use uuid::Uuid;

pub(crate) type Hash = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnKey {
    pub destination: NonZeroU64,
    pub id: NonZeroU64,
    pub nonce: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnLease {
    pub key: TurnKey,
    pub revision: NonZeroU64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recorded {
    pub terminal: Terminal,
    pub origin: Option<Origin>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Terminal {
    Done {
        conversation: Uuid,
        body: String,
        sha256: Hash,
        split_version: u32,
    },
    Failed,
}

pub(crate) struct PlanStamp {
    pub recorded: Recorded,
    pub key: TurnKey,
    pub fingerprint: Hash,
    pub last_seq: u64,
    pub pieces: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Stage {
    Footer,
    Inflight,
    Release,
    Queue,
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Attempt {
    Prepared,
    HandedOff,
    HandedOffWithHistory {
        floor: HistoryFloor,
        bot: NonZeroU64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum HistoryFloor {
    Empty,
    After(NonZeroU64),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub message: NonZeroU64,
    pub bot: NonZeroU64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    version: u32,
    recorded: Option<Recorded>,
    key: TurnKey,
    revision: NonZeroU64,
    fingerprint: Hash,
    last_seq: u64,
    pub receipts: Vec<Receipt>,
    pub footer: Option<Receipt>,
    pub attempt: Option<Attempt>,
    pub ended: Option<Stage>,
}

#[derive(Debug)]
pub struct PendingJournal {
    pub lease: TurnLease,
    pub(crate) recorded: Recorded,
    pub(crate) fingerprint: Hash,
    pub(crate) last_seq: u64,
}

fn canonical(name: &str) -> Option<NonZeroU64> {
    let id = name.parse::<NonZeroU64>().ok()?;
    (name == id.to_string()).then_some(id)
}

fn directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::read_dir(path).map(Some),
        Ok(_) => Err(io::Error::other("invalid agy delivery directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read(path: &Path) -> Result<Option<State>, StoreError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    let file = match options.open(path) {
        Ok(file) if file.metadata()?.is_file() => file,
        Ok(_) => return Err(damage("agy delivery journal is not a file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    serde_json::from_reader(io::BufReader::new(file))
        .map(Some)
        .map_err(|_| damage("invalid agy delivery journal"))
}

pub fn pending_journals(root: &Path) -> Result<Vec<PendingJournal>, StoreError> {
    let mut pending = Vec::new();
    let Some(channels) = directory(&root.join(super::STORE_DIR_NAME))? else {
        return Ok(pending);
    };
    for entry in channels {
        let entry = entry?;
        let Some(destination) = entry.file_name().to_str().and_then(canonical) else {
            continue;
        };
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path().join("agy-delivery");
        let journals = match directory(&dir) {
            Ok(Some(journals)) => journals,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(%destination, %error, "agy journal directory held");
                continue;
            }
        };
        for file in journals {
            let file = file?;
            let Some(id) = file
                .file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(canonical)
            else {
                continue;
            };
            let state = match read(&file.path()) {
                Ok(Some(state)) if state.key.destination == destination && state.key.id == id => {
                    state
                }
                _ => {
                    tracing::warn!(%destination, %id, "agy delivery held: unreadable or mismatched journal");
                    continue;
                }
            };
            if state.ended == Some(Stage::Complete) {
                continue;
            }
            let Some(recorded) = state.recorded else {
                tracing::warn!(%destination, %id, "agy delivery held: missing sealed source");
                continue;
            };
            pending.push(PendingJournal {
                lease: TurnLease {
                    key: state.key,
                    revision: state.revision,
                },
                recorded,
                fingerprint: state.fingerprint,
                last_seq: state.last_seq,
            });
        }
    }
    pending.sort_by_key(|item| (item.lease.key.destination, item.lease.key.id));
    Ok(pending)
}

pub(crate) struct Journal<'a> {
    store: &'a mut ChannelStore,
    path: PathBuf,
    state: State,
    _lock: durable::LockedFile,
}

impl<'a> Journal<'a> {
    pub(crate) fn open(
        store: &'a mut ChannelStore,
        plan: PlanStamp,
        lease: Option<TurnLease>,
    ) -> Result<Self, StoreError> {
        if lease.is_some_and(|lease| lease.key != plan.key)
            || plan.key.destination.get() != store.init().channel
        {
            return Err(damage("agy delivery identity differs from custody"));
        }
        let dir = store.dir.join("agy-delivery");
        let path = dir.join(format!("{}.json", plan.key.id));
        durable::ensure_dir(&dir)?;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
        let lock = durable::LockedFile::try_lock(
            options.open(dir.join(format!("{}.lock", plan.key.id)))?,
        )?;
        let saved = read(&path)?;
        let state = match saved {
            Some(state) => {
                if state.version != 2
                    || state.recorded.as_ref() != Some(&plan.recorded)
                    || matches!(state.attempt, Some(Attempt::HandedOff))
                    || state.key != plan.key
                    || lease.is_some_and(|lease| state.revision != lease.revision)
                    || state.fingerprint != plan.fingerprint
                    || state.last_seq != plan.last_seq
                    || state.receipts.len() > plan.pieces
                    || (state.ended.is_some() && state.receipts.len() != plan.pieces)
                    || (state.ended.is_some_and(|stage| stage != Stage::Footer)
                        && (state.footer.is_none() || state.attempt.is_some()))
                    || (matches!(state.ended, None | Some(Stage::Footer)) && state.footer.is_some())
                    || (state.ended.is_none()
                        && state.receipts.len() == plan.pieces
                        && state.attempt.is_some())
                {
                    return Err(damage("agy Done, lease or delivery ledger conflict"));
                }
                // A previous replace can have published before failing directory sync.
                fsync_parent_dir(&path)?;
                state
            }
            None => State {
                version: 2,
                recorded: Some(plan.recorded),
                key: plan.key,
                revision: lease
                    .ok_or_else(|| StoreError::Rejected("agy recovery requires a journal".into()))?
                    .revision,
                fingerprint: plan.fingerprint,
                last_seq: plan.last_seq,
                receipts: Vec::new(),
                footer: None,
                attempt: None,
                ended: None,
            },
        };
        Ok(Self {
            store,
            path,
            state,
            _lock: lock,
        })
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    pub(crate) fn lease(&self) -> TurnLease {
        TurnLease {
            key: self.state.key,
            revision: self.state.revision,
        }
    }

    pub(crate) fn commit(&mut self, f: impl FnOnce(&mut State)) -> Result<(), StoreError> {
        let mut next = self.state.clone();
        f(&mut next);
        let payload = serde_json::to_vec(&next)?;
        self.store
            .mutate(|_| Ok(durable::replace(&self.path, &payload)?))?;
        self.state = next;
        Ok(())
    }
}
