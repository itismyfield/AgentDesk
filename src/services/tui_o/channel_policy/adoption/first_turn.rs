use super::*;

pub struct FirstPause(Candidate);

impl Drop for FirstPause {
    fn drop(&mut self) {
        let guard = self.0.lock();
        self.0.first_pauses.fetch_sub(1, Ordering::Relaxed);
        self.0.settle_first();
        drop(guard);
    }
}

impl Candidate {
    pub(crate) fn pause_first(&self) -> FirstPause {
        let guard = self.lock();
        self.first_pauses.fetch_add(1, Ordering::Relaxed);
        drop(guard);
        FirstPause(self.clone())
    }

    pub(crate) fn first_ready(&self) -> bool {
        self.first_pauses.load(Ordering::Relaxed) == 0
    }

    pub(crate) fn first_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.first_changes.subscribe()
    }

    /// Decision and host-exit callers already hold the adoption lock.
    pub(crate) fn settle_first(&self) {
        self.first_changes.send_replace(());
    }
}
