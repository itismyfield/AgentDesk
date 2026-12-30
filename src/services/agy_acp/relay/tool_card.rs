use super::Tool;
use crate::domain::tool_summary::code_mode::is_script_command;
use crate::domain::tool_summary::{
    class, description_text, safe_tool_summary, shell_comment_split,
};
use crate::services::agy_acp::dialect::Dialect;
use crate::services::tui_o::writer::ActivityTools;
use serde_json::{Value, json};

impl Tool {
    pub(super) fn summary_input(&self) -> String {
        let location = self.locations.first().filter(|_| self.locations.len() == 1);
        let mut input = json!({
            "ServerName": self.mcp_server,
            "ToolName": self.mcp_tool,
            "Action": self.task_action,
            "command": self.command,
            "path": self.path.as_deref().or_else(|| location.map(|item| item.path.as_str())),
            "offset": location
                .filter(|item| self.path.as_deref().is_none_or(|path| path == item.path.as_str()))
                .and_then(|item| item.line),
            "query": self.query,
            "url": self.url,
        });
        if let Some(fields) = input.as_object_mut() {
            fields.extend(self.input.clone());
            if let Some(end) = fields.remove("EndLine").and_then(|v| v.as_u64())
                && let Some(start) = fields.get("offset").and_then(Value::as_u64)
                && start > 0
                && end >= start
            {
                fields.insert("limit".into(), (end - start + 1).into());
            }
            if let Some(summary) = fields.remove("toolSummary")
                && class(self.card_name().unwrap_or_default()) == "Bash"
                && self
                    .command
                    .as_deref()
                    .and_then(shell_comment_split)
                    .is_none()
                && summary
                    .as_str()
                    .is_some_and(|text| description_text(text, true).is_some())
            {
                fields.insert("description".into(), summary);
            }
        }
        input.to_string()
    }

    pub fn image_summary(&self) -> Option<String> {
        let name = self.card_name()?;
        safe_tool_summary(name, &self.summary_input(), self.cwd.as_deref())
    }

    pub(super) fn card(&self, cards: &mut ActivityTools, dialect: Dialect, id: &str) {
        let codex = dialect == Dialect::Codex;
        let script = codex
            && is_script_command(id)
            && (self.kind.as_deref() == Some("execute")
                || self.name.as_deref() == Some("exec_command"));
        let fallback_title = self.title.as_deref().filter(|_| {
            codex
                && self.name.as_deref() == Some("exec_command")
                && matches!(self.kind.as_deref(), Some("read" | "search"))
                && self.command.is_none()
                && !self.input.contains_key("cmd")
        });
        let result = match self.status.as_deref() {
            Some("completed") if !script => Some('✓'),
            Some("failed") if self.ended.as_ref().is_some_and(|end| end.after_stop) => Some('?'),
            Some("failed") => Some('✗'),
            Some("completed" | "cancelled" | "canceled") => Some('?'),
            _ => None,
        };
        let listing = fallback_title.and_then(listing_summary);
        let input = listing.as_deref().map_or_else(
            || self.summary_input(),
            |command| json!({"command": command}).to_string(),
        );
        cards.push(
            if script {
                "exec"
            } else {
                self.card_name().unwrap_or_default()
            },
            &input,
            self.cwd.as_deref(),
            result,
            self.exit_code,
            fallback_title.filter(|_| listing.is_none()),
        );
    }
}

fn listing_summary(title: &str) -> Option<String> {
    if title == "List files" {
        return Some("ls".into());
    }
    let path = title.strip_prefix("List files in '")?.strip_suffix('\'')?;
    if path.is_empty()
        || !path
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.~/".contains(c))
    {
        return None;
    }
    description_text(title, true)?;
    let prefix = if path.starts_with(['/', '~'])
        || matches!(path, "." | "..")
        || path.starts_with("./")
        || path.starts_with("../")
    {
        ""
    } else {
        "./"
    };
    Some(format!("ls {prefix}{path}"))
}
