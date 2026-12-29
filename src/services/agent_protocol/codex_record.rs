use serde_json::Value;

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub fn codex_payload_turn_id(payload: &Value) -> Option<&str> {
    let turn_id = payload.get("turn_id").and_then(Value::as_str)?;
    (!turn_id.trim().is_empty()).then_some(turn_id)
}

pub fn records_activity(record: &Value, turn: &str) -> bool {
    let Some(payload) = record.get("payload") else {
        return false;
    };
    if codex_payload_turn_id(payload).is_some_and(|named| named != turn)
        || payload
            .pointer("/internal_chat_message_metadata_passthrough/turn_id")
            .and_then(Value::as_str)
            .filter(|named| !named.is_empty())
            .is_some_and(|named| named != turn)
        || payload["synthetic"].as_bool() == Some(true)
    {
        return false;
    }
    matches!(
        (text(record, "type"), text(payload, "type")),
        (Some("response_item" | "turn_context" | "compacted"), _)
            | (
                Some("event_msg"),
                Some(
                    "agent_message"
                        | "agent_reasoning"
                        | "agent_reasoning_raw_content"
                        | "user_message"
                        | "item_started"
                        | "item_completed"
                        | "exec_command_begin"
                        | "exec_command_end"
                        | "exec_command_output_delta"
                        | "mcp_tool_call_begin"
                        | "mcp_tool_call_end"
                        | "patch_apply_begin"
                        | "patch_apply_end"
                        | "web_search_begin"
                        | "web_search_end",
                ),
            )
    )
}

pub(crate) fn user_input(record: &Value) -> Option<(String, Option<String>)> {
    let payload = record.get("payload")?;
    let joined = |content: &Value| -> String {
        let blocks = content.as_array().into_iter().flatten();
        let texts = blocks.filter_map(|block| text(block, "text"));
        texts.collect::<Vec<_>>().join("\n")
    };
    match (text(record, "type")?, text(payload, "type")?) {
        ("response_item", "message") if text(payload, "role") == Some("user") => {
            let meta = payload.get("internal_chat_message_metadata_passthrough");
            let turn = meta.and_then(|meta| text(meta, "turn_id"));
            Some((joined(payload.get("content")?), turn.map(str::to_string)))
        }
        ("event_msg", "item_completed") => {
            let item = payload.get("item")?;
            if text(item, "type")? != "UserMessage" {
                return None;
            }
            let turn = text(payload, "turn_id").map(str::to_string);
            Some((joined(item.get("content")?), turn))
        }
        _ => None,
    }
}
