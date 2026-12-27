use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::services::agent_protocol::claude_record::ClaudeRecord;
pub(crate) use crate::services::agent_protocol::claude_record::claude_sidechain_record;
use crate::services::agent_protocol::{RuntimeHandoffKind, codex_payload_turn_id};
use crate::services::provider::ProviderKind;

const TURN_STATE_TAIL_BYTES: u64 = 64 * 1024;

#[path = "tui_turn_state/claude_meta.rs"]
mod claude_meta;
pub(crate) use claude_meta::{
    CompactionStep, IdleCompaction, claude_idle_without_marker, claude_interrupt_text,
    closed_compactions as claude_closed_compactions,
};
#[path = "tui_turn_state/completion_scan.rs"]
mod completion_scan;
#[cfg(any(test, feature = "test-support"))]
#[path = "tui_turn_state/idle_compaction_tests.rs"]
pub mod idle_compaction_tests;
pub use self::completion_scan::{envelope_is_turn_end_terminator, jsonl_strict_terminator_idle};
#[cfg(test)]
use self::completion_scan::{is_interactive_mode_housekeeping_type, is_torn_trailing_fragment};
#[path = "tui_turn_state/tool_open.rs"]
mod tool_open;
pub use self::tool_open::latest_provider_record_unix_nanos;

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TuiTurnState {
        Idle => "idle",
        Streaming => "streaming",
        UserSubmitted => "user_submitted",
        Unknown => "unknown",
    }
    pub fn as_str(self) -> &'static str
);

impl TuiTurnState {
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Streaming | Self::UserSubmitted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiReadyState {
    Ready,
    Busy,
    Unknown,
}

impl TuiReadyState {
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_turn_state_for_test(state: TuiTurnState) -> Self {
        Self::from_turn_state(state)
    }

    pub(crate) fn from_turn_state(state: TuiTurnState) -> Self {
        match state {
            TuiTurnState::Idle => Self::Ready,
            TuiTurnState::Streaming | TuiTurnState::UserSubmitted => Self::Busy,
            TuiTurnState::Unknown => Self::Unknown,
        }
    }

    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }
}

pub const STALE_USER_SUBMITTED_RECLAIM_SECS: i64 = 600;

pub fn observe_provider_jsonl_turn_state(provider: &ProviderKind, path: &Path) -> TuiTurnState {
    match provider {
        ProviderKind::Claude => observe_claude_jsonl_turn_state(path),
        ProviderKind::Codex => observe_codex_jsonl_turn_state(path),
        _ => TuiTurnState::Unknown,
    }
}

fn latest_record_in(provider: &ProviderKind, lines: &[String]) -> Option<i64> {
    lines
        .iter()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|json| provider_record_is_conversation(provider, json))
        .find_map(|json| {
            ["/timestamp", "/payload/timestamp"]
                .iter()
                .filter_map(|pointer| json.pointer(pointer)?.as_str())
                .find_map(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .and_then(|time| time.timestamp_nanos_opt())
        })
}

fn provider_record_is_conversation(provider: &ProviderKind, json: &Value) -> bool {
    match provider {
        ProviderKind::Claude => matches!(
            ClaudeRecord::new(json).turn_state(),
            Some(TuiTurnState::Idle | TuiTurnState::Streaming | TuiTurnState::UserSubmitted)
        ),
        ProviderKind::Codex => match json.get("type").and_then(Value::as_str) {
            Some("event_msg") => json
                .pointer("/payload/type")
                .and_then(Value::as_str)
                .is_some_and(codex_event_is_conversation),
            Some("response_item") => codex_response_item_turn_state(json).is_some(),
            Some("item.started" | "item.completed" | "turn.completed") => true,
            _ => false,
        },
        _ => false,
    }
}

fn codex_event_is_conversation(payload_type: &str) -> bool {
    matches!(
        payload_type,
        "task_started"
            | "task_complete"
            | "turn_aborted"
            | "user_message"
            | "agent_message"
            | "agent_message_delta"
            | "agent_reasoning"
            | "agent_reasoning_delta"
            | "agent_reasoning_raw_content"
            | "agent_reasoning_raw_content_delta"
            | "item_started"
            | "item_completed"
            | "exec_command_begin"
            | "exec_command_output_delta"
            | "exec_command_end"
            | "mcp_tool_call_begin"
            | "mcp_tool_call_end"
            | "patch_apply_begin"
            | "patch_apply_end"
            | "web_search_begin"
            | "web_search_end"
            | "error"
    )
}

pub fn provider_runtime_has_structured_jsonl_turn_state(
    provider: &ProviderKind,
    runtime_kind: Option<RuntimeHandoffKind>,
) -> bool {
    let provider_has_jsonl = matches!(provider, ProviderKind::Claude | ProviderKind::Codex);
    if !provider_has_jsonl {
        return false;
    }
    runtime_kind != Some(RuntimeHandoffKind::LegacyTmuxWrapper)
}

