use super::{
    SessionTranscriptEvent, SessionTranscriptEventKind, WatcherToolState, format_tool_input,
    push_transcript_event,
};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use chrono::{DateTime, Utc};
use serde_json::Value;

#[derive(Clone)]
pub(super) struct NativeClaudeRun {
    started_at: Option<DateTime<Utc>>,
}

impl NativeClaudeRun {
    fn offset_ms(&self, record: &Value) -> Option<i64> {
        let started_at = self.started_at?;
        let called_at = claude_transcript_line_timestamp(record)?;
        (called_at >= started_at).then_some((called_at - started_at).num_milliseconds())
    }
}

impl WatcherToolState {
    pub(in crate::services::discord) fn for_native_claude_run(
        started_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            native_claude_run: Some(NativeClaudeRun { started_at }),
            ..Self::new()
        }
    }

    pub(super) fn record_tool_use(&mut self, record: &Value, block: &Value) {
        self.any_tool_used = true;
        self.has_post_tool_text = false;
        let name = block.get("name").and_then(Value::as_str).unwrap_or("Tool");
        let input = block.get("input").map(Value::to_string).unwrap_or_default();
        let summary = format_tool_input(name, &input);
        let display = if summary.is_empty() {
            format!("⚙ {name}")
        } else {
            let truncated: String = summary.chars().take(500).collect();
            format!("⚙ {name}: {truncated}")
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
                .map(str::to_owned);
            event.offset_ms = run.offset_ms(record);
        }
        push_transcript_event(&mut self.transcript_events, event);
    }
}
