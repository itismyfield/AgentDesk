use super::tui_task_card;
use crate::utils::format::normalize_line_separators;

pub mod injected_prompt_policy;
pub mod input_notice;
pub mod observed_prompt_decision;

pub fn preview(text: &str) -> String {
    let text = normalize_line_separators(&tui_task_card::strip_terminal_controls(text));
    let mut lines = text.trim().lines();
    let first = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let remaining = lines.count();
    let mut escaped = String::new();
    for ch in first.chars() {
        match ch {
            '\\' | '`' | '*' | '_' | '~' | '|' | '[' | ']' | '#' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            '<' => escaped.push('‹'),
            '>' => escaped.push('›'),
            _ => escaped.push(ch),
        }
    }
    let mut escaped = tui_task_card::truncate_chars_ascii(&escaped, 600);
    if remaining > 0 {
        escaped.push_str(&format!(" (+{remaining}줄)"));
    }
    escaped
}

pub fn subtext(icon: &str, text: &str) -> String {
    finish(format!("-# {icon} {}", preview(text)))
}

pub fn finish(text: String) -> String {
    tui_task_card::clamp_discord_message_content(&tui_task_card::truncate_chars_ascii(&text, 900))
}

pub fn is_inline(text: &str) -> bool {
    text.starts_with("-# ")
        && !text
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}
