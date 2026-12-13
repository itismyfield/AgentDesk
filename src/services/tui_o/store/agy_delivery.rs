use std::num::NonZeroU64;
use std::path::PathBuf;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use super::{ChannelStore, StoreError, damage, durable};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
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

pub enum QueueEvidence {
    CheckedEmpty,
    DurableHandoff,
}

pub(crate) struct Seal {
    pub key: TurnKey,
    pub last_seq: u64,
    pub terminal: Terminal,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recorded {
    pub terminal: Terminal,
    pub output_origin: Option<Origin>,
}

pub(crate) struct PlanStamp<'a> {
    pub key: TurnKey,
    pub fingerprint: Hash,
    pub legacy_fingerprint: Hash,
    pub recorded: &'a Recorded,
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
    key: TurnKey,
    revision: NonZeroU64,
    fingerprint: Hash,
    last_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded: Option<Recorded>,
    pub receipts: Vec<Receipt>,
    pub footer: Option<Receipt>,
    pub attempt: Option<Attempt>,
    pub ended: Option<Stage>,
}

impl State {
    fn lease(&self) -> TurnLease {
        TurnLease {
            key: self.key,
            revision: self.revision,
        }
    }

    pub(crate) fn hand_off(&mut self, floor: Option<HistoryFloor>, bot: NonZeroU64) {
        self.attempt = Some(match floor {
            Some(floor) => {
                self.version = self.version.max(2);
                Attempt::HandedOffWithHistory { floor, bot }
            }
            None => Attempt::HandedOff,
        });
    }

    fn valid_attempt(&self) -> bool {
        match self.attempt {
            Some(Attempt::HandedOffWithHistory { .. }) => {
                matches!(self.version, 2 | 3) && self.receipts.is_empty()
            }
            Some(Attempt::HandedOff) => self.version == 1 || !self.receipts.is_empty(),
            _ => true,
        }
    }

    pub(in super::super) fn recorded_source(&self) -> Result<(Seal, Option<&Origin>), StoreError> {
        let Some(recorded) = &self.recorded else {
            return Err(damage("missing agy delivery source"));
        };
        let seal = Seal {
            key: self.key,
            last_seq: self.last_seq,
            terminal: recorded.terminal.clone(),
        };
        Ok((seal, recorded.output_origin.as_ref()))
    }

    pub(in super::super) fn validate_plan(&self, plan: PlanStamp<'_>) -> Result<(), StoreError> {
        let fingerprint = match (self.version, &self.recorded) {
            (1 | 2, None) => plan.legacy_fingerprint,
            (3, Some(source)) if source == plan.recorded => plan.fingerprint,
            _ => return Err(damage("agy delivery version or source mismatch")),
        };
        let full = self.receipts.len() == plan.pieces;
        let valid_stage = match self.ended {
            None => {
                self.footer.is_none()
                    && (self.receipts.len() < plan.pieces || (full && self.attempt.is_none()))
            }
            Some(Stage::Footer) => full && self.footer.is_none(),
            Some(_) => full && self.footer.is_some() && self.attempt.is_none(),
        };
        if self.key != plan.key
            || self.fingerprint != fingerprint
            || self.last_seq != plan.last_seq
            || !self.valid_attempt()
            || !valid_stage
        {
            return Err(damage("agy plan or delivery ledger conflict"));
        }
        Ok(())
    }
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
        plan: PlanStamp<'_>,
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
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(damage("agy delivery journal is not a file"));
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let saved = durable::read_json::<State>(&path)?;
        let state = match saved {
            Some(state) => {
                state.validate_plan(plan)?;
                if lease.is_some_and(|lease| state.lease() != lease) {
                    return Err(damage("agy delivery lease conflict"));
                }
                fsync_parent_dir(&path)?;
                state
            }
            None => State {
                version: 3,
                key: plan.key,
                revision: lease
                    .ok_or_else(|| StoreError::Rejected("agy recovery requires a journal".into()))?
                    .revision,
                fingerprint: plan.fingerprint,
                last_seq: plan.last_seq,
                recorded: Some(plan.recorded.clone()),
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
        self.state.lease()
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
