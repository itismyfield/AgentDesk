use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Value, json};

use super::pieces::{Derived, PieceWork, SummaryInputs, ToolCardInputs, UnitDeriver};
use super::turn_summary::{TURN_SUMMARY_OPEN, unit_hash};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};

const START: &str = "2026-10-19T00:00:00.000Z";
const END: &str = "2026-10-19T00:07:14.000Z";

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

fn prompt(timestamp: Option<&str>) -> CapturedRecord {
    timed(
        json!({"type":"user","message":{"content":"native prompt"}}),
        timestamp,
    )
}

fn body(id: &str, text: &str, timestamp: Option<&str>) -> CapturedRecord {
    timed(
        json!({"type":"assistant","apiBlockIndex":0,"message":{
            "id":id,"content":[{"type":"text","text":text}]
        }}),
        timestamp,
    )
}

fn idle(subtype: &str, timestamp: Option<&str>) -> CapturedRecord {
    timed(
        json!({"type":"system","subtype":subtype,"durationMs":999_999}),
        timestamp,
    )
}

fn interrupt(timestamp: Option<&str>) -> CapturedRecord {
    timed(
        json!({"type":"user","message":{"content":[{
            "type":"text","text":"[Request interrupted by user]"
        }]}}),
        timestamp,
    )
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

fn marks(work: &[Derived]) -> Vec<&UnitKey> {
    work.iter()
        .filter_map(|item| match item {
            Derived::Excluded { unit_key, reason } if reason == TURN_SUMMARY_OPEN => Some(unit_key),
            _ => None,
        })
        .collect()
}

#[test]
fn claude_interrupt_closes_a_nonempty_turn_as_cancelled_once() {
    let mut derive = enabled(ShadowProvider::Claude, inputs(None));
    derive.derive(&prompt(Some(START)));
    derive.derive(&body("answer", "partial", Some(START)));
    let work = derive.derive(&interrupt(Some("2026-10-19T00:00:05.000Z")));
    assert_eq!(summaries(&work).len(), 1);
    assert_eq!(summaries(&work)[0].payload, "-# ⏹ 중단 · 5초 (09:00)");
    assert!(derive.derive(&idle("turn_duration", Some(END))).is_empty());
}
