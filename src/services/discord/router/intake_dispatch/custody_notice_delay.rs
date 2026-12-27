use poise::serenity_prelude::ChannelId;
use std::time::Duration;

const PRODUCTION: Duration = Duration::from_secs(30);

pub(super) fn of(_: ChannelId) -> Duration {
    PRODUCTION
}
