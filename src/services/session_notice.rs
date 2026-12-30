use super::tui_task_card;
use crate::utils::format::normalize_line_separators;

pub mod injected_prompt_policy;
pub mod input_notice;
pub mod observed_prompt_decision;

pub fn public_input(text: &str) -> &str {
    if text.contains("운영 알림을 확인해 주세요.") && text.contains("dcserver.stdout.log")
    {
        return "운영 알림";
    }
    let mut body = text;
    for marker in [
        "[/iMessage reply contract]",
        "\n[감지 내용]\n",
        "\n> [감지 내용]\n",
    ] {
        if let Some((_, output)) = body.split_once(marker) {
            body = output.trim_start();
        }
    }
    if let Some((user, footer)) = body.rsplit_once("\n\n──────────\n")
        && (footer.starts_with("📨 **회신 필수 계약**")
            || footer.starts_with("📭 **회신 불필요 계약**"))
    {
        body = user;
    }
    for prefix in ["회신: python3 ", "답장 대상 원문: python3 "] {
        if let Some((user, command)) = body.trim_end().rsplit_once('\n')
            && command.trim_start_matches("> ").trim().starts_with(prefix)
            && command.contains("imsg_reply.py")
        {
            body = user.trim_end();
        }
    }
    body
}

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
    let mut escaped = tui_task_card::truncate_chars_ascii(&escape(&first), 600);
    if remaining > 0 {
        escaped.push_str(&format!(" (+{remaining}줄)"));
    }
    escaped
}

fn escape(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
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
    escaped
}

pub fn notification(icon: &str, text: &str) -> String {
    let text = normalize_line_separators(&tui_task_card::strip_terminal_controls(text));
    let body = escape(text.trim()).replace('\n', "\n-# ");
    format!("-# {icon} {body}")
}

pub fn subtext(icon: &str, text: &str) -> String {
    finish(format!("-# {icon} {}", preview(text)))
}

pub fn finish(text: String) -> String {
    tui_task_card::truncate_chars_ascii(&text, 900)
}

pub fn is_inline(text: &str) -> bool {
    text.starts_with("-# ")
        && !text
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}
