use serde_json::{Value, json};

use super::protocol::{ErrorClass, classify_error, session_in_use};

pub(super) const AUTH_REQUIRED: i64 = -32000;
pub(super) const RESOURCE_NOT_FOUND: i64 = -32002;
pub(super) const QUOTA_EXCEEDED: i64 = -32003;
pub(super) const METHOD_NOT_FOUND: i64 = -32601;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Value,
    pub exact: bool,
}

pub(super) fn process_exit(error: &RpcError, raw: &[u8]) -> bool {
    match error.code {
        -32603 => {
            error.message
                == "Internal error: The Claude Agent process exited unexpectedly. Please start a new session."
                && serde_json::from_slice::<Value>(raw)
                    .is_ok_and(|frame| frame["error"].get("data").is_none())
        }
        1001 => {
            error.message.starts_with("The Codex app-server ")
                && error.data["restartable"] == true
                && (error.data["exitCode"].is_i64() || error.data["signal"].is_string())
        }
        _ => false,
    }
}

fn exact_error(reply: &Value, error: &Value) -> bool {
    reply["jsonrpc"] == "2.0"
        && reply.get("method").is_none()
        && reply.get("result").is_none()
        && error["code"].as_i64().is_some()
        && error["message"].as_str().is_some()
}

pub(super) fn exact_prompt_terminal(reply: &Value) -> bool {
    if let Some(error) = reply.get("error") {
        exact_error(reply, error)
    } else {
        reply["jsonrpc"] == "2.0"
            && reply.get("method").is_none()
            && reply["result"]["stopReason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Inbound {
    Response {
        id: u64,
        outcome: Result<Value, RpcError>,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

pub(super) fn parse(line: &[u8]) -> Option<Inbound> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let method = value.get("method").and_then(Value::as_str);
    let params = || value.get("params").cloned().unwrap_or(Value::Null);
    match (value.get("id"), method) {
        (Some(id), Some(method)) => Some(Inbound::Request {
            id: id.clone(),
            method: method.to_owned(),
            params: params(),
        }),
        (None, Some(method)) => Some(Inbound::Notification {
            method: method.to_owned(),
            params: params(),
        }),
        (Some(id), None) => {
            let outcome = match value.get("error") {
                Some(error) => Err(RpcError {
                    exact: exact_error(&value, error),
                    code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    data: error.get("data").cloned().unwrap_or_default(),
                }),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
            Some(Inbound::Response {
                id: id.as_u64()?,
                outcome,
            })
        }
        (None, None) => None,
    }
}

const LOGIN_REQUIRED: &str = "계정 인증이 필요해요.";

pub fn login_required(reason: &str) -> bool {
    reason.contains(LOGIN_REQUIRED) || reason.contains("인증이 필요합니다.")
}

pub(super) fn rpc_message(error: &RpcError, method: &str) -> String {
    provider_message("agy", error, method)
}

pub(super) fn provider_message(name: &str, error: &RpcError, method: &str) -> String {
    if error.code == AUTH_REQUIRED {
        return format!(
            "{name} {LOGIN_REQUIRED} 이 컴퓨터에서 {name}에 직접 로그인한 뒤 다시 보내 주세요."
        );
    }
    if session_in_use(error) {
        return format!("{name} 대화가 다른 곳에서 열려 있어요. 그쪽을 닫은 뒤 다시 보내 주세요.");
    }
    if classify_error(method, error.code) == ErrorClass::SessionNotFound {
        return format!("{name} acp {method}: session not found; the message was not delivered");
    }
    format!(
        "{name} acp {method} failed ({}): {}",
        error.code, error.message
    )
}

pub(super) fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

pub(super) fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

pub(super) fn response(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub(super) fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}
