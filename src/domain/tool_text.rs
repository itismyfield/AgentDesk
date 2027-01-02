use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

static INVISIBLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\p{Z}&&[^ \n]]").unwrap()
});

pub(crate) fn invisible(c: char) -> bool {
    !c.is_ascii() && INVISIBLE.is_match(c.encode_utf8(&mut [0; 4]))
        || c.is_ascii_control() && c != '\n'
}

#[derive(Default)]
pub struct CardChanges {
    pub(crate) secrets: usize,
    pub(crate) homes: usize,
    controls: usize,
    fences: usize,
}

impl CardChanges {
    pub fn unchanged_except_home(&self) -> bool {
        self.secrets + self.controls + self.fences == 0
    }

    pub fn summary(&self) -> String {
        let mut items = Vec::new();
        if self.secrets > 0 {
            items.push(format!("비밀값 {}곳", self.secrets));
        }
        if self.homes > 0 {
            items.push(format!("홈 폴더 이름 {}곳", self.homes));
        }
        let mut notes = Vec::new();
        if !items.is_empty() {
            notes.push(format!("가린 내용 · {}", items.join(" · ")));
        }
        if self.controls > 0 {
            notes.push(format!(
                "보이지 않는 문자 {}개를 U+ 코드로 표시했어요.",
                self.controls
            ));
        }
        if self.fences > 0 {
            notes.push(format!(
                "코드 블록 끝 표시 {}곳을 U+0060으로 바꿨어요.",
                self.fences
            ));
        }
        notes.join(" ") + if notes.is_empty() { "" } else { "\n" }
    }

    pub(crate) fn visible(&mut self, text: &str) -> String {
        let text = INVISIBLE.replace_all(text, |c: &regex::Captures<'_>| {
            self.controls += 1;
            format!("⟦U+{:04X}⟧", c[0].chars().next().unwrap() as u32)
        });
        self.fences += text.matches("```").count();
        text.replace("```", "⟦U+0060×3⟧")
    }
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
