use super::*;
use serde_json::json;

fn final_answer_in(turn_id: &str, provider: Option<&str>, events: &Value) -> Option<FinalAnswer> {
    (provider == Some("antigravity"))
        .then(|| project_terminal_event(turn_id, events))
        .flatten()?
        .answer
}

#[test]
fn a_start_origin_lands_on_the_metadata_path_the_execution_reads() {
    let placed = start_metadata_with_origin(Some(json!({"routine_id": "r"})), Some(" G-1 "))
        .unwrap()
        .unwrap();
    assert_eq!(placed["routine_id"], "r", "existing metadata is kept");
    assert_eq!(metadata_origin_id(Some(&placed)).as_deref(), Some("G-1"));
    let fresh = start_metadata_with_origin(None, Some("G-2")).unwrap();
    assert_eq!(metadata_origin_id(fresh.as_ref()).as_deref(), Some("G-2"));
}

#[test]
fn a_blank_origin_leaves_the_metadata_untouched() {
    let metadata = Some(json!({"silent": true}));
    for blank in [None, Some(""), Some("   ")] {
        assert_eq!(
            start_metadata_with_origin(metadata.clone(), blank).unwrap(),
            metadata
        );
    }
    assert_eq!(start_metadata_with_origin(None, None).unwrap(), None);
}

#[test]
fn an_origin_the_contract_cannot_carry_is_refused() {
    let long = "x".repeat(MAX_ORIGIN_ID_LEN + 1);
    let edge = "x".repeat(MAX_ORIGIN_ID_LEN);
    assert_eq!(
        start_metadata_with_origin(None, Some(&long)),
        Err("origin_id_too_long")
    );
    assert!(start_metadata_with_origin(None, Some(&edge)).is_ok());
    let other = json!({"human_input": {"origin_id": "G-other"}});
    assert_eq!(
        start_metadata_with_origin(Some(other.clone()), Some("G-1")),
        Err("origin_id_conflict")
    );
    assert!(start_metadata_with_origin(Some(other), Some("G-other")).is_ok());
    for shape in [json!("text"), json!({"human_input": 3})] {
        assert_eq!(
            start_metadata_with_origin(Some(shape), Some("G-1")),
            Err("metadata_not_object")
        );
    }
}

#[test]
fn only_a_carried_origin_names_one() {
    for metadata in [
        None,
        Some(json!({})),
        Some(json!({"human_input": {"origin_id": "  "}})),
        Some(json!({"human_input": {"origin_id": 7}})),
        Some(json!({"origin_id": "top-level is not the contract"})),
    ] {
        assert_eq!(metadata_origin_id(metadata.as_ref()), None, "{metadata:?}");
    }
}

/// The contract's bound is 256 bytes on both the start body and the metadata it carries; the
/// literals pin it independently of the constant.
#[test]
fn an_origin_of_256_bytes_is_carried_and_257_is_refused() {
    let edge = "x".repeat(256);
    let over = "x".repeat(257);
    let placed = start_metadata_with_origin(None, Some(&edge)).unwrap();
    assert_eq!(metadata_origin_id(placed.as_ref()), Some(edge.clone()));
    assert_eq!(
        start_metadata_with_origin(None, Some(&over)),
        Err("origin_id_too_long")
    );
    let carried = json!({"human_input": {"origin_id": over}});
    assert_eq!(metadata_origin_id(Some(&carried)), None);
}

