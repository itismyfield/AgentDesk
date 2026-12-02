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
fn code_mode_exec_status_line_resolves_the_card_result() {
    // A completed script can still hold a failed command, so only a script failure is decisive.
    let failed_command = "{\"exit_code\":1,\"output\":\"error: could not compile\"}";
    for (header, is_error, expected) in [
        (
            "Script completed\nWall time 0.1 seconds\nOutput:",
            None,
            '·',
        ),
        (
            "Script completed\nWall time 0.1 seconds\nOutput:",
            Some(true),
            '✗',
        ),
        ("Script failed\nWall time 0.1 seconds\nOutput:", None, '✗'),
        ("Script completed later", None, '·'),
    ] {
        let mut derive = deriver();
        derive.derive(&record(json!({"type":"response_item","payload":{
            "type":"custom_tool_call","id":"native-exec","call_id":"exec","name":"exec",
            "input":"const r = await tools.exec_command({cmd: \"cargo check\"});"
        }})));
        let mut output = json!({"type":"response_item","payload":{
            "type":"custom_tool_call_output","call_id":"exec",
            "output":[{"type":"input_text","text":header},{"type":"input_text","text":failed_command},
                {"type":"input_text","text":"PRIVATE_RESULT_BODY"}]
        }});
        if let Some(is_error) = is_error {
            output["payload"]["is_error"] = json!(is_error);
        }
        derive.derive(&record(output));
        let work = derive.derive(&end());
        let posted = cards(&work);
        assert_eq!(posted.len(), 1, "{header}");
        assert!(
            posted[0].payload.ends_with(&format!("  {expected}")),
            "{header}: {}",
            posted[0].payload
        );
        assert!(!posted[0].payload.contains("PRIVATE_RESULT_BODY"));
    }
}
