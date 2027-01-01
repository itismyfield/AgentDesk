use crate::services::chat::ChannelId;
use crate::services::chat::queue::cancel_backstop_test_support as support;
use crate::services::chat::queue::input_owner::restart_gate::{
    Gate, completed, held, inflight, wait_completed,
};
use crate::services::turn_orchestrator::restart_operation::Operation;
use std::sync::Arc;

struct WakeHook(ChannelId);
impl Drop for WakeHook {
    fn drop(&mut self) {
        support::set_owner_wake_for_tests(self.0, None);
    }
}

#[tokio::test(start_paused = true)]
async fn a_restart_waiter_finishes_when_its_observed_gate_is_replaced() {
    let shared = crate::services::chat::make_shared_data_for_tests();
    let channel = ChannelId::new(8_128_331);
    let unrelated_channel = ChannelId::new(8_128_332);
    let operation = Operation::new(
        shared.provider.as_str(),
        &shared.token_hash,
        channel.get(),
        "message:wait-for-original-gate",
    )
    .unwrap();
    assert!(completed(&operation).is_none());
    support::set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let _hook = WakeHook(channel);
    support::set_owner_wake_for_tests(unrelated_channel, Some(Arc::new(|| {})));
    let _unrelated_hook = WakeHook(unrelated_channel);
    let gate_a = Gate::begin(&shared, channel, false).unwrap();
    let waiting = wait_completed(&operation);
    tokio::pin!(waiting);
    let first = std::future::poll_fn(|cx| {
        std::task::Poll::Ready(std::future::Future::poll(waiting.as_mut(), cx))
    })
    .await;
    assert!(first.is_pending(), "the original gate is active");

    assert!(Gate::begin(&shared, channel, false).is_err());
    let unrelated = Gate::begin(&shared, unrelated_channel, false).unwrap();
    drop(unrelated);
    let same_generation = std::future::poll_fn(|cx| {
        std::task::Poll::Ready(std::future::Future::poll(waiting.as_mut(), cx))
    })
    .await;
    assert!(same_generation.is_pending(), "A still owns this wait");

    tokio::time::advance(std::time::Duration::from_secs(121)).await;
    let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
        assert!(held(&shared, channel).is_some());
    });
    assert!(
        logs.lines()
            .any(|line| line.contains("WARN") && line.contains("restart gate held long")),
        "{logs}"
    );
    drop(gate_a);
    let gate_b = Gate::begin(&shared, channel, false).unwrap();
    assert!(inflight(
        shared.provider.as_str(),
        &shared.token_hash,
        channel.get()
    ));
    let replaced = std::future::poll_fn(|cx| {
        std::task::Poll::Ready(std::future::Future::poll(waiting.as_mut(), cx))
    })
    .await;
    assert_eq!(
        replaced,
        std::task::Poll::Ready(None),
        "A ended without this operation's result; waiting for B can starve forever"
    );
    assert!(
        inflight(shared.provider.as_str(), &shared.token_hash, channel.get()),
        "the waiter completed while B remains active"
    );
    assert!(
        completed(&operation).is_none(),
        "no result was manufactured"
    );
    drop(gate_b);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn only_the_last_mode_press_goes_on_after_the_running_switch() {
    use crate::services::session_host::terminal_choice::Mode;
    const LATER: Option<&str> = Some("나중에 고른 모드로 바꿀게요.");
    let shared = crate::services::chat::make_shared_data_for_tests();
    let channel = ChannelId::new(8_128_333);
    support::set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let _hook = WakeHook(channel);
    let press = |id: &str| shared.begin_mode_switch(channel, id, Some((Mode::Stream, false)));
    let waits = || held(&shared, channel).is_some_and(|(_, mode)| mode);

    let (running, _) = press("13272001").await.unwrap();
    let earlier = tokio::spawn(press("13272002"));
    tokio::task::yield_now().await;
    let last = tokio::spawn(press("13272003"));
    assert_eq!(earlier.await.unwrap().err().as_deref(), LATER);
    drop(press("13272004"));
    assert!(!last.is_finished());
    drop(running);
    assert!(waits(), "the accepted press holds the inputs at once");
    let (running, _) = last.await.unwrap().unwrap();

    let unread = press("13272005");
    drop(running);
    assert!(
        waits(),
        "a press still looking up its thread holds the inputs"
    );
    let (running, _) = unread.await.unwrap();

    let late = press("13272002");
    drop(running);
    assert_eq!(late.await.err().as_deref(), LATER);
    assert!(!waits(), "the last owner lets the inputs go");
}
