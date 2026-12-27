pub(super) mod checkpoint;

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::domain::decision_options::{self, AskOption};

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionAsk {
    pub title: String,
    pub context: String,
    pub options: Vec<AskOption>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RoutineAction {
    Complete {
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<String>,
        next_due_at: Option<DateTime<Utc>>,
    },
    Skip {
        reason: Option<String>,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<String>,
        next_due_at: Option<DateTime<Utc>>,
    },
    Pause {
        reason: Option<String>,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<String>,
        decision: Option<DecisionAsk>,
        screen: bool,
    },
    Agent {
        prompt: String,
        detection: Option<String>,
        checkpoint: Option<Value>,
        last_result: Option<String>,
        next_due_at: Option<DateTime<Utc>>,
    },
}

impl RoutineAction {
    pub fn validate(value: Value) -> Result<Self> {
        validate_routine_action(value)
    }

    pub(super) fn wake(prompt: String, output: &str) -> Self {
        Self::Agent {
            prompt,
            detection: (!output.trim().is_empty()).then(|| output.to_owned()),
            checkpoint: None,
            last_result: None,
            next_due_at: None,
        }
    }

    pub fn action_name(&self) -> &'static str {
        match self {
            Self::Complete { .. } => "complete",
            Self::Skip { .. } => "skip",
            Self::Pause { .. } => "pause",
            Self::Agent { .. } => "agent",
        }
    }
}

pub fn validate_routine_action(value: Value) -> Result<RoutineAction> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("RoutineAction must be an object"))?;

    if obj.contains_key("kind") && !obj.contains_key("action") {
        bail!("RoutineAction.kind is metadata only; use action to select runtime behavior");
    }

    let action = required_string(obj, "action")?;
    match action.as_str() {
        "complete" => {
            reject_unknown_keys(obj, &["result", "nextDueAt", "next_due_at"])?;
            Ok(RoutineAction::Complete {
                result_json: optional_value(obj, "result"),
                checkpoint: optional_value(obj, "checkpoint").map(without_engine_state),
                last_result: optional_string_alias(obj, "lastResult", "last_result")?,
                next_due_at: optional_datetime_alias(obj, "nextDueAt", "next_due_at")?,
            })
        }
        "skip" => {
            reject_unknown_keys(obj, &["reason", "result", "nextDueAt", "next_due_at"])?;
            Ok(RoutineAction::Skip {
                reason: optional_string(obj, "reason")?,
                result_json: optional_value(obj, "result"),
                checkpoint: optional_value(obj, "checkpoint").map(without_engine_state),
                last_result: optional_string_alias(obj, "lastResult", "last_result")?,
                next_due_at: optional_datetime_alias(obj, "nextDueAt", "next_due_at")?,
            })
        }
        "pause" => {
            reject_unknown_keys(obj, &["reason", "result", "decision", "human_gate"])?;
            let screen = match obj.get("human_gate") {
                None => false,
                Some(gate)
                    if !obj.contains_key("decision")
                        && gate == &serde_json::json!({"type": "screen"}) =>
                {
                    true
                }
                Some(_) => bail!("pause.human_gate must be a screen gate without a decision"),
            };
            Ok(RoutineAction::Pause {
                screen,
                reason: optional_string(obj, "reason")?,
                result_json: optional_value(obj, "result"),
                checkpoint: optional_value(obj, "checkpoint").map(without_engine_state),
                last_result: optional_string_alias(obj, "lastResult", "last_result")?,
                decision: optional_value(obj, "decision")
                    .map(decision_ask)
                    .transpose()?,
            })
        }
        "agent" => {
            reject_unknown_keys(obj, &["prompt", "nextDueAt", "next_due_at"])?;
            let prompt = required_string(obj, "prompt")?;
            if prompt.trim().is_empty() {
                bail!("RoutineAction.agent.prompt must not be empty");
            }
            Ok(RoutineAction::Agent {
                prompt,
                detection: None,
                checkpoint: optional_value(obj, "checkpoint").map(without_engine_state),
                last_result: optional_string_alias(obj, "lastResult", "last_result")?,
                next_due_at: optional_datetime_alias(obj, "nextDueAt", "next_due_at")?,
            })
        }
        other => bail!(
            "unsupported RoutineAction.action '{other}'; expected complete, skip, pause, or agent"
        ),
    }
}

pub(super) fn retired_target(record: &Value) -> bool {
    let private = |v: &Value| {
        !v["dm_user_id"].is_null()
            || !v["dmUserId"].is_null()
            || (!v["is_dm"].is_null() && v["is_dm"] != false)
            || v["delivery_bot"] == "dm"
    };
    let context = &record["owner_input"]["context"];
    [
        record,
        &record["runner"],
        &record["metadata"],
        context,
        &context["metadata"],
    ]
    .into_iter()
    .any(private)
}

fn decision_ask(value: Value) -> Result<DecisionAsk> {
    let ask: DecisionAsk = serde_json::from_value(value)
        .map_err(|e| anyhow!("RoutineAction.pause.decision is invalid: {e}"))?;
    if ask.title.trim().is_empty() {
        bail!("RoutineAction.pause.decision.title must not be empty");
    }
    if ask.expires_at <= Utc::now() {
        bail!("RoutineAction.pause.decision.expiresAt must be in the future");
    }
    decision_options::stored_options(&ask.options, false)
        .map_err(|rule| anyhow!("RoutineAction.pause.decision: {rule}"))?;
    Ok(ask)
}

fn reject_unknown_keys(obj: &Map<String, Value>, specific: &[&str]) -> Result<()> {
    const COMMON: &[&str] = &["action", "kind", "checkpoint", "lastResult", "last_result"];
    for key in obj.keys() {
        if !COMMON.contains(&key.as_str()) && !specific.contains(&key.as_str()) {
            bail!("unsupported RoutineAction field '{key}'");
        }
    }
    Ok(())
}

fn required_string(obj: &Map<String, Value>, key: &str) -> Result<String> {
    match obj.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => bail!("RoutineAction.{key} must be a string"),
        None => bail!("RoutineAction.{key} is required"),
    }
}

pub(super) fn without_engine_state(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.remove("$adk");
    }
    value
}

fn optional_value(obj: &Map<String, Value>, key: &str) -> Option<Value> {
    match obj.get(key) {
        Some(Value::Null) | None => None,
        Some(value) => Some(value.clone()),
    }
}

fn optional_string_alias(
    obj: &Map<String, Value>,
    primary: &str,
    alias: &str,
) -> Result<Option<String>> {
    match optional_string(obj, primary)? {
        Some(value) => Ok(Some(value)),
        None => optional_string(obj, alias),
    }
}

fn optional_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match obj.get(key) {
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(Value::Null) | None => Ok(None),
        Some(_) => bail!("RoutineAction.{key} must be a string"),
    }
}

fn optional_datetime_alias(
    obj: &Map<String, Value>,
    primary: &str,
    alias: &str,
) -> Result<Option<DateTime<Utc>>> {
    match optional_datetime(obj, primary)? {
        Some(value) => Ok(Some(value)),
        None => optional_datetime(obj, alias),
    }
}

fn optional_datetime(obj: &Map<String, Value>, key: &str) -> Result<Option<DateTime<Utc>>> {
    let Some(value) = optional_string(obj, key)? else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(&value)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|e| anyhow!("RoutineAction.{key} must be RFC3339 datetime: {e}"))
}
