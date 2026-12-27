use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionIdleConfig {
    pub close_minutes: u64,
    pub new_session_hours: u64,
}

impl Default for SessionIdleConfig {
    fn default() -> Self {
        Self {
            close_minutes: 90,
            new_session_hours: 48,
        }
    }
}

impl SessionIdleConfig {
    pub(crate) fn close_after(self) -> Duration {
        Duration::from_secs(self.close_minutes.saturating_mul(60))
    }

    pub(crate) fn new_session_after(self) -> Duration {
        Duration::from_secs(self.new_session_hours.saturating_mul(3600))
    }
}

#[cfg(test)]
#[path = "session_hosts/user_default_tests.rs"]
mod tests;
