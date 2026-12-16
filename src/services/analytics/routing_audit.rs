use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Acquire, Postgres, QueryBuilder, Transaction};

pub const ENTITY: &str = "task_dispatch";
pub const ACTION: &str = "capability_route_selected";
pub const ACTOR: &str = "system:dispatch-routing-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub agent_id: Option<String>,
    pub eligible_candidates: usize,
}

pub(crate) async fn record(
    tx: &mut Transaction<'_, Postgres>,
    selections: Vec<(String, Evidence)>,
) -> Result<(), sqlx::Error> {
    if selections.is_empty() {
        return Ok(());
    }
    let mut insert = QueryBuilder::<Postgres>::new(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail) ",
    );
    insert.push_values(selections, |mut row, (dispatch_id, evidence)| {
        row.push_bind(ENTITY)
            .push_bind(dispatch_id)
            .push_bind(ACTION)
            .push_bind(ACTOR)
            .push_bind(sqlx::types::Json(evidence));
    });
    let mut savepoint = tx.begin().await?;
    match insert.build().execute(&mut *savepoint).await {
        Ok(_) => savepoint.commit().await,
        Err(error) => {
            tracing::warn!(%error, "could not audit dispatch routes");
            savepoint.rollback().await
        }
    }
}

pub fn decision_trace(detail: Value) -> Option<Value> {
    let evidence = serde_json::from_value::<Evidence>(detail).ok()?;
    (evidence.eligible_candidates > 0).then(|| json!({
        "policy_name": "capability_routing",
        "hit_policy": "first_eligible",
        "matched_rule_ids": ["eligible_candidate", "preferred_eligible_candidate", "semaphore_acquire_passed"],
        "inputs": {"eligible_candidates": evidence.eligible_candidates}
    }))
}
