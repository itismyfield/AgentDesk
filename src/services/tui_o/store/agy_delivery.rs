use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use super::{ChannelStore, StoreError, damage, durable};
#[cfg(unix)]
use crate::domain::file_sync::fsync_parent_dir;
use crate::domain::token_usage::TurnTokenUsage;
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
#[cfg(windows)]
use crate::services::platform::private_file::windows;
use crate::services::tui_input::input_key::{SYNTHETIC_KEY_BASE, is_discord_key};
use uuid::Uuid;

mod archive;
pub(super) use archive::has_archive;
pub use archive::{
    archived_clear, archived_for_execution, finish_clear, known_inputs, migrate_completed,
    purge_done, with_history,
};
mod cards;
pub mod plan;

pub type Hash = [u8; 32];

pub fn hash(text: &str) -> Hash {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).into()
}

pub(super) const DIR: &str = "agy-delivery";
pub const READABLE_VERSIONS: [u32; 13] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
pub const SPEECH_PIECE: usize = 1 << 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnKey {
    pub destination: NonZeroU64,
    pub id: NonZeroU64,
    pub nonce: Uuid,
}

impl TurnKey {
    pub fn autonomous(destination: NonZeroU64, execution: Uuid, start: u64) -> Self {
        let (owner, low) = execution.as_u64_pair();
        let id = SYNTHETIC_KEY_BASE + (low ^ start) % (i64::MAX as u64 - SYNTHETIC_KEY_BASE);
        Self {
            destination,
            id: NonZeroU64::new(id).unwrap_or(NonZeroU64::MAX),
            nonce: Uuid::from_u64_pair(owner, start),
        }
    }

    pub fn is_autonomous(&self, execution: Uuid) -> bool {
        *self == Self::autonomous(self.destination, execution, self.nonce.as_u64_pair().1)
    }

