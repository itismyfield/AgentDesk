use super::*;
use crate::services::tui_o::store::ledger::input_notices::NoticeEvidence;

fn piece(evidence: &NoticeEvidence) -> Derived {
    Derived::Piece(PieceWork {
        tool_card_members: Vec::new(),
        output_origin: None,
        unit_key: evidence.unit_key.clone().unwrap(),
        index: 0,
        payload: evidence.payload.clone().unwrap(),
        notice_origin: evidence.origin.clone(),
        reply: None,
    })
}

fn calls() -> (usize, usize) {
    crate::services::tui_o::writer::input_notices::admission::NOTICE_CALLS.with(|c| c.get())
}

fn reset_calls() {
    crate::services::tui_o::writer::input_notices::admission::NOTICE_CALLS.with(|c| c.set((0, 0)));
}

#[tokio::test(start_paused = true)]
async fn missing_evidence_waits_across_polls_and_a_fresh_writer_until_a_real_change() {
    let runtime_guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let (o, evidence, binding) = rerender_fixture(runtime.path());
    let port = Arc::new(Port::default());
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    for incarnation in 0..2 {
        let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
        actor.owed_mut_for_test().push_back(piece(&evidence));
        reset_calls();
        actor.deliver_owed_for_test(&progress).await;
        assert_eq!(calls(), (1, 1), "boot observes the debt once");
        for poll in 0..20 {
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
            actor.prepare_notices_for_test(&[]).await;
            actor.deliver_owed_for_test(&progress).await;
            assert_eq!(
                calls(),
                (1, 1),
                "unchanged poll {poll}, incarnation {incarnation}"
            );
        }
        assert!(port.posts.lock().unwrap().is_empty());
        assert_eq!(
            actor.owed_for_test().len(),
            1,
            "unknown evidence must not be lost"
        );
    }
    drop(binding);
    drop(runtime_guard);
}

#[tokio::test(start_paused = true)]
async fn posted_body_replay_keeps_the_notice_rotated_behind_it() {
    use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource, capture::SourceCapture};
    use crate::services::tui_o::store::{LEDGER_FILE, STORE_DIR_NAME};

    let guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let (o, evidence, binding) = rerender_fixture(runtime.path());
    let source = &evidence.record.source;
    append(
        &source.path,
        &body("behind-notice", "answer after held notice"),
    );
    append(
        &source.path,
        b"{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
    );

    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(1 << 20) else {
        panic!("expected native rows")
    };
    let store = actor.writer_mut_for_test().store();
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    store.set_retired(source, true).unwrap();

    actor.resume_sources_for_test().unwrap();
    assert_eq!(actor.owed_for_test().front(), Some(&piece(&evidence)));
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
    assert_eq!(*port.posts.lock().unwrap(), ["answer after held notice"]);
    assert_eq!(
        actor.owed_for_test(),
        &std::collections::VecDeque::from([piece(&evidence)])
    );
    drop(actor);
    let path = runtime
        .path()
        .join(STORE_DIR_NAME)
        .join(CHANNEL.to_string())
        .join(LEDGER_FILE);
    let rows = std::fs::read_to_string(path).unwrap();
    let post = rows
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|line| line["entry"]["type"] == "posted")
        .unwrap();
    let holes = post["entry"]["settled_coord"]["replay"]["open_holes"]
        .as_array()
        .unwrap();
    assert_eq!(holes.len(), 1);
    assert_eq!(
        holes[0]["source_range"],
        serde_json::json!({
            "start": evidence.record.start, "end": evidence.record.end,
        })
    );

    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    actor.resume_sources_for_test().unwrap();
    assert_eq!(
        actor.owed_for_test(),
        &std::collections::VecDeque::from([piece(&evidence)])
    );
    assert_eq!(*port.posts.lock().unwrap(), ["answer after held notice"]);
    drop(binding);
    drop(guard);
}

