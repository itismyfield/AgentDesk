use super::*;

pub(super) fn fixture(prompt: &str) -> (tempfile::TempDir, InflightTurnState) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        731_430,
        None,
        77,
        731_431,
        731_432,
        "raw".into(),
        None,
        None,
        Some(path.to_string_lossy().into_owned()),
        None,
        0,
    );
    state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    state.followup_reply_context = Some(format!(
        "\u{1e}agentdesk.retry-prompt.v1\n{}",
        serde_json::json!({
            "version": 1, "legacy_rendered": false, "raw": null,
            "selected": {"recovery": null, "wip": null},
            "expected_prompt": prompt,
        })
    ));
    (root, state)
}

#[test]
fn native_receipt_requires_current_offset_complete_line_and_exact_folded_bytes() {
    let (_root, mut state) = fixture("[User: Alice (ID: 77)]\nbody\r\n");
    let prompt = RetryPromptContext::decode(state.followup_reply_context.as_deref())
        .unwrap()
        .expected_prompt
        .unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let record = serde_json::json!({"type":"user", "timestamp":now, "uuid":"same-attempt", "message":{"role":"user", "content":[{"type":"text", "text":prompt}]}});
    let line = format!("{record}\n");
    let path = state.output_path.as_ref().unwrap().clone();
    std::fs::write(&path, line.trim_end_matches('\n')).unwrap();
    assert!(
        !confirmed_input(&state),
        "PARTIAL_NATIVE_RECORD_IS_NOT_RECEIPT"
    );
    std::fs::write(&path, &line).unwrap();
    assert!(confirmed_input(&state), "PRODUCTION_STARTED_AT_RECEIPT");
    assert_eq!(
        input_receipt(&state),
        Ok(true),
        "PRODUCTION_STARTED_AT_RECEIPT"
    );
    state.turn_start_offset = Some(line.len() as u64);
    assert!(
        !confirmed_input(&state),
        "PRIOR_ATTEMPT_RECORD_IS_NOT_RECEIPT"
    );
    state.turn_start_offset = Some(0);
    let folded =
        format!("\n\n<pasted_content id=\"a1b2\">\n{prompt}\n</pasted_content id=\"a1b2\">\n");
    let record = serde_json::json!({"type":"user", "timestamp":now, "message":{"content":folded}});
    std::fs::write(&path, format!("{record}\n")).unwrap();
    assert!(confirmed_input(&state), "MEASURED_FOLDED_PASTE_EXACT_BYTES");
}
