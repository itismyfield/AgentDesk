use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

pub const ENTITY: &str = "task_dispatch";
pub const ACTION: &str = "capability_route_selected";
pub const ACTOR: &str = "system:dispatch-routing-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub agent_id: Option<String>,
    pub target_instance_id: String,
    pub matched_rule_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eligible_candidates: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferred_labels: Vec<String>,
    pub requirements_checked: bool,
}

pub(crate) async fn record_one(pool: &PgPool, entity_id: &str, evidence: Evidence) {
    if let Err(error) = sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(ENTITY)
    .bind(entity_id)
    .bind(ACTION)
    .bind(ACTOR)
    .bind(sqlx::types::Json(evidence))
    .execute(pool)
    .await
    {
        tracing::warn!(%error, "could not audit intake route");
    }
}

pub fn decision_trace(detail: Value) -> Option<Value> {
    let evidence = serde_json::from_value::<Evidence>(detail).ok()?;
    if evidence.target_instance_id.trim().is_empty()
        || evidence.matched_rule_ids.is_empty()
        || evidence
            .matched_rule_ids
            .iter()
            .any(|rule| rule.trim().is_empty())
    {
        return None;
    }

    let mut inputs = json!({
        "target_instance_id": evidence.target_instance_id,
        "requirements_checked": evidence.requirements_checked,
    });
    if let Some(count) = evidence.eligible_candidates {
        inputs["eligible_candidates"] = json!(count);
    }
    if !evidence.preferred_labels.is_empty() {
        inputs["preferred_labels"] = json!(evidence.preferred_labels);
    }
    Some(json!({
        "policy_name": "intake_routing",
        "hit_policy": "first_match",
        "matched_rule_ids": evidence.matched_rule_ids,
        "inputs": inputs,
    }))
}
