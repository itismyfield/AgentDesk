use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;

use super::{
    TaskDispatchClaim, TaskDispatchClaimOutcome, TaskDispatchClaimRequest, TaskDispatchClaimSkip,
};
use crate::config::{ClusterConfig, ClusterSemaphoreConfig};
use crate::db::cluster::task_semaphores;
use crate::services::cluster::{capability_routing, node_registry};
use crate::utils::input_validation::normalize_required;

const DEFAULT_TASK_DISPATCH_CLAIM_TTL_SECS: i64 = 10 * 60;
const DEFAULT_TASK_DISPATCH_CLAIM_LIMIT: i64 = 10;

pub(super) async fn claim_task_dispatches_with_cluster_config(
    pool: &PgPool,
    request: &TaskDispatchClaimRequest,
    cluster_config: &ClusterConfig,
) -> Result<TaskDispatchClaimOutcome, String> {
    let claim_owner = normalize_required("claim_owner", &request.claim_owner)?;
    let ttl_secs = request
        .ttl_secs
        .unwrap_or(DEFAULT_TASK_DISPATCH_CLAIM_TTL_SECS)
        .clamp(1, 24 * 60 * 60);
    let limit = request
        .limit
        .unwrap_or(DEFAULT_TASK_DISPATCH_CLAIM_LIMIT)
        .clamp(1, 50);
    let to_agent_id = clean_optional(request.to_agent_id.as_deref());
    let dispatch_type = clean_optional(request.dispatch_type.as_deref());
    let lease_ttl_secs = request.lease_ttl_secs.unwrap_or(60);
    let worker_nodes = node_registry::list_worker_nodes(pool, lease_ttl_secs).await?;
    let semaphore_configs = &cluster_config.semaphores;

    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("claim task dispatches begin tx: {error}"))?;
    task_semaphores::reclaim_expired_dispatch_semaphores_on_pg_tx(&mut tx)
        .await
        .map_err(|error| format!("reclaim expired task dispatch semaphores: {error}"))?;
    let rows = sqlx::query(
        r#"
        SELECT id, kanban_card_id, to_agent_id, dispatch_type, title, required_capabilities
          FROM task_dispatches
         WHERE (
                status = 'pending'
             OR (
                    status = 'dispatched'
                AND claim_expires_at <= NOW()
                )
             OR (
                    status = 'dispatched'
                AND claim_expires_at IS NULL
                AND NOT EXISTS (
                    SELECT 1
                      FROM dispatch_semaphore_holdings active_holdings
                     WHERE active_holdings.dispatch_id = task_dispatches.id
                       AND active_holdings.expires_at > NOW()
                )
                )
           )
           AND ($1::TEXT IS NULL OR to_agent_id = $1)
           AND ($2::TEXT IS NULL OR dispatch_type = $2)
           AND NOT replay_disposition_blocks_rerun(replay_disposition)
         ORDER BY created_at ASC, id ASC
         FOR UPDATE SKIP LOCKED
         LIMIT $3
        "#,
    )
    .bind(to_agent_id)
    .bind(dispatch_type)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| format!("select task dispatch claims: {error}"))?;

    let mut claimed = Vec::new();
    let mut skipped = Vec::new();

    for row in rows {
        let id: String = row.get("id");
        let required_capabilities = row
            .try_get::<Option<Value>, _>("required_capabilities")
            .ok()
            .flatten();

        if !required_capabilities_empty(required_capabilities.as_ref()) {
            let required = required_capabilities.as_ref().expect("checked above"); // agentdesk-audit: allow-unwrap — required_capabilities_empty rejects None
            let candidates = semaphore_aware_route_candidates_on_pg_tx(
                &mut tx,
                &worker_nodes,
                required,
                semaphore_configs,
            )
            .await?;
            let selected_candidate = candidates
                .iter()
                .find(|candidate| candidate.decision.eligible);
            let selected =
                selected_candidate.and_then(|candidate| candidate.decision.instance_id.as_deref());
            let owner_node = worker_nodes.iter().find(|node| {
                node.get("instance_id").and_then(|value| value.as_str())
                    == Some(claim_owner.as_str())
            });
            let mut owner_decision = candidates
                .iter()
                .find(|candidate| candidate.decision.instance_id.as_deref() == Some(&claim_owner))
                .map(|candidate| candidate.decision.clone())
                .or_else(|| {
                    owner_node
                        .map(|node| capability_routing::explain_capability_match(node, required))
                })
                .unwrap_or_else(|| capability_routing::CapabilityRouteDecision {
                    instance_id: Some(claim_owner.clone()),
                    eligible: false,
                    reasons: Vec::new(),
                });
            merge_worker_registry_reasons(&mut owner_decision, owner_node, lease_ttl_secs);
            if selected != Some(claim_owner.as_str()) {
                merge_route_selection_reason(&mut owner_decision, selected);
                let diagnostics = json!({
                    "claim_owner": claim_owner,
                    "decision": owner_decision,
                    "selected": selected_candidate,
                    "candidates": candidates,
                    "required_capabilities": required_capabilities,
                    "checked_at": Utc::now(),
                });
                sqlx::query(
                    "UPDATE task_dispatches
                        SET routing_diagnostics = $2,
                            updated_at = NOW()
                      WHERE id = $1",
                )
                .bind(&id)
                .bind(&diagnostics)
                .execute(&mut *tx)
                .await
                .map_err(|error| format!("record task dispatch routing diagnostics: {error}"))?;
                skipped.push(TaskDispatchClaimSkip {
                    id,
                    reasons: owner_decision.reasons,
                    required_capabilities,
                });
                continue;
            }

            let acquire = task_semaphores::try_acquire_dispatch_semaphores_on_pg_tx(
                &mut tx,
                &id,
                &claim_owner,
                ttl_secs,
                required_capabilities.as_ref(),
                semaphore_configs,
            )
            .await
            .map_err(|error| format!("acquire task dispatch semaphores for {id}: {error}"))?;
            if !acquire.acquired {
                owner_decision.eligible = false;
                owner_decision.reasons.extend(acquire.reasons.clone());
                let diagnostics = json!({
                    "claim_owner": claim_owner,
                    "decision": owner_decision,
                    "selected": selected_candidate,
                    "candidates": candidates,
                    "required_capabilities": required_capabilities,
                    "semaphore_acquire_reasons": acquire.reasons,
                    "checked_at": Utc::now(),
                });
                sqlx::query(
                    "UPDATE task_dispatches
                        SET routing_diagnostics = $2,
                            updated_at = NOW()
                      WHERE id = $1",
                )
                .bind(&id)
                .bind(&diagnostics)
                .execute(&mut *tx)
                .await
                .map_err(|error| format!("record task dispatch semaphore diagnostics: {error}"))?;
                skipped.push(TaskDispatchClaimSkip {
                    id,
                    reasons: owner_decision.reasons,
                    required_capabilities,
                });
                continue;
            }
        }

        let updated = sqlx::query(
            r#"
            UPDATE task_dispatches
               SET status = 'dispatched',
                   claimed_at = NOW(),
                   claim_owner = $2,
                   claim_expires_at = NOW() + ($3::BIGINT * INTERVAL '1 second'),
                   updated_at = NOW(),
                   last_stuck_alert_at = NULL
             WHERE id = $1
             RETURNING id, kanban_card_id, to_agent_id, dispatch_type, title,
                       claim_owner, claim_expires_at, required_capabilities
            "#,
        )
        .bind(&id)
        .bind(&claim_owner)
        .bind(ttl_secs)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| format!("claim task dispatch {id}: {error}"))?;
        claimed.push(claim_from_row(updated));
    }

    tx.commit()
        .await
        .map_err(|error| format!("claim task dispatches commit: {error}"))?;
    Ok(TaskDispatchClaimOutcome { claimed, skipped })
}

