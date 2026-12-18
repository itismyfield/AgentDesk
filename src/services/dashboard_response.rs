#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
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

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct SessionOwnerResponse {
    pub(super) api_base_url: Option<String>,
    pub(super) instance_id: Option<String>,
    pub is_local: bool,
    pub(super) node_status: Option<String>,
    pub(super) reason: Option<String>,
    pub(super) routable: bool,
    pub(super) scope: String,
}
