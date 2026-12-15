//! When the host starts a halted channel writer again in this process, and how long it waits first.

use std::time::Duration;

use adk_base::domain::failure_policy::{Alarm, Disposition, Failure, RetryBudget, resolve};

use super::WriterAlarm;
use super::deliver::StopCause;
use crate::services::tui_o::store::transient_io;

pub const FIRST_WAIT: Duration = Duration::from_secs(30);
pub const MAX_WAIT: Duration = Duration::from_secs(300);
const MAX_ATTEMPTS: u32 = 5;
const PROOF_WAIT_CAP: Duration = Duration::from_secs(900);

/// Only a halt from a store write that failed for lack of space or a passing condition resumes.
pub fn resumable(cause: &StopCause) -> bool {
    matches!(cause.alarm, WriterAlarm::Halted { .. }) && cause.io.is_some_and(transient_io)
}

/// The wait before each attempt, doubling up to `MAX_WAIT`.
#[derive(Debug)]
pub struct Backoff {
    next: Duration,
    used: u32,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            next: FIRST_WAIT,
            used: 0,
        }
    }
}

impl Backoff {
    pub fn next_wait(&mut self, alarm: impl FnOnce(Alarm)) -> Option<Duration> {
        let failure = Failure::Transient(RetryBudget::Attempts {
            used: self.used,
            cap: MAX_ATTEMPTS,
        });
        if resolve(failure, alarm) != Disposition::RetryWithCap {
            return None;
        }
        self.used += 1;
        let wait = self.next;
        self.next = (wait * 2).min(MAX_WAIT);
        Some(wait)
    }
}

pub async fn with_proof_budget<T>(
    proof: impl Future<Output = T>,
    alarm: impl FnOnce(Alarm),
) -> Option<T> {
    ProofBudget::default().wait(proof, alarm).await
}

pub(super) struct ProofBudget(Duration);

impl Default for ProofBudget {
    fn default() -> Self {
        Self(PROOF_WAIT_CAP)
    }
}

impl ProofBudget {
    pub(super) async fn wait<T>(
        &mut self,
        proof: impl Future<Output = T>,
        alarm: impl FnOnce(Alarm),
    ) -> Option<T> {
        let started = tokio::time::Instant::now();
        if !self.0.is_zero()
            && let Ok(proved) = tokio::time::timeout(self.0, proof).await
        {
            self.0 = self.0.saturating_sub(started.elapsed());
            return Some(proved);
        }
        self.0 = Duration::ZERO;
        let _ = resolve(
            Failure::Transient(RetryBudget::Time {
                elapsed: PROOF_WAIT_CAP,
                cap: PROOF_WAIT_CAP,
            }),
            alarm,
        );
        None
    }
}
