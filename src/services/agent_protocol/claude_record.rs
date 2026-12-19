use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read};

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
    pub(crate) fn reply_close(self) -> bool {
        matches!(self, Self::TurnDuration | Self::StopSummary)
    }

    pub(crate) fn submits_input(self) -> bool {
        matches!(self, Self::User | Self::ScheduledFire)
    }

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
            Some(
                "ai-title"
                | "session-owner"
                | "atis-latch"
                | "cost-state"
                | "tools-used"
                | "pr-link"
                | "frame-link"
                | "repl-mode"
                | "api-request-route"
                | "data-flow-incomplete"
                | "data-flow-records"
                | "derived-from",
            ) => Self::Metadata,
            Some(_) => Self::Other,
            None => Self::Missing,
        }
    }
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
            kind: ClaudeKind::classify(raw["type"].as_str(), raw["subtype"].as_str()),
            message,
            content: &message["content"],
            meta: raw["isMeta"] == true,
            compact_summary: is_claude_compact_summary(raw),
            sidechain: claude_sidechain_record(raw),
        }
    }

    fn single_text(self) -> Option<&'a str> {
        self.content.as_str().or_else(|| match self.blocks() {
            [block] if block["type"] == "text" => block["text"].as_str(),
            _ => None,
        })
    }

    pub(crate) fn interrupted(self) -> bool {
        self.kind == ClaudeKind::User
            && self
                .single_text()
                .is_some_and(|text| claude_interrupt_text(text.trim()))
    }

    pub(crate) fn root_prompt(self) -> bool {
        self.kind == ClaudeKind::User
            && !self.sidechain
            && !self.meta
            && !self.compact_summary
            && !self.interrupted()
            && (self
                .content
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
                || (self.blocks_of("text").next().is_some()
                    && self.blocks_of("tool_result").next().is_none()))
    }

    pub(crate) fn root_output(self) -> bool {
        !self.sidechain && matches!(self.kind, ClaudeKind::Assistant | ClaudeKind::Result)
    }

    pub(crate) fn classifier_target(self, session: Option<&str>) -> Option<&'a str> {
        if self.kind != ClaudeKind::Refusal
            || self.sidechain
            || session
                .zip(self.raw["sessionId"].as_str())
                .is_some_and(|(a, b)| a != b)
        {
            return None;
        }
        self.raw["refusedUserMessageUuid"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
    }

    pub(crate) fn prompt_id(self) -> Option<&'a str> {
        self.root_prompt()
            .then(|| self.raw["uuid"].as_str())
            .flatten()
            .filter(|id| !id.trim().is_empty())
    }

    pub(crate) fn turn_end(self) -> bool {
        self.kind == ClaudeKind::Result || self.kind.reply_close() || self.interrupted()
    }

    pub(crate) fn native_notification(self) -> bool {
        self.kind == ClaudeKind::User
            && self.meta
            && self.raw["origin"]["kind"] == "task-notification"
    }

    pub(crate) fn classifier_task_notice(self) -> bool {
        self.native_notification()
            && self.compatible_user_role()
            && !self.sidechain
            && !self.compact_summary
            && self
                .single_text()
                .and_then(whole_task_notification)
                .is_some()
    }

    pub(crate) fn classifier_task_opener(self, session: Option<&str>) -> Option<&'a str> {
        let native = self.raw["sessionId"]
            .as_str()
            .filter(|id| !id.trim().is_empty())?;
        if session.is_some_and(|expected| expected != native) || !self.classifier_task_notice() {
            return None;
        }
        self.raw["uuid"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
    }

    pub(crate) fn session_id(self) -> Option<&'a str> {
        self.raw["sessionId"]
            .as_str()
            .or_else(|| self.raw["session_id"].as_str())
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

pub fn is_claude_compact_summary(raw: &Value) -> bool {
    raw["isCompactSummary"] == true
}

pub(crate) fn claude_sidechain_record(raw: &Value) -> bool {
    raw["isSidechain"] == true
}

