use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionCleanup {
    pub job_id: String,
    pub operator: String,
    pub at: DateTime<Utc>,
    pub reason: String,
    pub cutoff: u64,
    pub hop_seq: u64,
    pub verified: VerifiedEnd,
    pub ended: ExecutionEnd,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionEvidenceV1>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedEnd {
    pub offset: u64,
    pub prefix_hash: String,
    pub fingerprint: Fingerprint,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionEnd {
    pub host: String,
    pub pane: String,
    pub first_seq: u64,
    pub last_seq: u64,
    pub basis: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetentionBasisV1 {
    SamePane,
    LocalHistorical { context_digest: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionClaimV1 {
    pub version: u8,
    pub provider: ShadowProvider,
    pub channel: u64,
    pub old: SourceId,
    pub hop_seq: u64,
    pub binding_seq: u64,
    pub binder_seq: u64,
    pub binder_nonce: String,
    pub successor: SourceId,
    pub observation: String,
    pub end: ExecutionEnd,
    pub basis: RetentionBasisV1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionEvidenceV1 {
    pub claim: RetentionClaimV1,
    pub min_age_secs: u64,
    pub last_dialogue: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,
    pub scope: String,
}
