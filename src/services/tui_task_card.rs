use serde_json::Value;

use crate::domain::message_split::{byte_index_at_discord_message_units, discord_message_units};

const RESULT_PREVIEW_BUDGET: usize = 1400;

const RESULT_PREVIEW_LINES: usize = 10;

const DISCORD_MESSAGE_LIMIT_UNITS: usize = crate::domain::message_split::DISCORD_MSG_LIMIT;
const RESULT_PREVIEW_TRUNCATED_MARKER: &str = "… (이하 생략)";
pub const BACKGROUND_COMMAND: &str = "Background command";
pub const BACKGROUND_COMMAND_LABEL: &str = "백그라운드 명령";
pub const MONITOR: &str = "Monitor";
pub const WORKFLOW: &str = "Dynamic workflow";
pub const WORKFLOW_LABEL: &str = "워크플로";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskNotification {
    pub task_id: Option<String>,
    pub tool_use_id: Option<String>,
    pub status: Option<String>,
    pub summary: Option<String>,
    pub result: Option<String>,
    pub duration: Option<String>,
    pub tool_uses: Option<String>,
    pub subagent_tokens: Option<String>,
    pub agent_count: Option<String>,
    pub duration_ms: Option<String>,
}

pub fn parse_task_notification(raw: &str) -> TaskNotification {
    let text = strip_terminal_controls(raw);
    let trimmed = text.trim();
    let usage_search_from = trimmed
        .rfind("</result>")
        .into_iter()
        .chain(trimmed.rfind("</summary>"))
        .max()
        .unwrap_or(0);
    let usage = extract_tag(&trimmed[usage_search_from..], &["usage"]);
    let usage_inner = usage.as_deref().unwrap_or("");
    TaskNotification {
        task_id: extract_tag(trimmed, &["task-id", "task_id"]),
        tool_use_id: extract_tag(trimmed, &["tool-use-id", "tool_use_id"]),
        status: extract_tag(trimmed, &["status"]),
        summary: extract_tag(trimmed, &["summary"]),
        result: extract_tag(trimmed, &["result"]),
        duration: extract_tag(&trimmed[usage_search_from..], &["duration"]),
        tool_uses: extract_tag(usage_inner, &["tool-uses", "tool_uses", "tool-use-count"]),
        subagent_tokens: extract_tag(usage_inner, &["subagent-tokens", "subagent_tokens"]),
        agent_count: extract_tag(usage_inner, &["agent-count", "agent_count"]),
        duration_ms: extract_tag(usage_inner, &["duration-ms", "duration_ms"]),
    }
}

impl TaskNotification {
    pub fn kind(&self) -> &'static str {
        let summary = self.summary.as_deref().unwrap_or("").trim_start();
        if summary.starts_with(BACKGROUND_COMMAND) {
            "background"
        } else if summary.starts_with(WORKFLOW) {
            "workflow"
        } else {
            "subagent"
        }
    }

    pub fn is_background_status(&self) -> bool {
        self.kind() == "background"
            && self
                .status
                .as_deref()
                .is_some_and(|status| !status.trim().is_empty())
    }
}

fn format_duration_ms(raw: &str) -> Option<String> {
    let ms: u64 = raw.trim().parse().ok()?;
    Some(if ms < 1_000 {
        format!("{ms}ms")
    } else {
        let secs = ms / 1_000;
        if secs < 60 {
            format!("{secs}s")
        } else {
            let (m, s) = (secs / 60, secs % 60);
            if s == 0 {
                format!("{m}m")
            } else {
                format!("{m}m {s}s")
            }
        }
    })
}

fn extract_tag(haystack: &str, names: &[&str]) -> Option<String> {
    for name in names {
        if let Some(value) = extract_one_tag(haystack, name) {
            return Some(value);
        }
    }
    None
}

