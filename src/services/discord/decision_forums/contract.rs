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
    #[error("discord: {0}")]
    Discord(#[source] Box<serenity::Error>),
    #[error("storage: {0}")]
    Storage(#[from] sqlx::Error),
}

impl From<serenity::Error> for ForumError {
    fn from(error: serenity::Error) -> Self {
        Self::Discord(Box::new(error))
    }
}

pub(super) fn usable(channel: &serenity::GuildChannel) -> Result<(), ForumError> {
    if channel.flags.contains(serenity::ChannelFlags::REQUIRE_TAG) {
        return Err(ForumError::RequiresTag);
    }
    Ok(())
}
