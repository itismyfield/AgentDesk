use super::*;
use crate::domain::tool_summary::{safe_section, safe_tool_summary};
use crate::services::agent_protocol::StreamMessage;
use crate::services::chat::subagent_events::read_complete_lines;
use crate::services::provider_stream::codex_error_result;
use adk_runtime::services::tui_task_card::{BACKGROUND_COMMAND, BACKGROUND_COMMAND_LABEL};
use std::collections::HashSet;
use std::path::Path;

const MAX_ITEM_SPANS: usize = 512;
const OUTPUT_TAIL_LINES: usize = 8;

pub struct BackgroundCompletion {
    pub item_id: String,
    pub notification: String,
}

pub struct BackgroundCommandTail {
    offset: u64,
    post_from: u64,
    completed_since_ms: i64,
    closed_turns: HashSet<String>,
}

impl BackgroundCommandTail {
    pub fn new(post_from: u64, completed_since_ms: i64) -> Self {
        Self {
            offset: 0,
            post_from,
            completed_since_ms,
            closed_turns: HashSet::new(),
        }
    }

    pub fn read_new(
        mut self,
        rollout: &Path,
    ) -> std::io::Result<(Self, Vec<BackgroundCompletion>)> {
        let file = std::fs::File::open(rollout)?;
        let len = file.metadata()?.len();
        if len < self.offset {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        let mut found = Vec::new();
        if len > self.offset {
            self.offset = read_complete_lines(file, self.offset, u64::MAX, |at, line| {
                found.extend(self.observe(at, line));
            })?;
        }
        Ok((self, found))
    }

    fn observe(&mut self, at: u64, line: &str) -> Option<BackgroundCompletion> {
        if !line.contains("task_complete") && !line.contains("CommandExecution") {
            return None;
        }
        let record: serde_json::Value = serde_json::from_str(line).ok()?;
        let payload = &record["payload"];
        let turn = tool_id(&payload["turn_id"])?;
        match (record["type"].as_str()?, payload["type"].as_str()?) {
            ("event_msg", "task_complete") => {
                self.closed_turns.insert(turn.to_owned());
                None
            }
            ("event_msg", "item_completed")
                if at >= self.post_from && self.closed_turns.contains(turn) =>
            {
                background_completion(payload, self.completed_since_ms)
            }
            _ => None,
        }
    }
}

fn background_completion(
    payload: &serde_json::Value,
    completed_since_ms: i64,
) -> Option<BackgroundCompletion> {
    let item = &payload["item"];
    let completed = payload["completed_at_ms"].as_i64()?;
    if item["type"] != "CommandExecution" || completed < completed_since_ms {
        return None;
    }
    let item_id = tool_id(&item["id"])?;
    let exit = item["exit_code"].as_i64();
    let (status, ending) = match exit {
        Some(0) => ("completed", "completed (exit code 0)".to_owned()),
        Some(code) => ("failed", format!("failed with exit code {code}")),
        None => ("failed", "failed".to_owned()),
    };
    let output = safe_section(item["aggregated_output"].as_str().unwrap_or_default());
    let output = output.unwrap_or_default();
    let lines: Vec<&str> = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(OUTPUT_TAIL_LINES)..].join("\n");
    let detail = match exit {
        Some(0) => "종료 코드 0",
        None => "종료 코드 없음",
        _ if tail.is_empty() => "표시할 출력 없음",
        _ => "마지막 출력",
    };
    let ran_ms = payload["started_at_ms"]
        .as_i64()
        .map_or(0, |started| completed.saturating_sub(started).max(0));
    let notification = format!(
        "<task-notification><tool-use-id>{}</tool-use-id><status>{status}</status>\
         <summary>{BACKGROUND_COMMAND} \"{}\" {ending}</summary>\
         <result>{detail}\n{}</result>\
         <usage><duration_ms>{ran_ms}</duration_ms></usage></task-notification>",
        escape_entities(item_id),
        escape_entities(&command_label(item)),
        escape_entities(&tail),
    );
    Some(BackgroundCompletion {
        item_id: item_id.to_owned(),
        notification,
    })
}

