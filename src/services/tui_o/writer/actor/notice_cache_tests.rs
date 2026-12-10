use super::*;

#[cfg(unix)]
fn notice_debt(actor: &mut Host) -> usize {
    let queued = actor
        .owed_for_test()
        .iter()
        .filter_map(|item| match item {
            Derived::Piece(piece) if piece.unit_key.kind == UnitKind::InputNotice => {
                Some(piece.unit_key.clone())
            }
            _ => None,
        })
        .collect::<std::collections::HashSet<_>>()
        .len();
    queued + actor.notice_debt_extra_for_test()
}

#[cfg(unix)]
fn scans() -> usize {
    history::notice_owner::CENSUS_READS.with(|count| count.get())
}

#[cfg(unix)]
fn reset_scans() {
    history::notice_owner::CENSUS_READS.with(|count| count.set(0));
}

#[cfg(unix)]
async fn drain(actor: &mut Host) {
    actor
        .deliver_owed_for_test(&crate::services::tui_o::writer::progress::Publisher::new(
            CHANNEL,
        ))
        .await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn transient_notice_census_failure_recovers_with_identical_key_and_posts_once() {
    use crate::services::tui_o::shadow::capture::Fingerprint;
    use history::notice_owner::{CensusStage, fail_census_once};
    for stage in [CensusStage::Open, CensusStage::Metadata, CensusStage::Read] {
        let c = Case::new(&format!("transient-{stage:?}"));
        let frame = c.frame();
        c.register(&frame);
        for id in ["owned", "direct"] {
            c.input(id, &frame);
        }
        let mut actor = c.open();
        actor.read_sources_for_test();
        let before_bytes = std::fs::read(&c.path).unwrap();
        let before_source = c.source.clone();
        let before_cursor = actor
            .writer_mut_for_test()
            .store()
            .cursor(&c.source)
            .unwrap()
            .clone();
        let before_fp = Fingerprint::of(&std::fs::metadata(&c.path).unwrap()).unwrap();
        let assert_unchanged = |actor: &mut Host| {
            assert_eq!(c.source, before_source, "{stage:?}: SourceId stayed fixed");
            let cursor = actor
                .writer_mut_for_test()
                .store()
                .cursor(&c.source)
                .unwrap();
            assert_eq!(cursor.source, before_cursor.source);
            assert_eq!(cursor.captured_through, before_cursor.captured_through);
            assert_eq!(cursor.prefix_hash, before_cursor.prefix_hash);
            assert_eq!(std::fs::read(&c.path).unwrap(), before_bytes);
            assert_eq!(
                Fingerprint::of(&std::fs::metadata(&c.path).unwrap()).unwrap(),
                before_fp,
                "{stage:?}: recovery must not depend on fingerprint invalidation"
            );
        };
        reset_scans();
        let injection = fail_census_once(stage);
        actor.prepare_notices_for_test(&[]).await;
        drop(injection);
        assert_eq!(scans(), 1, "{stage:?}: the first scan attempt failed");
        assert_unchanged(&mut actor);
        assert_eq!(notice_debt(&mut actor), 2);
        assert_eq!(c.notices(), 0);
        for id in ["owned", "direct"] {
            assert!(
                actor
                    .writer_mut_for_test()
                    .store()
                    .ledger()
                    .excluded(&input_key(id))
                    .is_none()
            );
            assert!(
                actor
                    .writer_mut_for_test()
                    .store()
                    .ledger()
                    .latest_piece(&input_key(id), 0)
                    .is_none()
            );
        }
        actor.prepare_notices_for_test(&[]).await;
        assert_eq!(
            scans(),
            2,
            "{stage:?}: transient errors cannot become cached None"
        );
        assert_unchanged(&mut actor);
        assert_eq!(
            actor
                .writer_mut_for_test()
                .store()
                .ledger()
                .excluded(&input_key("owned")),
            Some("input_notice_source")
        );
        assert_eq!(notice_debt(&mut actor), 1);
        assert_eq!(c.notices(), 0);
        actor.prepare_notices_for_test(&[]).await;
        assert_eq!(scans(), 2, "{stage:?}: the recovered result is reusable");
        assert_unchanged(&mut actor);
        drain(&mut actor).await;
        assert_eq!(c.notices(), 1, "{stage:?}: one direct twin posts once");
        assert_eq!(notice_debt(&mut actor), 0);
        assert!(matches!(
            actor.writer_mut_for_test().store().ledger().latest_piece(&input_key("direct"), 0),
            Some((_, record)) if matches!(record.outcome,
                Some(crate::services::tui_o::store::ledger::PieceOutcome::Posted(_)))
        ));
        c.run(&mut actor).await;
        assert_eq!(c.notices(), 1);
        assert_eq!(scans(), 2);
        assert_unchanged(&mut actor);
    }
}

/// #8471: preparing notices probed `fresh` once per owed notice and the growing pending list once
/// per ledger key, so membership work grew with the square of the replayed notices.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn notice_pending_membership_scales_without_reordering() {
    use crate::services::tui_o::store::ledger::PieceOutcome;
    use crate::services::tui_o::writer::actor::notice_work::PENDING_PROBES;
    async fn replay(n: usize) -> usize {
        let c = Case::new(&format!("pending-membership-{n}"));
        let frame = c.frame();
        c.register(&frame);
        let ids = |age: &'static str| (0..n).map(move |i| format!("{age}-{i}"));
        for id in ids("old") {
            c.input(&id, &format!("prompt {id}"));
        }
        let mut actor = c.open();
        c.run(&mut actor).await;
        assert_eq!(c.notices(), n);
        for id in ids("new") {
            c.input(&id, &format!("prompt {id}"));
        }
        actor
            .refresh_for_test(ShadowProvider::Claude)
            .await
            .unwrap();
        let fresh = actor.read_sources_for_test();
        // The pending order the linear scans produced before the fix.
        let mut expected: Vec<UnitKey> = actor
            .owed_for_test()
            .iter()
            .filter_map(|item| match item {
                Derived::Piece(p) if p.unit_key.kind == UnitKind::InputNotice => Some(&p.unit_key),
                _ => None,
            })
            .filter(|key| !fresh.contains(key))
            .cloned()
            .collect();
        let ledger = actor.writer_mut_for_test().store().ledger();
        let state = ledger.input_notices();
        for key in state.evidence.values().filter_map(|e| e.unit_key.as_ref()) {
            if ledger.latest_piece(key, 0).is_some() && !expected.contains(key) {
                expected.push(key.clone());
            }
        }
        assert_eq!(expected.len(), n, "every delivered notice stays pending");
        PENDING_PROBES.with(|p| *p.borrow_mut() = (0, Vec::new()));
        actor.prepare_notices_for_test(&fresh).await;
        let (probes, pending) = PENDING_PROBES.with(|p| p.take());
        assert_eq!(pending, expected, "pending keys keep their order");
        drain(&mut actor).await;
        assert_eq!(c.notices(), 2 * n, "each notice posts once");
        let ledger = actor.writer_mut_for_test().store().ledger();
        for id in ids("old").chain(ids("new")) {
            assert!(
                matches!(ledger.latest_piece(&input_key(&id), 0),
                    Some((_, record)) if matches!(record.outcome, Some(PieceOutcome::Posted(_)))),
                "{id} has its posted receipt"
            );
        }
        probes
    }
    let small = replay(12).await;
    let big = replay(24).await;
    assert!(
        big <= 2 * small + 8,
        "membership probes must grow linearly: {small} -> {big}"
    );
}
