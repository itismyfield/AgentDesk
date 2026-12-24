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

pub(super) fn of(channel: ChannelId) -> Duration {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if let Some(delay) = OVERRIDES.get(&channel) {
        return *delay;
    }
    let _ = channel;
    PRODUCTION
}
