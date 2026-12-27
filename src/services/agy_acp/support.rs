// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityAcpSupport.ts

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

pub type Version = [u64; 3];

pub fn parse_version(version: Option<&str>) -> Option<Version> {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:v|agy_acp_server_)?(\d+)\.(\d+)\.(\d+)").unwrap());
    let caps = VERSION.captures(version?.trim())?;
    Some([
        caps[1].parse().ok()?,
        caps[2].parse().ok()?,
        caps[3].parse().ok()?,
    ])
}

pub fn advertises_resume(initialize_result: &Value) -> bool {
    initialize_result
        .pointer("/agentCapabilities/sessionCapabilities/resume")
        .is_some_and(|resume| !resume.is_null())
}
