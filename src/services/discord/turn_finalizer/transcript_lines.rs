use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};
use crate::services::agent_protocol::{StatusEvent, TaskNotificationKind};
use crate::services::discord::formatting::{format_tool_input, truncate_str};
use crate::services::discord::placeholder_live_events::{
    RecentPlaceholderEvent, events_from_json, status_events_from_json,
};
use crate::services::discord::tmux_error_detect::{
    ProviderProseDiagnostic, classify_provider_prose_diagnostic, is_prompt_too_long_message,
};
use crate::services::discord::turn_bridge::merge_task_notification_kind;
use crate::services::provider::ProviderKind;
use crate::services::session_backend::{
    StreamLineState, classify_task_notification_kind, observe_stream_context,
};
#[path = "transcript_lines/tool_transcript.rs"]
mod tool_transcript;
use tool_transcript::NativeRun;
#[path = "transcript_lines/native_codex.rs"]
mod native_codex;
use native_codex::process_native_codex_messages;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WatcherLineOutcome {
    pub found_result: bool,
    pub terminal_kind: Option<WatcherTerminalKind>,
    pub terminal_evidence_offset: Option<u64>,
    pub pre_turn_bytes_skipped: usize,
    pub soft_terminal_candidate: bool,
    pub is_prompt_too_long: bool,
    pub stale_resume_detected: bool,
    pub auto_compacted: bool,
    pub task_notification_kind: Option<TaskNotificationKind>,
    pub task_notification_context:
        Option<super::super::task_notification_delivery::TaskNotificationContext>,
    pub assistant_text_seen: bool,
}

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WatcherTerminalKind {
        HardResult => "hard_result",
        SoftStopHookSummary => "soft_stop_hook_summary",
        SoftUserBoundary => "soft_user_boundary",
    }
    pub(in crate::services::discord) fn as_str(self) -> &'static str
);

#[derive(Clone)]
pub struct WatcherToolState {
    pub current_tool_line: Option<String>,
    pub prev_tool_status: Option<String>,
    pub in_thinking: bool,
    pub any_tool_used: bool,
    pub has_post_tool_text: bool,
    pub transcript_events: Vec<SessionTranscriptEvent>,
    prose_diagnostics_recorded: [bool; ProviderProseDiagnostic::COUNT],
    placeholder_events: Vec<RecentPlaceholderEvent>,
    status_events: Vec<StatusEvent>,
    codex_rollout: crate::services::codex_tui::rollout_tail::RolloutRecordDecoder,
    native_codex_enabled: bool,
    codex_timings: Option<Box<native_codex::CodexTimings>>,
    native_run: Option<NativeRun>,
    pub summary_outcome: crate::services::discord::turn_end_summary::WatcherOutcome,
}

impl WatcherToolState {
    pub fn new() -> Self {
        Self {
            current_tool_line: None,
            prev_tool_status: None,
            in_thinking: false,
            any_tool_used: false,
            has_post_tool_text: false,
            transcript_events: Vec::new(),
            prose_diagnostics_recorded: [false; ProviderProseDiagnostic::COUNT],
            placeholder_events: Vec::new(),
            status_events: Vec::new(),
            codex_rollout: Default::default(),
            native_codex_enabled: false,
            codex_timings: None,
            native_run: None,
            summary_outcome: Default::default(),
        }
    }

    pub fn set_provider(&mut self, provider: &ProviderKind) {
        self.native_codex_enabled = *provider == ProviderKind::Codex;
    }

    fn record_placeholder_events_from_json(&mut self, value: &serde_json::Value) {
        self.placeholder_events.extend(events_from_json(value));
        self.status_events.extend(status_events_from_json(value));
    }

    pub(in crate::services::discord) fn take_placeholder_events(
        &mut self,
    ) -> Vec<RecentPlaceholderEvent> {
        std::mem::take(&mut self.placeholder_events)
    }

    pub(in crate::services::discord) fn take_status_events(&mut self) -> Vec<StatusEvent> {
        std::mem::take(&mut self.status_events)
    }

    fn set_current_tool_line(&mut self, next_tool_line: Option<String>) {
        let current_tool_line = self.current_tool_line.clone();
        crate::services::discord::formatting::preserve_previous_tool_status(
            &mut self.prev_tool_status,
            current_tool_line.as_deref(),
            next_tool_line.as_deref(),
        );
        self.current_tool_line = next_tool_line;
    }

