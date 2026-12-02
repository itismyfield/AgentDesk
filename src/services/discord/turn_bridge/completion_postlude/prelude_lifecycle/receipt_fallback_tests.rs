use super::tests::fixture;
use super::*;

pub(super) fn indeterminate_cases(state: &InflightTurnState) -> Vec<InflightTurnState> {
    let mut cases = Vec::new();
    let mut changed = state.clone();
    changed.started_at = "unparseable".into();
    cases.push(changed);
    let mut changed = state.clone();
    changed.output_path = None;
    cases.push(changed);
    let mut changed = state.clone();
    changed.turn_start_offset = None;
    cases.push(changed);
    let mut changed = state.clone();
    changed.output_path = Some(format!("{}.missing", state.output_path.as_ref().unwrap()));
    cases.push(changed);
    let mut changed = state.clone();
    changed.turn_start_offset = Some(u64::MAX);
    cases.push(changed);
    let mut changed = state.clone();
    let mut context =
        RetryPromptContext::decode(changed.followup_reply_context.as_deref()).unwrap();
    context.expected_prompt = None;
    changed.followup_reply_context = context.encode();
    cases.push(changed);
    cases
}

#[test]
fn indeterminate_receipt_uses_normal_completion_but_negative_evidence_does_not() {
    let (_root, state) = fixture("exact prompt");
    for changed in indeterminate_cases(&state) {
        assert!(
            input_receipt(&changed).is_err(),
            "INDETERMINATE_RECEIPT_IS_DISTINCT"
        );
        assert!(
            confirmed_input(&changed),
            "INDETERMINATE_NORMAL_COMPLETION_FALLBACK"
        );
    }
    let wrong = serde_json::json!({"type":"user", "timestamp":chrono::Utc::now().to_rfc3339(), "message":{"content":"other prompt"}});
    std::fs::write(state.output_path.as_ref().unwrap(), format!("{wrong}\n")).unwrap();
    assert_eq!(
        input_receipt(&state),
        Ok(false),
        "NEGATIVE_EVIDENCE_IS_NOT_FALLBACK"
    );
    assert!(
        !confirmed_input(&state),
        "NEGATIVE_EVIDENCE_IS_NOT_FALLBACK"
    );
}
