use std::time::Duration;

/// Heartbeat grace shared by stale-turn reconciliation and campaign live status.
pub const STALE_TURN_GRACE: Duration = Duration::from_secs(5 * 60);
