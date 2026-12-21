use crate::services::tui_o::store::ledger::LocalRetryMark;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::local_retry::{self};
use crate::services::tui_o::writer::pieces::Derived;
use crate::services::tui_o::writer::test_support::*;
use chrono::Utc;

fn due(writer: &mut Writer) -> chrono::DateTime<Utc> {
    local_retry::pending(writer.store().ledger()).unwrap().due
}

#[tokio::test(start_paused = true)]
async fn local_retry_real_deliver_consumes_once_and_children_never_receive_a_budget() {
    for child in [Reply::Created, Reply::Unsent, Reply::CreatedUnseen] {
        let harness = Harness::new();
        harness.gate.acquired();
        harness.port.say(BOT + 1, "readable");
        harness
            .port
            .replies
            .lock()
            .unwrap()
            .extend([Reply::Unsent, child]);
        let item = piece("retry", "원장 본문 ```x```");
        let mut writer = harness.writer();
        assert_eq!(writer.deliver(&item).await, Step::Done);
        assert_eq!(
            writer.store().ledger().piece(0).unwrap().local_retry,
            Some(LocalRetryMark::Budget)
        );
        let when = due(&mut writer);
        assert_eq!(
            writer
                .retry_local_for_test(when - chrono::Duration::nanoseconds(1))
                .await,
            Step::LeaseBusy
        );
        assert_eq!(harness.port.posts().len(), 1);
        assert_eq!(
            writer.deliver(&piece("later", "later")).await,
            Step::LeaseBusy
        );
        assert_eq!(writer.retry_local_for_test(when).await, Step::Done);
        let expected = match child {
            Reply::Created => PieceOutcome::Posted(1001),
            Reply::Unsent => PieceOutcome::NotFound,
            _ => PieceOutcome::Ambiguous(vec![1001]),
        };
        assert_eq!(
            writer.store().ledger().piece(1).unwrap().outcome,
            Some(expected)
        );
        for _ in 0..3 {
            drop(writer);
            writer = harness.writer();
            assert_eq!(
                writer
                    .retry_local_for_test(when + chrono::Duration::days(1))
                    .await,
                Step::Done
            );
            assert_eq!(writer.deliver(&item).await, Step::Done);
            assert_eq!(
                harness.port.posts().len(),
                2,
                "only one additional POST across restarts"
            );
            assert_eq!(writer.store().ledger().next_serial(), 2);
            assert!(!writer.has_local_retry_for_test());
        }
        assert_eq!(
            harness.port.posts(),
            ["원장 본문 ```x```", "원장 본문 ```x```"]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_retry_debt_below_the_migration_floor_is_excluded_and_never_posted() {
    use crate::services::tui_o::store::ledger::input_notices::{
        MigrationHistory, MigrationSnapshot, NoticeEntry,
    };
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let harness = Harness::new();
    harness.gate.acquired();
    harness.port.say(BOT + 1, "readable");
    (harness.port.replies.lock().unwrap()).push_back(Reply::Created);
    let (_old, past) = super::input_notice_transport::materialized_notice_in(
        &harness,
        "past-input",
        "past input",
        false,
    );
    // The released build froze after binding that source, left it out, and its first POST of the
    // past input settled NotFound with the retry budget, as `old_not_found` plants it.
    let mut store = harness.channel();
    let anchor = store.init().initial_anchor;
    let snapshot = MigrationSnapshot {
        sources: Vec::new(),
        binding_checkpoint: past.notice_origin.as_ref().unwrap().binding_seq,
        history: MigrationHistory::Fixed {
            lower: anchor,
            upper: anchor,
        },
    };
    for entry in [
        LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::MigrationStarted { snapshot }),
        },
        LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            notice_origin: past.notice_origin.clone(),
            serial: 0,
            unit_key: past.unit_key.clone(),
            piece_index: 0,
            payload: past.payload.clone(),
            anchor_id: store.ledger().anchor(),
            epoch: 1,
            nonce: None,
            local_retry: Some(LocalRetryMark::Budget),
        },
        LedgerEntry::NotFound { serial: 0 },
    ] {
        store.append_ledger(entry).unwrap();
    }
    drop(store);

    let mut writer = harness.writer();
    let pending = local_retry::pending(writer.store().ledger()).expect("saved retry debt");
    assert_eq!(writer.retry_local_for_test(pending.due).await, Step::Done);
    assert!(
        harness.port.posts().is_empty(),
        "the past input is never posted"
    );
    assert_eq!(
        writer.store().ledger().excluded(&past.unit_key),
        Some("input_notice_migration_floor")
    );
    assert!(local_retry::pending(writer.store().ledger()).is_none());
    let (_new, fresh) = super::input_notice_transport::materialized_notice_in(
        &harness,
        "fresh-input",
        "terminal input after the deploy",
        false,
    );
    let mut writer = harness.writer();
    assert_eq!(
        writer.deliver(&Derived::Piece(fresh.clone())).await,
        Step::Done
    );
    drop(writer);
    let mut writer = harness.writer();
    assert!(local_retry::pending(writer.store().ledger()).is_none());
    assert_eq!(writer.retry_local_for_test(Utc::now()).await, Step::Done);
    assert_eq!(harness.port.posts(), [fresh.payload]);
}
