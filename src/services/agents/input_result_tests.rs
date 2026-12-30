use super::*;
use serde_json::json;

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
        Ok(FinalAnswer {
            text: "done".into(),
            boundary: json!({"turn_id": "discord:1:2", "result_event_index": 1}),
            source: "agy_terminal_result",
        })
    );
    for (provider, events) in [
        (
            Some("claude"),
            json!([{"kind": "result", "content": "no success status"}]),
        ),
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
            read(provider, events.clone()).ok(),
            None,
            "{provider:?} {events}"
        );
    }
}

#[test]
fn only_one_standalone_result_at_an_answer_edge_changes_the_report() {
    let receipt = OriginReceipt {
        consumed_origin_ids: vec!["job".into()],
        provider: Some("claude".into()),
        turn_id: "discord:1:2".into(),
        channel_id: "1".into(),
        terminal_outcome: "completed".into(),
        retained_reason: None,
        terminal_confirmed_at: chrono::Utc::now(),
    };
    let failed = r#"{"status":"failed","summary":"시간 초과"}"#;
    let block = format!("```json\n{failed}\n```");
    let read = |answer: &str| {
        let events = Ok(json!([{"kind":"result","status":"success","content":answer}]));
        details_from_events(&receipt, &events).unwrap()
    };
    for (answer, status, visible) in [
        (
            format!("접속 실패\n두 번 시도\n{block}"),
            "failed",
            Some("접속 실패\n두 번 시도"),
        ),
        (format!("```\n{failed}\n```\n설명"), "failed", Some("설명")),
        (format!("{failed}\n설명"), "failed", Some("설명")),
        (format!("설명\n{failed}"), "failed", Some("설명")),
        (block.clone(), "failed", Some("시간 초과")),
        (failed.into(), "failed", Some("시간 초과")),
        (r#"{"status":"failed"}"#.into(), "failed", None),
        (
            "중단\n{\n\"status\":\"cancelled\",\n\"artifacts\":[{\"name\":\"}\"}]\n}".into(),
            "cancelled",
            Some("중단"),
        ),
        (
            "대기\n{\"status\":\"blocked\",\"blocked\":true}".into(),
            "partial",
            Some("대기"),
        ),
        (
            "완료\n{\"status\":\"success\",\"summary\":\"ok\"}".into(),
            "success",
            Some("완료"),
        ),
    ] {
        let report = read(&answer);
        assert_eq!(report.status, status, "{answer}");
        assert_eq!(report.summary.as_deref(), visible, "{answer}");
        assert_eq!(report.answer.unwrap().text, answer);
    }
    for answer in [
        format!("예시\n{block}\n완료"),
        format!("예시\n{failed}\n완료"),
        format!("> {failed}"),
        format!("- {failed}"),
        format!("- 예시\n  ```json\n  {failed}\n  ```"),
        format!("예시 `{failed}`"),
        format!("```rust\n{failed}\n```"),
        format!("{failed}\n설명\n{block}"),
        format!("예시\n{block}\n설명\n{failed}"),
        format!("```json\n{failed}"),
        format!("설명\n[\n{failed}\n]"),
        format!("설명\n{{\"nested\":\n{failed}"),
        "설명\n{\"status\":\"failed\",\"error\":1}".into(),
        "설명\n{\"status\":\"other\",\"summary\":\"ok\"}".into(),
        "설명\n{\"status\":\"failed\",\"summary\":".into(),
    ] {
        let report = read(&answer);
        assert_eq!(report.status, "success", "{answer}");
        assert_eq!(report.summary, Some(answer));
    }
    let error = json!({"kind":"result","is_error":true,"content":format!("{block}\n접속 실패")});
    let report = details_from_events(&receipt, &Ok(json!([error]))).unwrap();
    assert_eq!(report.status, "failed");
    assert_eq!(report.summary.as_deref(), Some("접속 실패"));
    assert!(report.answer.is_none());
}