pub fn jsonl_ready_for_input(
    provider: &ProviderKind,
    runtime_kind: Option<RuntimeHandoffKind>,
    path: &Path,
    consumed_offset: Option<u64>,
) -> Option<TuiReadyState> {
    if !provider_runtime_has_structured_jsonl_turn_state(provider, runtime_kind) {
        return None;
    }
    let Ok(metadata) = std::fs::metadata(path) else {
        return Some(TuiReadyState::Unknown);
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return Some(TuiReadyState::Unknown);
    }
    let offset_behind = consumed_offset.is_some_and(|offset| metadata.len() > offset);
    if offset_behind {
        return if jsonl_strict_terminator_idle(provider, path) {
            Some(TuiReadyState::Ready)
        } else {
            Some(TuiReadyState::Busy)
        };
    }
    Some(TuiReadyState::from_turn_state(
        observe_provider_jsonl_turn_state(provider, path),
    ))
}

pub fn observe_claude_jsonl_turn_state(path: &Path) -> TuiTurnState {
    crate::services::claude::hosted_unanswered_stop::or_idle(path, claude_meta::observe)
}

pub fn observe_claude_jsonl_running_turn_state(path: &Path) -> TuiTurnState {
    crate::services::claude::hosted_unanswered_stop::or_idle(path, claude_meta::observe_running)
}

pub fn observe_codex_jsonl_turn_state(path: &Path) -> TuiTurnState {
    let Ok(window) = read_recent_jsonl_window(path, TURN_STATE_TAIL_BYTES) else {
        return TuiTurnState::Unknown;
    };
    let completed_turns: std::collections::HashSet<String> = window
        .lines
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|json| {
            if json.get("type")?.as_str()? != "event_msg" {
                return None;
            }
            let payload = json.get("payload")?;
            if payload.get("type")?.as_str()? != "task_complete" {
                return None;
            }
            codex_payload_turn_id(payload).map(str::to_owned)
        })
        .collect();
    observe_jsonl_window_turn_state(
        &window,
        |json| {
            let item = match json.get("type").and_then(Value::as_str) {
                Some("event_msg") => json.get("payload").filter(|payload| {
                    matches!(
                        payload.get("type").and_then(Value::as_str),
                        Some("item_started" | "item_completed" | "item.started" | "item.completed")
                    )
                }),
                Some("item.started" | "item.completed") => Some(json),
                _ => None,
            };
            if item
                .and_then(codex_payload_turn_id)
                .is_some_and(|turn_id| completed_turns.contains(turn_id))
            {
                return None;
            }
            codex_envelope_turn_state(json)
        },
        |_| None,
        MalformedJsonlLinePolicy::ReturnUnknown,
        true,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MalformedJsonlLinePolicy {
    FallbackToPrevious,
    ReturnUnknown,
}

fn observe_jsonl_window_turn_state(
    window: &JsonlTailWindow,
    classify: impl Fn(&Value) -> Option<TuiTurnState>,
    classify_partial: fn(&str) -> Option<TuiTurnState>,
    malformed_policy: MalformedJsonlLinePolicy,
    conservative_truncated: bool,
) -> TuiTurnState {
    let truncated = conservative_truncated && !window.window_covers_file;
    if window.lines.is_empty() {
        return if !window.window_covers_file {
            TuiTurnState::Streaming
        } else {
            TuiTurnState::Idle
        };
    }
    for line in window.lines.iter().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let json = match serde_json::from_str::<Value>(trimmed) {
            Ok(json) => json,
            Err(_) => {
                if let Some(state) = classify_partial(trimmed) {
                    return state;
                }
                if malformed_policy == MalformedJsonlLinePolicy::FallbackToPrevious {
                    continue;
                }
                return TuiTurnState::Unknown;
            }
        };
        if let Some(state) = classify(&json) {
            return state;
        }
    }
    if truncated {
        TuiTurnState::Streaming
    } else {
        TuiTurnState::Unknown
    }
}

struct JsonlTailWindow {
    lines: Vec<String>,
    window_covers_file: bool,
}

fn read_recent_jsonl_window(
    path: &Path,
    window_bytes: u64,
) -> Result<JsonlTailWindow, std::io::Error> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(JsonlTailWindow {
                lines: Vec::new(),
                window_covers_file: true,
            });
        }
        Err(error) => return Err(error),
    };
    let len = file.metadata()?.len();
    let start = len.saturating_sub(window_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let retained = if start > 0 && !buf.starts_with(b"\n") {
        &buf[buf
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(buf.len(), |i| i + 1)..]
    } else {
        &buf[..]
    };
    let text = std::str::from_utf8(retained)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let lines = text.lines().map(ToString::to_string).collect();
    Ok(JsonlTailWindow {
        lines,
        window_covers_file: start == 0,
    })
}

fn top_level_string_field_fragment(line: &str, expected_key: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut index = 0;
    let mut depth = 0i32;
    while index < bytes.len() {
        match bytes[index] {
            b'{' | b'[' => {
                depth += 1;
                index += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                index += 1;
            }
            b'"' if depth == 1 => {
                let (key, next_index, complete_key) = parse_json_string_fragment(bytes, index + 1);
                if !complete_key {
                    return None;
                }
                index = skip_json_whitespace(bytes, next_index);
                if bytes.get(index) != Some(&b':') {
                    continue;
                }
                index = skip_json_whitespace(bytes, index + 1);
                if key == expected_key {
                    if bytes.get(index) != Some(&b'"') {
                        return None;
                    }
                    let (value, _, complete_value) = parse_json_string_fragment(bytes, index + 1);
                    return complete_value.then_some(value);
                }
            }
            b'"' => {
                let (_, next_index, _) = parse_json_string_fragment(bytes, index + 1);
                index = next_index;
            }
            _ => {
                index += 1;
            }
        }
    }
    None
}

