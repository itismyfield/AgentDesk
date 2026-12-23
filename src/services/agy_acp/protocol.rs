// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityProtocol.ts

//! ACP request/reply codecs and how agy's native tool calls, questions and exit codes read.
//! Subagent, swarm and plan mapping go with the child-work port; T3's UI shaping is not ported.

use serde_json::{Value, json};

use super::dialect::Dialect;
use super::wire;

pub const TOOL_TEXT_LIMIT: usize = 8_000;
pub const TOOL_TEXT_TRUNCATED: &str = "[Earlier output truncated]\n\n";
const COMMAND_LINE_TRUNCATED: &str = "\n\n[Command truncated]";

pub const AUTH_REQUIRED: i64 = super::rpc::AUTH_REQUIRED;
/// `agy acp` 1.5.23+ answers an unknown `sessionId` with this instead of `INVALID_PARAMS`.
pub const RESOURCE_NOT_FOUND: i64 = super::rpc::RESOURCE_NOT_FOUND;
pub const METHOD_NOT_FOUND: i64 = super::rpc::METHOD_NOT_FOUND;
pub const INVALID_PARAMS: i64 = -32602;

/// What an error response says about the request; any error response means agy did not run it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    AuthRequired,
    /// The session id is gone: the input was not delivered and a new session is needed.
    SessionNotFound,
    InvalidParams,
    MethodNotFound,
    Other,
}

/// -32002 names a lost session only for a method that addresses an existing session.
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

/// `session/resume` reattaches a session a previous child created, without replaying history.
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

/// The `session/resume` reply carries no fields AgentDesk needs, but it must be an object.
pub fn parse_resume(result: &Value) -> Result<(), String> {
    match result {
        Value::Object(_) => Ok(()),
        other => Err(format!(
            "agy acp session/resume returned a non-object result: {other}"
        )),
    }
}

/// One `tool_call` / `tool_call_update` as merged so far.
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

/// JSON has one number type, so an integral `1.0` is the integer 1.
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

/// Keeps the tail of long tool text.
pub fn bound_text(text: &str, limit: usize) -> String {
    let len = char_len(text);
    if len <= limit {
        return text.to_owned();
    }
    let tail: String = text.chars().skip(len - limit).collect();
    format!("{TOOL_TEXT_TRUNCATED}{tail}")
}

/// Command output keeps its tail, and text bounded once is not bounded again.
pub fn bound_command_text(text: &str, limit: usize) -> String {
    let len = char_len(text);
    let marker = char_len(TOOL_TEXT_TRUNCATED);
    if len <= limit || (len <= limit + marker && text.starts_with(TOOL_TEXT_TRUNCATED)) {
        return text.to_owned();
    }
    bound_text(text, limit)
}

/// A command line's program and target are at its start, so it keeps its head.
pub fn bound_command_line(text: &str, limit: usize) -> String {
    let len = char_len(text);
    let marker = char_len(COMMAND_LINE_TRUNCATED);
    if len <= limit || (len <= limit + marker && text.ends_with(COMMAND_LINE_TRUNCATED)) {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}{COMMAND_LINE_TRUNCATED}")
}

/// What agy's native run_command reported, under any of its field spellings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeCommand {
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub output: Option<String>,
    pub exit_code: Option<i64>,
    /// `completed` becomes `failed` for a non-zero exit, which agy reports as completed.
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

