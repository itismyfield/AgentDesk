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

fn cap_toggle(name: &str, input: Value, count: usize) {
    let (mut derive, on) = enabled(ShadowProvider::Claude);
    for n in 0..count {
        assert!(pieces(&derive.derive(&tool(&format!("t{n}"), name, input.clone()))).is_empty());
    }
    on.store(false, Ordering::SeqCst);
    let overflow = derive.derive(&tool("off", name, input.clone()));
    let posted = pieces(&overflow);
    assert_eq!(posted.len(), 1, "{name}: {overflow:?}");
    assert_eq!(posted[0].0, format!("t{}:0#card", count - 1));
    assert_eq!(posted[0].1.lines().count(), count);
    assert!(
        matches!(overflow.last(),Some(Derived::Excluded{unit_key,reason}) if reason==TOOL_CALL_PANEL && unit_key.native_key=="off:0")
    );
    on.store(true, Ordering::SeqCst);
    assert!(pieces(&derive.derive(&tool("new", name, input))).is_empty());
    let closed = pieces(&derive.derive(&body("end", "body")));
    assert_eq!(closed[0].0, "new:0#card");
    assert_eq!(closed[0].1.lines().count(), 1);
}

#[test]
fn successful_cards_fold_only_identical_optional_summaries() {
    for (commands, lines, folded) in [
        ([Some("one"), Some("two")], 2, false),
        ([None, Some("two")], 2, false),
        ([Some("one"), None], 2, false),
        ([Some("one"), Some("one")], 1, true),
        ([None, None], 1, true),
    ] {
        let (mut derive, _) = enabled(ShadowProvider::Claude);
        for (n, command) in commands.into_iter().enumerate() {
            let id = format!("fold-{n}");
            derive.derive(&tool(&id, "Bash", json!({"command":command})));
            derive.derive(&result(&id, false));
        }
        let output = pieces(&derive.derive(&body("end", "answer")))[0].1.clone();
        assert_eq!(output.lines().count(), lines, "{commands:?}: {output}");
        assert_eq!(output.contains("×2"), folded, "{output}");
    }
}