fn command_label(item: &serde_json::Value) -> String {
    let words = item["command"].as_array().into_iter().flatten();
    let words: Vec<&str> = words.filter_map(serde_json::Value::as_str).collect();
    let script = match words.as_slice() {
        [_, flag, script] if matches!(*flag, "-c" | "-lc") => (*script).to_owned(),
        words => words.join(" "),
    };
    let input = serde_json::json!({"cmd": script}).to_string();
    safe_tool_summary("exec_command", &input, item["cwd"].as_str())
        .unwrap_or_else(|| BACKGROUND_COMMAND_LABEL.to_owned())
}

fn escape_entities(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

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
    let turn_started = tools.native_run.as_ref()?.started_at;
    let offset_ms = turn_started.map(|at| started.saturating_sub(at.timestamp_millis()));
    let spans = tools.transcript_events.iter();
    let spans = spans.filter(|event| event.kind == SessionTranscriptEventKind::Task);
    if offset_ms.is_some_and(|ms| ms < 0) || spans.count() >= MAX_ITEM_SPANS {
        return None;
    }
    Some(SessionTranscriptEvent {
        tool_name: Some(kind.to_owned()),
        span_id: Some(tool_id(&payload["item"]["id"])?.to_owned()),
        offset_ms,
        exec_ms: Some(u64::try_from(ran).ok()?),
        ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Task)
    })
}

fn edit_outcome(name: &str, content: &str, confirmed: bool) -> Option<bool> {
    let parsed = serde_json::from_str::<serde_json::Value>(content).ok();
    let value = parsed.as_ref();
    let exit = value.and_then(|v| v["metadata"]["exit_code"].as_i64());
    let output = value
        .and_then(|v| v["output"].as_str())
        .unwrap_or(content)
        .trim_start();
    if exit.is_some_and(|code| code != 0)
        || output.lines().any(|line| {
            let line = line.trim_start();
            [
                "apply_patch verification failed:",
                "Script failed",
                "Script error:",
                "Failed to ",
                "patch rejected",
                "user rejected",
                "Approval denied",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        })
    {
        return Some(false);
    }
    if output.starts_with("Script running") {
        return None;
    }
    (confirmed
        || exit == Some(0)
        || output.starts_with("Success. Updated the following files:")
        || matches!(name, "exec" | "functions.exec")
            && (output.starts_with("Script completed") || output.starts_with("Wall time:")))
    .then_some(true)
}

pub(super) fn process_native_codex_messages(
    record: &serde_json::Value,
    messages: Vec<StreamMessage>,
    state: &mut StreamLineState,
    response: &mut String,
    tools: &mut WatcherToolState,
) {
    tools.observe_native_codex_run(record);
    let payload = &record["payload"];
    if payload["item"]["type"] == "CommandExecution"
        && tools.codex_rollout.names_started_turn(payload)
        && let Some(id) = tool_id(&payload["item"]["id"])
    {
        match payload["type"].as_str() {
            Some("item_started") => {
                tools.open_commands.insert(id.to_owned());
            }
            Some("item_completed") => {
                tools.open_commands.remove(id);
            }
            _ => {}
        }
    }
    if let Some(span) = completed_item_span(record, tools) {
        SessionTranscriptEvent::append(&mut tools.transcript_events, span);
    }
    for message in messages {
        let mut canonical_terminal_response = None;
        let mut value = match message {
            StreamMessage::Text { content } => {
                tools.record_assistant_text(content.trim(), None);
                serde_json::json!({"type": "content_block_delta", "delta": {"text": content}})
            }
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
            } => {
                let live = tools.live;
                if let Some(span) = tool_use_id.as_deref()
                    && let Some(event) = tools.tool_call(span)
                {
                    let name = event.tool_name.as_deref().unwrap_or_default();
                    let patch = matches!(name, "apply_patch" | "functions.apply_patch")
                        || matches!(name, "exec" | "functions.exec")
                            && event.content.contains("apply_patch");
                    let failed = if patch && !is_error {
                        let confirmed = payload["is_error"] == false || payload["isError"] == false;
                        let Some(ok) = edit_outcome(name, &content, confirmed) else {
                            continue;
                        };
                        !ok
                    } else {
                        is_error
                    };
                    if let Some(outcome) = finish_call(event, failed, live) {
                        tools.transcript_events.push(outcome);
                    }
                }
                continue;
            }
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
            StreamMessage::Done { result, .. } => {
                canonical_terminal_response = Some(result.clone());
                serde_json::json!({"type": "result", "result": result})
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
        process_watcher_lines(&value.to_string(), state, response, tools);
        if let Some(canonical) = canonical_terminal_response {
            *response = canonical;
        }
    }
}
