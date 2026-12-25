use crate::utils::redact::{BEARER, ESCAPE_END};
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

pub fn redact_sensitive_for_placeholder(input: &str) -> String {
    static OPENAI_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(^|[^A-Za-z0-9_-]|{ESCAPE_END})sk-[A-Za-z0-9][A-Za-z0-9_-]{{8,}}"
        ))
        .expect("valid key regex")
    });
    static BEARER_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)(\b|{ESCAPE_END}){BEARER}(?:{BEARER}|\S)+"))
            .expect("valid bearer token regex")
    });
    static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}\b").expect("valid email regex")
    });

    let redacted = crate::utils::redact::redact_cookie_headers(input, "***");
    let redacted = OPENAI_KEY_RE.replace_all(&redacted, "${1}***");
    let redacted = crate::utils::redact::redact_assignments(&redacted);
    let redacted = BEARER_RE.replace_all(&redacted, "${1}Bearer ***");
    EMAIL_RE.replace_all(&redacted, "***@***").into_owned()
}

pub const ALL_TOOLS: &[(&str, &str, bool)] = &[
    ("Bash", "Execute shell commands", true),
    ("Read", "Read file contents from the filesystem", false),
    ("Edit", "Perform find-and-replace edits in files", true),
    ("Write", "Create or overwrite files", true),
    ("Glob", "Find files by name pattern", false),
    ("Grep", "Search file contents with regex", false),
    (
        "Task",
        "Launch autonomous sub-agents for complex tasks",
        true,
    ),
    ("TaskOutput", "Retrieve output from background tasks", false),
    ("TaskStop", "Stop a running background task", false),
    ("WebFetch", "Fetch and process web page content", true),
    (
        "WebSearch",
        "Search the web for up-to-date information",
        true,
    ),
    ("NotebookEdit", "Edit Jupyter notebook cells", true),
    ("Skill", "Invoke slash-command skills", false),
    (
        "TaskCreate",
        "Create a structured task in the task list",
        false,
    ),
    ("TaskGet", "Retrieve task details by ID", false),
    ("TaskUpdate", "Update task status or details", false),
    ("TaskList", "List all tasks and their status", false),
    (
        "Monitor",
        "Stream events from a background task or shell",
        false,
    ),
    (
        "BashOutput",
        "Read incremental output from a background shell",
        false,
    ),
    ("KillBash", "Terminate a running background shell", true),
    ("SlashCommand", "Invoke a Claude Code slash command", false),
    (
        "AskUserQuestion",
        "Ask the user a question (interactive)",
        false,
    ),
    ("EnterPlanMode", "Enter planning mode (interactive)", false),
    ("ExitPlanMode", "Exit planning mode (interactive)", false),
];

pub fn canonical_tool_name(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }

    ALL_TOOLS
        .iter()
        .find(|(tool_name, _, _)| tool_name.eq_ignore_ascii_case(trimmed))
        .map(|(tool_name, _, _)| *tool_name)
}

pub fn normalize_allowed_tools<I, S>(tools: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();

    for tool in tools {
        let Some(canonical) = canonical_tool_name(tool.as_ref()) else {
            continue;
        };
        if seen.insert(canonical) {
            normalized.push(canonical.to_string());
        }
    }

    normalized
}

#[cfg(test)]
mod tests {
    use super::{normalize_allowed_tools, redact_sensitive_for_placeholder};

