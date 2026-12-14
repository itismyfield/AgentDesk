use serde::{Deserialize, Serialize};

use super::AttemptId;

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRelease {
    pub serial: u64,
    pub from: SourceBinding,
    pub to: SourceBinding,
    pub to_attempt: AttemptId,
    pub through: u64,
    pub digest: String,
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
