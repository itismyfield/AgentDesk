use super::{IntakeWorkerLifecycle, IntakeWorkerTickGuard};
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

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

#[test]
fn last_tick_ending_inside_the_waiter_steps_completes_the_drain() {
    let lifecycle: &'static IntakeWorkerLifecycle = Box::leak(Box::default());
    let tick = lifecycle.try_begin_tick().unwrap();
    lifecycle.fence_admission();
    ENDS_BETWEEN_WAITER_STEPS.with(|slot| *slot.borrow_mut() = Some(tick));
    let mut waiter = Box::pin(lifecycle.wait_until_drained());
    let first = poll_drain(waiter.as_mut());
    assert!(
        ENDS_BETWEEN_WAITER_STEPS.with(|slot| slot.borrow().is_none()),
        "the waiter must reach the step boundary that ends the last tick"
    );
    assert!(
        first.is_ready() || poll_drain(waiter.as_mut()).is_ready(),
        "a last tick ending between the waiter steps must not strand the drain"
    );
}

#[tokio::test(start_paused = true)]
async fn empty_intake_worker_waits_past_short_poll_window_and_accepts_wake() {
    let wake = tokio::sync::Notify::new();
    let running = || false;
    let mut idle = Box::pin(super::wait_for_intake_work(
        wake.notified(),
        &running,
        Duration::from_millis(250),
        super::EMPTY_QUEUE_FALLBACK,
    ));
    assert!(
        tokio::time::timeout(Duration::from_secs(5), &mut idle)
            .await
            .is_err()
    );
    wake.notify_one();
    tokio::time::timeout(Duration::from_secs(1), idle)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn empty_intake_worker_fallback_leaves_heartbeat_headroom_for_legacy_peers() {
    let heartbeat =
        Duration::from_secs(crate::config::ClusterConfig::default().heartbeat_interval_secs);
    let legacy_ttl = Duration::from_secs(30);
    assert_eq!(super::EMPTY_QUEUE_FALLBACK, Duration::from_secs(15));
    tokio::time::timeout(
        legacy_ttl - heartbeat,
        super::wait_for_intake_work(
            std::future::pending(),
            &|| false,
            super::IntakeWorkerConfig::default().busy_poll_interval,
            super::EMPTY_QUEUE_FALLBACK,
        ),
    )
    .await
    .expect("empty queue must repoll within the legacy TTL minus one heartbeat");
}
