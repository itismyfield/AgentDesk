use super::*;
#[cfg(unix)]
use tokio::sync::watch;

#[cfg(unix)]
static MARK: std::sync::LazyLock<watch::Sender<bool>> =
    std::sync::LazyLock::new(|| watch::channel(false).0);

#[cfg(unix)]
pub(super) fn mark() {
    MARK.send_replace(true);
}

#[cfg(unix)]
pub(super) fn watch() -> watch::Receiver<bool> {
    MARK.subscribe()
}

#[cfg(unix)]
pub(super) async fn signalled(mark: &mut watch::Receiver<bool>) {
    if mark.wait_for(|seen| *seen).await.is_err() {
        std::future::pending::<()>().await;
    }
}

pub(super) fn release_boot_slot(shared: &SharedData, sigterm_seen: impl FnOnce() -> bool) {
    if shared
        .restart
        .shutdown_counted
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
        && shared
            .restart
            .shutdown_remaining
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        && sigterm_seen()
    {
        std::process::exit(0);
    }
}

pub(super) fn release_failed_lease_slot(shared: &SharedData) {
    release_boot_slot(shared, || {
        #[cfg(unix)]
        {
            *MARK.borrow()
        }
        #[cfg(not(unix))]
        {
            false
        }
    });
}

#[cfg(unix)]
pub(super) fn stop_before_start(shared: &SharedData, sigterm_seen: bool) {
    shared.restart.legacy_sigterm();
    release_boot_slot(shared, || sigterm_seen);
}
