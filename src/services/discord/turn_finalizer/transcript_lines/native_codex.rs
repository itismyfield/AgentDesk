use super::*;
use crate::services::agent_protocol::{StreamMessage, codex_payload_turn_id};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashMap;

type CodexSource = ((u64, u64), (i64, u64));

#[derive(Clone, Default)]
pub(super) struct CodexRun {
    pub(super) opener: Option<Option<DateTime<Utc>>>,
    source: Option<CodexSource>,
    attribution_discarded: bool,
    calls: HashMap<String, CallExecution>,
}

#[derive(Clone, Default)]
struct CallExecution {
    seen_call: bool,
    event_index: Option<usize>,
    timing: ExecutionTiming,
}

#[derive(Clone, Default)]
enum ExecutionTiming {
    #[default]
    Missing,
    Began(DateTime<Utc>),
    Paired(i64),
    Invalid,
}

impl CodexRun {
    pub(super) fn restored() -> Self {
        Self {
            opener: Some(None),
            ..Self::default()
        }
    }

    fn discard_attribution(&mut self) {
        self.attribution_discarded = true;
        self.calls.clear();
    }

    fn observe<'a>(
        &mut self,
        record: &'a Value,
        reading_started_turn: bool,
        named_turn_matches: Option<bool>,
    ) -> Option<&'a str> {
        let payload = record.get("payload")?;
        let kind = payload.get("type")?.as_str()?;
        let record_type = record["type"].as_str();
        let synthetic = payload["synthetic"].as_bool() == Some(true)
            || record["synthetic"].as_bool() == Some(true);
        if !reading_started_turn {
            if self.opener.is_some() {
                self.discard_attribution();
            }
            return None;
        }
        if kind == "task_started" {
            if self.opener.is_some()
                || record_type != Some("event_msg")
                || synthetic
                || named_turn_matches != Some(true)
            {
                self.discard_attribution();
            }
            if self.opener.is_none() {
                self.opener = Some(claude_transcript_line_timestamp(record));
            }
            return None;
        }
        if synthetic || self.opener.is_none() || self.source.is_none() || self.attribution_discarded
        {
            return None;
        }
        let call_id = payload["call_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())?;
        match (record_type, kind) {
            (Some("response_item"), "function_call" | "custom_tool_call" | "tool_search_call")
                if named_turn_matches != Some(false) =>
            {
                let call = self.calls.entry(call_id.to_owned()).or_default();
                if std::mem::replace(&mut call.seen_call, true) {
                    call.timing = ExecutionTiming::Invalid;
                }
                Some(call_id)
            }
            (Some("event_msg"), "exec_command_begin" | "exec_command_end")
                if named_turn_matches == Some(true) =>
            {
                let timing = &mut self.calls.entry(call_id.to_owned()).or_default().timing;
                *timing = match (&*timing, kind, claude_transcript_line_timestamp(record)) {
                    (ExecutionTiming::Missing, "exec_command_begin", Some(begin)) => {
                        ExecutionTiming::Began(begin)
                    }
                    (ExecutionTiming::Began(begin), "exec_command_end", Some(end))
                        if end >= *begin =>
                    {
                        ExecutionTiming::Paired((end - *begin).num_milliseconds())
                    }
                    _ => ExecutionTiming::Invalid,
                };
                None
            }
            _ => None,
        }
    }

    fn apply(&self, events: &mut [SessionTranscriptEvent]) {
        for call in self.calls.values() {
            if let (Some(index), ExecutionTiming::Paired(ms)) = (call.event_index, &call.timing)
                && let Some(event) = events.get_mut(index)
            {
                event.exec_ms = Some(*ms);
            }
        }
    }
}

impl WatcherToolState {
    fn codex_run(&mut self) -> Option<&mut CodexRun> {
        match self
            .native_run
            .get_or_insert_with(|| NativeRun::Codex(CodexRun::default()))
        {
            NativeRun::Codex(run) => Some(run),
            NativeRun::Claude(_) => None,
        }
    }

    pub(in crate::services::discord) fn set_native_codex_read_source(
        &mut self,
        file: Option<(u64, u64)>,
        epoch: (i64, u64),
    ) {
        if self.native_codex_enabled
            && let Some(run) = self.codex_run()
        {
            let source = file.filter(|_| epoch.0 != 0).map(|file| (file, epoch));
            if source.is_none() || (run.source.is_some() && run.source != source) {
                run.discard_attribution();
            }
            run.source = source;
        }
    }
}

pub(super) fn process_native_codex_messages(
    record: &serde_json::Value,
    messages: Vec<StreamMessage>,
    state: &mut StreamLineState,
    response: &mut String,
    tools: &mut WatcherToolState,
) -> WatcherLineOutcome {
    let mut result = WatcherLineOutcome::default();
    let reading_started_turn = tools.codex_rollout.reading_started_turn();
    let named_turn_matches = codex_payload_turn_id(&record["payload"])
        .map(|turn| tools.codex_rollout.reading_started_turn_named(turn));
    let raw_call = tools
        .codex_run()
        .and_then(|run| run.observe(record, reading_started_turn, named_turn_matches));
    for message in messages {
        tools.summary_outcome.native(&message);
        let mut canonical_terminal_response = None;
        let mut call_event = None;
        let value = match message {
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
            } => {
                call_event = raw_call
                    .filter(|id| Some(*id) == tool_use_id.as_deref())
                    .map(|id| (id, tools.transcript_events.len()));
                serde_json::json!({
                    "type": "assistant",
                    "timestamp": tools.native_codex_call_timestamp(record),
                    "message": {"content": [{
                        "type": "tool_use", "name": name, "id": tool_use_id,
                        "input": serde_json::from_str::<serde_json::Value>(&input)
                            .unwrap_or(serde_json::Value::String(input))
                    }]}
                })
            }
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
            _ => continue,
        };
        let mut normalized = format!("{value}\n");
        let outcome = process_watcher_lines(&mut normalized, state, response, tools);
        if let Some((id, index)) = call_event
            && tools.transcript_events.get(index).is_some_and(|event| {
                event.kind == SessionTranscriptEventKind::ToolUse
                    && event.span_id.as_deref() == Some(id)
            })
            && let Some(call) = tools.codex_run().and_then(|run| run.calls.get_mut(id))
        {
            call.event_index = Some(index);
        }
        if let Some(canonical) = canonical_terminal_response {
            *response = canonical;
        }
        result.assistant_text_seen |= outcome.assistant_text_seen;
        if outcome.found_result {
            result.found_result = true;
            result.terminal_kind = outcome.terminal_kind;
        }
    }
    if result.found_result
        && let Some(NativeRun::Codex(run)) = &tools.native_run
    {
        run.apply(&mut tools.transcript_events);
    }
    result
}
