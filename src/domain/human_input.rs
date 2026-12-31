pub mod native_source;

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

pub const MIN_REAL_DISCORD_MESSAGE_ID: u64 = 100_000_000_000_000;
pub const SYNTHETIC_KEY_BASE: u64 = 8_000_000_000_000_000_000;

pub fn is_synthetic_headless_message_id_raw(value: u64) -> bool {
    value >= SYNTHETIC_KEY_BASE
}

pub fn is_discord_key(key: u64) -> bool {
    key != 0 && key < SYNTHETIC_KEY_BASE
}

pub fn is_real_discord_message_id_value(id: u64) -> bool {
    id >= MIN_REAL_DISCORD_MESSAGE_ID && is_discord_key(id)
}
