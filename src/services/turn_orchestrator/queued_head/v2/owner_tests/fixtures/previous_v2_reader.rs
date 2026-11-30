//! Durable V2 data; production admission remains closed.
use super::{HeadPhase, PendingQueueItem, QueueIdentity};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct SnapshotV2 {
    pub version: u32,
    pub items: Vec<PendingQueueItem>,
    pub head_injection: Option<InputAttempt>,
    pub retained_inputs: Vec<RetainedInput>,
    pub terminal_identities: Vec<TerminalIdentity>,
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct InputAttempt {
    pub identity: QueueIdentity,
    pub original: PendingQueueItem,
    pub phase: HeadPhase,
    pub attempt: Option<AttemptIdentity>,
    pub payload: Option<PreparedPayload>,
    pub confirmation_deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_source: Option<serde_json::Value>,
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
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RetainedInput {
    pub input: InputAttempt,
    pub reason: RetainedReason,
    pub notice: NoticeIntent,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RetainedReason {
    Unconfirmed,
    Rejected { reason: String },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct NoticeIntent {
    pub kind: String,
    pub enqueued: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TerminalIdentity {
    pub identity: QueueIdentity,
    pub settled_at_ms: u64,
}
