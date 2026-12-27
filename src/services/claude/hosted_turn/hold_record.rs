use super::hold_path;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SendOutcome {
    InFlight,
    EnterRefused,
    CancelledBeforeEnter,
    PasteSendFailed,
    EnterSendFailed,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnsentProof {
    None,
    SendOutcome,
    ExactTextSeen,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CleanupPhase {
    None,
    Clearing,
    Cleared,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HoldRecord {
    pub(crate) schema: u8,
    pub recorded_at: String,
    pub(crate) provider: String,
    pub(crate) logical_key: String,
    pub execution_nonce: String,
    pub hold_id: String,
    pub(crate) frame_sha256: String,
    pub(crate) transcript: String,
    pub(crate) file: Option<(u64, u64)>,
    pub(crate) offset_before: u64,
    pub(crate) started_at: String,
    pub send_outcome: SendOutcome,
    pub outcome_at: Option<String>,
    pub unsent_proof: UnsentProof,
    pub(crate) cleanup_phase: CleanupPhase,
    pub(crate) cleanup_at: Option<String>,
    pub(crate) reservation: Option<u64>,
    pub(crate) unclear_passes: u32,
    pub(crate) notice_intent_at: Option<String>,
    pub(crate) notice_enqueued_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Held {
    V1 {
        hold_id: String,
        recorded_at: String,
    },
    V2(Box<HoldRecord>),
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn read(nonce: &str) -> Result<Option<Held>, String> {
    let text = match std::fs::read(hold_path(nonce)?) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("hosted turn: input hold unreadable: {error}")),
    };
    match serde_json::from_slice::<HoldRecord>(&text) {
        Ok(record) if record.schema == 2 && record.execution_nonce == nonce => {
            Ok(Some(Held::V2(Box::new(record))))
        }
        Ok(_) => Err("hosted turn: input hold names another execution".into()),
        Err(_) if text.first() == Some(&b'{') => Err("hosted turn: input hold malformed".into()),
        Err(_) => Ok(Some(Held::V1 {
            hold_id: sha256_hex(&[nonce.as_bytes(), b"\0", &text].concat()),
            recorded_at: std::str::from_utf8(&text)
                .ok()
                .map(str::trim)
                .filter(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())
                .unwrap_or_default()
                .to_owned(),
        })),
    }
}

pub fn summary(nonce: &str) -> Option<serde_json::Value> {
    let Ok(Some(Held::V2(record))) = read(nonce) else {
        return None;
    };
    Some(serde_json::json!({
        "send_outcome": record.send_outcome, "unsent_proof": record.unsent_proof,
        "cleanup_phase": record.cleanup_phase, "unclear_passes": record.unclear_passes,
        "notice_intent_at": record.notice_intent_at,
        "notice_enqueued_at": record.notice_enqueued_at,
    }))
}
