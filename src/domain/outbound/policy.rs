pub const DISCORD_MESSAGE_HARD_LIMIT_CHARS: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LengthStrategy {
    Compact,
    RejectOverLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscordOutboundPolicy {
    pub length_strategy: LengthStrategy,
    pub idempotent: bool,
    pub paced: bool,
    pub reply_required: bool,
}

impl DiscordOutboundPolicy {
    pub fn review_notification() -> Self {
        Self {
            length_strategy: LengthStrategy::Compact,
            idempotent: true,
            paced: true,
            reply_required: false,
        }
    }

    pub fn preserve_inline_content() -> Self {
        Self {
            length_strategy: LengthStrategy::RejectOverLimit,
            idempotent: true,
            paced: true,
            reply_required: false,
        }
    }

    pub fn direct(paced: bool) -> Self {
        Self {
            idempotent: false,
            paced,
            reply_required: true,
            ..Self::preserve_inline_content()
        }
    }

    pub fn without_idempotency(mut self) -> Self {
        self.idempotent = false;
        self
    }
}
