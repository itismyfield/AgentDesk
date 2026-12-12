//! Postgres transition orchestration for kanban cards.

use super::github_sync::github_sync_on_transition_pg;
use super::hooks::fire_dynamic_hooks;
use super::review_tuning::record_true_negative_if_pass_with_backends;
use super::state_machine::resolve_pipeline_with_pg;
use super::terminal_cleanup::cleanup_terminal_managed_worktrees_pg;
use super::transition_cleanup::{
    AllowedOnConnMutation, PgTransitionCleanupCounts, clear_escalation_alert_state_on_pg_tx,
    execute_allowed_cleanup_on_pg_tx,
};
use crate::dispatch::DispatchCreateOptions;
use crate::engine::PolicyEngine;
use anyhow::Result;
use serde_json::{Value, json};
use sqlx::Row as SqlxRow;

fn state_enters_review(pipeline: &crate::pipeline::PipelineConfig, status: &str) -> bool {
    pipeline
        .hooks_for_state(status)
        .is_some_and(|hooks| hooks.on_enter.iter().any(|name| name == "OnReviewEnter"))
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    static PREFLIGHT_SUPPRESS_REVIEW_ENTER_OUTBOX: bool;
}

#[cfg(any(test, feature = "test-support"))]
pub async fn with_preflight_review_enter_outbox_suppressed<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    PREFLIGHT_SUPPRESS_REVIEW_ENTER_OUTBOX
        .scope(true, future)
        .await
}

#[cfg(any(test, feature = "test-support"))]
fn suppress_review_enter_outbox_for_preflight_harness() -> bool {
    PREFLIGHT_SUPPRESS_REVIEW_ENTER_OUTBOX
        .try_with(|value| *value)
        .unwrap_or(false)
}

#[cfg(not(any(test, feature = "test-support")))]
fn suppress_review_enter_outbox_for_preflight_harness() -> bool {
    false
}

#[derive(serde::Serialize)]
pub(crate) struct ReviewRound {
    card_id: String,
    current_round: i64,
    completed_work_count: i64,
    should_advance_round: bool,
    next_round: i64,
}

pub(crate) async fn review_entry_context_pg(
    conn: &mut sqlx::PgConnection,
    card_id: &str,
) -> Result<Option<ReviewRound>> {
    let row: Option<(i64, i64, bool)> = sqlx::query_as(
        "SELECT COALESCE(c.review_round, 0), work.n,
                COALESCE(work.latest > reviews.latest, false)
                  OR COALESCE(c.metadata -> $2::text = 'true'::jsonb, false)
         FROM kanban_cards c
         CROSS JOIN LATERAL (
            SELECT COUNT(*) AS n, MAX(COALESCE(completed_at, updated_at)) AS latest
            FROM task_dispatches WHERE kanban_card_id = c.id
              AND dispatch_type IN ('implementation', 'rework') AND status = 'completed'
         ) work
         CROSS JOIN LATERAL (
            SELECT MAX(COALESCE(completed_at, updated_at)) AS latest
            FROM task_dispatches WHERE kanban_card_id = c.id
              AND dispatch_type = 'review' AND status = 'completed'
         ) reviews WHERE c.id = $1",
    )
    .bind(card_id)
    .bind(crate::engine::ops::ADVANCE_REVIEW_ROUND_HINT_KEY)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(current_round, completed_work_count, fresh)| {
        let should_advance_round =
            current_round == 0 || completed_work_count > current_round || fresh;
        ReviewRound {
            card_id: card_id.to_owned(),
            current_round,
            completed_work_count,
            should_advance_round,
            next_round: current_round + i64::from(should_advance_round),
        }
    }))
}

pub(crate) async fn record_review_round_pg(
    conn: &mut sqlx::PgConnection,
    card_id: &str,
    round: Option<i64>,
    exclude: Option<&str>,
) -> Result<u64> {
    Ok(sqlx::query(
        "UPDATE kanban_cards SET updated_at = NOW(), review_round = COALESCE($2, review_round),
            metadata = CASE WHEN metadata ? $3::text THEN NULLIF(metadata - $3::text, '{}'::jsonb) ELSE metadata END
         WHERE id = $1 AND ($4::text IS NULL OR status <> $4)",
    )
    .bind(card_id)
    .bind(round)
    .bind(crate::engine::ops::ADVANCE_REVIEW_ROUND_HINT_KEY)
    .bind(exclude)
    .execute(conn)
    .await?
    .rows_affected())
}

