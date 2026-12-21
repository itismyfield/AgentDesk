use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::super::queued_head::{
    QueueIdentity,
    v2_types::{AttemptRef, AttemptSource},
};
use super::{AttemptId, State, Ticket};
use crate::domain::human_input::native_source::Episode;
use crate::services::tui_input::human_frame::history::v2::native;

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
pub struct Attribution {
    pub key: AttemptRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followers: Vec<QueueIdentity>,
    pub owning_episode: Option<Episode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) history_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) live: Option<Box<LiveRegistration>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LiveRegistration {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum NoKeyQueueDebt {
    Refused(String),
    Interrupted,
}

pub type OriginalGroup = (AttemptRef, Vec<QueueIdentity>);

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
                    && w.ticket.key["attempt"]["nonce"] == id.key
                    && w.ticket.key["identity"]["primary"] == attempt.ticket.input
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
        source: Option<SourceHandle>,
        receipts: Receipts,
        barrier: Option<Barrier>,
        outcome: Outcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control: Option<Control>,
        withdrawal_notice_acked: bool,
    },
    CleanupDone {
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
        let needs_range = matches!(
            self.disposition,
            Disposition::Executed | Disposition::Withdrawn
        );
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

    pub fn awaits_native_clear(&self) -> bool {
        self.may_have_sent() && (self.unresolved() || matches!(self, Self::OutcomeCommitted { .. }))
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
                    if matches!(outcome.disposition, Executed | Cancelled)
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
                }))
            }
            (
                OutcomeCommitted {
                    outcome, receipts, ..
                },
                AckCleanup,
            ) => Ok(Some(CleanupDone {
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
