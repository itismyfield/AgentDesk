// A test adopts only inside this scope; any other test keeps the channel unadopted.
tokio::task_local! { pub static ADOPTS: bool; }
tokio::task_local! {
    pub static BEFORE_RESUME: std::cell::RefCell<Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>>;
    pub static BEFORE_INGRESS_HOLD: std::cell::RefCell<Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>>;
}

#[cfg(unix)]
pub type Pause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[cfg(unix)]
tokio::task_local! {
    pub static BEFORE_EARLY_NOTE: std::cell::RefCell<Option<Pause>>;
    pub static AFTER_EARLY_NOTE: std::cell::RefCell<Option<Pause>>;
}

/// Holds a test at `seam` until it releases the task.
#[cfg(unix)]
pub(super) async fn pause_at(
    seam: &'static tokio::task::LocalKey<std::cell::RefCell<Option<Pause>>>,
) {
    if let Ok(Some((entered, release))) = seam.try_with(|pause| pause.borrow_mut().take()) {
        let _ = entered.send(());
        let _ = release.await;
    }
}
