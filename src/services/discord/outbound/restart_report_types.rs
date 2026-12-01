use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::services::provider::ProviderKind;

#[derive(Debug, Clone)]
pub(crate) struct RestartReportContext {
    pub provider: ProviderKind,
    pub channel_id: u64,
    pub current_msg_id: Option<u64>,
    pub channel_name: Option<String>,
}
impl RestartReportContext {
    pub(crate) fn from_bridge(
        provider: ProviderKind,
        channel_id: u64,
        current_msg_id: Option<u64>,
        channel_name: Option<String>,
    ) -> Self {
        Self {
            provider,
            channel_id,
            current_msg_id,
            channel_name,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct RestartAttempt(pub(in crate::services::discord) String);
impl RestartAttempt {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RestartFailure {
    Cancelled,
    RolledBack,
    Unverified,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub(crate) enum RestartReportState {
    Awaiting,
    Succeeded,
    Failed(RestartFailure),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RestartCompletionReport {
    pub version: u32,
    pub provider: String,
    pub channel_id: u64,
    pub attempt: RestartAttempt,
    #[serde(default)]
    pub predecessor: Option<RestartAttempt>,
    pub state: RestartReportState,
    pub created_at: String,
    #[serde(default)]
    pub current_msg_id: Option<u64>,
    #[serde(default)]
    pub channel_name: Option<String>,
    #[serde(default)]
    pub user_msg_id: Option<u64>,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub doctor_summary: Option<serde_json::Value>,
    #[serde(default)]
    pub(in crate::services::discord) delivery_failure_count: u32,
    #[serde(default)]
    pub(in crate::services::discord) first_delivery_failure_at: Option<NaiveDateTime>,
    #[serde(default)]
    pub(in crate::services::discord) next_delivery_at: Option<NaiveDateTime>,
}
