use serde_json::Value;

use super::super::formatting::{
    canonical_tool_name, is_command_tool_name, redact_sensitive_for_placeholder,
};

pub(super) const CHANNEL_EVENT_CAPACITY: usize = 20;
pub(super) const EVENT_RENDER_LIMIT: usize = 5;
pub(super) const EVENT_LINE_MAX_CHARS: usize = 100;
// #3477 item 1: the 🖥️ Recent/terminal block keeps up to this many readable
// lines per event instead of collapsing multi-line TUI output to one run-on
// line. Compact single-line panel cells (Tasks/Subagents) are unaffected — they
// keep using `normalize_summary` (first line only).
pub(super) const RECENT_EVENT_MAX_LINES: usize = 4;
#[cfg(any(test, feature = "test-support"))]
pub(super) const EVENT_BLOCK_MAX_CHARS: usize = 1500;
// Status panels are sent as plain message content, so they must stay under
// Discord's 2000-character content ceiling rather than the 4096-char embed limit.
pub(super) const STATUS_PANEL_MAX_CHARS: usize = 2000;
pub(super) const STATUS_PANEL_TODO_LIMIT: usize = 8;
pub(super) const STATUS_PANEL_TASK_LIMIT: usize = 10;
pub(super) const STATUS_PANEL_SUBAGENT_LIMIT: usize = 10;
pub(super) const STATUS_PANEL_WORKFLOW_LIMIT: usize = 5;
pub(super) const STATUS_PANEL_WORKFLOW_PHASE_LIMIT: usize = 10;
pub(super) const STATUS_PANEL_WORKFLOW_AGENT_LIMIT: usize = 10;
pub(super) const SESSION_PANEL_LINE_MAX_CHARS: usize = 100;
pub(super) const TASK_PANEL_LINE_MAX_CHARS: usize = 140;
pub(super) const CONTEXT_PANEL_LINE_MAX_CHARS: usize = 120;

#[cfg(any(test, feature = "test-support"))]
pub(super) fn sanitize_for_code_fence(raw: &str) -> String {
    raw.replace('`', "")
}

pub(super) fn first_json_string<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub(super) fn first_json_bool(value: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_bool))
}

pub(super) fn first_json_usize(value: &Value, keys: &[&str]) -> Option<usize> {
    keys.iter().find_map(|key| {
        value.get(*key).and_then(|raw| match raw {
            Value::Number(num) => num
                .as_u64()
                .map(|value| value as usize)
                .or_else(|| num.as_i64().filter(|value| *value >= 0).map(|v| v as usize)),
            Value::String(text) => text.trim().parse::<usize>().ok(),
            _ => None,
        })
    })
}

pub(super) fn normalize_tool_key(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Returns true when a tool-error payload is an internal diagnostic marker
/// rather than a genuine tool execution failure. The only marker we suppress is
/// the Claude Code harness's parallel-tool-call cancellation notice (emitted
/// when one tool in a parallel batch fails and the siblings are aborted, e.g.
/// `Cancelled: parallel tool call Bash(...)`). This is noise from the harness
/// internals and must never surface in the user-facing "Recent" activity
/// mirror.
///
/// The match is intentionally narrow: a genuine tool error whose content merely
/// begins with `Cancelled:` (for example a Bash command or a dispatch summary
/// reporting its own cancellation) must still reach the mirror so real failure
/// visibility is preserved.
pub(super) fn is_internal_tool_error(content: &str) -> bool {
    let trimmed = content.trim_start();
    // The harness diagnostic may begin with "Cancelled:" or, depending on the
    // surrounding payload, lead directly with the "parallel tool call" wording.
    let body = trimmed
        .strip_prefix("Cancelled:")
        .map(str::trim_start)
        .unwrap_or(trimmed);
    body.starts_with("parallel tool call")
}

pub(super) fn is_harness_task_tool_name(name: &str) -> bool {
    matches!(
        normalize_tool_key(name).as_str(),
        "taskcreate" | "taskupdate" | "tasklist" | "taskget" | "taskoutput" | "taskstop"
    )
}

/// Classifies an untrusted tool name into a closed set of static display labels.
/// No caller-controlled bytes can enter the returned value.
pub(super) fn tool_prefix(name: &str) -> &'static str {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();

    if lower.starts_with("mcp__") {
        return "[MCP]";
    }

    if is_command_tool_name(trimmed) || matches!(lower.as_str(), "bashoutput" | "killbash") {
        return "[Bash]";
    }

    match lower.as_str() {
        "edit" | "multiedit" | "write" | "notebookedit" => "[Edit]",
        "read" => "[Read]",
        "grep" => "[Grep]",
        "glob" => "[Glob]",
        "monitor" => "[Monitor]",
        "schedulewakeup" | "schedule_wakeup" => "[ScheduleWakeup]",
        "toolsearch" | "tool_search" | "tool_search_tool" => "[ToolSearch]",
        "task" | "agent" | "taskcreate" | "taskget" | "taskupdate" | "tasklist" | "taskoutput"
        | "taskstop" => "[Task]",
        "webfetch" => "[WebFetch]",
        "websearch" => "[WebSearch]",
        _ => match canonical_tool_name(trimmed) {
            Some("Skill") => "[Skill]",
            Some("SlashCommand") => "[SlashCommand]",
            Some("AskUserQuestion") => "[AskUserQuestion]",
            Some("EnterPlanMode") => "[EnterPlanMode]",
            Some("ExitPlanMode") => "[ExitPlanMode]",
            _ => "[Tool]",
        },
    }
}

