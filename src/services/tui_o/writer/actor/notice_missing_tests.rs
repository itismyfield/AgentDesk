use super::*;
use crate::services::tui_o::store::ledger::input_notices::NoticeEvidence;

fn piece(evidence: &NoticeEvidence) -> Derived {
    Derived::Piece(PieceWork {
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
