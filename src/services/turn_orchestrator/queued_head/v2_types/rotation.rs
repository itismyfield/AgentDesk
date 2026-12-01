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