pub(super) fn sanitized_tool_name(name: &str) -> Option<String> {
    let sanitized = name
        .trim()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        .take(32)
        .collect::<String>();
    (!sanitized.is_empty()).then_some(sanitized)
}

pub(super) fn value_to_compact_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        _ => serde_json::to_string(value).unwrap_or_default(),
    }
}

pub(super) fn normalize_summary(raw: &str) -> String {
    let redacted = redact_sensitive_for_placeholder(raw);
    let line = first_content_line(&redacted);
    truncate_chars(&line, EVENT_LINE_MAX_CHARS)
}

/// #3477 item 1: multi-line-preserving normalize for the 🖥️ Recent/terminal
/// block. Unlike `normalize_summary` (first line only — used by the compact
/// single-line panel cells), this keeps up to `RECENT_EVENT_MAX_LINES` non-empty
/// lines so multi-line TUI output renders readably instead of collapsing into a
/// single run-on line. Each kept line is whitespace-collapsed and individually
/// truncated to `EVENT_LINE_MAX_CHARS`; lines are joined with `\n`. Redaction is
/// applied before splitting so secrets cannot survive on a later line.
pub(super) fn normalize_summary_multiline(raw: &str) -> String {
    let redacted = redact_sensitive_for_placeholder(raw);
    let mut kept: Vec<String> = Vec::new();
    for line in redacted.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        kept.push(truncate_chars(&collapsed, EVENT_LINE_MAX_CHARS));
        if kept.len() >= RECENT_EVENT_MAX_LINES {
            break;
        }
    }
    kept.join("\n")
}

pub(super) fn first_content_line(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let mut out = raw
        .chars()
        .take(max_chars.saturating_sub(3))
        .collect::<String>();
    out.push_str("...");
    out
}

/// #3391: truncation-proof terminal-mark append. Reserves the marker's display
/// width (plus the separating space) BEFORE truncating `base`, so the returned
/// line always ends with the full `marker` regardless of how long `base` is.
///
/// Limits here are char-based (`truncate_chars` counts chars), so the
/// reservation is computed in chars too: `base` is clamped to
/// `max_chars - (marker_chars + 1)`, then ` {marker}` is appended. The result is
/// therefore at most `max_chars` chars — never wider than the plain
/// `truncate_chars(line, max_chars)` it replaces, so no line grows past its
/// existing limit (600-byte panel budget preserved). A marker wider than the
/// whole limit degrades to a plain truncation (cannot happen for ✓/✗).
pub(super) fn truncate_chars_with_marker(base: &str, marker: &str, max_chars: usize) -> String {
    let reserve = marker.chars().count().saturating_add(1);
    // `truncate_chars` can emit up to 3 chars ("...") even when its budget is
    // smaller, so the marker reservation is only sound for base budgets >= 3.
    // Degenerate budgets degrade to a hard char clamp — the marker may be lost
    // there, and the delivered-ID honesty gate then keeps the slot un-evicted.
    // Real call sites pass >= 100 chars; this is a contract backstop.
    match max_chars.checked_sub(reserve) {
        Some(base_budget) if base_budget >= 3 => {
            let mut line = truncate_chars(base, base_budget);
            line.push(' ');
            line.push_str(marker);
            line
        }
        _ => format!("{base} {marker}").chars().take(max_chars).collect(),
    }
}

pub(super) fn escape_status_panel_markdown(raw: &str) -> String {
    raw.chars()
        .flat_map(|ch| match ch {
            '\\' | '`' | '*' | '_' | '~' | '|' => ['\\', ch],
            _ => ['\0', ch],
        })
        .filter(|ch| *ch != '\0')
        .collect()
}
