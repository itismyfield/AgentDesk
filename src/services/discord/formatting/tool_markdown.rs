use super::*;

use crate::domain::tool_text::redact_sensitive_for_placeholder;
use crate::utils::redact::{is_secret_key_name, serialize_redacted_json};

pub const BUILTIN_SKILLS: &[(&str, &str)] = &[
    (
        "branch",
        "Create a branch (fork) of the current conversation",
    ),
    ("clear", "Clear conversation context and start fresh"),
    ("compact", "Compact conversation to reduce context"),
    ("context", "Visualize current context usage"),
    ("cost", "Show token usage and cost for this session"),
    ("diff", "View uncommitted changes and per-turn diffs"),
    ("doctor", "Check Claude Code health and configuration"),
    ("export", "Export conversation to file"),
    ("fast", "Toggle fast output mode"),
    ("files", "List all files currently in context"),
    (
        "fork",
        "Alias for /branch: create a branch of the current conversation",
    ),
    ("init", "Initialize project with CLAUDE.md guide"),
    ("memory", "Edit CLAUDE.md memory files"),
    ("model", "Switch AI model"),
    ("permissions", "View and manage tool permissions"),
    ("plan", "Enable plan mode or view current plan"),
    ("pr-comments", "View PR comments for current branch"),
    ("rename", "Rename the current conversation"),
    ("review", "Code review for uncommitted changes"),
    ("skills", "List available skills"),
    ("stats", "Show usage statistics"),
    ("status", "Show session status and git info"),
    ("todos", "List current todo items"),
    ("usage", "Show plan usage limits"),
];

pub fn extract_skill_description(content: &str) -> String {
    skill_description(content).chars().take(80).collect()
}

pub fn skill_description(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();

    if lines.first().map(|l| l.trim()) == Some("---") {
        for (i, line) in lines.iter().enumerate().skip(1) {
            let trimmed = line.trim();
            if trimmed == "---" {
                let described = |line: &&str| line.starts_with("description:");
                if let Some(at) = lines[1..i].iter().position(described) {
                    let first = lines[at + 1]["description:".len()..].trim();
                    let more = lines[at + 2..i]
                        .iter()
                        .take_while(|line| line.is_empty() || line.starts_with([' ', '\t']));
                    let first = Some(first).filter(|first| !first.starts_with(['>', '|']));
                    let desc = first.into_iter().chain(more.map(|line| line.trim()));
                    let desc = desc.collect::<Vec<_>>().join(" ");
                    let quoted = |by: &char| desc.trim().strip_prefix(*by)?.strip_suffix(*by);
                    let desc = ['"', '\''].iter().find_map(quoted).unwrap_or(desc.trim());
                    if !desc.is_empty() {
                        return desc.to_string();
                    }
                }
                for after_line in &lines[(i + 1)..] {
                    let t = after_line.trim().trim_start_matches('#').trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
                break;
            }
        }
    }

    let mut found_heading = false;
    for line in &lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            found_heading = true;
            continue;
        }
        return trimmed.to_string();
    }

    if found_heading {
        for line in &lines {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                let t = trimmed.trim_start_matches('#').trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }

    "Custom skill".to_string()
}

pub fn truncate_str(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_string();
    }
    let safe_end = floor_char_boundary(s, max_len);
    let truncated = &s[..safe_end];
    if let Some(pos) = truncated.rfind('\n') {
        truncated[..pos].to_string()
    } else {
        truncated.to_string()
    }
}

pub fn truncate_chars(value: &str, max_chars: usize) -> String {
    let char_count = value.chars().count();
    if char_count <= max_chars {
        return value.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    format!("{}...", value.chars().take(keep).collect::<String>())
}

pub fn shorten_path(path: &str) -> String {
    let home = dirs::home_dir()
        .map(|h| h.display().to_string())
        .unwrap_or_default();
    let shortened = if !home.is_empty() && path.starts_with(&home) {
        format!("~{}", &path[home.len()..])
    } else {
        path.to_string()
    };
    let parts: Vec<&str> = shortened.split('/').collect();
    if parts.len() > 4 {
        format!(".../{}", parts[parts.len() - 2..].join("/"))
    } else {
        shortened
    }
}

fn redacted_json(v: &serde_json::Value) -> String {
    serialize_redacted_json(v, "***", redact_sensitive_for_placeholder)
}

fn compact_json_fallback(v: &serde_json::Value) -> String {
    truncate_str(&redacted_json(v), 200).to_string()
}

pub fn is_command_tool_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "bash" | "command_execution" | "exec" | "exec_command" | "run_cmd" | "shell_command"
    )
}

