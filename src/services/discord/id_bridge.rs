use std::num::NonZeroU64;

use crate::domain::ids::{ChannelId, MessageId};

#[derive(Debug, thiserror::Error)]
pub(crate) enum IdError {
    #[error("invalid conversation id 0: Discord channels must be non-zero")]
    InvalidConversation,
    #[error("invalid Discord message id {0}: expected a non-zero u64")]
    InvalidMessage(String),
}

pub(crate) fn channel_from_raw(raw: u64) -> Result<ChannelId, IdError> {
    let raw = NonZeroU64::new(raw).ok_or(IdError::InvalidConversation)?;
    Ok(ChannelId::new(raw.get()))
}

pub(crate) fn message_from_raw(raw: &str) -> Result<MessageId, IdError> {
    raw.parse::<NonZeroU64>()
        .map(|id| MessageId::new(id.get()))
        .map_err(|error| IdError::InvalidMessage(format!("{raw}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_conversation_is_rejected_before_discord_construction() {
        assert!(channel_from_raw(0).is_err());
        assert_eq!(channel_from_raw(u64::MAX).unwrap().get(), u64::MAX);
    }

    #[test]
    fn only_discord_boundary_parses_message_ids_without_mutating_raw() {
        for (raw, id) in [("00042", 42), ("18446744073709551615", u64::MAX)] {
            assert_eq!(message_from_raw(raw).unwrap().get(), id);
        }
        for raw in [
            "0",
            "1712345678.000001",
            "opaque/α",
            "",
            "18446744073709551616",
        ] {
            assert!(message_from_raw(raw).is_err());
        }
    }
}
