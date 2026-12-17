use serde::Serialize;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct AgentIdentityResponse {
    pub(super) agent_id: String,
    pub(super) provider: String,
    pub(super) model: Option<String>,
    pub(super) model_short: String,
    pub(super) auth_profile: String,
    pub(super) label: String,
    pub(super) short: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct SessionOwnerResponse {
    pub(super) instance_id: Option<String>,
    pub(super) scope: String,
    pub is_local: bool,
    pub(super) node_status: Option<String>,
    pub(super) api_base_url: Option<String>,
    pub(super) routable: bool,
    pub(super) reason: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct AgentListResponse {
    pub agents: Vec<AgentListItem>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct AgentListItem {
    pub id: String,
    pub name: String,
    pub name_ko: Option<String>,
    pub provider: Option<String>,
    pub cli_provider: Option<String>,
    pub identity: AgentIdentityResponse,
    pub avatar_emoji: Option<String>,
    pub discord_channel_id: Option<String>,
    pub discord_channel_alt: Option<String>,
    pub discord_channel_cc: Option<String>,
    pub discord_channel_cdx: Option<String>,
    pub discord_channel_id_codex: Option<String>,
    pub status: Option<String>,
    pub visual_status: String,
    pub visual_status_emoji: String,
    pub visual_status_code: String,
    pub stats_tasks_done: i64,
    pub stats_tokens: i64,
    pub sprite_number: Option<i64>,
    pub created_at: Option<String>,
    pub alias: (),
    pub role_id: Option<String>,
    pub personality: (),
    pub current_task_id: Option<String>,
    pub current_thread_channel_id: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct AgentDetailResponse {
    pub agent: AgentDetail,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct AgentUpdateResponse {
    pub agent: AgentDetail,
    pub prompt: Option<serde_json::Value>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct DashboardOkResponse {
    pub ok: bool,
}

impl DashboardOkResponse {
    pub const OK: Self = Self { ok: true };
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct AgentDetail {
    #[serde(flatten)]
    pub item: AgentListItem,
    pub prompt_path: Option<String>,
    pub prompt_content: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct SessionListResponse {
    #[serde(serialize_with = "serialize_session_items")]
    pub sessions: Vec<SessionListItem>,
}

fn serialize_session_items<S: serde::Serializer>(
    sessions: &[SessionListItem],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde_json::to_value(sessions)
        .map_err(<S::Error as serde::ser::Error>::custom)?
        .serialize(serializer)
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct SessionListItem {
    pub id: i64,
    pub session_key: Option<String>,
    pub instance_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub status: Option<String>,
    pub active_dispatch_id: Option<String>,
    pub model: Option<String>,
    pub tokens: i64,
    pub cwd: Option<String>,
    pub last_heartbeat: Option<String>,
    pub owner: SessionOwnerResponse,
    #[serde(flatten)]
    pub restart: SessionRestartGate,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Default, Serialize)]
pub struct SessionRestartGate {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub channel_id: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub restart_gate_local_tmux: Option<bool>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DispatchedSessionListResponse {
    pub sessions: Vec<DashboardDispatchedSession>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DashboardDispatchedSession {
    pub active_dispatch_id: Option<String>,
    pub agent_id: Option<String>,
    pub avatar_emoji: String,
    pub connected_at: Option<i64>,
    pub cwd: Option<String>,
    pub delivery_state: String,
    pub dispatch_created_at: Option<String>,
    pub dispatch_row_status: Option<String>,
    pub dispatch_sent_at: Option<String>,
    pub dispatch_thread_id: Option<String>,
    pub dispatch_type: Option<String>,
    pub id: String,
    pub instance_id: Option<String>,
    pub last_heartbeat: Option<String>,
    pub last_seen_at: Option<String>,
    pub linked_agent_id: Option<String>,
    pub model: Option<String>,
    pub name: Option<String>,
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<SessionOwnerResponse>,
    pub provider: Option<String>,
    pub recovery_identifiers: DashboardRecoveryIdentifiers,
    pub resolved_thread_channel_id: Option<String>,
    pub session_info: Option<String>,
    pub session_info_raw: Option<String>,
    pub session_key: Option<String>,
    pub sprite_number: Option<i64>,
    pub status: String,
    pub thread_channel_id: Option<String>,
    pub tmux_session: Option<String>,
    pub tokens: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DashboardRecoveryIdentifiers {
    pub active_dispatch_id: Option<String>,
    pub session_key: Option<String>,
    pub thread_channel_id: Option<String>,
    pub tmux_session: Option<String>,
}