    fn clear_current_tool_line(&mut self) {
        let current_tool_line = self.current_tool_line.clone();
        crate::services::discord::formatting::preserve_previous_tool_status(
            &mut self.prev_tool_status,
            current_tool_line.as_deref(),
            None,
        );
        self.current_tool_line = None;
    }

    fn record_provider_prose_diagnostic(&mut self, diagnostic: ProviderProseDiagnostic) {
        let recorded = &mut self.prose_diagnostics_recorded[diagnostic.index()];
        if *recorded {
            return;
        }
        *recorded = true;
        SessionTranscriptEvent::append(
            &mut self.transcript_events,
            SessionTranscriptEvent {
                summary: Some(diagnostic.summary().to_string()),
                content: diagnostic.redacted_content().to_string(),
                status: Some("error".to_string()),
                is_error: true,
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Error)
            },
        );
    }

    fn mark_thinking(&mut self) {
        if self.current_tool_line.as_deref() != Some(REDACTED_THINKING_STATUS_LINE) {
            self.set_current_tool_line(Some(REDACTED_THINKING_STATUS_LINE.to_string()));
        }
    }
}

pub fn process_watcher_lines(
    buffer: &mut String,
    state: &mut StreamLineState,
    full_response: &mut String,
    tool_state: &mut WatcherToolState,
) -> WatcherLineOutcome {
    process_watcher_lines_for_turn(buffer, state, full_response, tool_state, None, None)
}

pub fn process_watcher_lines_for_turn(
    buffer: &mut String,
    state: &mut StreamLineState,
    full_response: &mut String,
    tool_state: &mut WatcherToolState,
    buffer_start_offset: Option<u64>,
    turn_start_offset: Option<u64>,
) -> WatcherLineOutcome {
    let (outcome, consumed) = scan_watcher_lines_for_turn(
        buffer,
        state,
        full_response,
        tool_state,
        buffer_start_offset,
        turn_start_offset,
    );
    buffer.drain(..consumed);
    outcome
}

