use super::*;
use crate::services::decision_gate::{
    self, DecisionRequest, DecisionResult, DecisionValue, Feature, OffReason, Question, Scope,
};
use crate::services::routines::{
    action::checkpoint, check_window, loader::LoadedRoutineScript, trigger,
};
use check_window::now;
use chrono::{DateTime, Utc};
use serde::Deserialize;

const MAX_CHECK_FAILURES: u64 = 3;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ConditionalPolicy {
    gate: Option<Gate>,
    once: bool,
    expires_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub trigger: Option<Value>,
    #[serde(skip)]
    hash: Option<String>,
    #[serde(skip)]
    pub quiet_until: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gate {
    question: String,
}

impl ConditionalPolicy {
    pub async fn prepare(
        store: &RoutineStore,
        run: &ClaimedRoutineRun,
        script: Option<&LoadedRoutineScript>,
        hook: Option<Value>,
    ) -> Result<Result<Self, RoutineAction>> {
        let invalid = || Ok(Err(skip("conditional_metadata_invalid", json!({}))));
        let meta = script.map(|s| &s.metadata).filter(|m| m.is_object());
        let mut policy = match meta.map(Self::deserialize).transpose() {
            Ok(value) => value.unwrap_or_default(),
            Err(_) => return invalid(),
        };
        if policy
            .gate
            .as_ref()
            .is_some_and(|g| g.question.trim().is_empty())
        {
            return invalid();
        }
        if policy.expires_at.is_some_and(|end| now() >= end) {
            return Ok(Err(skip("expired", json!({}))));
        }
        policy.trigger = hook;
        let Some(script) =
            script.filter(|s| policy.trigger.is_none() && s.metadata.get("check").is_some())
        else {
            return Ok(Ok(policy));
        };
        let script = script.clone();
        let previous_quiet_until = checkpoint::quiet_until(run.checkpoint.as_ref());
        let checkpoint = run.checkpoint.as_ref().unwrap_or(&Value::Null);
        let failures = checkpoint["$adk"]["check_failures"]
            .as_u64()
            .unwrap_or_default();
        let clock = check_window::clock_override();
        let result = tokio::task::spawn_blocking(move || {
            let end = check_window::allow_check(
                &script.metadata["check"],
                clock.unwrap_or_else(Utc::now),
                previous_quiet_until,
            )
            .map_err(|reason| skip(reason, json!({})))?;
            if failures >= MAX_CHECK_FAILURES {
                let detail = json!({"checkFailures": failures});
                return Err(skip("check_failure_cap", detail));
            }
            Ok((trigger::run_check(&script), end))
        })
        .await?;
        let ((trigger, hash), end) = match result {
            Ok(input) => input,
            Err(action) => return Ok(Err(action)),
        };
        policy.quiet_until = end;
        let failed =
            trigger["status"] != "exited" || !matches!(trigger["exitCode"].as_i64(), Some(0 | 2));
        let count = if failed { failures + 1 } else { 0 };
        if count != failures {
            store
                .settle_conditional(&run.run_id, None, Some(count))
                .await?;
        }
        if failed {
            let detail = json!({"check": trigger, "checkFailures": count});
            return Ok(Err(skip("check_failed", detail)));
        }
        policy.trigger = Some(trigger);
        policy.hash = hash;
        Ok(Ok(policy))
    }

    pub async fn authorize(
        &self,
        store: &RoutineStore,
        run: &ClaimedRoutineRun,
    ) -> Result<Option<RoutineAction>> {
        let trigger = self.trigger.as_ref().unwrap_or(&Value::Null);
        let hash = self.hash.as_deref();
        if trigger["stdoutTruncated"] == true {
            return Ok(Some(skip("detection_truncated", json!({}))));
        }
        let state = &run.checkpoint.as_ref().unwrap_or(&Value::Null)["$adk"];
        if state["once_completed"] == true {
            return Ok(Some(skip("once_completed", json!({}))));
        }
        if let (Some(hash), Some(hashes)) = (hash, state["detection_hashes"].as_array())
            && hashes.iter().any(|v| v == hash)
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
        if self.expires_at.is_some_and(|end| now() >= end) {
            return Ok(Some(skip("expired", json!({}))));
        }
        let policy = json!({"retry_after_start": false, "conditional_expires_at": self.expires_at,
            "conditional_hash": hash, "conditional_once": self.once, "gate": gate});
        Ok((!store.reserve_conditional(&run.run_id, policy).await?)
            .then(|| skip("claim_unavailable", json!({}))))
    }
}

impl Gate {
    async fn decide(&self, trigger: &Value) -> Value {
        let Some(service) = decision_gate::installed() else {
            return json!({"error": OffReason::NotInstalled.as_str()});
        };
        let body = trigger.get("body").or_else(|| trigger.get("text"));
        let input_text = trigger["stdout"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| body.map(Value::to_string))
            .unwrap_or_default();
        let request = DecisionRequest {
            scope: Scope {
                feature: Feature::Api,
            },
            template_version: "routine-condition-v1".into(),
            input_text,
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
