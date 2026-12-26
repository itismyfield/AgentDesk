#![cfg(unix)]
use super::*;
use crate::services::tui_turn_state::idle_compaction_tests::{compacted_tail, end_turn};
use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};

fn publish(r: &Rig, kind: HookEventKind, at: DateTime<Utc>, continuing: bool) {
    note_hook(
        "claude",
        &kind,
        &r.session,
        &json!({"session_id":r.ctx.expected_native_session_id,"transcript_path":r.path}),
        Some(&r.ctx),
        Some(at),
        continuing,
    );
}

#[test]
fn a_compaction_no_idle_notice_closed_or_that_work_follows_holds_both_readings() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let unclosed = |trigger: &str| {
        let mut records = compacted_tail();
        records.retain(|record| record["subtype"] != "informational");
        records[0]["compactMetadata"]["trigger"] = json!(trigger);
        records
    };
    let mut cases = vec![unclosed("auto"), unclosed("manual")];
    for work in [
        json!({"type":"assistant","message":{"stop_reason":null,"content":[{"type":"text","text":"working"}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tool","content":"done"}]}}),
        json!({"type":"user","message":{"content":"next prompt"}}),
    ] {
        cases.push([compacted_tail(), vec![work]].concat());
    }
    for records in cases {
        let r = Rig::new();
        r.append(end_turn());
        records.iter().for_each(|record| r.append(record.clone()));
        assert!(!r.ready(), "{records:?}");
        let state = observe_claude_jsonl_turn_state(&r.path);
        assert_ne!(state, TuiTurnState::Idle, "{records:?}");
    }
}

#[test]
fn manual_compact_cannot_supply_a_missing_turn_end_or_consume_a_pending_input() {
    use crate::services::tui_turn_state::idle_compaction_tests::manual_compaction;
    let _root = crate::config::TestRuntimeRootGuard::new();
    for pending in [false, true] {
        let r = Rig::new();
        r.assistant("checking the tally");
        if pending {
            r.terminal();
            assert!(r.ready());
            publish(&r, HookEventKind::UserPromptSubmit, Utc::now(), false);
        }
        for record in manual_compaction() {
            r.append(record);
        }
        assert!(!r.ready(), "pending {pending}");
    }
}

#[test]
fn a_local_command_keeps_the_turn_state_it_found_and_a_prompt_command_opens_a_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let user = |meta: bool, content: &str| json!({"type":"user","isMeta":meta,"promptId":"command","message":{"role":"user","content":content}});
    let caveat = user(
        true,
        "<local-command-caveat>Run directly.</local-command-caveat>",
    );
    let command = user(false, "<command-name>/effort</command-name>");
    let output = user(false, "<local-command-stdout>Set</local-command-stdout>");
    let prompt = user(true, "Work through the skill.");
    let tool = json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"tool","name":"Bash","input":{}}]}});
    for (open, rows, ready) in [
        (None, vec![&caveat, &command, &output], true),
        (None, vec![&caveat, &command], false),
        (None, vec![&caveat, &command, &prompt], false),
        (None, vec![&caveat, &command, &output, &prompt], false),
        (Some(tool), vec![&caveat, &command, &output], false),
    ] {
        let r = Rig::new();
        match open {
            Some(tool) => r.append(tool),
            None => {
                r.assistant("done");
                r.terminal();
            }
        }
        rows.iter().for_each(|row| r.append((*row).clone()));
        assert_eq!(r.ready(), ready, "{rows:?}");
    }
}

fn setting_command(name: &str) -> [Value; 3] {
    [
        (
            true,
            "<local-command-caveat>Run directly.</local-command-caveat>".to_owned(),
        ),
        (false, format!("<command-name>/{name}</command-name>")),
        (
            false,
            "<local-command-stdout>Set</local-command-stdout>".to_owned(),
        ),
    ]
    .map(|(meta, content)| {
        json!({"type":"user","isMeta":meta,"promptId":name,
            "message":{"role":"user","content":content}})
    })
}

#[test]
fn delayed_effort_output_does_not_release_a_running_compact() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.append(end_turn());
    r.terminal();
    assert!(r.ready());
    compacting(&r.session, || (), |_| true);
    setting_command("effort")
        .into_iter()
        .for_each(|row| r.append(row));
    assert!(!r.ready());
    append_local_compact(&r);
    assert!(r.ready());
}

#[test]
fn a_session_without_a_turn_takes_the_next_setting_command() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let marks =
        |kinds: &[&str]| -> Vec<Value> { kinds.iter().map(|kind| json!({"type":kind})).collect() };
    let mut clear = setting_command("clear");
    clear[2] = json!({"type":"system","subtype":"local_command",
        "content":"<local-command-stdout></local-command-stdout>"});
    let route = "api-request-route";
    let snapshot = "file-history-snapshot";
    let readings = [
        ("startup", vec![]),
        (
            "startup",
            marks(&["mode", "permission-mode", route, snapshot]),
        ),
        (
            "clear",
            [
                marks(&["mode", route, snapshot]),
                clear.to_vec(),
                marks(&[snapshot]),
            ]
            .concat(),
        ),
    ]
    .map(|(start, before)| {
        let r = Rig::new();
        r.hook(start);
        [before, setting_command("effort").to_vec()]
            .concat()
            .into_iter()
            .for_each(|row| r.append(row));
        (r.ready(), observe_claude_jsonl_turn_state(&r.path))
    });
    assert_eq!(readings, [(true, TuiTurnState::Idle); 3]);
}

#[test]
fn a_finished_setting_command_keeps_the_turn_before_it_under_a_permission_marker() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tool = json!({"type":"assistant","message":{"stop_reason":"tool_use",
        "content":[{"type":"tool_use","id":"tool","name":"Bash","input":{}}]}});
    let ended = json!({"type":"system","subtype":"turn_duration","durationMs":1200});
    let readings = [vec![end_turn(), ended], vec![tool]].map(|turn| {
        let r = Rig::new();
        turn.into_iter()
            .chain(setting_command("effort"))
            .chain([json!({"type":"permission-mode"})])
            .for_each(|row| r.append(row));
        (r.ready(), observe_claude_jsonl_turn_state(&r.path))
    });
    assert_eq!(
        readings,
        [(true, TuiTurnState::Idle), (false, TuiTurnState::Streaming)]
    );
}
