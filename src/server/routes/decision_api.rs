use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use super::auth::HumanInputCaller;
use crate::services::decision_gate::{
    self, DecisionRequest, DecisionResult, DecisionValue, Feature, NoAnswerReason, OffReason,
    Question, Scope,
};

#[derive(Deserialize)]
pub(super) struct Body {
    #[serde(flatten)]
    question: Question,
    state: Value,
}

pub(super) async fn decide(
    _caller: HumanInputCaller,
    payload: Result<Json<Body>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    let Ok(Json(body)) = payload else {
        return decision_response(DecisionResult::NoAnswer(NoAnswerReason::InvalidRequest));
    };
    let result = match decision_gate::installed() {
        Some(gate) => {
            gate.decide(&DecisionRequest {
                scope: Scope {
                    feature: Feature::Api,
                    repository: None,
                },
                template_version: "decision_api_v1".into(),
                input_text: match body.state {
                    Value::String(text) => text,
                    state => state.to_string(),
                },
                question: body.question,
            })
            .await
            .result
        }
        None => DecisionResult::Off(OffReason::NotInstalled),
    };
    decision_response(result)
}

fn decision_response(result: DecisionResult) -> (StatusCode, Json<Value>) {
    let (status, body) = match result {
        DecisionResult::Answer {
            choice,
            confidence,
            probabilities,
        } => {
            let answer = match choice {
                DecisionValue::Choice(value) => json!(value),
                DecisionValue::Score(value) => json!(value),
                DecisionValue::Noul { answer, .. } => json!(answer),
            };
            (
                StatusCode::OK,
                json!({ "answer": answer, "confidence": confidence, "probabilities": probabilities }),
            )
        }
        DecisionResult::Off(reason) => (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "decision_disabled", "reason": reason.as_str() }),
        ),
        DecisionResult::NoAnswer(reason) => (
            match reason {
                NoAnswerReason::InvalidRequest => StatusCode::BAD_REQUEST,
                NoAnswerReason::Timeout => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_GATEWAY,
            },
            json!({ "error": "decision_no_answer", "reason": reason.as_str() }),
        ),
    };
    (status, Json(body))
}

#[cfg(test)]
mod tests {
    #[test]
    fn decision_http_contract() {
        super::super::agent_input_tests::run_decision_http_contract();
    }
}