pub(crate) fn claude_interrupt_text(text: &str) -> bool {
    matches!(
        text,
        "[Request interrupted by user]" | "[Request interrupted by user for tool use]"
    )
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct ClaudeClassifierTurn {
    opener: Option<(String, Option<String>, bool)>,
    pub(crate) idle: bool,
}

impl ClaudeClassifierTurn {
    pub fn new(idle: bool) -> Self {
        Self { idle, opener: None }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.opener.is_some()
    }

    pub fn task(&self) -> Option<&str> {
        match &self.opener {
            Some((id, _, true)) => Some(id),
            _ => None,
        }
    }

    pub fn observe<'a>(&mut self, value: &'a Value, session: Option<&str>) -> Option<&'a str> {
        let row = ClaudeRecord::new(value);
        let row_session = value["sessionId"].as_str();
        if row.sidechain
            || session
                .zip(row_session)
                .is_some_and(|(known, seen)| known != seen)
        {
            return None;
        }
        let refused = self.opener.as_ref().and_then(|(id, opener_session, task)| {
            let expected = session.or(opener_session.as_deref());
            row.classifier_target(expected)
                .filter(|target| *target == id && (!*task || row_session == expected))
        });
        if refused.is_some() || row.turn_end() {
            *self = Self::new(true);
        } else if let Some(id) = row.prompt_id() {
            self.opener = Some((
                id.to_owned(),
                row_session.or(session).map(str::to_owned),
                false,
            ));
            self.idle = false;
        } else if self.idle
            && let Some(id) = row.classifier_task_opener(session)
        {
            self.opener = Some((id.to_owned(), row_session.map(str::to_owned), true));
            self.idle = false;
        } else if row.root_prompt() {
            *self = Self::default();
        } else if row.root_output()
            || (self.idle && row.classifier_task_notice())
            || (!row.meta && row.kind.submits_input())
        {
            self.idle = false;
        }
        refused
    }
}

fn whole_task_notification(text: &str) -> Option<()> {
    let mut body = text
        .trim()
        .strip_prefix("<task-notification>")?
        .strip_suffix("</task-notification>")?
        .trim();
    let (mut id, mut status) = (false, false);
    while !body.is_empty() {
        let (tag, content) = body.strip_prefix('<')?.split_once('>')?;
        let close = format!("</{tag}>");
        let (value, next) = content.split_once(close.as_str())?;
        let value = value.trim();
        match tag {
            "task-id" | "task_id"
                if !id
                    && !value.is_empty()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
            {
                id = true
            }
            "status"
                if !status
                    && matches!(
                        value,
                        "completed"
                            | "done"
                            | "finished"
                            | "success"
                            | "failed"
                            | "error"
                            | "killed"
                            | "aborted"
                            | "stopped"
                            | "cancelled"
                            | "canceled"
                            | "timed_out"
                    ) =>
            {
                status = true
            }
            "tool-use-id" | "tool_use_id" | "output-file" | "output_file" | "summary"
            | "result" | "usage" | "duration" => {}
            _ => return None,
        }
        body = next.trim_start();
    }
    (id && status).then_some(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstRecord {
    NotWritten,
    Session(String),
    Unnamed,
}

impl FirstRecord {
    const LIMIT: u64 = 1 << 20;

    pub(crate) fn read(source: impl Read) -> io::Result<Self> {
        let mut line = Vec::new();
        BufReader::new(source.take(Self::LIMIT)).read_until(b'\n', &mut line)?;
        Ok(line
            .strip_suffix(b"\n")
            .map_or(Self::NotWritten, Self::complete))
    }

    pub(crate) fn complete(line: &[u8]) -> Self {
        if line.len() as u64 >= Self::LIMIT {
            return Self::NotWritten;
        }
        serde_json::from_slice::<Value>(line)
            .ok()
            .and_then(|record| record.get("sessionId")?.as_str().map(str::to_string))
            .map_or(Self::Unnamed, Self::Session)
    }
}
