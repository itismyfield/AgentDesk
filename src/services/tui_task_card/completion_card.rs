use super::{
    BACKGROUND_COMMAND, TaskNotification, clamp_discord_message_content, decode_entities_once,
    extract_pr_urls, format_duration_ms, render_result_preview, sanitize_oneline, status_icon,
};

pub fn format_task_notification_card(note: &TaskNotification, update_count: u64) -> String {
    let (icon, title) = note_title(note);
    let mut lines = vec!["### 작업 집계".into(), sanitize_oneline(&title)];
    if update_count > 1 {
        lines.push(format!("갱신 {update_count}회"))
    }
    let result = decode_entities_once(note.result.as_deref().unwrap_or_default());
    lines.push(render_result_preview(&result));
    for url in extract_pr_urls(&result) {
        lines.push(url.to_string())
    }
    if icon != "✅" {
        lines.push("작업 기록을 확인해 주세요.".into());
    }
    let mut usage = Vec::new();
    if let Some(n) = note
        .agent_count
        .as_deref()
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|n| *n > 1)
    {
        usage.push(format!("에이전트 {n}명"))
    }
    if let Some(n) = note.tool_uses.as_deref() {
        usage.push(format!("도구 {}회", sanitize_oneline(n)))
    }
    if let Some(elapsed) = note
        .duration_ms
        .as_deref()
        .and_then(format_duration_ms)
        .or_else(|| note.duration.as_deref().map(sanitize_oneline))
    {
        usage.push(format!("소요 {elapsed}"))
    }
    if let Some(n) = note.subagent_tokens.as_deref().and_then(|n| n.parse().ok()) {
        usage.push(format!("{} 토큰", compact_tokens(n)))
    }
    if !usage.is_empty() {
        lines.push(format!("-# {}", usage.join(" · ")))
    }
    clamp_discord_message_content(&lines.join("\n"))
}

pub fn note_title(note: &TaskNotification) -> (&'static str, String) {
    let summary = decode_entities_once(note.summary.as_deref().unwrap_or(""));
    let anchors = [
        "<task-notification>",
        "<task-id>",
        "<tool-use-id>",
        "<output-file>",
    ];
    let summary = summary
        .lines()
        .filter(|line| !anchors.iter().any(|anchor| line.contains(anchor)))
        .collect::<Vec<_>>()
        .join("\n");
    let status = note.status.as_deref().unwrap_or_default();
    let summary = summary.trim();
    if !summary.is_empty() && super::has_completion_body(note) {
        let (icon, fallback) = notice_title(status, "");
        return named_title(icon, summary)
            .unwrap_or_else(|| (icon, format!("{fallback} · {summary}")));
    }
    notice_title(status, summary)
}

pub fn notice_title(status: &str, summary: &str) -> (&'static str, String) {
    let icon = match status.trim() {
        "killed" | "interrupted" | "terminated" => "🛑",
        _ => status_icon(status),
    };
    if !summary.is_empty() {
        return named_title(icon, summary).unwrap_or_else(|| (icon, summary.to_owned()));
    }
    let fallback = match icon {
        "✅" => "작업 완료",
        "❌" => "작업 실패",
        "🛑" => "작업 멈춤",
        _ if !status.is_empty() => return (icon, format!("작업 {status}")),
        _ => "작업 알림",
    };
    (icon, fallback.into())
}

fn named_title(icon: &'static str, summary: &str) -> Option<(&'static str, String)> {
    let (kind, quoted) = summary.split_once(" \"")?;
    let (name, ending) = quoted.rsplit_once("\" ")?;
    if name.trim().is_empty() {
        return None;
    }
    let (subject, done) = match kind {
        BACKGROUND_COMMAND => ("", "끝남"),
        "Agent" | "Background agent" => ("에이전트 ", "완료"),
        "Dynamic workflow" => ("워크플로 ", "완료"),
        _ => return None,
    };
    let action = match (icon, ending) {
        ("✅", "completed" | "finished") => done,
        ("🛑", _) => "멈춤",
        ("❌", "failed") => "실패",
        ("✅", "completed (exit code 0)") if kind == BACKGROUND_COMMAND => done,
        _ if kind == BACKGROUND_COMMAND => {
            let code = match icon {
                "✅" => ending
                    .strip_prefix("completed (exit code ")?
                    .strip_suffix(')')?,
                "❌" => ending.strip_prefix("failed with exit code ")?,
                _ => return None,
            };
            let (icon, action) = match (icon, code.parse::<i64>().ok()?) {
                ("❌", 130 | 137 | 143 | 144) => ("🛑", "멈춤"),
                ("❌", _) => (icon, "실패"),
                _ => (icon, done),
            };
            return Some((icon, format!("{action} · {name} (코드 {code})")));
        }
        _ => return None,
    };
    Some((icon, format!("{subject}{action} · {name}")))
}

fn compact_tokens(tokens: u128) -> String {
    for (scale, suffix) in [
        (1_000_000_000_000, "t"),
        (1_000_000_000, "b"),
        (1_000_000, "m"),
        (1_000, "k"),
    ] {
        if tokens >= scale {
            let whole = tokens / scale;
            let decimal = (tokens % scale) / (scale / 10);
            return if decimal == 0 {
                format!("{whole}{suffix}")
            } else {
                format!("{whole}.{decimal}{suffix}")
            };
        }
    }
    tokens.to_string()
}
