use super::*;
use history::notice_owner::{Batch, Decision};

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
fn invalid_bytes(original: &[u8], variant: &str) -> Vec<u8> {
    let mut bytes = original.to_vec();
    match variant {
        "prefix" => {
            let at = bytes
                .windows(5)
                .position(|bytes| bytes == b"stale")
                .unwrap();
            bytes[at] = b'x';
        }
        "json" => bytes[0] = b'!',
        "uuid" => {
            let end = bytes.iter().position(|byte| *byte == b'\n').unwrap();
            let mut value: Value = serde_json::from_slice(&bytes[..end]).unwrap();
            value["uuid"] = Value::Null;
            let changed = serde_json::to_vec(&value).unwrap();
            assert!(changed.len() <= end);
            bytes[..end].fill(b' ');
            bytes[..changed.len()].copy_from_slice(&changed);
        }
        "newline" => *bytes.last_mut().unwrap() = b' ',
        _ => panic!("unknown invalid fixture"),
    }
    assert_eq!(bytes.len(), original.len());
    bytes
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