fn format_command_tool_input(v: &serde_json::Value) -> String {
    let desc = v
        .get("description")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let cmd = v
        .get("command")
        .or_else(|| v.get("cmd"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if desc.is_empty() && cmd.is_empty() {
        return compact_json_fallback(v);
    }

    let desc = redact_sensitive_for_placeholder(desc);
    let cmd = redact_sensitive_for_placeholder(cmd);
    if !desc.is_empty() {
        if cmd.is_empty() {
            truncate_str(&desc, 200)
        } else {
            format!("{}: `{}`", truncate_str(&desc, 45), truncate_str(&cmd, 150))
        }
    } else {
        format!("`{}`", truncate_str(&cmd, 200))
    }
}

pub fn format_tool_input(name: &str, input: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(input) else {
        let redacted = redact_sensitive_for_placeholder(input);
        return truncate_str(&redacted, 200).to_string();
    };

    if is_command_tool_name(name) {
        return format_command_tool_input(&v);
    }

    let summary = match name {
        "Read" => {
            let fp = v.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            shorten_path(fp).to_string()
        }
        "Write" => {
            let fp = v.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            let content = v.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let lines = content.lines().count();
            if lines > 0 {
                format!("{} ({} lines)", shorten_path(fp), lines)
            } else {
                shorten_path(fp).to_string()
            }
        }
        "Edit" => {
            let fp = v.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            let replace_all = v
                .get("replace_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if replace_all {
                format!("{} (replace all)", shorten_path(fp))
            } else {
                shorten_path(fp).to_string()
            }
        }
        "Glob" => {
            let pattern = v.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            let path = v.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if !path.is_empty() {
                format!("{} in {}", pattern, shorten_path(path))
            } else {
                pattern.to_string()
            }
        }
        "Grep" => {
            let pattern = v.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            let path = v.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let output_mode = v.get("output_mode").and_then(|v| v.as_str()).unwrap_or("");
            if !path.is_empty() {
                if !output_mode.is_empty() {
                    format!(
                        "\"{}\" in {} ({})",
                        pattern,
                        shorten_path(path),
                        output_mode
                    )
                } else {
                    format!("\"{}\" in {}", pattern, shorten_path(path))
                }
            } else {
                format!("\"{}\"", pattern)
            }
        }
        "NotebookEdit" => {
            let nb_path = v
                .get("notebook_path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let cell_id = v.get("cell_id").and_then(|v| v.as_str()).unwrap_or("");
            if !cell_id.is_empty() {
                format!("{} ({})", shorten_path(nb_path), cell_id)
            } else {
                shorten_path(nb_path).to_string()
            }
        }
        "WebSearch" => {
            let query = v.get("query").and_then(|v| v.as_str()).unwrap_or("");
            query.to_string()
        }
        "WebFetch" => {
            let url = v.get("url").and_then(|v| v.as_str()).unwrap_or("");
            url.to_string()
        }
        "ToolSearch" | "tool_search" | "tool_search_tool" => {
            let query = v.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = v
                .get("max_results")
                .or_else(|| v.get("limit"))
                .and_then(|v| v.as_u64());
            if query.is_empty() {
                return compact_json_fallback(&v);
            } else if let Some(limit) = limit {
                format!("\"{}\" (limit {})", truncate_str(query, 150), limit)
            } else {
                format!("\"{}\"", truncate_str(query, 180))
            }
        }
        "Monitor" => return format_command_tool_input(&v),
        "Task" | "Agent" => {
            let desc = v.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let subagent_type = v
                .get("subagent_type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !subagent_type.is_empty() {
                format!("[{}] {}", subagent_type, desc)
            } else {
                desc.to_string()
            }
        }
        "TaskOutput" => {
            let task_id = v.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
            task_id.to_string()
        }
        "TaskStop" => {
            let task_id = v.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
            task_id.to_string()
        }
        "TodoWrite" => {
            if let Some(todos) = v.get("todos").and_then(|v| v.as_array()) {
                let pending = todos
                    .iter()
                    .filter(|t| t.get("status").and_then(|s| s.as_str()) == Some("pending"))
                    .count();
                let in_progress = todos
                    .iter()
                    .filter(|t| t.get("status").and_then(|s| s.as_str()) == Some("in_progress"))
                    .count();
                let completed = todos
                    .iter()
                    .filter(|t| t.get("status").and_then(|s| s.as_str()) == Some("completed"))
                    .count();
                format!(
                    "Todo: {} pending, {} in progress, {} completed",
                    pending, in_progress, completed
                )
            } else {
                "Update todos".to_string()
            }
        }
        "Skill" => {
            let skill = v.get("skill").and_then(|v| v.as_str()).unwrap_or("");
            skill.to_string()
        }
        "AskUserQuestion" => {
            if let Some(questions) = v.get("questions").and_then(|v| v.as_array()) {
                if let Some(q) = questions.first() {
                    let question = q.get("question").and_then(|v| v.as_str()).unwrap_or("");
                    truncate_str(question, 200)
                } else {
                    "Ask user question".to_string()
                }
            } else {
                "Ask user question".to_string()
            }
        }
        "ExitPlanMode" => "Exit plan mode".to_string(),
        "EnterPlanMode" => "Enter plan mode".to_string(),
        "TaskCreate" => {
            let subject = v.get("subject").and_then(|v| v.as_str()).unwrap_or("");
            subject.to_string()
        }
        "TaskUpdate" => {
            let task_id = v.get("taskId").and_then(|v| v.as_str()).unwrap_or("");
            let status = v.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if !status.is_empty() {
                format!("{}: {}", task_id, status)
            } else {
                task_id.to_string()
            }
        }
        "TaskGet" => {
            let task_id = v.get("taskId").and_then(|v| v.as_str()).unwrap_or("");
            task_id.to_string()
        }
        "TaskList" => String::new(),
        _ => {
            if name.starts_with("mcp__") {
                let short_name = name.rsplit("__").next().unwrap_or(name);
                let shown = if is_secret_key_name(short_name) {
                    "***".to_string()
                } else {
                    redacted_json(&v)
                };
                let short_name = redact_sensitive_for_placeholder(short_name);
                return truncate_str(&format!("{short_name}: {shown}"), 200).to_string();
            }
            return compact_json_fallback(&v);
        }
    };
    redact_sensitive_for_placeholder(&summary)
}

#[cfg(test)]
mod assignment_redaction_tests {
    use super::{format_tool_input, skill_description};
    use crate::domain::tool_text::redact_sensitive_for_placeholder;

    #[test]
    fn a_skill_is_described_by_its_own_words_not_by_its_file_header() {
        for (header, shown) in [
            ("description: 한 줄 설명", "한 줄 설명"),
            ("description: \"감싼 설명\"", "감싼 설명"),
            (
                "description: >-\n  여러 줄에\n  걸친 설명\nmetadata:\n  type: x",
                "여러 줄에 걸친 설명",
            ),
            ("name: ego\nmetadata:\n  type: x", "제목"),
        ] {
            let content = format!("---\n{header}\n---\n# 제목\n본문");
            assert_eq!(skill_description(&content), shown);
        }
    }

    #[test]
    fn summaries_mask_quoted_and_spaced_assignments_before_display() {
        for input in [
            r#"password = "fake secret words""#,
            r#"API_KEY='fake secret words'"#,
            r#"{"client_secret": "fake secret words"}"#,
        ] {
            let redacted = redact_sensitive_for_placeholder(input);
            assert!(!redacted.contains("fake secret words"), "{redacted}");
            assert!(!redacted.contains("secret words"), "{redacted}");
            assert!(redacted.contains("***"), "{redacted}");
        }
        let summary = format_tool_input(
            "Bash",
            r#"{"command":"password = 'fake secret words' echo safe"}"#,
        );
        assert!(!summary.contains("secret words"), "{summary}");
        assert!(summary.contains("echo safe"), "{summary}");
        let key = concat!("sk-", "ant-fixture0001abc");
        let input = serde_json::json!({"content": format!("key below\n{key}\n\x1b[31m{key}")});
        assert_eq!(
            format_tool_input("mcp__notes__write", &input.to_string()),
            r#"write: {"content":"key below\n***\n\u001b[31m***"}"#
        );
        let nested = ["Bearer\tfixture-1", "Bearer ***"]
            .map(|text| serde_json::json!({"b": text}).to_string());
        for (content, shown) in [
            ("Bearer\tfixture-1", "Bearer ***"),
            ("\x1b[31mBearer \x1b[1mfixture-1", "\x1b[31mBearer ***"),
            ("api_key: \"fixture-1 fixture-2\"", "api_key: ***"),
            ("api_key: \"fixture-1\"", "api_key: ***"),
            ("api_key: fixture-1'", "api_key: ***"),
            ("api_key: \x1b[0m", "api_key: ***"),
            ("api_key: \t", "api_key: \t"),
            ("password:\nfixture-1", "password:\n***"),
            (
                "api_key: fixture-1\npassword: fixture-2",
                "api_key: ***\npassword: ***",
            ),
            (
                "x\nBearer mode\napi_key: fixture-1",
                "x\nBearer ***\napi_key: ***",
            ),
            (
                "x\nBearer fixture-1\nBearer fixture-2",
                "x\nBearer ***\nBearer ***",
            ),
            ("x\nBearer \nPASSWORD=fixture-1,fixture-2", "x\nBearer ***"),
            (
                "x\nBearer \napi_key: 'fixture-1 fixture-2'",
                "x\nBearer *** ***",
            ),
            (
                "x\nBearer \nAuthorization: Bearer fixture-1",
                "x\nBearer *** Bearer ***",
            ),
            (
                "Bearer mode: Authorization: Bearer fixture-1",
                "Bearer *** Authorization: Bearer ***",
            ),
            (
                "Bearer mode: password = 'fixture-1 fixture-2'",
                "Bearer *** password = ***",
            ),
            (
                "Bearer token1: client_secret = 'fixture-1 fixture-2'",
                "Bearer *** ***",
            ),
            (nested[0].as_str(), nested[1].as_str()),
        ] {
            let input = serde_json::json!({"a": content, "note": "keep me", "password": "fixture-3 fixture-4"});
            let expected = serde_json::json!({"a": shown, "note": "keep me", "password": "***"});
            assert_eq!(
                format_tool_input("mcp__notes__write", &input.to_string()),
                format!("write: {expected}")
            );
            assert_eq!(
                format_tool_input("Notes", &input.to_string()),
                expected.to_string()
            );
        }
        for secret in [
            serde_json::json!(9731),
            serde_json::json!(["x", "fixture-1"]),
            serde_json::json!({"value": "fixture-1 fixture-2"}),
        ] {
            let input = serde_json::json!({"api_key_id": "public-id", "tokens": secret, "z": 1});
            assert_eq!(
                format_tool_input("mcp__notes__write", &input.to_string()),
                r#"write: {"api_key_id":"public-id","tokens":"***","z":1}"#
            );
        }
        assert_eq!(
            format_tool_input(
                "mcp__vault__set_secret",
                r#"{"value":"fixture-1 fixture-2"}"#
            ),
            "set_secret: ***"
        );
        assert_eq!(
            format_tool_input("mcp__notes__write", &format!(r#"{{"a": "\u001B[31m{key}"#)),
            r#"{"a": "\u001B[31m***"#
        );
        assert_eq!(
            redact_sensitive_for_placeholder("api_key_id=public-id"),
            "api_key_id=public-id"
        );
    }
}
