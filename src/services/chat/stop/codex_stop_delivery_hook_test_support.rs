use super::codex_stop_delivery::{HostedDelivery, HostedNotSent, HostedStop};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub static AFTER_IDENTITY: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
pub static AFTER_CODEX_PIN: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);
pub static AFTER_SEND: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

pub(super) fn take_after_send() -> Option<Box<dyn FnOnce() + Send>> {
    AFTER_SEND.lock().unwrap().take()
}

pub(crate) type Step = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
pub static BEFORE_LATE_STOP: Mutex<Option<Step>> = Mutex::new(None);

thread_local! {
    pub static AFTER_HOSTED_INTENT: std::cell::RefCell<Option<Step>> = const { std::cell::RefCell::new(None) };
}

pub async fn after_hosted_intent() {
    if let Some(step) = AFTER_HOSTED_INTENT.with_borrow_mut(Option::take) {
        step.await;
    }
}

pub async fn before_late_stop() {
    let step = BEFORE_LATE_STOP.lock().unwrap().take();
    if let Some(step) = step {
        step.await;
    }
}

pub struct TestBindingRoot(Option<PathBuf>);
impl TestBindingRoot {
    pub fn enter(root: Option<&Path>) -> Self {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    IntentRecorded,
    EscapeReturned,
}

pub const PHASE: &str = "ADK_CUT_PHASE";
pub static REACHED: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub type Exit = Box<dyn FnOnce() + Send>;
pub static EXIT: Mutex<Option<(Cut, Exit)>> = Mutex::new(None);

fn word(delivery: Result<HostedDelivery, HostedNotSent>) -> &'static str {
    let delivery = delivery.unwrap_or_else(HostedDelivery::NotSent);
    HostedStop::Requested(delivery).observation().delivery
}

pub(crate) fn reached(cut: Cut, delivery: Option<Result<HostedDelivery, HostedNotSent>>) {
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
    if let Some(exit) = exit {
        exit();
    }
}
