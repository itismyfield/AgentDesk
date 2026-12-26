use serde_json::Value;

use crate::domain::provider_error::{FailureCause, task_complete_error};
use crate::services::agent_protocol::{CodexTurnError, codex_payload_turn_id, same_codex_turn};

pub struct CodexModel {
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub(crate) fn context(value: &Value) -> Option<(&str, Option<&str>, Option<&str>)> {
    if value.get("type")?.as_str()? != "turn_context" {
        return None;
    }
    let payload = value.get("payload")?;
    let turn = codex_payload_turn_id(payload)?;
    let settings = payload.pointer("/collaboration_mode/settings");
    let model = text(payload.get("model")).or_else(|| text(settings?.get("model")));
    let effort = text(payload.get("effort")).or_else(|| text(settings?.get("reasoning_effort")));
    Some((turn, model, effort))
}

pub(crate) fn terminal_error(
    value: &Value,
    started: Option<&str>,
    ended: Option<&str>,
) -> Option<(CodexTurnError, FailureCause, bool)> {
    let (message, code, cause) = task_complete_error(&value["payload"])?;
    Some((
        CodexTurnError { message, code },
        cause,
        same_codex_turn(started, ended),
    ))
}

fn text(value: Option<&Value>) -> Option<&str> {
    let value = value?.as_str()?.trim();
    (!value.is_empty()).then_some(value)
}