async fn semaphore_aware_route_candidates_on_pg_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    worker_nodes: &[Value],
    required_capabilities: &Value,
    semaphore_configs: &BTreeMap<String, ClusterSemaphoreConfig>,
) -> Result<Vec<capability_routing::CapabilityRouteCandidate>, String> {
    let mut candidates =
        capability_routing::select_capability_route(worker_nodes, required_capabilities);
    if task_semaphores::required_semaphore_names(Some(required_capabilities)).is_empty() {
        return Ok(candidates);
    }

    for candidate in &mut candidates {
        let Some(instance_id) = candidate.decision.instance_id.as_deref() else {
            candidate.decision.eligible = false;
            candidate
                .decision
                .reasons
                .push("candidate is missing instance_id".to_string());
            continue;
        };
        let reasons = task_semaphores::semaphore_unavailable_reasons_on_pg_tx(
            tx,
            Some(required_capabilities),
            semaphore_configs,
            instance_id,
        )
        .await
        .map_err(|error| format!("check dispatch semaphore availability: {error}"))?;
        if !reasons.is_empty() {
            candidate.decision.eligible = false;
            candidate.decision.reasons.extend(reasons);
        }
    }

    Ok(candidates)
}

/// Folds the worker-registry facts that capability matching cannot see into
/// the claim owner's skip reasons.
///
/// `explain_capability_match` answers exactly one question — do this node's
/// advertised labels/providers/MCP endpoints cover the requirement — and never
/// reads the node's computed `status`. So the fallback that consults it for an
/// owner absent from `select_capability_route`'s (online-only) candidate list
/// returned `eligible: true, reasons: []` for an owner that had stopped
/// heart-beating, and the operator was left with only
/// `claim owner is not preferred route owner; selected unknown` while the real
/// cause was an offline node (#5403).
///
/// Diagnostics only. The claim verdict is decided by `selected ==
/// claim_owner`, and neither an offline nor an unregistered owner can ever be
/// `selected`, because `select_capability_route` keeps `status = 'online'`
/// nodes only — so nothing here can flip a claim into or out of existence.
fn merge_worker_registry_reasons(
    decision: &mut capability_routing::CapabilityRouteDecision,
    owner_node: Option<&Value>,
    lease_ttl_secs: u64,
) {
    let Some(node) = owner_node else {
        decision.eligible = false;
        decision
            .reasons
            .push("claim owner is not registered in worker_nodes".to_string());
        return;
    };
    let status = node
        .get("status")
        .and_then(|value| value.as_str())
        .unwrap_or("unknown");
    if status == "online" {
        return;
    }
    decision.eligible = false;
    decision.reasons.push(format!(
        "claim owner worker node is not online (status '{status}'; {lease_ttl_secs}s heartbeat lease)"
    ));
}