fn skip_json_whitespace(bytes: &[u8], mut index: usize) -> usize {
    while matches!(bytes.get(index), Some(b' ' | b'\n' | b'\r' | b'\t')) {
        index += 1;
    }
    index
}

fn parse_json_string_fragment(bytes: &[u8], mut index: usize) -> (String, usize, bool) {
    let mut value = String::new();
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                if let Some(next) = bytes.get(index + 1) {
                    value.push(*next as char);
                    index += 2;
                } else {
                    return (value, bytes.len(), false);
                }
            }
            b'"' => return (value, index + 1, true),
            byte => {
                value.push(byte as char);
                index += 1;
            }
        }
    }
    (value, index, false)
}

fn codex_envelope_turn_state(json: &Value) -> Option<TuiTurnState> {
    match json.get("type").and_then(Value::as_str)? {
        "session_meta" | "thread.started" => Some(TuiTurnState::Idle),
        "turn.completed" => Some(TuiTurnState::Idle),
        "event_msg" => codex_event_msg_turn_state(json),
        "response_item" => codex_response_item_turn_state(json),
        "item.started" => Some(codex_item_turn_state(json, false)),
        "item.completed" => Some(codex_item_turn_state(json, true)),
        _ => None,
    }
}

fn codex_event_msg_turn_state(json: &Value) -> Option<TuiTurnState> {
    let payload = json.get("payload")?;
    match payload.get("type").and_then(Value::as_str)? {
        "task_complete" => Some(TuiTurnState::Idle),
        "token_count" | "thread_settings_applied" => None,
        "task_started" | "item_completed" | "agent_reasoning" => Some(TuiTurnState::Streaming),
        _ => Some(TuiTurnState::Streaming),
    }
}

fn codex_response_item_turn_state(json: &Value) -> Option<TuiTurnState> {
    let payload = json.get("payload")?;
    match payload.get("type").and_then(Value::as_str)? {
        "message" => match payload.get("role").and_then(Value::as_str) {
            Some("user") => Some(TuiTurnState::UserSubmitted),
            Some("assistant") => Some(TuiTurnState::Streaming),
            _ => None,
        },
        "function_call"
        | "custom_tool_call"
        | "tool_search_call"
        | "function_call_output"
        | "custom_tool_call_output"
        | "tool_search_output"
        | "reasoning" => Some(TuiTurnState::Streaming),
        _ => None,
    }
}

