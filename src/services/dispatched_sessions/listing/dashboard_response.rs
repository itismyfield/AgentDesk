use crate::services::cluster::session_routing::SessionOwnerResponse;
use serde::Serialize;

#[derive(Serialize)]
pub struct DispatchedSessionListResponse {
    pub(crate) sessions: Vec<DashboardDispatchedSession>,
}

#[derive(Serialize)]
pub(crate) struct DashboardDispatchedSession {
    pub(crate) active_dispatch_id: Option<String>,
    pub(crate) agent_id: Option<String>,
    pub(crate) avatar_emoji: String,
    pub(crate) connected_at: Option<i64>,
    pub(crate) cwd: Option<String>,
    pub(crate) delivery_state: String,
    pub(crate) dispatch_created_at: Option<String>,
    pub(crate) dispatch_row_status: Option<String>,
    pub(crate) dispatch_sent_at: Option<String>,
    pub(crate) dispatch_thread_id: Option<String>,
    pub(crate) dispatch_type: Option<String>,
    pub(crate) id: String,
    pub(crate) instance_id: Option<String>,
    pub(crate) last_heartbeat: Option<String>,
    pub(crate) last_seen_at: Option<String>,
    pub(crate) linked_agent_id: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) owner: Option<SessionOwnerResponse>,
    pub(crate) provider: Option<String>,
    pub(crate) recovery_identifiers: DashboardRecoveryIdentifiers,
    pub(crate) resolved_thread_channel_id: Option<String>,
    pub(crate) session_info: Option<String>,
    pub(crate) session_info_raw: Option<String>,
    pub(crate) session_key: Option<String>,
    pub(crate) sprite_number: Option<i64>,
    pub(crate) status: String,
    pub(crate) thread_channel_id: Option<String>,
    pub(crate) tmux_session: Option<String>,
    pub(crate) tokens: i64,
}

#[derive(Serialize)]
pub(crate) struct DashboardRecoveryIdentifiers {
    pub(crate) active_dispatch_id: Option<String>,
    pub(crate) session_key: Option<String>,
    pub(crate) thread_channel_id: Option<String>,
    pub(crate) tmux_session: Option<String>,
}
