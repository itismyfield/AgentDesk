use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
pub struct RotationIntent {
    pub op_id: Uuid,
    pub native_session_id: Uuid,
    pub session_row_id: i64,
    pub requested_at: DateTime<Utc>,
    pub ticket: Ticket,
    pub submission: Option<StoredHandoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_attempt: Option<RequestAttempt>,
    /// Absent until the barrier commit; a snapshot without it loads and saves unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barrier: Option<Barrier>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RequestAttempt {
    MayHaveSent { authority: RequestAuthority },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct RequestAuthority {
    pub old: Execution,
    pub session_row_id: i64,
    pub selector_revision: u64,
    pub control_revision: u64,
}

/// What recovery restores for one op. The send permit, gate and wake are never stored here.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Barrier {
    /// The Old execution's nonce; its UUID is the intent's `native_session_id`.
    pub old_nonce: String,
    pub new: Execution,
    pub effects: Effects,
    pub control: Control,
    /// Whether the fence for this op still blocks input.
    pub fenced: bool,
    /// Whether the rotation wake owes a run.
    pub due: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Execution {
    pub session_id: Uuid,
    pub nonce: String,
}

/// One ID per effect, fixed before the effect is armed, so a reply or a late result names it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Effects {
    pub exit: EffectId,
    pub launch: EffectId,
    pub seed: EffectId,
    pub publish: EffectId,
    pub cleanup: EffectId,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct EffectId(pub Uuid);

/// The control revision the op last saw and whether a control cancelled it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Control {
    pub revision: u64,
    pub cancelled: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Ticket {
    pub digest: String,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StoredHandoff {
    pub(crate) receipt: Receipt,
    pub(crate) body: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub(crate) op_id: Uuid,
    pub(crate) digest: String,
    pub(crate) stored_at: DateTime<Utc>,
}
