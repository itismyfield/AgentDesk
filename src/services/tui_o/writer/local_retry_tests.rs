use crate::services::tui_o::store::ledger::LocalRetryMark;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::local_retry::{self, LOCAL_RETRY_DELAY};
use crate::services::tui_o::writer::pieces::Derived;
use crate::services::tui_o::writer::test_support::*;
use chrono::Utc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn prepared(serial: u64, mark: Option<LocalRetryMark>) -> LedgerEntry {
    LedgerEntry::Prepared {
        reply_to: None,
        notice_origin: None,
        serial,
        unit_key: unit("retry"),
        piece_index: 0,
        payload: "원장 본문 ```x```".into(),
        anchor_id: 100,
        epoch: 1,
        local_retry: mark,
    }
}

fn due(writer: &mut Writer) -> chrono::DateTime<Utc> {
    local_retry::pending(writer.store().ledger()).unwrap().due
}

fn old_not_found(harness: &Harness, mark: Option<LocalRetryMark>) {
    let mut store = harness.channel();
    store.append_ledger(prepared(0, mark)).unwrap();
    store
        .append_ledger(LedgerEntry::NotFound { serial: 0 })
        .unwrap();
}

#[test]
fn local_retry_old_rows_and_terminal_times_replay_without_inventing_authority() {
    let old = serde_json::to_value(prepared(0, None)).unwrap();
    assert!(old.get("local_retry").is_none());
    let decoded: LedgerEntry = serde_json::from_value(old).unwrap();
    assert_eq!(decoded, prepared(0, None));
    for marked in [false, true] {
        let harness = Harness::new();
        old_not_found(&harness, marked.then_some(LocalRetryMark::Budget));
        let mut first = harness.writer();
        let at = first.store().ledger().piece(0).unwrap().outcome_at.unwrap();
        drop(first);
        let mut reopened = harness.writer();
        let root = local_retry::pending(reopened.store().ledger());
        assert_eq!(root.is_some(), marked);
        if let Some(root) = root {
            assert_eq!(root.piece.payload, "원장 본문 ```x```");
            assert_eq!(
                root.due,
                at + chrono::Duration::from_std(LOCAL_RETRY_DELAY).unwrap()
            );
        }
    }
}
