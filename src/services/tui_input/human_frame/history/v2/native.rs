use super::*;
pub use crate::domain::human_input::native_source::{Episode, Ticket};
#[cfg(unix)]
#[path = "native_barrier.rs"]
pub(crate) mod barrier;
#[cfg(unix)]
#[path = "native_proof.rs"]
pub mod proof;
#[path = "native_validation.rs"]
mod validation;

#[cfg(unix)]
#[derive(Clone, serde::Serialize)]
pub struct EvidenceRegistration {
    pub namespace: String,
    pub ticket: Ticket,
    pub frame_hash: String,
    #[serde(skip)]
    pub devices: Vec<u64>,
    #[serde(skip)]
    pub exact_frame_hash: String,
    pub receipts: Vec<String>,
    #[serde(skip)]
    pub candidate: bool,
    #[serde(skip)]
    pub absorbed_membership: Option<(u64, u64)>,
    #[serde(skip)]
    pub not_sent: bool,
    #[serde(skip)]
    pub barrier: Option<barrier::Barrier>,
}

pub(in super::super) fn same_file_at_path(a: [u64; 2], b: [u64; 2]) -> bool {
    use crate::services::tui_o::shadow::capture::FileMatch;
    FileMatch::between(a.into(), b.into()) != FileMatch::Other
}

#[cfg(unix)]
pub(crate) fn same_registered_file(a: [u64; 2], b: [u64; 2], devices: &[u64]) -> bool {
    same_file_at_path(a, b)
        && (a[0] == b[0] || (devices.contains(&a[0]) && devices.contains(&b[0])))
}

#[cfg(unix)]
#[path = "native_fingerprint.rs"]
mod fingerprint;
#[cfg(unix)]
pub use fingerprint::*;

#[cfg(unix)]
pub fn frame_hashes(text: &str) -> Vec<String> {
    super::super::receipt_hashes(text, str::trim)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Intent {
    Primary(Episode),
    Follower,
}

impl Intent {
    pub fn attribution(&self, sources: &[String]) -> serde_json::Value {
        serde_json::json!({"sources": sources, "native_intent": self})
    }

    pub fn episode(&self, primary: u64) -> Result<Option<Episode>, String> {
        match self {
            Self::Primary(episode)
                if episode.user_message_id != primary
                    || primary == 0
                    || episode.turn_nonce.is_empty()
                    || episode.generation == 0 =>
            {
                Err("native primary intent mismatch".into())
            }
            Self::Primary(episode) => Ok(Some(episode.clone())),
            Self::Follower => Ok(None),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Executed,
    WithdrawnNotExecuted,
    TransferredUnverified,
    Cancelled,
    OperatorReleased,
    Failed,
}

impl Disposition {
    pub fn ran(&self) -> bool {
        matches!(self, Self::Executed | Self::Failed)
    }
}
