use std::num::NonZeroU64;

use poise::serenity_prelude::{self as serenity, ChannelType, GuildChannel, Message, MessageType};

use crate::domain::channel::{ChannelInfo, ChannelKind};
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::cluster::intake_turn::IntakePromptOrigin;

pub fn channel_id(id: serenity::ChannelId) -> ChannelId {
    ChannelId::new(id.get())
}

pub fn message_id(id: serenity::MessageId) -> MessageId {
    MessageId::new(id.get())
}

pub fn user_id(id: serenity::UserId) -> UserId {
    UserId::new(id.get())
}

pub fn sdk_channel(id: ChannelId) -> serenity::ChannelId {
    serenity::ChannelId::new(id.get())
}

pub fn sdk_message(id: MessageId) -> serenity::MessageId {
    serenity::MessageId::new(id.get())
}

pub fn sdk_user(id: UserId) -> serenity::UserId {
    serenity::UserId::new(id.get())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum IdError {
    #[error("invalid conversation id 0: Discord channels must be non-zero")]
    InvalidConversation,
    #[error("invalid Discord message id {0}: expected a non-zero u64")]
    InvalidMessage(String),
}

pub(crate) fn channel_from_raw(raw: u64) -> Result<ChannelId, IdError> {
    let raw = NonZeroU64::new(raw).ok_or(IdError::InvalidConversation)?;
    Ok(ChannelId::from(raw))
}

pub(crate) fn message_from_raw(raw: &str) -> Result<MessageId, IdError> {
    raw.parse::<NonZeroU64>()
        .map(MessageId::from)
        .map_err(|error| IdError::InvalidMessage(format!("{raw}: {error}")))
}

pub fn is_actual_thread_kind(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread
    )
}

pub fn channel_info(channel: &GuildChannel) -> ChannelInfo {
    ChannelInfo {
        id: channel_id(channel.id),
        guild_id: channel.guild_id.get(),
        name: channel.name.clone(),
        parent_id: channel.parent_id.map(channel_id),
        kind: match channel.kind {
            kind if is_actual_thread_kind(kind) => ChannelKind::Thread,
            ChannelType::Unknown(_) => ChannelKind::Unknown,
            _ => ChannelKind::Other,
        },
        private: channel.kind == ChannelType::PrivateThread,
        closed: channel
            .thread_metadata
            .as_ref()
            .is_some_and(|meta| meta.archived || meta.locked),
        thread_created: channel
            .thread_metadata
            .as_ref()
            .and_then(|meta| meta.create_timestamp)
            .map(|at| *at),
    }
}

pub fn prompt_origin(message: &Message) -> IntakePromptOrigin {
    if crate::domain::human_input::is_real_discord_message_id_value(message.id.get())
        && !message.author.bot
        && !message.author.system
        && message.webhook_id.is_none()
        && matches!(
            message.kind,
            MessageType::Regular | MessageType::InlineReply
        )
    {
        IntakePromptOrigin::DiscordHuman
    } else {
        IntakePromptOrigin::Unknown
    }
}

pub fn is_forwarded(message: &serenity::Message) -> bool {
    !message.message_snapshots.is_empty()
        || message
            .message_reference
            .as_ref()
            .is_some_and(|reference| reference.kind == serenity::MessageReferenceKind::Forward)
}

pub fn turn_message(
    message: &serenity::Message,
) -> crate::services::chat::turn_admission::TurnMessage<'_> {
    use serenity::model::channel::MessageType::{InlineReply, Regular};
    let reply = message.referenced_message.as_ref().map(|m| &m.author);
    crate::services::chat::turn_admission::TurnMessage {
        channel: channel_id(message.channel_id),
        message: message_id(message.id),
        author: user_id(message.author.id),
        author_is_bot: message.author.bot,
        ordinary_or_reply: matches!(message.kind, Regular | InlineReply),
        interaction_response: message.interaction_metadata.is_some(),
        human_origin: prompt_origin(message).verified_human(),
        forwarded: is_forwarded(message),
        has_attachments: !message.attachments.is_empty(),
        content: &message.content,
        people: message
            .mentions
            .iter()
            .chain(reply)
            .map(|user| (user.id.get(), user.bot))
            .collect(),
    }
}

pub fn content_has_explicit_user_mention(content: &str, user_id: serenity::UserId) -> bool {
    let raw_id = user_id.get();
    content.contains(&format!("<@{raw_id}>")) || content.contains(&format!("<@!{raw_id}>"))
}

pub fn candidate_message_id(message: &Message) -> Option<u64> {
    (message.webhook_id.is_none() && message.message_reference.is_none())
        .then_some(message.id.get())
}

#[cfg(test)]
#[path = "ids/tests"]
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