    pub fn discord_message(&self) -> Option<u64> {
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

pub struct Seal {
    pub steered: Vec<u64>,
    pub key: TurnKey,
    pub last_seq: u64,
    pub terminal: Terminal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Terminal {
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
pub struct Recorded {
    #[serde(skip)]
    pub display: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steered: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered_inputs: Vec<u64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_start: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub permission_timeout: bool,
}

pub struct PlanStamp<'a> {
    accepted: Option<chrono::DateTime<chrono::Utc>>,
    pub key: TurnKey,
    pub fingerprint: Hash,
    pub legacy_fingerprint: Hash,
    pub recorded: &'a Recorded,
    pub version: u32,
    pub last_seq: u64,
    pub pieces: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Footer,
    #[serde(rename = "Inflight")]
    Settle,
    Release,
    Queue,
    Complete,
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Attempt {
    Prepared,
    Omitted(Option<(HistoryFloor, NonZeroU64)>),
    HandedOff,
    HandedOffWithHistory {
        floor: HistoryFloor,
        bot: NonZeroU64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistoryFloor {
    Empty,
    After(NonZeroU64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub message: NonZeroU64,
    pub bot: NonZeroU64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptSource {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resumed: Vec<(u64, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing_bot: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub person_wrote: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Live {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_decision: Option<crate::services::agy_acp::relay::launch::ScreenDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screen_inputs: Vec<u64>,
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
pub struct CardImage {
    pub key: String,
    pub filename: String,
    pub data: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Card {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<CardImage>,
    pub ordinal: usize,
    #[serde(rename = "tool_end", default, skip_serializing_if = "Option::is_none")]
    pub activity_end: Option<usize>,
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
pub struct CardWrite {
    pub payload: String,
    pub attempt: Attempt,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    version: u32,
    key: TurnKey,
    revision: NonZeroU64,
    fingerprint: Hash,
    pub last_seq: u64,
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
    pub fn lease(&self) -> TurnLease {
        TurnLease {
            key: self.key,
            revision: self.revision,
        }
    }

    pub fn autonomous(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| self.key.is_autonomous(live.execution_nonce))
    }

    pub fn hand_off(&mut self, card: Option<usize>, floor: Option<HistoryFloor>, bot: NonZeroU64) {
        let attempt = match floor {
            Some(floor) => {
                self.version = self.version.max(2);
                Attempt::HandedOffWithHistory { floor, bot }
            }
            None => Attempt::HandedOff,
        };
        self.set_attempt(card, attempt);
    }

    pub fn set_attempt(&mut self, card: Option<usize>, attempt: Attempt) {
        match card {
            Some(index) => {
                let write = self.card_mut(index).pending.as_mut();
                write.expect("open activity").attempt = attempt;
            }
            None => self.attempt = Some(attempt),
        }
    }

    pub fn card_mut(&mut self, index: usize) -> &mut Card {
        &mut self.live.as_mut().expect("open live journal").cards[index]
    }

    pub fn has_receipt(&self, id: NonZeroU64) -> bool {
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
                matches!(self.version, 2..=13) && self.receipts.is_empty()
            }
            Some(Attempt::Omitted(_)) => false,
            Some(Attempt::HandedOff) => self.version == 1 || !self.receipts.is_empty(),
            _ => true,
        }
    }

    pub fn recorded_source(&self) -> Result<(Seal, &Recorded), StoreError> {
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

    pub fn sealed(&self) -> bool {
        self.recorded.is_some()
    }

    pub fn empty_reservation(&self) -> Option<&Live> {
        self.live.as_ref().filter(|live| {
            !self.sealed()
                && self.last_seq == 0
                && live.cards.is_empty()
                && live.screen_decision.is_none()
        })
    }

    pub fn unsent_failure(&self) -> bool {
        self.sealed()
            && self.last_seq == 0
            && self.ended == Some(Stage::Complete)
            && self.live.as_ref().is_some_and(|live| live.cards.is_empty())
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.ended, Some(Stage::Complete | Stage::Cleared)) && self.cards_settled()
    }

    pub fn cleared(&self) -> bool {
        self.ended == Some(Stage::Cleared) && self.valid_live()
    }

    pub fn validate_plan(&self, plan: PlanStamp<'_>) -> Result<(), StoreError> {
        let fingerprint = match (self.version, plan.version, &self.recorded) {
            (1 | 2, 3, None) => plan.legacy_fingerprint,
            (3, 3, Some(source))
            | (4 | 5, 5, Some(source))
            | (6, 6, Some(source))
            | (7, 7, Some(source))
            | (8, 8, Some(source))
            | (9, 9, Some(source))
            | (10..=13, 5..=9, Some(source))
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

pub fn journal_release() -> tokio::sync::watch::Receiver<()> {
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

#[derive(Default)]
struct Unsaved(Option<(PathBuf, Vec<u8>)>);

impl Drop for Unsaved {
    fn drop(&mut self) {
        if let Some((path, payload)) = self.0.take()
            && let Err(error) = durable::replace_private(&path, &payload)
        {
            tracing::warn!(%error, "agy card result was not saved on close");
        }
    }
}

pub struct Journal<'a> {
    backing: Backing<'a>,
    path: PathBuf,
    state: State,
    unsaved: Unsaved,
    _lock: JournalLock,
}

impl<'a> Journal<'a> {
    pub fn open(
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

    pub fn open_recorded(root: &Path, plan: PlanStamp<'_>) -> Result<Self, StoreError> {
        if plan.recorded.footer.is_none() {
            return Err(damage("recorded agy replay requires a recorded plan"));
        }
        let dir =
            existing(root, plan.key)?.ok_or_else(|| damage("recorded agy journal is missing"))?;
        crate::services::hosted_launch::clear_epoch::admit_recorded(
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
                #[cfg(unix)]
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
            unsaved: Unsaved::default(),
            _lock: lock,
        })
    }

    pub fn live_for(
        root: &Path,
        lease: TurnLease,
        (execution_nonce, inputs, transcript): (Uuid, &[String], Option<&TranscriptSource>),
        origin: Option<&Origin>,
        provider: Option<&str>,
    ) -> Result<Self, StoreError> {
        let only_new = provider.is_some();
        if execution_nonce.is_nil() || lease.key.nonce.is_nil() {
            return Err(damage("agy recorded execution or turn has no nonce"));
        }
        let dir = match provider {
            Some(p) => scoped(root, lease.key.destination.get(), p, true)?,
            None => existing(root, lease.key)?,
        }
        .ok_or_else(|| damage("recorded agy journal is missing"))?;
        crate::services::hosted_launch::clear_epoch::admit_recorded(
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
        let (mut path, lock, saved) = Self::locked(dir, lease.key)?;
        let replace_archive = only_new
            && saved.as_ref().is_some_and(State::unsent_failure)
            && path.parent() != Some(dir);
        if replace_archive {
            path = dir.join(format!("{}.json", lease.key.id));
        }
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
                screen_decision: None,
                screen_inputs: Vec::new(),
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
            unsaved: Unsaved::default(),
            _lock: lock,
        };
        if fresh {
            journal.commit(|_| {})?;
            if replace_archive {
                archive::forget_unsent(dir, lease.key.id)?;
            }
        }
        #[cfg(unix)]
        if !fresh {
            fsync_parent_dir(&journal.path)?;
        }
        Ok(journal)
    }

    pub fn close_cleared(
        root: &Path,
        lease: TurnLease,
        execution: Uuid,
        only_unsealed: bool,
    ) -> Result<bool, StoreError> {
        let Some(dir) = existing(root, lease.key)? else {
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
        if !matches!(state.version, 5..=13) || !state.valid_live() {
            return Err(damage("invalid recorded journal for clear"));
        }
        if state.is_terminal() || (only_unsealed && state.sealed()) {
            return Ok(false);
        }
        let mut journal = Self {
            backing: Backing::Recorded { failed: false },
            path,
            state,
            unsaved: Unsaved::default(),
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

    pub fn discard_unsealed(self) -> Result<(), StoreError> {
        if !matches!(self.backing, Backing::Recorded { failed: false })
            || self.state.empty_reservation().is_none()
        {
            return Err(damage("agy reservation is not empty"));
        }
        #[cfg(windows)]
        windows::open(&self.path)?;
        durable::unlink_synced(&self.path, false)?;
        #[cfg(windows)]
        if self.path.try_exists()? {
            return Err(damage("agy reservation removal unconfirmed"));
        }
        Ok(())
    }

    pub fn seal(&mut self, plan: PlanStamp<'_>) -> Result<(), StoreError> {
        self.seal_with_inputs(plan, &[])
    }

    pub fn seal_with_inputs(
        &mut self,
        plan: PlanStamp<'_>,
        inputs: &[u64],
    ) -> Result<(), StoreError> {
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
        if let Some(display) = &plan.recorded.display {
            let bytes = serde_json::to_vec(&(plan.fingerprint, hash(display), display))?;
            durable::replace_private(&self.path.with_extension("display"), &bytes)?;
        }
        self.commit(|state| {
            if let Some(live) = &mut state.live {
                live.screen_inputs = inputs.to_vec();
                use crate::services::turn_summary_line::quota::legacy_started;
                if let Some(source) = &mut live.transcript
                    && let Some(at) = plan.accepted
                    && let Some(start) = legacy_started(&source.started_at)
                    && start.timestamp() == at.timestamp()
                {
                    source.started_at = at.to_rfc3339();
                }
            }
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
        let lock = JournalLock(Some(Self::lock(dir, key)?));
        let (path, state) = archive::lookup(dir, key.id)?;
        Ok((path, lock, state))
    }

    fn lock(dir: &Path, key: TurnKey) -> Result<durable::LockedFile, StoreError> {
        let path = dir.join(format!("{}.lock", key.id));
        let file = durable::LockedFile::try_lock(Self::lock_file(path)?)?;
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&file.metadata()?) == 0 {
            return Err(io::Error::from(io::ErrorKind::WouldBlock).into());
        }
        Ok(file)
    }

    fn lock_file(path: PathBuf) -> Result<fs::File, StoreError> {
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?
        };
        #[cfg(windows)]
        let file = {
            if let Err(error) = windows::create_private(&path, false)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
            let file = windows::open_owned(&path, true, true)?;
            if !file.metadata()?.is_file() {
                return Err(damage("invalid agy journal lock"));
            }
            file
        };
        Ok(file)
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn retained_post_source(&self, card: Option<usize>) -> bool {
        matches!(&self.backing, Backing::Recorded { failed: false })
            && match card {
                None => self.state.sealed(),
                Some(index) => self
                    .state
                    .live
                    .as_ref()
                    .and_then(|live| live.cards.get(index))
                    .is_some_and(|card| card.pending.is_some()),
            }
    }

    pub fn lease(&self) -> TurnLease {
        self.state.lease()
    }

    fn updated(&self, f: impl FnOnce(&mut State)) -> Result<State, StoreError> {
        if matches!(&self.backing, Backing::Recorded { failed: true }) {
            return Err(StoreError::Rejected(
                "reopen the recorded agy journal after an I/O error".into(),
            ));
        }
        let mut next = self.state.clone();
        f(&mut next);
        if let Some(live) = &next.live {
            if let Some(saved) = self
                .state
                .live
                .as_ref()
                .and_then(|live| live.screen_decision.as_ref())
                && live.screen_decision.as_ref() != Some(saved)
            {
                return Err(damage("agy screen decision changed"));
            }
            if live.screen_decision.is_some() {
                next.version = 13;
            } else if self.state.version == 12 || live.cards.iter().any(Card::omitted) {
                next.version = 12;
            } else if !live.screen_inputs.is_empty() {
                next.version = 11;
            } else if live
                .cards
                .iter()
                .any(|card| card.activity_end.is_some() || card.image.is_some())
            {
                next.version = 10;
            }
        }
        if !next.valid_live() {
            return Err(damage("invalid agy live receipt state"));
        }
        Ok(next)
    }

    pub fn stage(&mut self, f: impl FnOnce(&mut State)) -> Result<(), StoreError> {
        if matches!(self.backing, Backing::Pane(_)) {
            return self.commit(f);
        }
        let next = self.updated(f)?;
        self.unsaved.0 = Some((self.path.clone(), serde_json::to_vec(&next)?));
        self.state = next;
        Ok(())
    }

    pub fn commit(&mut self, f: impl FnOnce(&mut State)) -> Result<(), StoreError> {
        let next = self.updated(f)?;
        let payload = serde_json::to_vec(&next)?;
        self.unsaved.0 = None;
        match &mut self.backing {
            Backing::Pane(store) => {
                store.mutate(|_| Ok(durable::replace(&self.path, &payload)?))?
            }
            Backing::Recorded { failed } => {
                if let Err(error) = durable::replace_private(&self.path, &payload) {
                    *failed = true;
                    return Err(error.into());
                }
            }
        }
        self.state = next;
        if matches!(self.backing, Backing::Recorded { .. })
            && !self.state.cleared()
            && self.state.is_terminal()
        {
            archive::publish(&mut self.path, &self.state)?;
        }
        Ok(())
    }
}

fn read_state(path: &Path) -> Result<Option<State>, StoreError> {
    let Some(mut state) = read_record::<State>(path)? else {
        return Ok(None);
    };
    if let Some(recorded) = &mut state.recorded
        && let Terminal::Done { body, posted, .. } = &recorded.terminal
        && body.get(*posted..).is_some_and(|s| s.contains(['|', '[']))
        && let Some((key, checksum, display)) = archive::read_display(path)?
        && key == state.fingerprint
    {
        if hash(&display) != checksum {
            return Err(damage("agy answer display checksum mismatch"));
        }
        recorded.display = Some(display);
    }
    Ok(Some(state))
}

fn read_record<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    #[cfg(unix)]
    let opened = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    };
    #[cfg(windows)]
    let opened = windows::open(path);
    match opened {
        Ok(file) if file.metadata()?.is_file() => serde_json::from_reader(io::BufReader::new(file))
            .map(Some)
            .map_err(|error| damage(error.to_string())),
        Ok(_) => Err(damage("agy delivery journal is not a file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn recorded_provider<'a>(
    origin: Option<&'a Origin>,
    transcript: Option<&'a TranscriptSource>,
) -> &'a str {
    origin
        .map(Origin::provider)
        .or_else(|| transcript?.session_key.split_once('/').map(|x| x.0))
        .filter(|p| PROVIDERS.contains(p))
        .unwrap_or("antigravity")
}

const PROVIDERS: [&str; 3] = ["antigravity", "claude", "codex"];
fn existing(root: &Path, key: TurnKey) -> Result<Option<PathBuf>, StoreError> {
    let mut found = None;
    for p in PROVIDERS {
        if let Some(dir) = scoped(root, key.destination.get(), p, false)?
            && archive::lookup(&dir, key.id)?
                .1
                .is_some_and(|s| s.key == key)
            && found.replace(dir).is_some()
        {
            return Err(damage("ambiguous recorded input"));
        }
    }
    Ok(found)
}
fn scoped(root: &Path, channel: u64, p: &str, create: bool) -> Result<Option<PathBuf>, StoreError> {
    let exists = directory_exists(root, false)?;
    if !exists && !create {
        return Ok(None);
    }
    if channel == 0 || !exists {
        return Err(damage("invalid recorded agy runtime root or destination"));
    }
    let base = root.join(super::STORE_DIR_NAME);
    let destination = base.join(channel.to_string());
    if !PROVIDERS.contains(&p) {
        return Err(damage("unknown journal provider"));
    }
    let legacy = destination.join(DIR);
    let dir = legacy.join(p);
    for part in [&base, &destination, &legacy, &dir] {
        if create {
            #[cfg(unix)]
            durable::ensure_dir(part)?;
            #[cfg(windows)]
            if let Err(error) = windows::create_directory(part)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
        }
        if !directory_exists(part, part == &dir || part == &legacy)? {
            if create {
                return Err(damage("recorded agy directory disappeared"));
            }
            return Ok(None);
        }
    }
    Ok(Some(dir))
}

fn directory_exists(path: &Path, _private: bool) -> Result<bool, StoreError> {
    #[cfg(unix)]
    let metadata = fs::symlink_metadata(path);
    #[cfg(windows)]
    let metadata = windows::open_owned(path, _private, false).and_then(|file| file.metadata());
    match metadata {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(damage("invalid agy delivery directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub fn writer_busy(root: &Path, key: TurnKey) -> Result<bool, StoreError> {
    let Some(dir) = existing(root, key)? else {
        return Ok(false);
    };
    match Journal::lock(&dir, key) {
        Ok(_) => Ok(false),
        Err(error) if error.would_block() => Ok(true),
        Err(error) => Err(error),
    }
}

pub fn holds_recorded(
    root: &Path,
    key: TurnKey,
    execution_nonce: Uuid,
) -> Result<bool, StoreError> {
    let Some(dir) = existing(root, key)? else {
        return Ok(false);
    };
    let Some(state) = archive::lookup(&dir, key.id)?.1 else {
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

pub fn journal_channels(root: &Path) -> Result<Vec<u64>, StoreError> {
    channels(root, true)
}

pub fn listed_channels(root: &Path) -> Result<Vec<u64>, StoreError> {
    channels(root, false)
}

fn channels(root: &Path, migrate: bool) -> Result<Vec<u64>, StoreError> {
    let base = root.join(super::STORE_DIR_NAME);
    let mut channels = Vec::new();
    if directory_exists(root, false)? && directory_exists(&base, false)? {
        for entry in fs::read_dir(base)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(channel) = name
                .to_str()
                .and_then(|name| name.parse::<NonZeroU64>().ok())
                && name == channel.to_string().as_str()
                && directory_exists(&entry.path(), false)?
                && directory_exists(&entry.path().join(DIR), true)?
            {
                if !migrate {
                    channels.push(channel.get());
                    continue;
                }
                let old = entry.path().join(DIR);
                let _migration =
                    durable::LockedFile::lock(Journal::lock_file(old.join("migration.lock"))?)?;
                for state in read_dir_states(&old, channel.get())? {
                    let Some(live) = &state.live else { continue };
                    let _lock = Journal::lock(&old, state.key)?;
                    let p = recorded_provider(live.origin.as_ref(), live.transcript.as_ref());
                    let new = scoped(root, channel.get(), p, true)?
                        .ok_or_else(|| damage("missing journal directory"))?;
                    let name = format!("{}.json", state.key.id);
                    let (src, dst) = (old.join(&name), new.join(&name));
                    if !src.try_exists()? {
                        continue;
                    }
                    let _target = Journal::lock(&new, state.key)?;
                    if dst.try_exists()? {
                        return Err(damage("recorded journal migration conflict"));
                    }
                    fs::rename(&src, &dst)?;
                    #[cfg(unix)]
                    {
                        fsync_parent_dir(&dst)?;
                        fsync_parent_dir(&src)?;
                    }
                }
                channels.push(channel.get());
            }
        }
    }
    Ok(channels)
}

pub fn active(root: &Path, channel: u64) -> Result<Vec<State>, StoreError> {
    let mut all = Vec::new();
    for p in PROVIDERS {
        all.extend(active_for(root, channel, p)?)
    }
    Ok(all)
}
pub type OpenTranscript = (TranscriptSource, Vec<String>);

pub fn open_transcript(
    root: &Path,
    provider: &str,
    key: TurnKey,
    execution: Uuid,
) -> Result<Option<OpenTranscript>, StoreError> {
    let Some(dir) = scoped(root, key.destination.get(), provider, false)? else {
        return Ok(None);
    };
    Ok(read_state(&dir.join(format!("{}.json", key.id)))?
        .filter(|state| {
            state.key == key
                && !state.sealed()
                && state.ended.is_none()
                && READABLE_VERSIONS.contains(&state.version)
                && state.valid_live()
        })
        .and_then(|state| state.live)
        .filter(|live| live.execution_nonce == execution)
        .and_then(|live| Some((live.transcript?, live.inputs))))
}

pub fn active_for(root: &Path, channel: u64, provider: &str) -> Result<Vec<State>, StoreError> {
    let Some(dir) = scoped(root, channel, provider, false)? else {
        return Ok(Vec::new());
    };
    read_dir_states(&dir, channel)
}

fn read_dir_states(dir: &Path, channel: u64) -> Result<Vec<State>, StoreError> {
    read_matching(dir, channel, |_| true)
}

fn read_matching(
    dir: &Path,
    channel: u64,
    mut include: impl FnMut(&Path) -> bool,
) -> Result<Vec<State>, StoreError> {
    let mut states = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(std::ffi::OsStr::to_str) != Some("json") || !include(&path) {
            continue;
        }
        if !entry.file_type()?.is_file() {
            return Err(damage("invalid agy delivery journal kind"));
        }
        #[cfg(any(test, feature = "test-support"))]
        READS.with(|count| count.set(count.get().saturating_add(1)));
        let Some(state) = read_state(&path)? else {
            continue;
        };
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

#[cfg(any(test, feature = "test-support"))]
std::thread_local! { static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(any(test, feature = "test-support"))]
pub fn survey_read_count<T>(f: impl FnOnce() -> T) -> (T, usize) {
    READS.with(|count| {
        let before = count.get();
        (f(), count.get() - before)
    })
}

pub fn survey(root: &Path, channel: u64) -> Result<Vec<State>, StoreError> {
    let open = active(root, channel)?;
    let mut states = with_history(open, root, channel, &mut Default::default())?;
    states.sort_by_key(|s| s.lease().key.id);
    states.dedup_by_key(|s| s.lease().key);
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
    for state in active(root, channel)?.iter().filter(|s| !s.is_terminal()) {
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
        crate::db::dispatched_sessions::recorded_turn::RecordedTurn {
            channel_id: &self.key.destination.to_string(),
            discord_token_hash: token_hash,
            turn_nonce: &self.key.nonce.to_string(),
        }
        .settle_pg(
            pool,
            execution.map(|execution| execution.simple().to_string()),
            tokens,
            crate::config::session_hosts::local_node(),
        )
        .await
        .map_err(|error| error.to_string())
    }
}
