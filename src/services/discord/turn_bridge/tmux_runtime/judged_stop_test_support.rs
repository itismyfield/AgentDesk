use super::stop_host::StopTarget;
use crate::services::provider::cancel_token_claude_interrupt::StopCancel;

thread_local! {
    /// The verdict the next channel judge on this thread takes, as a Herdr turn will carry one.
    pub(super) static NEXT_TARGET: std::cell::RefCell<Option<StopTarget>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn judge_next_as(target: StopTarget) {
    NEXT_TARGET.with_borrow_mut(|next| *next = Some(target));
}

type Step = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

thread_local! {
    pub(crate) static AFTER_HERDR_JUDGE: std::cell::RefCell<Option<Step>> = const { std::cell::RefCell::new(None) };
}

pub(crate) async fn after_herdr_judge() {
    if let Some(step) = AFTER_HERDR_JUDGE.with_borrow_mut(Option::take) {
        step.await;
    }
}

type StopHook = Box<dyn FnOnce()>;

thread_local! {
    /// Runs once between a stop's judge and its cancel on this thread.
    pub(crate) static BEFORE_CANCEL: std::cell::RefCell<Option<StopHook>> = const { std::cell::RefCell::new(None) };
    /// Runs once after the mailbox's decision reaches the stop on this thread.
    pub(crate) static AFTER_DECISION: std::cell::RefCell<Option<StopHook>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn before_stop_cancel() {
    if let Some(hook) = BEFORE_CANCEL.with_borrow_mut(Option::take) {
        hook();
    }
}

/// The decision as the stop branches on it.
pub(super) fn after_stop_decision(decision: StopCancel) -> StopCancel {
    if let Some(hook) = AFTER_DECISION.with_borrow_mut(Option::take) {
        hook();
    }
    decision
}

thread_local! {
    pub(crate) static AFTER_NATIVE: std::cell::RefCell<Option<Step>> = const { std::cell::RefCell::new(None) };
}

pub(crate) async fn after_native() {
    let step = AFTER_NATIVE.with_borrow_mut(Option::take);
    if let Some(step) = step {
        step.await;
    }
}
