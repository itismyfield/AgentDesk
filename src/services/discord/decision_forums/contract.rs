use poise::serenity_prelude as serenity;

#[derive(Debug, thiserror::Error)]
pub enum ForumError {
    #[error(
        "forum_override_invalid: configured forum {0} is not a forum at the requested destination"
    )]
    OverrideInvalid(String),
    #[error("forum_ambiguous: {0} forums named {1:?} at the requested destination")]
    Ambiguous(usize, String),
    #[error(
        "forum_inventory_unavailable: the command bot lacks Administrator, so an empty channel list does not prove the forum is absent"
    )]
    InventoryUnavailable,
    #[error("forum_create_rejected: {0}")]
    CreateRejected(String),
    #[error(
        "forum_create_unknown: an earlier create may still apply; it is not sent again until the forum shows up"
    )]
    CreateUnknown,
    #[error(
        "use channel-create --kind forum without --category-id for the server forum; only quiet categories may prepare a category forum"
    )]
    OrdinaryCategory,
    #[error(
        "forum audience is unverified or changed; check the audience and approve before publishing"
    )]
    AudienceUnverified,
    #[error("the forum requires a tag; a decision must also be publishable without a tag")]
    RequiresTag,
    #[error("there is no approved server forum or previously registered forum for this source")]
    Unconfigured,
    #[error("discord: {0}")]
    Discord(#[from] serenity::Error),
    #[error("storage: {0}")]
    Storage(#[from] sqlx::Error),
}

pub(super) fn usable(
    channel: &serenity::GuildChannel,
    category: Option<serenity::ChannelId>,
) -> Result<(), ForumError> {
    if category.is_none() && channel.position != 0 {
        return Err(ForumError::OverrideInvalid(channel.id.to_string()));
    }
    if channel.flags.contains(serenity::ChannelFlags::REQUIRE_TAG) {
        return Err(ForumError::RequiresTag);
    }
    Ok(())
}
