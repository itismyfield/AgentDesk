use poise::serenity_prelude::ChannelId;
use std::time::Duration;

const PRODUCTION: Duration = Duration::from_secs(30);

#[cfg(all(any(test, feature = "test-support"), unix))]
static OVERRIDES: std::sync::LazyLock<dashmap::DashMap<ChannelId, Duration>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) fn set_for_test(channel: ChannelId, delay: Duration) {
    OVERRIDES.insert(channel, delay);
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) fn of(channel: ChannelId) -> Duration {
    OVERRIDES.get(&channel).map_or(PRODUCTION, |delay| *delay)
}

#[cfg(not(all(any(test, feature = "test-support"), unix)))]
pub(super) fn of(_channel: ChannelId) -> Duration {
    PRODUCTION
}
