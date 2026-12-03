//! Tool output stays internal even when a command failed or an older writer owed a retry.

use super::*;
use crate::services::tui_o::store::ledger::LocalRetryMark;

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
async fn interrupt_placeholder_then_real_tool_result_keeps_the_writer_running_across_replay() {
    let user = |text: &str| {
        record(serde_json::json!({"type":"user", "message":{"content":[
        {"type":"tool_result", "tool_use_id":"t", "is_error":true, "content":text}]}}))
    };
    let rows = [
        user("[Tool call interrupted: the session ended before this call's result was recorded]"),
        user("Exit code 137"),
    ];
    let harness = Harness::new();
    harness.gate.acquired();
    // A restart re-reads the same lines into a fresh deriver.
    for _ in 0..2 {
        let (mut writer, mut deriver) = (
            harness.writer(),
            UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
        );
        for item in rows.iter().flat_map(|row| deriver.derive(row)) {
            assert_eq!(writer.deliver(&item).await, Step::Done, "{item:?}");
        }
        assert_eq!(
            writer.store().ledger().excluded(&key("t")),
            Some("tool_result_internal")
        );
    }
    assert_eq!(harness.alarms.taken(), []);
}
