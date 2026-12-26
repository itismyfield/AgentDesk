use std::collections::BTreeSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Value, json};

use super::pieces::{Derived, ToolCardInputs, UnitDeriver};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};

pub(super) fn record(value: Value) -> CapturedRecord {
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
        switch: Arc::new(move || read.load(Ordering::SeqCst).into()),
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

fn closed_card(calls: Vec<(&str, Value)>) -> Vec<String> {
    let (mut derive, _) = enabled(ShadowProvider::Claude);
    let mut work = Vec::new();
    for (chunk, calls) in calls.chunks(7).enumerate() {
        let id = |n: usize| format!("x-{chunk}-{n}");
        for (n, (name, input)) in calls.iter().enumerate() {
            work.extend(derive.derive(&tool(&id(n), name, input.clone())));
        }
        for n in 0..calls.len() {
            work.extend(derive.derive(&result(&id(n), false)));
        }
        work.extend(derive.derive(&body(&format!("end-{chunk}"), "answer")));
    }
    pieces(&work)
        .into_iter()
        .filter(|(key, _)| key.ends_with("#card"))
        .flat_map(|(_, payload)| payload.lines().map(str::to_owned).collect::<Vec<_>>())
        .collect()
}

#[test]
fn skill_and_tool_search_rows_show_only_validated_identity() {
    let card = closed_card(vec![
        ("Skill", json!({"skill":"review-pr","args":"SECRET_ARGS"})),
        ("Skill", json!({"skill":"plugin:deploy"})),
        ("Skill", json!({"args":"SECRET_ARGS"})),
        (
            "ToolSearch",
            json!({"query":"select:Read,mcp__srv__get.item"}),
        ),
        (
            "Skill",
            json!({"skill":concat!("<@123> ghp_", "abcdef0123456789")}),
        ),
        ("ToolSearch", json!({"query":"PRIVATE_QUERY select:Read"})),
        ("Skill", json!({"skill":"abcdef0123456789abcdef0123456789"})),
        ("ToolSearch", json!({"query":"select:Read,mcp__srv__"})),
        (
            "ToolSearch",
            json!({"query":"select:Read,mcp__memento__memory_consolidate"}),
        ),
    ]);
    assert_eq!(
        card,
        [
            "-# ▸ Skill review-pr  ✓",
            "-# ▸ Skill plugin:deploy  ✓",
            "-# ▸ Skill  ✓",
            "-# ▸ ToolSearch  도구 2개 선택  ✓",
            "-# ▸ Skill  ✓",
            "-# ▸ ToolSearch  ✓",
            "-# ▸ Skill  ✓",
            "-# ▸ ToolSearch  ✓",
            "-# ▸ ToolSearch  도구 2개 선택  ✓",
        ],
        "{card:?}"
    );
}

#[test]
fn bash_and_read_details_stay_allowlisted() {
    let card = closed_card(vec![
        (
            "Bash",
            json!({"command":"curl -s https://h/?token=abc","description":"Fetch status"}),
        ),
        (
            "Bash",
            json!({"command":"curl -u bob:hunter2 h","description":"password hunter2"}),
        ),
        (
            "Bash",
            json!({"command":"/opt/x/curl h","description":"Fetch"}),
        ),
        (
            "Read",
            json!({"file_path":"/work/project/src/lib.rs","offset":20,"limit":80}),
        ),
        (
            "Read",
            json!({"file_path":"/home/alice/.env","offset":20,"limit":"80"}),
        ),
        (
            "Read",
            json!({"file_path":"src/a.rs","offset":-1,"limit":1.5}),
        ),
        (
            "Agent",
            json!({"description":"Find","prompt":"PRIVATE_PROMPT"}),
        ),
        ("mcp__srv__get", json!({"q":"MCP_ARG <@123>"})),
    ]);
    assert_eq!(
        card,
        [
            "-# ▸ Bash  curl · Fetch status  ✓",
            "-# ▸ Bash  ✓",
            "-# ▸ Bash  Fetch  ✓",
            "-# ▸ Read  src/lib.rs · 20줄부터 최대 80줄  ✓",
            "-# ▸ Read  [비공개 파일] · 20줄부터  ✓",
            "-# ▸ Read  src/a.rs  ✓",
            "-# ▸ Task  Find  ✓",
            "-# ▸ MCP  srv · get  ✓",
        ],
        "{card:?}"
    );
}

#[test]
fn long_cards_shed_detail_first_without_moving_card_keys() {
    let derived = |extras: bool| {
        let (mut derive, _) = enabled(ShadowProvider::Claude);
        let mut work = Vec::new();
        for n in 0..14 {
            let path = format!("/work/project/src/{n:02}{}", ".abcdefgh".repeat(12));
            let mut input = json!({"file_path": path});
            if extras {
                input["offset"] = json!(20);
                input["limit"] = json!(80);
            }
            work.extend(derive.derive(&tool(&format!("x-{n}"), "Read", input)));
        }
        for n in 0..14 {
            work.extend(derive.derive(&result(&format!("x-{n}"), false)));
        }
        work.extend(derive.derive(&body("end", "answer")));
        pieces(&work)
    };
    let (rich, plain) = (derived(true), derived(false));
    let keys = |work: &[(String, String)]| work.iter().map(|p| p.0.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&rich), keys(&plain));
    assert_eq!(keys(&rich)[..2], ["x-7:0#card", "x-13:0#card"], "{rich:?}");
    assert_eq!(rich.len(), 3, "{rich:?}");
    assert!(!rich[2].0.ends_with("#card"), "{rich:?}");
    for (_, payload) in &rich[..2] {
        assert!(payload.encode_utf16().count() <= 1800, "{payload}");
        assert!(payload.contains("20줄부터 최대 80줄"), "{payload}");
    }
}

#[test]
fn codex_card_details_keep_secrets_home_paths_and_mentions_hidden() {
    let (mut derive, _) = enabled(ShadowProvider::Codex);
    let call = |id: &str, name: &str, args: Value| {
        record(
            json!({"type":"response_item","payload":{"type":"function_call","id":format!("native-{id}"),
            "call_id":id,"name":name,"arguments":args.to_string()}}),
        )
    };
    let output = |id: &str| {
        record(
            json!({"type":"response_item","payload":{"type":"function_call_output",
            "call_id":id,"output":"SECRET_RESULT_BODY"}}),
        )
    };
    let mut work = Vec::new();
    for (id, name, args) in [
        (
            "c1",
            "exec_command",
            json!({"cmd":"curl -H 'Authorization: Bearer abcdef0123456789abcdef0123456789' /home/alice/notes <@123>"}),
        ),
        (
            "c2",
            "read_file",
            json!({"path":"/home/alice/.ssh/id_rsa","offset":20}),
        ),
        (
            "c3",
            "read_file",
            json!({"path":"/home/alice/w/<@123>.rs","limit":5}),
        ),
    ] {
        work.extend(derive.derive(&call(id, name, args)));
        work.extend(derive.derive(&output(id)));
    }
    work.extend(derive.derive(&record(
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t"}}),
    )));
    let out = pieces(&work)
        .into_iter()
        .map(|piece| piece.1)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(out.contains("[비공개 파일] · 20줄부터"), "{out}");
    assert!(out.contains("최대 5줄"), "{out}");
    for leak in ["abcdef0123", "alice", "<@123>", "@1", "SECRET_RESULT_BODY"] {
        assert!(!out.contains(leak), "{leak}: {out}");
    }
}