pub(crate) async fn review_has_active_work_pg(pool: &sqlx::PgPool, card_id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM task_dispatches WHERE kanban_card_id = $1
           AND dispatch_type IN ('implementation', 'rework') AND status IN ('pending', 'dispatched'))",
    )
    .bind(card_id)
    .fetch_one(pool)
    .await?)
}

fn review_work_context(id: &str, result: &Value, work: &Value) -> (Value, Option<String>) {
    let first = |keys: &[&str]| {
        [result, work].into_iter().find_map(|obj| {
            keys.iter()
                .find_map(|key| obj[*key].as_str().filter(|s| !s.trim().is_empty()))
        })
    };
    let mut context = json!({"parent_dispatch_id": id});
    if let Some(entry) = work["entry_id"].as_str().filter(|s| !s.is_empty()) {
        context["entry_id"] = json!(entry);
    }
    let slot = &work["slot_index"];
    if let Some(index) = slot
        .as_f64()
        .or_else(|| slot.as_str()?.trim().parse::<f64>().ok())
        && index >= 0.0
        && index.fract() == 0.0
        && index < u64::MAX as f64
    {
        context["slot_index"] = json!(index as u64);
    }
    for (field, value) in [
        (
            "reviewed_commit",
            first(&["completed_commit", "reviewed_commit", "head_sha"]),
        ),
        (
            "worktree_path",
            first(&["completed_worktree_path", "worktree_path"]),
        ),
        (
            "branch",
            first(&["completed_branch", "worktree_branch", "branch"]),
        ),
        ("target_repo", first(&["target_repo"])),
    ] {
        if let Some(value) = value {
            context[field] = json!(value);
        }
    }
    if result["work_outcome"] == "noop" || result["completed_without_changes"] == true {
        context["review_mode"] = json!("noop_verification");
        context["noop_reason"] = json!(
            ["noop_reason", "notes", "summary", "feedback"]
                .into_iter()
                .find_map(|key| result[key].as_str().filter(|s| !s.trim().is_empty()))
                .unwrap_or("noop 사유가 제공되지 않았습니다.")
        );
        context["noop_work_outcome"] = json!(
            result["work_outcome"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("noop")
        );
        context["noop_result"] = result.clone();
    }
    (
        context,
        first(&["completed_commit", "reviewed_commit"]).map(str::to_owned),
    )
}

async fn latest_review_work_pg(
    conn: &mut sqlx::PgConnection,
    card_id: &str,
) -> Result<(Value, Option<String>)> {
    let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT id, result::text, context::text FROM task_dispatches WHERE kanban_card_id = $1
           AND dispatch_type IN ('implementation', 'rework') AND status = 'completed'
         ORDER BY COALESCE(completed_at, updated_at) DESC, created_at DESC, id DESC LIMIT 1",
    )
    .bind(card_id)
    .fetch_optional(conn)
    .await?;
    let decode = |raw: Option<String>| {
        raw.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    };
    Ok(match row {
        Some((id, result, context)) => review_work_context(&id, &decode(result), &decode(context)),
        None => (json!({}), None),
    })
}

