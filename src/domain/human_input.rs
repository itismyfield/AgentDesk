pub mod native_source;

#[derive(Debug)]
pub struct UserStopped(pub chrono::DateTime<chrono::Utc>);

impl std::fmt::Display for UserStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "사용자가 멈춘 일입니다. {}까지 쉬어요. 지금 다시 시작하려면 사용자가 직접 실행해 주세요.",
            self.0
        )
    }
}

impl std::error::Error for UserStopped {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HumanInputDelivery {
    Started {
        turn_id: String,
    },
    Queued {
        turn_id: String,
        reason: String,
        inject_veto: Option<String>,
    },
    Injected {
        turn_id: Option<String>,
    },
    Unconfirmed {
        turn_id: Option<String>,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HumanInputError {
    AuthorNotAllowed,
    RuntimeUnavailable(String),
    QueueRefused(String),
    InvalidTarget(String),
}

impl HumanInputError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AuthorNotAllowed => "author_not_allowed",
            Self::RuntimeUnavailable(_) => "runtime_unavailable",
            Self::QueueRefused(_) => "queue_refused",
            Self::InvalidTarget(_) => "invalid_target",
        }
    }
}

pub const EXTERNAL_TURN_ACTIVE: &str = "external_turn_active";

pub const TURN_ACTIVITY_UNKNOWN: &str = "turn_activity_unknown";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalHold {
    Busy,
    Unknown,
}

impl ExternalHold {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Busy => EXTERNAL_TURN_ACTIVE,
            Self::Unknown => TURN_ACTIVITY_UNKNOWN,
        }
    }
}

pub const SYNTHETIC_KEY_BASE: u64 = 8_000_000_000_000_000_000;

pub fn is_synthetic_headless_message_id_raw(value: u64) -> bool {
    value >= SYNTHETIC_KEY_BASE
}

pub fn is_discord_key(key: u64) -> bool {
    key != 0 && key < SYNTHETIC_KEY_BASE
}

const RESEND: u64 = 1;

pub fn resend_token(message: u64) -> String {
    uuid::Uuid::from_u64_pair(RESEND, message)
        .simple()
        .to_string()
}

pub fn resend_message(token: &str) -> Option<u64> {
    let (kind, message) = uuid::Uuid::parse_str(token).ok()?.as_u64_pair();
    (kind == RESEND).then_some(message)
}

pub const CARD_ORIGIN: &str = "a2ui";
pub const RETAINED_RESEND_ORIGIN: &str = "a2ui-retained";

pub fn resent_original(origin_id: &str) -> Option<(u64, bool)> {
    let mut parts = origin_id.split(':');
    let retained = match parts.next()? {
        CARD_ORIGIN => false,
        RETAINED_RESEND_ORIGIN => true,
        _ => return None,
    };
    Some((resend_message(parts.next()?)?, retained))
}

pub fn is_real_discord_message_id_value(id: u64) -> bool {
    id >= 100_000_000_000_000 && is_discord_key(id)
}
