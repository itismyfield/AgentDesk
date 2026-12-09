use std::time::Duration;

use super::{BootSessionHosts, with_boot, with_boot_migration};

const DEFAULT_IDLE_WORKSPACE_MINUTES: u64 = 360;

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

/// Use the startup setting even if endpoint admission falls back to an older approval.
pub fn idle_cleanup_threshold() -> IdleCleanupThreshold {
    fn configured_minutes(hosts: &BootSessionHosts) -> Option<u64> {
        hosts.config().herdr.idle_workspace_minutes
    }

    let minutes = with_boot_migration(|migration| {
        migration.map(|migration| configured_minutes(migration.candidate()))
    })
    .unwrap_or_else(|| with_boot(|hosts| hosts.and_then(configured_minutes)));
    IdleCleanupThreshold(minutes.unwrap_or(DEFAULT_IDLE_WORKSPACE_MINUTES))
}
