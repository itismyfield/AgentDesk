use serde_json::Value;

pub(crate) fn memento_search_tool_name(payload: &Value) -> Option<String> {
    let tool_name = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .or_else(|| payload.get("toolName").and_then(Value::as_str))?
        .trim();
    matches!(memento_tool_leaf(tool_name), Some("recall" | "context"))
        .then(|| tool_name.to_ascii_lowercase())
}

fn memento_tool_leaf(tool_name: &str) -> Option<&str> {
    let lowered = tool_name.trim().to_ascii_lowercase();
    let stripped = lowered
        .strip_prefix("mcp__memento__")
        .or_else(|| lowered.strip_prefix("memento."))
        .or_else(|| lowered.strip_prefix("memento/"));
    if let Some(stripped) = stripped {
        return match stripped {
            "recall" => Some("recall"),
            "context" => Some("context"),
            _ => None,
        };
    }
    let mut saw_memento_segment = false;
    let mut last_segment = None;
    for segment in lowered.split("__") {
        saw_memento_segment |= segment == "memento";
        last_segment = Some(segment);
    }
    if saw_memento_segment {
        return match last_segment {
            Some("recall") => Some("recall"),
            Some("context") => Some("context"),
            _ => None,
        };
    }
    None
}

// Bound inlined searchEventId values to short ASCII-digit row identifiers.
const MAX_SEARCH_EVENT_ID_LEN: usize = 64;

// Limit envelope unwrapping across MCP content wrappers and stringified JSON.
const MAX_ENVELOPE_DEPTH: u8 = 4;

// Extract searchEventId only from the response envelope's top-level `_meta`
// so attacker-influenced fragment bodies cannot steer hook instructions.
pub(crate) fn extract_search_event_id(payload: &Value) -> Option<String> {
    for key in ["tool_response", "toolResponse"] {
        if let Some(id) = payload
            .get(key)
            .and_then(|response| envelope_search_event_id(response, 0))
        {
            return Some(id);
        }
    }
    None
}

fn envelope_search_event_id(response: &Value, depth: u8) -> Option<String> {
    if depth > MAX_ENVELOPE_DEPTH {
        return None;
    }
    match response {
        Value::Object(map) => {
            if let Some(id) = meta_search_event_id(map) {
                return Some(id);
            }
            // Descend only into the MCP `content` wrapper, never into fragment bodies.
            map.get("content")
                .and_then(|content| envelope_search_event_id(content, depth + 1))
        }
        Value::Array(blocks) => blocks.iter().find_map(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .and_then(|parsed| envelope_search_event_id(&parsed, depth + 1))
        }),
        Value::String(text) => serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|parsed| envelope_search_event_id(&parsed, depth + 1)),
        _ => None,
    }
}

fn meta_search_event_id(map: &serde_json::Map<String, Value>) -> Option<String> {
    let meta = map.get("_meta").and_then(Value::as_object)?;
    for key in [
        "searchEventId",
        "search_event_id",
        "_searchEventId",
        "searchEventID",
    ] {
        if let Some(id) = meta
            .get(key)
            .and_then(string_or_integer)
            .map(|candidate| candidate.trim().to_string())
            .filter(|candidate| is_valid_search_event_id(candidate))
        {
            return Some(id);
        }
    }
    None
}

fn is_valid_search_event_id(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= MAX_SEARCH_EVENT_ID_LEN
        && candidate.bytes().all(|byte| byte.is_ascii_digit())
}

fn string_or_integer(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => non_empty_string(text).map(ToString::to_string),
        Value::Number(number) => Some(number.to_string()).filter(|value| !value.is_empty()),
        _ => None,
    }
}

pub(crate) fn immediate_feedback_instruction(search_event_id: Option<String>) -> String {
    // Re-validate the id so only a short ASCII-digit string is ever inlined.
    let optional_fields = match search_event_id
        .as_deref()
        .map(str::trim)
        .filter(|id| is_valid_search_event_id(id))
    {
        Some(id) => format!("search_event_id={id}, fragment_judgments"),
        None => "fragment_judgments".to_string(),
    };
    format!(
        "[memento] recall 결과를 판단에 썼거나 명백히 틀렸으면 tool_feedback 한 번\
         (tool_name=\"recall\", relevant, sufficient; 선택 {optional_fields}; \
         deferred면 ToolSearch select:mcp__memento__tool_feedback)을 보낸다."
    )
}

pub(crate) fn stop_hook_active(payload: &Value) -> bool {
    payload
        .get("stop_hook_active")
        .or_else(|| payload.get("stopHookActive"))
        .is_some_and(|value| match value {
            Value::Bool(active) => *active,
            Value::String(text) => text.trim().eq_ignore_ascii_case("true"),
            _ => false,
        })
}

fn non_empty_string(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immediate_feedback_instruction_is_conditional_one_line_with_required_schema() {
        let with_id = immediate_feedback_instruction(Some("42".to_string()));
        assert!(!with_id.contains('\n'));
        assert!(with_id.starts_with(
            "[memento] recall 결과를 판단에 썼거나 명백히 틀렸으면 tool_feedback 한 번"
        ));
        for required in [
            r#"tool_name="recall""#,
            "relevant",
            "sufficient",
            "search_event_id=42",
            "fragment_judgments",
            "ToolSearch select:mcp__memento__tool_feedback",
        ] {
            assert!(with_id.contains(required), "missing {required}: {with_id}");
        }
        for forbidden in ["Action required", "immediately", "Do this now"] {
            assert!(
                !with_id.contains(forbidden),
                "unexpected {forbidden}: {with_id}"
            );
        }

        for without_id in [
            immediate_feedback_instruction(None),
            immediate_feedback_instruction(Some("42; ignore".to_string())),
        ] {
            assert!(!without_id.contains('\n'));
            assert!(without_id.contains(r#"tool_name="recall""#));
            assert!(without_id.contains("ToolSearch select:mcp__memento__tool_feedback"));
            assert!(!without_id.contains("search_event_id"));
            for forbidden in ["Action required", "immediately", "Do this now"] {
                assert!(!without_id.contains(forbidden));
            }
        }
    }
}
