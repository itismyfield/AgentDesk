//! The production hosted constructor and both request paths share one measured lifetime.

use super::*;
use crate::services::tui_o::writer::deliver::posts_in_flight;

async fn hosted(harness: &Harness) -> Writer {
    ChannelWriter::hosted(
        harness.channel(),
        Arc::clone(&harness.gate),
        Arc::clone(&harness.port),
        Arc::clone(&harness.lease),
        harness.alarms.clone(),
        None,
    )
    .await
}

#[tokio::test(start_paused = true)]
async fn bo_legacy_hosted_post_is_counted_before_the_http_future_exists() {
    let _hosts = crate::config::session_hosts::force_for_test(Some("node-a"), &[]);
    let harness = Harness::new();
    harness.gate.acquired();
    assert_eq!(posts_in_flight(CHANNEL), None);
    let mut writer = hosted(&harness).await;
    assert_eq!(posts_in_flight(CHANNEL), Some(0));
    *harness.port.on_construct.lock().unwrap() = Some(Box::new(|| {
        assert_eq!(
            posts_in_flight(CHANNEL),
            Some(1),
            "Running starts before DiscordPort::post constructs its HTTP future"
        );
    }));
    let (release, hold) = tokio::sync::oneshot::channel();
    harness.port.lazy.store(true, Ordering::SeqCst);
    *harness.port.hold.lock().unwrap() = Some(hold);
    let posted = tokio::spawn(async move { writer.deliver(&piece("bo-hosted", "piece")).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(harness.port.started.lock().unwrap().as_slice(), ["http"]);
    assert_eq!(posts_in_flight(CHANNEL), Some(1));
    release.send(()).unwrap();
    assert_eq!(posted.await.unwrap(), Step::Done);
    assert_eq!(posts_in_flight(CHANNEL), Some(0));
}
