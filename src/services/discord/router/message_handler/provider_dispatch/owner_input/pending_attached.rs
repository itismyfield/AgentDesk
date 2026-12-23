use crate::services::claude_tui::owner_input::Lineage;
use serde_json::Value;

pub(in crate::services::discord::router::message_handler::provider_dispatch) fn admits(
    wanted: &Lineage,
    lineage: &Lineage,
    attempt: &Value,
    target: &Value,
    owner: Option<&str>,
) -> bool {
    let owns = owner.is_some_and(|owner| target["owner"].as_str() == Some(owner));
    match (wanted, lineage) {
        (Lineage::Created | Lineage::Existing, Lineage::PendingAttached { nonce }) => {
            attempt["provider"] == "claude"
                && owns
                && target["execution_nonce"].as_str() == Some(nonce.as_str())
        }
        (Lineage::Existing, Lineage::Replaced { previous_nonce }) => {
            let previous = &attempt["target"];
            attempt["provider"] == "codex"
                && owns
                && previous["host"].is_string()
                && previous["host"] == target["host"]
                && previous["owner"] == target["owner"]
                && previous["root"].is_string()
                && previous["root"] == target["root"]
                && previous["execution_nonce"].as_str() == Some(previous_nonce.as_str())
                && target["execution_nonce"]
                    .as_str()
                    .is_some_and(|new| !new.is_empty() && new != previous_nonce.as_str())
        }
        _ => wanted == lineage,
    }
}
