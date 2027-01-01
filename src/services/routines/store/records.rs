use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde_json::Value;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct RoutineRecord {
    pub description: Option<String>,
    pub is_test: bool,
    pub id: String,
    pub agent_id: Option<String>,
    pub fallback_agent_id: Option<String>,
    pub max_retries: i32,
    pub script_ref: Option<String>,
    pub name: String,
    pub status: String,
    pub execution_strategy: String,
    pub schedule: Option<String>,
    pub user_stopped_until: Option<DateTime<Utc>>,
    pub next_due_at: Option<DateTime<Utc>>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_result: Option<String>,
    pub checkpoint: Option<Value>,
    pub discord_thread_id: Option<String>,
    #[serde(skip)]
    pub resume_channel_id: Option<String>,
    #[serde(skip)]
    pub requester_thread_id: Option<String>,
    #[serde(skip)]
    pub execution_mode: Option<String>,
    pub source_message_url: Option<String>,
    pub timeout_secs: Option<i32>,
    pub in_flight_run_id: Option<String>,
    pub pause_reason: Option<String>,
    pub post_prompt: bool,
    pub wake_on_check: bool,
    pub one_shot: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct RoutineRunSummary {
    pub id: String,
    pub routine_id: String,
    pub status: String,
    pub action: Option<String>,
    pub started_at: DateTime<Utc>,
    pub result_json: Option<Value>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct RoutineRunRecord {
    pub id: String,
    pub routine_id: String,
    pub status: String,
    pub action: Option<String>,
    pub turn_id: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub retry_count: i32,
    pub next_retry_at: Option<DateTime<Utc>>,
    pub attempts: Value,
    pub result_json: Option<Value>,
    pub error: Option<String>,
    pub discord_log_status: Option<String>,
    pub discord_log_error: Option<String>,
    pub discord_message_id: Option<String>,
    pub discord_log_sections: Value,
    pub run_spec: Option<Value>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[sqlx(default)]
    pub failure_incident: Option<String>,
    #[sqlx(default)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routine_wait: Option<Value>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct RoutineRunSearchRecord {
    pub id: String,
    pub routine_id: String,
    pub agent_id: Option<String>,
    pub script_ref: Option<String>,
    pub name: String,
    pub status: String,
    pub action: Option<String>,
    pub result_json: Option<Value>,
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Serialize, sqlx::FromRow)]
pub struct RoutineRunDayCounts {
    pub date: NaiveDate,
    pub total: i64,
    pub succeeded: i64,
    pub failed: i64,
    pub interrupted: i64,
    pub paused: i64,
}

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct RoutineRequester {
    pub user_id: Option<String>,
    pub agent_id: Option<String>,
    pub channel_id: Option<String>,
    #[sqlx(skip)]
    pub registered_channel: Option<u64>,
    #[sqlx(skip)]
    pub is_owner: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("origin_id belongs to another routine")]
pub struct OriginTaken;

#[derive(Debug, Clone, Default)]
pub struct RoutineLifecycle {
    pub requester: RoutineRequester,
    pub check_state: Option<Value>,
    pub wake_on_check: bool,
    pub one_shot: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub origin_id: Option<String>,
}

#[derive(PartialEq, Eq)]
pub(in crate::services::routines) enum CloseOutcome {
    Closed,
    Expired,
    Unchanged,
}