#[tokio::test(start_paused = true)]
async fn missing_evidence_arrival_wakes_and_posts_exactly_once() {
    let runtime_guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let (o, evidence, binding) = rerender_fixture(runtime.path());
    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    start_migration(&mut actor);
    actor.owed_mut_for_test().push_back(piece(&evidence));
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
    assert!(port.posts.lock().unwrap().is_empty());
    actor
        .writer_mut_for_test()
        .record_for_test(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::Materialized {
                evidence: Box::new(evidence.clone()),
            }),
        })
        .unwrap();
    actor.prepare_notices_for_test(&[]).await;
    actor.deliver_owed_for_test(&progress).await;
    assert_eq!(
        *port.posts.lock().unwrap(),
        [evidence.payload.clone().unwrap()]
    );
    assert!(actor.owed_for_test().is_empty());
    for _ in 0..10 {
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        actor.prepare_notices_for_test(&[]).await;
        actor.deliver_owed_for_test(&progress).await;
    }
    assert_eq!(port.posts.lock().unwrap().len(), 1);
    drop(actor);
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    resume(&mut actor);
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    actor.deliver_owed_for_test(&progress).await;
    assert!(actor.owed_for_test().is_empty());
    assert_eq!(
        port.posts.lock().unwrap().len(),
        1,
        "durable POST survives restart and native recapture"
    );
    drop(binding);
    drop(runtime_guard);
}

#[tokio::test(start_paused = true)]
async fn proven_floor_replay_without_a_live_session_closes_and_clears_health() {
    let runtime_guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let (o, evidence, binding) = rerender_fixture(runtime.path());
    let port = Arc::new(Port::default());
    let router = Arc::new(crate::services::tui_o::alarm::AlarmRouter::for_process(
        None, None,
    ));
    let alarms = Alarms(Default::default(), Some(router.clone()));
    let mut previous = host(&o, port.clone(), Alarms::default(), u64::MAX);
    *previous.deriver_mut_for_test() = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    resume(&mut previous);
    previous.read_sources_for_test();
    let captured = previous
        .writer_mut_for_test()
        .store()
        .cursor(&evidence.record.source)
        .unwrap()
        .clone();
    assert_eq!(captured.captured_through, evidence.record.end);
    assert!(
        previous
            .writer_mut_for_test()
            .store()
            .retained_segments(&evidence.record.source)
            > 0
    );
    assert!(previous.owed_for_test().is_empty());
    drop(previous);
    let mut actor = host(&o, port.clone(), alarms.clone(), u64::MAX);
    actor
        .writer_mut_for_test()
        .record_for_test(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::MigrationStarted {
                snapshot: MigrationSnapshot {
                    sources: vec![MigrationSource {
                        source: evidence.record.source.clone(),
                        lower: captured.captured_through,
                        upper: captured.captured_through,
                        prefix_hash: captured.prefix_hash,
                    }],
                    binding_checkpoint: 1,
                    history: MigrationHistory::Fixed {
                        lower: 10,
                        upper: 10,
                    },
                },
            }),
        })
        .unwrap();
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    for incarnation in 0..2 {
        if incarnation == 1 {
            drop(actor);
            actor = host(&o, port.clone(), alarms.clone(), u64::MAX);
        }
        router.raise(
            CHANNEL,
            WriterAlarm::WaitingTooLong {
                incident: format!("before-floor-{incarnation}"),
                ready: 1,
                prepared: None,
            },
        );
        let waiting_reason = format!("tui_o:waiting_too_long:{CHANNEL}");
        assert!(crate::services::tui_o::alarm::health_reasons().contains(&waiting_reason));
        resume(&mut actor);
        actor.read_sources_for_test();
        actor.prepare_notices_for_test(&[]).await;
        actor.deliver_owed_for_test(&progress).await;
        assert_eq!(
            actor
                .writer_mut_for_test()
                .store()
                .ledger()
                .excluded(evidence.unit_key.as_ref().unwrap()),
            Some("input_notice_migration_floor"),
            "incarnation {incarnation}"
        );
        assert!(actor.owed_for_test().is_empty());
        assert_eq!(actor.progress_for_test().debt, 0);
        tokio::time::advance(WAIT_LIMIT_FOR_TEST + std::time::Duration::from_secs(1)).await;
        actor.observe_waiting_for_test(true);
        assert!(actor.waiting_ready_for_test().is_empty());
        assert!(actor.waiting_incident_for_test().is_none());
        assert!(!crate::services::tui_o::alarm::health_reasons().contains(&waiting_reason));
        assert_eq!(actor.undelivered_for_test(1).unwrap().notice_owed, 0);
    }
    assert!(port.posts.lock().unwrap().is_empty());
    assert!(
        alarms
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|alarm| !matches!(alarm, WriterAlarm::WaitingTooLong { .. }))
    );
    drop(binding);
    drop(runtime_guard);
}
