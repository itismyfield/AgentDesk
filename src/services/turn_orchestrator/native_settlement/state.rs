use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub use super::super::queued_head::OriginalGroup;
use super::super::queued_head::{
    QueueIdentity,
    v2_types::{AttemptRef, AttemptSource},
};
use super::*;
use crate::domain::human_input::native_source::{Episode, Source};
use crate::services::tui_input::human_frame::history::v2::native;

#[cfg(unix)]
pub type EvidenceList = std::sync::Arc<[native::Shared]>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    pub namespace: String,
    pub channel: u64,
    pub logical: String,
    pub nonce: String,
    pub ordinal: u64,
    pub session: String,
    pub file: [u64; 2],
    pub start: u64,
}

impl SourceBinding {
    pub fn for_source(
        namespace: &str,
        channel: u64,
        source: &crate::domain::human_input::native_source::Source,
        ordinal: u64,
    ) -> Result<(SourceId, Self), String> {
        let key = SourceId {
            path: source
                .transcript
                .to_str()
                .ok_or("native source path is not UTF-8")?
                .to_owned(),
            ino: source.file[1],
        };
        let logical = source.target["owner"]
            .as_str()
            .ok_or("native source owner missing")?;
        let nonce = source.target["execution_nonce"]
            .as_str()
            .ok_or("native source nonce missing")?;
        let binding = SourceBinding {
            namespace: namespace.into(),
            channel,
            logical: logical.into(),
            nonce: nonce.into(),
            ordinal,
            session: source.session_id.clone(),
            file: source.file,
            start: source.offset,
        };
        Ok((key, binding))
    }

