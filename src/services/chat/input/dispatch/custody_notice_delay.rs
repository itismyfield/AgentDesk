use crate::domain::ids::ChannelId;
use std::time::Duration;

const PRODUCTION: Duration = Duration::from_secs(30);

pub fn of(_: ChannelId) -> Duration {
    PRODUCTION
}
