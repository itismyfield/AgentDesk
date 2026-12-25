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
pub(crate) struct RecordedToolSpan {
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

pub(crate) fn tool_ended(status: Option<&str>) -> bool {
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

const COMMAND_KEYS: [&str; 4] = ["CommandLine", "command_line", "commandLine", "command"];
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::rpc::{self, Inbound, RpcError};
    use super::super::support;
    use super::*;

    fn round_trip(message: &Value) -> Inbound {
        let line = serde_json::to_vec(message).unwrap();
        rpc::parse(&line).expect("framed message parses")
    }

    fn reply(line: &str) -> Result<Value, RpcError> {
        match rpc::parse(line.as_bytes()) {
            Some(Inbound::Response { outcome, .. }) => outcome,
            other => panic!("not a response: {other:?}"),
        }
    }

    #[test]
    fn acp_requests_and_replies_round_trip() {
        let requests = [
            ("initialize", wire::initialize_params()),
            ("session/new", wire::new_session_params("/w", Some("SYS"))),
            (
                "session/resume",
                resume_session_params(Dialect::Agy, "s-1", "/w", None),
            ),
            ("session/prompt", wire::prompt_params("s-1", "hi")),
        ];
        for (id, (method, params)) in (1u64..).zip(requests) {
            let sent = rpc::request(id, method, params.clone());
            let Inbound::Request {
                id: got,
                method: m,
                params: p,
            } = round_trip(&sent)
            else {
                panic!("{method} did not read back as a request");
            };
            assert_eq!((got, m.as_str(), p), (json!(id), method, params));
        }
        let resume = resume_session_params(Dialect::Agy, "s-1", "/w", Some("SYS"));
        assert_eq!(resume["sessionId"], "s-1");
        assert_eq!(
            resume["_meta"]["antigravity"]["systemPrompt"]["append"],
            "SYS"
        );
        let cancel = wire::cancel_notification("s-1");
        assert_eq!(
            round_trip(&cancel),
            Inbound::Notification {
                method: "session/cancel".into(),
                params: json!({"sessionId": "s-1"}),
            }
        );

        let init = reply(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"version":"1.5.23"},
            "agentCapabilities":{"sessionCapabilities":{"resume":{}},"_meta":{"antigravity":{"systemPrompt":{"append":true}}}}}}"#,
        )
        .unwrap();
        let agent = wire::parse_initialize(&init).unwrap();
        assert!(agent.system_prompt_append && support::advertises_resume(&init));
        let new = reply(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s-1"}}"#).unwrap();
        assert_eq!(wire::parse_session_id(&new).unwrap(), "s-1");
        let resumed = reply(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#).unwrap();
        assert_eq!(parse_resume(&resumed), Ok(()));
        assert!(!support::advertises_resume(&resumed));
        let malformed = reply(r#"{"jsonrpc":"2.0","id":3,"result":[]}"#).unwrap();
        assert!(parse_resume(&malformed).is_err());
        assert!(parse_resume(&Value::Null).is_err());
        let stopped = reply(r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"cancelled"}}"#);
        assert_eq!(
            wire::parse_stop_reason(&stopped.unwrap()),
            wire::StopReason::Cancelled
        );
    }

    #[test]
    fn unknown_session_reply_is_session_loss_not_unknown_outcome() {
        let missing = |code: i64| {
            reply(&format!(
                r#"{{"jsonrpc":"2.0","id":5,"error":{{"code":{code},"message":"Resource not found"}}}}"#
            ))
            .unwrap_err()
        };
        let new_agy = missing(-32002);
        let prompt = "session/prompt";
        assert_eq!(
            classify_error(prompt, new_agy.code),
            ErrorClass::SessionNotFound
        );
        assert!(support::session_missing(
            prompt,
            new_agy.code,
            Some("1.5.23")
        ));
        assert!(support::session_missing(
            "session/resume",
            new_agy.code,
            None
        ));
        assert!(rpc::rpc_message(&new_agy, prompt).contains("not delivered"));
        assert_eq!(
            classify_error("initialize", new_agy.code),
            ErrorClass::Other
        );
        assert!(!support::session_missing("initialize", new_agy.code, None));
        assert!(!rpc::rpc_message(&new_agy, "initialize").contains("session not found"));
        let invalid = missing(-32602);
        assert_eq!(
            classify_error(prompt, invalid.code),
            ErrorClass::InvalidParams
        );
        assert!(support::session_missing(
            prompt,
            invalid.code,
            Some("v1.5.22")
        ));
        assert!(!support::session_missing(
            prompt,
            invalid.code,
            Some("agy_acp_server_1.5.23")
        ));
        assert!(!support::session_missing(prompt, invalid.code, None));
        assert!(!support::session_missing(
            prompt,
            invalid.code,
            Some("dev-build")
        ));
        assert!(!support::session_missing(prompt, -32603, Some("1.5.22")));
        assert!(!support::session_missing(
            "session/new",
            invalid.code,
            Some("1.5.22")
        ));
        assert_eq!(
            classify_error("initialize", -32000),
            ErrorClass::AuthRequired
        );
    }

    #[test]
    fn agy_tool_call_updates_read_as_tool_states() {
        let failed_command = json!({"toolCallId": "t1", "kind": "execute", "status": "completed",
            "rawInput": {"CommandLine": "  cargo test  ", "Cwd": "/w"},
            "rawOutput": {"combined_output": "boom", "exit_code": 101}});
        let native = native_command_with_exit(&ToolCall::from_update(&failed_command), None);
        assert_eq!(native.status.as_deref(), Some("failed"));
        assert_eq!(native.command.as_deref(), Some("cargo test"));
        assert_eq!(
            (native.cwd.as_deref(), native.exit_code),
            (Some("/w"), Some(101))
        );

        let float_exit = json!({"kind": "execute", "status": "completed",
            "rawOutput": {"exitCode": 1.0}});
        let native = native_command_with_exit(&ToolCall::from_update(&float_exit), None);
        assert_eq!(
            (native.exit_code, native.status.as_deref()),
            (Some(1), Some("failed"))
        );
        let clean_exit =
            json!({"kind": "execute", "status": "completed", "rawOutput": {"exitCode": 0.0}});
        let native = native_command_with_exit(&ToolCall::from_update(&clean_exit), None);
        assert_eq!(native.status.as_deref(), Some("completed"));
    }
}
