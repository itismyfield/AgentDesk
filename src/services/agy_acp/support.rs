// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityAcpSupport.ts

//! Version and capability gates for `agy acp`. Auth and usage stay with AgentDesk's own `agy`
//! login and usage tracking; modes, models and attachments go with the adapter port.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::protocol::{ErrorClass, classify_error, names_session};

pub type Version = [u64; 3];

/// 1.5.0 steers a running turn with the next prompt; the 1.4 harness queues it.
pub const PROMPT_STEERING_RELEASE: Version = [1, 5, 0];
/// 1.5.23 answers an unknown `sessionId` with -32002 instead of -32602.
pub const RESOURCE_NOT_FOUND_RELEASE: Version = [1, 5, 23];

/// Accepts `1.5.0`, `v1.5.0` and `agy_acp_server_1.5.0`, with any suffix after the patch.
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

fn at_least(version: Option<&str>, release: Version) -> bool {
    parse_version(version).is_some_and(|parsed| parsed >= release)
}

pub fn steers_with_prompt(version: Option<&str>) -> bool {
    at_least(version, PROMPT_STEERING_RELEASE)
}

/// Whether a failed session request means the session is gone and the input was not delivered.
/// -32602 counts only from an agy that reported a version before 1.5.23.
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

/// `initialize` advertised `sessionCapabilities.resume`.
pub fn advertises_resume(initialize_result: &Value) -> bool {
    initialize_result
        .pointer("/agentCapabilities/sessionCapabilities/resume")
        .is_some_and(|resume| !resume.is_null())
}
