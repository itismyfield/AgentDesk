use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use super::{ChannelStore, StoreError, damage, durable};
use crate::domain::file_sync::fsync_parent_dir;
use crate::domain::token_usage::TurnTokenUsage;
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use crate::services::tui_input::input_key::{SYNTHETIC_KEY_BASE, is_discord_key};
use uuid::Uuid;

pub(crate) type Hash = [u8; 32];
const DIR: &str = "agy-delivery";
pub const READABLE_VERSIONS: [u32; 10] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnKey {
    pub destination: NonZeroU64,
    pub id: NonZeroU64,
    pub nonce: Uuid,
}

impl TurnKey {
    pub(crate) fn autonomous(destination: NonZeroU64, execution: Uuid, start: u64) -> Self {
        let (owner, low) = execution.as_u64_pair();
        let id = SYNTHETIC_KEY_BASE + (low ^ start) % (i64::MAX as u64 - SYNTHETIC_KEY_BASE);
        Self {
            destination,
            id: NonZeroU64::new(id).unwrap_or(NonZeroU64::MAX),
            nonce: Uuid::from_u64_pair(owner, start),
        }
    }

    pub(crate) fn is_autonomous(&self, execution: Uuid) -> bool {
        *self == Self::autonomous(self.destination, execution, self.nonce.as_u64_pair().1)
    }

    pub(crate) fn discord_message(&self) -> Option<u64> {
        Some(self.id.get()).filter(|id| is_discord_key(*id))
    }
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
    pub steered: Vec<u64>,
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
        #[serde(default, skip_serializing_if = "is_zero")]
        posted: usize,
    },
    Failed,
}

