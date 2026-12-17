use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub(super) struct PublicHealthResponse {
    #[serde(flatten)]
    pub(super) summary: PublicHealthSummary,
    pub(super) startup_status: String,
    pub(super) startup_degraded: bool,
    pub(super) startup_degraded_reasons: Vec<Value>,
    pub(super) latest_startup_doctor: Value,
}

#[derive(Serialize)]
pub(super) struct PublicHealthSummary {
    pub(super) ok: bool,
    pub(super) status: String,
    pub(super) version: String,
    pub(super) db: bool,
    pub(super) dashboard: bool,
    pub(super) server_up: bool,
    pub(super) fully_recovered: bool,
    pub(super) cluster_standby: bool,
    pub(super) runtime_profile: Option<String>,
    pub(super) modules: Value,
    pub(super) dashboard_required: Option<bool>,
    pub(super) degraded: bool,
    pub(super) degraded_reasons: Vec<Value>,
    pub(super) expired_relay_ledgers: Vec<String>,
    pub(super) idle_unobserved_relays: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) delivery_record_rollout: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) release_source: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) intake_routing: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) tui_output_gateway_channels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) e2e_cells: Option<PublicE2eCells>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) standby_expected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) role_expected_reasons: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) test_instance: Option<PublicTestInstance>,
}

#[derive(Serialize)]
pub(super) struct PublicE2eCells {
    pub(super) alarm_count: usize,
    pub(super) alarm_kinds: BTreeMap<String, usize>,
    pub(super) gateway_only_channel_count: usize,
}

#[derive(Serialize)]
pub(super) struct PublicTestInstance {
    pub(super) schema: u32,
    pub(super) instance_id: String,
    pub(super) head: String,
    pub(super) pid: u64,
    pub(super) binary_sha256: String,
    pub(super) nonce: String,
    pub(super) port: u64,
    pub(super) identities: Vec<PublicTestIdentity>,
    pub(super) live_ready: bool,
}

#[derive(Serialize)]
pub(super) struct PublicTestIdentity {
    pub(super) name: String,
    pub(super) application_id: String,
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) size: u64,
    pub(super) mtime_ns: u64,
    pub(super) ctime_ns: u64,
}
