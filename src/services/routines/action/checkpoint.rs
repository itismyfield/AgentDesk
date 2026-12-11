use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use super::without_engine_state;

pub(in crate::services::routines) fn quiet_until(
    checkpoint: Option<&Value>,
) -> Option<DateTime<Utc>> {
    checkpoint?
        .pointer("/$adk/quiet_until")?
        .as_str()?
        .parse()
        .ok()
}

pub(in crate::services::routines) fn script_checkpoint(checkpoint: Value) -> Option<Value> {
    if let Some(payload) = checkpoint
        .pointer("/$adk/checkpoint")
        .and_then(Value::as_array)
    {
        return payload.first().cloned();
    }
    Some(without_engine_state(checkpoint))
}

/// The pending checkpoint travels with the Agent run, including owner deferrals and retries.
/// Terminal empty responses save the detection checkpoint without consuming the window.
pub(in crate::services::routines) fn settled_checkpoint(
    checkpoint: Option<Value>,
    agent_completion: Option<&Value>,
) -> (Option<Value>, Option<DateTime<Utc>>) {
    let Some(until) = quiet_until(checkpoint.as_ref()) else {
        return (checkpoint, None);
    };
    let evidence = agent_completion.and_then(|result| result["completion_evidence"].as_str());
    match evidence {
        Some("session_transcripts" | "session_transcripts_no_reply") => {
            (checkpoint.and_then(script_checkpoint), Some(until))
        }
        Some("agent_quality_event_terminal") => (checkpoint.and_then(script_checkpoint), None),
        _ => (None, None),
    }
}

pub(in crate::services::routines) fn preserve_engine_state(
    checkpoint: Option<Value>,
    until: Option<DateTime<Utc>>,
    previous: Option<Value>,
) -> Option<Value> {
    if checkpoint.is_none() && until.is_none() {
        return None;
    }
    let mut state = engine_state(previous.as_ref());
    if let Some(until) = until {
        state.insert("quiet_until".into(), json!(until));
    }
    let checkpoint = checkpoint.or_else(|| previous.and_then(script_checkpoint));
    if state.is_empty() {
        checkpoint
    } else {
        Some(with_engine_state(checkpoint, state))
    }
}

pub(in crate::services::routines) fn engine_state(
    checkpoint: Option<&Value>,
) -> Map<String, Value> {
    let mut state = checkpoint
        .and_then(|value| value["$adk"].as_object())
        .cloned()
        .unwrap_or_default();
    state.remove("checkpoint");
    state
}

pub(in crate::services::routines) fn with_quiet_until(
    checkpoint: Option<Value>,
    until: DateTime<Utc>,
) -> Value {
    with_engine_state(
        checkpoint,
        Map::from_iter([("quiet_until".into(), json!(until))]),
    )
}

pub(in crate::services::routines) fn with_engine_state(
    checkpoint: Option<Value>,
    mut state: Map<String, Value>,
) -> Value {
    match checkpoint {
        Some(Value::Object(mut object)) => {
            object.insert("$adk".into(), Value::Object(state));
            Value::Object(object)
        }
        payload => {
            state.insert(
                "checkpoint".into(),
                json!(payload.into_iter().collect::<Vec<_>>()),
            );
            json!({"$adk": state})
        }
    }
}
