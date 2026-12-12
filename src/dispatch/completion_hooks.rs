use anyhow::{Context, Result};
use serde_json::json;
use sqlx::PgPool;

use super::dispatch_query::query_dispatch_row_pg;
use super::dispatch_status::{
    auto_queue_review_disabled_for_dispatch_pg, card_needs_review_dispatch_pg, dispatch_exists_pg,
    maybe_inject_phase_gate_verdict_pg,
};
use crate::engine::PolicyEngine;
use crate::services::auto_queue::transactions::CompletionEffect;

pub(super) fn fire_dispatch_completed_hooks(
    engine: &PolicyEngine,
    dispatch_id: &str,
    kanban_card_id: Option<&str>,
    result: serde_json::Value,
    needs_review_dispatch: bool,
) -> bool {
    crate::pipeline::ensure_loaded();
    let hooks = crate::pipeline::try_get()
        .and_then(|pipeline| pipeline.event_hooks("on_dispatch_completed").cloned())
        .unwrap_or_else(|| vec!["OnDispatchCompleted".to_string()]);
    let payload = json!({
        "dispatch_id": dispatch_id,
        "kanban_card_id": kanban_card_id,
        "result": result,
    });
    let mut submitted = !hooks.is_empty();
    for hook in hooks {
        submitted &= engine.try_fire_hook_by_name(&hook, payload.clone()).is_ok();
    }
    submitted &= engine.drain_pending_intents().errors == 0;

    crate::kanban::drain_hook_side_effects_with_backends(engine);

    if needs_review_dispatch {
        let cid = kanban_card_id.unwrap_or("unknown");
        tracing::warn!(
            "[dispatch] Card {} in review-like state but no review dispatch — re-firing OnReviewEnter with blocking lock (#220)",
            cid
        );
        submitted &= engine
            .fire_hook_by_name_blocking("OnReviewEnter", json!({ "card_id": cid }))
            .is_ok();
        crate::kanban::drain_hook_side_effects_with_backends(engine);
    }
    submitted
}

async fn replay_dispatch_completed_hooks(
    engine: &PolicyEngine,
    marker_pool: &PgPool,
    key: &str,
    dispatch_id: &str,
) -> Result<CompletionEffect> {
    let pool = engine.pg_pool().context("replay requires Postgres")?;
    let replay = async {
        if !dispatch_exists_pg(pool, dispatch_id).await? {
            return Ok::<_, anyhow::Error>(None);
        }
        let dispatch = query_dispatch_row_pg(pool, dispatch_id).await?;
        if dispatch.get("status").and_then(|value| value.as_str()) != Some("completed") {
            return Ok(None);
        }
        let dispatch_type = dispatch
            .get("dispatch_type")
            .and_then(|value| value.as_str());
        // Same review_mode=disabled skip as the live path; the fallback already synced the entry.
        if matches!(dispatch_type, Some("implementation" | "rework"))
            && auto_queue_review_disabled_for_dispatch_pg(pool, dispatch_id).await?
        {
            return Ok(None);
        }
        let kanban_card_id = dispatch
            .get("kanban_card_id")
            .and_then(|value| value.as_str())
            .map(str::to_string);
        let needs_review_dispatch = match kanban_card_id.as_deref() {
            Some(card_id) => card_needs_review_dispatch_pg(pool, card_id).await?,
            None => false,
        };
        let result = dispatch.get("result").cloned().unwrap_or_default();
        let result = maybe_inject_phase_gate_verdict_pg(pool, dispatch_id, &result)
            .await
            .unwrap_or(result);
        let owner = match dispatch_type {
            _ if dispatch["context"]["phase_gate"].is_object() => Some("auto-queue"),
            Some("phase-gate") => Some("auto-queue"),
            Some("review" | "review-decision") => Some("review-automation"),
            Some("consultation" | "implementation" | "rework") => Some("kanban-rules"),
            _ => None,
        };
        Ok(Some((kanban_card_id, result, needs_review_dispatch, owner)))
    }
    .await?;

    let mut tx = marker_pool.begin().await?;
    let claim = sqlx::query("DELETE FROM kv_meta WHERE key = $1 AND value = $2")
        .bind(key)
        .bind(dispatch_id)
        .execute(&mut *tx)
        .await?;
    if claim.rows_affected() == 0 {
        tx.rollback().await?;
        return Ok(CompletionEffect::NotClaimed);
    }
    let Some((card_id, result, needs_review, owner)) = replay else {
        tx.commit().await?;
        return Ok(CompletionEffect::Obsolete);
    };
    let policies = engine.list_policies();
    let loaded = |name: Option<&str>, hook: &str| {
        policies.iter().any(|policy| {
            name.is_none_or(|name| policy.name == name) && policy.hooks.iter().any(|h| h == hook)
        })
    };
    if !loaded(owner, "onDispatchCompleted")
        || (needs_review && !loaded(Some("review-automation"), "onReviewEnter"))
        || !fire_dispatch_completed_hooks(
            engine,
            dispatch_id,
            card_id.as_deref(),
            result,
            needs_review,
        )
    {
        tx.rollback().await?;
        return Ok(CompletionEffect::CompatibilityPending);
    }
    if owner == Some("auto-queue")
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                SELECT 1 FROM auto_queue_phase_gates g
                WHERE g.dispatch_id = $1 AND g.status = 'pending' AND NOT EXISTS (
                    SELECT 1 FROM auto_queue_phase_gates sibling
                    JOIN task_dispatches d ON d.id = sibling.dispatch_id
                    WHERE sibling.run_id = g.run_id AND sibling.phase = g.phase
                      AND d.status IN ('pending','dispatched')))",
        )
        .bind(dispatch_id)
        .fetch_one(&mut *tx)
        .await?
    {
        tx.rollback().await?;
        return Ok(CompletionEffect::CompatibilityPending);
    }
    tx.commit().await?;
    Ok(CompletionEffect::CompatibilitySubmitted)
}

/// Drains `reconcile_dispatch:*` markers; claiming each by DELETE keeps nodes from double-firing.
pub async fn replay_marked_dispatch_completions_pg(engine: &PolicyEngine, pool: &PgPool) {
    let markers = match sqlx::query_as::<_, (String, String)>(
        "SELECT key, value FROM kv_meta WHERE key = 'reconcile_dispatch:' || value",
    )
    .fetch_all(pool)
    .await
    {
        Ok(markers) => markers,
        Err(error) => {
            tracing::warn!("[dispatch] load reconcile_dispatch markers failed: {error}");
            return;
        }
    };
    for (key, dispatch_id) in markers {
        match replay_dispatch_completed_hooks(engine, pool, &key, &dispatch_id).await {
            Ok(CompletionEffect::CompatibilityPending) => {
                tracing::warn!("[dispatch] compatibility replay still pending for {dispatch_id}")
            }
            Ok(CompletionEffect::CompatibilitySubmitted) => {
                tracing::info!("[dispatch] submitted compatibility hooks for {dispatch_id}")
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    "[dispatch] replay completion hooks for {dispatch_id} failed: {error}"
                )
            }
        }
    }
}
