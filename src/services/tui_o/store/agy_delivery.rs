use std::collections::HashSet;
use std::io::Read;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use super::agy_spool::replay::{AgyOutcome, AgyReplay, checked_dir, open_regular, protect_conversations};
use super::{ChannelStore, STORE_DIR_NAME, StoreError, damage, durable};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use crate::services::tui_o::shadow::capture::file_identity;
use uuid::Uuid;

pub(crate) type Hash = [u8; 32];
const DIR: &str = "agy-delivery";
pub const READABLE_VERSIONS: [u32; 4] = [1, 2, 3, 4];

pub fn unsettled_conversation_ids(root: &Path) -> io::Result<HashSet<Uuid>> {
    let store = checked_dir(root.to_owned())?.join(STORE_DIR_NAME);
    let store = match checked_dir(store) {
        Ok(store) => store,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error),
    };
    let mut ids = HashSet::new();
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(channel) = name.to_str().and_then(|name| name.parse::<u64>().ok()) {
            if !entry.file_type()?.is_dir() {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            protect_conversations(root, channel, &mut ids, |version, replay| {
                delivery_complete(version, channel, replay)
            })?;
        }
    }
    Ok(ids)
}

fn delivery_complete(version: &Path, destination: u64, replay: &AgyReplay) -> bool {
    let AgyOutcome::Sealed(spool) = &replay.outcome else {
        return false;
    };
    let journal = || -> Option<State> {
        let dir = checked_dir(version.parent()?.parent()?.join("agy-delivery")).ok()?;
        let path = dir.join(format!("{}.json", replay.key.id));
        let file = open_regular(&path).ok()?;
        let before = file.metadata().ok()?;
        if before.len() > 64 * 1024 * 1024 {
            return None;
        }
        let state = serde_json::from_reader(file.take(before.len().checked_add(1)?)).ok()?;
        let after = fs::symlink_metadata(&path).ok()?;
        (after.is_file()
            && file_identity(&before) == file_identity(&after)
            && before.modified().ok()? == after.modified().ok()?
            && before.len() == after.len())
        .then_some(state)
    };
    let Some(state) = journal() else {
        return false;
    };
    if state.ended != Some(Stage::Complete) || state.restore_plan().is_err() {
        return false;
    }
    let Ok((seal, _)) = state.recorded_source() else {
        return false;
    };
    seal.key.destination.get() == destination
        && seal.key.id.get() == replay.key.id
        && seal.key.nonce == replay.key.nonce
        && seal.last_seq == replay.frontier.last_seq
        && matches!(seal.terminal, Terminal::Done { conversation, body, split_version, .. }
            if conversation == spool.conversation_id && split_version == spool.split_version
                && body == spool.body)
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
}

