//! #3405: stream-line state machine cluster, split verbatim out of
//! `session_backend.rs`. Owns the per-line JSONL parse state
//! (`StreamLineState`/`TaskStartInfo`), the single-line processor
//! (`process_stream_line`), and the synchronous envelope parsers that turn one
//! normalized wrapper frame into a `StreamMessage`. The terminal-usage adoption
//! gate it calls (`adopt_terminal_result_usage`) lives in the sibling
//! `terminal_usage` child and resolves through the parent glob below.

use super::*;
use crate::services::agent_protocol::claude_record::{
    ClaudeClassifierTurn, ClaudeKind as Kind, ClaudeRecord,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamLineState {
    pub last_session_id: Option<String>,
    pub last_model: Option<String>,
    /// #1918: input/cache_read/cache_create record the **last** API call's
    /// per-message usage so the status panel Context line reflects current
    /// context occupancy (sum across multi-call turns inflated past the
    /// window). `accum_output_tokens` stays cumulative because turn analytics
    /// and persisted token totals expect the sum across all calls.
    pub accum_input_tokens: u64,
    pub accum_cache_create_tokens: u64,
    pub accum_cache_read_tokens: u64,
    pub accum_output_tokens: u64,
    /// True once any per-message `usage` block has been observed in the
    /// stream. Lets the result-event handler fall back to `result.usage`
    /// only for providers that emit token counts solely on the
    /// terminal result event.
    pub saw_per_message_usage: bool,
    pub final_result: Option<String>,
    pub stdout_error: Option<(String, String)>,
    pub tool_use_names: HashMap<String, String>,
    pub task_starts: HashMap<String, TaskStartInfo>,
    /// #3281 observability-only harvest counters (never gate delivery); see
    /// [`ReadHarvestStats`] for the counting rules.
    pub forwarded_message_count: u64,
    pub forwarded_assistant_text_bytes: u64,
    /// A Claude turn-end record (result, interrupt, turn_duration, stop_hook_summary) was read, and
    /// whether it was the interrupt marker; only the Herdr terminal reader ends on them.
    pub turn_ended: bool,
    pub interrupted: bool,
    pub(crate) classifier_turn: ClaudeClassifierTurn,
    pub(crate) classifier_session: Option<String>,
    pub(crate) classifier_refused: bool,
}

impl StreamLineState {
    pub fn new() -> Self {
        Self::default()
    }

    fn status(
        &self,
        row: &Value,
        cost_usd: Option<f64>,
        total_cost_usd: Option<f64>,
    ) -> StreamMessage {
        let field = |key: &str, alias: &str| {
            let alt = (row["type"] == "system").then(|| row.get(alias)).flatten();
            alt.unwrap_or(&row[key]).as_u64()
        };
        let nonzero = |n: u64| (n > 0).then_some(n);
        StreamMessage::StatusUpdate {
            model: self.last_model.clone(),
            cost_usd,
            total_cost_usd,
            duration_ms: field("duration_ms", "durationMs"),
            num_turns: field("num_turns", "messageCount").map(|n| n as u32),
            input_tokens: nonzero(self.accum_input_tokens),
            cache_create_tokens: nonzero(self.accum_cache_create_tokens),
            cache_read_tokens: nonzero(self.accum_cache_read_tokens),
            output_tokens: nonzero(self.accum_output_tokens),
        }
    }

    pub(crate) fn begin_claude_turn(&mut self) {
        self.turn_ended = false;
        self.interrupted = false;
        self.classifier_refused = false;
        self.final_result = None;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskStartInfo {
    pub tool_use_id: Option<String>,
    pub task_type: Option<String>,
}

/// Process a single normalized wrapper JSONL line.
///
/// Unknown or malformed Claude envelope types are non-terminal: they are
/// ignored and return `true` so future TUI history metadata cannot end the
/// turn reader early. `false` is reserved for a disconnected sender channel.
pub fn process_stream_line(
    line: &str,
    sender: &Sender<StreamMessage>,
    state: &mut StreamLineState,
) -> bool {
    process_stream_line_with_body_policy(line, sender, state, false)
}

/// Native TUI transcripts expose their visible blocks as ordered body frames.
pub fn process_claude_transcript_line(
    line: &str,
    sender: &Sender<StreamMessage>,
    state: &mut StreamLineState,
) -> bool {
    process_stream_line_with_body_policy(line, sender, state, true)
}

fn process_stream_line_with_body_policy(
    line: &str,
    sender: &Sender<StreamMessage>,
    state: &mut StreamLineState,
    tui_transcript: bool,
) -> bool {
    if line.trim().is_empty() {
        return true;
    }

    match crate::services::task_completion_v1::admit_raw(line) {
        crate::services::task_completion_v1::TaskCompletionV1Admission::Legacy => {}
        crate::services::task_completion_v1::TaskCompletionV1Admission::TypedCandidate(_)
        | crate::services::task_completion_v1::TaskCompletionV1Admission::Rejected(_) => {
            return true;
        }
    }

    let Ok(json) = serde_json::from_str::<Value>(line) else {
        if tui_transcript && state.classifier_session.is_some() {
            if state.classifier_turn.task().is_some() {
                state.classifier_turn = Default::default();
            }
            state.classifier_turn.idle = false;
        }
        return true;
    };
    let row = ClaudeRecord::new(&json);
    let source = state.classifier_session.as_deref();
    state.classifier_turn.idle &= source.is_some();
    let stopped = tui_transcript && state.classifier_turn.observe(&json, source).is_some();
    if stopped || row.turn_end() {
        state.turn_ended = true;
        state.interrupted |= stopped || row.kind == Kind::User;
        state.classifier_refused = stopped;
        if stopped && let Some(id) = json_str(&json, "sessionId") {
            state.last_session_id = Some(id.into());
        }
    }

    if row.kind == Kind::Assistant {
        let model = row.message["model"].as_str().map(str::to_owned);
        if model.is_some() {
            state.last_model = model.clone();
        }
        if let Some(usage) = row.message.get("usage") {
            state.saw_per_message_usage = true;
            let tokens = |key: &str| usage[key].as_u64();
            let input = tokens("input_tokens");
            let read = tokens("cache_read_input_tokens");
            let create = tokens("cache_creation_input_tokens");
            state.accum_input_tokens = input.unwrap_or(0);
            state.accum_cache_read_tokens = read.unwrap_or(0);
            state.accum_cache_create_tokens = create.unwrap_or(0);
            state.accum_output_tokens = state
                .accum_output_tokens
                .saturating_add(tokens("output_tokens").unwrap_or(0));
            if let (Some(input_tokens), Some(cache_create_tokens), Some(cache_read_tokens)) =
                (input, create, read)
                && sender
                    .send(StreamMessage::ActiveUsageSnapshot {
                        model,
                        input_tokens,
                        cache_create_tokens,
                        cache_read_tokens,
                    })
                    .is_err()
            {
                return false;
            }
        }
    }
    if row.kind == Kind::Result {
        adopt_terminal_result_usage(&json, state);
        let cost = json["cost_usd"].as_f64();
        let total = json["total_cost_usd"].as_f64();
        if cost.is_some() || total.is_some() || state.last_model.is_some() {
            let _ = sender.send(state.status(&json, cost, total));
        }
    }

    observe_stream_context(&json, state);
    if !emit_status_events_from_stream_json(&json, sender) {
        return false;
    }

    if tui_transcript && row.kind == Kind::Assistant {
        return row
            .blocks()
            .iter()
            .filter_map(|block| {
                crate::services::claude_tui::transcript_tail::visible_assistant_block_text(block)
                    .filter(|text| !text.is_empty())
                    .map(|text| StreamMessage::Text {
                        content: text.to_owned(),
                    })
                    .or_else(|| match block.get("type").and_then(Value::as_str) {
                        Some("tool_use") => parse_claude_tool_use(block),
                        Some("thinking") => Some(StreamMessage::redacted_thinking()),
                        _ => None,
                    })
            })
            .all(|message| state.forward(sender, message));
    }
    let Some(message) = parse_stream_message_with_state(&json, state) else {
        return true;
    };

    match &message {
        StreamMessage::Init { session_id, .. } => {
            state.last_session_id = Some(session_id.clone());
        }
        StreamMessage::Done { result, session_id } => {
            state.final_result = Some(result.clone());
            if session_id.is_some() {
                state.last_session_id = session_id.clone();
            }
        }
        StreamMessage::Error { message, .. } => {
            state.stdout_error = Some((message.clone(), line.to_string()));
            return true;
        }
        _ => {}
    }

    state.forward(sender, message)
        && parse_assistant_extra_tool_uses(&json)
            .into_iter()
            .all(|m| state.forward(sender, m))
}

impl StreamLineState {
    fn forward(&mut self, sender: &Sender<StreamMessage>, message: StreamMessage) -> bool {
        let (harvested, text_bytes) = match &message {
            StreamMessage::Text { content } => (1, content.len() as u64),
            StreamMessage::Done { .. }
            | StreamMessage::StatusUpdate { .. }
            | StreamMessage::ActiveUsageSnapshot { .. } => (0, 0),
            _ => (1, 0),
        };
        if sender.send(message).is_err() {
            return false;
        }
        self.forwarded_message_count += harvested;
        self.forwarded_assistant_text_bytes += text_bytes;
        true
    }
}

pub fn emit_status_events_from_stream_json(json: &Value, sender: &Sender<StreamMessage>) -> bool {
    let events = status_events_from_workflow_json(json);
    events.is_empty() || sender.send(StreamMessage::StatusEvents { events }).is_ok()
}

fn json_str<'a>(json: &'a Value, key: &str) -> Option<&'a str> {
    json.get(key).and_then(Value::as_str)
}

fn parse_claude_tool_use(item: &Value) -> Option<StreamMessage> {
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())?;
    let input = item
        .get("input")
        .map(|value| serde_json::to_string_pretty(value).unwrap_or_default())
        .unwrap_or_default();
    let tool_use_id = item.get("id").and_then(Value::as_str).map(str::to_owned);
    Some(StreamMessage::ToolUse {
        name: name.to_owned(),
        input,
        tool_use_id,
    })
}

