use super::*;
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use chrono::{DateTime, Utc};

/// Tracks tool/thinking status during watcher output processing.
#[derive(Clone)]
pub struct WatcherToolState {
    /// Current tool status line (e.g. "⚙ Bash: `ls`")
    pub current_tool_line: Option<String>,
    /// Previous distinct tool/thinking status for 2-line trail rendering.
    pub prev_tool_status: Option<String>,
    pub in_thinking: bool,
    /// Whether any tool_use block has been seen in this turn
    pub any_tool_used: bool,
    /// Whether a text block was streamed after the last tool_use
    pub has_post_tool_text: bool,
    /// Structured transcript events collected during watcher replay
    pub transcript_events: Vec<SessionTranscriptEvent>,
    /// One fixed, redacted event per untyped provider-prose category.
    prose_diagnostics_recorded: [bool; ProviderProseDiagnostic::COUNT],
    /// Recent user-visible tool/system events for Active placeholder cards.
    placeholder_events: Vec<RecentPlaceholderEvent>,
    /// Provider-normalized status events for the status-panel-v2 message.
    status_events: Vec<StatusEvent>,
    pub(super) codex_rollout: crate::services::codex_tui::rollout_tail::RolloutRecordDecoder,
    pub(super) native_codex_enabled: bool,
    native_claude_run: Option<NativeClaudeRun>,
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
            native_claude_run: None,
            summary_outcome: Default::default(),
        }
    }

    pub(in crate::services::discord) fn for_native_claude_run(
        started_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            native_claude_run: Some(NativeClaudeRun { started_at }),
            ..Self::new()
        }
    }

    pub fn set_provider(&mut self, provider: &ProviderKind) {
        self.native_codex_enabled = *provider == ProviderKind::Codex;
    }

    pub fn restore_native_codex(
        &mut self,
        decoder: crate::services::codex_tui::rollout_tail::RolloutRecordDecoder,
        response: &mut String,
    ) {
        *response = decoder.response().to_string();
        self.codex_rollout = decoder;
    }

    pub(super) fn record_placeholder_events_from_json(&mut self, value: &serde_json::Value) {
        self.placeholder_events.extend(events_from_json(value));
        self.status_events.extend(status_events_from_json(value));
    }

    pub(super) fn take_placeholder_events(&mut self) -> Vec<RecentPlaceholderEvent> {
        std::mem::take(&mut self.placeholder_events)
    }

    pub(super) fn take_status_events(&mut self) -> Vec<StatusEvent> {
        std::mem::take(&mut self.status_events)
    }

    pub(super) fn set_current_tool_line(&mut self, next_tool_line: Option<String>) {
        let current_tool_line = self.current_tool_line.clone();
        crate::services::discord::formatting::preserve_previous_tool_status(
            &mut self.prev_tool_status,
            current_tool_line.as_deref(),
            next_tool_line.as_deref(),
        );
        self.current_tool_line = next_tool_line;
    }

    pub(super) fn clear_current_tool_line(&mut self) {
        let current_tool_line = self.current_tool_line.clone();
        crate::services::discord::formatting::preserve_previous_tool_status(
            &mut self.prev_tool_status,
            current_tool_line.as_deref(),
            None,
        );
        self.current_tool_line = None;
    }

    pub(super) fn record_provider_prose_diagnostic(&mut self, diagnostic: ProviderProseDiagnostic) {
        let recorded = &mut self.prose_diagnostics_recorded[diagnostic.index()];
        if *recorded {
            return;
        }
        *recorded = true;
        push_transcript_event(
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

    pub(super) fn mark_thinking(&mut self) {
        if self.current_tool_line.as_deref() != Some(REDACTED_THINKING_STATUS_LINE) {
            self.set_current_tool_line(Some(REDACTED_THINKING_STATUS_LINE.to_string()));
        }
    }

    pub(super) fn record_tool_use(
        &mut self,
        record: &serde_json::Value,
        block: &serde_json::Value,
    ) {
        self.any_tool_used = true;
        self.has_post_tool_text = false;
        let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("Tool");
        let input = block
            .get("input")
            .map(|i| i.to_string())
            .unwrap_or_default();
        let summary = format_tool_input(name, &input);
        let display = if summary.is_empty() {
            format!("⚙ {}", name)
        } else {
            let truncated: String = summary.chars().take(500).collect();
            format!("⚙ {}: {}", name, truncated)
        };
        self.set_current_tool_line(Some(display));
        let mut event = SessionTranscriptEvent {
            tool_name: Some(name.to_string()),
            summary: (!summary.is_empty()).then_some(summary),
            content: input,
            status: Some("running".to_string()),
            ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
        };
        if let Some(run) = &self.native_claude_run {
            event.span_id = block["id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_string);
            event.offset_ms = run.offset_ms(record);
        }
        push_transcript_event(&mut self.transcript_events, event);
    }
}

#[derive(Clone)]
struct NativeClaudeRun {
    started_at: Option<DateTime<Utc>>,
}

impl NativeClaudeRun {
    fn offset_ms(&self, record: &serde_json::Value) -> Option<i64> {
        let started_at = self.started_at?;
        let called_at = claude_transcript_line_timestamp(record)?;
        (called_at >= started_at).then(|| (called_at - started_at).num_milliseconds())
    }
}
