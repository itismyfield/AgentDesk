use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::pieces::{Derived, PieceWork, SummaryInputs, UnitDeriver};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};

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

#[test]
fn codex_footer_uses_matching_rollout_settings_and_kst_end_date() {
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"ours","model":"gpt-6.2-sol","effort":"ultra"
    }})));
    derive.derive(&record(
        json!({"type":"event_msg","timestamp":"2026-12-31T14:59:57Z",
            "payload":{"type":"task_started","turn_id":"ours","model_context_window":1000}
        }),
    ));
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"later","model":"foreign","effort":"low"
    }})));
    derive.derive(&record(json!({"type":"event_msg","payload":{
        "type":"token_count","info":{"last_token_usage":{"input_tokens":420,
        "cached_input_tokens":100,"output_tokens":500}}
    }})));
    derive.derive(&codex_body("ours-answer"));
    let work = derive.derive(&event(
        "task_complete",
        Some("ours"),
        Some("2026-12-31T15:00:01Z"),
    ));
    assert_eq!(
        summaries(&work)[0].payload,
        "-# ⏱️ 4초 (01/01 00:00) · gpt-6.2-sol (ultra) · 📦 42%"
    );
}

#[test]
fn settled_replay_preserves_codex_context_and_bodyless_turn_until_terminal_error() {
    let source = crate::services::tui_o::shadow::SourceId {
        session_id: "codex-summary".into(),
        path: "/fixture/rollout.jsonl".into(),
        dev: 1,
        ino: 2,
    };
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    derive.enter_source(&source);
    derive.derive(&record(json!({"type":"turn_context","payload":{
        "turn_id":"ours","model":"gpt-6.2-sol"
    }})));
    let pending = derive.ready_to_certify(&source);
    derive.derive(&event("task_started", Some("ours"), None));
    let open = derive.ready_to_certify(&source);
    assert!(!derive.has_pending_parked_projection(&source.path));
    let work = derive.derive(&record(json!({"type":"event_msg","payload":{
        "type":"task_complete","turn_id":"ours","error":{"message":"quota exceeded"},
        "codex_error_info":"usage_limit_exceeded"
    }})));
    assert_eq!(pieces(&work)[0].unit_key.native_key, "ours#terminal_error");
    assert_eq!(
        [pending, open, derive.ready_to_certify(&source)],
        [false, false, true]
    );
}

#[test]
fn bodyless_codex_quota_terminal_yields_only_its_own_guidance() {
    let fixture =
        include_str!("../../../../tests/fixtures/tui_input/codex-task-complete-error.jsonl");
    let mut rows = fixture
        .lines()
        .map(|line| record(serde_json::from_str(line).unwrap()));
    let start = rows.next().unwrap();
    let foreign = rows.next().unwrap();
    let own = rows.next().unwrap();
    let next = rows.next().unwrap();
    let empty = rows.next().unwrap();
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    let source = crate::services::tui_o::shadow::SourceId {
        session_id: "codex-quota-test".into(),
        path: "/fixture/rollout.jsonl".into(),
        dev: 1,
        ino: 2,
    };
    let other = crate::services::tui_o::shadow::SourceId {
        ino: 3,
        ..source.clone()
    };
    derive.enter_source(&source);
    assert!(derive.derive(&start).is_empty());
    assert!(derive.derive(&foreign).is_empty());
    derive.enter_source(&other);
    assert!(derive.derive(&own).is_empty());
    derive.enter_source(&source);
    let work = derive.derive(&own);
    let pieces = pieces(&work);
    assert_eq!(pieces.len(), 1);
    assert_eq!(pieces[0].unit_key.native_key, "ours#terminal_error");
    assert!(
        pieces[0]
            .payload
            .contains("Codex 계정 사용량 한도에 도달했어요.")
    );
    assert!(pieces[0].payload.contains("2026-12-13 10:29:00 KST"));
    assert!(!pieces[0].payload.contains("응답 내용 없이"));
    assert!(!pieces[0].payload.contains("completion body"));
    assert!(derive.derive(&own).is_empty());
    assert!(derive.derive(&next).is_empty());
    assert!(derive.derive(&empty).is_empty());

    let mut old = enabled(ShadowProvider::Codex, inputs(None));
    old.enter_source(&source);
    assert!(old.derive_with_version(&start, 11).is_empty());
    assert!(old.derive_with_version(&own, 11).is_empty());
}

#[test]
fn collected_turn_cannot_close_a_replacement_inode_or_another_turn() {
    let lines =
        include_str!("../../../../tests/fixtures/tui_input/codex-task-complete-error.jsonl");
    let mut rows = lines
        .lines()
        .map(|line| record(serde_json::from_str(line).unwrap()));
    let (start, foreign, own) = (
        rows.next().unwrap(),
        rows.next().unwrap(),
        rows.next().unwrap(),
    );
    let source = crate::services::tui_o::shadow::SourceId {
        session_id: "ours".into(),
        path: "/fixture/rollout.jsonl".into(),
        dev: 1,
        ino: 2,
    };
    let other = crate::services::tui_o::shadow::SourceId {
        ino: 3,
        ..source.clone()
    };
    let mut seed = UnitDeriver::turn_seed(7, ShadowProvider::Codex, &source);
    seed.observe_collected_turn(
        &start,
        crate::services::tui_o::shadow::IDENTITY_VERSION,
        &mut Default::default(),
    );
    let mut derive = enabled(ShadowProvider::Codex, inputs(None));
    derive.enter_source(&other);
    derive.restore_collected_turn(&source, seed);
    assert!(derive.lacks_turn_for_error(&other, &own));
    assert!(derive.derive(&own).is_empty());
    derive.enter_source(&source);
    assert!(derive.lacks_turn_for_error(&source, &foreign));
    assert!(derive.derive(&foreign).is_empty());
    assert!(!derive.lacks_turn_for_error(&source, &own));
    assert_eq!(pieces(&derive.derive(&own)).len(), 1);
}
