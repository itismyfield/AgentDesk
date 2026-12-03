use std::collections::BTreeSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Value, json};

use super::pieces::{Derived, TOOL_CALL_CARD, TOOL_CALL_PANEL, ToolCardInputs, UnitDeriver};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKind};

fn record(value: Value) -> CapturedRecord {
    CapturedRecord {
        start: 0,
        end: 1,
        line: serde_json::to_vec(&value).unwrap(),
    }
}

fn row(id: &str, blocks: Vec<Value>) -> CapturedRecord {
    record(
        json!({"type":"assistant", "cwd":"/work/project", "apiBlockIndex":0,
        "message":{"id":id, "content":blocks}}),
    )
}

fn tool(id: &str, name: &str, input: Value) -> CapturedRecord {
    row(
        id,
        vec![json!({"type":"tool_use", "id":id, "name":name, "input":input})],
    )
}

fn result(id: &str, error: bool) -> CapturedRecord {
    record(
        json!({"type":"user", "message":{"content":[{"type":"tool_result",
        "tool_use_id":id,"is_error":error,"content":"SECRET_RESULT_BODY"}]}}),
    )
}

fn body(id: &str, text: &str) -> CapturedRecord {
    row(id, vec![json!({"type":"text", "text":text})])
}

fn enabled(provider: ShadowProvider) -> (UnitDeriver, Arc<AtomicBool>) {
    let on = Arc::new(AtomicBool::new(true));
    let read = Arc::clone(&on);
    let inputs = ToolCardInputs {
        known: BTreeSet::new(),
        recorded_cards: BTreeSet::new(),
        switch: Arc::new(move || read.load(Ordering::SeqCst)),
    };
    (UnitDeriver::new(7, provider).with_tool_cards(inputs), on)
}

fn pieces(work: &[Derived]) -> Vec<(String, String)> {
    work.iter()
        .filter_map(|work| match work {
            Derived::Piece(piece) => {
                Some((piece.unit_key.native_key.clone(), piece.payload.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn repeat_excluded_body_and_result_do_not_close_or_duplicate_a_run() {
    let (mut derive, _) = enabled(ShadowProvider::Claude);
    let call = tool("t", "Bash", json!({"cmd":"safe"}));
    derive.derive(&call);
    assert!(derive.derive(&call).is_empty());
    let mut excluded = body("e", "No response requested.");
    let mut value: Value = serde_json::from_slice(&excluded.line).unwrap();
    value["message"]["model"] = json!("<synthetic>");
    value.as_object_mut().unwrap().remove("apiBlockIndex");
    value["uuid"] = json!("excluded");
    excluded.line = serde_json::to_vec(&value).unwrap();
    assert!(pieces(&derive.derive(&excluded)).is_empty());
    derive.derive(&result("t", false));
    assert!(derive.derive(&result("t", false)).is_empty());
    let closing = record(json!({"type":"result","subtype":"success"}));
    let work = derive.derive(&closing);
    assert_eq!(pieces(&work).len(), 1);
    assert!(pieces(&work)[0].1.ends_with('✓'));
}
