use super::*;

#[tokio::test]
async fn local_retry_real_hook_durable_intent_returns_to_repost_owner_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;

    let harness = Harness::new();
    harness.gate.acquired();
    let io = Io::over(&harness.port);
    let hook = turn(&harness, pool.clone(), &io);
    let mut writer = harness.writer().with_repost(Some(Box::new(hook)));
    assert_eq!(
        writer.deliver(&piece("scope-owner", "payload")).await,
        Step::Done
    );
    assert_eq!(writer.store().ledger().piece(0).unwrap().local_retry, None);
    let log = ProvenanceLog::open(&sidecar(&harness)).unwrap();
    assert!(log.state().intent_for_test(0).is_some());
    assert_eq!((io.reads.load(Ordering::SeqCst), io.wire()), (0, 0));

    pool.close().await;
    db.drop().await;
}
