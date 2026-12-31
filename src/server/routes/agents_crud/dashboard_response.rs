use adk_runtime::services::dashboard_response::{AgentIdentityResponse, SessionOwnerResponse};
use serde::Serialize;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct AgentListResponse {
    pub(super) agents: Vec<AgentListItem>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(super) struct AgentListItem {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) name_ko: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) cli_provider: Option<String>,
    pub(super) identity: AgentIdentityResponse,
    pub(super) avatar_emoji: Option<String>,
    pub(super) discord_channel_id: Option<String>,
    pub(super) discord_channel_alt: Option<String>,
    pub(super) discord_channel_cc: Option<String>,
    pub(super) discord_channel_cdx: Option<String>,
    pub(super) discord_channel_id_codex: Option<String>,
    pub(super) status: Option<String>,
    pub(super) visual_status: String,
    pub(super) visual_status_emoji: String,
    pub(super) visual_status_code: String,
    pub(super) stats_tasks_done: i64,
    pub(super) stats_tokens: i64,
    pub(super) sprite_number: Option<i64>,
    pub(super) created_at: Option<String>,
    pub(super) role_id: Option<String>,
    pub(super) personality: (),
    pub(super) current_task_id: Option<String>,
    pub(super) current_thread_channel_id: Option<String>,
    pub(super) peer_keywords: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub(super) last_talk: Option<Option<LastTalk>>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(super) struct LastTalk {
    pub(super) role: String,
    pub(super) text: String,
    pub(super) channel_id: String,
    pub(super) created_at: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct SessionListResponse {
    pub(super) sessions: Vec<SessionListItem>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct SessionListItem {
    pub(super) agent_id: Option<String>,
    pub(super) channel_id: Option<String>,
    pub(super) cwd: Option<String>,
    pub(super) id: i64,
    pub(super) instance_id: Option<String>,
    pub(super) last_heartbeat: Option<String>,
    pub(super) model: Option<String>,
    pub(super) owner: SessionOwnerResponse,
    pub(super) provider: Option<String>,
    pub(super) session_key: Option<String>,
    pub(super) status: Option<String>,
    pub(super) tokens: i64,
}
