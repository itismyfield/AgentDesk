pub const TURN_ACTIVE: &str = "turn_active";
pub const AWAITING_BG: &str = "awaiting_bg";
pub const AWAITING_USER: &str = "awaiting_user";
pub const IDLE: &str = "idle";
pub const DISCONNECTED: &str = "disconnected";
pub const ABORTED: &str = "aborted";

pub const LEGACY_WORKING: &str = "working";

pub fn normalize_session_status(raw_status: Option<&str>, active_children: i32) -> &'static str {
    match raw_status
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        TURN_ACTIVE => TURN_ACTIVE,
        AWAITING_BG => AWAITING_BG,
        AWAITING_USER => AWAITING_USER,
        DISCONNECTED => DISCONNECTED,
        ABORTED => ABORTED,
        _ if active_children > 0 => AWAITING_BG,
        LEGACY_WORKING => TURN_ACTIVE,
        _ => IDLE,
    }
}

pub fn normalize_incoming_session_status(raw_status: Option<&str>) -> &'static str {
    normalize_session_status(raw_status, 0)
}

pub fn is_active_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        TURN_ACTIVE | LEGACY_WORKING
    )
}

pub fn is_bg_wait_status(status: &str) -> bool {
    status.trim().eq_ignore_ascii_case(AWAITING_BG)
}

pub fn is_user_wait_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        AWAITING_USER | IDLE
    )
}

pub fn is_terminal_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        DISCONNECTED | ABORTED
    )
}

pub fn presence_status(raw: Option<&str>, busy: Option<bool>) -> Option<&'static str> {
    match (busy, raw.unwrap_or(IDLE)) {
        (Some(true), status) if !is_terminal_status(status) => Some(TURN_ACTIVE),
        (Some(false), status) if is_active_status(status) => Some(IDLE),
        _ => None,
    }
}
