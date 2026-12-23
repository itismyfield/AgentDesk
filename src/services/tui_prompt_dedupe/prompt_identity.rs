use super::*;

pub fn extract_prompt_id_from_hook_payload(payload: &Value) -> Option<String> {
    non_empty_str(payload.get("prompt_id"))
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Ages the content and uuid records while preserving other keys' ages.
#[cfg(any(test, feature = "test-support"))]
pub fn age_observed_prompt_records_for_tests(
    provider: &str,
    tmux_session_name: &str,
    by: Duration,
) {
    let key = PromptKey::new(provider, tmux_session_name);
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state.aged_stamp_for_tests(by);
    for entry in state
        .recent_observed_by_tmux
        .entry(key.clone())
        .or_default()
    {
        entry.recorded_at -= by;
    }
    for entry in state.relayed_entry_ids_by_tmux.entry(key).or_default() {
        entry.recorded_at -= by;
    }
}

#[cfg(test)]
#[path = "prompt_identity_tests.rs"]
mod tests;