fn codex_item_turn_state(json: &Value, completed: bool) -> TuiTurnState {
    let item_type = json
        .get("item")
        .and_then(|item| item.get("type"))
        .and_then(Value::as_str);
    match item_type {
        Some("user_message") | Some("user") => TuiTurnState::UserSubmitted,
        Some("agent_message") if completed => TuiTurnState::Idle,
        Some("agent_message") => TuiTurnState::Streaming,
        _ => TuiTurnState::Streaming,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_jsonl(lines: &[&str]) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), lines.join("\n")).unwrap();
        file
    }

    #[test]
    fn latest_jsonl_records_decide_the_observed_turn_state() {
        use ProviderKind::{Claude, Codex};
        use TuiTurnState::{Idle, Streaming, Unknown, UserSubmitted};
        let cases: [(&str, ProviderKind, &[&str], TuiTurnState); 30] = [
            (
                "result marks idle even when pane scrape would be ambiguous",
                Claude,
                &[
                    r#"{"type":"user","message":{"content":"hello"}}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#,
                    r#"{"type":"result","result":"done","session_id":"s"}"#,
                ],
                Idle,
            ),
            (
                "user without terminal envelope is user submitted",
                Claude,
                &[r#"{"type":"user","message":{"content":"hello"}}"#],
                UserSubmitted,
            ),
            (
                "trailing bare user after assistant remains user submitted",
                Claude,
                &[
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"do something"}]}}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"and another thing"}]}}"#,
                ],
                UserSubmitted,
            ),
            (
                "interrupt marker marks idle",
                Claude,
                &[
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"do something"}]}}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
                ],
                Idle,
            ),
            (
                "interrupt marker for tool use marks idle",
                Claude,
                &[
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"running tool"}]}}"#,
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#,
                ],
                Idle,
            ),
            (
                "interrupt marker then file history snapshot marks idle",
                Claude,
                &[
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
                    r#"{"type":"file-history-snapshot","messageId":"x"}"#,
                ],
                Idle,
            ),
            (
                "new prompt after interrupt marker is user submitted",
                Claude,
                &[
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"actually do this instead"}]}}"#,
                ],
                UserSubmitted,
            ),
            (
                "user text mentioning interrupted stays user submitted",
                Claude,
                &[
                    r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"why was the request interrupted by user earlier?"}]}}"#,
                ],
                UserSubmitted,
            ),
            (
                "init without user envelope is idle",
                Claude,
                &[r#"{"type":"system","subtype":"init","session_id":"s"}"#],
                Idle,
            ),
            (
                "assistant without terminal envelope is streaming",
                Claude,
                &[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#],
                Streaming,
            ),
            (
                "permission mode trailing does not fall back to previous result",
                Claude,
                &[
                    r#"{"type":"user","message":{"content":"prev"}}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"old"}]}}"#,
                    r#"{"type":"result","result":"done","session_id":"s-prev"}"#,
                    r#"{"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":"s-new"}"#,
                ],
                Unknown,
            ),
            (
                "user after permission mode is user submitted",
                Claude,
                &[
                    r#"{"type":"result","result":"done","session_id":"s-prev"}"#,
                    r#"{"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":"s-new"}"#,
                    r#"{"type":"user","message":{"content":"new prompt"}}"#,
                ],
                UserSubmitted,
            ),
            (
                "assistant after permission mode is streaming",
                Claude,
                &[
                    r#"{"type":"result","result":"done","session_id":"s-prev"}"#,
                    r#"{"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":"s-new"}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#,
                ],
                Streaming,
            ),
            (
                "permission mode partial line classified as unknown",
                Claude,
                &[
                    r#"{"type":"result","result":"done","session_id":"s-prev"}"#,
                    r#"{"type":"permission-mode","permissionMode":"bypassPermissions","sessionI"#,
                ],
                Unknown,
            ),
            (
                "task complete marks idle",
                Codex,
                &[
                    r#"{"type":"session_meta","payload":{"id":"rollout","cwd":"/tmp/repo"}}"#,
                    r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}}"#,
                    r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"hi"}}"#,
                ],
                Idle,
            ),
            (
                "response item user marks user submitted",
                Codex,
                &[
                    r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}"#,
                ],
                UserSubmitted,
            ),
            (
                "malformed latest line falls back to previous envelope",
                Claude,
                &[r#"{"type":"result"}"#, "{not-json"],
                Idle,
            ),
            (
                "partial user latest line marks user submitted",
                Claude,
                &[
                    r#"{"type":"result"}"#,
                    r#"{"type":"user","message":{"content":"hello""#,
                ],
                UserSubmitted,
            ),
            (
                "partial assistant latest line marks streaming",
                Claude,
                &[
                    r#"{"type":"result"}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"text""#,
                ],
                Streaming,
            ),
            (
                "partial user content type text does not override envelope type",
                Claude,
                &[
                    r#"{"type":"result"}"#,
                    r#"{"type":"user","message":{"content":"why does this say \"type\":\"assistant\"""#,
                ],
                UserSubmitted,
            ),
            (
                "only unclassified malformed lines are unknown",
                Claude,
                &["{not-json"],
                Unknown,
            ),
            (
                "malformed latest line stays unknown",
                Codex,
                &[
                    r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}"#,
                    r#"{"type":"response_item","payload":{"type":"message""#,
                ],
                Unknown,
            ),
            (
                "turn completed marks idle",
                Codex,
                &[
                    r#"{"type":"session_meta","payload":{"id":"s","cwd":"/repo"}}"#,
                    r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#,
                    r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}"#,
                ],
                Idle,
            ),
            (
                "function call marks streaming",
                Codex,
                &[
                    r#"{"type":"session_meta","payload":{"id":"s","cwd":"/repo"}}"#,
                    r#"{"type":"response_item","payload":{"type":"function_call","name":"run_cmd","arguments":"{}","call_id":"c1"}}"#,
                ],
                Streaming,
            ),
            (
                "assistant with only thinking content stays streaming",
                Claude,
                &[
                    r#"{"type":"user","message":{"content":"hello"}}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"reasoning"}]}}"#,
                ],
                Streaming,
            ),
            (
                "system turn duration marks idle",
                Claude,
                &[
                    r#"{"type":"user","message":{"content":"hi"}}"#,
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi back"}]}}"#,
                    r#"{"type":"system","subtype":"turn_duration","duration_ms":1234}"#,
                ],
                Idle,
            ),
            (
                "system stop hook summary marks idle",
                Claude,
                &[
                    r#"{"type":"result","result":"done","session_id":"s"}"#,
                    r#"{"type":"system","subtype":"stop_hook_summary","detail":"ok"}"#,
                ],
                Idle,
            ),
            (
                "unknown system subtype falls back to previous envelope",
                Claude,
                &[
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
                    r#"{"type":"system","subtype":"future_unknown_event","note":"x"}"#,
                ],
                Streaming,
            ),
            (
                "completed agent message marks idle",
                Codex,
                &[
                    r#"{"type":"session_meta","payload":{"id":"s","cwd":"/repo"}}"#,
                    r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#,
                ],
                Idle,
            ),
            (
                "trailing renamed mode walks back to terminator",
                Claude,
                &[
                    r#"{"type":"result","result":"done","session_id":"s"}"#,
                    r#"{"type":"model-mode","model":"opus"}"#,
                ],
                Idle,
            ),
        ];
        for (name, provider, lines, expected) in cases {
            let file = write_jsonl(lines);
            assert_eq!(
                observe_provider_jsonl_turn_state(&provider, file.path()),
                expected,
                "{provider:?}: {name}"
            );
        }
    }

    #[test]
    fn codex_tail_events_decide_the_turn_state_and_drain() {
        use TuiTurnState::{Idle, Streaming, Unknown};
        let cases: [(&str, &[&str], TuiTurnState, bool); 11] = [
            (
                "task complete settings preserves drain",
                &["task_complete", "thread_settings_applied"],
                Idle,
                true,
            ),
            (
                "turn completed settings preserves drain",
                &["turn.completed", "thread_settings_applied"],
                Idle,
                true,
            ),
            (
                "new task after settings is busy after task_complete",
                &["task_complete", "thread_settings_applied", "task_started"],
                Streaming,
                false,
            ),
            (
                "new task after settings is busy after turn.completed",
                &["turn.completed", "thread_settings_applied", "task_started"],
                Streaming,
                false,
            ),
            (
                "complete token preserves idle after task_complete",
                &["task_complete", "token_count"],
                Idle,
                true,
            ),
            (
                "complete token preserves idle after turn.completed",
                &["turn.completed", "token_count"],
                Idle,
                true,
            ),
            (
                "item completed token is busy",
                &["turn.completed", "item_completed", "token_count"],
                Streaming,
                false,
            ),
            (
                "agent reasoning tail is busy",
                &["turn.completed", "agent_reasoning"],
                Streaming,
                false,
            ),
            (
                "unknown tail is busy",
                &["turn.completed", "future_event"],
                Streaming,
                false,
            ),
            (
                "settings only is unknown",
                &["thread_settings_applied"],
                Unknown,
                false,
            ),
            (
                "torn tail is unknown",
                &["turn.completed", "torn"],
                Unknown,
                false,
            ),
        ];
        for (name, events, observed, drain) in cases {
            let lines: Vec<String> = events
                .iter()
                .map(|event| match *event {
                    "turn.completed" => r#"{"type":"turn.completed"}"#.to_owned(),
                    "torn" => r#"{"type":"event_msg","payload":{"type":"task_started""#.to_owned(),
                    _ => serde_json::json!({"type": "event_msg", "payload": {"type": event}})
                        .to_string(),
                })
                .collect();
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            let file = write_jsonl(&refs);
            let actual = (
                observe_codex_jsonl_turn_state(file.path()),
                jsonl_strict_terminator_idle(&ProviderKind::Codex, file.path()),
            );
            assert_eq!(actual, (observed, drain), "{name}: {events:?}");
        }
    }

    #[test]
    fn last_conversation_is_found_before_a_large_trailing_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native.jsonl");
        let at = "2026-12-21T18:00:00Z";
        let reply =
            serde_json::json!({"type":"assistant","timestamp":at,"message":{"content":"done"}});
        let attachment = |bytes: usize| {
            serde_json::json!({"type":"attachment","timestamp":"2026-12-21T18:00:05Z",
                "attachment":{"type":"file","content":"x".repeat(bytes)}})
        };
        let (large, small) = (attachment(224 * 1024), attachment(11 * 1024));
        std::fs::write(&path, format!("{reply}\n{large}\n{small}\n")).unwrap();
        let expected = chrono::DateTime::parse_from_rfc3339(at)
            .unwrap()
            .timestamp_nanos_opt();
        let latest = || latest_provider_record_unix_nanos(&ProviderKind::Claude, &path);
        assert_eq!(latest(), expected);
        std::fs::write(&path, format!("{large}\n{small}\n")).unwrap();
        assert_eq!(
            latest(),
            None,
            "an attachment never stands in for a conversation"
        );
    }

    #[test]
    fn claude_s1_oversized_active_line_is_busy_at_consumed_eof() {
        for kind in ["assistant", "user"] {
            for text in ["가".repeat(30_000), "a".repeat(90_000)] {
                for shift in 0..3 {
                    let line = format!(
                        "{}{}",
                        serde_json::json!({"type":kind,
                        "message":{"role":kind,"content":[{"type":"text","text":text}]}}),
                        " ".repeat(shift)
                    );
                    let file = write_jsonl(&[&line]);
                    let eof = std::fs::metadata(file.path()).unwrap().len();
                    assert_eq!(
                        (
                            observe_claude_jsonl_turn_state(file.path()),
                            jsonl_ready_for_input(
                                &ProviderKind::Claude,
                                None,
                                file.path(),
                                Some(eof)
                            )
                        ),
                        (TuiTurnState::Streaming, Some(TuiReadyState::Busy)),
                        "{kind}/{shift}"
                    );
                    assert!(!jsonl_strict_terminator_idle(
                        &ProviderKind::Claude,
                        file.path()
                    ));
                }
            }
        }
        let empty = write_jsonl(&[]);
        assert_eq!(
            observe_claude_jsonl_turn_state(empty.path()),
            TuiTurnState::Idle
        );
        assert_eq!(
            jsonl_ready_for_input(&ProviderKind::Claude, None, empty.path(), Some(0)),
            Some(TuiReadyState::Unknown)
        );
    }

    #[test]
    fn codex_s1_utf8_tail_boundary_preserves_evidence() {
        for text in ["가".repeat(30_000), "a".repeat(90_000)] {
            for shift in 0..3 {
                let huge = serde_json::json!({"type":"compacted", "text":text}).to_string();
                let tail = format!(
                    "{}{}",
                    r#"{"type":"event_msg","payload":{"type":"thread_settings_applied"}}"#,
                    " ".repeat(shift)
                );
                let file = write_jsonl(&[&huge, &tail]);
                assert_eq!(
                    observe_codex_jsonl_turn_state(file.path()),
                    TuiTurnState::Streaming,
                    "shift={shift}"
                );
                let complete = write_jsonl(&[&huge, r#"{"type":"turn.completed"}"#, &tail]);
                assert_eq!(
                    observe_codex_jsonl_turn_state(complete.path()),
                    TuiTurnState::Idle
                );
                assert!(jsonl_strict_terminator_idle(
                    &ProviderKind::Codex,
                    complete.path()
                ));
                let claude = write_jsonl(&[&huge, r#"{"type":"result"}"#, &" ".repeat(shift)]);
                assert_eq!(
                    observe_claude_jsonl_turn_state(claude.path()),
                    TuiTurnState::Idle
                );
            }
        }
    }

    #[test]
    fn codex_s1_retained_invalid_utf8_is_not_repaired() {
        for bytes in [
            b"{\"type\":\"turn.completed\"}\n\xff".as_slice(),
            b"{\"type\":\"event_msg\",\"payload\":\"\xea\xb0".as_slice(),
        ] {
            let file = write_jsonl(&[]);
            std::fs::write(file.path(), bytes).unwrap();
            assert!(read_recent_jsonl_window(file.path(), TURN_STATE_TAIL_BYTES).is_err());
            assert_eq!(
                observe_codex_jsonl_turn_state(file.path()),
                TuiTurnState::Unknown
            );
            assert!(!jsonl_strict_terminator_idle(
                &ProviderKind::Codex,
                file.path()
            ));
        }
    }

    #[test]
    fn codex_s1_truncated_housekeeping_cannot_prove_not_busy() {
        let compacted =
            serde_json::json!({"type": "compacted", "text": "x".repeat(570_000)}).to_string();
        for boundary in ["task_started", "task_complete"] {
            for tail in ["thread_settings_applied", "token_count"] {
                let first =
                    serde_json::json!({"type":"event_msg","payload":{"type":boundary}}).to_string();
                let last =
                    serde_json::json!({"type":"event_msg","payload":{"type":tail}}).to_string();
                let file = write_jsonl(&[&first, &compacted, &last]);
                assert_eq!(
                    observe_codex_jsonl_turn_state(file.path()),
                    TuiTurnState::Streaming,
                    "truncated {boundary}/{tail} lacks lifecycle evidence, not proof of a live turn"
                );
            }
        }
    }

    #[test]
    fn codex_s1_truncated_empty_window_cannot_prove_idle() {
        let compacted =
            serde_json::json!({"type": "compacted", "text": "x".repeat(570_000)}).to_string();
        let file = write_jsonl(&[&compacted]);
        assert_eq!(
            observe_codex_jsonl_turn_state(file.path()),
            TuiTurnState::Streaming
        );
        assert_eq!(
            observe_claude_jsonl_turn_state(file.path()),
            TuiTurnState::Streaming
        );
    }

    #[test]
    fn claude_interrupt_marker_prefixed_prose_stays_user_submitted() {
        let prose: Value = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user story]"}]}}"#,
        )
        .unwrap();
        assert_eq!(
            ClaudeRecord::new(&prose).turn_state(),
            Some(TuiTurnState::UserSubmitted)
        );
        assert!(!envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            &prose
        ));

        let file = write_jsonl(&[
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user story]"}]}}"#,
        ]);
        assert_eq!(
            observe_claude_jsonl_turn_state(file.path()),
            TuiTurnState::UserSubmitted
        );
    }

    #[test]
    fn claude_interrupt_marker_with_extra_block_stays_user_submitted() {
        let multi_block: Value = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"},{"type":"text","text":"actually keep going"}]}}"#,
        )
        .unwrap();
        assert_eq!(
            ClaudeRecord::new(&multi_block).turn_state(),
            Some(TuiTurnState::UserSubmitted)
        );
        assert!(!envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            &multi_block
        ));

        let file = write_jsonl(&[
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"},{"type":"text","text":"actually keep going"}]}}"#,
        ]);
        assert_eq!(
            observe_claude_jsonl_turn_state(file.path()),
            TuiTurnState::UserSubmitted
        );
    }

    #[test]
    fn claude_interrupt_marker_is_turn_end_terminator() {
        let marker: Value = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
        )
        .unwrap();
        assert_eq!(
            ClaudeRecord::new(&marker).turn_state(),
            Some(TuiTurnState::Idle)
        );
        assert!(envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            &marker
        ));

        let plain_user: Value = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hello"}]}}"#,
        )
        .unwrap();
        assert!(!envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            &plain_user
        ));
    }

    #[test]
    fn missing_jsonl_is_idle_for_first_entry() {
        let path = std::env::temp_dir().join(format!(
            "agentdesk-missing-turn-state-{}.jsonl",
            uuid::Uuid::new_v4()
        ));

        assert_eq!(observe_claude_jsonl_turn_state(&path), TuiTurnState::Idle);
    }

    #[test]
    fn structured_jsonl_ready_tracks_the_last_turn_at_stale_and_current_offsets() {
        use TuiReadyState::{Busy, Ready};

        let claude = (&ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui);
        let codex = (&ProviderKind::Codex, RuntimeHandoffKind::CodexTui);
        let halfway: fn(u64) -> u64 = |len| len / 2;
        let one_behind: fn(u64) -> u64 = |len| len.saturating_sub(1);
        let five_behind: fn(u64) -> u64 = |len| len.saturating_sub(5);
        let current: fn(u64) -> u64 = |len| len;

        let duration = r#"{"type":"system","subtype":"turn_duration","session_id":"s"}"#;
        let user = r#"{"type":"user","message":{"content":"hi"}}"#;
        let done = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#;
        let result = r#"{"type":"result","result":"done","session_id":"s"}"#;
        let working =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#;
        let fragment = r#"{"ty"#;
        let completed = r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}"#;
        let torn_permission = r#"{"type":"permission-mode","mode":"def"#;
        let model_mode = r#"{"type":"model-mode","model":"opus"}"#;
        let assistant =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"x"}]}}"#;

        let cases: &[(&str, _, &[&str], _, _)] = &[
            ("idle terminator", claude, &[duration], one_behind, Ready),
            ("idle terminator", claude, &[duration], current, Ready),
            (
                "trailing housekeeping",
                claude,
                &[
                    user,
                    done,
                    r#"{"type":"system","subtype":"stop_hook_summary","session_id":"s"}"#,
                    duration,
                    r#"{"type":"last-prompt","prompt":"hi"}"#,
                    r#"{"type":"ai-title","title":"chat"}"#,
                    r#"{"type":"mode","mode":"default"}"#,
                    r#"{"type":"permission-mode","mode":"default"}"#,
                    r#"{"type":"pr-link","url":"https://example.com/pr/1"}"#,
                ],
                halfway,
                Ready,
            ),
            (
                "inflight user",
                claude,
                &[
                    result,
                    r#"{"type":"user","message":{"content":"next question"}}"#,
                    r#"{"type":"attachment","path":"/tmp/x"}"#,
                ],
                halfway,
                Busy,
            ),
            ("streaming", claude, &[user, working], one_behind, Busy),
            ("quick exit", claude, &[user, done, result], halfway, Ready),
            (
                "partial new user",
                claude,
                &[result, fragment],
                five_behind,
                Busy,
            ),
            (
                "partial after turn.completed",
                codex,
                &[completed, fragment],
                five_behind,
                Busy,
            ),
            (
                "turn.completed",
                codex,
                &[
                    r#"{"type":"session_meta","payload":{"id":"s","cwd":"/repo"}}"#,
                    r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#,
                    r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}"#,
                ],
                one_behind,
                Ready,
            ),
            (
                "torn housekeeping",
                claude,
                &[user, done, result, torn_permission],
                halfway,
                Ready,
            ),
            (
                "unidentifiable fragment",
                claude,
                &[result, fragment],
                five_behind,
                Busy,
            ),
            (
                "torn active user",
                claude,
                &[result, r#"{"type":"user","message":{"content":"new prompt"#],
                halfway,
                Busy,
            ),
            (
                "interior corruption",
                claude,
                &[result, r#"{interior-corruption"#, torn_permission],
                halfway,
                Busy,
            ),
            (
                "torn mode above streaming",
                claude,
                &[user, working, r#"{"type":"mode","mode":"def"#],
                halfway,
                Busy,
            ),
            (
                "renamed mode after terminator",
                claude,
                &[
                    result,
                    model_mode,
                    r#"{"type":"permission_mode","permissionMode":"default"}"#,
                ],
                halfway,
                Ready,
            ),
            (
                "renamed mode without terminator",
                claude,
                &[user, assistant, model_mode],
                halfway,
                Busy,
            ),
            (
                "unknown above streaming",
                claude,
                &[
                    user,
                    assistant,
                    r#"{"type":"some-brand-new-envelope","data":1}"#,
                ],
                halfway,
                Busy,
            ),
            (
                "torn Codex event",
                codex,
                &[
                    completed,
                    r#"{"type":"event_msg","payload":{"type":"token_co"#,
                ],
                halfway,
                Busy,
            ),
        ];
        for &(case, (provider, runtime), lines, offset, expected) in cases {
            let file = write_jsonl(lines);
            let len = std::fs::metadata(file.path()).unwrap().len();
            let consumed = offset(len);
            assert_eq!(
                jsonl_ready_for_input(provider, Some(runtime), file.path(), Some(consumed)),
                Some(expected),
                "{case} at {consumed}/{len}"
            );
        }
    }

    #[test]
    fn legacy_wrapper_runtime_does_not_claim_structured_ready_state() {
        let file = write_jsonl(&[r#"{"type":"result","result":"done","session_id":"s"}"#]);

        assert_eq!(
            jsonl_ready_for_input(
                &ProviderKind::Claude,
                Some(RuntimeHandoffKind::LegacyTmuxWrapper),
                file.path(),
                None,
            ),
            None
        );
    }

    #[test]
    fn structured_jsonl_ready_terminator_beyond_default_window_is_ready() {
        let mut lines: Vec<String> = vec![
            r#"{"type":"user","message":{"content":"hi"}}"#.to_string(),
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#
                .to_string(),
            r#"{"type":"result","result":"done","session_id":"s"}"#.to_string(),
        ];
        let filler = r#"{"type":"pr-link","url":"https://example.com/pr/very-long-path-padding-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
        let mut bytes = 0usize;
        while bytes < (TURN_STATE_TAIL_BYTES as usize) + 4096 {
            lines.push(filler.to_string());
            bytes += filler.len() + 1;
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), lines.join("\n")).unwrap();
        let len = std::fs::metadata(file.path()).unwrap().len();
        assert!(
            len > TURN_STATE_TAIL_BYTES,
            "fixture must exceed 64KB window"
        );

        assert_eq!(
            jsonl_ready_for_input(
                &ProviderKind::Claude,
                Some(RuntimeHandoffKind::ClaudeTui),
                file.path(),
                Some(len / 2),
            ),
            Some(TuiReadyState::Ready),
            "a terminator pushed out of the 64KB window by a housekeeping burst \
             must still be found by the bounded widened re-scan"
        );
    }

    #[test]
    fn structured_jsonl_ready_no_terminator_in_large_file_stays_busy() {
        let mut lines: Vec<String> = vec![
            r#"{"type":"user","message":{"content":"hi"}}"#.to_string(),
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#
                .to_string(),
        ];
        let filler = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"streaming chunk padding aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}}"#;
        let mut bytes = 0usize;
        while bytes < (TURN_STATE_TAIL_BYTES as usize) + 4096 {
            lines.push(filler.to_string());
            bytes += filler.len() + 1;
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), lines.join("\n")).unwrap();
        let len = std::fs::metadata(file.path()).unwrap().len();

        assert_eq!(
            jsonl_ready_for_input(
                &ProviderKind::Claude,
                Some(RuntimeHandoffKind::ClaudeTui),
                file.path(),
                Some(len / 2),
            ),
            Some(TuiReadyState::Busy),
            "no terminator anywhere in a large streaming file must stay Busy"
        );
    }

    #[test]
    fn interactive_mode_housekeeping_type_matches_only_mode_family() {
        assert!(is_interactive_mode_housekeeping_type("mode"));
        assert!(is_interactive_mode_housekeeping_type("permission-mode"));
        assert!(is_interactive_mode_housekeeping_type("permission_mode"));
        assert!(is_interactive_mode_housekeeping_type("model-mode"));
        assert!(is_interactive_mode_housekeeping_type("compact-mode"));
        assert!(!is_interactive_mode_housekeeping_type("result"));
        assert!(!is_interactive_mode_housekeeping_type("assistant"));
        assert!(!is_interactive_mode_housekeeping_type("user"));
        assert!(!is_interactive_mode_housekeeping_type("system"));
        assert!(!is_interactive_mode_housekeeping_type("turn.completed"));
    }

    #[test]
    fn torn_trailing_fragment_detects_missing_close_brace() {
        assert!(is_torn_trailing_fragment(r#"{"type":"mode","mode":"def"#));
        assert!(!is_torn_trailing_fragment(r#"{"type":"result"}"#));
        assert!(!is_torn_trailing_fragment("not-json-at-all"));
    }

    #[test]
    fn drain_probe_accepts_at_rest_markers_and_refuses_streaming() {
        use ProviderKind::{Claude, Codex};
        const META: &str = r#"{"type":"session_meta","payload":{"id":"s","cwd":"/repo"}}"#;
        const REPLY: &str =
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"on it"}}"#;
        const DONE: &str =
            r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":3}}"#;
        const TASK: &str = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
        const WORKING: &str =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#;
        let cases: [(ProviderKind, &[&str], bool); 6] = [
            (Codex, &[META, REPLY], true),
            (Codex, &[META, REPLY, DONE], true),
            (Codex, &[META, TASK], true),
            (
                Codex,
                &[r#"{"type":"thread.started","thread_id":"t"}"#],
                true,
            ),
            (
                Claude,
                &[r#"{"type":"user","message":{"content":"hi"}}"#, WORKING],
                false,
            ),
            (
                Claude,
                &[r#"{"type":"system","subtype":"init","session_id":"s"}"#],
                true,
            ),
        ];
        for (provider, lines, idle) in cases {
            let file = write_jsonl(lines);
            assert_eq!(
                jsonl_strict_terminator_idle(&provider, file.path()),
                idle,
                "{lines:?}"
            );
        }
    }

    #[test]
    fn envelope_is_turn_end_terminator_narrow_subset() {
        let p = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        assert!(envelope_is_turn_end_terminator(
            &ProviderKind::Codex,
            &p(r#"{"type":"turn.completed"}"#)
        ));
        assert!(!envelope_is_turn_end_terminator(
            &ProviderKind::Codex,
            &p(r#"{"type":"session_meta"}"#)
        ));
        assert!(!envelope_is_turn_end_terminator(
            &ProviderKind::Codex,
            &p(r#"{"type":"item.completed","item":{"type":"agent_message"}}"#)
        ));
        assert!(envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            &p(r#"{"type":"result"}"#)
        ));
        assert!(envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            &p(r#"{"type":"system","subtype":"turn_duration"}"#)
        ));
        assert!(!envelope_is_turn_end_terminator(
            &ProviderKind::Claude,
            &p(r#"{"type":"system","subtype":"init"}"#)
        ));
    }
}
