use chrono::{DateTime, Utc};
use serde_json::{Value, json};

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

pub(in crate::services::routines) fn after_confirmed_delivery(checkpoint: Value) -> Value {
    let Some(next) = checkpoint
        .get("checkpointAfterDelivery")
        .filter(|next| next.is_object() && next.get("checkpointAfterDelivery").is_none())
    else {
        return checkpoint;
    };
    let next = without_engine_state(next.clone());
    match quiet_until(Some(&checkpoint)) {
        Some(until) => with_quiet_until(Some(next), until),
        None => next,
    }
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
        Some("session_transcripts" | "session_transcripts_no_reply" | "input_enqueued") => {
            (checkpoint.and_then(script_checkpoint), Some(until))
        }
        Some("agent_quality_event_terminal") => (checkpoint.and_then(script_checkpoint), None),
        _ => (None, None),
    }
}

pub(in crate::services::routines) fn preserve_quiet_until(
    checkpoint: Option<Value>,
    until: Option<DateTime<Utc>>,
    previous: Option<Value>,
) -> Option<Value> {
    if let Some(until) = until {
        let checkpoint = checkpoint.or_else(|| previous.and_then(script_checkpoint));
        return Some(with_quiet_until(checkpoint, until));
    }
    let checkpoint = checkpoint?;
    Some(match quiet_until(previous.as_ref()) {
        Some(until) => with_quiet_until(Some(checkpoint), until),
        None => checkpoint,
    })
}

pub(in crate::services::routines) fn with_quiet_until(
    checkpoint: Option<Value>,
    until: DateTime<Utc>,
) -> Value {
    match checkpoint {
        Some(Value::Object(mut object)) => {
            object.insert("$adk".into(), json!({"quiet_until": until}));
            Value::Object(object)
        }
        // An array with zero or one entries preserves absence and arbitrary JSON values.
        payload => {
            json!({"$adk": {"quiet_until": until, "checkpoint": payload.into_iter().collect::<Vec<_>>()}})
        }
    }
}
