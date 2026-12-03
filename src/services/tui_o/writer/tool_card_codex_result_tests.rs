use super::super::pieces::UnitDeriver;
use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, UnitKind};
use serde_json::json;

fn record(value: Value) -> CapturedRecord {
    CapturedRecord {
        start: 0,
        end: 1,
        line: serde_json::to_vec(&value).unwrap(),
    }
}

fn deriver() -> UnitDeriver {
    UnitDeriver::new(7, ShadowProvider::Codex).with_tool_cards(ToolCardInputs {
        known: BTreeSet::new(),
        recorded_cards: BTreeSet::new(),
        switch: Arc::new(|| true),
    })
}

fn call(id: &str) -> CapturedRecord {
    record(json!({"type":"response_item","payload":{
        "type":"function_call","id":format!("native-{id}"),"call_id":id,
        "name":"functions.exec_command","arguments":"{\"cmd\":\"cargo check\"}"
    }}))
}

fn output(id: &str, signal: Option<(&str, Value)>) -> CapturedRecord {
    let mut value = json!({"type":"response_item","payload":{
        "type":"function_call_output","call_id":id,
        "output":"Process exited with code 1\nPRIVATE_RESULT_BODY"
    }});
    if let Some((field, signal)) = signal {
        value["payload"][field] = signal;
    }
    record(value)
}

fn end() -> CapturedRecord {
    record(json!({"type":"event_msg","payload":{
        "type":"task_complete","turn_id":"turn-1"
    }}))
}

fn cards(work: &[Derived]) -> Vec<&PieceWork> {
    work.iter()
        .filter_map(|work| match work {
            Derived::Piece(piece) if piece.unit_key.native_key.ends_with("#card") => Some(piece),
            _ => None,
        })
        .collect()
}

#[test]
fn rollout_shaped_codex_outputs_never_claim_success_or_leak_result_text() {
    let mut derive = deriver();
    let mut work = derive.derive(&call("function"));
    work.extend(derive.derive(&output("function", None)));
    work.extend(derive.derive(&record(json!({"type":"response_item","payload":{
        "type":"custom_tool_call","id":"native-custom","call_id":"custom",
        "name":"apply_patch","input":"*** Begin Patch\n*** Add File: src/a.rs\n+x\n*** End Patch"
    }}))));
    work.extend(
        derive.derive(&record(json!({"type":"response_item","payload":{
            "type":"custom_tool_call_output","call_id":"custom","output":"PRIVATE_RESULT_BODY"
        }}))),
    );
    work.extend(derive.derive(&end()));
    let posted = cards(&work);
    assert_eq!(posted.len(), 1, "the fixture must produce an actual card");
    assert_eq!(posted[0].payload.matches('✓').count(), 0);
    assert_eq!(posted[0].payload.matches('·').count(), 2);
    assert!(!posted[0].payload.contains('✗'));
    assert!(!posted[0].payload.contains("PRIVATE_RESULT_BODY"));
    assert!(!posted[0].payload.contains("Process exited"));
}