fn extract_one_tag(haystack: &str, name: &str) -> Option<String> {
    let open_prefix = format!("<{name}");
    let close = format!("</{name}>");
    let open_at = haystack.find(&open_prefix)?;
    let after_prefix = open_at + open_prefix.len();
    let rest = &haystack[after_prefix..];
    let first = rest.chars().next()?;
    if first != '>' && !first.is_whitespace() {
        return None;
    }
    let gt_rel = rest.find('>')?;
    let inner_start = after_prefix + gt_rel + 1;
    let inner_end_rel = haystack[inner_start..].find(&close)?;
    let inner = &haystack[inner_start..inner_start + inner_end_rel];
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

mod completion_card;
pub use completion_card::{format_task_notification_card, note_title, notice_title};

pub fn clean_line(value: &str) -> String {
    strip_terminal_controls(value)
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn footer_marker((icon, detail): (&str, String)) -> String {
    use crate::domain::outbound::alert_origin::prepend_inline_operational_alert_origin;
    const FOOTER_ONLY_MARKER_DETAIL_LIMIT: usize = 600;
    let detail = clean_line(&detail);
    prepend_inline_operational_alert_origin(&truncate_chars_ascii(
        &format!("-# {icon} {}", sanitize_oneline(&detail)),
        FOOTER_ONLY_MARKER_DETAIL_LIMIT,
    ))
}

pub fn has_completion_body(note: &TaskNotification) -> bool {
    !note
        .summary
        .as_deref()
        .unwrap_or("")
        .trim_start()
        .starts_with("Monitor event")
        && note
            .result
            .as_deref()
            .is_some_and(|result| !result.trim().is_empty())
}

pub fn status_icon(status: &str) -> &'static str {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" | "success" | "succeeded" => "✅",
        "failed" | "error" | "errored" => "❌",
        "cancelled" | "canceled" | "stopped" => "🛑",
        _ => "📋",
    }
}

fn render_result_preview(result: &str) -> String {
    if let Some(summary) = summarize_json_result(result) {
        return summary;
    }
    let rendered = markdown_preview(result)
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    truncate_preview_at_boundary(&rendered, RESULT_PREVIEW_BUDGET)
}

fn summarize_json_result(result: &str) -> Option<String> {
    let value: Value = serde_json::from_str(result.trim()).ok()?;
    let obj = value.as_object()?;
    let mut parts: Vec<String> = Vec::new();
    for (key, label) in [("results", "결과"), ("reviews", "리뷰"), ("plans", "계획")] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            parts.push(format!("{label} {}개", arr.len()));
        }
    }
    if parts.is_empty() {
        return Some("JSON 객체 · 미리보기 생략".into());
    }
    Some(format!("집계 · {}", parts.join(", ")))
}

fn markdown_preview(result: &str) -> String {
    let mut collected: Vec<String> = Vec::new();
    let mut counted_lines = 0usize;
    let mut collected_chars = 0usize;
    let mut state = MarkdownPreviewState::default();
    for line in result.lines() {
        let Some(line) = normalize_markdown_preview_line(line, &mut state) else {
            continue;
        };
        let counts_toward_limit = line.counts_toward_limit;
        let line = line.text;
        let line_chars = line.chars().count();
        let separator_chars = usize::from(!collected.is_empty());
        if collected_chars + separator_chars + line_chars > RESULT_PREVIEW_BUDGET {
            let remaining = RESULT_PREVIEW_BUDGET.saturating_sub(collected_chars + separator_chars);
            let overflow_sentinel_chars = RESULT_PREVIEW_TRUNCATED_MARKER.chars().count() + 1;
            collected.push(
                line.chars()
                    .take(remaining + overflow_sentinel_chars)
                    .collect(),
            );
            break;
        }
        collected_chars += separator_chars + line_chars;
        collected.push(line);
        if counts_toward_limit {
            counted_lines += 1;
        }
        if counted_lines >= RESULT_PREVIEW_LINES {
            break;
        }
    }
    let joined = collected.join("\n");
    truncate_preview_at_boundary(&joined, RESULT_PREVIEW_BUDGET)
}

#[derive(Default)]
struct MarkdownPreviewState {
    fence: Option<MarkdownFence>,
}

#[derive(Clone, Copy)]
pub struct MarkdownFence {
    ch: char,
    len: usize,
    can_close: bool,
}

struct MarkdownPreviewLine {
    text: String,
    counts_toward_limit: bool,
}