fn scan_watcher_lines_for_turn(
    buffer: &str,
    state: &mut StreamLineState,
    full_response: &mut String,
    tool_state: &mut WatcherToolState,
    buffer_start_offset: Option<u64>,
    turn_start_offset: Option<u64>,
) -> (WatcherLineOutcome, usize) {
    let mut outcome = WatcherLineOutcome::default();
    let mut next_line_offset = buffer_start_offset;
    let mut consumed = 0usize;

    while let Some(pos) = buffer[consumed..].find('\n') {
        let line_start_offset = next_line_offset;
        let line_start = consumed;
        let line_len = pos + 1;
        if let Some(offset) = next_line_offset.as_mut() {
            *offset = offset.saturating_add(line_len as u64);
        }
        let line = &buffer[line_start..line_start + line_len];
        consumed += line_len;
        let trimmed = line.trim();
        let pre_turn_line = should_skip_pre_turn_line(turn_start_offset, line_start_offset);
        if trimmed.is_empty() {
            if pre_turn_line {
                outcome.pre_turn_bytes_skipped =
                    outcome.pre_turn_bytes_skipped.saturating_add(line_len);
            }
            continue;
        }

        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let event_type = val.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if let Some(skip) = pre_turn_line_skip(
                turn_start_offset,
                line_start_offset,
                terminal_kind_for_json_evidence(&val),
            ) {
                tracing::info!(
                    terminal_kind = skip.terminal_kind.as_str(),
                    evidence_offset = skip.evidence_offset,
                    turn_start_offset = skip.turn_start_offset,
                    "tmux watcher skipped terminal evidence before this turn's start offset"
                );
                outcome.pre_turn_bytes_skipped =
                    outcome.pre_turn_bytes_skipped.saturating_add(line_len);
                continue;
            }
            if pre_turn_line {
                outcome.pre_turn_bytes_skipped =
                    outcome.pre_turn_bytes_skipped.saturating_add(line_len);
                continue;
            }
            if tool_state.native_codex_enabled
                && let Some(messages) = tool_state.codex_rollout.decode(&val)
            {
                let native =
                    process_native_codex_messages(&val, messages, state, full_response, tool_state);
                outcome.assistant_text_seen |= native.assistant_text_seen;
                if native.found_result {
                    outcome.found_result = true;
                    outcome.terminal_kind = native.terminal_kind;
                    outcome.terminal_evidence_offset = line_start_offset;
                    break;
                }
                continue;
            }
            if tool_state.observe_native_claude_record(&val) {
                continue;
            }
            tool_state.summary_outcome.observe(&val);
            if event_type == "user" && watcher_user_event_is_prompt_boundary(&val) {
                if outcome.soft_terminal_candidate || !full_response.trim().is_empty() {
                    if !outcome.soft_terminal_candidate {
                        outcome.soft_terminal_candidate = true;
                        outcome.terminal_kind = Some(WatcherTerminalKind::SoftUserBoundary);
                        outcome.terminal_evidence_offset = line_start_offset;
                    }
                    consumed = line_start;
                    break;
                }
            }
            observe_stream_context(&val, state);
            tool_state.record_placeholder_events_from_json(&val);
            match event_type {
                "assistant" => {
                    if let Some(message) = val.get("message") {
                        if let Some(model) = message.get("model").and_then(|value| value.as_str()) {
                            state.last_model = Some(model.to_string());
                        }
                        if let Some(usage) = message.get("usage") {
                            state.saw_per_message_usage = true;
                            state.accum_input_tokens = usage
                                .get("input_tokens")
                                .and_then(|value| value.as_u64())
                                .unwrap_or(0);
                            state.accum_cache_read_tokens = usage
                                .get("cache_read_input_tokens")
                                .and_then(|value| value.as_u64())
                                .unwrap_or(0);
                            state.accum_cache_create_tokens = usage
                                .get("cache_creation_input_tokens")
                                .and_then(|value| value.as_u64())
                                .unwrap_or(0);
                            state.accum_output_tokens = state.accum_output_tokens.saturating_add(
                                usage
                                    .get("output_tokens")
                                    .and_then(|value| value.as_u64())
                                    .unwrap_or(0),
                            );
                        }
                        if let Some(content) = message.get("content") {
                            if let Some(arr) = content.as_array() {
                                for block in arr {
                                    let block_type = block.get("type").and_then(|t| t.as_str());
                                    if block_type == Some("text")
                                        || (block_type == Some("thinking")
                                            && crate::services::claude_tui::transcript_tail::visible_assistant_block_text(block).is_some())
                                    {
                                        if let Some(text) =
                                            crate::services::claude_tui::transcript_tail::visible_assistant_block_text(block)
                                        {
                                            if !full_response.is_empty()
                                                && crate::services::discord::semantic_boundaries::semantic_chunk_separator_needed(
                                                    &full_response,
                                                    text,
                                                )
                                            {
                                                full_response.push_str("\n\n");
                                            }
                                            full_response.push_str(text);
                                            outcome.assistant_text_seen = true;
                                            SessionTranscriptEvent::append(
                                                &mut tool_state.transcript_events,
                                                SessionTranscriptEvent {
                                                    content: text.to_string(),
                                                    model: message["model"].as_str().map(str::to_owned),
                                                    status: Some("success".to_string()),
                                                    ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Assistant)
                                                },
                                            );
                                            if tool_state.any_tool_used {
                                                tool_state.has_post_tool_text = true;
                                            }
                                            tool_state.clear_current_tool_line();
                                        }
                                    } else if block_type == Some("tool_use") {
                                        tool_state.record_tool_use(&val, block);
                                    } else if block_type == Some("thinking") {
                                        tool_state.mark_thinking();
                                        SessionTranscriptEvent::append(
                                            &mut tool_state.transcript_events,
                                            SessionTranscriptEvent::redacted_thinking(),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                "content_block_start" => {
                    if let Some(cb) = val.get("content_block") {
                        let cb_type = cb.get("type").and_then(|t| t.as_str());
                        if cb_type == Some("thinking") {
                            tool_state.in_thinking = true;
                            tool_state.mark_thinking();
                        } else if cb_type == Some("tool_use") {
                            tool_state.any_tool_used = true;
                            tool_state.has_post_tool_text = false;
                            let name = cb.get("name").and_then(|n| n.as_str()).unwrap_or("Tool");
                            tool_state.set_current_tool_line(Some(format!("⚙ {}", name)));
                        }
                    }
                }
                "content_block_delta" => {
                    if let Some(delta) = val.get("delta") {
                        if delta.get("thinking").and_then(|t| t.as_str()).is_some() {
                            tool_state.mark_thinking();
                        } else if let Some(text) = delta.get("text").and_then(|t| t.as_str()) {
                            full_response.push_str(text);
                            outcome.assistant_text_seen = true;
                            if tool_state.any_tool_used {
                                tool_state.has_post_tool_text = true;
                            }
                            tool_state.clear_current_tool_line();
                        }
                    }
                }
                "content_block_stop" => {
                    if tool_state.in_thinking {
                        tool_state.in_thinking = false;
                        tool_state.mark_thinking();
                        SessionTranscriptEvent::append(
                            &mut tool_state.transcript_events,
                            SessionTranscriptEvent::redacted_thinking(),
                        );
                    } else if let Some(line) = tool_state.current_tool_line.clone() {
                        if line.starts_with("⚙") {
                            tool_state.set_current_tool_line(Some(line.replacen("⚙", "✓", 1)));
                        }
                    }
                }
                "result" => {
                    outcome.stale_resume_detected = outcome.stale_resume_detected
                        || crate::services::discord::turn_bridge::result_event_has_stale_resume_error(&val);
                    if let Some(session_id) = val.get("session_id").and_then(|value| value.as_str())
                    {
                        state.last_session_id = Some(session_id.to_string());
                    }
                    let is_error = val
                        .get("is_error")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let result_str = extract_result_error_text(&val);
                    SessionTranscriptEvent::append(
                        &mut tool_state.transcript_events,
                        SessionTranscriptEvent {
                            summary: Some(if result_str.trim().is_empty() {
                                if is_error {
                                    "error".to_string()
                                } else {
                                    "completed".to_string()
                                }
                            } else {
                                truncate_str(&result_str, 120).to_string()
                            }),
                            content: result_str.clone(),
                            model: val["model"].as_str().map(str::to_owned),
                            cost_usd: val["cost_usd"]
                                .as_number()
                                .filter(|n| n.as_f64().is_some_and(|v| v >= 0.0))
                                .cloned(),
                            queued_ms: val["queued_ms"].as_u64(),
                            waiting_ms: val["waiting_ms"].as_u64(),
                            status: Some(if is_error { "error" } else { "success" }.to_string()),
                            is_error,
                            ..SessionTranscriptEvent::new(if is_error {
                                SessionTranscriptEventKind::Error
                            } else {
                                SessionTranscriptEventKind::Result
                            })
                        },
                    );

                    if is_error && is_prompt_too_long_message(&result_str) {
                        outcome.is_prompt_too_long = true;
                    }

                    if !outcome.is_prompt_too_long && !result_str.is_empty() {
                        if full_response.trim().is_empty() {
                            full_response.clear();
                            full_response.push_str(&result_str);
                        } else if tool_state.any_tool_used && !tool_state.has_post_tool_text {
                            let trimmed_result = result_str.trim();
                            let already_present = !trimmed_result.is_empty()
                                && full_response
                                    .trim_end_matches('\n')
                                    .rsplit('\n')
                                    .next()
                                    .map(|last| last.trim() == trimmed_result)
                                    .unwrap_or(false);
                            if !trimmed_result.is_empty() && !already_present {
                                if !full_response.ends_with('\n') {
                                    full_response.push('\n');
                                }
                                full_response.push_str(&result_str);
                            }
                        }
                    }
                    crate::services::session_backend::adopt_terminal_result_usage(&val, state);

                    state.final_result = Some(String::new());
                    strip_leading_tui_response_chrome_in_place(full_response, &mut outcome);
                    outcome.found_result = true;
                    outcome.terminal_kind = Some(WatcherTerminalKind::HardResult);
                    outcome.terminal_evidence_offset = line_start_offset;
                    break;
                }
                "system" => {
                    if val.get("subtype").and_then(|s| s.as_str()) == Some("init")
                        && let Some(session_id) = val
                            .get("session_id")
                            .or_else(|| val.get("sessionId"))
                            .and_then(|value| value.as_str())
                    {
                        state.last_session_id = Some(session_id.to_string());
                    }
                    if let Some(msg) = val.get("message").and_then(|m| m.as_str()) {
                        let lower = msg.to_ascii_lowercase();
                        if lower.contains("compacted")
                            || lower.contains("auto-compact")
                            || lower.contains("conversation has been compressed")
                        {
                            outcome.auto_compacted = true;
                        }
                    }
                    if let Some(subtype) = val.get("subtype").and_then(|s| s.as_str()) {
                        if subtype == "compact" || subtype == "auto_compact" {
                            outcome.auto_compacted = true;
                        }
                        if subtype == "task_notification" {
                            outcome.task_notification_kind = merge_task_notification_kind(
                                outcome.task_notification_kind,
                                classify_task_notification_kind(&val, state),
                            );
                            if let Some(context) = super::super::task_notification_delivery::TaskNotificationContext::from_stream_json(&val, state) {
                                outcome.task_notification_context =
                                    super::super::task_notification_delivery::merge_context(
                                        outcome.task_notification_context.take(),
                                        context,
                                    );
                            }
                        }
                        if subtype == "stop_hook_summary" {
                            if let Some(session_id) = val
                                .get("session_id")
                                .or_else(|| val.get("sessionId"))
                                .and_then(|value| value.as_str())
                            {
                                state.last_session_id = Some(session_id.to_string());
                            }
                            strip_leading_tui_response_chrome_in_place(full_response, &mut outcome);
                            outcome.soft_terminal_candidate = true;
                            outcome.terminal_kind = Some(WatcherTerminalKind::SoftStopHookSummary);
                            outcome.terminal_evidence_offset = line_start_offset;
                        }
                    }
                }
                _ => {}
            }
        } else if pre_turn_line {
            outcome.pre_turn_bytes_skipped =
                outcome.pre_turn_bytes_skipped.saturating_add(line_len);
        } else if let Some(diagnostic) = classify_provider_prose_diagnostic(trimmed) {
            tool_state.record_provider_prose_diagnostic(diagnostic);
        }
    }

    (outcome, consumed)
}

#[derive(Debug, Clone, Copy)]
struct PreTurnTerminalSkip {
    evidence_offset: u64,
    turn_start_offset: u64,
    terminal_kind: WatcherTerminalKind,
}

fn pre_turn_line_skip(
    turn_start_offset: Option<u64>,
    line_start_offset: Option<u64>,
    terminal_kind: Option<WatcherTerminalKind>,
) -> Option<PreTurnTerminalSkip> {
    let terminal_kind = terminal_kind?;
    let evidence_offset = line_start_offset?;
    let turn_start_offset = turn_start_offset?;
    (evidence_offset < turn_start_offset).then_some(PreTurnTerminalSkip {
        evidence_offset,
        turn_start_offset,
        terminal_kind,
    })
}

fn should_skip_pre_turn_line(
    turn_start_offset: Option<u64>,
    line_start_offset: Option<u64>,
) -> bool {
    matches!(
        (line_start_offset, turn_start_offset),
        (Some(line), Some(turn_start)) if line < turn_start
    )
}

fn terminal_kind_for_json_evidence(value: &serde_json::Value) -> Option<WatcherTerminalKind> {
    match value.get("type").and_then(|t| t.as_str()) {
        Some("result") => Some(WatcherTerminalKind::HardResult),
        Some("system")
            if value.get("subtype").and_then(|s| s.as_str()) == Some("stop_hook_summary") =>
        {
            Some(WatcherTerminalKind::SoftStopHookSummary)
        }
        _ => None,
    }
}

fn watcher_user_event_is_prompt_boundary(value: &serde_json::Value) -> bool {
    if value
        .get("isMeta")
        .and_then(serde_json::Value::as_bool)
        .is_some_and(|is_meta| is_meta)
        || crate::services::tui_prompt_dedupe::is_claude_compact_summary(value)
    {
        return false;
    }
    let Some(message) = value.get("message") else {
        return false;
    };
    if message
        .get("role")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|role| role != "user")
    {
        return false;
    }
    message_content_has_user_prompt_text(message)
}

fn message_content_has_user_prompt_text(message: &serde_json::Value) -> bool {
    match message.get("content") {
        Some(serde_json::Value::String(text)) => !text.trim().is_empty(),
        Some(serde_json::Value::Array(items)) => items.iter().any(|item| {
            item.get("text")
                .or_else(|| item.get("input_text"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
        }),
        _ => false,
    }
}

fn strip_leading_tui_response_chrome_in_place(
    full_response: &mut String,
    outcome: &mut WatcherLineOutcome,
) {
    let cleaned = crate::services::discord::response_sanitizer::strip_leading_tui_response_chrome(
        full_response,
    );
    if cleaned != *full_response {
        full_response.clear();
        full_response.push_str(&cleaned);
        if full_response.trim().is_empty() {
            outcome.assistant_text_seen = false;
        }
    }
}

#[cfg(test)]
#[path = "transcript_lines/tests/compact_summary_tests.rs"]
mod compact_summary_tests;

#[cfg(test)]
#[path = "transcript_lines/tests.rs"]
mod tests;

const REDACTED_THINKING_STATUS_LINE: &str = "💭 Thinking...";

fn extract_result_error_text(value: &serde_json::Value) -> String {
    let errors = value
        .get("errors")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::trim))
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    if !errors.trim().is_empty() {
        errors
    } else {
        value
            .get("result")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    }
}
