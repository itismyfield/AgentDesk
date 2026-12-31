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
                        | "agent_message_delta"
                        | "agent_reasoning"
                        | "agent_reasoning_delta"
                        | "agent_reasoning_raw_content"
                        | "agent_reasoning_raw_content_delta"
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

#[derive(Default)]
pub(crate) struct Generation {
    calls: std::collections::HashSet<String>,
    last: usize,
    pub(crate) stopped_from: Option<usize>,
}

impl Generation {
    pub(crate) fn observe(&mut self, record: &Value, turn: &str, inputs: usize) {
        let p = &record["payload"];
        let kind = text(p, "type").unwrap_or_default();
        if record["type"] == "event_msg"
            && kind == "turn_aborted"
            && codex_payload_turn_id(p) == Some(turn)
        {
            self.stopped_from = Some(self.last);
            return;
        }
        if !records_activity(record, turn) {
            return;
        }
        let item = &p["item"];
        let started = match (text(record, "type"), kind) {
            (Some("response_item"), "message") if p["role"] != "assistant" => return,
            (Some("response_item"), k) => !k.ends_with("_output"),
            (_, "item_started" | "item_completed") => match text(item, "type") {
                Some("UserMessage" | "EnteredReviewMode" | "ExitedReviewMode") => return,
                Some("AgentMessage" | "Reasoning" | "Plan") => {
                    self.last = inputs;
                    return;
                }
                _ => kind == "item_started",
            },
            (_, "user_message") | (Some("turn_context"), _) => return,
            _ => !kind.ends_with("_end") && kind != "exec_command_output_delta",
        };
        let id = text(p, "call_id")
            .or_else(|| text(item, "id"))
            .filter(|id| !id.is_empty());
        if id.is_some_and(|id| self.calls.contains(id)) {
            return;
        }
        if started {
            self.calls.extend(id.map(str::to_owned));
        }
        self.last = inputs;
    }
}
