use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use crate::db::decisions::requests::{NewRequest, fill_recommendation};
use crate::services::decision_gate::{
    DecisionGate, DecisionRequest, DecisionResult, Feature, NoAnswerReason, OffReason, Question, Scope,
};

const FIRST_POST_GRACE: Duration = Duration::from_millis(250);
const RETRY_PAUSE: Duration = Duration::from_millis(100);

pub(super) async fn fill(
    pool: &PgPool,
    id: Uuid,
    new: &NewRequest<'_>,
    gate: Option<&Arc<DecisionGate>>,
) {
    if new.options.iter().any(|o| o.recommendation_percent.is_some()) {
        return;
    }
    let Some(gate) = gate.cloned() else {
        tracing::warn!(%id, reason = OffReason::NotInstalled.as_str(), "decision recommendation unavailable");
        return;
    };
    let options = new.options.iter().enumerate().map(|(i, o)| {
        (format!("o{}", i + 1), format!("{}: {}", o.label, o.detail))
    }).collect();
    let request = DecisionRequest {
        scope: Scope { feature: Feature::Api },
        template_version: "decision-forum-v1".into(),
        input_text: format!("{}\n\n{}", new.title, new.context),
        question: Question::Choice {
            instructions: "사용자에게 추천할 선택지는 무엇인가?".into(),
            options,
        },
    };
    let pool = pool.clone();
    let scoring = tokio::spawn(async move {
        for attempt in 1..=2 {
            use NoAnswerReason::{InvalidResponse, MissingAnswer, ProviderError, RateLimited, Timeout, Transport};
            let (reason, transient) = match gate.decide(&request).await.result {
                DecisionResult::Answer { probabilities, .. } => {
                    match fill_recommendation(&pool, id, &percentages(&probabilities)).await {
                        Ok(()) => super::runtime::wake(),
                        Err(error) => tracing::warn!(%id, %error, "decision recommendation was not stored"),
                    }
                    return;
                }
                DecisionResult::Off(reason) => (reason.as_str(), reason == OffReason::PolicyUnavailable),
                DecisionResult::NoAnswer(reason) => (
                    reason.as_str(),
                    matches!(reason, Timeout | Transport | RateLimited | ProviderError | InvalidResponse | MissingAnswer),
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
        tracing::warn!(%id, %error, "decision recommendation task failed");
    }
}

pub(super) fn percentages(probabilities: &BTreeMap<String, f64>) -> Vec<i16> {
    let total: f64 = probabilities.values().sum();
    let shares: Vec<_> = (1..=probabilities.len())
        .map(|i| probabilities[&format!("o{i}")] * 100.0 / total)
        .collect();
    let mut values: Vec<i16> = shares.iter().map(|&share| share.floor() as i16).collect();
    let mut order: Vec<_> = (0..shares.len()).collect();
    order.sort_by(|&a, &b| shares[b].fract().total_cmp(&shares[a].fract()));
    let remaining = 100 - values.iter().sum::<i16>();
    for index in order.into_iter().take(remaining as usize) {
        values[index] += 1;
    }
    values
}
