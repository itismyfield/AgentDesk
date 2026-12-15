use crate::services::cluster::session_routing::SessionOwnerResponse;
use adk_runtime::services::agent_identity::AgentIdentityResponse;
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct AgentListResponse {
    pub(super) agents: Vec<AgentListItem>,
}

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
    pub(super) alias: (),
    pub(super) role_id: Option<String>,
    pub(super) personality: (),
    pub(super) current_task_id: Option<String>,
    pub(super) current_thread_channel_id: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct SessionListResponse {
    pub(super) sessions: Vec<SessionListItem>,
}

#[derive(Serialize)]
pub(super) struct SessionListItem {
    pub(super) id: i64,
    pub(super) session_key: Option<String>,
    pub(super) instance_id: Option<String>,
    pub(super) agent_id: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) status: Option<String>,
    pub(super) active_dispatch_id: Option<String>,
    pub(super) model: Option<String>,
    pub(super) tokens: i64,
    pub(super) cwd: Option<String>,
    pub(super) last_heartbeat: Option<String>,
    pub(super) owner: SessionOwnerResponse,
    #[serde(flatten)]
    pub(super) restart: Option<SessionRestartGate>,
}

#[derive(Serialize)]
pub(super) struct SessionRestartGate {
    pub(super) channel_id: Option<String>,
    pub(super) restart_gate_local_tmux: bool,
}
