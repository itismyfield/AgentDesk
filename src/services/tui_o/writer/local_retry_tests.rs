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
                .retry_local_with_boot_hold(when - chrono::Duration::nanoseconds(1), false)
                .await,
            Step::LeaseBusy
        );
        assert_eq!(harness.port.posts().len(), 1);
        assert_eq!(
            writer.deliver(&piece("later", "later")).await,
            Step::LeaseBusy
        );
        assert_eq!(
            writer.retry_local_with_boot_hold(when, false).await,
            Step::Done
        );
        let expected = match child {
            Reply::Created => PieceOutcome::Posted(1001),
            Reply::Unsent => PieceOutcome::NotFound,
            _ => PieceOutcome::Ambiguous(vec![1001].into()),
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
                    .retry_local_with_boot_hold(when + chrono::Duration::days(1), false)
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
            summary: None,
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
    assert_eq!(
        writer.retry_local_with_boot_hold(pending.due, false).await,
        Step::Done
    );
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
    assert_eq!(
        writer.retry_local_with_boot_hold(Utc::now(), false).await,
        Step::Done
    );
    assert_eq!(harness.port.posts(), [fresh.payload]);
}

struct PostgresManaged;

impl<W> crate::services::tui_o::repost::runner::RepostHook<W> for PostgresManaged {
    fn turn<'a>(
        &'a mut self,
        _: &'a mut W,
    ) -> crate::services::tui_o::repost::runner::Turned<'a, ()> {
        Box::pin(async {})
    }

    fn original(
        &mut self,
        _: u64,
        _: crate::services::tui_o::store::ledger::PieceRecord,
    ) -> crate::services::tui_o::repost::runner::Turned<
        '_,
        crate::services::tui_o::repost::admission::OriginalGate,
    > {
        Box::pin(async { crate::services::tui_o::repost::admission::OriginalGate::SendPgManaged })
    }

    fn receipts(
        &mut self,
    ) -> crate::services::tui_o::repost::runner::Turned<
        '_,
        crate::services::tui_o::repost::projection::ReceiptOverlay,
    > {
        Box::pin(async { crate::services::tui_o::repost::projection::ReceiptOverlay::Disabled })
    }
}

#[tokio::test]
async fn an_unsent_managed_answer_stays_first_in_the_queue_with_its_reply() {
    use crate::services::tui_o::writer::reply_anchor::ReplyRef;

    let harness = Harness::new();
    harness.gate.acquired();
    (harness.port.replies.lock().unwrap()).extend([Reply::NotSent, Reply::Created]);
    let Derived::Piece(mut answer) = piece("answer", "answer") else {
        unreachable!()
    };
    answer.reply = Some(ReplyRef::Fixed(4242));
    let answer = Derived::Piece(answer);
    let managed = || {
        harness
            .writer()
            .with_repost(Some(Box::new(PostgresManaged)))
    };
    let mut writer = managed();
    for _ in 0..3 {
        assert_eq!(writer.deliver(&answer).await, Step::LeaseBusy);
        assert!(!writer.is_stopped());
        assert_eq!(harness.port.posts().len(), 1);
    }
    drop(writer);

    age_ledger_past_resend_wait(&harness);

    let mut writer = managed();
    for _ in 0..2 {
        assert_eq!(writer.deliver(&answer).await, Step::Done);
        assert_eq!(
            outcome(&mut writer, "answer"),
            Some(PieceOutcome::Posted(1000))
        );
    }
    assert_eq!(harness.port.posts(), ["answer", "answer"]);
    assert_eq!(harness.port.history.lock().unwrap().len(), 1);
    assert_eq!(
        *harness.port.reply_to.lock().unwrap(),
        [Some(4242), Some(4242)]
    );
}

#[tokio::test(start_paused = true)]
async fn an_unsent_local_retry_keeps_the_single_counted_retry_across_restarts() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let mut posts = Vec::new();
    for notice in [false, true] {
        let harness = Harness::new();
        harness.gate.acquired();
        harness.port.say(BOT + 1, "readable");
        (harness.port.replies.lock().unwrap()).extend([
            Reply::Unsent,
            Reply::NotSent,
            Reply::Unsent,
            Reply::Unsent,
        ]);
        let (_binding, item) = if notice {
            let (binding, input) = super::input_notice_transport::materialized_notice_in(
                &harness, "input", "input", true,
            );
            (Some(binding), Derived::Piece(input))
        } else {
            (None, piece("answer", "answer"))
        };
        assert_eq!(harness.writer().deliver(&item).await, Step::Done);
        for _ in 0..4 {
            let mut writer = harness.writer();
            let later = Utc::now() + chrono::Duration::days(1);
            assert_eq!(
                writer.retry_local_with_boot_hold(later, false).await,
                Step::Done
            );
            assert!(!writer.is_stopped());
            assert_eq!(writer.store().ledger().violation(), None);
        }
        posts.push(harness.port.posts().len());
    }
    assert_eq!(
        posts,
        [3, 3],
        "one POST, one that never left and one counted retry, for a body and an input notice"
    );
}