pub(crate) struct PlanStamp<'a> {
    pub key: TurnKey,
    pub fingerprint: Hash,
    pub legacy_fingerprint: Hash,
    pub recorded: &'a Recorded,
    pub version: u32,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub message: NonZeroU64,
    pub bot: NonZeroU64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Live {
    pub execution_nonce: Uuid,
    pub origin: Option<Origin>,
    pub cards: Vec<Card>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Card {
    pub ordinal: usize,
    pub piece: usize,
    pub body_offset: usize,
    pub payload: String,
    pub receipt: Option<Receipt>,
    pub pending: Option<CardWrite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CardWrite {
    pub payload: String,
    pub attempt: Attempt,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    version: u32,
    key: TurnKey,
    revision: NonZeroU64,
    fingerprint: Hash,
    pub(crate) last_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded: Option<Recorded>,
    pub receipts: Vec<Receipt>,
    pub footer: Option<Receipt>,
    pub attempt: Option<Attempt>,
    pub ended: Option<Stage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<Live>,
}

impl State {
    pub(crate) fn lease(&self) -> TurnLease {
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
                matches!(self.version, 2..=4) && self.receipts.is_empty()
            }
            Some(Attempt::HandedOff) => self.version == 1 || !self.receipts.is_empty(),
            _ => true,
        }
    }

    pub(in super::super) fn recorded_source(&self) -> Result<(Seal, &Recorded), StoreError> {
        let Some(recorded) = &self.recorded else {
            return Err(damage("missing agy delivery source"));
        };
        let seal = Seal {
            key: self.key,
            last_seq: self.last_seq,
            terminal: recorded.terminal.clone(),
        };
        Ok((seal, recorded))
    }

    pub(crate) fn sealed(&self) -> bool {
        self.recorded.is_some()
    }

    pub(crate) fn cards_settled(&self) -> bool {
        self.live
            .as_ref()
            .is_none_or(|live| live.cards.iter().all(|card| card.pending.is_none()))
    }

    fn valid_live(&self) -> bool {
        let Some(live) = &self.live else {
            return true;
        };
        let mut positions = std::collections::HashSet::new();
        let mut messages = std::collections::HashSet::new();
        let mut bot = None;
        self.version == 4
            && !live.execution_nonce.is_nil()
            && live.cards.len() <= 4096
            && live.cards.iter().all(|card| {
                positions.insert((card.ordinal, card.piece))
                    && card
                        .desired
                        .as_ref()
                        .is_none_or(|payload| !payload.is_empty() && card.pending.is_some())
                    && match (&card.receipt, &card.pending, card.payload.is_empty()) {
                        (None, Some(write), true) => {
                            !write.payload.is_empty()
                                && matches!(
                                    write.attempt,
                                    Attempt::Prepared | Attempt::HandedOffWithHistory { .. }
                                )
                        }
                        (Some(receipt), pending, false) => {
                            *bot.get_or_insert(receipt.bot) == receipt.bot
                                && messages.insert(receipt.message)
                                && pending.as_ref().is_none_or(|write| {
                                    matches!(write.attempt, Attempt::Prepared | Attempt::HandedOff)
                                        && !write.payload.is_empty()
                                        && write.payload != card.payload
                                })
                        }
                        _ => false,
                    }
            })
    }

    pub(in super::super) fn validate_plan(&self, plan: PlanStamp<'_>) -> Result<(), StoreError> {
        let fingerprint = match (self.version, &self.recorded) {
            (1 | 2, None) if plan.version == 3 => plan.legacy_fingerprint,
            (3 | 4, Some(source)) if source == plan.recorded && self.version == plan.version => {
                plan.fingerprint
            }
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
            || !self.valid_live()
            || self
                .live
                .as_ref()
                .is_some_and(|live| live.origin != plan.recorded.output_origin)
            || !valid_stage
        {
            return Err(damage("agy plan or delivery ledger conflict"));
        }
        Ok(())
    }
}

enum Backing<'a> {
    Pane(&'a mut ChannelStore),
    #[cfg(unix)]
    Recorded {
        failed: bool,
    },
}

pub(crate) struct Journal<'a> {
    backing: Backing<'a>,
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
        let dir = store.dir.join(DIR);
        durable::ensure_dir(&dir)?;
        Self::open_at(Backing::Pane(store), &dir, plan, lease)
    }

    #[cfg(unix)]
    pub(crate) fn open_recorded(root: &Path, plan: PlanStamp<'_>) -> Result<Self, StoreError> {
        if plan.version != 4 {
            return Err(damage("recorded agy replay requires a recorded plan"));
        }
        let dir = recorded_dir(root, plan.key.destination.get(), false)?
            .ok_or_else(|| damage("recorded agy journal is missing"))?;
        Self::open_at(Backing::Recorded { failed: false }, &dir, plan, None)
    }

    fn open_at(
        backing: Backing<'a>,
        dir: &Path,
        plan: PlanStamp<'_>,
        lease: Option<TurnLease>,
    ) -> Result<Self, StoreError> {
        let (path, lock, saved) = Self::locked(dir, plan.key)?;
        let state = match saved {
            Some(state) => {
                #[cfg(unix)]
                if matches!(backing, Backing::Recorded { .. }) && state.live.is_none() {
                    return Err(damage("recorded agy journal has no execution custody"));
                }
                state.validate_plan(plan)?;
                if lease.is_some_and(|lease| state.lease() != lease) {
                    return Err(damage("agy delivery lease conflict"));
                }
                fsync_parent_dir(&path)?;
                state
            }
            None => State {
                version: plan.version,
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
                live: None,
            },
        };
        Ok(Self {
            backing,
            path,
            state,
            _lock: lock,
        })
    }

    #[cfg(unix)]
    pub(crate) fn live_recorded(
        root: &Path,
        lease: TurnLease,
        execution_nonce: Uuid,
        origin: Option<&Origin>,
        only_new: bool,
    ) -> Result<Self, StoreError> {
        if execution_nonce.is_nil() || lease.key.nonce.is_nil() {
            return Err(damage("agy recorded execution or turn has no nonce"));
        }
        let dir = recorded_dir(root, lease.key.destination.get(), only_new)?
            .ok_or_else(|| damage("recorded agy journal is missing"))?;
        Self::live_at(
            Backing::Recorded { failed: false },
            &dir,
            lease,
            execution_nonce,
            origin,
            only_new,
        )
    }

    #[cfg(unix)]
    fn live_at(
        backing: Backing<'a>,
        dir: &Path,
        lease: TurnLease,
        execution_nonce: Uuid,
        origin: Option<&Origin>,
        only_new: bool,
    ) -> Result<Self, StoreError> {
        let (path, lock, saved) = Self::locked(dir, lease.key)?;
        let fresh = saved.is_none();
        if only_new && !fresh {
            return Err(StoreError::Rejected(
                "agy prompt already has custody".into(),
            ));
        }
        if !only_new && fresh {
            return Err(damage("agy activity recovery requires its reservation"));
        }
        let state = saved.unwrap_or_else(|| State {
            version: 4,
            key: lease.key,
            revision: lease.revision,
            fingerprint: [0; 32],
            last_seq: 0,
            recorded: None,
            receipts: Vec::new(),
            footer: None,
            attempt: None,
            ended: None,
            live: Some(Live {
                execution_nonce,
                origin: origin.cloned(),
                cards: Vec::new(),
            }),
        });
        if state.lease() != lease
            || !state.valid_live()
            || !state.live.as_ref().is_some_and(|live| {
                live.execution_nonce == execution_nonce && live.origin.as_ref() == origin
            })
            || (!state.sealed()
                && (state.last_seq != 0
                    || state.fingerprint != [0; 32]
                    || !state.receipts.is_empty()
                    || state.footer.is_some()
                    || state.attempt.is_some()
                    || state.ended.is_some()))
        {
            return Err(damage("agy live journal lease or source conflict"));
        }
        let mut journal = Self {
            backing,
            path,
            state,
            _lock: lock,
        };
        if fresh {
            journal.commit(|_| {})?;
        } else {
            fsync_parent_dir(&journal.path)?;
        }
        Ok(journal)
    }

    #[cfg(unix)]
    pub(crate) fn seal(&mut self, plan: PlanStamp<'_>) -> Result<(), StoreError> {
        if self.state.sealed() {
            return self.state.validate_plan(plan);
        }
        if self
            .state
            .live
            .as_ref()
            .is_none_or(|live| live.origin != plan.recorded.output_origin)
            || plan.version != 4
            || self.state.key != plan.key
        {
            return Err(damage("agy seal differs from admitted live source"));
        }
        self.commit(|state| {
            state.last_seq = plan.last_seq;
            state.fingerprint = plan.fingerprint;
            state.recorded = Some(plan.recorded.clone());
        })
    }

    fn locked(
        dir: &Path,
        key: TurnKey,
    ) -> Result<(PathBuf, durable::LockedFile, Option<State>), StoreError> {
        let path = dir.join(format!("{}.json", key.id));
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
        let lock =
            durable::LockedFile::try_lock(options.open(dir.join(format!("{}.lock", key.id)))?)?;
        let state = read_state(&path)?;
        Ok((path, lock, state))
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
        if !next.valid_live() {
            return Err(damage("invalid agy live receipt state"));
        }
        let payload = serde_json::to_vec(&next)?;
        match &mut self.backing {
            Backing::Pane(store) => {
                store.mutate(|_| Ok(durable::replace(&self.path, &payload)?))?
            }
            #[cfg(unix)]
            Backing::Recorded { failed } => {
                if *failed {
                    return Err(StoreError::Rejected(
                        "reopen the recorded agy journal after an I/O error".into(),
                    ));
                }
                if let Err(error) = durable::replace_private(&self.path, &payload) {
                    *failed = true;
                    return Err(error.into());
                }
            }
        }
        self.state = next;
        Ok(())
    }
}

