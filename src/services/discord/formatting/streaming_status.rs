use super::*;

pub fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        s.len()
    } else {
        let mut i = index;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

#[cfg(test)]
pub(super) fn char_count(s: &str) -> usize {
    s.chars().count()
}

use crate::domain::message_split::{byte_index_at_discord_message_units, discord_message_units};

fn tool_status_identity(line: &str) -> (&str, &str) {
    let trimmed = line.trim();
    if trimmed.starts_with("💭") {
        return ("thinking", "thinking");
    }
    if let Some(stripped) = trimmed
        .strip_prefix("⚙")
        .or_else(|| trimmed.strip_prefix("✓"))
        .or_else(|| trimmed.strip_prefix("✗"))
    {
        let stripped = stripped.trim();
        return ("tool", stripped);
    }
    ("other", trimmed)
}

pub fn preserve_previous_tool_status(
    prev_tool_status: &mut Option<String>,
    current_tool_line: Option<&str>,
    next_tool_line: Option<&str>,
) {
    let Some(current) = current_tool_line
        .map(str::trim)
        .filter(|line| !line.is_empty())
    else {
        return;
    };

    if let Some(next) = next_tool_line
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if current == next || tool_status_identity(current) == tool_status_identity(next) {
            return;
        }
    }

    if prev_tool_status.as_deref().map(str::trim) == Some(current) {
        return;
    }

    *prev_tool_status = Some(current.to_string());
}

pub fn build_queued_placeholder(started_at_unix: i64) -> String {
    [
        "📬 **메시지 대기 중**".to_string(),
        "> **사유**: 앞선 턴 진행 중".to_string(),
        format!("> **시작**: <t:{started_at_unix}:R>"),
        "현재 진행 중인 턴 완료 후 처리 시작합니다.".to_string(),
        PLACEHOLDER_PROBE_MARKER.to_string(),
    ]
    .join("\n")
}

pub fn build_processing_status_block(indicator: &str) -> String {
    format!("{indicator} 계속 처리 중")
}
