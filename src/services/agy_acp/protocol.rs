// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityProtocol.ts
//! How agy's native tool calls read: commands and schedules that outlive a prompt, native
//! questions and run_command exit codes. Subagent, swarm and `update_steps` plan mapping go with
//! the child-work port; T3's UI presentation and payload sanitizing are not ported.

use serde_json::{Value, json};

use super::wire;

pub const TOOL_TEXT_LIMIT: usize = 8_000;
pub const TOOL_TEXT_TRUNCATED: &str = "[Earlier output truncated]\n\n";
const COMMAND_LINE_TRUNCATED: &str = "\n\n[Command truncated]";

/// agy keeps its own `schedule` call in progress until the wake fires, then replies by itself.
const SCHEDULE_TITLES: [&str; 2] = ["Run schedule", "Running schedule"];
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

pub fn classify_error(code: i64) -> ErrorClass {
    match code {
        AUTH_REQUIRED => ErrorClass::AuthRequired,
        RESOURCE_NOT_FOUND => ErrorClass::SessionNotFound,
        INVALID_PARAMS => ErrorClass::InvalidParams,
        METHOD_NOT_FOUND => ErrorClass::MethodNotFound,
        _ => ErrorClass::Other,
    }
}

/// `session/resume` reattaches a session a previous child created, without replaying history.
pub fn resume_session_params(session: &str, cwd: &str, system_append: Option<&str>) -> Value {
    let mut params = wire::new_session_params(cwd, system_append);
    params["sessionId"] = json!(session);
    params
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

    fn titled(&self, titles: &[&str]) -> bool {
        self.title.is_some_and(|title| titles.contains(&title))
    }
}

/// The agent goes on running a command or a scheduled wake after its prompt ends and replies
/// by itself when it finishes; a daemon may never finish.
pub fn tool_outlives_prompt(call: &ToolCall<'_>) -> bool {
    call.titled(&SCHEDULE_TITLES) || command_outlives_prompt(call)
}

/// A non-daemon command the agent awaits; unlike a schedule, it reports progress while it runs.
pub fn command_outlives_prompt(call: &ToolCall<'_>) -> bool {
    !call.titled(&SCHEDULE_TITLES)
        && call.kind == Some("execute")
        && call.raw_input.get("IsDaemon") != Some(&Value::Bool(true))
}

/// Native questions share `session/request_permission`, but their choices are not approvals.
pub fn is_user_input_request(params: &Value) -> bool {
    params
        .pointer("/toolCall/toolCallId")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with("interaction_"))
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

fn first_text<'v>(sources: &[(&'v Value, &[&str])]) -> Option<&'v str> {
    sources.iter().find_map(|(value, keys)| {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(Value::as_str))
    })
}

pub fn native_command(call: &ToolCall<'_>) -> NativeCommand {
    let (input, output) = (call.raw_input, call.raw_output);
    let command = first_text(&[
        (
            input,
            &["CommandLine", "command_line", "commandLine", "command"],
        ),
        (output, &["commandLine", "command_line"]),
    ])
    .map(str::trim)
    .filter(|command| !command.is_empty())
    .map(|command| bound_command_line(command, TOOL_TEXT_LIMIT));
    let cwd = first_text(&[
        (
            input,
            &[
                "Cwd",
                "WorkingDirectory",
                "working_dir",
                "workingDir",
                "cwd",
            ],
        ),
        (output, &["workingDir", "working_dir"]),
    ])
    .map(str::trim)
    .filter(|cwd| !cwd.is_empty())
    .map(|cwd| bound_text(cwd, TOOL_TEXT_LIMIT));
    let text = first_text(&[(output, &["combinedOutput", "combined_output"])]);
    let exit_code = ["exitCode", "exit_code"]
        .iter()
        .find_map(|key| output.get(*key).and_then(Value::as_i64));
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
            ("session/resume", resume_session_params("s-1", "/w", None)),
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
        let resume = resume_session_params("s-1", "/w", Some("SYS"));
        assert_eq!(resume["sessionId"], "s-1");
        assert_eq!(
            resume["_meta"]["antigravity"]["systemPrompt"]["append"],
            "SYS"
        );
        let cancel = rpc::notification("session/cancel", wire::cancel_params("s-1"));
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
        assert!(support::steers_with_prompt(agent.version.as_deref()));
        let new = reply(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s-1"}}"#).unwrap();
        assert_eq!(wire::parse_session_id(&new).unwrap(), "s-1");
        let resumed = reply(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#).unwrap();
        assert!(!support::advertises_resume(&resumed));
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
        assert_eq!(classify_error(new_agy.code), ErrorClass::SessionNotFound);
        assert!(support::session_missing(new_agy.code, Some("1.5.23")));
        assert!(support::session_missing(new_agy.code, None));
        assert!(rpc::rpc_message(&new_agy, "prompt").contains("not delivered"));
        let invalid = missing(-32602);
        assert_eq!(classify_error(invalid.code), ErrorClass::InvalidParams);
        // From 1.5.23, -32602 is a malformed request, not a lost session.
        assert!(!support::session_missing(
            invalid.code,
            Some("agy_acp_server_1.5.23")
        ));
        assert!(support::session_missing(invalid.code, Some("v1.5.22")));
        assert!(!support::session_missing(-32603, Some("1.5.22")));
        assert_eq!(classify_error(-32000), ErrorClass::AuthRequired);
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
        assert!(tool_outlives_prompt(&ToolCall::from_update(
            &failed_command
        )));
        let daemon = json!({"toolCallId": "t2", "kind": "execute", "rawInput": {"IsDaemon": true}});
        assert!(!tool_outlives_prompt(&ToolCall::from_update(&daemon)));
        let schedule = json!({"toolCallId": "t3", "kind": "execute", "title": "Run schedule"});
        let schedule = ToolCall::from_update(&schedule);
        assert!(tool_outlives_prompt(&schedule) && !command_outlives_prompt(&schedule));

        assert!(is_user_input_request(
            &json!({"toolCall": {"toolCallId": "interaction_1"}})
        ));
        assert!(!is_user_input_request(
            &json!({"toolCall": {"toolCallId": "call_1"}})
        ));
    }
}
