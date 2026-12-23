use super::*;
use crate::services::agent_protocol::StreamMessage;
use crate::services::provider_stream::codex_error_result;

const MAX_ITEM_SPANS: usize = 512;

/// A finished command or MCP call of this run's turn, without its text: the enclosing call has it.
/// A `Task`, because a tool event after the answer makes `headless_final_message` refuse the answer.
fn completed_item_span(
    record: &serde_json::Value,
    tools: &WatcherToolState,
) -> Option<SessionTranscriptEvent> {
    let payload = &record["payload"];
    let kind = payload["item"]["type"].as_str()?;
    if payload["type"] != "item_completed"
        || !matches!(kind, "CommandExecution" | "McpToolCall")
        || !tools.codex_rollout.names_started_turn(payload)
    {
        return None;
    }
    let started = payload["started_at_ms"].as_i64()?;
    let ran = payload["completed_at_ms"].as_i64()?.checked_sub(started)?;
    // A turn restored after a restart no longer knows when it began.
    let turn_started = tools.native_run.as_ref()?.started_at;
    let offset_ms = turn_started.map(|at| started.saturating_sub(at.timestamp_millis()));
    let spans = tools.transcript_events.iter();
    let spans = spans.filter(|event| event.kind == SessionTranscriptEventKind::Task);
    if offset_ms.is_some_and(|ms| ms < 0) || spans.count() >= MAX_ITEM_SPANS {
        return None;
    }
    Some(SessionTranscriptEvent {
        tool_name: Some(kind.to_owned()),
        span_id: Some(payload["item"]["id"].as_str()?.to_owned()),
        offset_ms,
        exec_ms: Some(u64::try_from(ran).ok()?),
        ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Task)
    })
}

pub(super) fn process_native_codex_messages(
    record: &serde_json::Value,
    messages: Vec<StreamMessage>,
    state: &mut StreamLineState,
    response: &mut String,
    tools: &mut WatcherToolState,
) -> WatcherLineOutcome {
    let mut result = WatcherLineOutcome::default();
    tools.observe_native_codex_run(record);
    if let Some(span) = completed_item_span(record, tools) {
        SessionTranscriptEvent::append(&mut tools.transcript_events, span);
    }
    for message in messages {
        tools.summary_outcome.native(&message);
        let mut canonical_terminal_response = None;
        let mut value = match message {
            StreamMessage::Init { session_id, .. } => {
                state.last_session_id = Some(session_id);
                continue;
            }
            StreamMessage::Text { content } => serde_json::json!({
                "type": "content_block_delta", "delta": {"text": content}
            }),
            StreamMessage::ToolUse {
                name,
                input,
                tool_use_id,
            } => serde_json::json!({
                "type": "assistant",
                "timestamp": tools.native_codex_call_timestamp(record),
                "message": {"content": [{
                    "type": "tool_use", "name": name, "id": tool_use_id,
                    "input": serde_json::from_str::<serde_json::Value>(&input)
                        .unwrap_or(serde_json::Value::String(input))
                }]}
            }),
            StreamMessage::ToolResult {
                content,
                is_error,
                tool_use_id,
            } => serde_json::json!({
                "type": "user", "message": {"content": [{
                    "type": "tool_result", "content": content,
                    "is_error": is_error, "tool_use_id": tool_use_id
                }]}
            }),
            StreamMessage::Thinking { .. } => serde_json::json!({
                "type": "assistant", "message": {"content": [{"type": "thinking"}]}
            }),
            StreamMessage::StatusUpdate {
                model,
                input_tokens,
                cache_create_tokens,
                cache_read_tokens,
                output_tokens,
                ..
            } => {
                if model.is_some() {
                    state.last_model = model;
                }
                if let Some(tokens) = input_tokens {
                    state.accum_input_tokens = tokens;
                }
                if let Some(tokens) = cache_create_tokens {
                    state.accum_cache_create_tokens = tokens;
                }
                if let Some(tokens) = cache_read_tokens {
                    state.accum_cache_read_tokens = tokens;
                }
                if let Some(tokens) = output_tokens {
                    state.accum_output_tokens = tokens;
                }
                continue;
            }
            StreamMessage::Done { result, session_id } => {
                canonical_terminal_response = Some(result.clone());
                serde_json::json!({"type": "result", "result": result, "session_id": session_id})
            }
            StreamMessage::Error {
                message, stderr, ..
            } => codex_error_result(message, &stderr),
            _ => continue,
        };
        if value["type"] == "result"
            && let Some(model) = tools.codex_rollout.completed_model()
        {
            value["model"] = serde_json::Value::String(model.to_owned());
        }
        let mut normalized = format!("{value}\n");
        let outcome = process_watcher_lines(&mut normalized, state, response, tools);
        if let Some(canonical) = canonical_terminal_response {
            *response = canonical;
        }
        result.assistant_text_seen |= outcome.assistant_text_seen;
        if outcome.found_result {
            result.found_result = true;
            result.terminal_kind = outcome.terminal_kind;
        }
    }
    result
}
