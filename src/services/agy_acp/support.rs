// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityAcpSupport.ts

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::protocol::{ErrorClass, classify_error, names_session};

pub type Version = [u64; 3];

pub const RESOURCE_NOT_FOUND_RELEASE: Version = [1, 5, 23];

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

pub fn session_missing(method: &str, code: i64, agent_version: Option<&str>) -> bool {
    match classify_error(method, code) {
        ErrorClass::SessionNotFound => true,
        ErrorClass::InvalidParams => {
            names_session(method)
                && parse_version(agent_version).is_some_and(|v| v < RESOURCE_NOT_FOUND_RELEASE)
        }
        _ => false,
    }
}

pub fn advertises_resume(initialize_result: &Value) -> bool {
    initialize_result
        .pointer("/agentCapabilities/sessionCapabilities/resume")
        .is_some_and(|resume| !resume.is_null())
}
