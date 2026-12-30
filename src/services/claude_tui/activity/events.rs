use crate::services::agent_protocol::SubagentSummary;
use serde_json::Value;

pub fn summary_from_tool_use_result(value: &Value) -> Option<(SubagentSummary, Option<String>)> {
    let result = value.get("toolUseResult")?;
    let result = result.as_object()?;

    if tool_use_result_is_async_launch(value) {
        return None;
    }

    let has_accounting_field =
        result.contains_key("totalToolUseCount") || result.contains_key("totalDurationMs");
    if !has_accounting_field {
        return None;
    }

    let agent_id = agent_id_from_tool_use_result(value);
    let tool_count = result.get("totalToolUseCount").and_then(as_u64_lenient);
    let tokens = result.get("totalTokens").and_then(as_u64_lenient);
    let duration_secs = result
        .get("totalDurationMs")
        .and_then(as_u64_lenient)
        .map(|ms| ms.div_ceil(1000));

    let summary = SubagentSummary {
        tool_count,
        tokens,
        duration_secs,
    };

    Some((summary, agent_id))
}

pub fn agent_id_from_tool_use_result(value: &Value) -> Option<String> {
    value
        .get("toolUseResult")?
        .as_object()?
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaskResult<'a> {
    Refused,
    Running,
    Stopped(&'a str),
    Synchronous,
}

pub fn task_result<'a>(block: &Value, aggregate: &'a Value) -> TaskResult<'a> {
    if block["is_error"] == true || aggregate["is_error"] == true {
        TaskResult::Refused
    } else if let Some(id) = stopped_task(aggregate) {
        TaskResult::Stopped(id)
    } else if tool_use_result_is_async_launch(aggregate) {
        TaskResult::Running
    } else {
        TaskResult::Synchronous
    }
}

pub fn background_task_id(value: &Value) -> Option<&str> {
    value["toolUseResult"]["backgroundTaskId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

pub fn stopped_task(row: &Value) -> Option<&str> {
    let result = &row["toolUseResult"];
    result["task_type"].as_str()?;
    if result_error(row)
        || !result["retrieval_status"].is_null()
        || (!result["status"].is_null()
            && result["status"]
                .as_str()
                .and_then(terminal_success)
                .is_none())
    {
        return None;
    }
    result["task_id"].as_str().filter(|id| !id.is_empty())
}

fn result_error(row: &Value) -> bool {
    row["is_error"] == true
        || row["message"]["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|b| b["is_error"] == true))
}

pub(super) fn terminal_success(status: &str) -> Option<bool> {
    match status {
        "completed" | "done" | "finished" | "success" => Some(true),
        "failed" | "error" | "aborted" | "killed" | "stopped" | "cancelled" => Some(false),
        _ => None,
    }
}

pub(super) fn task_output(row: &Value) -> Option<(&str, bool)> {
    let result = &row["toolUseResult"];
    if result["retrieval_status"] != "success" || result_error(row) {
        return None;
    }
    let task = &result["task"];
    let id = task["task_id"].as_str().filter(|id| !id.is_empty())?;
    Some((id, terminal_success(task["status"].as_str()?)?))
}

pub fn tool_use_result_is_async_launch(value: &Value) -> bool {
    value
        .get("toolUseResult")
        .and_then(Value::as_object)
        .is_some_and(|result| {
            background_task_id(value).is_some()
                || result.get("isAsync").and_then(Value::as_bool) == Some(true)
                || result.get("status").and_then(Value::as_str) == Some("async_launched")
        })
}

fn as_u64_lenient(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    if let Some(f) = value.as_f64() {
        if f.is_finite() && f >= 0.0 {
            return Some(f as u64);
        }
    }
    value.as_str().and_then(|s| s.trim().parse::<u64>().ok())
}

pub fn poll_notices(text: &str, mut receive: impl FnMut(&str)) {
    let mut rest = text.trim();
    if rest.starts_with("<system>")
        && let Some((_, tail)) = rest.split_once("</system>")
    {
        rest = tail.trim_start();
    }
    while let Some(event) = rest.strip_prefix("<event ")
        && let Some((header, body)) = event.split_once('>')
        && let Some((nonce, kind)) = header
            .strip_prefix("nonce=\"")
            .and_then(|s| s.split_once("\" kind=\""))
        && !nonce.is_empty()
        && !nonce.contains('"')
        && let Some((content, tail)) = body
            .split_once(&format!("</event nonce=\"{nonce}\">"))
            .or_else(|| body.split_once("</event>"))
    {
        if kind.starts_with("task-notification\"") {
            receive(content);
        }
        rest = tail.trim_start();
    }
}
