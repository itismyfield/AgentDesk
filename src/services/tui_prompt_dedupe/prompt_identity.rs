use super::*;

pub fn extract_prompt_id_from_hook_payload(payload: &Value) -> Option<String> {
    crate::services::tui_input::first_nonempty_str(payload, &["prompt_id"])
}

#[cfg(test)]
#[path = "prompt_identity_tests.rs"]
mod tests;
