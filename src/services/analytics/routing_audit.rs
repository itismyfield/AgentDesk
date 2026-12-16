use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, QueryBuilder};

pub const ENTITY: &str = "task_dispatch";
pub const ACTION: &str = "capability_route_selected";
pub const ACTOR: &str = "system:dispatch-routing-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub agent_id: Option<String>,
    pub eligible_candidates: usize,
}

pub(crate) async fn record(pool: &PgPool, selections: Vec<(String, Evidence)>) {
    if selections.is_empty() {
        return;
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
    if let Err(error) = insert.build().execute(pool).await {
        tracing::warn!(%error, "could not audit committed dispatch routes");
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