async fn record_review_churn_pg(
    conn: &mut sqlx::PgConnection,
    card_id: &str,
    round: i64,
    context: &Value,
    mut head: Option<String>,
) -> Result<Option<String>> {
    if head.is_none()
        && let Some(path) = context["worktree_path"].as_str()
    {
        let path = path.to_owned();
        head =
            tokio::task::spawn_blocking(move || crate::services::platform::git_head_commit(&path))
                .await?;
    }
    if head.is_none() {
        head = sqlx::query_scalar::<_, Option<String>>(
            "SELECT head_sha FROM pr_tracking WHERE card_id = $1",
        )
        .bind(card_id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten()
        .filter(|s| !s.is_empty());
    }
    let key = format!("loop_guard:review_churn:{card_id}");
    let prior: Value = sqlx::query_scalar::<_, String>(
        "SELECT value FROM kv_meta WHERE key = $1 AND (expires_at IS NULL OR expires_at > NOW())",
    )
    .bind(&key)
    .fetch_optional(&mut *conn)
    .await?
    .and_then(|s| serde_json::from_str(&s).ok())
    .unwrap_or_default();
    let now = chrono::Utc::now();
    let ms = now.timestamp_millis();
    let iso = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let fingerprint = match head.as_deref() {
        Some(sha) => format!("{card_id}::review::{sha}"),
        None => format!("{card_id}::review::unknown-head::{iso}"),
    };
    let first = prior["first_seen_ms"].as_i64().unwrap_or(0);
    let repeated = head.is_some()
        && prior["fingerprint"] == fingerprint
        && first > 0
        && ms.saturating_sub(first) <= 1_800_000;
    let count = if repeated {
        prior["enter_count"].as_i64().unwrap_or(0).saturating_add(1)
    } else {
        1
    };
    let head = head.as_deref().unwrap_or("unknown-head");
    let reason = (count >= 3).then(|| {
        format!(
            "Review loop guard: same head re-entered review {count} times within 30m (head {})",
            head.chars().take(12).collect::<String>()
        )
    });
    let record = json!({
        "status": if reason.is_some() { "escalated" } else { "tracking" },
        "fingerprint": fingerprint, "head_sha": head, "enter_count": count,
        "threshold": 3, "window_ms": 1800000, "review_round": round,
        "first_seen_ms": if repeated { first } else { ms }, "last_seen_ms": ms,
        "first_seen_at": if repeated { prior["first_seen_at"].as_str().unwrap_or(&iso) } else { &iso },
        "last_seen_at": iso, "updated_at": iso, "escalation_reason": reason,
        "escalated_at": reason.as_ref().map(|_| &iso)
    });
    sqlx::query(
        "INSERT INTO kv_meta(key, value, expires_at) VALUES ($1, $2, NOW() + INTERVAL '604800 seconds')
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, expires_at = EXCLUDED.expires_at",
    )
    .bind(key)
    .bind(record.to_string())
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE kanban_cards SET metadata = COALESCE(metadata, '{}'::jsonb) || jsonb_build_object(
             'loop_guard', COALESCE(metadata->'loop_guard', '{}'::jsonb) || jsonb_build_object(
                 'review_churn', COALESCE(metadata#>'{loop_guard,review_churn}', '{}'::jsonb) || $2::jsonb))
         WHERE id = $1",
    )
    .bind(card_id)
    .bind(record)
    .execute(conn)
    .await?;
    Ok(reason)
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ReviewEntry {
    Skipped,
    Complete,
    Escalate { reason: String, review_round: i64 },
    Dispatched { dispatch_id: String },
    DispatchFailed { reason: String },
}

pub(crate) struct AfterReviewHook<'a> {
    source: &'a str,
    previous_churn: Option<Value>,
}

pub(crate) async fn enter_review_pg(
    pool: &sqlx::PgPool,
    card_id: &str,
    after_hook: Option<AfterReviewHook<'_>>,
) -> Result<ReviewEntry> {
    let Some(card) = sqlx::query(
        "SELECT status, repo_id, assigned_agent_id, review_status,
                (SELECT value FROM kv_meta WHERE key = 'review_enabled') AS enabled,
                (SELECT value FROM kv_meta WHERE key = 'max_review_rounds') AS max_rounds,
                EXISTS (SELECT 1 FROM task_dispatches WHERE kanban_card_id = $1
                   AND dispatch_type IN ('review', 'review-decision') AND status IN ('pending', 'dispatched')) AS live
         FROM kanban_cards WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(card_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(ReviewEntry::Skipped);
    };
    let repair = after_hook.is_some();
    if card.try_get::<bool, _>("live")?
        || (repair
            && (card
                .try_get::<Option<String>, _>("review_status")?
                .is_some_and(|s| s != "reviewing")
                || review_has_active_work_pg(pool, card_id).await?))
    {
        return Ok(ReviewEntry::Skipped);
    }
    let status: String = card.try_get("status")?;
    let agent: Option<String> = card.try_get("assigned_agent_id")?;
    let repo: Option<String> = card.try_get("repo_id")?;
    crate::pipeline::ensure_loaded();
    let pipeline =
        crate::pipeline::resolve_for_card_pg(pool, repo.as_deref(), agent.as_deref()).await;
    if pipeline.is_terminal(&status) || !state_enters_review(&pipeline, &status) {
        return Ok(ReviewEntry::Skipped);
    }
    if card.try_get::<Option<String>, _>("enabled")?.as_deref() == Some("false") {
        return Ok(ReviewEntry::Complete);
    }
    let Some(agent) = agent.filter(|s| !s.trim().is_empty()) else {
        return Ok(ReviewEntry::Skipped);
    };
    if crate::services::agent_channels::resolve_agent_counter_model_channel_pg(pool, &agent)
        .await?
        .is_none()
    {
        return Ok(ReviewEntry::Complete);
    }
    let cap = card
        .try_get::<Option<String>, _>("max_rounds")?
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(3);
    let over_cap = |review_round| ReviewEntry::Escalate {
        reason: format!("Max review rounds ({cap}) exceeded — PM decision needed"),
        review_round,
    };
    let mut tx = pool.begin().await?;
    let Some(churn) = sqlx::query_scalar::<_, Option<Value>>(
        "SELECT metadata #> '{loop_guard,review_churn}' FROM kanban_cards
         WHERE id = $1 AND status = $2 AND assigned_agent_id = $3 AND deleted_at IS NULL
           AND (NOT $4 OR COALESCE(review_status, 'reviewing') = 'reviewing') FOR UPDATE",
    )
    .bind(card_id)
    .bind(&status)
    .bind(&agent)
    .bind(repair)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(ReviewEntry::Skipped);
    };
    let recorded = after_hook
        .as_ref()
        .is_some_and(|hook| hook.previous_churn != churn);
    if recorded
        && churn
            .as_ref()
            .is_some_and(|state| state["status"] == "escalated")
    {
        return Ok(ReviewEntry::Skipped);
    }
    let Some(entry) = review_entry_context_pg(&mut tx, card_id).await? else {
        return Ok(ReviewEntry::Skipped);
    };
    let round = if recorded {
        entry.current_round
    } else {
        entry.next_round
    };
    if round > cap && (recorded || entry.should_advance_round) {
        return Ok(over_cap(entry.current_round));
    }
    let (mut context, head) = latest_review_work_pg(&mut tx, card_id).await?;
    if let Some(hook) = after_hook {
        context["review_dispatch_recovery"] = json!("missing_after_review_enter");
        context["source"] = json!(hook.source);
    }
    if !recorded {
        record_review_round_pg(
            &mut tx,
            card_id,
            entry.should_advance_round.then_some(round),
            None,
        )
        .await?;
        if let Some(reason) =
            record_review_churn_pg(&mut tx, card_id, round, &context, head).await?
        {
            tx.commit().await?;
            return Ok(ReviewEntry::Escalate {
                reason,
                review_round: round,
            });
        }
        sqlx::query(
            "UPDATE kanban_cards SET review_status = 'reviewing', review_entered_at = NOW(),
                 blocked_reason = NULL, updated_at = NOW() WHERE id = $1",
        )
        .bind(card_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO card_review_state (card_id, state, review_round, review_entered_at, updated_at)
             VALUES ($1, 'reviewing', $2, NOW(), NOW()) ON CONFLICT(card_id) DO UPDATE SET
                state = 'reviewing', review_round = EXCLUDED.review_round, review_entered_at = NOW(),
                pending_dispatch_id = NULL, updated_at = NOW()",
        )
        .bind(card_id)
        .bind(round)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    if review_has_active_work_pg(pool, card_id).await? {
        return Ok(ReviewEntry::Skipped);
    }
    if round > cap {
        return Ok(over_cap(round));
    }
    let options = DispatchCreateOptions {
        skip_outbox: suppress_review_enter_outbox_for_preflight_harness(),
        sidecar_dispatch: false,
    };
    let title = format!("[Review R{round}] {card_id}");
    Ok(
        match crate::dispatch::create_dispatch_core_with_options(
            pool, card_id, &agent, "review", &title, &context, options,
        )
        .await
        {
            Ok((dispatch_id, _, _)) => ReviewEntry::Dispatched { dispatch_id },
            Err(error) => ReviewEntry::DispatchFailed {
                reason: error.to_string(),
            },
        },
    )
}

async fn transition_status_with_opts_pg_inner(
    pg_pool: &sqlx::PgPool,
    engine: &PolicyEngine,
    card_id: &str,
    new_status: &str,
    source: &str,
    force_intent: crate::engine::transition::ForceIntent,
    on_pg_policy: Option<AllowedOnConnMutation>,
    turn_target_session_keys: &[String],
) -> Result<(TransitionResult, PgTransitionCleanupCounts)> {
    use crate::engine::transition::{
        self, CardState, GateSnapshot, TransitionContext, TransitionOutcome,
    };

    let row = sqlx::query(
        "SELECT
            status,
            review_status,
            latest_dispatch_id,
            repo_id,
            assigned_agent_id,
            review_entered_at::text AS review_entered_at,
            blocked_reason
         FROM kanban_cards
         WHERE id = $1",
    )
    .bind(card_id)
    .fetch_optional(pg_pool)
    .await
    .map_err(|error| anyhow::anyhow!("load postgres card {card_id}: {error}"))?
    .ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?;

    let old_status: String = row
        .try_get("status")
        .map_err(|error| anyhow::anyhow!("decode status for {card_id}: {error}"))?;
    let review_status: Option<String> = row
        .try_get("review_status")
        .map_err(|error| anyhow::anyhow!("decode review_status for {card_id}: {error}"))?;
    let latest_dispatch_id: Option<String> = row
        .try_get("latest_dispatch_id")
        .map_err(|error| anyhow::anyhow!("decode latest_dispatch_id for {card_id}: {error}"))?;
    let card_repo_id: Option<String> = row
        .try_get("repo_id")
        .map_err(|error| anyhow::anyhow!("decode repo_id for {card_id}: {error}"))?;
    let card_agent_id: Option<String> = row
        .try_get("assigned_agent_id")
        .map_err(|error| anyhow::anyhow!("decode assigned_agent_id for {card_id}: {error}"))?;
    let review_entered_at: Option<String> = row
        .try_get("review_entered_at")
        .map_err(|error| anyhow::anyhow!("decode review_entered_at for {card_id}: {error}"))?;
    let blocked_reason: Option<String> = row
        .try_get("blocked_reason")
        .map_err(|error| anyhow::anyhow!("decode blocked_reason for {card_id}: {error}"))?;

    crate::pipeline::ensure_loaded();
    let effective =
        resolve_pipeline_with_pg(pg_pool, card_repo_id.as_deref(), card_agent_id.as_deref())
            .await?;

    if old_status == new_status {
        if force_intent.is_forced() && !effective.is_valid_state(new_status) {
            return Err(anyhow::anyhow!(
                "target status '{}' is not defined in the effective pipeline",
                new_status
            ));
        }
        return Ok((
            TransitionResult {
                changed: false,
                from: old_status,
                to: new_status.to_string(),
            },
            PgTransitionCleanupCounts::default(),
        ));
    }

    let transition_rule = effective.find_transition(&old_status, new_status);
    let is_review_enter = state_enters_review(&effective, new_status);
    let active_gate_allows_completed_work = is_review_enter
        && transition_rule.is_some_and(|transition| {
            transition.gates.iter().any(|gate_name| {
                effective
                    .gates
                    .get(gate_name.as_str())
                    .is_some_and(|gate| gate.check.as_deref() == Some("has_active_dispatch"))
            })
        });

    let has_active_dispatch = sqlx::query_scalar::<_, bool>(
        "SELECT COUNT(*) > 0
         FROM task_dispatches
         WHERE kanban_card_id = $1
           AND (
                status IN ('pending', 'dispatched')
                OR (
                    $2::text IS NOT NULL
                    AND id = $2::text
                    AND status = 'completed'
                    AND dispatch_type IN ('implementation', 'rework')
                    AND $3::boolean
                )
           )",
    )
    .bind(card_id)
    .bind(latest_dispatch_id.as_deref())
    .bind(active_gate_allows_completed_work)
    .fetch_one(pg_pool)
    .await
    .map_err(|error| anyhow::anyhow!("load active dispatch gate for {card_id}: {error}"))?;

    let latest_review_verdict = sqlx::query_scalar::<_, Option<String>>(
        "SELECT result::jsonb ->> 'verdict'
         FROM task_dispatches
         WHERE kanban_card_id = $1
           AND dispatch_type = 'review'
           AND status = 'completed'
           AND $2::timestamptz IS NOT NULL
           AND COALESCE(completed_at, updated_at) >= $2::timestamptz
         ORDER BY COALESCE(completed_at, updated_at) DESC, id DESC
         LIMIT 1",
    )
    .bind(card_id)
    .bind(review_entered_at.as_deref())
    .fetch_optional(pg_pool)
    .await
    .map_err(|error| anyhow::anyhow!("load latest review verdict for {card_id}: {error}"))?
    .flatten();

    let ctx = TransitionContext {
        card: CardState {
            id: card_id.to_string(),
            status: old_status.clone(),
            review_status: review_status.clone(),
            latest_dispatch_id: latest_dispatch_id.clone(),
        },
        pipeline: effective.clone(),
        gates: GateSnapshot {
            has_active_dispatch,
            review_verdict_pass: matches!(
                latest_review_verdict.as_deref(),
                Some("pass") | Some("approved")
            ),
            review_verdict_rework: matches!(
                latest_review_verdict.as_deref(),
                Some("rework") | Some("improve") | Some("reject")
            ),
        },
    };

    let decision = transition::decide_status_transition_with_caller(
        &ctx,
        new_status,
        source,
        force_intent,
        "kanban::transition_status_with_opts_pg",
    );

    if let TransitionOutcome::Blocked(ref reason) = decision.outcome {
        let mut tx = pg_pool
            .begin()
            .await
            .map_err(|error| anyhow::anyhow!("begin blocked postgres transition tx: {error}"))?;
        for intent in &decision.intents {
            crate::engine::transition_executor_pg::execute_pg_transition_intent(&mut tx, intent)
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
        }
        tx.commit()
            .await
            .map_err(|error| anyhow::anyhow!("commit blocked postgres transition tx: {error}"))?;
        tracing::warn!(
            "[kanban] Blocked postgres transition {} → {} for card {} (source: {}): {}",
            old_status,
            new_status,
            card_id,
            source,
            reason
        );
        return Err(anyhow::anyhow!("{}", reason));
    }

    if decision.outcome == TransitionOutcome::NoOp {
        return Ok((
            TransitionResult {
                changed: false,
                from: old_status,
                to: new_status.to_string(),
            },
            PgTransitionCleanupCounts::default(),
        ));
    }

    let old_manual_intervention = crate::manual_intervention::requires_manual_intervention(
        review_status.as_deref(),
        blocked_reason.as_deref(),
    );

    let mut tx = pg_pool
        .begin()
        .await
        .map_err(|error| anyhow::anyhow!("begin postgres transition tx: {error}"))?;

    for intent in &decision.intents {
        crate::engine::transition_executor_pg::execute_pg_transition_intent(&mut tx, intent)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
    }

    let cleanup_counts = if let Some(policy) = on_pg_policy {
        tracing::debug!(
            card_id,
            source,
            on_pg_policy = policy.audit_value(),
            rationale = policy.rationale(),
            "[kanban] executing allowlisted postgres cleanup after transition intents"
        );
        let counts = execute_allowed_cleanup_on_pg_tx(&mut tx, card_id, new_status, policy).await?;
        for session_key in turn_target_session_keys {
            crate::db::kanban_cards::clear_session_for_turn_target_on_pg_tx(&mut tx, session_key)
                .await?;
        }
        counts
    } else {
        let mut counts = PgTransitionCleanupCounts::default();
        if effective.is_terminal(new_status) {
            counts.cancelled_dispatches =
                crate::engine::transition_executor_pg::cancel_live_dispatches_for_terminal_card_pg(
                    &mut tx, card_id,
                )
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
        }
        counts
    };

    let new_state_row = sqlx::query(
        "SELECT review_status, blocked_reason, metadata #> '{loop_guard,review_churn}' AS review_churn
         FROM kanban_cards
         WHERE id = $1",
    )
    .bind(card_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| anyhow::anyhow!("reload postgres card state for {card_id}: {error}"))?;
    let new_review_status: Option<String> = new_state_row
        .try_get("review_status")
        .map_err(|error| anyhow::anyhow!("decode new review_status for {card_id}: {error}"))?;
    let new_blocked_reason: Option<String> = new_state_row
        .try_get("blocked_reason")
        .map_err(|error| anyhow::anyhow!("decode new blocked_reason for {card_id}: {error}"))?;

    let new_manual_intervention = crate::manual_intervention::requires_manual_intervention(
        new_review_status.as_deref(),
        new_blocked_reason.as_deref(),
    );
    if old_manual_intervention && !new_manual_intervention {
        clear_escalation_alert_state_on_pg_tx(&mut tx, card_id).await?;
    }

    tx.commit()
        .await
        .map_err(|error| anyhow::anyhow!("commit postgres transition tx: {error}"))?;

    if effective.is_terminal(new_status) {
        match cleanup_terminal_managed_worktrees_pg(pg_pool, card_id).await {
            Ok(summary) => {
                if summary.removed > 0
                    || summary.skipped_dirty > 0
                    || summary.skipped_unmerged > 0
                    || summary.skipped_unmanaged > 0
                    || summary.failed > 0
                {
                    tracing::info!(
                        "[kanban] terminal managed worktree cleanup for {}: removed={}, dirty={}, unmerged={}, unmanaged={}, failed={}",
                        card_id,
                        summary.removed,
                        summary.skipped_dirty,
                        summary.skipped_unmerged,
                        summary.skipped_unmanaged,
                        summary.failed
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    "[kanban] terminal managed worktree cleanup failed for {}: {}",
                    card_id,
                    error
                );
            }
        }
    }

    github_sync_on_transition_pg(pg_pool, &effective, card_id, new_status).await;
    fire_dynamic_hooks(
        engine,
        &effective,
        card_id,
        &old_status,
        new_status,
        Some(source),
    );
    if is_review_enter {
        let hook = AfterReviewHook {
            source,
            previous_churn: new_state_row.try_get("review_churn")?,
        };
        match enter_review_pg(pg_pool, card_id, Some(hook)).await? {
            ReviewEntry::Dispatched { dispatch_id } => tracing::warn!(
                card_id,
                dispatch_id,
                "[kanban] review-enter guard created missing review dispatch after OnReviewEnter"
            ),
            ReviewEntry::Escalate { reason, .. } => {
                tracing::warn!(card_id, %reason, "[kanban] review dispatch blocked")
            }
            ReviewEntry::DispatchFailed { reason } => anyhow::bail!(
                "review-enter guard failed to create missing review dispatch for {card_id}: {reason}"
            ),
            ReviewEntry::Complete | ReviewEntry::Skipped => {}
        }
    }

    if effective.is_terminal(new_status)
        && record_true_negative_if_pass_with_backends(Some(pg_pool), card_id)
    {
        crate::services::review_decision::spawn_aggregate_if_needed_with_pg(Some(pg_pool.clone()));
    }

    Ok((
        TransitionResult {
            changed: true,
            from: old_status,
            to: new_status.to_string(),
        },
        cleanup_counts,
    ))
}

pub async fn transition_status_with_opts_pg_only(
    pg_pool: &sqlx::PgPool,
    engine: &PolicyEngine,
    card_id: &str,
    new_status: &str,
    source: &str,
    force_intent: crate::engine::transition::ForceIntent,
) -> Result<TransitionResult> {
    transition_status_with_opts_pg_inner(
        pg_pool,
        engine,
        card_id,
        new_status,
        source,
        force_intent,
        None,
        &[],
    )
    .await
    .map(|(result, _)| result)
}

pub async fn transition_status_with_opts_pg(
    pg_pool: &sqlx::PgPool,
    engine: &PolicyEngine,
    card_id: &str,
    new_status: &str,
    source: &str,
    force_intent: crate::engine::transition::ForceIntent,
) -> Result<TransitionResult> {
    transition_status_with_opts_pg_inner(
        pg_pool,
        engine,
        card_id,
        new_status,
        source,
        force_intent,
        None,
        &[],
    )
    .await
    .map(|(result, _)| result)
}

/// #1444: run the same `ForceTransitionRevertCleanup` cleanup that
/// `transition_status_with_opts_and_allowed_cleanup_pg_only` would have
/// applied, but without going through the FSM. The route handler uses this
/// when the FSM short-circuits with `NoOp` (e.g. `force=true` ready→ready
/// recovery) so the cleanup still runs and the documented force-recovery
/// path actually clears `latest_dispatch_id`, skipped queue entries, and
/// session bindings instead of leaving them stale.
pub async fn force_transition_revert_cleanup_pg_only(
    pg_pool: &sqlx::PgPool,
    card_id: &str,
    new_status: &str,
) -> Result<PgTransitionCleanupCounts> {
    let mut tx = pg_pool
        .begin()
        .await
        .map_err(|error| anyhow::anyhow!("begin force-transition revert cleanup tx: {error}"))?;
    let counts = execute_allowed_cleanup_on_pg_tx(
        &mut tx,
        card_id,
        new_status,
        AllowedOnConnMutation::ForceTransitionRevertCleanup,
    )
    .await?;
    tx.commit()
        .await
        .map_err(|error| anyhow::anyhow!("commit force-transition revert cleanup tx: {error}"))?;
    Ok(counts)
}

pub async fn transition_status_with_opts_and_allowed_cleanup_pg_only(
    pg_pool: &sqlx::PgPool,
    engine: &PolicyEngine,
    card_id: &str,
    new_status: &str,
    source: &str,
    force_intent: crate::engine::transition::ForceIntent,
    on_pg_policy: AllowedOnConnMutation,
) -> Result<(TransitionResult, PgTransitionCleanupCounts)> {
    transition_status_with_opts_pg_inner(
        pg_pool,
        engine,
        card_id,
        new_status,
        source,
        force_intent,
        Some(on_pg_policy),
        &[],
    )
    .await
}

pub async fn transition_status_with_opts_and_turn_target_cleanup_pg_only(
    pg_pool: &sqlx::PgPool,
    engine: &PolicyEngine,
    card_id: &str,
    new_status: &str,
    source: &str,
    force_intent: crate::engine::transition::ForceIntent,
    on_pg_policy: AllowedOnConnMutation,
    turn_target_session_keys: &[String],
) -> Result<(TransitionResult, PgTransitionCleanupCounts)> {
    transition_status_with_opts_pg_inner(
        pg_pool,
        engine,
        card_id,
        new_status,
        source,
        force_intent,
        Some(on_pg_policy),
        turn_target_session_keys,
    )
    .await
}

// reason: pub pg transition wrapper exposing cleanup counts; operational entry
// point not wired by the default lib build. See #3034.
#[allow(dead_code)]
pub async fn transition_status_with_opts_and_allowed_cleanup_pg(
    pg_pool: &sqlx::PgPool,
    engine: &PolicyEngine,
    card_id: &str,
    new_status: &str,
    source: &str,
    force_intent: crate::engine::transition::ForceIntent,
    on_pg_policy: AllowedOnConnMutation,
) -> Result<(TransitionResult, PgTransitionCleanupCounts)> {
    transition_status_with_opts_pg_inner(
        pg_pool,
        engine,
        card_id,
        new_status,
        source,
        force_intent,
        Some(on_pg_policy),
        &[],
    )
    .await
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct TransitionResult {
    pub changed: bool,
    pub from: String,
    pub to: String,
}

#[cfg(test)]
#[tokio::test]
async fn review_entry_preserves_guards_and_creates_one_review_with_work_context_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(r#"INSERT INTO agents(id, name, discord_channel_cc, discord_channel_cdx) VALUES ('a','A','111','222'); INSERT INTO kv_meta(key,value) VALUES ('review_enabled','false') ON CONFLICT(key) DO UPDATE SET value='false';
        INSERT INTO kanban_cards(id,title,status,assigned_agent_id,review_round,metadata) VALUES ('off','c','review','a',0,NULL), ('cap','c','review','a',3,'{"advance_review_round_on_next_review":true}'), ('busy','c','review','a',0,NULL), ('ok','c','review','a',0,NULL)"#).execute(&pool).await.unwrap();
    enter_review_pg(&pool, "off", None).await.unwrap();
    sqlx::raw_sql(r#"UPDATE kv_meta SET value='true' WHERE key='review_enabled';
        INSERT INTO task_dispatches(id, kanban_card_id, dispatch_type, status, result, context) VALUES ('active','busy','rework','pending',NULL,NULL), ('parent','ok','implementation','completed','{"work_outcome":"noop","completed_commit":"abc"}','{"slot_index":"2"}')"#).execute(&pool).await.unwrap();
    for id in ["cap", "busy", "ok", "ok"] {
        enter_review_pg(&pool, id, None).await.unwrap();
    }
    let rows: Vec<(String, i64, i64, String)> = sqlx::query_as("SELECT kanban_card_id, (SELECT review_round FROM kanban_cards WHERE id='cap' AND metadata ? 'advance_review_round_on_next_review'), (SELECT review_round FROM card_review_state WHERE card_id='busy'), context::jsonb->>'slot_index' FROM task_dispatches WHERE dispatch_type='review' AND (SELECT review_round FROM kanban_cards WHERE id='off')=0").fetch_all(&pool).await.unwrap();
    assert_eq!(rows, [("ok".to_owned(), 3, 1, "2".to_owned())]);
    let (ctx, _) = review_work_context("p", &json!({"completed_commit":"abc"}), &Value::Null);
    assert_eq!(ctx["reviewed_commit"], "abc");
    pool.close().await;
    db.drop().await;
}