fn normalize_markdown_preview_line(
    line: &str,
    state: &mut MarkdownPreviewState,
) -> Option<MarkdownPreviewLine> {
    let fence = markdown_fence_marker(line);
    let inside_fence = state.fence.is_some();
    let line = sanitize_oneline(line).trim().to_string();
    let mut is_active_fence_line = false;
    if let Some(fence) = fence {
        match state.fence {
            Some(open) if fence.can_close && fence.ch == open.ch && fence.len >= open.len => {
                state.fence = None;
                is_active_fence_line = true;
            }
            Some(_) => {}
            None => {
                state.fence = Some(fence);
                is_active_fence_line = true;
            }
        }
    }
    if line.is_empty() {
        return None;
    }
    if inside_fence || is_active_fence_line {
        return Some(MarkdownPreviewLine {
            text: line,
            counts_toward_limit: true,
        });
    }
    if is_markdown_decoration_line(&line) {
        return None;
    }
    let counts_toward_limit = !is_markdown_heading_line(&line);
    let mut text = strip_markdown_line_prefix(&line).trim().to_string();
    if text.starts_with('|') || text.ends_with('|') {
        text = text
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }
    if text.is_empty() || is_markdown_decoration_line(&text) {
        None
    } else {
        Some(MarkdownPreviewLine {
            text,
            counts_toward_limit,
        })
    }
}

pub fn markdown_fence_marker(line: &str) -> Option<MarkdownFence> {
    let trimmed = line.trim_start();
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|current| *current == ch).count();
    let rest = &trimmed[len..];
    if ch == '`' && rest.contains('`') {
        return None;
    }
    let can_close = rest.trim().is_empty();
    (len >= 3).then_some(MarkdownFence { ch, len, can_close })
}

fn is_markdown_heading_line(line: &str) -> bool {
    let mut text = line.trim_start();
    while let Some(rest) = text.strip_prefix('>') {
        text = rest.trim_start();
    }
    let hashes = text.chars().take_while(|ch| *ch == '#').count();
    hashes > 0
        && text[hashes..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
}

pub fn strip_markdown_line_prefix(line: &str) -> &str {
    let mut text = line.trim_start();
    while let Some(rest) = text.strip_prefix('>') {
        text = rest.trim_start();
    }

    let hashes = text.chars().take_while(|ch| *ch == '#').count();
    if hashes > 0
        && text[hashes..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
    {
        return text[hashes..].trim_start();
    }

    if let Some(rest) = text
        .strip_prefix("- ")
        .or_else(|| text.strip_prefix("* "))
        .or_else(|| text.strip_prefix("+ "))
    {
        return rest;
    }

    let digit_count = text.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digit_count > 0 {
        let after_digits = &text[digit_count..];
        if let Some(rest) = after_digits.strip_prefix(". ") {
            return rest;
        }
    }

    text
}

fn is_markdown_decoration_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|ch| matches!(ch, '-' | '*' | '_' | '=' | '|' | ':' | ' '))
}

pub fn clamp_discord_message_content(value: &str) -> String {
    truncate_preview_at_boundary(value, DISCORD_MESSAGE_LIMIT_UNITS)
}

fn truncate_preview_at_boundary(value: &str, limit: usize) -> String {
    if discord_message_units(value) <= limit {
        return value.to_string();
    }

    let marker_units = discord_message_units(RESULT_PREVIEW_TRUNCATED_MARKER);
    if limit <= marker_units {
        let end = byte_index_at_discord_message_units(RESULT_PREVIEW_TRUNCATED_MARKER, limit);
        return RESULT_PREVIEW_TRUNCATED_MARKER[..end].to_string();
    }

    let content_limit = limit - marker_units;
    let end = byte_index_at_discord_message_units(value, content_limit);
    let truncated = &value[..end];
    let boundary = preview_boundary(truncated);
    let clipped = truncated[..boundary].trim_end();
    let clipped = if discord_message_units(clipped) < content_limit.div_ceil(2) {
        truncated.trim_end()
    } else {
        clipped
    };
    format!("{clipped}{RESULT_PREVIEW_TRUNCATED_MARKER}")
}

fn preview_boundary(value: &str) -> usize {
    let tail_start = value.rfind('\n').map(|pos| pos + 1).unwrap_or(0);
    let tail = &value[tail_start..];
    for (idx, ch) in tail.char_indices().rev() {
        if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？') {
            return tail_start + idx + ch.len_utf8();
        }
    }
    if tail.chars().count() > 40 {
        if let Some((idx, _)) = tail.char_indices().rev().find(|(_, ch)| ch.is_whitespace()) {
            return tail_start + idx;
        }
    }
    for (idx, ch) in value.char_indices().rev() {
        if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？') {
            return idx + ch.len_utf8();
        }
    }
    if let Some(pos) = value.rfind('\n') {
        if pos > value.len() / 2 {
            return pos;
        }
    }
    if let Some((idx, _)) = value
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
    {
        return idx;
    }
    value.len()
}