pub fn native_command(call: &ToolCall<'_>) -> NativeCommand {
    native_command_with_exit(call, None)
}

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
    let text = first_text(&[(output, &["combinedOutput", "combined_output"])]);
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
        output: text.map(|text| bound_command_text(text, TOOL_TEXT_LIMIT)),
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
        let mut line = Vec::new();
        rpc::write_line(&mut line, message).unwrap();
        assert_eq!(line.pop(), Some(b'\n'));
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
        // -32002 to a request that names no existing session is not a lost session.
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
        // From 1.5.23, or from an agy that reported no version, -32602 is a malformed request.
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
        // `session/new` names no existing session, whatever the agy version.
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
        let native = native_command(&ToolCall::from_update(&failed_command));
        assert_eq!(native.status.as_deref(), Some("failed"));
        assert_eq!(native.command.as_deref(), Some("cargo test"));
        assert_eq!(
            (native.cwd.as_deref(), native.exit_code),
            (Some("/w"), Some(101))
        );

        let float_exit = json!({"kind": "execute", "status": "completed",
            "rawOutput": {"exitCode": 1.0}});
        let native = native_command(&ToolCall::from_update(&float_exit));
        assert_eq!(
            (native.exit_code, native.status.as_deref()),
            (Some(1), Some("failed"))
        );
        let clean_exit =
            json!({"kind": "execute", "status": "completed", "rawOutput": {"exitCode": 0.0}});
        let native = native_command(&ToolCall::from_update(&clean_exit));
        assert_eq!(native.status.as_deref(), Some("completed"));

        // agy names the kind on `tool_call` and reports the exit code on a bare update.
        let mut executing = std::collections::HashSet::new();
        let frame = |update: Value| json!({"sessionId": "s", "update": update});
        let announce = frame(json!({"sessionUpdate": "tool_call", "toolCallId": "c1",
            "kind": "execute", "title": "Run", "rawInput": {"CommandLine": "false"}}));
        assert!(
            wire::session_update(&announce, "s")
                .and_then(|update| wire::stream_update(update, &mut executing))
                .is_some()
        );
        let settle = frame(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1",
            "status": "completed", "rawOutput": {"exitCode": 1.0}}),
        );
        let result = wire::session_update(&settle, "s")
            .and_then(|update| wire::stream_update(update, &mut executing));
        assert!(matches!(
            result,
            Some(wire::Update::ToolResult { is_error: true, .. })
        ));
    }

    #[test]
    fn agy_native_command_terminal_output() {
        type Case<'a> = (&'a str, bool, Value, Option<(&'a str, bool)>);

        let long = format!("{}END", "가".repeat(700));
        let tail = format!("…{}END", "가".repeat(664));
        let announce = json!({"sessionUpdate": "tool_call", "toolCallId": "c",
            "kind": "execute", "title": "Run", "rawInput": {"CommandLine": "make"}});
        let settle = |extra: Value| {
            let mut update = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c",
                "status": "completed"});
            update
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            update
        };
        let rows: [Case<'_>; 7] = [
            (
                "camel tail, non-zero exit",
                true,
                settle(json!({"rawOutput": {"combinedOutput": long, "exitCode": 2}})),
                Some((&tail, true)),
            ),
            (
                "snake output, kind on final frame",
                true,
                settle(json!({"kind": "execute",
                    "rawOutput": {"combined_output": "ok\n", "exit_code": 0}})),
                Some(("ok\n", false)),
            ),
            (
                "kind only on final frame",
                false,
                settle(
                    json!({"kind": "execute", "rawOutput": {"combinedOutput": "x", "exitCode": 1}}),
                ),
                Some(("x", true)),
            ),
            (
                "execute inferred from final command line",
                false,
                settle(json!({"rawOutput": {"commandLine": "make",
                    "combinedOutput": "build failed", "exitCode": 2}})),
                Some(("build failed", true)),
            ),
            (
                "no native output falls back to content",
                true,
                settle(
                    json!({"content": [{"type": "content", "content": {"type": "text", "text": "summary"}}],
                    "rawOutput": {"exitCode": 0}}),
                ),
                Some(("summary", false)),
            ),
            (
                "ordinary tool keeps content",
                false,
                settle(
                    json!({"kind": "read", "content": [{"type": "text", "text": "file"}],
                    "rawOutput": {"combinedOutput": "ignored", "exitCode": 1}}),
                ),
                Some(("file", false)),
            ),
            (
                "other session is refused",
                true,
                settle(json!({"rawOutput": {"combinedOutput": "x", "exitCode": 0}})),
                None,
            ),
        ];
        for (name, announced, update, expected) in rows {
            let mut executing = std::collections::HashSet::new();
            if announced {
                let frame = json!({"sessionId": "s", "update": announce});
                assert!(
                    wire::session_update(&frame, "s")
                        .and_then(|update| wire::stream_update(update, &mut executing))
                        .is_some(),
                    "{name}"
                );
            }
            let session = if expected.is_some() { "s" } else { "other" };
            let frame = json!({"sessionId": session, "update": update});
            let result = wire::session_update(&frame, "s")
                .and_then(|update| wire::stream_update(update, &mut executing));
            if let Some(wire::Update::ToolResult { content, .. }) = &result {
                assert!(content.len() <= 2000, "{name}");
            }
            let want = expected.map(|(content, is_error)| wire::Update::ToolResult {
                id: Some("c".into()),
                content: content.into(),
                is_error,
            });
            assert_eq!(result, want, "{name}");
        }
    }
}