    pub(super) fn names(
        &self,
        attempt: &AttemptId,
        source: &crate::domain::human_input::native_source::Source,
        handle: &SourceHandle,
    ) -> bool {
        self.namespace == attempt.namespace
            && self.channel == handle.owner
            && self.ordinal == handle.ordinal
            && self.session == source.session_id
            && self.file == source.file
            && self.start == source.offset
            && source.target["owner"] == self.logical
            && source.target["execution_nonce"] == self.nonce
            && !self.logical.trim().is_empty()
            && !self.nonce.trim().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRelease {
    pub serial: u64,
    pub from: SourceBinding,
    pub to: SourceBinding,
    pub to_attempt: AttemptId,
    pub through: u64,
    pub digest: String,
}

impl SourceRelease {
    pub(super) fn valid(&self) -> bool {
        self.serial > 0
            && self.from.channel != self.to.channel
            && self.from.namespace == self.to.namespace
            && self.to.namespace == self.to_attempt.namespace
            && !self.to_attempt.key.is_empty()
            && self.from.session == self.to.session
            && self.from.file[1] == self.to.file[1]
            && self.from.start <= self.through
            && self.through <= self.to.start
            && self.digest.len() == 64
            && self.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceGrant {
    pub source: crate::domain::human_input::native_source::Source,
    pub release: SourceRelease,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSeal {
    pub binding: SourceBinding,
    pub through: u64,
    pub digest: String,
}

impl SourceSeal {
    pub(super) fn valid(&self) -> bool {
        self.binding.start <= self.through
            && self.digest.len() == 64
            && self.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRoute {
    pub serial: u64,
    pub binding: SourceBinding,
    pub floor: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<SourceRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<SourceRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<SourceSeal>,
}

impl SourceRoute {
    pub(super) fn allows(&self, handle: &SourceHandle) -> bool {
        self.release.is_none()
            && self.binding.channel == handle.owner
            && self.floor <= handle.range[0]
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StoredAttribution", into = "StoredAttribution")]
pub struct Attribution {
    pub key: AttemptRef,
    pub followers: Vec<QueueIdentity>,
    pub owning_episode: Option<Episode>,
    pub(super) history_digest: Option<String>,
    pub(super) channel: Option<u64>,
    pub(super) source: Option<Source>,
    pub(super) extra: crate::domain::human_input::native_source::Extra,
    pub(super) exact_frame_hash: String,
    pub(super) frame_class_hash: String,
    pub(super) receipts: Vec<(String, Receipt)>,
    pub(super) absorbed_membership: Option<(u64, u64)>,
    pub(super) queue_refusal: Option<NoKeyQueueDebt>,
    pub(super) source_grant: Option<SourceGrant>,
    pub(super) planned_epoch: u64,
}

impl Attribution {
    pub(super) fn native_ticket(&self) -> Option<native::Ticket> {
        Some(native::Ticket {
            channel_id: self.channel?,
            key: serde_json::to_value(&self.key).ok()?.into(),
            owning_episode: self.owning_episode.clone(),
            source: self.source.clone(),
            extra: self.extra.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredAttribution {
    pub key: AttemptRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followers: Vec<QueueIdentity>,
    pub owning_episode: Option<Episode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) history_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) live: Option<Box<StoredRegistration>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StoredRegistration {
    pub(super) ticket: native::Ticket,
    pub(super) exact_frame_hash: String,
    pub(super) frame_class_hash: String,
    pub(super) receipts: Vec<(String, Receipt)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) absorbed_membership: Option<(u64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) queue_refusal: Option<NoKeyQueueDebt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_grant: Option<SourceGrant>,
    #[serde(default)]
    pub(super) planned_epoch: u64,
}

impl TryFrom<StoredAttribution> for Attribution {
    type Error = String;
    fn try_from(value: StoredAttribution) -> Result<Self, String> {
        let mut attr = Self {
            key: value.key,
            followers: value.followers,
            owning_episode: value.owning_episode,
            history_digest: value.history_digest,
            channel: None,
            source: None,
            extra: Default::default(),
            exact_frame_hash: String::new(),
            frame_class_hash: String::new(),
            receipts: Vec::new(),
            absorbed_membership: None,
            queue_refusal: None,
            source_grant: None,
            planned_epoch: 0,
        };
        if let Some(live) = value.live {
            if live.ticket.key != serde_json::to_value(&attr.key).map_err(|e| e.to_string())?
                || live.ticket.owning_episode != attr.owning_episode
            {
                return Err("native ticket attribution mismatch".into());
            }
            attr.channel = Some(live.ticket.channel_id);
            attr.source = live.ticket.source;
            attr.extra = live.ticket.extra;
            attr.exact_frame_hash = live.exact_frame_hash;
            attr.frame_class_hash = live.frame_class_hash;
            attr.receipts = live.receipts;
            attr.absorbed_membership = live.absorbed_membership;
            attr.queue_refusal = live.queue_refusal;
            attr.source_grant = live.source_grant;
            attr.planned_epoch = live.planned_epoch;
        }
        Ok(attr)
    }
}

impl From<Attribution> for StoredAttribution {
    fn from(attr: Attribution) -> Self {
        let live = attr.native_ticket().map(|ticket| {
            Box::new(StoredRegistration {
                ticket,
                exact_frame_hash: attr.exact_frame_hash,
                frame_class_hash: attr.frame_class_hash,
                receipts: attr.receipts,
                absorbed_membership: attr.absorbed_membership,
                queue_refusal: attr.queue_refusal,
                source_grant: attr.source_grant,
                planned_epoch: attr.planned_epoch,
            })
        });
        Self {
            key: attr.key,
            followers: attr.followers,
            owning_episode: attr.owning_episode,
            history_digest: attr.history_digest,
            live,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum NoKeyQueueDebt {
    Refused(String),
    Interrupted,
}

impl Attribution {
    pub fn original_group(&self) -> OriginalGroup {
        (self.key.clone(), self.members().cloned().collect())
    }

    pub(super) fn members(&self) -> impl Iterator<Item = &QueueIdentity> {
        std::iter::once(&self.key.identity).chain(&self.followers)
    }

    pub(super) fn originals(&self) -> impl Iterator<Item = u64> + '_ {
        self.members()
            .flat_map(|m| &m.sources)
            .map(|s| s.message_id)
    }

    pub(super) fn ids(&self, namespace: &str) -> (AttemptId, Ticket) {
        let q = &self.key.identity;
        (
            AttemptId {
                namespace: namespace.into(),
                key: self.key.attempt.nonce.clone(),
            },
            Ticket {
                input: q.primary,
                generation: q.queued_generation,
            },
        )
    }

    pub(super) fn frame(&self, digest: [u8; 32]) -> Frame {
        let offset = match &self.key.attempt.source {
            AttemptSource::Existing { offset, .. } => *offset,
            AttemptSource::PreSource { .. } => 0,
        };
        Frame {
            hash: FrameHash::Sha256(digest),
            offset,
        }
    }

    pub(super) fn validate(&self, id: &AttemptId, ticket: Ticket) -> Result<(), Refusal> {
        let attempt = &self.key.attempt;
        let mut inputs = BTreeSet::new();
        if id.key.trim().is_empty()
            || id.namespace.trim().is_empty()
            || id.namespace.split('/').next() != Some(attempt.provider.as_str())
            || self.ids(&id.namespace) != (id.clone(), ticket)
            || self.members().any(|member| {
                !member.sources.iter().any(|s| {
                    s.message_id == member.primary
                        && s.queued_generation == member.queued_generation
                }) || member
                    .sources
                    .iter()
                    .any(|s| s.message_id == 0 || !inputs.insert(s.message_id))
            })
        {
            return Err(Refusal::ImportBlocked);
        }
        if let Some(episode) = &self.owning_episode {
            native::Intent::Primary(episode.clone())
                .episode(ticket.input)
                .map_err(|_| Refusal::ImportBlocked)?;
        }
        Ok(())
    }
}

pub type Receipts = BTreeMap<ReceiptKind, Receipt>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceId {
    pub path: String,
    pub ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceHandle {
    pub owner: u64,
    pub source: SourceId,
    pub generation: u64,
    pub range: [u64; 2],
    pub ordinal: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FrameHash {
    LegacyBlake3(u64),
    Sha256([u8; 32]),
}

impl FrameHash {
    pub(super) fn could_match(self, other: Self) -> bool {
        match (self, other) {
            (Self::LegacyBlake3(a), Self::LegacyBlake3(b)) => a == b,
            (Self::Sha256(a), Self::Sha256(b)) => a == b,
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub hash: FrameHash,
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ReceiptKind {
    User,
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Receipt {
    pub source: SourceId,
    pub generation: u64,
    pub kind: ReceiptKind,
    pub row: u64,
    #[serde(default, skip_serializing_if = "missing_end")]
    pub end: u64,
}

impl Receipt {
    pub(super) fn complete(&mut self, row: &Self) -> Result<bool, Refusal> {
        if self == row {
            return Ok(false);
        }
        if self.end != 0
            || row.row >= row.end
            || self.generation != row.generation
            || self.source != row.source
            || self.kind != row.kind
            || self.row != row.row
        {
            return Err(Refusal::ReceiptConflict);
        }
        self.end = row.end;
        Ok(true)
    }
}

fn missing_end(end: &u64) -> bool {
    *end == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Supersession {
    NativeReceipt { by: AttemptId, receipt: Receipt },
    ForeignInterrupt(VerifiedInterrupt),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedInterrupt(Box<ForeignWitness>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignWitness {
    namespace: String,
    ticket: crate::domain::human_input::native_source::Ticket,
    membership_range: [u64; 2],
    membership_row: String,
    foreign_range: [u64; 2],
    foreign_row: String,
    foreign_hashes: Vec<String>,
    through: u64,
    registrations_fingerprint: String,
    digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Barrier {
    ForeignPrompt(Box<ForeignWitness>),
    Superseded(Supersession),
}

impl Barrier {
    #[cfg(unix)]
    pub fn from_stored(
        namespace: &str,
        saved: &crate::services::tui_input::human_frame::history::v2::native::Settlement,
    ) -> Result<Option<Self>, String> {
        let Some((b, digest)) = saved.stored_barrier(namespace)? else {
            return Ok(None);
        };
        let witness = Self::foreign_witness(b, digest);
        Ok(Some(match saved.outcome {
            None => Self::ForeignPrompt(witness),
            Some(_) => Self::Superseded(Supersession::ForeignInterrupt(VerifiedInterrupt(witness))),
        }))
    }

    #[cfg(unix)]
    pub fn foreign(
        b: crate::services::tui_o::writer::input_facts::native::Barrier,
    ) -> Result<Self, String> {
        let bytes = serde_json::to_vec(&b).map_err(|error| error.to_string())?;
        Ok(Self::ForeignPrompt(Self::foreign_witness(
            b,
            blake3::hash(&bytes).to_hex().to_string(),
        )))
    }

    #[cfg(unix)]
    pub fn verified_interrupt(
        &self,
        evidence: &crate::services::tui_input::human_frame::history::v2::native::proof::Evidence,
    ) -> Option<Supersession> {
        use crate::services::tui_input::human_frame::history::v2::native::Disposition::Cancelled;
        let Self::ForeignPrompt(w) = self else {
            return None;
        };
        (evidence.disposition == Cancelled
            && evidence.namespace == w.namespace
            && evidence.ticket == w.ticket
            && evidence.membership_row.as_deref() == Some(w.membership_row.as_str())
            && evidence.membership_range == Some((w.membership_range[0], w.membership_range[1]))
            && evidence.closer_range == Some((w.foreign_range[0], w.foreign_range[1]))
            && evidence.range == (w.membership_range[1], w.foreign_range[1])
            && evidence.authenticates_interrupt(&w.digest, &w.foreign_row))
        .then(|| Supersession::ForeignInterrupt(VerifiedInterrupt(w.clone())))
    }

    #[cfg(unix)]
    pub(super) fn observed(
        &self,
    ) -> Option<crate::services::tui_o::writer::input_facts::native::Barrier> {
        let Self::ForeignPrompt(w) = self else {
            return None;
        };
        Some(
            crate::services::tui_o::writer::input_facts::native::Barrier {
                namespace: w.namespace.clone(),
                ticket: w.ticket.clone(),
                membership_range: w.membership_range,
                membership_row: w.membership_row.clone(),
                foreign_range: w.foreign_range,
                foreign_row: w.foreign_row.clone(),
                foreign_hashes: w.foreign_hashes.clone(),
                through: w.through,
                registrations_fingerprint: w.registrations_fingerprint.clone(),
            },
        )
    }

    #[cfg(unix)]
    pub(super) fn observed_through(&self) -> Option<u64> {
        match self {
            Self::ForeignPrompt(w) => Some(w.through),
            _ => None,
        }
    }

    #[cfg(unix)]
    fn foreign_witness(
        b: crate::services::tui_o::writer::input_facts::native::Barrier,
        digest: String,
    ) -> Box<ForeignWitness> {
        Box::new(ForeignWitness {
            digest,
            namespace: b.namespace,
            ticket: b.ticket,
            membership_range: b.membership_range,
            membership_row: b.membership_row,
            foreign_range: b.foreign_range,
            foreign_row: b.foreign_row,
            foreign_hashes: b.foreign_hashes,
            through: b.through,
            registrations_fingerprint: b.registrations_fingerprint,
        })
    }

    pub(super) fn complete(&mut self, barrier: &Self) -> Result<bool, Refusal> {
        use Supersession::NativeReceipt;
        match (self, barrier) {
            (
                Self::Superseded(NativeReceipt { by, receipt }),
                Self::Superseded(NativeReceipt {
                    by: other,
                    receipt: row,
                }),
            ) if by == other => receipt.complete(row),
            (old, new) if old == new => Ok(false),
            _ => Err(Refusal::UnprovenSupersession),
        }
    }

    pub(super) fn validate(&self, state: &State, id: &AttemptId) -> Result<(), Refusal> {
        let valid = match self {
            Self::Superseded(Supersession::NativeReceipt { by, receipt }) => {
                let own = &state.attempts[id];
                let other = state
                    .attempts
                    .get(by)
                    .ok_or(Refusal::UnprovenSupersession)?;
                let phase = &own.phase;
                by != id
                    && by.namespace == id.namespace
                    && own
                        .attribution
                        .as_ref()
                        .zip(other.attribution.as_ref())
                        .is_some_and(|(a, b)| {
                            let (a, b) = (&a.key.attempt, &b.key.attempt);
                            a.provider == b.provider
                                && a.target == b.target
                                && !a.target.execution_nonce.is_empty()
                        })
                    && state.rows.get(&super::row_key(receipt)) == Some(by)
                    && other
                        .phase
                        .receipts()
                        .and_then(|rows| rows.get(&receipt.kind))
                        == Some(receipt)
                    && phase.source().is_some_and(|source| {
                        receipt.source == source.source
                            && receipt.generation == source.generation
                            && receipt.row < receipt.end
                            && receipt.end <= source.range[1]
                    })
                    && phase.receipts().is_some_and(|rows| {
                        rows.values().any(|own| {
                            own.row < own.end
                                && own.end <= receipt.row
                                && state.rows.get(&super::row_key(own)) == Some(id)
                        })
                    })
            }
            Self::ForeignPrompt(w)
            | Self::Superseded(Supersession::ForeignInterrupt(VerifiedInterrupt(w))) => {
                let attempt = &state.attempts[id];
                let source = w.ticket.source.as_ref().ok_or(Refusal::ForeignSource)?;
                let handle = attempt.phase.source().ok_or(Refusal::Unbound)?;
                let file = &handle.source;
                let owner = |kind, row| state.rows.get(&(file.clone(), kind, row));
                let kinds = [ReceiptKind::User, ReceiptKind::Command];
                w.namespace == id.namespace
                    && w.ticket.key.nonce() == Some(id.key.as_str())
                    && w.ticket.key.primary() == Some(attempt.ticket.input)
                    && w.ticket.channel_id == handle.owner
                    && source.transcript == std::path::Path::new(&file.path)
                    && source.file[1] == file.ino
                    && w.through <= handle.range[1]
                    && kinds
                        .iter()
                        .any(|&k| owner(k, w.membership_range[0]) == Some(id))
                    && kinds
                        .iter()
                        .all(|&k| owner(k, w.foreign_range[0]).is_none())
            }
        };
        valid.then_some(()).ok_or(Refusal::UnprovenSupersession)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Disposition {
    Executed,
    Withdrawn,
    Transferred,
    Cancelled,
    OperatorReleased,
    ClosedEpisode,
    Abstained,
    Failed,
}

impl Disposition {
    pub fn ran(self) -> bool {
        matches!(self, Self::Executed | Self::Failed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub disposition: Disposition,
    pub range: Option<[u64; 2]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Control {
    Cancelled {
        row: Option<serde_json::Value>,
    },
    OperatorReleased {
        row: Option<serde_json::Value>,
        hold_bound_notice: Option<uuid::Uuid>,
    },
    ClosedEpisode {
        row: Option<serde_json::Value>,
        range: [u64; 2],
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    BindSource(SourceHandle),
    MarkKeyed,
    MarkNotSent,
    MarkAbandoned,
    RecordReceipt(Receipt),
    RecordBarrier(Barrier),
    CommitOutcome(Outcome),
    CommitControl(Control),
    CommitSuperseded {
        proof: Supersession,
        range: Option<[u64; 2]>,
    },
    CommitAbstain {
        source_idle: bool,
    },
    AckWithdrawalNotice,
    AckCleanup,
    Retire,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttemptPhase {
    Planned {
        frame: Frame,
    },
    Bound {
        source: SourceHandle,
        frame: Frame,
    },
    NotSent {
        frame_hash: FrameHash,
    },
    Abandoned {
        frame_hash: FrameHash,
    },
    Keyed {
        source: Option<SourceHandle>,
        frame: Frame,
    },
    Receipted {
        source: SourceHandle,
        frame: Frame,
        receipts: Receipts,
    },
    Barriered {
        source: SourceHandle,
        frame: Frame,
        receipts: Receipts,
        barrier: Barrier,
    },
    OutcomeCommitted {
        #[serde(skip)]
        effect: Option<Box<super::EffectDebt>>,
        source: Option<SourceHandle>,
        receipts: Receipts,
        barrier: Option<Barrier>,
        outcome: Outcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control: Option<Control>,
        withdrawal_notice_acked: bool,
    },
    CleanupDone {
        #[serde(skip)]
        effect: Option<Box<super::EffectDebt>>,
        source: Option<SourceHandle>,
        receipts: Receipts,
        barrier: Option<Barrier>,
        outcome: Outcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control: Option<Control>,
    },
    Retired {
        source: Option<SourceHandle>,
        receipts: Receipts,
        disposition: Disposition,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    ImportBlocked,
    CommitPending,
    StaleEpoch,
    UnknownAttempt,
    AttemptExists,
    KeyAlreadyIssued,
    AdmissionHeld,
    OverBudget,
    ForeignSource,
    Unbound,
    InvalidOutcome,
    EffectMismatch,
    ControlMismatch,
    OutcomeFixed,
    ReceiptConflict,
    BelowFloor,
    SourceLive,
    UnprovenSupersession,
    InputDelivered(String),
    RowOwned(String),
    Contested(String),
    Illegal {
        phase: &'static str,
        command: &'static str,
    },
}

impl Outcome {
    fn valid(&self) -> bool {
        let needs_range = self.disposition.ran() || self.disposition == Disposition::Withdrawn;
        match self.range {
            Some([start, end]) => start < end,
            None => !needs_range,
        }
    }
}

impl Command {
    fn name(&self) -> &'static str {
        match self {
            Self::BindSource(_) => "BindSource",
            Self::MarkKeyed => "MarkKeyed",
            Self::MarkNotSent => "MarkNotSent",
            Self::MarkAbandoned => "MarkAbandoned",
            Self::RecordReceipt(_) => "RecordReceipt",
            Self::RecordBarrier(_) => "RecordBarrier",
            Self::CommitOutcome(_) => "CommitOutcome",
            Self::CommitControl(_) => "CommitControl",
            Self::CommitSuperseded { .. } => "CommitSuperseded",
            Self::CommitAbstain { .. } => "CommitAbstain",
            Self::AckWithdrawalNotice => "AckWithdrawalNotice",
            Self::AckCleanup => "AckCleanup",
            Self::Retire => "Retire",
        }
    }

    pub(super) fn outcome(&self) -> Option<Outcome> {
        let (disposition, range) = match self {
            Self::CommitOutcome(outcome) => return Some(*outcome),
            Self::CommitControl(Control::Cancelled { .. }) => (Disposition::Cancelled, None),
            Self::CommitControl(Control::OperatorReleased { .. }) => {
                (Disposition::OperatorReleased, None)
            }
            Self::CommitControl(Control::ClosedEpisode { range, .. }) => {
                (Disposition::ClosedEpisode, Some(*range))
            }
            Self::CommitSuperseded { range, .. } => (Disposition::Cancelled, *range),
            Self::CommitAbstain { .. } => (Disposition::Abstained, None),
            _ => return None,
        };
        Some(Outcome { disposition, range })
    }
}

impl AttemptPhase {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Planned { .. } => "Planned",
            Self::Bound { .. } => "Bound",
            Self::NotSent { .. } => "NotSent",
            Self::Abandoned { .. } => "Abandoned",
            Self::Keyed { .. } => "Keyed",
            Self::Receipted { .. } => "Receipted",
            Self::Barriered { .. } => "Barriered",
            Self::OutcomeCommitted { .. } => "OutcomeCommitted",
            Self::CleanupDone { .. } => "CleanupDone",
            Self::Retired { .. } => "Retired",
        }
    }

    pub fn frame(&self) -> Option<Frame> {
        match self {
            Self::Planned { frame }
            | Self::Bound { frame, .. }
            | Self::Keyed { frame, .. }
            | Self::Receipted { frame, .. }
            | Self::Barriered { frame, .. } => Some(*frame),
            _ => None,
        }
    }

    pub fn source(&self) -> Option<&SourceHandle> {
        match self {
            Self::Bound { source, .. }
            | Self::Receipted { source, .. }
            | Self::Barriered { source, .. } => Some(source),
            Self::Keyed { source, .. }
            | Self::OutcomeCommitted { source, .. }
            | Self::CleanupDone { source, .. }
            | Self::Retired { source, .. } => source.as_ref(),
            _ => None,
        }
    }

    pub fn receipts(&self) -> Option<&Receipts> {
        match self {
            Self::Receipted { receipts, .. }
            | Self::Barriered { receipts, .. }
            | Self::OutcomeCommitted { receipts, .. }
            | Self::CleanupDone { receipts, .. }
            | Self::Retired { receipts, .. } => Some(receipts),
            _ => None,
        }
    }

    pub fn barrier(&self) -> Option<&Barrier> {
        match self {
            Self::Barriered { barrier, .. } => Some(barrier),
            Self::OutcomeCommitted { barrier, .. } | Self::CleanupDone { barrier, .. } => {
                barrier.as_ref()
            }
            _ => None,
        }
    }

    pub fn outcome(&self) -> Option<Outcome> {
        match self {
            Self::OutcomeCommitted { outcome, .. } | Self::CleanupDone { outcome, .. } => {
                Some(*outcome)
            }
            _ => None,
        }
    }

    pub fn control(&self) -> Option<&Control> {
        match self {
            Self::OutcomeCommitted { control, .. } | Self::CleanupDone { control, .. } => {
                control.as_ref()
            }
            _ => None,
        }
    }

    pub fn unresolved(&self) -> bool {
        matches!(
            self,
            Self::Planned { .. }
                | Self::Bound { .. }
                | Self::Keyed { .. }
                | Self::Receipted { .. }
                | Self::Barriered { .. }
        )
    }

    pub fn holds_turn(&self) -> bool {
        self.unresolved() || matches!(self, Self::OutcomeCommitted { .. })
    }

    pub fn awaits_native_clear(&self) -> bool {
        self.may_have_sent() && self.holds_turn()
    }

    pub fn may_have_sent(&self) -> bool {
        !matches!(
            self,
            Self::Planned { .. }
                | Self::Bound { .. }
                | Self::NotSent { .. }
                | Self::Abandoned { .. }
        )
    }

    pub(super) fn apply(
        &self,
        command: &Command,
        exact_cancel: bool,
    ) -> Result<Option<Self>, Refusal> {
        use AttemptPhase::*;
        use Command::*;
        let illegal = || Refusal::Illegal {
            phase: self.name(),
            command: command.name(),
        };
        if let CommitSuperseded { proof, range } = command {
            let matches = match (self.barrier(), proof) {
                (Some(Barrier::Superseded(exact)), proof) => exact == proof,
                (
                    Some(Barrier::ForeignPrompt(saved)),
                    Supersession::ForeignInterrupt(VerifiedInterrupt(exact)),
                ) => saved == exact,
                _ => false,
            };
            if !matches {
                return Err(illegal());
            }
            let exact = match proof {
                Supersession::ForeignInterrupt(VerifiedInterrupt(w)) => {
                    *range == Some([w.membership_range[1], w.foreign_range[1]])
                }
                Supersession::NativeReceipt { receipt, .. } => range.is_some_and(|[start, end]| {
                    end == receipt.end
                        && start <= receipt.row
                        && self.receipts().is_some_and(|rows| {
                            rows.values()
                                .any(|own| own.row < own.end && own.end == start)
                        })
                }),
            };
            if !exact {
                return Err(Refusal::InvalidOutcome);
            }
        }
        if let Some(outcome) = command.outcome() {
            if !outcome.valid() {
                return Err(Refusal::InvalidOutcome);
            }
            let control = match command {
                CommitControl(control) => Some(control),
                _ => None,
            };
            if let Some(fixed) = self.outcome() {
                return if fixed == outcome && self.control() == control {
                    Ok(None)
                } else {
                    Err(Refusal::OutcomeFixed)
                };
            }
            use Disposition::*;
            match (self, command) {
                (Keyed { .. } | Receipted { .. }, CommitOutcome(_))
                    if matches!(outcome.disposition, Withdrawn | Transferred) => {}
                (Receipted { .. }, CommitOutcome(_))
                    if matches!(outcome.disposition, Executed | Failed | Cancelled)
                        && outcome.range.is_some() => {}
                (
                    Barriered {
                        barrier: Barrier::ForeignPrompt(_),
                        ..
                    },
                    CommitControl(Control::Cancelled { .. }),
                ) if exact_cancel => {}
                (Keyed { .. } | Receipted { .. }, CommitControl(_))
                | (Barriered { .. }, CommitControl(Control::OperatorReleased { .. }))
                | (
                    Barriered {
                        barrier: Barrier::Superseded(Supersession::NativeReceipt { .. }),
                        ..
                    },
                    CommitControl(Control::Cancelled { .. }),
                )
                | (
                    Barriered { .. },
                    CommitSuperseded { .. } | CommitAbstain { source_idle: true },
                ) => {}
                _ => return Err(illegal()),
            }
            return Ok(Some(OutcomeCommitted {
                source: self.source().cloned(),
                receipts: self.receipts().cloned().unwrap_or_default(),
                barrier: match command {
                    CommitSuperseded { proof, .. } => Some(Barrier::Superseded(proof.clone())),
                    _ => self.barrier().cloned(),
                },
                outcome,
                control: control.cloned(),
                withdrawal_notice_acked: false,
                effect: None,
            }));
        }
        match (self, command) {
            (Planned { frame }, BindSource(source)) => Ok(Some(Bound {
                source: source.clone(),
                frame: *frame,
            })),
            (Planned { frame } | Bound { frame, .. }, MarkKeyed) => Ok(Some(Keyed {
                source: self.source().cloned(),
                frame: *frame,
            })),
            (Planned { frame } | Bound { frame, .. }, MarkNotSent) => Ok(Some(NotSent {
                frame_hash: frame.hash,
            })),
            (Planned { frame } | Bound { frame, .. }, MarkAbandoned) => Ok(Some(Abandoned {
                frame_hash: frame.hash,
            })),
            (NotSent { .. }, MarkNotSent)
            | (Abandoned { .. }, MarkAbandoned)
            | (Keyed { .. } | Receipted { .. }, MarkKeyed) => Ok(None),
            (
                Keyed {
                    source: None,
                    frame,
                },
                BindSource(source),
            ) => Ok(Some(Keyed {
                source: Some(source.clone()),
                frame: *frame,
            })),
            (Keyed { frame, .. } | Receipted { frame, .. }, RecordReceipt(receipt)) => {
                let source = self.source().ok_or(Refusal::Unbound)?;
                let mut receipts = self.receipts().cloned().unwrap_or_default();
                if let Some(held) = receipts.insert(receipt.kind, receipt.clone()) {
                    return if held == *receipt {
                        Ok(None)
                    } else {
                        Err(Refusal::ReceiptConflict)
                    };
                }
                Ok(Some(Receipted {
                    source: source.clone(),
                    frame: *frame,
                    receipts,
                }))
            }
            (
                Receipted {
                    source,
                    frame,
                    receipts,
                },
                RecordBarrier(barrier),
            ) => Ok(Some(Barriered {
                source: source.clone(),
                frame: *frame,
                receipts: receipts.clone(),
                barrier: barrier.clone(),
            })),
            (
                OutcomeCommitted {
                    outcome,
                    withdrawal_notice_acked,
                    ..
                },
                AckWithdrawalNotice,
            ) if outcome.disposition == Disposition::Withdrawn => {
                if *withdrawal_notice_acked {
                    return Ok(None);
                }
                Ok(Some(OutcomeCommitted {
                    source: self.source().cloned(),
                    receipts: self.receipts().cloned().unwrap_or_default(),
                    barrier: self.barrier().cloned(),
                    outcome: *outcome,
                    control: self.control().cloned(),
                    withdrawal_notice_acked: true,
                    effect: self.effect().cloned().map(Box::new),
                }))
            }
            (
                OutcomeCommitted {
                    outcome, receipts, ..
                },
                AckCleanup,
            ) => Ok(Some(CleanupDone {
                effect: self.effect().cloned().map(Box::new),
                source: self.source().cloned(),
                receipts: receipts.clone(),
                barrier: self.barrier().cloned(),
                outcome: *outcome,
                control: self.control().cloned(),
            })),
            (
                CleanupDone {
                    outcome, receipts, ..
                },
                Retire,
            ) => Ok(Some(Retired {
                source: self.source().cloned(),
                receipts: receipts.clone(),
                disposition: outcome.disposition,
            })),
            (CleanupDone { .. }, AckCleanup) | (Retired { .. }, Retire) => Ok(None),
            _ => Err(illegal()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub passive: usize,
    pub debt: usize,
    pub passive_bytes: usize,
    pub debt_bytes: usize,
    pub candidate_bytes: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            passive: 64,
            debt: 256,
            passive_bytes: 128 << 10,
            debt_bytes: 8 << 20,
            candidate_bytes: 12 << 20,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Provenance {
    Attempt(AttemptId),
    BelowFloor,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Floor {
    #[serde(with = "super::store::pairs")]
    pub(super) sources: BTreeMap<SourceId, u64>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "super::store::pairs"
    )]
    pub(super) routes: BTreeMap<SourceId, super::SourceRoute>,
    closed: BTreeSet<u64>,
    through: u64,
}

impl Floor {
    pub(super) fn register(&mut self, source: &SourceId, ordinal: u64) {
        self.sources.entry(source.clone()).or_insert(ordinal);
    }

    pub(super) fn register_route(&mut self, source: &SourceId, ordinal: u64) {
        self.sources
            .entry(source.clone())
            .and_modify(|old| *old = (*old).max(ordinal))
            .or_insert(ordinal);
    }

    pub(super) fn close(&mut self, ordinal: u64) -> bool {
        if ordinal <= self.through || !self.closed.insert(ordinal) {
            return false;
        }
        while self.closed.remove(&(self.through + 1)) {
            self.through += 1;
        }
        true
    }

    pub(super) fn covers(&self, ordinal: u64) -> bool {
        ordinal <= self.through || self.closed.contains(&ordinal)
    }

    pub(super) fn admits(&self, ordinal: u64) -> bool {
        !self.covers(ordinal)
    }

    pub(super) fn admits_source(&self, source: &SourceId) -> bool {
        self.sources
            .get(source)
            .is_none_or(|ordinal| self.admits(*ordinal))
    }

    pub(super) fn covers_source(&self, source: &SourceId) -> bool {
        self.sources
            .get(source)
            .is_some_and(|ordinal| self.covers(*ordinal))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Obligation {
    Debt,
    Pinned,
    Compressible,
}

pub(super) fn obligation(floor: &Floor, attempt: &Attempt) -> Obligation {
    let live = attempt.attribution.as_ref();
    if live.is_some_and(|live| live.queue_refusal.is_some() || live.source_grant.is_some()) {
        return Obligation::Debt;
    }
    let phase = &attempt.phase;
    match phase {
        AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. } => Obligation::Compressible,
        AttemptPhase::Retired { .. }
            if phase
                .source()
                .is_none_or(|source| floor.covers(source.ordinal))
                && live.is_none_or(|live| {
                    live.receipts.is_empty() && live.absorbed_membership.is_none()
                }) =>
        {
            Obligation::Compressible
        }
        AttemptPhase::Retired { .. } => Obligation::Pinned,
        _ => Obligation::Debt,
    }
}

impl MigrationDrain {
    pub(super) fn freeze(state: &State, normalized_bytes: usize) -> Result<Self, String> {
        let mut frozen = Self {
            inputs: state.inputs.keys().copied().collect(),
            attempts: state.attempts.keys().cloned().collect(),
            sources: state.floor.sources.clone(),
            normalized_bytes: normalized_bytes as u64,
            quota: u64::MAX,
        };
        let metadata = serde_json::to_vec(&frozen).map_err(|error| error.to_string())?;
        let envelope_and_counters = 128 + 21 * frozen.sources.len() as u128;
        let total = normalized_bytes as u128
            + metadata.len() as u128
            + envelope_and_counters
            + frozen.completion_reserve(state)?;
        frozen.quota = u64::try_from(total).map_err(|error| error.to_string())?;
        Ok(frozen)
    }

    pub(super) fn permits(&self, state: &State, event: &SettlementEvent) -> bool {
        match event {
            SettlementEvent::Plan {
                attempt, ticket, ..
            } => {
                self.inputs.contains(&ticket.input)
                    && self.attempts.contains(attempt)
                    && state.attempts.contains_key(attempt)
            }
            SettlementEvent::Attempt { attempt, command } => {
                state.attempts.get(attempt).is_some_and(|held| {
                    self.attempts.contains(attempt)
                        && self.inputs.contains(&held.ticket.input)
                        && match command {
                            Command::BindSource(handle) => {
                                matches!(held.phase, AttemptPhase::Keyed { source: None, .. })
                                    && self.sources.get(&handle.source) == Some(&handle.ordinal)
                            }
                            Command::MarkKeyed => held.phase.may_have_sent(),
                            Command::RecordReceipt(row) => self.sources.contains_key(&row.source),
                            _ => true,
                        }
                })
            }
            SettlementEvent::CloseSource { ordinal } => self.sources.values().any(|n| n == ordinal),
            SettlementEvent::Effect(super::EffectEvent::Run { attempt, peers, .. }) => {
                self.attempts.contains(attempt)
                    && peers.iter().all(|(id, _, _)| self.attempts.contains(id))
            }
            SettlementEvent::Effect(event) => self.attempts.contains(event.attempt()),
            SettlementEvent::Clear(_) | SettlementEvent::NativeControl(_) => true,
            #[cfg(unix)]
            SettlementEvent::RecordObservedBarrier { attempt, .. } => {
                self.attempts.contains(attempt)
            }
            SettlementEvent::CompactDrain | SettlementEvent::Delivery(_) => true,
            #[cfg(unix)]
            SettlementEvent::SweepReplays(_) => true,
            #[cfg(unix)]
            SettlementEvent::StageSourceGrant { .. }
            | SettlementEvent::BindExactSource { .. }
            | SettlementEvent::SealSource { .. }
            | SettlementEvent::ReleaseSource { .. }
            | SettlementEvent::RecordExactMembership { .. }
            | SettlementEvent::AdvanceExactSource { .. }
            | SettlementEvent::ConfirmNativeRefusal(_)
            | SettlementEvent::AckNativeRefusal(_)
            | SettlementEvent::AbandonNativeUnkeyed(_) => false,
        }
    }

    pub(super) fn completion_reserve(&self, state: &State) -> Result<u128, String> {
        const PHASE_AND_ROW_FIELDS: u128 = 1024;
        fn width(value: &impl Serialize) -> Result<u128, String> {
            serde_json::to_vec(value)
                .map(|v| v.len() as u128)
                .map_err(|e| e.to_string())
        }
        let mut widest = 0;
        for (source, ordinal) in &self.sources {
            if state.floor.admits(*ordinal) {
                widest = widest.max(width(source)?);
            }
        }
        let mut bytes = 0;
        let mut largest_rival = 0;
        let mut remaining_barriers = 0;
        for (id, attempt) in &state.attempts {
            let phase = &attempt.phase;
            if obligation(&state.floor, attempt) == Obligation::Debt {
                bytes += PHASE_AND_ROW_FIELDS;
            }
            let source = match phase.source() {
                Some(handle) => width(&handle.source)?,
                None if widest > 0 && matches!(phase, AttemptPhase::Keyed { .. }) => {
                    bytes += widest;
                    widest
                }
                None => continue,
            };
            let pair = width(id)? + source;
            largest_rival = largest_rival.max(pair);
            if matches!(
                phase,
                AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
            ) {
                let remaining = 2 - phase.receipts().map_or(0, BTreeMap::len);
                bytes += 2 * remaining as u128 * pair;
                remaining_barriers += 1;
            }
        }
        Ok(bytes
            + largest_rival * remaining_barriers
            + state
                .effects()
                .filter(|(_, debt)| debt.next().is_some())
                .count() as u128
                * 512)
    }
}

impl Budget {
    pub(super) fn normal(&self, state: &State, bytes: u128) -> bool {
        if bytes > self.candidate_bytes as u128 || !self.admits(state) {
            return false;
        }
        let passive = state
            .attempts
            .iter()
            .filter(|(_, a)| obligation(&state.floor, a) == Obligation::Compressible);
        passive.clone().count() <= self.passive
            && passive.map(size).sum::<usize>() <= self.passive_bytes
    }

    pub(super) fn admits(&self, state: &State) -> bool {
        let held = state
            .attempts
            .iter()
            .filter(|(_, attempt)| obligation(&state.floor, attempt) == Obligation::Debt);
        let effects = state
            .effects()
            .filter(|(_, debt)| debt.next().is_some())
            .map(|entry| packed_size(&entry));
        let fixed = state.clear.as_ref().map_or(0, packed_size) + state.controls.size();
        held.clone().count() <= self.debt
            && held.map(size).chain(effects).sum::<usize>() + fixed <= self.debt_bytes
    }

    pub(super) fn prune(&self, state: &mut State, excess: usize) {
        let mut compressible: Vec<(bool, u64, AttemptId, usize)> = state
            .attempts
            .iter()
            .filter(|(id, attempt)| {
                obligation(&state.floor, attempt) == Obligation::Compressible
                    && !state
                        .clear
                        .as_ref()
                        .is_some_and(|clear| !clear.confirmed() && clear.covers(id))
            })
            .map(|(id, attempt)| {
                let no_key = matches!(
                    attempt.phase,
                    AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. }
                );
                let ordinal = attempt.phase.source().map_or(0, |source| source.ordinal);
                (no_key, ordinal, id.clone(), size((id, attempt)))
            })
            .collect();
        compressible.sort();
        let mut count = compressible.len();
        let mut bytes: usize = compressible.iter().map(|entry| entry.3).sum();
        let target = self.passive_bytes.min(bytes.saturating_sub(excess));
        for (_, _, id, held) in compressible {
            if count <= self.passive && bytes <= target {
                break;
            }
            count -= 1;
            bytes -= held;
            state.attempts.remove(&id);
            state.rows.retain(|_, owner| *owner != id);
        }
        let live: BTreeSet<u64> = state
            .attempts
            .values()
            .flat_map(Attempt::originals)
            .collect();
        let State {
            attempts,
            inputs,
            input_fence,
            controls,
            ..
        } = state;
        inputs.retain(|&input, record| {
            if live.contains(&input) {
                return true;
            }
            if !record.sent() {
                return !controls.cancelled(input);
            }
            if is_synthetic_headless_message_id_raw(input) {
                controls.refuse_replay(input);
            } else {
                *input_fence = (*input_fence).max(input);
            }
            false
        });
        controls.retain(
            *input_fence,
            |input| inputs.contains_key(&input),
            |attempt| attempts.contains_key(attempt),
        );
    }
}

fn size(entry: (&AttemptId, &Attempt)) -> usize {
    serde_json::to_vec(&entry).map_or(0, |bytes| bytes.len())
}

fn packed_size(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

pub(super) fn bind_route(
    state: &mut State,
    attempt: &AttemptId,
    handle: &SourceHandle,
    binding: SourceBinding,
    from: Option<SourceRelease>,
) -> Result<bool, Refusal> {
    let saved = state.floor.routes.get(&handle.source);
    let route = if let Some(old) = saved.filter(|route| route.release.is_none()) {
        if from.is_some()
            || !old.allows(handle)
            || old.binding.session != binding.session
            || old.binding.file != binding.file
        {
            return Err(Refusal::ForeignSource);
        }
        if binding.ordinal < old.binding.ordinal {
            return Ok(false);
        }
        if binding.ordinal == old.binding.ordinal {
            if binding.logical != old.binding.logical || binding.nonce != old.binding.nonce {
                return Err(Refusal::ForeignSource);
            }
            return Ok(false);
        }
        SourceRoute {
            binding,
            seal: None,
            ..old.clone()
        }
    } else if let Some(from) = from {
        if !from.valid()
            || &from.to_attempt != attempt
            || from.to != binding
            || saved.is_some_and(|old| old.serial >= from.serial)
        {
            return Err(Refusal::ForeignSource);
        }
        let next = from.serial.checked_add(1).ok_or(Refusal::OverBudget)?;
        SourceRoute {
            serial: next,
            binding,
            floor: from.through,
            from: Some(from),
            release: None,
            seal: None,
        }
    } else {
        if saved.is_some() {
            return Err(Refusal::ForeignSource);
        }
        SourceRoute {
            serial: 1,
            floor: 0,
            binding,
            from: None,
            release: None,
            seal: None,
        }
    };
    state.floor.routes.insert(handle.source.clone(), route);
    state.floor.register_route(&handle.source, handle.ordinal);
    Ok(true)
}

pub(super) fn seal_route(
    state: &mut State,
    source: &SourceId,
    seal: SourceSeal,
) -> Result<bool, Refusal> {
    let route = state
        .floor
        .routes
        .get_mut(source)
        .ok_or(Refusal::ForeignSource)?;
    if route.binding != seal.binding || route.release.is_some() || !seal.valid() {
        return Err(Refusal::ForeignSource);
    }
    match &route.seal {
        Some(old) if *old == seal => Ok(false),
        Some(_) => Err(Refusal::ForeignSource),
        None => {
            route.seal = Some(seal);
            close_sealed_route(state, source);
            Ok(true)
        }
    }
}

pub(super) fn close_sealed_route(state: &mut State, source: &SourceId) {
    let Some(seal) = state
        .floor
        .routes
        .get(source)
        .and_then(|route| route.seal.as_ref())
    else {
        return;
    };
    if let Ok(ordinals) = sealed_ordinals(state, source, &seal.binding, seal.through) {
        for ordinal in ordinals {
            state.floor.close(ordinal);
        }
    }
}

fn sealed_ordinals(
    state: &State,
    source: &SourceId,
    binding: &SourceBinding,
    through: u64,
) -> Result<Vec<u64>, Refusal> {
    use crate::services::turn_orchestrator::queued_head::v2_types::AttemptSource;
    let mut closed = vec![binding.ordinal];
    for attempt in state.attempts.values() {
        if let Some(handle) = attempt.phase.source() {
            if &handle.source == source {
                if obligation(&state.floor, attempt) == Obligation::Debt
                    || handle.range[1] > through
                {
                    return Err(Refusal::SourceLive);
                }
                closed.push(handle.ordinal);
            }
        } else if attempt.phase.unresolved()
            && attempt
                .attribution
                .as_ref()
                .is_none_or(|attr| match &attr.key.attempt.source {
                    AttemptSource::PreSource {
                        expected_session_id,
                        expected_transcript,
                        ..
                    } => {
                        let target = &attr.key.attempt.target;
                        (target.owner == binding.logical && target.execution_nonce == binding.nonce)
                            || expected_session_id.as_ref() == Some(&binding.session)
                            || expected_transcript.as_ref() == Some(&source.path)
                    }
                    AttemptSource::Existing {
                        session_id,
                        transcript,
                        file,
                        ..
                    } => {
                        session_id == &binding.session
                            && (transcript == &source.path || *file == binding.file)
                    }
                })
        {
            return Err(Refusal::SourceLive);
        }
    }
    Ok(closed)
}

pub(super) fn closing_ordinals(
    state: &State,
    source: &SourceId,
    release: &SourceRelease,
) -> Result<Option<Vec<u64>>, Refusal> {
    let route = state
        .floor
        .routes
        .get(source)
        .ok_or(Refusal::ForeignSource)?;
    if route.release.as_ref() == Some(release) {
        return Ok(None);
    }
    if route.release.is_some()
        || route.serial != release.serial
        || route.binding != release.from
        || !release.valid()
        || route.seal.as_ref().is_none_or(|sealed| {
            sealed.binding != release.from
                || sealed.through != release.through
                || sealed.digest != release.digest
        })
    {
        return Err(Refusal::ForeignSource);
    }
    sealed_ordinals(state, source, &route.binding, release.through).map(Some)
}

pub(super) fn release_route(
    state: &mut State,
    source: &SourceId,
    release: SourceRelease,
) -> Result<bool, Refusal> {
    let Some(closed) = closing_ordinals(state, source, &release)? else {
        return Ok(false);
    };
    for ordinal in closed {
        state.floor.close(ordinal);
    }
    state
        .floor
        .routes
        .get_mut(source)
        .ok_or(Refusal::ForeignSource)?
        .release = Some(release);
    Ok(true)
}

use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use sha2::{Digest, Sha256};
impl Attribution {
    fn live(
        channel: u64,
        epoch: u64,
        key: &AttemptRef,
        followers: &[QueueIdentity],
        owning_episode: Option<Episode>,
        digest: [u8; 32],
        frame_class_hash: String,
    ) -> Self {
        Self {
            key: key.clone(),
            followers: followers.to_vec(),
            owning_episode,
            history_digest: None,
            channel: Some(channel),
            source: None,
            extra: Default::default(),
            exact_frame_hash: hex::encode(digest),
            frame_class_hash,
            receipts: Vec::new(),
            absorbed_membership: None,
            queue_refusal: None,
            source_grant: None,
            planned_epoch: epoch,
        }
    }
}

#[cfg(unix)]
impl ChannelSettlement {
    fn control_holds_input(&self, id: &AttemptId, attempt: &Attempt) -> bool {
        self.committed.clear.as_ref().is_some_and(|clear| {
            clear.withholds_wake(id) || attempt.originals().any(|input| clear.protects_input(input))
        }) || self.committed.controls.has_intent(id)
            || attempt
                .originals()
                .any(|input| self.committed.controls.cancelled(input))
    }

    pub(super) fn inherit_keyed(
        reg: &native::EvidenceRegistration,
        key: &AttemptRef,
        followers: &[QueueIdentity],
        ordinal: u64,
    ) -> Option<(Self, SourceId, SourceBinding)> {
        let ticket = &reg.ticket;
        let channel = ticket.channel_id;
        let episode = ticket.owning_episode.as_ref()?;
        let source = ticket.source.as_ref()?;
        let (id, binding) =
            SourceBinding::for_source(&reg.namespace, channel, source, ordinal).ok()?;
        let mut state = Self::new(channel, 1, Budget::default());
        let mut digest = [0; 32];
        hex::decode_to_slice(&reg.exact_frame_hash, &mut digest).ok()?;
        let attribution = Attribution::live(
            channel,
            state.epoch(),
            key,
            followers,
            Some(episode.clone()),
            digest,
            reg.frame_hash.clone(),
        );
        let (attempt, original) = attribution.ids(&reg.namespace);
        for event in [
            SettlementEvent::Plan {
                attempt: attempt.clone(),
                ticket: original,
                frame: attribution.frame(digest),
                attribution: Some(Box::new(attribution)),
            },
            SettlementEvent::BindExactSource {
                attempt: attempt.clone(),
                source: source.clone(),
                handle: SourceHandle {
                    owner: channel,
                    source: id.clone(),
                    generation: episode.generation,
                    range: [source.offset; 2],
                    ordinal,
                },
                authority: Some(Box::new((binding.clone(), None))),
            },
            SettlementEvent::Attempt {
                attempt,
                command: Command::MarkKeyed,
            },
        ] {
            let revision = state.apply(state.epoch(), event).ok()??;
            if !state.commit_ack(revision) {
                return None;
            }
        }
        Some((state, id, binding))
    }
}

impl ChannelStore {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn with_first_key<R>(
        &mut self,
        epoch: u64,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
        original: &PendingQueueItem,
        issue: impl FnOnce(
            &AttemptRef,
            &str,
            &mut crate::services::turn_orchestrator::queued_head::v2::WriterLease,
        ) -> R,
    ) -> Result<R, StoreError> {
        let state = self.settlement();
        if epoch != state.epoch() {
            return Err(StoreError::Refused(Refusal::StaleEpoch));
        }
        if original.channel_id != Some(state.channel) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let namespace = self.namespace.clone();
        let expected = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .map_err(StoreError::Reservation)?;
        let attempt = self
            .plan_reserved_first_key(
                epoch,
                key,
                &expected.frame,
                &expected.followers,
                expected.episode.clone(),
            )
            .await?;
        let valid = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .is_ok_and(|current| current == expected);
        let command = if valid {
            Command::MarkKeyed
        } else {
            Command::MarkAbandoned
        };
        self.commit_new(epoch, SettlementEvent::Attempt { attempt, command })
            .await?;
        if !valid {
            return Err(StoreError::Reservation(
                "native reservation replaced".into(),
            ));
        }
        let (active, item) = (key.clone(), original.clone());
        let (text, mut lease) = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if owner.native_reservation(&active, &item, &namespace)? != expected {
                    return Err("native reservation replaced".into());
                }
                let clock = || chrono::Utc::now().timestamp_millis().max(0) as u64;
                let permit = owner.arm_bootstrap(&active, clock())?;
                owner.approve_first_key(&active, &clock)?;
                Ok((expected.frame, permit.consume(&active)?))
            })
            .await
            .map_err(StoreError::Reservation)?;
        Ok(issue(key, &text, &mut lease))
    }

    #[cfg(unix)]
    pub async fn prepare_first_key(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
        original: &PendingQueueItem,
        now: u64,
    ) -> Result<
        (
            AttemptId,
            crate::services::turn_orchestrator::queued_head::v2::EffectPermit,
        ),
        StoreError,
    > {
        let state = self.settlement();
        if original.channel_id != Some(state.channel) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        if self.settlement().unconfirmed_clear().is_some() {
            return Err(StoreError::Refused(Refusal::AdmissionHeld));
        }
        self.sweep_replays(mailbox, now).await?;
        let epoch = self.settlement().epoch();
        let namespace = self.namespace.clone();
        let expected = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .map_err(StoreError::Reservation)?;
        self.retain_replays(mailbox, key, &expected.followers, now)
            .await?;
        let attempt = self
            .plan_reserved_first_key(
                epoch,
                key,
                &expected.frame,
                &expected.followers,
                expected.episode.clone(),
            )
            .await?;
        let (key, original) = (key.clone(), original.clone());
        let armed = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if owner.native_reservation(&key, &original, &namespace)? != expected {
                    return Err("native reservation replaced".into());
                }
                Ok(owner.arm_bootstrap(&key, now))
            })
            .await
            .map_err(StoreError::Reservation)
            .and_then(|result| result.map_err(StoreError::BeforeEffect));
        match armed {
            Ok(permit) => Ok((attempt, permit)),
            Err(error) => {
                self.abandon_unarmed(&attempt).await?;
                Err(error)
            }
        }
    }

    async fn plan_reserved_first_key(
        &mut self,
        epoch: u64,
        key: &AttemptRef,
        frame: &str,
        followers: &[QueueIdentity],
        owning_episode: Option<Episode>,
    ) -> Result<AttemptId, StoreError> {
        let state = self.settlement();
        if let Some((_, refusal)) = state.committed.replays(key, followers).next() {
            return Err(StoreError::Refused(refusal));
        }
        let digest = Sha256::digest(frame.as_bytes()).into();
        let attribution = Attribution::live(
            state.channel(),
            epoch,
            key,
            followers,
            owning_episode,
            digest,
            format!("{:x}", Sha256::digest(frame.trim().as_bytes())),
        );
        let (attempt, ticket) = attribution.ids(&self.namespace);
        let plan = SettlementEvent::Plan {
            attempt: attempt.clone(),
            ticket,
            frame: attribution.frame(digest),
            attribution: Some(Box::new(attribution)),
        };
        self.commit_new(epoch, plan).await?;
        Ok(attempt)
    }

    #[cfg(unix)]
    async fn retain_replays(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
        followers: &[QueueIdentity],
        now: u64,
    ) -> Result<(), StoreError> {
        let committed = &self.settlement().committed;
        let refused: Vec<_> = committed.replays(key, followers).collect();
        let Some((_, first)) = refused.first().cloned() else {
            return Ok(());
        };
        let refused: Vec<_> = (refused.into_iter())
            .map(|(input, refusal)| (input, format!("{refusal:?}")))
            .collect();
        let key = key.clone();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("V2 not adopted")?
                    .retain_settled(&key, &refused, now)
            })
            .await
            .map_err(StoreError::Reservation)?;
        Err(StoreError::Refused(first))
    }

    #[cfg(unix)]
    async fn sweep_replays(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        now: u64,
    ) -> Result<(), StoreError> {
        let evidence = mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .map(|owner| owner.replay_evidence(now))
                    .transpose()
            })
            .await
            .map_err(StoreError::Reservation)?;
        let Some(evidence) = evidence else {
            return Ok(());
        };
        let draining = self.settlement().committed.migration_drain.is_some();
        self.commit_event(SettlementEvent::SweepReplays(evidence.clone()))
            .await?;
        if draining {
            self.commit_event(SettlementEvent::SweepReplays(evidence))
                .await?;
        }
        Ok(())
    }

    pub async fn authorize_first_key(&mut self, attempt: &AttemptId) -> Result<(), StoreError> {
        if self.settlement().unconfirmed_clear().is_some() {
            return Err(StoreError::Refused(Refusal::AdmissionHeld));
        }
        let current = self
            .settlement()
            .attempt(attempt)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        if current
            .attribution
            .as_ref()
            .filter(|a| a.channel.is_some())
            .is_some_and(|a| a.source_grant.is_some())
        {
            return Err(StoreError::Refused(Refusal::AdmissionHeld));
        }
        if let Some(source) = current.phase.source() {
            self.check_source_owner(attempt, None)?;
            if self
                .source_route(&source.source)
                .is_some_and(|route| route.seal.is_some())
            {
                return Err(StoreError::Refused(Refusal::AdmissionHeld));
            }
        }
        self.commit_new(
            self.settlement().epoch(),
            SettlementEvent::Attempt {
                attempt: attempt.clone(),
                command: Command::MarkKeyed,
            },
        )
        .await
    }

    #[cfg(unix)]
    pub fn has_pending_recovery(&self) -> bool {
        let state = self.settlement();
        state.clear_fence().is_some_and(|clear| !clear.confirmed())
            || state.attempts().any(|(_, attempt)| {
                let Some(live) = attempt
                    .attribution
                    .as_ref()
                    .filter(|attr| attr.channel.is_some())
                else {
                    return false;
                };
                live.planned_epoch < state.epoch()
                    && !matches!(
                        attempt.phase,
                        AttemptPhase::NotSent { .. }
                            | AttemptPhase::Abandoned { .. }
                            | AttemptPhase::Retired { .. }
                    )
            })
    }

    #[cfg(unix)]
    pub async fn revoke_waiting_reservation(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        selected: Option<u64>,
    ) -> Result<(), StoreError> {
        if self
            .settlement()
            .unconfirmed_clear()
            .is_some_and(|clear| selected.is_none_or(|input| clear.protects_input(input)))
        {
            return Err(StoreError::Refused(Refusal::AdmissionHeld));
        }
        let key = mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .map(|owner| owner.native_cancel_reservation(selected))
                    .transpose()
                    .map(Option::flatten)
            })
            .await
            .map_err(StoreError::Reservation)?;
        match key {
            Some(key) => self.release_unissued(mailbox, &key).await,
            None => Ok(()),
        }
    }

    #[cfg(unix)]
    pub async fn release_unissued(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
    ) -> Result<(), StoreError> {
        if self.settlement().pending.is_some() {
            self.resume_publication().await?;
        }
        let captured = self.settlement().unconfirmed_clear().is_some_and(|clear| {
            let queue = clear.fence().queue.as_ref();
            queue.and_then(|queue| queue.reservation()) == Some(key)
        });
        if captured {
            return Ok(());
        }
        let key = key.clone();
        let named =
            |attempt: &Attempt| (attempt.attribution.as_ref()).is_some_and(|attr| attr.key == key);
        if !self.settlement().attempts().any(|(_, a)| named(a)) {
            return mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native queue owner unavailable")?
                        .release_reserved(&key)
                        .map(drop)
                })
                .await
                .map_err(StoreError::Reservation);
        }
        let Some((id, members, ticket, restored, abandoned)) =
            self.settlement().attempts().find_map(|(id, attempt)| {
                let attr = attempt.attribution.as_ref()?;
                if attr.key != key {
                    return None;
                }
                let ticket = attr.native_ticket()?;
                let abandoned = matches!(attempt.phase, AttemptPhase::Abandoned { .. })
                    && matches!(&attr.queue_refusal, Some(NoKeyQueueDebt::Interrupted));
                (abandoned
                    || matches!(
                        attempt.phase,
                        AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                    ))
                .then(|| {
                    (
                        id.clone(),
                        attr.members().cloned().collect::<Vec<_>>(),
                        ticket,
                        attr.planned_epoch < self.settlement().epoch(),
                        abandoned,
                    )
                })
            })
        else {
            return Ok(());
        };
        if !abandoned {
            self.commit_event(SettlementEvent::AbandonNativeUnkeyed(NativeUnissued {
                attempt: id.clone(),
                restored,
            }))
            .await?;
        }
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native queue owner unavailable")?
                    .recover_native_no_key(&key, &members, &ticket, None)
            })
            .await
            .map_err(StoreError::Reservation)?;
        self.ack_no_first_key(&id).await
    }

    #[cfg(unix)]
    pub fn confirm_no_first_key<'a>(
        &'a mut self,
        attempt: &AttemptId,
        proof: &crate::services::claude_tui::owner_input::NotSentProof,
    ) -> impl std::future::Future<Output = Result<(), StoreError>> + Send + use<'a> {
        let refusal = self
            .native_ticket(attempt)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))
            .and_then(|ticket| {
                if proof.channel() != ticket.channel_id
                    || !proof.matches_attempt(&ticket.key.to_value())
                {
                    return Err(StoreError::Refused(Refusal::ForeignSource));
                }
                Ok(NativeRefusal {
                    attempt: attempt.clone(),
                    reason: proof.reason().to_owned(),
                })
            });
        async move {
            self.commit_event(SettlementEvent::ConfirmNativeRefusal(refusal?))
                .await
                .map(|_| ())
        }
    }

    #[cfg(unix)]
    pub async fn ack_no_first_key(&mut self, attempt: &AttemptId) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::AckNativeRefusal(attempt.clone()))
            .await
            .map(|_| ())
    }

    #[cfg(unix)]
    pub async fn retain_native_custody(
        &self,
        mailbox: &ChannelMailboxHandle,
        id: &AttemptId,
    ) -> Result<(), StoreError> {
        let input = self
            .settlement()
            .attempt(id)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        if !input.phase.unresolved() || !input.phase.may_have_sent() {
            return Ok(());
        }
        let attr = input
            .attribution
            .as_ref()
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        let (key, originals) = attr.original_group();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native queue owner unavailable")?
                    .retain_native_custody(&key, &originals)
            })
            .await
            .map_err(StoreError::Reservation)
    }

    #[cfg(unix)]
    pub async fn refresh_restart_notices(
        &self,
        mailbox: &ChannelMailboxHandle,
    ) -> Result<(), StoreError> {
        let state = self.settlement();
        let restart_notices = state
            .attempts()
            .filter_map(|(id, input)| {
                let attr = input.attribution.as_ref()?;
                (attr.channel.is_some()
                    && attr.planned_epoch < state.epoch()
                    && matches!(input.phase, AttemptPhase::Keyed { .. })
                    && attr.receipts.is_empty()
                    && attr.absorbed_membership.is_none()
                    && !state.control_holds_input(id, input))
                .then(|| (id.key.clone(), attr.original_group()))
            })
            .collect();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut().map_or(Ok(()), |owner| {
                    owner.reconcile_restart_keyed_notices(&restart_notices)
                })
            })
            .await
            .map_err(StoreError::Reservation)
    }

    #[cfg(unix)]
    pub async fn recover_no_first_keys(
        &mut self,
        mailbox: &ChannelMailboxHandle,
    ) -> Result<(), StoreError> {
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        if let Err(error) = self.sweep_replays(mailbox, now).await {
            tracing::warn!(
                channel_id = self.settlement().channel(),
                ?error,
                "expired replay evidence remains after boot"
            );
        }
        let live = self
            .settlement()
            .attempts()
            .filter(|(_, input)| {
                input.phase.unresolved()
                    && input.phase.may_have_sent()
                    && input
                        .attribution
                        .as_ref()
                        .is_some_and(|attr| attr.channel.is_some())
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in live {
            self.retain_native_custody(mailbox, &id).await?;
        }
        let previous_epoch: Vec<_> = self
            .settlement()
            .committed
            .attempts
            .iter()
            .filter_map(|(id, a)| {
                let live = a.attribution.as_ref().filter(|a| a.channel.is_some())?;
                (live.planned_epoch != 0
                    && live.planned_epoch < self.settlement().epoch()
                    && matches!(
                        a.phase,
                        AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                    )
                    && !self.settlement().control_holds_input(id, a))
                .then(|| id.clone())
            })
            .collect();
        for id in previous_epoch {
            self.commit_event(SettlementEvent::AbandonNativeUnkeyed(NativeUnissued {
                attempt: id,
                restored: true,
            }))
            .await?;
        }
        let outstanding: Vec<_> = self
            .settlement()
            .committed
            .attempts
            .iter()
            .filter_map(|(id, a)| {
                let attribution = a.attribution.as_ref()?;
                let debt = attribution.queue_refusal.as_ref()?;
                let reason = match debt {
                    NoKeyQueueDebt::Refused(reason) => Some(reason.clone()),
                    NoKeyQueueDebt::Interrupted => None,
                };
                Some((
                    id.clone(),
                    attribution.key.clone(),
                    attribution.members().cloned().collect::<Vec<_>>(),
                    attribution.native_ticket()?,
                    reason,
                ))
            })
            .collect();
        for (id, key, members, ticket, reason) in outstanding {
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native queue owner unavailable")?
                        .recover_native_no_key(&key, &members, &ticket, reason)
                })
                .await
                .map_err(StoreError::Reservation)?;
            self.ack_no_first_key(&id).await?;
        }
        Ok(())
    }

    #[cfg(unix)]
    async fn abandon_unarmed(&mut self, attempt: &AttemptId) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::AbandonNativeUnkeyed(NativeUnissued {
            attempt: attempt.clone(),
            restored: false,
        }))
        .await
        .map(|_| ())
    }

    pub fn native_ticket(&self, attempt: &AttemptId) -> Option<native::Ticket> {
        self.settlement()
            .attempt(attempt)?
            .attribution
            .as_ref()?
            .native_ticket()
    }

    #[cfg(unix)]
    pub fn native_evidence_registrations(&self) -> EvidenceList {
        let revision = self.settlement().revision();
        let mut kept = self.evidence.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, list)) = &*kept
            && *at == revision
        {
            return list.clone();
        }
        let list = self.build_evidence_registrations();
        *kept = Some((revision, list.clone()));
        list
    }

    #[cfg(unix)]
    fn build_evidence_registrations(&self) -> EvidenceList {
        self.settlement()
            .committed
            .attempts
            .iter()
            .filter_map(|(id, attempt)| {
                let live = attempt.attribution.as_ref()?;
                Some(std::sync::Arc::new(native::EvidenceRegistration {
                    namespace: id.namespace.clone(),
                    ticket: live.native_ticket()?,
                    frame_hash: live.frame_class_hash.clone(),
                    exact_frame_hash: live.exact_frame_hash.clone(),
                    devices: Vec::new(),
                    receipts: live.receipts.iter().map(|(uuid, _)| uuid.clone()).collect(),
                    absorbed_membership: live.absorbed_membership,
                    candidate: matches!(
                        attempt.phase,
                        AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
                    ),
                    not_sent: matches!(
                        attempt.phase,
                        AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. }
                    ),
                    barrier: attempt.phase.barrier().and_then(Barrier::observed),
                }))
            })
            .collect()
    }

    #[cfg(unix)]
    pub async fn bind_exact_source(
        &mut self,
        attempt: &AttemptId,
        source: Source,
        source_ordinal: u64,
        through: u64,
        authority: Option<(super::SourceBinding, Option<super::SourceRelease>)>,
    ) -> Result<(), StoreError> {
        if self.is_activated() != authority.is_some() {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let ticket = self
            .native_ticket(attempt)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        source
            .validate(&ticket.key)
            .map_err(StoreError::Reservation)?;
        let Some(generation) = self.settlement().attempt(attempt).map(|current| {
            ticket
                .owning_episode
                .as_ref()
                .map_or(current.ticket.generation, |e| e.generation)
        }) else {
            return Err(StoreError::Refused(Refusal::UnknownAttempt));
        };
        let handle = SourceHandle {
            owner: ticket.channel_id,
            source: SourceId {
                path: source
                    .transcript
                    .to_str()
                    .ok_or(StoreError::Refused(Refusal::ForeignSource))?
                    .into(),
                ino: source.file[1],
            },
            generation,
            range: [source.offset, through],
            ordinal: source_ordinal,
        };
        self.commit_event(SettlementEvent::BindExactSource {
            attempt: attempt.clone(),
            handle,
            source,
            authority: authority.map(Box::new),
        })
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    pub async fn record_exact_receipt(
        &mut self,
        attempt: &AttemptId,
        ticket: &native::Ticket,
        receipt: Receipt,
        uuid: &str,
        exact_frame_hash: &str,
        through: u64,
    ) -> Result<bool, StoreError> {
        self.check_source_owner(attempt, Some((receipt.row, through)))?;
        let live = self
            .settlement()
            .attempt(attempt)
            .and_then(|a| a.attribution.as_ref())
            .filter(|a| a.channel.is_some())
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        if live.native_ticket().as_ref() != Some(ticket)
            || live.exact_frame_hash != exact_frame_hash
        {
            return Err(StoreError::Refused(Refusal::ReceiptConflict));
        }
        self.commit_event(SettlementEvent::RecordExactMembership {
            attempt: attempt.clone(),
            receipt,
            uuid: uuid.into(),
            through,
        })
        .await
        .map(|revision| revision.is_some())
    }

    #[cfg(unix)]
    pub async fn commit_observed_barrier(
        &mut self,
        attempt: &AttemptId,
        ticket: &native::Ticket,
        proof: Barrier,
    ) -> Result<(), StoreError> {
        if self.native_ticket(attempt).as_ref() != Some(ticket) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let through = proof
            .observed_through()
            .ok_or(StoreError::Refused(Refusal::UnprovenSupersession))?;
        self.check_source_owner(attempt, Some((through, through)))?;
        self.commit_event(SettlementEvent::RecordObservedBarrier {
            attempt: attempt.clone(),
            proof,
            through,
        })
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    pub async fn advance_source(
        &mut self,
        attempt: &AttemptId,
        ticket: &native::Ticket,
        through: u64,
    ) -> Result<(), StoreError> {
        if self.native_ticket(attempt).as_ref() != Some(ticket) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        self.check_source_owner(attempt, Some((through, through)))?;
        self.commit_event(SettlementEvent::AdvanceExactSource {
            attempt: attempt.clone(),
            through,
        })
        .await
        .map(|_| ())
    }
}
