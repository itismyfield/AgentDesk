use super::{IntakeWorkerLifecycle, IntakeWorkerTickGuard};
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

thread_local! {
    static ENDS_BETWEEN_WAITER_STEPS: RefCell<Option<IntakeWorkerTickGuard<'static>>> =
        const { RefCell::new(None) };
}

/// Ends the armed tick between the waiter's registration and its count check.
pub(super) fn between_waiter_steps() {
    let tick = ENDS_BETWEEN_WAITER_STEPS.with(|slot| slot.borrow_mut().take());
    drop(tick);
}

fn poll_drain(future: Pin<&mut impl Future<Output = ()>>) -> Poll<()> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

#[test]
fn last_tick_completes_both_pending_waiters() {
    let lifecycle = IntakeWorkerLifecycle::default();
    let tick = lifecycle.try_begin_tick().unwrap();
    lifecycle.fence_admission();
    let mut first = Box::pin(lifecycle.wait_until_drained());
    let mut second = Box::pin(lifecycle.wait_until_drained());
    assert!(poll_drain(first.as_mut()).is_pending());
    assert!(poll_drain(second.as_mut()).is_pending());
    drop(tick);
    assert!(poll_drain(first.as_mut()).is_ready(), "first waiter");
    assert!(poll_drain(second.as_mut()).is_ready(), "second waiter");
}
