use std::collections::BTreeMap;
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use crate::db::decisions::requests::fill_recommendation;
use crate::domain::decision_options::AskOption;
use crate::services::decision_gate::{
    DecisionRequest, DecisionResult, Feature, NoAnswerReason, OffReason, Question, Scope, installed,
};

const FIRST_POST_GRACE: Duration = Duration::from_millis(250);
const RETRY_PAUSE: Duration = Duration::from_millis(100);

pub(super) async fn fill(
    pool: &PgPool,
    id: Uuid,
    (title, context): (&str, &str),
    options: &[AskOption],
) {
    if options.iter().any(|o| o.recommendation_percent.is_some()) {
        return;
    }
    let Some(gate) = installed() else {
        tracing::warn!(%id, reason = OffReason::NotInstalled.as_str(), "decision recommendation unavailable");
        return;
    };
    let options = options
        .iter()
        .enumerate()
        .map(|(i, o)| (format!("o{}", i + 1), format!("{}: {}", o.label, o.detail)))
        .collect();
    let request = DecisionRequest {
        scope: Scope {
            feature: Feature::Api,
        },
        template_version: "decision-forum-v1".into(),
        input_text: format!("{title}\n\n{context}"),
        question: Question::Choice {
            instructions: "사용자에게 추천할 선택지는 무엇인가?".into(),
            options,
        },
    };
    let pool = pool.clone();
    let scoring = tokio::spawn(async move {
        for attempt in 1..=2 {
            use NoAnswerReason::{
                InvalidResponse, MissingAnswer, ProviderError, RateLimited, Timeout, Transport,
            };
            let (reason, transient) = match gate.decide(&request).await.result {
                DecisionResult::Answer { probabilities, .. } => {
                    match fill_recommendation(&pool, id, &percentages(&probabilities)).await {
                        Ok(()) => super::runtime::wake(),
                        Err(error) => {
                            let sqlstate = error.as_database_error().and_then(|db| db.code());
                            tracing::warn!(%id, reason = "storage_error", sqlstate = sqlstate.as_deref(), "decision recommendation was not stored");
                        }
                    }
                    return;
                }
                DecisionResult::Off(reason) => {
                    (reason.as_str(), reason == OffReason::PolicyUnavailable)
                }
                DecisionResult::NoAnswer(reason) => (
                    reason.as_str(),
                    matches!(
                        reason,
                        Timeout
                            | Transport
                            | RateLimited
                            | ProviderError
                            | InvalidResponse
                            | MissingAnswer
                    ),
                ),
            };
            let retry = transient && attempt == 1;
            tracing::warn!(%id, reason, attempt, retry, "decision recommendation unavailable");
            if !retry {
                return;
            }
            tokio::time::sleep(RETRY_PAUSE).await;
        }
    });
    if let Ok(Err(error)) = tokio::time::timeout(FIRST_POST_GRACE, scoring).await {
        tracing::warn!(%id, cancelled = error.is_cancelled(), panicked = error.is_panic(), "decision recommendation task failed");
    }
}

pub(super) fn percentages(probabilities: &BTreeMap<String, f64>) -> Vec<i16> {
    let total: f64 = probabilities.values().sum();
    let shares: Vec<_> = probabilities.values().map(|p| p * 100.0 / total).collect();
    let mut values: Vec<i16> = shares.iter().map(|&share| share.floor() as i16).collect();
    let mut order: Vec<_> = (0..shares.len()).collect();
    order.sort_by(|&a, &b| shares[b].fract().total_cmp(&shares[a].fract()));
    let remaining = 100 - values.iter().sum::<i16>();
    for index in order.into_iter().take(remaining as usize) {
        values[index] += 1;
    }
    values
}
