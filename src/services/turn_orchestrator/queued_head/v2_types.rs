//! Durable V2 data: the owner's queue, attempts, retained inputs and admission binds.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ClaudeHandoffJournal {
    pub id: String,
    pub logical: String,
    pub session_key: String,
    pub(crate) original: QueueIdentity,
    pub pin: Option<serde_json::Value>,
    pub ended: bool,
    pub failures: u32,
    pub notice_acked: bool,
    #[serde(default)]
    pub retry_after_ms: u64,
    /// The front spending the retry budget; absent, the journal's original spends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) spender: Option<QueueIdentity>,
}

use super::{HeadPhase, PendingQueueItem, QueueIdentity};
use crate::domain::session_identity::PaneEpoch;
use serde::{Deserialize, Serialize};

mod closed;
pub use closed::ReplayEvidence;
pub(crate) use closed::{Closed, ClosedEntry};
pub(crate) mod cold_source;
pub(crate) mod effort_restart;
#[cfg(any(test, feature = "test-support"))]
#[path = "v2/owner_tests/fixtures/previous_v2_reader.rs"]
pub mod previous_v2;
pub(crate) mod retry_wait;
pub mod rotation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveBlock {
    HeadInjection,
    EffortRestart,
    #[cfg(unix)]
    OutstandingClaim,
    #[cfg(unix)]
    RetryWait,
    #[cfg(unix)]
    TurnRunning,
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
pub struct FrontState {
    pub source: (u64, u64),
    pub blocked: Option<DriveBlock>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(remote = "SnapshotV2")]
pub struct SnapshotV2 {
    pub(crate) version: u32,
    #[serde(flatten, with = "queued_items")]
    pub items: Vec<PendingQueueItem>,
    pub head_injection: Option<InputAttempt>,
    pub retained_inputs: Vec<RetainedInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) hold_notices: Vec<HoldNotice>,
    #[serde(flatten)]
    pub(crate) closed: Closed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) native_clear: Option<(uuid::Uuid, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_bindings: Vec<cold_source::BindingIntent>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub admission_receipts: Vec<String>,
    /// The owned member of an anonymous or partitioned admission without an exact bind.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) unbound_admission_members: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) admission_sequence: u64,
    /// Which admission ticket each queued, attempted or settled input came in under.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(getter = "SnapshotV2::stored_binds")]
    pub(crate) admission_binds: Vec<AdmissionBind>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) routine_withdrawals: std::collections::BTreeMap<String, RoutineWithdrawal>,
    /// Terminal receipts owed for removed inputs that carried an origin, committed with the removal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) owed_drop_receipts: Vec<OwedDrop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unfinished_handoff: Option<ClaudeHandoffJournal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) effort_restart: Option<effort_restart::EffortRestart<PendingQueueItem>>,
    /// The front's retry wait and the last wait number issued.
    #[serde(default, skip_serializing_if = "retry_wait::Waits::is_unused")]
    #[serde(getter = "SnapshotV2::stored_retry")]
    pub(super) retry: retry_wait::Waits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<rotation::RotationIntent>,
}

pub(crate) const ROUTINE_DELIVERY_DEADLINE_FIELD: &str = "routine_delivery_deadline_ms";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RoutineWithdrawal {
    pub(crate) context_digest: String,
    pub(crate) unconfirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rejection: Option<String>,
}