fn is_zero(bytes: &usize) -> bool {
    *bytes == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recorded {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steered: Vec<u64>,
    pub terminal: Terminal,
    pub output_origin: Option<Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnTokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_spans: Vec<crate::services::agy_acp::protocol::RecordedToolSpan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thoughts: Vec<usize>,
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
    #[serde(rename = "Inflight")]
    Settle,
    Release,
    Queue,
    Complete,
    Cleared,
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
pub struct TranscriptSource {
    pub session_key: String,
    pub logical_channel: u64,
    pub channel_name: Option<String>,
    pub dispatch_id: Option<String>,
    pub user_text: String,
    pub started_at: String,
    pub channel_context: bool,
    pub prompt_context: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_usage_profile: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Live {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<TranscriptSource>,
    pub execution_nonce: Uuid,
    pub origin: Option<Origin>,
    pub cards: Vec<Card>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_through: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CardImage {
    pub key: String,
    pub filename: String,
    pub data: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Card {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<CardImage>,
    pub ordinal: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_end: Option<usize>,
    pub piece: usize,
    pub body_offset: usize,
    pub payload: String,
    pub receipt: Option<Receipt>,
    pub pending: Option<CardWrite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translated_payload: Option<String>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reposted: Vec<u64>,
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

    pub(crate) fn autonomous(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| self.key.is_autonomous(live.execution_nonce))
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

    pub(crate) fn has_receipt(&self, id: NonZeroU64) -> bool {
        self.receipts
            .iter()
            .chain(&self.footer)
            .chain(
                self.live
                    .iter()
                    .flat_map(|live| live.cards.iter().filter_map(|card| card.receipt.as_ref())),
            )
            .any(|receipt| receipt.message == id)
    }

    fn valid_attempt(&self) -> bool {
        match self.attempt {
            Some(Attempt::HandedOffWithHistory { .. }) => {
                matches!(self.version, 2..=10) && self.receipts.is_empty()
            }
            Some(Attempt::HandedOff) => self.version == 1 || !self.receipts.is_empty(),
            _ => true,
        }
    }

    pub(crate) fn recorded_source(&self) -> Result<(Seal, &Recorded), StoreError> {
        let Some(recorded) = &self.recorded else {
            return Err(damage("missing agy delivery source"));
        };
        let seal = Seal {
            steered: recorded.steered.clone(),
            key: self.key,
            last_seq: self.last_seq,
            terminal: recorded.terminal.clone(),
        };
        Ok((seal, recorded))
    }

    pub(crate) fn sealed(&self) -> bool {
        self.recorded.is_some()
    }

    pub(crate) fn empty_reservation(&self) -> Option<&Live> {
        self.live
            .as_ref()
            .filter(|live| !self.sealed() && self.last_seq == 0 && live.cards.is_empty())
    }

    pub(crate) fn unsent_failure(&self) -> bool {
        self.sealed()
            && self.last_seq == 0
            && self.ended == Some(Stage::Complete)
            && self.live.as_ref().is_some_and(|live| live.cards.is_empty())
    }

    pub(crate) fn cards_settled(&self) -> bool {
        self.live
            .as_ref()
            .is_none_or(|live| live.cards.iter().all(|card| card.pending.is_none()))
    }

    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self.ended, Some(Stage::Complete | Stage::Cleared)) && self.cards_settled()
    }

    pub(crate) fn cleared(&self) -> bool {
        self.ended == Some(Stage::Cleared) && self.valid_live()
    }

    fn valid_live(&self) -> bool {
        let Some(live) = &self.live else {
            return self.ended != Some(Stage::Cleared);
        };
        let mut positions = std::collections::HashSet::new();
        let mut messages = std::collections::HashSet::new();
        let mut bot = None;
        matches!(self.version, 4..=10)
            && (self.ended != Some(Stage::Cleared)
                || (self.version >= 5
                    && self.attempt.is_none()
                    && live.cards.iter().all(|card| {
                        card.receipt.is_some() && card.desired.is_none() && card.pending.is_none()
                    })))
            && !live.execution_nonce.is_nil()
            && live.cards.len() <= 4096
            && live.cards.iter().all(|card| {
                positions.insert((card.ordinal, card.piece))
                    && card.translated_payload.as_ref().is_none_or(|text| {
                        !text.trim().is_empty()
                            && text.encode_utf16().count()
                                <= crate::domain::message_split::DISCORD_MSG_LIMIT
                    })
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
                        (None, None, true) => card
                            .image
                            .as_ref()
                            .is_some_and(|image| image.data.is_empty()),
                        _ => false,
                    }
            })
    }

    pub(in super::super) fn validate_plan(&self, plan: PlanStamp<'_>) -> Result<(), StoreError> {
        let fingerprint = match (self.version, plan.version, &self.recorded) {
            (1 | 2, 3, None) => plan.legacy_fingerprint,
            (3, 3, Some(source))
            | (4 | 5 | 10, 5, Some(source))
            | (6 | 10, 6, Some(source))
            | (7 | 10, 7, Some(source))
            | (8 | 10, 8, Some(source))
            | (9 | 10, 9, Some(source))
                if source == plan.recorded =>
            {
                plan.fingerprint
            }
            _ => return Err(damage("agy delivery version or source mismatch")),
        };
        let full = self.receipts.len() == plan.pieces;
        let no_footer = plan.recorded.footer.as_deref() == Some("");
        let valid_stage = match self.ended {
            None => {
                self.footer.is_none()
                    && (self.receipts.len() < plan.pieces || (full && self.attempt.is_none()))
            }
            Some(Stage::Footer) => full && self.footer.is_none() && !no_footer,
            Some(Stage::Cleared) => false,
            Some(_) => full && self.footer.is_none() == no_footer && self.attempt.is_none(),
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
    Recorded { failed: bool },
}

static JOURNAL_RELEASE: std::sync::OnceLock<tokio::sync::watch::Sender<()>> =
    std::sync::OnceLock::new();

pub(crate) fn journal_release() -> tokio::sync::watch::Receiver<()> {
    JOURNAL_RELEASE
        .get_or_init(|| tokio::sync::watch::channel(()).0)
        .subscribe()
}

struct JournalLock(Option<durable::LockedFile>);

impl Drop for JournalLock {
    fn drop(&mut self) {
        drop(self.0.take());
        if let Some(release) = JOURNAL_RELEASE
            .get()
            .filter(|release| release.receiver_count() > 0)
        {
            release.send_modify(|_| {});
        }
    }
}

pub(crate) struct Journal<'a> {
    backing: Backing<'a>,
    path: PathBuf,
    state: State,
    _lock: JournalLock,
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

    pub(crate) fn open_recorded(root: &Path, plan: PlanStamp<'_>) -> Result<Self, StoreError> {
        if plan.recorded.footer.is_none() {
            return Err(damage("recorded agy replay requires a recorded plan"));
        }
        let dir = recorded_dir(root, plan.key.destination.get(), false)?
            .ok_or_else(|| damage("recorded agy journal is missing"))?;
        crate::services::herdr_launch::clear_epoch::admit_recorded(
            plan.key.destination.get(),
            || Self::open_at(Backing::Recorded { failed: false }, &dir, plan, None),
        )?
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
                reposted: Vec::new(),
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

    pub(crate) fn live_recorded(
        root: &Path,
        lease: TurnLease,
        (execution_nonce, inputs, transcript): (Uuid, &[String], Option<&TranscriptSource>),
        origin: Option<&Origin>,
        only_new: bool,
    ) -> Result<Self, StoreError> {
        if execution_nonce.is_nil() || lease.key.nonce.is_nil() {
            return Err(damage("agy recorded execution or turn has no nonce"));
        }
        let dir = recorded_dir(root, lease.key.destination.get(), only_new)?
            .ok_or_else(|| damage("recorded agy journal is missing"))?;
        crate::services::herdr_launch::clear_epoch::admit_recorded(
            lease.key.destination.get(),
            || {
                Self::live_at(
                    Backing::Recorded { failed: false },
                    &dir,
                    lease,
                    (execution_nonce, inputs, transcript),
                    origin,
                    only_new,
                )
            },
        )?
    }

    fn live_at(
        backing: Backing<'a>,
        dir: &Path,
        lease: TurnLease,
        (execution_nonce, inputs, transcript): (Uuid, &[String], Option<&TranscriptSource>),
        origin: Option<&Origin>,
        only_new: bool,
    ) -> Result<Self, StoreError> {
        let (path, lock, saved) = Self::locked(dir, lease.key)?;
        let saved = saved.filter(|state| !(only_new && state.unsent_failure()));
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
            version: 5,
            key: lease.key,
            revision: lease.revision,
            fingerprint: [0; 32],
            last_seq: 0,
            recorded: None,
            receipts: Vec::new(),
            footer: None,
            attempt: None,
            reposted: Vec::new(),
            ended: None,
            live: Some(Live {
                execution_nonce,
                origin: origin.cloned(),
                cards: Vec::new(),
                hidden_through: None,
                inputs: inputs.to_vec(),
                transcript: transcript.cloned(),
            }),
        });
        if state.lease() != lease
            || state.ended == Some(Stage::Cleared)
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

    pub(crate) fn close_cleared(
        root: &Path,
        lease: TurnLease,
        execution: Uuid,
        only_unsealed: bool,
    ) -> Result<bool, StoreError> {
        let Some(dir) = recorded_dir(root, lease.key.destination.get(), false)? else {
            return Ok(false);
        };
        let (path, lock, state) = Self::locked(&dir, lease.key)?;
        let Some(state) = state else { return Ok(false) };
        if state.lease() != lease
            || state
                .live
                .as_ref()
                .is_none_or(|live| live.execution_nonce != execution)
        {
            return Ok(false);
        }
        if !matches!(state.version, 5..=10) || !state.valid_live() {
            return Err(damage("invalid recorded journal for clear"));
        }
        if state.is_terminal() || (only_unsealed && state.sealed()) {
            return Ok(false);
        }
        let mut journal = Self {
            backing: Backing::Recorded { failed: false },
            path,
            state,
            _lock: lock,
        };
        journal.commit(|state| {
            state.ended = Some(Stage::Cleared);
            state.attempt = None;
            state.reposted.clear();
            if let Some(live) = &mut state.live {
                live.cards.retain(|card| card.receipt.is_some());
                for card in &mut live.cards {
                    card.pending = None;
                    card.desired = None;
                }
            }
        })?;
        Ok(true)
    }

    pub(crate) fn discard_unsealed(self) -> Result<(), StoreError> {
        if !matches!(self.backing, Backing::Recorded { failed: false })
            || self.state.empty_reservation().is_none()
        {
            return Err(damage("agy reservation is not empty"));
        }
        Ok(durable::unlink_synced(&self.path, false)?)
    }

    pub(crate) fn seal(&mut self, plan: PlanStamp<'_>) -> Result<(), StoreError> {
        if self.state.sealed() {
            return self.state.validate_plan(plan);
        }
        if self
            .state
            .live
            .as_ref()
            .is_none_or(|live| live.origin != plan.recorded.output_origin)
            || plan.recorded.footer.is_none()
            || self.state.key != plan.key
        {
            return Err(damage("agy seal differs from admitted live source"));
        }
        self.commit(|state| {
            state.version = plan.version;
            state.last_seq = plan.last_seq;
            state.fingerprint = plan.fingerprint;
            state.recorded = Some(plan.recorded.clone());
        })
    }

    fn locked(
        dir: &Path,
        key: TurnKey,
    ) -> Result<(PathBuf, JournalLock, Option<State>), StoreError> {
        let path = dir.join(format!("{}.json", key.id));
        let lock = JournalLock(Some(Self::lock(dir, key)?));
        let state = read_state(&path)?;
        Ok((path, lock, state))
    }

    fn lock(dir: &Path, key: TurnKey) -> Result<durable::LockedFile, StoreError> {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
        Ok(durable::LockedFile::try_lock(
            options.open(dir.join(format!("{}.lock", key.id)))?,
        )?)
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
        if next.live.as_ref().is_some_and(|live| {
            live.cards
                .iter()
                .any(|card| card.tool_end.is_some() || card.image.is_some())
        }) {
            next.version = 10;
        }
        if !next.valid_live() {
            return Err(damage("invalid agy live receipt state"));
        }
        let payload = serde_json::to_vec(&next)?;
        match &mut self.backing {
            Backing::Pane(store) => {
                store.mutate(|_| Ok(durable::replace(&self.path, &payload)?))?
            }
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

fn recorded_dir(root: &Path, channel: u64, create: bool) -> Result<Option<PathBuf>, StoreError> {
    if channel == 0 || !fs::symlink_metadata(root)?.is_dir() {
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
    if create {
        durable::ensure_dir(&dir)?;
    } else if !directory_exists(&dir)? {
        return Ok(None);
    }
    Ok(Some(dir))
}

fn directory_exists(path: &Path) -> Result<bool, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(damage("invalid agy delivery directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn writer_busy(root: &Path, key: TurnKey) -> Result<bool, StoreError> {
    let Some(dir) = recorded_dir(root, key.destination.get(), false)? else {
        return Ok(false);
    };
    match Journal::lock(&dir, key) {
        Ok(_) => Ok(false),
        Err(error) if error.would_block() => Ok(true),
        Err(error) => Err(error),
    }
}

pub(crate) fn holds_recorded(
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
        && state.ended != Some(Stage::Cleared)
        && state
            .live
            .is_some_and(|live| live.execution_nonce == execution_nonce))
}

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

pub fn running_input(
    root: &Path,
    channel: u64,
    origin: &str,
) -> Result<Option<NonZeroU64>, StoreError> {
    Ok(running_origins(root, channel)?
        .into_iter()
        .find(|(_, input)| input == origin)
        .map(|(message, _)| message))
}

pub fn running_origins(root: &Path, channel: u64) -> Result<Vec<(NonZeroU64, String)>, StoreError> {
    let mut found = Vec::new();
    for state in survey(root, channel)?.iter().filter(|s| !s.is_terminal()) {
        let inputs = state.live.iter().flat_map(|live| &live.inputs);
        found.extend(inputs.map(|input| (state.lease().key.id, input.clone())));
    }
    Ok(found)
}

impl TurnLease {
    pub async fn settle_session(
        self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        execution: Option<uuid::Uuid>,
        usage: Option<TurnTokenUsage>,
    ) -> Result<(), String> {
        let tokens = usage
            .and_then(TurnTokenUsage::context_tokens)
            .and_then(|tokens| i64::try_from(tokens).ok());
        sqlx::query(
                        "UPDATE sessions SET status='idle', active_turn_nonce=NULL, last_heartbeat=NOW(),
                                tokens=CASE WHEN $5::bigint IS NOT NULL AND hosted_execution->>'execution_nonce'=$4 THEN $5 ELSE tokens END,
                                tokens_updated_at=CASE WHEN $5::bigint IS NOT NULL AND hosted_execution->>'execution_nonce'=$4 THEN NOW() ELSE tokens_updated_at END
                         WHERE provider IN ('antigravity','claude','codex') AND identity_kind='discord_channel'
                           AND channel_id=$1 AND discord_token_hash=$2
                           AND ((active_turn_nonce=$3 AND hosted_execution->>'execution_nonce'=$4)
                             OR (active_turn_nonce IS NULL AND (hosted_execution IS NULL
                                 OR hosted_execution->>'state'='retired'
                                 OR hosted_execution->>'execution_nonce'=$4)))",
                    )
                    .bind(self.key.destination.to_string())
                    .bind(token_hash)
                    .bind(self.key.nonce.to_string())
                    .bind(execution.map(|execution| execution.simple().to_string()))
                    .bind(tokens)
                    .execute(pool)
                    .await
                    .map_err(|error| error.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recorded_journal_opens_and_replaces_on_every_platform() {
        let root = tempfile::tempdir().unwrap();
        let lease = TurnLease {
            key: TurnKey {
                destination: NonZeroU64::new(833_900_001).unwrap(),
                id: NonZeroU64::new(100_000_833_900_002).unwrap(),
                nonce: Uuid::new_v4(),
            },
            revision: NonZeroU64::MIN,
        };
        let execution = Uuid::new_v4();
        let source = (execution, &["input-1".to_owned()][..], None);
        let mut journal = Journal::live_recorded(root.path(), lease, source, None, true).unwrap();
        journal.commit(|state| state.reposted.push(7)).unwrap();
        drop(journal);
        let reopened = Journal::live_recorded(root.path(), lease, source, None, false).unwrap();
        assert_eq!(reopened.state().reposted, [7]);
        let dir = recorded_dir(root.path(), 833_900_001, false)
            .unwrap()
            .unwrap();
        let names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            names
                .iter()
                .all(|name| !name.to_string_lossy().ends_with(".tmp")),
            "{names:?}"
        );
        assert!(holds_recorded(root.path(), lease.key, execution).unwrap());
    }
}