#[test]
fn only_a_single_verified_result_record_is_a_final_answer() {
    let result = |content: &str| json!({"kind": "result", "content": content, "status": "success"});
    let note = json!({"kind": "assistant", "content": "progress"});
    let read =
        |provider: Option<&str>, events: Value| final_answer_in("discord:1:2", provider, &events);
    assert_eq!(
        read(Some("antigravity"), json!([note, result("done")])),
        Some(FinalAnswer {
            text: "done".into(),
            boundary: json!({"turn_id": "discord:1:2", "result_event_index": 1}),
            source: "agy_terminal_result",
        })
    );
    for (provider, events) in [
        (Some("claude"), json!([result("done")])),
        (Some("codex"), json!([result("done")])),
        (None, json!([result("done")])),
        (Some("antigravity"), json!([note])),
        (Some("antigravity"), json!([result("one"), result("two")])),
        (Some("antigravity"), json!([result("   ")])),
        (
            Some("antigravity"),
            json!([{"kind": "result", "content": "x", "is_error": true}]),
        ),
        (Some("antigravity"), json!({"kind": "result"})),
    ] {
        assert_eq!(
            read(provider, events.clone()),
            None,
            "{provider:?} {events}"
        );
    }
}

#[test]
fn worker_result_comes_only_from_the_single_terminal_record() {
    let data = |status| {
        json!({
            "version": 1, "status": status, "summary": "작업 확인",
            "artifacts": [{"kind": "commit", "ref": "abc123", "label": "증거"}],
            "verification": [{"label": "단위 시험", "outcome": "not_run", "ref": null}],
            "unresolved": ["진행 필요"],
            "human_action": {"one_action": "검토", "tried": ["읽기"]}
        })
    };
    let terminal = |body, structured| {
        json!({
            "kind": "result", "status": "success", "content": body, "worker_result_v1": structured
        })
    };
    let projected = |events| project_terminal_event("discord:1:2", &events).unwrap();
    for status in ["success", "partial", "failed", "blocked"] {
        let projection = projected(json!([
            {"kind": "thinking", "worker_result_v1": data("success")},
            {"kind": "tool_result", "worker_result_v1": data("success")},
            terminal("answer", data(status))
        ]));
        assert_eq!(projection.answer_state, AnswerState::Verified);
        assert_eq!(projection.answer.unwrap().text, "answer");
        assert_eq!(
            serde_json::to_value(&projection.worker_result).unwrap(),
            data(status)
        );
    }

    let ordinary = projected(json!([
        {"kind": "assistant", "worker_result_v1": data("success")},
        terminal("ordinary", Value::Null)
    ]));
    assert_eq!(ordinary.worker_result.status, WorkerStatus::Unreported);

    let partial = projected(json!([{"kind":"result","status":"partial","content":"partial"}]));
    assert_eq!(partial.worker_result.status, WorkerStatus::Partial);
    let no_reply = projected(json!([{"kind":"result","status":"no_reply","content":"NO_REPLY"}]));
    assert_eq!(no_reply.answer_state, AnswerState::Unavailable);
    assert!(no_reply.answer.is_none());

    let mut excessive = data("blocked");
    excessive["unresolved"] = json!(vec!["x"; 13]);
    assert_eq!(
        projected(json!([terminal("exact answer", excessive)]))
            .worker_result
            .status,
        WorkerStatus::Unreported
    );
    let mut invalid = data("partial");
    invalid["version"] = 2.into();
    assert_eq!(
        projected(json!([terminal("exact answer", invalid)]))
            .worker_result
            .status,
        WorkerStatus::Unreported
    );
    let envelope =
        json!({"final_answer_text":"answer from envelope","worker_result_v1":data("blocked")})
            .to_string();
    let projection = projected(json!([terminal(envelope.as_str(), Value::Null)]));
    assert_eq!(projection.answer.unwrap().text, "answer from envelope");
    assert_eq!(projection.worker_result.status, WorkerStatus::Blocked);
    let malformed_envelope =
        json!({"final_answer_text":"not an exact answer", "worker_result_v1":{"version":7}})
            .to_string();
    assert!(
        project_terminal_event(
            "discord:1:2",
            &json!([terminal(malformed_envelope.as_str(), Value::Null)])
        )
        .is_none()
    );
    let recovered = projected(json!([{
        "kind":"result", "status":"success", "content":"verified", "result_event_index":17
    }]));
    assert_eq!(
        recovered.answer.unwrap().boundary,
        json!({
            "turn_id":"discord:1:2", "result_event_index":17
        })
    );
}