/// Explains the route selection behind a skip.
///
/// `None` means no online node cleared the capability and semaphore checks at
/// all — the cluster-wide reason, which before #5403 was written only on the
/// unregistered-owner path and was therefore unreachable whenever the owner
/// was a registered node. It is appended even when the owner already carries
/// its own reasons: "you are offline" and "so is everyone else" are different
/// facts and the operator needs both.
fn merge_route_selection_reason(
    decision: &mut capability_routing::CapabilityRouteDecision,
    selected: Option<&str>,
) {
    match selected {
        Some(instance_id) => {
            if decision.eligible && decision.reasons.is_empty() {
                decision.reasons.push(format!(
                    "claim owner is not preferred route owner; selected {instance_id}"
                ));
            }
        }
        None => decision.reasons.push(
            "no online worker node satisfies required capabilities or semaphore constraints"
                .to_string(),
        ),
    }
}

fn required_capabilities_empty(required: Option<&Value>) -> bool {
    match required {
        None | Some(Value::Null) => true,
        Some(Value::Object(map)) => map.is_empty(),
        _ => false,
    }
}

fn claim_from_row(row: sqlx::postgres::PgRow) -> TaskDispatchClaim {
    TaskDispatchClaim {
        id: row.get("id"),
        kanban_card_id: row.get("kanban_card_id"),
        to_agent_id: row.get("to_agent_id"),
        dispatch_type: row.get("dispatch_type"),
        title: row.get("title"),
        claim_owner: row.get("claim_owner"),
        claim_expires_at: row.get("claim_expires_at"),
        required_capabilities: row.get("required_capabilities"),
    }
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}