pub fn parse_stream_message_with_state(
    json: &Value,
    state: &StreamLineState,
) -> Option<StreamMessage> {
    match json_str(json, "type")? {
        "system" => match json_str(json, "subtype")? {
            "init" => Some(StreamMessage::Init {
                session_id: json_str(json, "session_id")?.into(),
                raw_session_id: None,
            }),
            "task_notification" => Some(StreamMessage::TaskNotification {
                task_id: json_str(json, "task_id").unwrap_or("").to_string(),
                tool_use_id: ["tool_use_id", "tool-use-id", "toolUseId"]
                    .into_iter()
                    .find_map(|key| json_str(json, key))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                status: json_str(json, "status").unwrap_or("").to_string(),
                summary: json_str(json, "summary").unwrap_or("").to_string(),
                kind: classify_task_notification_kind(json, state),
            }),
            "stop_hook_summary" => Some(StreamMessage::Done {
                result: String::new(),
                session_id: claude_session_id(json),
            }),
            "turn_duration" => Some(state.status(json, None, None)),
            _ => None,
        },
        "assistant" => {
            let row = ClaudeRecord::new(json);
            row.blocks()
                .iter()
                .find_map(|block| match json_str(block, "type")? {
                    "text" => text_block(block).map(|content| StreamMessage::Text {
                        content: content.into(),
                    }),
                    "tool_use" => parse_claude_tool_use(block),
                    _ => None,
                })
                .or_else(|| {
                    row.blocks_of("thinking")
                        .next()
                        .map(|_| StreamMessage::redacted_thinking())
                })
        }
        "user" => {
            let block = ClaudeRecord::new(json).blocks_of("tool_result").next()?;
            let body = &block["content"];
            let content = match body.as_str() {
                Some(text) => text.into(),
                None => body
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| json_str(v, "text"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
            Some(StreamMessage::ToolResult {
                content,
                is_error: block["is_error"] == true,
                tool_use_id: json_str(block, "tool_use_id").map(str::to_owned),
            })
        }
        "result" => {
            if json["is_error"] == true {
                let error_message = json["errors"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("; ")
                    })
                    .or_else(|| json_str(json, "result").map(str::to_owned))
                    .unwrap_or_else(|| "Unknown error".into());
                return Some(StreamMessage::Error {
                    message: error_message,
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: None,
                });
            }
            Some(StreamMessage::Done {
                result: json_str(json, "result").unwrap_or_default().into(),
                session_id: claude_session_id(json),
            })
        }
        _ => None,
    }
}

fn claude_session_id(json: &Value) -> Option<String> {
    json.get("session_id")
        .or_else(|| json.get("sessionId"))
        .and_then(|value| value.as_str())
        .map(String::from)
}

pub fn observe_stream_context(json: &Value, state: &mut StreamLineState) {
    let row = ClaudeRecord::new(json);
    if row.kind == Kind::Assistant {
        for block in row.blocks_of("tool_use") {
            if let (Some(id), Some(name)) = (json_str(block, "id"), json_str(block, "name")) {
                state.tool_use_names.insert(id.into(), name.into());
            }
        }
    } else if json["type"] == "system"
        && json["subtype"] == "task_started"
        && let Some(id) = json_str(json, "task_id")
    {
        state.task_starts.insert(
            id.into(),
            TaskStartInfo {
                tool_use_id: json_str(json, "tool_use_id").map(str::to_owned),
                task_type: json_str(json, "task_type").map(str::to_owned),
            },
        );
    }
}

pub fn classify_task_notification_kind(
    json: &Value,
    state: &StreamLineState,
) -> TaskNotificationKind {
    if let Some(kind) =
        json_str(json, "task_notification_kind").and_then(TaskNotificationKind::from_label)
    {
        return kind;
    }

    let task_id = json_str(json, "task_id");
    let task_info = task_id.and_then(|id| state.task_starts.get(id));
    let tool_use_id = json_str(json, "tool_use_id")
        .or_else(|| task_info.and_then(|info| info.tool_use_id.as_deref()));
    let tool_name = tool_use_id.and_then(|id| state.tool_use_names.get(id).map(String::as_str));
    let task_type = task_info.and_then(|info| info.task_type.as_deref());
    let summary = json_str(json, "summary").map(str::trim).unwrap_or("");

    if tool_name == Some("Monitor")
        || task_type == Some("monitor")
        || summary.starts_with("Monitor event:")
    {
        return TaskNotificationKind::MonitorAutoTurn;
    }

    if task_type == Some("local_agent") {
        return TaskNotificationKind::Subagent;
    }

    TaskNotificationKind::Background
}

/// Extract tool_use blocks that appear after an initial text block in a single
/// assistant event so downstream relay logic sees both narration and tools.
pub fn parse_assistant_extra_tool_uses(json: &Value) -> Vec<StreamMessage> {
    let row = ClaudeRecord::new(json);
    if row.kind != Kind::Assistant {
        return Vec::new();
    }
    row.blocks()
        .iter()
        .skip_while(|b| text_block(b).is_none())
        .filter(|b| b["type"] == "tool_use")
        .filter_map(parse_claude_tool_use)
        .collect()
}

fn text_block(block: &Value) -> Option<&str> {
    json_str(block, "text").filter(|s| block["type"] == "text" && !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// #3292 non-regression: normal assistant text still counts as harvested
    /// content, while the following `Done` terminator does not inflate the
    /// count.
    #[test]
    fn assistant_text_plus_done_counts_text_only() {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamLineState::new();
        assert!(process_stream_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}"#,
            &sender,
            &mut state,
        ));
        assert!(process_stream_line(
            r#"{"type":"system","subtype":"stop_hook_summary","session_id":"sess-text"}"#,
            &sender,
            &mut state,
        ));

        assert_eq!(state.forwarded_message_count, 1);
        assert_eq!(state.forwarded_assistant_text_bytes, 5);
        let messages: Vec<_> = receiver.try_iter().collect();
        assert!(messages.iter().any(
            |message| matches!(message, StreamMessage::Text { content } if content == "hello")
        ));
        assert!(messages.iter().any(
            |message| matches!(message, StreamMessage::Done { session_id, .. } if session_id.as_deref() == Some("sess-text"))
        ));
    }

    #[test]
    fn assistant_usage_emits_complete_active_snapshot_before_done() {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamLineState::new();

        assert!(process_stream_line(
            r#"{"type":"assistant","message":{"model":"routed-sonnet[1m]","usage":{"input_tokens":560000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0},"content":[]}}"#,
            &sender,
            &mut state,
        ));

        let messages: Vec<_> = receiver.try_iter().collect();
        assert!(matches!(
            messages.as_slice(),
            [StreamMessage::ActiveUsageSnapshot {
                model,
                input_tokens: 560_000,
                cache_create_tokens: 0,
                cache_read_tokens: 0,
            }] if model.as_deref() == Some("routed-sonnet[1m]")
        ));
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, StreamMessage::Done { .. }))
        );
    }

    #[test]
    fn active_snapshot_does_not_inherit_a_previous_record_model() {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamLineState::new();
        assert!(process_stream_line(
            r#"{"type":"assistant","message":{"model":"old-route[1m]","content":[]}}"#,
            &sender,
            &mut state,
        ));
        assert!(process_stream_line(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":560000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0},"content":[]}}"#,
            &sender,
            &mut state,
        ));

        let messages: Vec<_> = receiver.try_iter().collect();
        assert!(matches!(
            messages.as_slice(),
            [StreamMessage::ActiveUsageSnapshot { model: None, .. }]
        ));
    }

    #[test]
    fn assistant_usage_without_complete_triple_does_not_emit_active_snapshot() {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamLineState::new();
        assert!(process_stream_line(
            r#"{"type":"assistant","message":{"model":"routed-sonnet[1m]","usage":{"input_tokens":560000,"cache_read_input_tokens":0},"content":[]}}"#,
            &sender,
            &mut state,
        ));
        assert!(receiver.try_iter().next().is_none());
    }

    /// #3281 zero side: a transcript window containing ONLY housekeeping lines
    /// (queued-prompt attachment / last-prompt / ai-title / mode records /
    /// `turn_duration` telemetry) harvests nothing — the counters stay 0 even
    /// though `turn_duration` still reaches the bridge as a `StatusUpdate`.
    /// This is the substrate of the `Completed`-only zero-harvest gate: such a
    /// read may complete via an uncounted synthetic idle-timeout `Done`, and
    /// the producer-exit log must then report `lines=0` as a REAL measurement.
    #[test]
    fn housekeeping_only_window_harvests_nothing() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut state = StreamLineState::new();
        for line in [
            r#"{"type":"attachment","attachment":{"kind":"queued-prompt"}}"#,
            r#"{"type":"last-prompt","prompt":"hi"}"#,
            r#"{"type":"ai-title","title":"greeting"}"#,
            r#"{"type":"mode","mode":"default"}"#,
            r#"{"type":"permission-mode","mode":"default"}"#,
            r#"{"type":"system","subtype":"turn_duration","durationMs":10298}"#,
        ] {
            assert!(process_stream_line(line, &sender, &mut state));
        }
        assert_eq!(
            state.forwarded_message_count, 0,
            "housekeeping-only window must count zero harvested messages"
        );
        assert_eq!(
            state.forwarded_assistant_text_bytes, 0,
            "housekeeping-only window must harvest zero assistant text bytes"
        );
        let forwarded: Vec<_> = receiver.try_iter().collect();
        assert!(
            forwarded
                .iter()
                .all(|message| matches!(message, StreamMessage::StatusUpdate { .. })),
            "only status telemetry may reach the bridge from housekeeping lines: {forwarded:?}"
        );
        assert!(
            !forwarded.is_empty(),
            "turn_duration must still reach the bridge as StatusUpdate telemetry"
        );
    }

    #[test]
    fn typed_completion_shadow_has_zero_stream_authority_even_on_replay() {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamLineState::new();
        let typed =
            crate::services::task_completion_v1::TaskCompletionV1::codex_background_completed()
                .encode_canonical()
                .unwrap();

        for _ in 0..4 {
            assert!(process_stream_line(&typed, &sender, &mut state));
        }

        assert!(receiver.try_iter().next().is_none());
        assert_eq!(state, StreamLineState::new());
    }

    #[test]
    fn rejected_candidate_is_consumed_without_legacy_downgrade() {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamLineState::new();
        let rejected = r#"{"type":"system","subtype":"task_completion","schema":"task_completion.v1","producer":"agentdesk.codex_tmux_wrapper","kind":"background","status":"completed","task_id":"codex-background-event","tool_use_id":null,"summary":"must not downgrade"}"#;

        assert!(process_stream_line(rejected, &sender, &mut state));
        assert!(receiver.try_iter().next().is_none());
        assert_eq!(state, StreamLineState::new());
    }

    #[test]
    fn legacy_plus_typed_emits_one_legacy_notification_only() {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamLineState::new();
        let legacy = r#"{"type":"system","subtype":"task_notification","task_id":"codex-background-event","status":"completed","summary":"CI green","task_notification_kind":"background"}"#;
        let typed =
            crate::services::task_completion_v1::TaskCompletionV1::codex_background_completed()
                .encode_canonical()
                .unwrap();

        assert!(process_stream_line(legacy, &sender, &mut state));
        assert!(process_stream_line(&typed, &sender, &mut state));

        let messages: Vec<_> = receiver.try_iter().collect();
        assert!(matches!(
            messages.as_slice(),
            [StreamMessage::TaskNotification { summary, .. }] if summary == "CI green"
        ));
        assert_eq!(state.forwarded_message_count, 1);
        assert!(state.final_result.is_none());
    }

    #[test]
    fn process_stream_line_emits_workflow_status_events() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut state = StreamLineState::new();

        assert!(process_stream_line(
            r#"{"type":"system","subtype":"task_progress","task_id":"wf-1","workflow_progress":[{"type":"workflow_phase","index":1,"title":"P1"},{"type":"workflow_agent","index":1,"label":"pinger","phaseIndex":1,"phaseTitle":"P1","state":"progress"}]}"#,
            &sender,
            &mut state,
        ));

        let message = receiver
            .try_iter()
            .find(|message| matches!(message, StreamMessage::StatusEvents { .. }))
            .expect("workflow status events");
        let StreamMessage::StatusEvents { events } = message else {
            panic!("expected StatusEvents");
        };
        assert_eq!(
            events,
            vec![
                crate::services::agent_protocol::StatusEvent::WorkflowPhase {
                    task_id: Some("wf-1".to_string()),
                    index: 1,
                    title: "P1".to_string()
                },
                crate::services::agent_protocol::StatusEvent::WorkflowAgent {
                    task_id: Some("wf-1".to_string()),
                    index: 1,
                    label: "pinger".to_string(),
                    phase_index: Some(1),
                    phase_title: Some("P1".to_string()),
                    state: "progress".to_string()
                }
            ]
        );
    }
}
