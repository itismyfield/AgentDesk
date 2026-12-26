use std::sync::atomic::Ordering;

use super::SharedData;
use crate::services::cluster::intake_worker::{IntakeHost, IntakeWorkerLifecycle, ShutdownProbe};
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::discord::session_transition::{SessionTransitionHost, SessionTransitionLocks};

impl SessionTransitionHost for SharedData {
    fn transition_locks(&self) -> &SessionTransitionLocks {
        &self.session_transition_locks
    }

    fn transition_token_hash(&self) -> &str {
        &self.token_hash
    }
}

#[cfg(unix)]
type AgyBootHost = (UnplacedLease, super::super::herdr_owner_port::BootOwner);
#[cfg(windows)]
type AgyBootHost = (UnplacedLease, ());

impl SharedData {
    pub(in crate::services::discord) fn try_agy_boot_host(
        &self,
        channel: u64,
    ) -> Result<AgyBootHost, String> {
        let transition =
            UnplacedLease::try_acquire(self, poise::serenity_prelude::ChannelId::new(channel))
                .map_err(|_| "agy Pending channel transition busy")?;
        #[cfg(unix)]
        let owner = super::super::herdr_owner_port::agy_boot_host()?;
        #[cfg(windows)]
        let owner = ();
        Ok((transition, owner))
    }
}

impl IntakeHost for SharedData {
    fn intake_lifecycle(&self) -> &IntakeWorkerLifecycle {
        &self.restart.intake_worker_lifecycle
    }

    fn shutdown_probe(&self) -> ShutdownProbe {
        let reader = self.restart.shutdown_reader();
        Box::new(move || reader.load(Ordering::Acquire))
    }
}

#[cfg(test)]
#[path = "g7_host_tests.rs"]
mod tests;
