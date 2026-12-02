#![cfg(unix)]
use super::super::*;
use crate::services::claude_tui::input::submission::tests::{ScriptedTmux, view};
use crate::services::tui_turn_state::idle_compaction_tests::{compacted_tail, end_turn, tail};
use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};

fn append_completion(r: &Rig, at: DateTime<Utc>) {
    let mut reply = end_turn();
    reply["timestamp"] = json!(at);
    r.append(reply);
    for record in tail() {
        r.append(record);
    }
}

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

