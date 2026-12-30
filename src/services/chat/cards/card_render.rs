use super::super::{session_notice as inline, tui_task_card as card};
use super::*;
use crate::domain::outbound::alert_origin::prepend_inline_operational_alert_origin;

impl TaskCardPayload {
    pub(super) fn is_monitor(&self) -> bool {
        matches!(self, Self::Task(note) if note.summary.as_deref().unwrap_or("").trim_start().starts_with("Monitor event"))
    }

    pub(super) fn is_completion_card(&self) -> bool {
        match self {
            Self::Part { .. } => true,
            Self::Task(note) => card::has_completion_body(note),
            Self::Subagent(card) => card.lines().skip(1).any(|line| !line.trim().is_empty()),
        }
    }

    pub(super) fn card_status(&self) -> Option<&'static str> {
        if !self.is_completion_card() {
            return None;
        }
        let icon = match self {
            Self::Part { status, .. } => return *status,
            Self::Task(note) => card::note_title(note).0,
            Self::Subagent(text) => text.split_whitespace().next()?,
        };
        Some(match icon {
            "❌" => "실패",
            "🛑" => "멈춤",
            "✅" => "완료",
            _ => "진행 중",
        })
    }

    pub(super) fn monitor_fingerprint(&self) -> String {
        let Self::Task(note) = self else {
            return content_hash(&format!("{self:?}"));
        };
        full_fingerprint(&[
            "monitor-observation-v1",
            note.task_id.as_deref().unwrap_or(""),
            note.tool_use_id.as_deref().unwrap_or(""),
            note.status.as_deref().unwrap_or(""),
            &card::decode_entities_once(note.summary.as_deref().unwrap_or("")),
            &card::decode_entities_once(note.result.as_deref().unwrap_or("")),
        ])
    }

    pub(super) fn render(&self, count: u64) -> String {
        match self {
            Self::Part { content, .. } => content.clone(),
            Self::Task(note) if self.is_completion_card() => {
                card::format_task_notification_card(note, count)
            }
            Self::Task(note) => {
                if self.is_monitor() {
                    let summary = card::decode_entities_once(note.summary.as_deref().unwrap_or(""));
                    let result = card::decode_entities_once(note.result.as_deref().unwrap_or(""));
                    let description = summary
                        .trim()
                        .strip_prefix("Monitor event:")
                        .unwrap_or(&summary)
                        .trim()
                        .trim_matches('"');
                    let description =
                        card::truncate_chars_ascii(&inline::preview(description), 200);
                    let detail = if result.trim().is_empty() {
                        description
                    } else {
                        format!("{description}: {}", inline::preview(&result))
                    };
                    inline::finish(format!("-# 📡 {detail} · {count}회"))
                } else {
                    let (icon, detail) = card::note_title(note);
                    prepend_inline_operational_alert_origin(&inline::subtext(icon, &detail))
                }
            }
            Self::Subagent(text) if self.is_completion_card() => text.clone(),
            Self::Subagent(text) => {
                let line = text.lines().next().unwrap_or_default();
                let (icon, header) = line.split_once(' ').unwrap_or(("📋", line));
                inline::subtext(icon, header)
            }
        }
    }
}
