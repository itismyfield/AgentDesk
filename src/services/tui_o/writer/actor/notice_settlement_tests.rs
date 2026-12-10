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

/// Ownership-pending notices kept every poll non-quiescent, so an idle channel re-ran its whole
/// poll each second; now the poll skips until a notice's retry is due or its inputs change.
#[tokio::test(start_paused = true)]
async fn ownership_pending_notice_lets_the_idle_poll_skip_until_it_is_due() {
    let c = Case::new("pending-skip");
    let mut actor = c.open();
    let frame = c.frame();
    let key = registration(&c.path, &c.logical, "foreign", 8926, false);
    history::v2::Registry::runtime()
        .unwrap()
        .prepare(NAMESPACE, &registered_input(&key, &frame))
        .unwrap();
    append(&c.path, &row("pending-skip", &frame));
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    actor.prepare_notices_for_test(&[]).await;
    assert_eq!(actor.progress_for_test().notice_pending.count, 1);
    assert!(actor.progress_for_test().debt > 0);
    assert!(
        actor.debt_waits_for_test(),
        "a pending notice on unchanged inputs lets the poll skip"
    );
    assert_eq!(
        evaluations(&mut actor).await,
        0,
        "a skipped poll loses no work"
    );
    let mut waited = 0;
    while actor.debt_waits_for_test() {
        assert!(waited < 60, "the notice's retry never came due");
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        waited += 1;
    }
    assert_eq!(evaluations(&mut actor).await, 1, "due after {waited}s");

    append(&c.path, &body("body-after-skip", "skip answer"));
    assert!(!actor.debt_waits_for_test(), "new output ends the skip");
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    assert!(
        !actor.debt_waits_for_test(),
        "an owed body is never skipped"
    );
}

/// A native view re-settled at the same key every tick, short of the body after a pending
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
    let through = std::fs::metadata(&c.path).unwrap().len();
    let resettle = actor.stalled_native_anchors_for_test(&c.source, through);
    append(&c.path, &body("body-stale", "stale answer"));
    let answers = |c: &Case| {
        let posts = c.port.posts.lock().unwrap();
        posts.iter().filter(|p| p.contains("stale answer")).count()
    };
    let tick = std::time::Duration::from_secs(5);
    let mut elapsed = std::time::Duration::ZERO;
    while elapsed <= WAIT_LIMIT_FOR_TEST + tick {
        resettle(0);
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
    assert_eq!(
        actor.transition_queue_debt_for_test(),
        0,
        "no OutputOwed(Queue)"
    );
}

/// A body that first reaches delivery after the native analysis already stopped advancing for
/// longer than the stale limit posts without a reference on that first attempt.
#[tokio::test(start_paused = true)]
async fn body_first_attempted_after_analysis_went_stale_posts_on_first_attempt() {
    let c = Case::new("stale-before-body");
    let mut actor = c.open();
    let frame = c.frame();
    let key = registration(&c.path, &c.logical, "foreign", 8913, false);
    history::v2::Registry::runtime()
        .unwrap()
        .prepare(NAMESPACE, &registered_input(&key, &frame))
        .unwrap();
    append(&c.path, &row("pending-late", &frame));
    let through = std::fs::metadata(&c.path).unwrap().len();
    let resettle = actor.stalled_native_anchors_for_test(&c.source, through);
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    resettle(0);
    append(&c.path, &body("body-late", "late answer"));
    c.run(&mut actor).await;
    actor.observe_waiting_for_test(true);
    {
        let posts = c.port.posts.lock().unwrap();
        let answers = posts.iter().filter(|p| p.contains("late answer")).count();
        assert_eq!(answers, 1, "{posts:?}");
    }
    assert!(actor.waiting_incident_for_test().is_none());
    assert_eq!(
        actor.transition_queue_debt_for_test(),
        0,
        "no OutputOwed(Queue)"
    );
}

/// A body held while the analysis creeps short of it raises `WaitingTooLong`; once the analysis
/// stops advancing the body posts once without a reference and the operator alarm clears.
#[tokio::test(start_paused = true)]
async fn waiting_alarm_from_a_held_body_clears_when_the_stalled_body_posts() {
    use crate::services::tui_o::alarm::{AlarmHealth, AlarmRouter};
    let c = Case::new("stale-alarm");
    let health = Arc::new(AlarmHealth::default());
    let router = Arc::new(AlarmRouter::new(None, None, health.clone()));
    let alarms = Alarms(Default::default(), Some(router));
    let mut actor = host(&c.o, c.port.clone(), alarms.clone(), u64::MAX);
    start_migration(&mut actor);
    resume(&mut actor);
    let frame = c.frame();
    let key = registration(&c.path, &c.logical, "foreign", 8914, false);
    history::v2::Registry::runtime()
        .unwrap()
        .prepare(NAMESPACE, &registered_input(&key, &frame))
        .unwrap();
    append(&c.path, &row("pending-alarm", &frame));
    let through = std::fs::metadata(&c.path).unwrap().len();
    let settle = actor.stalled_native_anchors_for_test(&c.source, through);
    append(&c.path, &body("body-alarm", "held answer"));
    let answers = |c: &Case| {
        let posts = c.port.posts.lock().unwrap();
        posts.iter().filter(|p| p.contains("held answer")).count()
    };
    let reason = format!("tui_o:waiting_too_long:{CHANNEL}");
    let tick = std::time::Duration::from_secs(5);
    let mut by = 0;
    let mut elapsed = std::time::Duration::ZERO;
    while elapsed <= WAIT_LIMIT_FOR_TEST + tick {
        by += 1;
        settle(by);
        c.run(&mut actor).await;
        actor.observe_waiting_for_test(true);
        tokio::time::advance(tick).await;
        elapsed += tick;
    }
    assert_eq!(answers(&c), 0, "an advancing view holds the body");
    assert!(actor.waiting_incident_for_test().is_some());
    assert!(
        health
            .current_at(std::time::Instant::now())
            .contains(&reason)
    );
    assert!(
        alarms
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::WaitingTooLong { .. }))
    );
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    settle(by);
    c.run(&mut actor).await;
    actor.observe_waiting_for_test(true);
    assert_eq!(answers(&c), 1, "{:?}", c.port.posts.lock().unwrap());
    assert!(actor.waiting_incident_for_test().is_none());
    assert!(
        !health
            .current_at(std::time::Instant::now())
            .contains(&reason)
    );
    assert_eq!(
        actor.transition_queue_debt_for_test(),
        0,
        "no OutputOwed(Queue)"
    );
}
