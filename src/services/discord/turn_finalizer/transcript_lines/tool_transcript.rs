use super::{
    SessionTranscriptEvent, SessionTranscriptEventKind, WatcherToolState, format_tool_input,
};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use chrono::{DateTime, Utc};
use serde_json::Value;

#[derive(Clone)]
pub(super) enum NativeRun {
    Claude(Option<DateTime<Utc>>),
    Codex(Option<DateTime<Utc>>),
}

impl NativeRun {
    fn offset_ms(&self, record: &Value) -> Option<i64> {
        let started_at = match self {
            Self::Claude(start) | Self::Codex(start) => *start,
        }?;
        let called_at = claude_transcript_line_timestamp(record)?;
        (called_at >= started_at).then_some((called_at - started_at).num_milliseconds())
    }

    fn parent_span_id(&self, record: &Value) -> Option<String> {
        if !matches!(self, Self::Claude(_)) {
            return None;
        }
        ["parent_tool_use_id", "parentToolUseId"]
            .into_iter()
            .find_map(|key| record.get(key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    }
}

impl WatcherToolState {
    pub(in crate::services::discord) fn for_native_claude_run(
        started_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            native_run: Some(NativeRun::Claude(started_at)),
            ..Self::new()
        }
    }

    pub fn restore_native_codex(
        &mut self,
        decoder: crate::services::codex_tui::rollout_tail::RolloutRecordDecoder,
        response: &mut String,
    ) {
        *response = decoder.response().to_string();
        self.native_run = decoder.has_started_turn().then_some(NativeRun::Codex(None));
        self.codex_rollout = decoder;
    }

    pub(super) fn observe_native_codex_run(&mut self, record: &Value) {
        if self.native_run.is_none()
            && record["payload"]["type"] == "task_started"
            && self.codex_rollout.reading_started_turn()
        {
            self.native_run = Some(NativeRun::Codex(claude_transcript_line_timestamp(record)));
        }
    }

    pub(super) fn native_codex_call_timestamp(&self, record: &Value) -> Value {
        if self.codex_rollout.reading_started_turn() {
            record["timestamp"].clone()
        } else {
            Value::Null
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
        if let Some(run) = &self.native_run {
            event.span_id = block["id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned);
            event.parent_span_id = run.parent_span_id(record);
            event.offset_ms = run.offset_ms(record);
        }
        SessionTranscriptEvent::append(&mut self.transcript_events, event);
    }
}