fn extract_pr_urls(result: &str) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for token in result.split(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>' | '[' | ']' | '"' | '\'')
    }) {
        let token = token.trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!'));
        if (token.starts_with("https://github.com/") || token.starts_with("http://github.com/"))
            && (token.contains("/pull/") || token.contains("/issues/"))
            && !seen.iter().any(|u| u == token)
        {
            seen.push(token.to_string());
            if seen.len() >= 3 {
                break;
            }
        }
    }
    seen
}

pub fn sanitize_oneline(value: &str) -> String {
    value
        .replace('\r', " ")
        .replace('\n', " ")
        .replace("```", "` ` `")
}

pub fn decode_entities_once(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after
            .bytes()
            .take(MAX_ENTITY_BODY_LEN + 1)
            .position(|b| b == b';');
        if let Some(semi) = semi {
            let body = &after[..semi];
            if !body.is_empty() {
                if let Some(ch) = decode_entity_body(body) {
                    out.push(ch);
                    rest = &after[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

const MAX_ENTITY_BODY_LEN: usize = 10;

fn decode_entity_body(body: &str) -> Option<char> {
    match body {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let num = body.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
    }
}

pub fn truncate_chars_ascii(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let truncated = chars.by_ref().take(limit).collect::<String>();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

pub fn strip_terminal_controls(value: &str) -> String {
    crate::services::tui_prompt_control::strip_terminal_controls(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(fields: &[(&str, &str)]) -> String {
        let mut body = String::from("<task-notification>");
        for (tag, value) in fields {
            body.push_str(&format!("<{tag}>{value}</{tag}>"));
        }
        body.push_str("</task-notification>");
        body
    }

    #[test]
    fn parses_core_fields_with_both_id_spellings() {
        let hyphen = payload(&[
            ("task-id", "aa37b21a7adafc7c0"),
            ("status", "completed"),
            ("summary", "Implement #3034 part 2"),
            ("result", "Done. See PR."),
        ]);
        let parsed = parse_task_notification(&hyphen);
        assert_eq!(parsed.task_id.as_deref(), Some("aa37b21a7adafc7c0"));
        assert_eq!(parsed.status.as_deref(), Some("completed"));
        assert_eq!(parsed.summary.as_deref(), Some("Implement #3034 part 2"));
        assert_eq!(parsed.result.as_deref(), Some("Done. See PR."));

        let underscore = payload(&[("task_id", "codex-bg-1"), ("status", "completed")]);
        assert_eq!(
            parse_task_notification(&underscore).task_id.as_deref(),
            Some("codex-bg-1")
        );
    }

    #[test]
    fn parses_tool_use_id_and_derives_kind_from_summary_prefix() {
        let bg = "<task-notification><task-id>b5gr0v9xj</task-id>\
            <tool-use-id>toolu_01Ls2svfdnzcn9uGwA7aHjHW</tool-use-id>\
            <status>completed</status>\
            <summary>Background command \"Wait until PR 3392 CI settles\" completed (exit code 0)</summary>\
            </task-notification>";
        let parsed = parse_task_notification(bg);
        assert_eq!(
            parsed.tool_use_id.as_deref(),
            Some("toolu_01Ls2svfdnzcn9uGwA7aHjHW")
        );
        assert_eq!(parsed.kind(), "background");

        let subagent = payload(&[
            ("tool-use-id", "toolu_018F3HtbweDDNEbi44HKAhhi"),
            ("status", "completed"),
            ("summary", "Agent \"Scout issues\" completed"),
        ]);
        let parsed = parse_task_notification(&subagent);
        assert_eq!(
            parsed.tool_use_id.as_deref(),
            Some("toolu_018F3HtbweDDNEbi44HKAhhi")
        );
        assert_eq!(parsed.kind(), "subagent");

        let workflow = payload(&[
            ("status", "completed"),
            ("summary", "Dynamic workflow \"#3277 fix\" completed"),
        ]);
        assert_eq!(parse_task_notification(&workflow).kind(), "workflow");

        let bg_agent = payload(&[
            ("status", "failed"),
            (
                "summary",
                "Background agent \"Rebase\" was running … did not complete.",
            ),
        ]);
        let parsed = parse_task_notification(&bg_agent);
        assert_eq!(parsed.tool_use_id, None);
        assert_eq!(parsed.kind(), "subagent");
    }

    #[test]
    fn only_a_background_command_with_a_status_is_a_background_status() {
        for (fields, expected) in [
            (
                &[
                    ("status", "completed"),
                    (
                        "summary",
                        "Background command \"wait\" completed (exit code 0)",
                    ),
                ][..],
                true,
            ),
            (
                &[("summary", "Background command \"wait\" is running")],
                false,
            ),
            (
                &[
                    ("status", "completed"),
                    ("summary", "Agent \"Scout\" completed"),
                ],
                false,
            ),
        ] {
            assert_eq!(
                parse_task_notification(&payload(fields)).is_background_status(),
                expected,
                "{fields:?}"
            );
        }
    }

    #[test]
    fn parser_tolerates_attributes_and_terminal_controls() {
        let raw = "\u{1b}[0m<task-notification kind=\"subagent\">\
            <status>completed</status><summary>hi</summary></task-notification>";
        let parsed = parse_task_notification(raw);
        assert_eq!(parsed.status.as_deref(), Some("completed"));
        assert_eq!(parsed.summary.as_deref(), Some("hi"));
    }

    #[test]
    fn long_unbroken_body_with_a_short_tail_survives_delivery() {
        let text = format!("a.{}\n{}", "한".repeat(1988), "끝".repeat(24));
        let pieces = crate::domain::message_split::inline_parts(&text);
        assert!(
            pieces
                .iter()
                .all(|p| discord_message_units(p) <= DISCORD_MESSAGE_LIMIT_UNITS)
        );
        assert_eq!(pieces.concat(), text);
        let preview = clamp_discord_message_content(&text);
        assert!(preview.contains(&"한".repeat(1900)));
        let note = parse_task_notification(&payload(&[
            ("status", "completed"),
            ("summary", &text),
            ("result", "done"),
        ]));
        let card = format_task_notification_card(&note, 1);
        let posted = crate::domain::message_split::inline_parts(&card);
        assert_eq!(posted.concat(), card);
        assert!(card.contains(&"끝".repeat(24)) && card.contains("done"));
    }

    #[test]
    fn direct_card_clamp_counts_supplementary_utf16_units_5177() {
        let fixture = "😀".repeat(1_500);
        assert_eq!(discord_message_units(&fixture), 3_000, "fixture unit count");

        let clamped = clamp_discord_message_content(&fixture);
        assert_eq!(
            discord_message_units(&clamped),
            1_999,
            "clamp must reserve the marker without splitting a surrogate pair"
        );
        assert!(clamped.ends_with(RESULT_PREVIEW_TRUNCATED_MARKER));
    }

    #[test]
    fn card_decodes_harness_xml_escaped_prose_once() {
        let note = parse_task_notification(&payload(&[
            ("task-id", "aa37b21a7adafc7c0"),
            ("status", "completed"),
            ("summary", "Agent \"use &lt;expr&gt;\" completed"),
            (
                "result",
                "Uses `&amp;provider` and a generic `&lt;T&gt;` bound.",
            ),
        ]));
        let card = format_task_notification_card(&note, 1);
        assert!(
            card.contains("use <expr>"),
            "summary must decode <>: {card}"
        );
        assert!(card.contains("&provider"), "result must decode &: {card}");
        assert!(
            card.contains("<T>"),
            "result must decode generic bound: {card}"
        );
        assert!(!card.contains("&amp;"), "must not leak &amp;: {card}");
        assert!(!card.contains("&lt;"), "must not leak &lt;: {card}");
        assert!(!card.contains("&gt;"), "must not leak &gt;: {card}");
    }

    #[test]
    fn task_card_clamps_many_short_headings_under_discord_limit() {
        let result = (1..=900)
            .map(|idx| format!("# H{idx}"))
            .collect::<Vec<_>>()
            .join("\n");
        let note = parse_task_notification(&payload(&[
            ("task-id", "heading-overflow"),
            ("status", "completed"),
            ("summary", "many headings"),
            ("result", &result),
        ]));
        let card = format_task_notification_card(&note, 1);

        assert!(
            card.chars().count() <= DISCORD_MESSAGE_LIMIT_UNITS,
            "card must be clamped to Discord's limit, got {} chars",
            card.chars().count()
        );
        assert!(
            card.contains(RESULT_PREVIEW_TRUNCATED_MARKER),
            "overflowing heading preview should advertise truncation: {card}"
        );
    }
}
