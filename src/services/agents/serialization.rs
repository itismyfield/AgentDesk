use adk_runtime::services::analytics::routing_audit::RoutingDecisionTrace;
use adk_runtime::services::transcript_view::{TranscriptChannelSummary, TranscriptView};
use serde::Serialize;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentSkillView {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub source_path: Option<String>,
    pub trigger_patterns: Option<String>,
    pub updated_at: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(test, derive(Default))]
#[derive(Debug, Serialize)]
pub struct DispatchedSessionView {
    pub id: i64,
    pub session_key: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub status: String,
    pub active_dispatch_id: Option<String>,
    pub model: Option<String>,
    pub tokens: i64,
    pub cwd: Option<String>,
    pub last_heartbeat: Option<String>,
    pub thread_channel_id: Option<String>,
    pub channel_id: Option<String>,
    pub thread_id: Option<String>,
    pub guild_id: Option<String>,
    pub channel_web_url: Option<String>,
    pub channel_deeplink_url: Option<String>,
    pub deeplink_url: Option<String>,
    pub thread_deeplink_url: Option<String>,
    pub kanban_card_id: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentSkillsResponse {
    pub skills: Vec<AgentSkillView>,
    #[serde(rename = "sharedSkills")]
    pub shared_skills: Vec<AgentSkillView>,
    #[serde(rename = "totalCount")]
    pub total_count: usize,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentDispatchedSessionsResponse {
    pub sessions: Vec<DispatchedSessionView>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentTimelineDetail {
    pub dispatch_id: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Default, Serialize, sqlx::FromRow)]
pub struct AgentTimelineEvent {
    pub id: String,
    pub source: String,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub event_type: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub timestamp: Option<i64>,
    pub duration_ms: Option<i64>,
    #[serde(skip)]
    pub(super) dispatch_id: Option<String>,
    #[serde(skip)]
    pub(super) route_detail: Option<serde_json::Value>,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<AgentTimelineDetail>,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_trace: Option<RoutingDecisionTrace>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentTimelineResponse {
    pub events: Vec<AgentTimelineEvent>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentTranscriptsResponse {
    pub agent_id: String,
    pub transcripts: Vec<TranscriptView>,
    pub next_before: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<TranscriptChannelSummary>>,
}
