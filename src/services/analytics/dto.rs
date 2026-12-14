use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Default, Serialize)]
pub struct AuditLogsResponse {
    pub logs: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_counts: Option<Vec<AuditLogDailyCount>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AuditLogDailyCount {
    pub date: chrono::NaiveDate,
    pub count: i64,
}

#[derive(Debug, Serialize)]
pub struct RateLimitsResponse {
    pub providers: Vec<Value>,
    pub tracker_accounts: Vec<Value>,
}

#[derive(Debug, Clone, Copy)]
pub struct AuditLogsParams<'a> {
    pub limit: i64,
    pub entity_type: Option<&'a str>,
    pub entity_id: Option<&'a str>,
    pub agent_id: Option<&'a str>,
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    pub actor: Option<&'a str>,
}
