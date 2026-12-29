// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityProtocol.ts

use serde_json::{Value, json};

use super::dialect::Dialect;
use super::wire;

pub const TOOL_TEXT_LIMIT: usize = 8_000;
pub const TOOL_TEXT_TRUNCATED: &str = "[Earlier output truncated]\n\n";
const COMMAND_LINE_TRUNCATED: &str = "\n\n[Command truncated]";

pub const AUTH_REQUIRED: i64 = super::rpc::AUTH_REQUIRED;
pub const RESOURCE_NOT_FOUND: i64 = super::rpc::RESOURCE_NOT_FOUND;
pub const METHOD_NOT_FOUND: i64 = super::rpc::METHOD_NOT_FOUND;
pub const INVALID_PARAMS: i64 = -32602;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    AuthRequired,
    SessionNotFound,
    InvalidParams,
    MethodNotFound,
    Other,
}

pub fn names_session(method: &str) -> bool {
    method.starts_with("session/") && method != "session/new"
}

pub fn classify_error(method: &str, code: i64) -> ErrorClass {
    match code {
        AUTH_REQUIRED => ErrorClass::AuthRequired,
        RESOURCE_NOT_FOUND if names_session(method) => ErrorClass::SessionNotFound,
        INVALID_PARAMS => ErrorClass::InvalidParams,
        METHOD_NOT_FOUND => ErrorClass::MethodNotFound,
        _ => ErrorClass::Other,
    }
}

pub(super) fn session_in_use(error: &super::rpc::RpcError) -> bool {
    error.code == -32600 && error.data["reason"] == "thread_active_writer"
}

pub(super) fn resume_rejected(
    dialect: Dialect,
    error: &super::rpc::RpcError,
    selector: &str,
) -> bool {
    if dialect.streams() {
        return error.exact && error.code == RESOURCE_NOT_FOUND;
    }
    error.exact
        && match classify_error("session/resume", error.code) {
            ErrorClass::SessionNotFound | ErrorClass::MethodNotFound => true,
            ErrorClass::Other if error.code == -32603 => error
                .message
                .strip_prefix("Failed to read session ")
                .is_some_and(|detail| detail.split(';').next() == Some(selector)),
            _ => false,
        }
}

pub fn resume_session_params(
    dialect: Dialect,
    session: &str,
    cwd: &str,
    system_append: Option<&str>,
) -> Value {
    let mut params = wire::open_params(dialect, cwd, system_append);
    params["sessionId"] = json!(session);
    params
}

pub fn parse_resume(result: &Value) -> Result<(), String> {
    match result {
        Value::Object(_) => Ok(()),
        other => Err(format!(
            "agy acp session/resume returned a non-object result: {other}"
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordedToolSpan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub call_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<(usize, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

pub fn tool_ended(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "failed" | "cancelled"))
}

#[derive(Clone, Copy, Debug)]
pub struct ToolCall<'a> {
    pub id: &'a str,
    pub title: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub status: Option<&'a str>,
    pub raw_input: &'a Value,
    pub raw_output: &'a Value,
}

impl<'a> ToolCall<'a> {
    pub fn from_update(update: &'a Value) -> Self {
        let text = |key: &str| update.get(key).and_then(Value::as_str);
        let field = |key: &str| update.get(key).unwrap_or(&Value::Null);
        Self {
            id: text("toolCallId").unwrap_or(""),
            title: text("title"),
            kind: text("kind"),
            status: text("status"),
            raw_input: field("rawInput"),
            raw_output: field("rawOutput"),
        }
    }
}

fn json_int(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let number = value.as_f64()?;
        let integral =
            number.fract() == 0.0 && (i64::MIN as f64..i64::MAX as f64).contains(&number);
        integral.then_some(number as i64)
    })
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

pub fn bound_text(text: &str, limit: usize) -> String {
    let len = char_len(text);
    if len <= limit {
        return text.to_owned();
    }
    let tail: String = text.chars().skip(len - limit).collect();
    format!("{TOOL_TEXT_TRUNCATED}{tail}")
}

pub fn bound_command_line(text: &str, limit: usize) -> String {
    let len = char_len(text);
    let marker = char_len(COMMAND_LINE_TRUNCATED);
    if len <= limit || (len <= limit + marker && text.ends_with(COMMAND_LINE_TRUNCATED)) {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}{COMMAND_LINE_TRUNCATED}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeCommand {
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub exit_code: Option<i64>,
    pub status: Option<String>,
    pub kind: Option<String>,
}

pub(super) fn first_text<'v>(sources: &[(&'v Value, &[&str])]) -> Option<&'v str> {
    sources.iter().find_map(|(value, keys)| {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(Value::as_str))
    })
}

pub(super) const COMMAND_KEYS: [&str; 4] =
    ["CommandLine", "command_line", "commandLine", "command"];
pub(super) const PATH_KEYS: [&str; 6] = [
    "AbsolutePath",
    "TargetFile",
    "SearchPath",
    "path",
    "file_path",
    "Path",
];
const CWD_KEYS: [&str; 5] = [
    "Cwd",
    "WorkingDirectory",
    "working_dir",
    "workingDir",
    "cwd",
];

pub(super) fn native_command_with_exit(
    call: &ToolCall<'_>,
    prior_exit: Option<i64>,
) -> NativeCommand {
    let (input, output) = (call.raw_input, call.raw_output);
    let command = first_text(&[
        (input, &COMMAND_KEYS),
        (output, &["commandLine", "command_line"]),
    ])
    .map(str::trim)
    .filter(|command| !command.is_empty())
    .map(|command| bound_command_line(command, TOOL_TEXT_LIMIT));
    let cwd = first_text(&[(input, &CWD_KEYS), (output, &["workingDir", "working_dir"])])
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .map(|cwd| bound_text(cwd, TOOL_TEXT_LIMIT));
    let exit_code = ["exitCode", "exit_code"]
        .iter()
        .find_map(|key| output.get(*key).and_then(json_int))
        .or(prior_exit);
    let kind = call
        .kind
        .map(str::to_owned)
        .or_else(|| command.as_ref().map(|_| "execute".to_owned()));
    let failed = kind.as_deref() == Some("execute")
        && call.status == Some("completed")
        && exit_code.is_some_and(|code| code != 0);
    NativeCommand {
        command,
        cwd,
        exit_code,
        status: if failed {
            Some("failed".into())
        } else {
            call.status.map(str::to_owned)
        },
        kind,
    }
}