    #[test]
    fn placeholder_redaction_preserves_exact_display_bytes() {
        for (input, expected) in [
            (
                "sk-abcdefghij Bearer fixture-token echo safe alice@example.com",
                "*** Bearer *** echo safe ***@***",
            ),
            ("Bearer sk-abcdefghij", "Bearer ***"),
            ("sk-abcdefghij@example.com", "***@example.com"),
            (
                "Cookie: session=fixture; access=two\nSet-Cookie: refresh=three;HttpOnly\nnext",
                "Cookie: ***\nSet-Cookie: ***\nnext",
            ),
            (
                "password = \"fixture words\"\nAPI_KEY='fixture words'\n{\"client_secret\": \"fixture words\"}",
                "password = ***\nAPI_KEY=***\n{\"client_secret\": ***}",
            ),
            (
                "api_key_id=public-id\n한글 🙂 safe text\n",
                "api_key_id=public-id\n한글 🙂 safe text\n",
            ),
            (
                "<task-notification> agentdesk-release-20261211 risk-assessment_v2",
                "<task-notification> agentdesk-release-20261211 risk-assessment_v2",
            ),
            (
                "sk-ant-fixture0001 \"sk-fixture00002\" k=sk-fixture00003 k:sk-fixture00004",
                "*** \"***\" k=*** k:***",
            ),
            (
                "sk-fixture00005 sk-fixture00006,sk-fixture00007",
                "*** ***,***",
            ),
            (
                concat!(
                    r#"{"content": "key below\n"#,
                    "sk-",
                    r#"ant-fixture0001abc"}"#
                ),
                r#"{"content": "key below\n***"}"#,
            ),
            (concat!(r"key\t", "sk-", "ant-fixture0001abc"), r"key\t***"),
            (
                concat!("\x1b[1;31m", "sk-", "ant-fixture0001abc\x1b[0m"),
                "\x1b[1;31m***\x1b[0m",
            ),
            (
                concat!(r"\u001b[31m", "sk-", "ant-fixture0001abc"),
                r"\u001b[31m***",
            ),
            (
                r#"{"a":"x\nBearer fixture-1\tBearer fixture-2","b":"Bearer fixture-3"}"#,
                r#"{"a":"x\nBearer ***"#,
            ),
            (
                "\x1b[31mBearer fixture-1\x1b[0mBearer \x1b[1mfixture-2,Bearer fixture-3",
                "\x1b[31mBearer ***",
            ),
            ("Bearer \x1b[0m fixture-1", "Bearer ***"),
            ("Bearer fixture-1\x1b[0m expired", "Bearer *** expired"),
            ("password: Bearer \x1b[0m fixture-1", "password: ***"),
            (
                r#"Bearer "fixture-1" Bearer \"fixture-2\" Bearer fix\/ture\u002B3"#,
                "Bearer *** Bearer *** Bearer ***",
            ),
            (
                r"dir\risk-assessment_v2 \task-notification \disk-usage-report",
                r"dir\risk-assessment_v2 \task-notification \disk-usage-report",
            ),
        ] {
            assert_eq!(
                redact_sensitive_for_placeholder(input),
                expected,
                "{input:?}"
            );
        }
    }

    #[test]
    fn allowed_tools_golden_preserves_normalization_and_input_order() {
        assert_eq!(
            normalize_allowed_tools([
                " read ",
                "BASH",
                "read",
                "",
                "unknown",
                "  ",
                " taskoutput\n",
                "bash",
                "ASKUSERQUESTION",
                "write",
                " ReadFile ",
                "Write",
            ]),
            ["Read", "Bash", "TaskOutput", "AskUserQuestion", "Write"]
        );
        assert!(normalize_allowed_tools(["", "  ", "unknown", "ReadFile"]).is_empty());
        assert_eq!(
            normalize_allowed_tools([
                "Bash",
                "Read",
                "Edit",
                "Write",
                "Glob",
                "Grep",
                "Task",
                "TaskOutput",
                "TaskStop",
                "WebFetch",
                "WebSearch",
                "NotebookEdit",
                "Skill",
                "TaskCreate",
                "TaskGet",
                "TaskUpdate",
                "TaskList",
                "Monitor",
                "BashOutput",
                "KillBash",
                "SlashCommand",
                "AskUserQuestion",
                "EnterPlanMode",
                "ExitPlanMode",
            ]),
            [
                "Bash",
                "Read",
                "Edit",
                "Write",
                "Glob",
                "Grep",
                "Task",
                "TaskOutput",
                "TaskStop",
                "WebFetch",
                "WebSearch",
                "NotebookEdit",
                "Skill",
                "TaskCreate",
                "TaskGet",
                "TaskUpdate",
                "TaskList",
                "Monitor",
                "BashOutput",
                "KillBash",
                "SlashCommand",
                "AskUserQuestion",
                "EnterPlanMode",
                "ExitPlanMode",
            ]
        );
    }
}
