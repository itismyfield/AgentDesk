use super::*;
use crate::services::decision_gate::{
    self, DecisionRequest, DecisionResult, DecisionValue, Feature, OffReason, Question, Scope,
};
use crate::services::routines::{
    action::checkpoint, check_window, loader::LoadedRoutineScript, trigger,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;

const MAX_CHECK_FAILURES: u64 = 3;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConditionalPolicy {
    gate: Option<Gate>,
    #[serde(default)]
    once: bool,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gate {
    question: String,
}

pub(super) struct CheckInput {
    pub trigger: Value,
    pub hash: Option<String>,
    pub quiet_until: Option<DateTime<Utc>>,
}

impl ConditionalPolicy {
    pub fn read(script: Option<&LoadedRoutineScript>) -> Result<Self, RoutineAction> {
        let Some(metadata) = script
            .map(|script| &script.metadata)
            .filter(|v| v.is_object())
        else {
            return Ok(Self::default());
        };
        let policy: Self = serde_json::from_value(metadata.clone())
            .map_err(|_| skip("conditional_metadata_invalid", json!({})))?;
        if policy
            .gate
            .as_ref()
            .is_some_and(|gate| gate.question.trim().is_empty())
        {
            return Err(skip("conditional_metadata_invalid", json!({})));
        }
        if policy
            .expires_at
            .is_some_and(|end| check_window::now() >= end)
        {
            return Err(skip("expired", json!({})));
        }
        Ok(policy)
    }

    pub async fn authorize(
        &self,
        store: &RoutineStore,
        run: &ClaimedRoutineRun,
        trigger: Option<&Value>,
        hash: Option<&str>,
    ) -> Result<Option<RoutineAction>> {
        if trigger.is_some_and(|t| t["stdoutTruncated"] == true) {
            return Ok(Some(skip("detection_truncated", json!({}))));
        }
        if let Some(hash) = hash
            && run
                .checkpoint
                .as_ref()
                .and_then(|v| v.pointer("/$adk/detection_hashes"))
                .and_then(Value::as_array)
                .is_some_and(|hashes| hashes.iter().any(|v| v == hash))
        {
            return Ok(Some(skip("duplicate_detection", json!({}))));
        }

        let gate = if let Some(gate) = &self.gate {
            let decision = gate.decide(trigger).await;
            match decision["answer"].as_bool() {
                Some(true) => Some(decision),
                Some(false) => return Ok(Some(skip("gate_no", json!({"gate": decision})))),
                None => return Ok(Some(skip("gate_unavailable", json!({"gate": decision})))),
            }
        } else {
            None
        };
        if hash.is_none() && !self.once && self.expires_at.is_none() && gate.is_none() {
            return Ok(None);
        }
        let reason = store
            .record_conditional(run, None, hash, self.once, self.expires_at, gate)
            .await?;
        Ok(reason.map(|reason| skip(reason, json!({}))))
    }
}

impl Gate {
    async fn decide(&self, trigger: Option<&Value>) -> Value {
        let Some(service) = decision_gate::installed() else {
            return json!({"error": OffReason::NotInstalled.as_str()});
        };
        let request = DecisionRequest {
            scope: Scope {
                feature: Feature::Api,
            },
            template_version: "routine-condition-v1".into(),
            input_text: trigger
                .map(|t| {
                    t["stdout"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| {
                            t.get("body")
                                .or_else(|| t.get("text"))
                                .map(Value::to_string)
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default(),
            question: Question::Noul {
                instructions: self.question.clone(),
                true_description: None,
                false_description: None,
            },
        };
        match service.decide(&request).await.result {
            DecisionResult::Answer {
                choice: DecisionValue::Noul { answer, .. },
                confidence,
                probabilities,
            } => {
                json!({"answer": answer, "confidence": confidence, "probabilities": probabilities})
            }
            DecisionResult::Off(reason) => json!({"error": reason.as_str()}),
            DecisionResult::NoAnswer(reason) => json!({"error": reason.as_str()}),
            DecisionResult::Answer { .. } => json!({"error": "invalid_response"}),
        }
    }
}

pub(super) async fn check(
    store: &RoutineStore,
    run: &ClaimedRoutineRun,
    script: LoadedRoutineScript,
) -> Result<Result<CheckInput, RoutineAction>> {
    let clock_override = check_window::clock_override();
    let previous = run.checkpoint.as_ref();
    let previous_quiet_until = checkpoint::quiet_until(previous);
    let failures = previous
        .and_then(|v| v.pointer("/$adk/check_failures"))
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let result = tokio::task::spawn_blocking(move || {
        let quiet_until = check_window::allow_check(
            &script.metadata["check"],
            clock_override.unwrap_or_else(Utc::now),
            previous_quiet_until,
        )
        .map_err(|reason| skip(reason, json!({})))?;
        if failures >= MAX_CHECK_FAILURES {
            return Err(skip(
                "check_failure_cap",
                json!({"checkFailures": failures}),
            ));
        }
        let (trigger, hash) = trigger::run_check(&script);
        Ok(CheckInput {
            trigger,
            hash,
            quiet_until,
        })
    })
    .await?;
    let input = match result {
        Ok(input) => input,
        Err(skip) => return Ok(Err(skip)),
    };
    if input.trigger["status"] != "exited"
        || !matches!(input.trigger["exitCode"].as_i64(), Some(0 | 2))
    {
        let failures = failures + 1;
        store
            .record_conditional(run, Some(failures), None, false, None, None)
            .await?;
        return Ok(Err(skip(
            "check_failed",
            json!({"check": input.trigger, "checkFailures": failures}),
        )));
    }
    if failures > 0 {
        store
            .record_conditional(run, Some(0), None, false, None, None)
            .await?;
    }
    Ok(Ok(input))
}

fn skip(reason: &str, mut result: Value) -> RoutineAction {
    result["reason"] = json!(reason);
    RoutineAction::Skip {
        reason: Some(reason.into()),
        result_json: Some(result),
        checkpoint: None,
        last_result: None,
        next_due_at: None,
    }
}
