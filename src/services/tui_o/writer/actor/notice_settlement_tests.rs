use super::*;
use crate::services::tui_o::writer::actor::notice_work::EVALUATIONS;

#[tokio::test(start_paused = true)]
async fn pending_notice_does_not_raise_waiting_alarm() {
    let c = Case::new("pending-waiting-alarm");
    let mut actor = c.open();
    let frame = c.frame();
    let key = registration(&c.path, &c.logical, "foreign", 8911, false);
    history::v2::Registry::runtime()
        .unwrap()
        .prepare(NAMESPACE, &registered_input(&key, &frame))
        .unwrap();
    append(&c.path, &row("pending-notice", &frame));
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    actor.observe_waiting_for_test(true);

    let overdue = WAIT_LIMIT_FOR_TEST + std::time::Duration::from_secs(1);
    tokio::time::advance(overdue).await;
    actor.prepare_notices_for_test(&[]).await;
    actor.observe_waiting_for_test(true);
    assert!(actor.waiting_incident_for_test().is_none());
    let pending = actor.progress_for_test().notice_pending;
    assert_eq!(pending.count, 1);
    assert_eq!(pending.oldest_since.unwrap().elapsed(), overdue);

    append(&c.path, &body("body-after-pending", "later answer"));
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    actor.observe_waiting_for_test(true);
    tokio::time::advance(overdue).await;
    actor.observe_waiting_for_test(true);
    assert!(actor.waiting_incident_for_test().is_some());
}

async fn evaluations(actor: &mut Host) -> usize {
    EVALUATIONS.with(|c| c.set((0, 0)));
    actor.prepare_notices_for_test(&[]).await;
    EVALUATIONS.with(|c| c.get().0)
}

#[tokio::test(start_paused = true)]
async fn unchanged_unavailable_scope_retries_less_often_until_its_inputs_change() {
    let c = Case::new("settle-backoff");
    let frame = c.frame();
    c.register(&frame);
    c.input("missing", &frame);
    let mut actor = c.open();
    let fresh = actor.read_sources_for_test();
    let parked = c.path.with_extension("parked");
    std::fs::rename(&c.path, &parked).unwrap();
    actor.prepare_notices_for_test(&fresh).await;
    // Each retry on the same inputs waits twice as long: 5, 10, 20, 40, then a 60 second cap.
    for wait in [5, 10, 20, 40, 60, 60] {
        tokio::time::advance(std::time::Duration::from_secs(wait - 1)).await;
        assert_eq!(
            evaluations(&mut actor).await,
            0,
            "not yet due after {}s",
            wait - 1
        );
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        assert_eq!(evaluations(&mut actor).await, 1, "due after {wait}s");
    }
    // A dependency change reopens it at once and starts the waits over.
    std::fs::write(&c.path, b"").unwrap();
    assert_eq!(
        evaluations(&mut actor).await,
        1,
        "a changed native file is selected now"
    );
    assert_eq!(evaluations(&mut actor).await, 0);
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    assert_eq!(
        evaluations(&mut actor).await,
        1,
        "the wait is back to five seconds"
    );
    assert_eq!(actor.notice_debt_extra_for_test(), 1);
    std::fs::remove_file(&c.path).unwrap();
    std::fs::rename(parked, &c.path).unwrap();
    actor.prepare_notices_for_test(&[]).await;
    c.excluded(&mut actor, "missing");
}

/// #8787: a native view re-settled at the same key every tick, short of the body after a pending
/// notice, held that body as Ready forever and raised `WaitingTooLong`.
#[tokio::test(start_paused = true)]
async fn body_after_pending_notice_posts_once_when_native_analysis_stops_advancing() {
    let c = Case::new("stale-anchor");
    let mut actor = c.open();
    let frame = c.frame();
    let key = registration(&c.path, &c.logical, "foreign", 8912, false);
    history::v2::Registry::runtime()
        .unwrap()
        .prepare(NAMESPACE, &registered_input(&key, &frame))
        .unwrap();
    append(&c.path, &row("pending-stale", &frame));
    let settled = (
        std::fs::metadata(&c.path).unwrap().len(),
        "stuck".to_owned(),
    );
    let anchors = crate::services::tui_o::writer::reply_anchor::Anchors::default();
    anchors.track(&c.source);
    assert!(anchors.settle(&c.source, settled.clone(), || Ok(Vec::new())));
    actor
        .writer_mut_for_test()
        .attach_reply_anchors(anchors.clone());
    append(&c.path, &body("body-stale", "stale answer"));
    let answers = |c: &Case| {
        let posts = c.port.posts.lock().unwrap();
        posts.iter().filter(|p| p.contains("stale answer")).count()
    };
    let tick = std::time::Duration::from_secs(5);
    let mut elapsed = std::time::Duration::ZERO;
    while elapsed <= WAIT_LIMIT_FOR_TEST + tick {
        assert!(anchors.settle(&c.source, settled.clone(), || unreachable!()));
        c.run(&mut actor).await;
        actor.observe_waiting_for_test(true);
        if elapsed < std::time::Duration::from_secs(5) {
            assert_eq!(answers(&c), 0, "a fresh view still holds the body");
        }
        tokio::time::advance(tick).await;
        elapsed += tick;
    }
    assert_eq!(answers(&c), 1, "{:?}", c.port.posts.lock().unwrap());
    assert!(actor.waiting_incident_for_test().is_none());
    assert_eq!(actor.progress_for_test().notice_pending.count, 1);
}
