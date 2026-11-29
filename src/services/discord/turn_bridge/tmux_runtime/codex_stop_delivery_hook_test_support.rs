use super::codex_stop_delivery::{HerdrDelivery, HerdrNotSent, HerdrStop};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) static AFTER_IDENTITY: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
pub(crate) static AFTER_SEND: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

/// Takes the post-send action so the lock is released before it runs.
pub(super) fn take_after_send() -> Option<Box<dyn FnOnce() + Send>> {
    AFTER_SEND.lock().unwrap().take()
}

pub(crate) type Step = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
pub(crate) static BEFORE_LATE_STOP: Mutex<Option<Step>> = Mutex::new(None);

thread_local! {
    pub(crate) static AFTER_HERDR_INTENT: std::cell::RefCell<Option<Step>> = const { std::cell::RefCell::new(None) };
}

pub(crate) async fn after_herdr_intent() {
    if let Some(step) = AFTER_HERDR_INTENT.with_borrow_mut(Option::take) {
        step.await;
    }
}

/// Runs the step a test placed between a stop's first Pending and its late arming.
pub(crate) async fn before_late_stop() {
    let step = BEFORE_LATE_STOP.lock().unwrap().take();
    if let Some(step) = step {
        step.await;
    }
}

pub(crate) struct TestBindingRoot(Option<PathBuf>);
impl TestBindingRoot {
    pub(crate) fn enter(root: Option<&Path>) -> Self {
        use crate::services::tui_prompt_dedupe::binding_events as events;
        let old = events::test_root();
        events::set_test_root(root);
        Self(old)
    }
}
impl Drop for TestBindingRoot {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::binding_events::set_test_root(self.0.as_deref());
    }
}

/// A boundary a stop reached in a cut child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cut {
    /// The mailbox recorded the stop's intent.
    IntentRecorded,
    /// The Escape write returned and its claim settled.
    EscapeReturned,
}

pub(crate) const PHASE: &str = "ADK_CUT_PHASE";
pub(crate) static REACHED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Ends a cut child at its own boundary with what that boundary saw.
pub(crate) type Exit = Box<dyn FnOnce() + Send>;
pub(crate) static EXIT: Mutex<Option<(Cut, Exit)>> = Mutex::new(None);

/// The delivery word the stop's own log uses for `delivery`.
fn word(delivery: Result<HerdrDelivery, HerdrNotSent>) -> &'static str {
    let delivery = delivery.unwrap_or_else(HerdrDelivery::NotSent);
    HerdrStop::Requested(delivery).observation().delivery
}

/// Records, in a cut child only, that the running stop reached `cut` and what it returned there.
pub(crate) fn reached(cut: Cut, delivery: Option<Result<HerdrDelivery, HerdrNotSent>>) {
    if std::env::var_os(PHASE).is_none() {
        return;
    }
    let seen = match (cut, delivery) {
        (Cut::IntentRecorded, _) => "intent_recorded".to_owned(),
        (Cut::EscapeReturned, delivery) => {
            let returned = delivery.map_or("none", word);
            format!("escape_returned:{returned}")
        }
    };
    REACHED.lock().unwrap().push(seen);
    let exit = {
        let mut slot = EXIT.lock().unwrap();
        match slot.take() {
            Some((at, exit)) if at == cut => Some(exit),
            other => {
                *slot = other;
                None
            }
        }
    };
    // The child ends at the boundary itself, so nothing the stop does next is made durable.
    if let Some(exit) = exit {
        exit();
    }
}
