use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct IdleCleanupThreshold(u64);

impl IdleCleanupThreshold {
    pub fn minutes(self) -> u64 {
        self.0
    }

    pub fn idle_for(self) -> Duration {
        Duration::from_secs(self.0.saturating_mul(60))
    }
}

pub fn idle_cleanup_threshold() -> IdleCleanupThreshold {
    IdleCleanupThreshold(crate::config::SessionIdleConfig::current().close_minutes)
}
