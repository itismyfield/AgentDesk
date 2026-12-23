/// Discord's hard per-message character limit.
pub const DISCORD_MESSAGE_HARD_LIMIT_CHARS: usize = 2000;

/// How to handle content beyond the Discord per-message limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LengthStrategy {
    Compact,
    /// Reject without sending; stream/edit callers already chunk and must not alter content.
    RejectOverLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscordOutboundPolicy {
    pub length_strategy: LengthStrategy,
    pub idempotent: bool,
}

impl DiscordOutboundPolicy {
    pub fn review_notification() -> Self {
        Self {
            length_strategy: LengthStrategy::Compact,
            idempotent: true,
        }
    }

    pub fn preserve_inline_content() -> Self {
        Self {
            length_strategy: LengthStrategy::RejectOverLimit,
            idempotent: true,
        }
    }

    pub fn without_idempotency(mut self) -> Self {
        self.idempotent = false;
        self
    }
}
