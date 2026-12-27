use super::{
    TaskNotification, clamp_discord_message_content, decode_entities_once, extract_pr_urls,
    format_duration_ms, has_completion_body, render_result_preview, sanitize_multiline,
    sanitize_oneline, status_icon,
};

pub fn format_task_notification_card(note: &TaskNotification, update_count: u64) -> String {
    let completion = has_completion_body(note);
    let status = note.status.as_deref().unwrap_or("");
    let mut header = if completion {
        let (icon, title) = note_title(note);
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("{icon} **{}**", sanitize_oneline(&title))
    } else if status.is_empty() {
        "📋 Task event".into()
    } else {
        format!("{} Task {status}", status_icon(status))
    };
    if update_count > 1 {
        if completion {
            header.push_str(&format!(" · 갱신 {update_count}회"));
        } else {
            header.push_str(&format!(" · updated {update_count}x"));
        }
    }
    let mut lines = vec![header];
    if !completion && let Some(summary) = note.summary.as_deref().filter(|s| !s.is_empty()) {
        lines.push(format!(
            "**{}**",
            sanitize_multiline(&decode_entities_once(summary))
        ));
    }
    if let Some(result) = note.result.as_deref().filter(|s| !s.is_empty()) {
        let result = decode_entities_once(result);
        let prefix = if update_count > 1 { "최신: " } else { "" };
        let body = render_result_preview(&result, prefix);
        if !body.is_empty() {
            lines.push(String::new());
            lines.push(body);
        }
        for url in extract_pr_urls(&result) {
            lines.push(format!("🔗 {url}"));
        }
    }
    let mut footer_parts = Vec::new();
    if !completion && let Some(task_id) = note.task_id.as_deref().filter(|s| !s.is_empty()) {
        let short_id = task_id.trim().chars().take(8).collect::<String>();
        footer_parts.push(format!("task {short_id}"));
    }
    if let Some(agents) = note
        .agent_count
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|n| *n > 1)
    {
        footer_parts.push(if completion {
            format!("에이전트 {agents}명")
        } else {
            format!("{agents} agents")
        });
    }
    if let Some(tool_uses) = note.tool_uses.as_deref().filter(|s| !s.is_empty()) {
        let count = sanitize_oneline(tool_uses);
        footer_parts.push(if completion {
            format!("도구 {count}회")
        } else {
            format!("{count} tools")
        });
    }
    if let Some(duration) = note.duration_ms.as_deref().and_then(format_duration_ms) {
        footer_parts.push(format!("⏱ {duration}"));
    } else if let Some(duration) = note.duration.as_deref().filter(|s| !s.is_empty()) {
        footer_parts.push(format!("⏱ {}", sanitize_oneline(duration)));
    }
    if completion
        && let Some(tokens) = note
            .subagent_tokens
            .as_deref()
            .and_then(|raw| raw.trim().parse::<u128>().ok())
    {
        footer_parts.push(format!("🪙 {} 토큰", compact_tokens(tokens)));
    }
    if note.subagent_tokens.is_none()
        && note.agent_count.is_none()
        && let Some(usage) = note
            .usage
            .as_deref()
            .filter(|s| !s.is_empty() && !s.contains('<'))
            .filter(|s| {
                let normalized = s.to_ascii_lowercase();
                !normalized.contains(" tok") && !normalized.contains("token")
            })
    {
        footer_parts.push(sanitize_oneline(usage));
    }
    if !footer_parts.is_empty() {
        lines.push(String::new());
        lines.push(format!("-# {}", footer_parts.join(" · ")));
    }
    clamp_discord_message_content(&lines.join("\n"))
}

pub fn name_command(note: &mut TaskNotification, stored_name: impl FnOnce(&str) -> Option<String>) {
    let summary = decode_entities_once(note.summary.as_deref().unwrap_or(""));
    let ("background", Some((kind, quoted))) = (note.kind(), summary.split_once('"')) else {
        return;
    };
    let (command, ending) = quoted.rsplit_once('"').unwrap_or((quoted, ""));
    let name = stored_name(command).unwrap_or_else(|| "배경 명령".into());
    note.summary = Some(format!("{kind}\"{name}\"{ending}").replace('&', "&amp;"));
}

pub fn note_title(note: &TaskNotification) -> (&'static str, String) {
    let summary = decode_entities_once(note.summary.as_deref().unwrap_or(""));
    let summary = summary
        .lines()
        .filter(|line| {
            ![
                "<task-notification>",
                "<task-id>",
                "<tool-use-id>",
                "<output-file>",
            ]
            .iter()
            .any(|anchor| line.contains(anchor))
        })
        .collect::<Vec<_>>()
        .join("\n");
    notice_title(note.status.as_deref().unwrap_or(""), summary.trim())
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
        "Background command" => ("", "끝남"),
        "Agent" | "Background agent" => ("에이전트 ", "완료"),
        "Dynamic workflow" => ("워크플로 ", "완료"),
        _ => return None,
    };
    if kind == "Background command"
        && icon == "❌"
        && let Some(code) = ending
            .strip_prefix("failed with exit code ")
            .and_then(|code| code.parse::<u8>().ok())
    {
        return Some(if matches!(code, 130 | 137 | 143 | 144) {
            ("🛑", format!("멈춤 · {name}"))
        } else {
            (icon, format!("실패 · {name} (코드 {code})"))
        });
    }
    let action = match (icon, ending) {
        ("✅", "completed (exit code 0)") if kind == "Background command" => done,
        ("✅", "completed" | "finished") => done,
        ("🛑", _) => "멈춤",
        ("❌", "failed") => "실패",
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
