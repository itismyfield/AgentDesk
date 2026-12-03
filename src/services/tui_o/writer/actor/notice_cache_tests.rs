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
#[tokio::test(start_paused = true)]
async fn repeated_valid_notice_poll_reuses_census_and_posts_each_direct_once() {
    let c = Case::new("repeat-valid");
    let frame = c.frame();
    c.register(&frame);
    for id in ["owned", "direct-1", "direct-2"] {
        c.input(id, &frame);
    }
    let mut actor = c.open();
    let fresh = actor.read_sources_for_test();
    reset_scans();
    actor.prepare_notices_for_test(&fresh).await;
    assert_eq!(scans(), 1, "the first poll really scanned the source");
    assert_eq!(notice_debt(&mut actor), 2);
    actor.prepare_notices_for_test(&[]).await;
    assert_eq!(scans(), 1, "an unchanged poll adds no native scan");
    assert_eq!(
        actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .excluded(&input_key("owned")),
        Some("input_notice_source")
    );
    drain(&mut actor).await;
    assert_eq!(c.notices(), 2);
    assert_eq!(notice_debt(&mut actor), 0);
    c.run(&mut actor).await;
    assert_eq!(c.notices(), 2, "polling never republishes settled notices");
    assert_eq!(scans(), 1);
}
