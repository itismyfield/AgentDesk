use anyhow::{Context, Result};
use serde_json::json;
use sqlx::{PgPool, Row};

use super::dispatch_status::{
    auto_queue_review_disabled_for_dispatch_pg, card_needs_review_dispatch_pg,
    maybe_inject_phase_gate_verdict_pg,
};
use crate::domain::dispatch_summary::parse_dispatch_json_text;
use crate::engine::{
    PolicyEngine,
    hooks::{Hook, HookExecution},
};
use crate::services::auto_queue::transactions::{CompletionEffect, claim_completion_marker};

pub(super) fn fire_dispatch_completed_hooks(
    engine: &PolicyEngine,
    dispatch_id: &str,
    kanban_card_id: Option<&str>,
    result: serde_json::Value,
    needs_review_dispatch: bool,
) {
    let _ = submit_completion_hooks(
        engine,
        dispatch_id,
        kanban_card_id,
        result,
        needs_review_dispatch,
        None,
        None,
    );
}

fn submit_completion_hooks(
    engine: &PolicyEngine,
    dispatch_id: &str,
    kanban_card_id: Option<&str>,
    result: serde_json::Value,
    needs_review_dispatch: bool,
    owner: Option<&'static str>,
    review_policy: Option<&'static str>,
) -> CompletionEffect {
    crate::pipeline::ensure_loaded();
    let hooks = crate::pipeline::try_get()
        .and_then(|pipeline| pipeline.event_hooks("on_dispatch_completed").cloned())
        .unwrap_or_else(|| vec![Hook::OnDispatchCompleted.yaml_name().to_string()]);
    let payload = json!({
        "dispatch_id": dispatch_id,
        "kanban_card_id": kanban_card_id,
        "result": result,
    });
    let mut called = false;
    let mut submitted = !hooks.is_empty() || owner.is_none();
    for hook in hooks {
        let standard = Hook::from_str(&hook) == Some(Hook::OnDispatchCompleted);
        let required = if standard { owner } else { None };
        match engine.fire_hook_by_name_checked(&hook, payload.clone(), required) {
            Ok(HookExecution {
                called: true,
                errors: 0,
            }) => called = true,
            Ok(HookExecution {
                called: false,
                errors: 0,
            }) if standard && owner.is_none() => {}
            _ => submitted = false,
        }
    }
    if !submitted && review_policy.is_some() {
        return CompletionEffect::CompatibilityPending;
    }
    if needs_review_dispatch {
        let cid = kanban_card_id.unwrap_or("unknown");
        tracing::warn!(
            "[dispatch] Card {} in review-like state but no review dispatch — re-firing OnReviewEnter with blocking lock (#220)",
            cid
        );
        submitted &= matches!(
            engine.fire_hook_by_name_checked(
                "OnReviewEnter",
                json!({ "card_id": cid }),
                review_policy
            ),
            Ok(HookExecution {
                called: true,
                errors: 0
            })
        );
        called = true;
    }
    if !submitted || (!called && owner.is_some()) {
        CompletionEffect::CompatibilityPending
    } else if called {
        CompletionEffect::CompatibilitySubmitted
    } else {
        CompletionEffect::Obsolete
    }
}

async fn replay_dispatch_completed_hooks(
    engine: &PolicyEngine,
    marker_pool: &PgPool,
    dispatch_id: &str,
) -> Result<CompletionEffect> {
    let mut tx = marker_pool.begin().await?;
    if !claim_completion_marker(&mut tx, dispatch_id).await? {
        return CompletionEffect::NotClaimed.finish(tx, dispatch_id).await;
    }
    let dispatch = sqlx::query(
        "SELECT dispatch_type, kanban_card_id, context, result
         FROM task_dispatches WHERE id = $1 AND status = 'completed'",
    )
    .bind(dispatch_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(dispatch) = dispatch else {
        return CompletionEffect::Obsolete.finish(tx, dispatch_id).await;
    };
    let pool = engine.pg_pool().context("replay requires Postgres")?;
    let kind: Option<&str> = dispatch.try_get("dispatch_type")?;
    if matches!(kind, Some("implementation" | "rework"))
        && auto_queue_review_disabled_for_dispatch_pg(pool, dispatch_id).await?
    {
        return CompletionEffect::Obsolete.finish(tx, dispatch_id).await;
    }
    let context = parse_dispatch_json_text(dispatch.try_get("context")?).unwrap_or_default();
    let owner = match kind {
        _ if context["phase_gate"].is_object() => Some("auto-queue"),
        Some("phase-gate") => Some("auto-queue"),
        Some("review" | "review-decision") => Some("review-automation"),
        Some("consultation" | "implementation" | "rework") => Some("kanban-rules"),
        _ => None,
    };
    let card_id: Option<String> = dispatch.try_get("kanban_card_id")?;
    let needs_review = match card_id.as_deref() {
        Some(card_id) => card_needs_review_dispatch_pg(pool, card_id).await?,
        None => false,
    };
    let result = parse_dispatch_json_text(dispatch.try_get("result")?).unwrap_or_default();
    let result = maybe_inject_phase_gate_verdict_pg(pool, dispatch_id, &result)
        .await
        .unwrap_or(result);
    let engine = engine.clone();
    let id = dispatch_id.to_owned();
    let effect = tokio::task::spawn_blocking(move || {
        submit_completion_hooks(
            &engine,
            &id,
            card_id.as_deref(),
            result,
            needs_review,
            owner,
            Some("review-automation"),
        )
    })
    .await?;
    effect.finish(tx, dispatch_id).await
}

pub async fn replay_marked_dispatch_completions_pg(engine: &PolicyEngine, pool: &PgPool) {
    let markers = match sqlx::query_scalar::<_, String>(
        "SELECT value FROM kv_meta WHERE key = 'reconcile_dispatch:' || value",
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
    if markers.is_empty() {
        return;
    }
    let marker_pool = pool
        .options()
        .clone()
        .min_connections(0)
        .max_connections(1)
        .connect_lazy_with((*pool.connect_options()).clone());
    for dispatch_id in markers {
        match replay_dispatch_completed_hooks(engine, &marker_pool, &dispatch_id).await {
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
    marker_pool.close().await;
}
