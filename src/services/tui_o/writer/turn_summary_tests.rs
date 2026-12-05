use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::pieces::{Derived, PieceWork, SummaryInputs, UnitDeriver};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};

fn record(value: Value) -> CapturedRecord {
    CapturedRecord {
        start: 0,
        end: 1,
        line: serde_json::to_vec(&value).unwrap(),
    }
}

fn timed(mut value: Value, timestamp: Option<&str>) -> CapturedRecord {
    if let Some(timestamp) = timestamp {
        value["timestamp"] = json!(timestamp);
    }
    record(value)
}

fn inputs(context_window: Option<u64>) -> SummaryInputs {
    SummaryInputs {
        turn_marks: BTreeSet::new(),
        disposed: BTreeSet::new(),
        context_window,
    }
}

fn enabled(provider: ShadowProvider, inputs: SummaryInputs) -> UnitDeriver {
    UnitDeriver::new(7, provider).with_turn_summary(inputs)
}

fn event(kind: &str, id: Option<&str>, timestamp: Option<&str>) -> CapturedRecord {
    let mut value = json!({"type":"event_msg","payload":{"type":kind}});
    if let Some(id) = id {
        value["payload"]["turn_id"] = json!(id);
    }
    timed(value, timestamp)
}

fn codex_body(id: &str) -> CapturedRecord {
    record(json!({"type":"response_item","payload":{
        "type":"message","role":"assistant","id":id,
        "content":[{"type":"output_text","text":"codex answer"}]
    }}))
}

fn pieces(work: &[Derived]) -> Vec<&PieceWork> {
    work.iter()
        .filter_map(|item| match item {
            Derived::Piece(piece) => Some(piece),
            _ => None,
        })
        .collect()
}

fn summaries(work: &[Derived]) -> Vec<&PieceWork> {
    pieces(work)
        .into_iter()
        .filter(|piece| piece.unit_key.native_key.ends_with("#turn_end"))
        .collect()
}

#[test]
fn codex_footer_uses_matching_rollout_settings_and_kst_end_date() {
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"ours","model":"gpt-6.2-sol","effort":"ultra"
    }})));
    derive.derive(&record(
        json!({"type":"event_msg","timestamp":"2026-12-31T14:59:57Z",
            "payload":{"type":"task_started","turn_id":"ours","model_context_window":1000}
        }),
    ));
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"later","model":"foreign","effort":"low"
    }})));
    derive.derive(&record(json!({"type":"event_msg","payload":{
        "type":"token_count","info":{"last_token_usage":{"input_tokens":420,
        "cached_input_tokens":100,"output_tokens":500}}
    }})));
    derive.derive(&codex_body("ours-answer"));
    let work = derive.derive(&event(
        "task_complete",
        Some("ours"),
        Some("2026-12-31T15:00:01Z"),
    ));
    assert_eq!(
        summaries(&work)[0].payload,
        "-# ⏱️ 4초 (01/01 00:00) · gpt-6.2-sol (ultra) · 📦 42%"
    );
}