fn read_state(path: &Path) -> Result<Option<State>, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(damage("agy delivery journal is not a file"));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    durable::read_json(path)
}

#[cfg(unix)]
fn recorded_dir(root: &Path, channel: u64, create: bool) -> Result<Option<PathBuf>, StoreError> {
    if channel == 0 || !super::PARENT_DIR_FSYNC_FLUSHES || !fs::symlink_metadata(root)?.is_dir() {
        return Err(damage("invalid recorded agy runtime root or destination"));
    }
    let base = root.join(super::STORE_DIR_NAME);
    let destination = base.join(channel.to_string());
    let dir = destination.join(DIR);
    for part in [&base, &destination] {
        if create {
            durable::ensure_dir(part)?;
        } else if !directory_exists(part)? {
            return Ok(None);
        }
    }
    for entry in fs::read_dir(&destination)? {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_dir()
            || (name != DIR && !super::agy_spool::is_legacy_namespace(&entry.path()))
        {
            return Err(damage("recorded agy cannot share pane channel custody"));
        }
    }
    if create {
        durable::ensure_dir(&dir)?;
    } else if !directory_exists(&dir)? {
        return Ok(None);
    }
    Ok(Some(dir))
}

#[cfg(unix)]
fn directory_exists(path: &Path) -> Result<bool, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(damage("invalid agy delivery directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
pub fn holds_recorded(
    root: &Path,
    key: TurnKey,
    execution_nonce: Uuid,
) -> Result<bool, StoreError> {
    let Some(dir) = recorded_dir(root, key.destination.get(), false)? else {
        return Ok(false);
    };
    let Some(state) = read_state(&dir.join(format!("{}.json", key.id)))? else {
        return Ok(false);
    };
    if state.key.destination != key.destination || state.key.id != key.id || !state.valid_live() {
        return Err(damage("invalid agy delivery journal identity"));
    }
    Ok(state.key == key
        && state
            .live
            .is_some_and(|live| live.execution_nonce == execution_nonce))
}

#[cfg(unix)]
pub(crate) fn journal_channels(root: &Path) -> Result<Vec<u64>, StoreError> {
    let base = root.join(super::STORE_DIR_NAME);
    let mut channels = Vec::new();
    if directory_exists(&base)? {
        for entry in fs::read_dir(base)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(channel) = name
                .to_str()
                .and_then(|name| name.parse::<NonZeroU64>().ok())
                && name == channel.to_string().as_str()
                && directory_exists(&entry.path())?
                && directory_exists(&entry.path().join(DIR))?
            {
                channels.push(channel.get());
            }
        }
    }
    Ok(channels)
}

pub(crate) fn survey(root: &Path, channel: u64) -> Result<Vec<State>, StoreError> {
    let base = root.join(super::STORE_DIR_NAME);
    let channel_dir = base.join(channel.to_string());
    let dir = channel_dir.join(DIR);
    for path in [&base, &channel_dir, &dir] {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(damage("invalid agy delivery directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        }
    }
    let mut states = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(std::ffi::OsStr::to_str) != Some("json") {
            continue;
        }
        if !entry.file_type()?.is_file() {
            return Err(damage("invalid agy delivery journal kind"));
        }
        let state: State =
            durable::read_json(&path)?.ok_or_else(|| damage("agy journal disappeared"))?;
        if path.file_stem().and_then(std::ffi::OsStr::to_str)
            != Some(state.key.id.to_string().as_str())
            || state.key.destination.get() != channel
            || state.key.nonce.is_nil()
            || !READABLE_VERSIONS.contains(&state.version)
            || !state.valid_live()
        {
            return Err(damage("invalid agy delivery journal identity"));
        }
        states.push(state);
    }
    Ok(states)
}

#[cfg(all(test, unix))]
mod retention_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn pins_verified_unsettled_discord_and_imessage_conversation_ids() {
        use crate::services::tui_o::store::agy_spool::{AgyReservation, AgySpool, ImessageSource};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let reservation = |message| AgyReservation {
            destination: 17,
            logical_channel: 16,
            message,
            nonce: Uuid::new_v4(),
            session_key: "agy:17",
            writer_generation: std::num::NonZeroU64::MIN,
            resume: None,
        };
        let first = Uuid::new_v4();
        let mut discord = AgySpool::reserve(root, reservation(100_000_000_000_000_000)).unwrap();
        assert!(unsettled_conversation_ids(root).is_err());
        discord.init(first).unwrap();
        let second = Uuid::new_v4();
        let source = ImessageSource::from_guid("fixture-remote-turn").unwrap();
        let mut imessage = AgySpool::reserve_imessage(root, reservation(2), &source).unwrap();
        imessage.init(second).unwrap();
        imessage
            .done(second, "completed without publication evidence")
            .unwrap();
        assert_eq!(
            unsettled_conversation_ids(root).unwrap(),
            HashSet::from([first, second])
        );

        use crate::services::tui_o::store::agy_delivery::{Seal, Terminal, TurnKey};
        use crate::services::tui_o::store::agy_spool::replay::{AgyTarget, replay};
        use crate::services::tui_o::writer::agy_delivery::{Plan, hash};
        let message = 100_000_000_000_000_000;
        let answer = "posted answer";
        discord.done(first, answer).unwrap();
        let target = AgyTarget {
            destination: 17,
            logical_channel: 16,
        };
        let recorded = replay(root, target, message, None).unwrap();
        let key = TurnKey {
            destination: std::num::NonZeroU64::new(17).unwrap(),
            id: std::num::NonZeroU64::new(message).unwrap(),
            nonce: recorded.key.nonce,
        };
        let terminal = Terminal::Done {
            conversation: first,
            body: answer.into(),
            sha256: hash(answer),
            split_version: 1,
        };
        let last_seq = recorded.frontier.last_seq;
        let plan = Plan::derive(
            Seal {
                key,
                last_seq,
                terminal: terminal.clone(),
            },
            None,
        )
        .unwrap();
        let journal = root.join(STORE_DIR_NAME).join("17/agy-delivery");
        fs::create_dir(&journal).unwrap();
        let path = journal.join(format!("{message}.json"));
        let mut ledger = serde_json::json!({
            "version": 3, "key": key, "revision": 1, "fingerprint": plan.fingerprint,
            "last_seq": last_seq, "recorded": {"terminal": terminal, "output_origin": null},
            "receipts": [{"message": 21, "bot": 22}], "footer": {"message": 23, "bot": 22},
            "attempt": null, "ended": "Queue",
        });
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled_conversation_ids(root).unwrap(),
            HashSet::from([first, second])
        );
        ledger["ended"] = serde_json::json!("Complete");
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled_conversation_ids(root).unwrap(),
            HashSet::from([second])
        );
        ledger["key"]["nonce"] = serde_json::json!(Uuid::new_v4());
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            unsettled_conversation_ids(root).unwrap(),
            HashSet::from([first, second])
        );
    }

}
