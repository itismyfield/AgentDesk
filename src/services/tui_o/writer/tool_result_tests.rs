//! Tool output stays internal even when a command failed or an older writer owed a retry.

use super::super::deliver::Step;
use super::super::local_retry;
use super::super::pieces::{Derived, PieceWork, TOOL_RESULT_INTERNAL, UnitDeriver};
use super::super::test_support::{BOT, CHANNEL, Harness, piece, unit};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{LedgerEntry, LocalRetryMark, PieceOutcome};
use chrono::Utc;

fn record(value: serde_json::Value) -> CapturedRecord {
    let line = serde_json::to_vec(&value).unwrap();
    CapturedRecord {
        start: 0,
        end: line.len() as u64 + 1,
        line,
    }
}

fn result(id: &str, content: serde_json::Value, error: bool) -> CapturedRecord {
    record(serde_json::json!({"type":"user", "uuid":format!("u-{id}"),
        "message":{"content":[{"type":"tool_result", "tool_use_id":id,
        "is_error":error, "content":content}, {"type":"text", "text":"user followup"}]}}))
}

fn key(id: &str) -> UnitKey {
    UnitKey {
        kind: UnitKind::ToolResult,
        ..unit(id)
    }
}

#[tokio::test]
async fn tool_results_are_excluded_durably_for_strings_arrays_success_and_replay() {
    let cases = [
        (
            "trace",
            serde_json::json!("Exit code 1\nTraceback: private path"),
            true,
        ),
        (
            "array",
            serde_json::json!([{ "type":"text", "text":"private API response" },
            {"type":"image", "source":{"data":"private"}},
            {"type":"text", "text":"JSONDecodeError"}]),
            true,
        ),
        (
            "object",
            serde_json::json!({"error":{"secret":"private"}}),
            true,
        ),
        ("success", serde_json::json!("private success data"), false),
    ];
    let harness = Harness::new();
    harness.gate.acquired();
    for _ in 0..2 {
        let mut writer = harness.writer();
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        for (id, content, error) in &cases {
            let row = result(id, content.clone(), *error);
            let items = deriver.derive(&row);
            assert!(
                matches!(items.as_slice(), [Derived::Excluded { unit_key, reason }]
                if unit_key == &key(id) && reason == "tool_result_internal"),
                "{id}: {items:?}"
            );
            assert!(deriver.knows(id, UnitKind::ToolResult));
            assert!(deriver.sealed(id, UnitKind::ToolResult));
            assert!(!deriver.has_unsealed());
            for item in items {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
            assert!(deriver.derive(&row).is_empty(), "fork copy stays sealed");
            assert_eq!(
                writer.store().ledger().excluded(&key(id)),
                Some("tool_result_internal")
            );
        }
        assert_eq!(writer.store().ledger().next_serial(), 0);
        assert_eq!(writer.store().ledger().violation(), None);
    }
    assert!(harness.port.posts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn legacy_tool_result_retries_and_refusals_are_excluded_across_restart() {
    for case in [
        "budget", "prepared", "landed", "posted", "rejected", "approved",
    ] {
        let harness = Harness::new();
        let epoch = harness.gate.acquired();
        let payload = "legacy private traceback";
        let key = key("legacy");
        harness.port.say(BOT + 1, "history is readable");
        let landed = (case == "landed").then(|| harness.port.say(BOT, payload).id);
        let mut store = harness.channel();
        store
            .append_ledger(LedgerEntry::Prepared {
                reply_to: None,
                notice_origin: None,
                serial: 0,
                unit_key: key.clone(),
                piece_index: 0,
                payload: payload.into(),
                anchor_id: 100,
                epoch,
                local_retry: Some(LocalRetryMark::Budget),
            })
            .unwrap();
        let (entry, expected) = match case {
            "budget" => (
                Some(LedgerEntry::NotFound { serial: 0 }),
                PieceOutcome::NotFound,
            ),
            "posted" => (
                Some(LedgerEntry::Posted {
                    serial: 0,
                    msg_id: 999,
                    confirmation: None,
                }),
                PieceOutcome::Posted(999),
            ),
            "rejected" | "approved" => (
                Some(LedgerEntry::Rejected {
                    serial: 0,
                    status: 403,
                }),
                PieceOutcome::Rejected(403),
            ),
            "landed" => (None, PieceOutcome::Posted(landed.unwrap())),
            _ => (None, PieceOutcome::NotFound),
        };
        if let Some(entry) = entry {
            store.append_ledger(entry).unwrap();
        } else {
            assert_eq!(store.ledger().unresolved().unwrap().0, 0, "{case}");
        }
        if case == "budget" {
            assert_eq!(local_retry::pending(store.ledger()).unwrap().root_serial, 0);
        }
        drop(store);
        if case == "approved" {
            harness
                .store
                .record_operator_resume(CHANNEL, 0, "operator", "restored")
                .unwrap();
            let store = harness.channel();
            assert_eq!(store.ledger().resume_pieces().next().unwrap().0, 0);
        }

        let old = Derived::Piece(PieceWork {
            output_origin: None,
            unit_key: key.clone(),
            index: 0,
            payload: payload.into(),
            notice_origin: None,
            reply: None,
        });
        for _ in 0..2 {
            let mut writer = harness.writer();
            assert!(!writer.is_stopped(), "{case}");
            let ledger = writer.store().ledger();
            assert_eq!(
                ledger.excluded(&key),
                Some(TOOL_RESULT_INTERNAL),
                "{case}: excluded at startup"
            );
            assert!(ledger.resume_pieces().next().is_none(), "{case}");
            assert_eq!(
                writer
                    .retry_local(Utc::now() + chrono::Duration::days(1))
                    .await,
                Step::Done,
                "{case}"
            );
            assert_eq!(writer.deliver(&old).await, Step::Done, "{case}");
            assert!(!writer.has_local_retry(), "{case}");
            assert!(harness.port.posts().is_empty(), "{case}");
            let ledger = writer.store().ledger();
            assert_eq!(
                ledger.piece(0).unwrap().outcome.as_ref(),
                Some(&expected),
                "{case}"
            );
            assert_eq!(ledger.violation(), None, "{case}");
            assert!(ledger.unresolved().is_none(), "{case}");
            assert_eq!(ledger.next_serial(), 1, "{case}");
            if case == "approved" {
                assert_eq!(ledger.approval(0).unwrap().consumed_serial, None);
            }
        }
        let mut writer = harness.writer();
        assert_eq!(
            writer
                .deliver(&piece("following", "assistant following"))
                .await,
            Step::Done,
            "{case}"
        );
        assert_eq!(harness.port.posts(), ["assistant following"], "{case}");
        assert_eq!(writer.store().ledger().next_serial(), 2, "{case}");
    }
}
