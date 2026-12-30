use super::super::pieces::UnitDeriver;
use super::*;
use crate::services::tui_o::shadow::CapturedRecord;
use crate::services::tui_o::writer::tool_card_tests::record;
use serde_json::json;

fn deriver() -> UnitDeriver {
    UnitDeriver::new(7, ShadowProvider::Codex).with_tool_cards(ToolCardInputs {
        known: BTreeSet::new(),
        recorded_cards: BTreeSet::new(),
        switch: Arc::new(|| crate::services::tui_o::store::tool_card_switch::Level::Detail),
    })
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
fn unread_code_mode_calls_show_first_line_description_or_literal_executable() {
    let call = "text(await tools.exec_command({cmd:`cd ${dir} && rg ${needle} src`}));";
    for (description, expected) in [
        ("", "rg"),
        ("// 결과 확인\n", "결과 확인"),
        ("// TOKEN=FixtureValue\n", "rg"),
    ] {
        let mut derive = deriver();
        derive.derive(&record(json!({"type":"response_item","payload":{
            "type":"custom_tool_call","id":"native-exec","call_id":"exec","name":"exec",
            "input":format!("{description}{call}")
        }})));
        let work = derive.derive(&end());
        let posted = cards(&work);
        assert_eq!(posted.len(), 1);
        let text = &posted[0].payload;
        assert!(text.contains(expected), "{text}");
        assert!(
            !text.contains("FixtureValue") && !text.contains("needle"),
            "{text}"
        );
    }
}

#[test]
fn accuracy_codex_rollout_code_mode_and_spawn_launch_card() {
    let mut derive = deriver();
    let mut work = Vec::new();
    for payload in [
        json!({"type":"custom_tool_call","id":"native-js","call_id":"js","name":"exec","input":"text(await tools.exec_command({cmd:'cargo check'}));"}),
        json!({"type":"function_call","id":"native-spawn","call_id":"spawn","name":"spawn_agent","arguments":"{\"message\":\"PRIVATE_PROMPT\"}"}),
        json!({"type":"function_call_output","call_id":"spawn","output":"{\"agent_id\":\"agent-1\"}","is_error":false}),
    ] {
        work.extend(derive.derive(&record(json!({"type":"response_item","payload":payload}))));
    }
    work.extend(derive.derive(&end()));
    let posted = cards(&work);
    assert_eq!(posted.len(), 1);
    let text = &posted[0].payload;
    assert!(
        text.contains("cargo check") && !text.contains("PRIVATE_PROMPT"),
        "{text}"
    );
    let task = text.lines().find(|line| line.contains("Task")).unwrap();
    assert!(!task.contains('✓'), "{text}");
}

#[test]
fn code_mode_exec_status_line_resolves_the_card_result() {
    let failed_command = "{\"exit_code\":1,\"output\":\"error: could not compile\"}";
    let completed = "Script completed\nWall time 0.1 seconds\nOutput:";
    for (header, is_error, expected) in [
        (completed, None, '?'),
        (completed, Some(true), '✗'),
        ("Script failed\nWall time 0.1 seconds\nOutput:", None, '✗'),
        ("Script completed later", None, '?'),
    ] {
        let mut derive = deriver();
        for id in ["exec-a", "exec-b"] {
            derive.derive(&script(0, id));
            let mut output = json!({"type":"response_item","payload":{
                "type":"custom_tool_call_output","call_id":id,
                "output":[{"type":"input_text","text":header},{"type":"input_text","text":failed_command},
                    {"type":"input_text","text":"PRIVATE_RESULT_BODY"}]
            }});
            if let Some(is_error) = is_error {
                output["payload"]["is_error"] = json!(is_error);
            }
            derive.derive(&record(output));
        }
        let work = derive.derive(&end());
        let posted = cards(&work);
        assert_eq!(posted.len(), 1, "{header}");
        let text = &posted[0].payload;
        assert_eq!(text.contains("×2"), expected == '?', "{text}");
        assert!(text.ends_with(&format!("  {expected}")), "{header}: {text}");
        assert!(!text.contains("PRIVATE_RESULT_BODY"));
    }
}

fn timed(second: i64, kind: &str, payload: Value) -> CapturedRecord {
    let at = DateTime::from_timestamp(1_790_812_800 + second, 0).unwrap();
    record(json!({"type":kind,"timestamp":at.to_rfc3339(),"payload":payload}))
}

fn turn(second: i64) -> CapturedRecord {
    timed(
        second,
        "event_msg",
        json!({"type":"task_started","turn_id":"turn-1"}),
    )
}

fn script(second: i64, id: &str) -> CapturedRecord {
    let input = if id == "first" {
        "await run(command)"
    } else {
        "await tools.exec_command({cmd:'git status'});"
    };
    timed(
        second,
        "response_item",
        json!({
            "type":"custom_tool_call","id":format!("native-{id}"),"call_id":id,"name":"exec",
            "input":input
        }),
    )
}

fn script_output(second: i64, id: &str) -> CapturedRecord {
    timed(
        second,
        "response_item",
        json!({
            "type":"custom_tool_call_output","call_id":id,
            "output":[{"type":"input_text","text":"Script completed\nWall time 0.1 seconds\nOutput:"}]
        }),
    )
}

fn command(second: i64, id: &str, started: i64, exit_code: i64) -> CapturedRecord {
    timed(
        second,
        "event_msg",
        json!({
            "type":"item_completed","turn_id":"turn-1",
            "started_at_ms":(1_790_812_800 + started) * 1000,
            "item":{"type":"CommandExecution","id":id,"exit_code":exit_code}
        }),
    )
}

#[test]
fn pending_script_stays_separate_from_completed_repeats() {
    let mut derive = deriver();
    for id in ["exec-a", "exec-b"] {
        derive.derive(&script(0, id));
        derive.derive(&script_output(1, id));
    }
    derive.derive(&script(2, "exec-c"));
    let work = derive.derive(&end());
    let posted = cards(&work);
    assert_eq!(posted.len(), 1);
    assert_eq!(
        posted[0].payload,
        "-# ▸ Bash ×2  Bash · git status  ?\n-# ▸ Bash  Bash · git status  ?"
    );
}

#[test]
fn a_failed_command_marks_the_script_that_started_it() {
    let cases = [
        (
            "passed",
            vec![command(1, "exec-a", 1, 0)],
            vec![],
            ['?', '?'],
        ),
        (
            "failed",
            vec![command(1, "exec-a", 1, 1)],
            vec![],
            ['✗', '?'],
        ),
        (
            "failed then passed",
            vec![command(1, "exec-a", 1, 1), command(1, "exec-b", 1, 0)],
            vec![],
            ['✗', '?'],
        ),
        ("late", vec![], vec![command(4, "exec-a", 4, 1)], ['?', '✗']),
        (
            "late, after the next script",
            vec![],
            vec![command(4, "exec-a", 1, 1)],
            ['✗', '?'],
        ),
        (
            "typed by the user",
            vec![command(1, "48466af3", 1, 1)],
            vec![command(4, "48466af3", 4, 1)],
            ['?', '?'],
        ),
    ];
    for (name, during, after, expected) in cases {
        let mut derive = deriver();
        let mut work = Vec::new();
        let records = [turn(0), script(0, "first")]
            .into_iter()
            .chain(during)
            .chain([script_output(1, "first"), script(1, "second")])
            .chain([script_output(1, "second")])
            .chain(after)
            .chain([end()]);
        for record in records {
            work.extend(derive.derive(&record));
        }
        let posted = cards(&work);
        let lines: Vec<_> = posted
            .iter()
            .flat_map(|card| card.payload.lines())
            .collect();
        let [first, second] = expected;
        let detail = if first == '✗' { "  exit 1" } else { "" };
        assert_eq!(
            lines,
            [
                format!("-# ▸ Bash{detail}  {first}"),
                format!("-# ▸ Bash  Bash · git status  {second}"),
            ],
            "{name}"
        );
    }
}
