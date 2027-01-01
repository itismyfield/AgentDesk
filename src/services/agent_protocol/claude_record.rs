use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaudeKind {
    User,
    Assistant,
    Result,
    Progress,
    PermissionMode,
    Mode,
    Attachment,
    TurnDuration,
    StopSummary,
    Init,
    ScheduledFire,
    CompactBoundary,
    Informational,
    Refusal,
    ApiRequest,
    FileHistory,
    LastPrompt,
    QueueOperation,
    Metadata,
    Other,
    Missing,
}

impl ClaudeKind {
    pub(crate) fn classify(kind: Option<&str>, subtype: Option<&str>) -> Self {
        match kind {
            Some("system") => match subtype {
                Some("turn_duration") => Self::TurnDuration,
                Some("stop_hook_summary") => Self::StopSummary,
                Some("init") => Self::Init,
                Some("scheduled_task_fire") => Self::ScheduledFire,
                Some("compact_boundary") => Self::CompactBoundary,
                Some("informational") => Self::Informational,
                Some("model_refusal_no_fallback") => Self::Refusal,
                Some("away_summary") => Self::Metadata,
                _ => Self::Other,
            },
            Some("user") => Self::User,
            Some("assistant") => Self::Assistant,
            Some("result") => Self::Result,
            Some("progress") => Self::Progress,
            Some("permission-mode") => Self::PermissionMode,
            Some("mode") => Self::Mode,
            Some("attachment") => Self::Attachment,
            Some("api-request" | "api-request-blob" | "api-request-shape") => Self::ApiRequest,
            Some("file-history-snapshot") => Self::FileHistory,
            Some("last-prompt") => Self::LastPrompt,
            Some("queue-operation") => Self::QueueOperation,
            Some(_) => Self::Other,
            None => Self::Missing,
        }
    }
}

fn unanswered_notice(raw: &Value) -> bool {
    raw["type"] == "user"
        && raw["origin"]["kind"] == "task-notification"
        && raw["queueTranscriptOnly"] == true
}

#[derive(Clone, Copy)]
pub(crate) struct ClaudeRecord<'a> {
    pub(crate) raw: &'a Value,
    pub(crate) kind: ClaudeKind,
    pub(crate) message: &'a Value,
    pub(crate) content: &'a Value,
    pub(crate) meta: bool,
    pub(crate) compact_summary: bool,
    pub(crate) sidechain: bool,
}

impl<'a> ClaudeRecord<'a> {
    pub(crate) fn new(raw: &'a Value) -> Self {
        let message = &raw["message"];
        Self {
            raw,
            kind: if unanswered_notice(raw) {
                ClaudeKind::Metadata
            } else {
                ClaudeKind::classify(raw["type"].as_str(), raw["subtype"].as_str())
            },
            message,
            content: &message["content"],
            meta: raw["isMeta"] == true,
            compact_summary: is_claude_compact_summary(raw),
            sidechain: claude_sidechain_record(raw),
        }
    }

    pub(crate) fn queued_prompt(self) -> bool {
        let a = &self.raw["attachment"];
        self.kind == ClaudeKind::Attachment
            && !self.meta
            && !self.sidechain
            && a["type"] == "queued_command"
            && a["commandMode"] == "prompt"
            && (a["origin"]["kind"] == "human" || a.get("origin").is_none())
    }

    pub(crate) fn session_id(self) -> Option<&'a str> {
        self.raw["sessionId"]
            .as_str()
            .or_else(|| self.raw["session_id"].as_str())
    }

    pub(crate) fn api_refusal(self) -> bool {
        crate::services::tui_o::shadow::identity::claude_response::api_refusal(self.raw)
    }

    pub(crate) fn assistant_reply(self) -> bool {
        self.kind == ClaudeKind::Assistant && !self.meta && !self.sidechain && !self.api_refusal()
    }

    pub(crate) fn failed_reply(self, session: &str) -> bool {
        self.assistant_reply()
            && self.session_id().is_none_or(|id| id == session)
            && crate::domain::provider_error::claude_failure(self.raw).is_some()
    }

    pub(crate) fn refusal(self) -> bool {
        self.api_refusal() || (self.kind == ClaudeKind::Refusal && !self.sidechain)
    }

    pub(crate) fn refuses(self, prompt: &str, session: Option<&str>) -> bool {
        self.refusal()
            && session
                .zip(self.session_id())
                .is_none_or(|(prompt, row)| prompt == row)
            && (self.kind != ClaudeKind::Refusal || self.raw["refusedUserMessageUuid"] == prompt)
    }

    pub(crate) fn compatible_user_role(self) -> bool {
        self.message["role"]
            .as_str()
            .is_none_or(|role| role == "user")
    }

    pub(crate) fn blocks(self) -> &'a [Value] {
        self.content
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub(crate) fn blocks_of(self, kind: &'static str) -> impl Iterator<Item = &'a Value> {
        self.blocks()
            .iter()
            .filter(move |block| block["type"] == kind)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OpenPrompts {
    open: Vec<(String, Option<String>)>,
    companion_due: bool,
}

impl OpenPrompts {
    pub(crate) fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    pub(crate) fn first(&self) -> Option<&str> {
        self.open.first().map(|(id, _)| id.as_str())
    }

    pub(crate) fn has_other(&self, submitted: &str) -> bool {
        self.open.iter().any(|(id, _)| id != submitted)
    }

    pub(crate) fn refusal_ends(&mut self, row: ClaudeRecord<'_>, submitted: Option<&str>) -> bool {
        self.refused(row).is_some_and(|id| match submitted {
            Some(prompt) => prompt == id,
            None => self.is_empty(),
        })
    }

    pub(crate) fn refused(&mut self, row: ClaudeRecord<'_>) -> Option<String> {
        if row.sidechain {
            return None;
        }
        if row.turn_end() {
            *self = Self::default();
        } else if let Some(prompt) = row.prompt_id() {
            let session = row.session_id().map(str::to_owned);
            self.open.push((prompt.to_owned(), session));
            self.companion_due = false;
        } else if row.refusal() {
            let companion = std::mem::replace(&mut self.companion_due, !row.api_refusal());
            if companion && row.api_refusal() {
                return None;
            }
            let at = self
                .open
                .iter()
                .rposition(|(prompt, session)| row.refuses(prompt, session.as_deref()))?;
            return Some(self.open.remove(at).0);
        }
        None
    }
}

pub fn is_claude_compact_summary(raw: &Value) -> bool {
    raw["isCompactSummary"] == true
}

pub(crate) fn claude_sidechain_record(raw: &Value) -> bool {
    raw["isSidechain"] == true
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LocalCommand(Option<String>);

impl LocalCommand {
    pub(crate) fn from_prompt(row: ClaudeRecord<'_>) -> Self {
        Self(row.prompt_id().map(str::to_owned))
    }

    pub(crate) fn matches(&self, row: &Value) -> bool {
        Self::output(row) && self.0.as_ref().is_some_and(|id| row["parentUuid"] == *id)
    }

    pub(crate) fn observe(&mut self, row: &Value, first: bool) -> bool {
        let previous = std::mem::take(self);
        let command = ClaudeRecord::new(row);
        let text = command.user_text();
        if text.starts_with('/') || text.starts_with("<command-name>/") {
            *self = Self::from_prompt(command);
        }
        previous.matches(row) || first && Self::output(row)
    }

    pub(crate) fn pending(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn output(row: &Value) -> bool {
        row["type"] == "system" && row["subtype"] == "local_command"
    }
}
