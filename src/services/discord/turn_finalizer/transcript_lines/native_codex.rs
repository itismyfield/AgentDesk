use super::*;
use crate::services::agent_protocol::{StreamMessage, codex_payload_turn_id};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use crate::services::provider_stream::codex_error_result;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodexSource {
    Captured,
    Stream((u64, u64), (i64, u64)),
}

#[derive(Clone, Default)]
pub(super) struct CodexTimings {
    source: Option<CodexSource>,
    calls: HashMap<String, CallExecution>,
}

#[derive(Clone, Default)]
struct CallExecution {
    event_index: Option<usize>,
    timing: ExecutionTiming,
}

#[derive(Clone, Default)]
enum ExecutionTiming {
    #[default]
    Missing,
    Began(DateTime<Utc>),
    Paired(u64),
    Invalid,
}

impl WatcherToolState {
    pub(in crate::services::discord::turn_finalizer) fn for_native_codex_run(
        opener: Option<Value>,
    ) -> Self {
        let mut tools = Self::new();
        tools.set_provider(&ProviderKind::Codex);
        if let Some(record) = opener
            && record["type"] == "event_msg"
            && record["payload"]["type"] == "task_started"
            && tools.codex_rollout.decode(&record).is_some()
        {
            tools.bind_codex_source(Some(CodexSource::Captured));
            tools.observe_codex_opener(&record);
        }
        tools
    }

    pub(in crate::services::discord) fn set_native_codex_read_source(
        &mut self,
        file: Option<(u64, u64)>,
        epoch: (i64, u64),
    ) {
        if self.native_codex_enabled {
            self.bind_codex_source(
                file.filter(|_| epoch.0 != 0)
                    .map(|file| CodexSource::Stream(file, epoch)),
            );
        }
    }

    fn bind_codex_source(&mut self, source: Option<CodexSource>) {
        let timings = self.codex_timings.get_or_insert_with(|| {
            Box::new(CodexTimings {
                source,
                ..Default::default()
            })
        });
        if timings.source != source {
            **timings = CodexTimings::default();
        }
    }

    fn observe_codex_opener(&mut self, record: &Value) {
        if self.native_run.is_none() && self.codex_rollout.reading_started_turn() {
            self.native_run = Some(NativeRun::codex(claude_transcript_line_timestamp(record)));
            if record["type"] == "event_msg" && !synthetic(record) {
                return;
            }
        }
        if let Some(timings) = self.codex_timings.as_deref_mut() {
            *timings = CodexTimings::default();
        }
    }

    fn observe_codex_execution(&mut self, record: &Value, index: usize) {
        let Some(timings) = self.codex_timings.as_deref_mut() else {
            return;
        };
        if timings.source.is_none()
            || self.native_run.is_none()
            || synthetic(record)
            || !self.codex_rollout.reading_started_turn()
        {
            return;
        }
        let payload = &record["payload"];
        let kind = payload["type"].as_str();
        let own = codex_payload_turn_id(payload)
            .map(|id| self.codex_rollout.reading_started_turn_named(id));
        let Some(id) = payload["call_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
        else {
            return;
        };
        match (record["type"].as_str(), kind) {
            (
                Some("response_item"),
                Some("function_call" | "custom_tool_call" | "tool_search_call"),
            ) if own != Some(false) => {
                let call = timings.calls.entry(id.to_owned()).or_default();
                if call.event_index.replace(index).is_some()
                    || !self.transcript_events.get(index).is_some_and(|event| {
                        event.kind == SessionTranscriptEventKind::ToolUse
                            && event.span_id.as_deref() == Some(id)
                    })
                {
                    call.timing = ExecutionTiming::Invalid;
                }
            }
            (Some("event_msg"), Some(phase @ ("exec_command_begin" | "exec_command_end")))
                if own == Some(true) =>
            {
                let timing = &mut timings.calls.entry(id.to_owned()).or_default().timing;
                *timing = match (&*timing, phase, claude_transcript_line_timestamp(record)) {
                    (ExecutionTiming::Missing, "exec_command_begin", Some(begin)) => {
                        ExecutionTiming::Began(begin)
                    }
                    (ExecutionTiming::Began(begin), "exec_command_end", Some(end))
                        if end >= *begin =>
                    {
                        ExecutionTiming::Paired((end - *begin).num_milliseconds() as u64)
                    }
                    _ => ExecutionTiming::Invalid,
                };
            }
            _ => {}
        }
    }
}

fn synthetic(record: &Value) -> bool {
    record["synthetic"] == true || record["payload"]["synthetic"] == true
}

pub(super) fn process_native_codex_messages(
    record: &serde_json::Value,
    messages: Vec<StreamMessage>,
    state: &mut StreamLineState,
    response: &mut String,
    tools: &mut WatcherToolState,
) -> WatcherLineOutcome {
    let mut result = WatcherLineOutcome::default();
    let index = tools.transcript_events.len();
    if record["payload"]["type"] == "task_started" {
        tools.observe_codex_opener(record);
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
    tools.observe_codex_execution(record, index);
    if result.found_result
        && let Some(timings) = tools.codex_timings.take()
    {
        for call in timings.calls.into_values() {
            if let (Some(index), ExecutionTiming::Paired(ms)) = (call.event_index, call.timing) {
                tools.transcript_events[index].exec_ms = Some(ms);
            }
        }
    }
    result
}
