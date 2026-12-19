//! Verified incarnations stay intact until turn-scoped admission is available.

use crate::services::{
    provider::{CancelToken, cancel_requested},
    tui_prompt_dedupe as dedupe,
};
use std::{sync::Arc, time::Duration};

#[cfg(any(test, feature = "test-support"))]
pub static HOLD_ENTERED_FOR_TESTS: std::sync::Mutex<Option<std::sync::mpsc::Sender<String>>> =
    std::sync::Mutex::new(None);

#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod launch_probe {
    use std::{cell::Cell, marker::PhantomData, panic::Location, rc::Rc};
    use tokio::sync::oneshot;

    pub type Outcome = Result<String, &'static Location<'static>>;

    thread_local! {
        static SENDER: Cell<Option<oneshot::Sender<Outcome>>> = const { Cell::new(None) };
    }

    pub struct Scope(PhantomData<Rc<()>>);

    pub fn observe(sender: oneshot::Sender<Outcome>) -> Scope {
        assert!(SENDER.replace(Some(sender)).is_none());
        Scope(PhantomData)
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            drop(SENDER.take());
        }
    }

    pub(crate) fn record(outcome: impl FnOnce() -> Outcome) {
        if let Some(sender) = SENDER.take() {
            let _ = sender.send(outcome());
        }
    }
}

pub fn existing_incarnation(tmux: &str) -> bool {
    dedupe::codex_verified_requires_proof(tmux) && !dedupe::clear_relaunch::relaunch_open(tmux)
}

#[cfg_attr(all(unix, any(test, feature = "test-support")), track_caller)]
pub(crate) fn wait_for_cancel(tmux: &str, cancel: Option<&Arc<CancelToken>>) -> Result<(), String> {
    #[cfg(all(unix, any(test, feature = "test-support")))]
    {
        let site = std::panic::Location::caller();
        launch_probe::record(|| Err(site));
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Some(sender) = HOLD_ENTERED_FOR_TESTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        let _ = sender.send(tmux.to_owned());
    }
    tracing::info!(
        tmux_session = tmux,
        reason = dedupe::codex_verified_hold_detail(tmux),
        "Codex verified turn is waiting for admission; preserving its source and pane"
    );
    while !cancel_requested(cancel.map(Arc::as_ref)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn preflight(tmux: &str, cancel: Option<&Arc<CancelToken>>) -> Option<Result<(), String>> {
    existing_incarnation(tmux).then(|| wait_for_cancel(tmux, cancel))
}