/// A removed input's terminal receipt not yet in the database; acked once it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedDrop {
    pub message_id: u64,
    pub origins: Vec<String>,
    pub outcome: crate::db::turns::TerminalOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_reason: Option<String>,
    pub at_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct AdmissionBind {
    pub(crate) receipt: String,
    pub(crate) at: BindAt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) context: Option<AdmissionContext>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum BindAt {
    #[serde(rename = "queued")]
    Slot { index: usize, item: String },
    #[serde(skip)]
    Queued { item: String },
    /// A retained input that was never attempted.
    Opaque,
    Attempt {
        identity: QueueIdentity,
        attempt: AttemptIdentity,
    },
    /// Delivered; dropped with the terminal identities after the same window.
    Settled {
        attempt: String,
        source: Option<serde_json::Value>,
        settled_at_ms: u64,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct InputAttempt {
    pub(crate) identity: QueueIdentity,
    pub original: PendingQueueItem,
    pub phase: HeadPhase,
    pub attempt: Option<AttemptIdentity>,
    pub payload: Option<PreparedPayload>,
    pub confirmation_deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_source: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) payload_window: Option<PayloadWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) routine_delivery: Option<RoutineDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_target: Option<PaneEpoch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) preparation_hold: Option<serde_json::Value>,
    /// The attempt a legacy snapshot recorded, kept verbatim because it names no provider or target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) legacy_attempt: Option<HeadAttempt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadAttempt {
    pub nonce: String,
    pub transcript: String,
    pub session_id: String,
    pub file: (u64, u64),
    pub offset: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RoutineDelivery {
    AwaitingKey,
    Approved,
    Closed,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PayloadWindow {
    Bootstrap,
    Started { at_ms: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptIdentity {
    pub nonce: String,
    pub provider: String,
    pub target: TargetIdentity,
    pub source: AttemptSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetIdentity {
    pub host: String,
    pub owner: String,
    pub root: String,
    pub execution_nonce: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttemptSource {
    Existing {
        session_id: String,
        transcript: String,
        file: [u64; 2],
        offset: u64,
    },
    PreSource {
        expected_session_id: Option<String>,
        expected_transcript: Option<String>,
        binding_watermark: Option<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PreparedPayload {
    pub frame: String,
    pub digest: String,
    pub attribution: serde_json::Value,
    /// Queue items after the head original that this one frame carries, in arrival order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followers: Vec<PendingQueueItem>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RetainedInput {
    pub input: InputAttempt,
    pub(crate) reason: RetainedReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) disposition: Option<RetainedDisposition>,
    pub(crate) notice: NoticeIntent,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RetainedDisposition {
    OpaqueUnsent,
    KnownNotSent,
    NativeHeld,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RetainedReason {
    Unconfirmed,
    Rejected {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_failure: Option<StartFailureDetail>,
    },
}

/// One attempt of one queued unit, as the owner's callers and a refusal's record name it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptRef {
    pub identity: QueueIdentity,
    pub attempt: AttemptIdentity,
}

/// The durable proof left when an attempt rolls back before the first key.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct UnkeyedAttempt {
    pub(crate) key: AttemptRef,
}

/// What stays of an input the owner refused for good; nothing here can run again.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RefusedInput {
    pub(crate) input: RefusalKey,
    pub(crate) members: Vec<RefusedMember>,
    pub(crate) reason: String,
    pub(crate) notice: NoticeIntent,
    pub(crate) refused_at_ms: u64,
}

/// One original a refused unit carried: its sources and the digest of its canonical body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RefusedMember {
    pub(crate) identity: QueueIdentity,
    pub(crate) fingerprint: String,
}

impl RefusedInput {
    /// Whether any source of this refusal is `message`.
    pub(crate) fn names(&self, message: u64) -> bool {
        let named = |id: &QueueIdentity| {
            id.primary == message || id.sources.iter().any(|s| s.message_id == message)
        };
        self.members.iter().any(|member| named(&member.identity))
    }
}

pub const RESTART_KEYED_NOTICE: &str = "restart_keyed";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct NoticeIntent {
    pub(crate) kind: String,
    pub(crate) enqueued: bool,
}

impl NoticeIntent {
    const CLEARED: &'static str = "cleared";

    pub(crate) fn is_cleared(&self) -> bool {
        self.kind == Self::CLEARED
    }

    pub(crate) fn mark_cleared(&mut self) {
        self.enqueued = true;
        self.kind = Self::CLEARED.into();
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TerminalIdentity {
    pub(crate) identity: QueueIdentity,
    pub(crate) settled_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) native_attempt: Option<String>,
}

/// Caller provenance follows the ticket through reservation and settlement.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdmissionContext {
    #[serde(default)]
    pub(crate) original: Option<serde_json::Value>,
    #[serde(default)]
    pub(crate) execution: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartFailureKind {
    Opaque,
    ProviderUnsupported,
    EndpointNotLocal,
    ExecutorNotWired,
    HostedHerdrUnconfigured,
    ThreadSessionMissing,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StartFailureDetail {
    pub(crate) kind: StartFailureKind,
    pub(crate) failures: u8,
}

/// The one deadline the owner fixed when readiness first held this unstarted original.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessHold {
    pub(crate) identity: QueueIdentity,
    /// Digest of the original's canonical body: a changed input under the same identity is another.
    pub(crate) fingerprint: String,
    pub(crate) cause: String,
    pub started_at_ms: u64,
    pub due_at_ms: u64,
    /// The original's identity check owns this wait across queue adoption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_held_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_pane: Option<ColdPaneHold>,
    /// The first held unit in queue order, including the front. Legacy holds cover the front only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) members: Option<Vec<RefusedMember>>,
}

/// A proven-unsent first prompt can retry only on its original execution and known pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColdPaneHold {
    pub attempt: AttemptIdentity,
    pub epoch: Option<PaneEpoch>,
}

impl ReadinessHold {
    /// Whether the due passed, or the clock went back past the start and cannot be trusted.
    pub(crate) fn expired(&self, now: u64) -> bool {
        now >= self.due_at_ms || now < self.started_at_ms
    }
}

/// The delay notice of one original held before any key: the last stage it claimed, the request
/// still owed for it and the message its first stage posted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HoldNotice {
    pub(crate) identity: QueueIdentity,
    pub(crate) fingerprint: String,
    /// The episode start its first claim timed; a later grant of the same original keeps it, so
    /// every stage and retry stays one message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) started_at_ms: Option<u64>,
    /// Its episode ended while a request was open: the pin stays for that request, so its answer
    /// and retries keep one message, and settling it unpins the notice.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) episode_ended: bool,
    pub(crate) stage: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next_try_ms: Option<u64>,
    #[serde(default)]
    pub(crate) tries: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) message_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reply_to: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) delivered: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RefusalKey {
    pub(crate) identity: QueueIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) attempt: Option<AttemptIdentity>,
}

impl RefusalKey {
    pub(crate) fn matches(&self, key: &AttemptRef) -> bool {
        self.identity == key.identity && self.attempt.as_ref() == Some(&key.attempt)
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct FrontRetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<retry_wait::RetryWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) host_retries: Option<retry_wait::HostRetryBudget>,
}

impl SnapshotV2 {
    fn stored_retry(&self) -> retry_wait::Waits {
        retry_wait::Waits {
            seq: self.retry.seq,
            front: self.front_retry().cloned().unwrap_or_default(),
        }
    }

    pub(super) fn front_retry(&self) -> Option<&retry_wait::FrontRetry> {
        self.items.first()?.entry.retry.as_deref()
    }

    pub fn retry_wait(&self) -> Option<&retry_wait::RetryWait> {
        self.front_retry()?.wait.as_ref()
    }

    pub(super) fn push_item(&mut self, item: PendingQueueItem) {
        self.admission_binds
            .retain(|bind| !matches!(bind.at, BindAt::Slot { .. }));
        self.items.push(item);
    }

    pub(crate) fn binds(&self) -> impl Iterator<Item = &AdmissionBind> {
        self.items
            .iter()
            .flat_map(|item| &item.entry.binds)
            .chain(&self.admission_binds)
    }

    pub(crate) fn queued_binds(&self, at: usize) -> impl Iterator<Item = &AdmissionBind> {
        self.items
            .get(at)
            .into_iter()
            .flat_map(|item| &item.entry.binds)
    }

    pub(crate) fn stored_binds(&self) -> Vec<AdmissionBind> {
        let mut binds = Vec::new();
        for (index, entry) in self.items.iter().enumerate() {
            for mut bind in entry.entry.binds.iter().cloned() {
                if let BindAt::Queued { item } = bind.at {
                    bind.at = BindAt::Slot { index, item };
                }
                binds.push(bind);
            }
        }
        binds.extend(self.admission_binds.iter().cloned());
        binds
    }
}

impl Serialize for SnapshotV2 {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for SnapshotV2 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut snapshot = Self::deserialize(deserializer)?;
        for mut bind in std::mem::take(&mut snapshot.admission_binds) {
            if let BindAt::Slot { index, ref item } = bind.at
                && let Some(entry) = snapshot.items.get_mut(index)
            {
                bind.at = BindAt::Queued { item: item.clone() };
                entry.entry.binds.push(bind);
            } else {
                snapshot.admission_binds.push(bind);
            }
        }
        let retry = std::mem::take(&mut snapshot.retry.front);
        if (retry.wait.is_some() || retry.host_retries.is_some())
            && let Some(item) = snapshot.items.first_mut()
        {
            item.entry.retry = Some(Box::new(retry));
        }
        Ok(snapshot)
    }
}

mod queued_items {
    use super::*;

    #[derive(Serialize, Deserialize)]
    #[serde(bound(deserialize = "I: Deserialize<'de>, H: Deserialize<'de>"))]
    struct Records<I, H> {
        items: I,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        readiness_holds: Vec<H>,
    }

    pub(super) fn serialize<S: serde::Serializer>(
        items: &[PendingQueueItem],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Records {
            items,
            readiness_holds: items
                .iter()
                .filter_map(|item| item.entry.readiness.as_deref())
                .collect(),
        }
        .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<PendingQueueItem>, D::Error> {
        let Records {
            mut items,
            readiness_holds,
        } = Records::<Vec<PendingQueueItem>, ReadinessHold>::deserialize(deserializer)?;
        for hold in readiness_holds {
            if let Some(item) = items.iter_mut().find(|item| hold.matches_item(item)) {
                item.entry.readiness = Some(Box::new(hold));
            }
        }
        Ok(items)
    }
}
