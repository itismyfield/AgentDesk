//! Tool output stays internal even when a command failed or an older writer owed a retry.

use super::super::deliver::Step;
use super::super::pieces::{Derived, UnitDeriver};
use super::super::test_support::{CHANNEL, Harness, unit};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};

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
