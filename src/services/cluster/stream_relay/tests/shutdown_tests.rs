use super::*;

#[tokio::test]
async fn shutdown_waits_for_sink_then_joins() {
    let sink = Arc::new(BlockingSequenceSink {
        first_started: tokio::sync::Notify::new(),
        unblock: tokio::sync::Notify::new(),
        block_first: AtomicBool::new(true),
    });
    let relay = spawn_stream_relay(matched_for("shutdown-barrier"), sink.clone());
    assert!(relay.try_send_frame("first".into()));
    sink.first_started.notified().await;
    let shutdown = relay.shutdown_with_result();
    tokio::pin!(shutdown);
    assert!(futures::poll!(&mut shutdown).is_pending());
    sink.unblock.notify_one();
    assert_eq!(shutdown.await.unwrap(), ShutdownOutcome::Joined);
}
