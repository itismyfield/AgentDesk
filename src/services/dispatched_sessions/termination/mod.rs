pub(super) mod session;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct ForceKillResponse {
    pub(super) ok: bool,
    pub(super) tmux_killed: bool,
    pub(super) inflight_cleared: bool,
    pub(super) lifecycle_path: &'static str,
    pub(super) queued_remaining: Option<usize>,
    pub(super) queue_preserved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    pub(super) termination: Option<ForceKillTermination>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct ForceKillTermination {
    pub(super) result: &'static str,
    pub(super) detail: String,
}
