use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActorEpoch(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Retired(pub(super) ActorEpoch);

pub(super) struct Retirement {
    epoch: ActorEpoch,
    retired: watch::Sender<Option<Retired>>,
}

impl Retirement {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            epoch: ActorEpoch(NEXT.fetch_add(1, Ordering::Relaxed)),
            retired: watch::channel(None).0,
        }
    }

    pub(super) fn retire(&self) {
        self.retired.send_if_modified(|status| {
            if status.is_some() {
                return false;
            }
            *status = Some(Retired(self.epoch));
            true
        });
    }
}

pub(super) struct RetireOnDrop(pub(super) Arc<RecoveryDoneSignal>);

impl Drop for RetireOnDrop {
    fn drop(&mut self) {
        self.0.retirement.retire();
    }
}

/// Incarnation-local latch for recovery completion and the separate retirement signal.
pub struct RecoveryDoneSignal {
    latch: super::TurnFinishedSignal,
    pub(super) retirement: Retirement,
}

impl RecoveryDoneSignal {
    pub(super) fn new() -> Self {
        Self {
            latch: super::TurnFinishedSignal::new(),
            retirement: Retirement::new(),
        }
    }

    #[cfg(unix)]
    pub fn is_retired(&self) -> bool {
        self.retirement.retired.borrow().is_some()
    }

    #[cfg(unix)]
    pub async fn wait_for_retirement(&self) {
        let mut retired = self.retirement.retired.subscribe();
        let _ = retired.wait_for(Option::is_some).await;
    }

    /// Mark recovery as finished. Wakes all current waiters and latches the
    /// signal so subsequent `wait()` calls return immediately until `reset()`.
    pub fn mark_done(&self) {
        self.latch.mark_done();
    }

    /// Reset the latch so the next recovery cycle starts clean. Should be
    /// called at recovery kickoff so an old "done" flag does not satisfy a
    /// watcher waiting for the new run.
    pub fn reset(&self) {
        self.latch.reset();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn is_latched_for_tests(&self) -> bool {
        self.latch.is_latched()
    }

    /// Wait for completion, including a mark that arrived before subscription.
    pub async fn wait(&self) {
        self.latch.wait().await;
    }
}
