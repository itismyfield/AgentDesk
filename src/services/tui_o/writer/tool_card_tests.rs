use std::collections::BTreeSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Value, json};

use super::pieces::{Derived, ToolCardInputs, UnitDeriver};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};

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
fn eight_calls_close_the_card_while_every_tool_is_running() {
    let (mut derive, _) = enabled(ShadowProvider::Claude);
    for n in 1..=7 {
        assert!(pieces(&derive.derive(&tool(&format!("call-{n}"), "Bash", json!({})))).is_empty());
    }
    let cards = pieces(&derive.derive(&tool("call-8", "Bash", json!({}))));
    assert_eq!(
        cards,
        [("call-8:0#card".to_owned(), ["-# ▸ Bash  ?"; 8].join("\n"))]
    );
    assert!(pieces(&derive.derive(&result("call-8", false))).is_empty());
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
