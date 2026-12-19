use adk_runtime::services::dashboard_response::SessionOwnerResponse;
use serde::Serialize;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DispatchedSessionListResponse {
    pub(super) sessions: Vec<DashboardDispatchedSession>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub(super) struct DashboardDispatchedSession {
    pub(super) active_dispatch_id: Option<String>,
    pub(super) agent_id: Option<String>,
    pub(super) avatar_emoji: String,
    pub(super) connected_at: Option<i64>,
    pub(super) cwd: Option<String>,
    pub(super) delivery_state: String,
    pub(super) dispatch_created_at: Option<String>,
    pub(super) dispatch_row_status: Option<String>,
    pub(super) dispatch_sent_at: Option<String>,
    pub(super) dispatch_thread_id: Option<String>,
    pub(super) dispatch_type: Option<String>,
    pub(super) id: String,
    pub(super) instance_id: Option<String>,
    pub(super) last_heartbeat: Option<String>,
    pub(super) last_seen_at: Option<String>,
    pub(super) linked_agent_id: Option<String>,
    pub(super) model: Option<String>,
    pub(super) name: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) owner: Option<SessionOwnerResponse>,
    pub(super) provider: Option<String>,
    pub(super) recovery_identifiers: DashboardRecoveryIdentifiers,
    pub(super) resolved_thread_channel_id: Option<String>,
    pub(super) session_info: Option<String>,
    pub(super) session_info_raw: Option<String>,
    pub(super) session_key: Option<String>,
    pub(super) sprite_number: Option<i64>,
    pub(super) status: String,
    pub(super) thread_channel_id: Option<String>,
    pub(super) tmux_session: Option<String>,
    pub(super) tokens: i64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub(super) struct DashboardRecoveryIdentifiers {
    pub(super) active_dispatch_id: Option<String>,
    pub(super) session_key: Option<String>,
    pub(super) thread_channel_id: Option<String>,
    pub(super) tmux_session: Option<String>,
}
