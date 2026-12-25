use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};
use crate::services::discord::formatting::{format_tool_input, truncate_str};
use crate::services::discord::tmux_error_detect::{
    ProviderProseDiagnostic, classify_provider_prose_diagnostic, is_prompt_too_long_message,
};
use crate::services::provider::ProviderKind;
use crate::services::session_backend::StreamLineState;
#[path = "transcript_lines/tool_transcript.rs"]
mod tool_transcript;
use tool_transcript::{NativeRun, tool_id};
#[path = "transcript_lines/native_codex.rs"]
mod native_codex;
pub use native_codex::BackgroundCommandTail;
use native_codex::process_native_codex_messages;

#[derive(Clone)]
pub struct WatcherToolState {
    pub any_tool_used: bool,
    pub has_post_tool_text: bool,
    pub transcript_events: Vec<SessionTranscriptEvent>,
    prose_diagnostics_recorded: [bool; ProviderProseDiagnostic::COUNT],
    codex_rollout: crate::services::codex_tui::rollout_tail::RolloutRecordDecoder,
    native_codex_enabled: bool,
    native_run: Option<NativeRun>,
}

impl WatcherToolState {
    pub fn new() -> Self {
        Self {
            any_tool_used: false,
            has_post_tool_text: false,
            transcript_events: Vec::new(),
            prose_diagnostics_recorded: [false; ProviderProseDiagnostic::COUNT],
            codex_rollout: Default::default(),
            native_codex_enabled: false,
            native_run: None,
        }
    }

    pub fn set_provider(&mut self, provider: &ProviderKind) {
        self.native_codex_enabled = *provider == ProviderKind::Codex;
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

    fn record_assistant_text(&mut self, text: &str, model: Option<&str>) {
        SessionTranscriptEvent::append(
            &mut self.transcript_events,
            SessionTranscriptEvent {
                content: text.to_string(),
                model: model.map(str::to_owned),
                status: Some("success".to_string()),
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Assistant)
            },
        );
        if self.any_tool_used {
            self.has_post_tool_text = true;
        }
    }
}

pub fn process_watcher_lines(
    lines: &str,
    state: &mut StreamLineState,
    full_response: &mut String,
    tool_state: &mut WatcherToolState,
) {
    for line in lines.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let event_type = val.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if tool_state.native_codex_enabled
                && let Some(messages) = tool_state.codex_rollout.decode(&val)
            {
                process_native_codex_messages(&val, messages, state, full_response, tool_state);
                continue;
            }
            if tool_state.observe_native_claude_record(&val) {
                continue;
            }
            match event_type {
                "assistant" => {
                    if let Some(message) = val.get("message") {
                        state.observe_assistant_usage(&val);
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
                                            tool_state.record_assistant_text(
                                                text,
                                                message["model"].as_str(),
                                            );
                                        }
                                    } else if block_type == Some("tool_use") {
                                        tool_state.record_tool_use(&val, block);
                                    } else if block_type == Some("thinking") {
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
                "content_block_delta" => {
                    if let Some(text) = val["delta"]["text"].as_str() {
                        full_response.push_str(text);
                        if tool_state.any_tool_used {
                            tool_state.has_post_tool_text = true;
                        }
                    }
                }
                "result" => {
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

                    let is_prompt_too_long = is_error && is_prompt_too_long_message(&result_str);
                    if !is_prompt_too_long && !result_str.is_empty() {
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
                    strip_leading_tui_response_chrome_in_place(full_response);
                }
                "system" if val["subtype"] == "stop_hook_summary" => {
                    strip_leading_tui_response_chrome_in_place(full_response);
                }
                _ => {}
            }
        } else if let Some(diagnostic) = classify_provider_prose_diagnostic(trimmed) {
            tool_state.record_provider_prose_diagnostic(diagnostic);
        }
    }
}

fn strip_leading_tui_response_chrome_in_place(full_response: &mut String) {
    let cleaned = crate::services::discord::response_sanitizer::strip_leading_tui_response_chrome(
        full_response,
    );
    if cleaned != *full_response {
        full_response.clear();
        full_response.push_str(&cleaned);
    }
}

#[cfg(test)]
#[path = "transcript_lines/tests/compact_summary_tests.rs"]
mod compact_summary_tests;

#[cfg(test)]
#[path = "transcript_lines/tests.rs"]
mod tests;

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
