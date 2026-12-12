//! Phase-gate reconcile for terminal dispatches (status writer, dispatch route, runtime) and the
//! operator run repair. A cleared gate attempts run completion on the same tx.

use super::completion::maybe_finalize_run_if_ready_pg;
use crate::db::auto_queue::phase_gates::normalize_optional_text;
use crate::db::auto_queue::phase_gates::reconcile_write::{
    load_phase_gate_repair_remainder_on_pg_tx, lock_phase_gate_repair_candidates_on_pg_tx,
};
use crate::db::auto_queue::{
    PhaseGateReconciliation, PhaseGateRepairError, PhaseGateRepairOptions, PhaseGateRepairOutcome,
    PhaseGateRepairSummary, write_phase_gate_reconcile_on_pg_tx,
};
use sqlx::PgPool;

/// #1980: durable reconciliation for phase-gate sidecar dispatches.
///
/// `policies/auto-queue.js::onDispatchCompleted` is the canonical path that
/// reads the phase-gate row, compares verdicts, and either clears the row
/// (resuming the run) or marks it `failed` (pausing the run). That hook only
/// fires from `complete_dispatch_pg_inner`; direct status transitions through
/// `set_dispatch_status_with_backends` (used by the dispatch CRUD route and
/// some recovery paths) bypass it, leaving phase-gate rows stuck in
/// `pending`/`failed` forever and blocking every subsequent phase via
/// `activate_preflight`.
///
/// This helper applies the same rules in the durable Postgres path so the
/// reconciliation happens whether the JS hook fires or not. It is idempotent:
/// running it twice for the same dispatch is a no-op (rows already in their
/// final state are detected and left alone).
///
/// `dispatch_context_json` and `dispatch_result_json` are the raw JSONB text
/// columns — the function tolerates `None`/empty/malformed inputs.
pub async fn reconcile_phase_gate_for_terminal_dispatch_on_pg_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    dispatch_id: &str,
    dispatch_status: &str,
    dispatch_context_json: Option<&str>,
    dispatch_result_json: Option<&str>,
) -> Result<PhaseGateReconciliation, String> {
    reconcile_terminal_dispatch(
        tx,
        dispatch_id,
        dispatch_status,
        dispatch_context_json,
        dispatch_result_json,
        false,
    )
    .await
}

async fn reconcile_terminal_dispatch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    dispatch_id: &str,
    dispatch_status: &str,
    dispatch_context_json: Option<&str>,
    dispatch_result_json: Option<&str>,
    allow_failed_repair: bool,
) -> Result<PhaseGateReconciliation, String> {
    let mut reconciliation = write_phase_gate_reconcile_on_pg_tx(
        tx,
        dispatch_id,
        dispatch_status,
        dispatch_context_json,
        dispatch_result_json,
        allow_failed_repair,
    )
    .await?;
    if let PhaseGateReconciliation::Cleared {
        run_id,
        run_finalized,
        ..
    } = &mut reconciliation
    {
        *run_finalized = maybe_finalize_run_if_ready_pg(tx, run_id).await?;
    }
    Ok(reconciliation)
}

/// Re-evaluate terminal phase-gate dispatches for one run, including rows
/// already marked `failed`. This is an operator repair path for cases where a
/// dispatch result was patched or persisted after the normal completion hook
/// already marked the gate failed.
pub async fn repair_phase_gates_for_run_on_pg(
    pool: &PgPool,
    run_id: &str,
    options: PhaseGateRepairOptions,
) -> Result<PhaseGateRepairSummary, PhaseGateRepairError> {
    let run_id = run_id.trim();
    if run_id.is_empty() {
        return Err(PhaseGateRepairError::invalid_request("run_id is required"));
    }
    if let Some(phase) = options.phase
        && phase < 0
    {
        return Err(PhaseGateRepairError::invalid_request("phase must be >= 0"));
    }
    let dispatch_id = normalize_optional_text(options.dispatch_id.as_deref());

    let mut tx = pool.begin().await.map_err(|error| {
        PhaseGateRepairError::database(format!(
            "begin postgres phase-gate repair for run {run_id}: {error}"
        ))
    })?;

    let candidates = lock_phase_gate_repair_candidates_on_pg_tx(
        &mut tx,
        run_id,
        options.phase,
        dispatch_id.as_deref(),
    )
    .await?;

    let mut cleared_gates = 0;
    let mut failed_gates = 0;
    let mut awaiting_siblings = 0;
    let mut stale_dispatches = 0;
    let mut no_context_dispatches = 0;
    let mut outcomes = Vec::with_capacity(candidates.len());

    for candidate in candidates {
        let outcome = reconcile_terminal_dispatch(
            &mut tx,
            &candidate.dispatch_id,
            &candidate.dispatch_status,
            candidate.dispatch_context.as_deref(),
            candidate.dispatch_result.as_deref(),
            true,
        )
        .await
        .map_err(PhaseGateRepairError::reconcile)?;
        let mut repair_outcome = PhaseGateRepairOutcome {
            dispatch_id: candidate.dispatch_id,
            phase: candidate.phase,
            outcome: "unknown".to_string(),
            run_resumed: false,
            run_finalized: false,
            pending_count: None,
            failed_reason: None,
        };
        match outcome {
            PhaseGateReconciliation::NoContext => {
                no_context_dispatches += 1;
                repair_outcome.outcome = "no_context".to_string();
            }
            PhaseGateReconciliation::AlreadyFailed => {
                failed_gates += 1;
                repair_outcome.outcome = "already_failed".to_string();
            }
            PhaseGateReconciliation::StaleRow => {
                stale_dispatches += 1;
                repair_outcome.outcome = "stale".to_string();
            }
            PhaseGateReconciliation::MarkedFailed { failed_reason, .. } => {
                failed_gates += 1;
                repair_outcome.outcome = "failed".to_string();
                repair_outcome.failed_reason = Some(failed_reason);
            }
            PhaseGateReconciliation::AwaitingSiblings { pending_count, .. } => {
                awaiting_siblings += 1;
                repair_outcome.outcome = "awaiting_siblings".to_string();
                repair_outcome.pending_count = Some(pending_count);
            }
            PhaseGateReconciliation::Cleared {
                run_resumed,
                run_finalized,
                ..
            } => {
                cleared_gates += 1;
                repair_outcome.outcome = "cleared".to_string();
                repair_outcome.run_resumed = run_resumed;
                repair_outcome.run_finalized = run_finalized;
            }
        }
        outcomes.push(repair_outcome);
    }

    let remainder = load_phase_gate_repair_remainder_on_pg_tx(
        &mut tx,
        run_id,
        options.phase,
        dispatch_id.as_deref(),
    )
    .await?;

    // #2257: build the summary before commit so we can emit it on
    // commit-failure too. Without this, a commit error swallows all
    // per-candidate context and operators see a generic 500 with no record
    // of which gates were attempted.
    let summary = PhaseGateRepairSummary {
        run_id: run_id.to_string(),
        phase_filter: options.phase,
        dispatch_id_filter: dispatch_id,
        candidate_dispatches: outcomes.len(),
        cleared_gates,
        failed_gates,
        awaiting_siblings,
        stale_dispatches,
        no_context_dispatches,
        orphan_gates_skipped: remainder.orphan_gates_skipped,
        blocking_gates_remaining: remainder.blocking_gates_remaining,
        run_status: remainder.run_status,
        outcomes,
    };

    if let Err(error) = tx.commit().await {
        tracing::warn!(
            run_id = %summary.run_id,
            candidate_dispatches = summary.candidate_dispatches,
            cleared_gates = summary.cleared_gates,
            failed_gates = summary.failed_gates,
            awaiting_siblings = summary.awaiting_siblings,
            stale_dispatches = summary.stale_dispatches,
            no_context_dispatches = summary.no_context_dispatches,
            orphan_gates_skipped = summary.orphan_gates_skipped,
            error = %error,
            "[auto-queue] phase-gate repair commit failed; rolled back — reporting attempted-but-not-applied summary"
        );
        return Err(PhaseGateRepairError::database(format!(
            "commit postgres phase-gate repair for run {}: {error}",
            summary.run_id
        )));
    }

    Ok(summary)
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum CompletionEffect {
    NotClaimed,
    NativeFinalized,
    CompatibilityPending,
    CompatibilitySubmitted,
    Obsolete,
}

pub async fn consume_native_dispatch_completion_pg(
    pool: &PgPool,
    dispatch_id: &str,
) -> anyhow::Result<CompletionEffect> {
    use sqlx::Row;

    let key = format!("reconcile_dispatch:{dispatch_id}");
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT d.dispatch_type, d.context::text AS context, d.result::text AS result,
                d.kanban_card_id
         FROM task_dispatches d JOIN kv_meta m ON m.value = d.id
         WHERE d.id = $1 AND d.status = 'completed' AND m.key = $2
         FOR UPDATE OF d, m SKIP LOCKED",
    )
    .bind(dispatch_id)
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(CompletionEffect::NotClaimed);
    };
    let context: Option<String> = row.try_get("context")?;
    let gate = crate::db::auto_queue::parse_phase_gate_context(context.as_deref());
    let kind: Option<&str> = row.try_get("dispatch_type")?;
    let Some(gate) = gate.filter(|g| g.final_phase && kind == Some("phase-gate")) else {
        tx.rollback().await?;
        return Ok(CompletionEffect::CompatibilityPending);
    };
    let anchor = sqlx::query_scalar::<_, Option<String>>(
        "SELECT anchor_card_id FROM auto_queue_phase_gates
         WHERE run_id = $1 AND phase = $2 AND dispatch_id = $3",
    )
    .bind(&gate.run_id)
    .bind(gate.phase)
    .bind(dispatch_id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten()
    .or(row.try_get("kanban_card_id")?);
    let result: Option<String> = row.try_get("result")?;
    let reconciliation = reconcile_phase_gate_for_terminal_dispatch_on_pg_tx(
        &mut tx,
        dispatch_id,
        "completed",
        context.as_deref(),
        result.as_deref(),
    )
    .await
    .map_err(anyhow::Error::msg)?;
    if !matches!(
        reconciliation,
        PhaseGateReconciliation::Cleared {
            final_phase: true,
            run_finalized: true,
            ..
        }
    ) {
        tx.rollback().await?;
        return Ok(CompletionEffect::CompatibilityPending);
    }
    if let Some(card_id) = anchor {
        sqlx::query("DELETE FROM kv_meta WHERE key = $1")
            .bind(format!("phase_gate_failure:{card_id}:{}", gate.phase))
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM kv_meta WHERE key = $1 AND value = $2 RETURNING key")
        .bind(&key)
        .bind(dispatch_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(CompletionEffect::NativeFinalized)
}

#[cfg(test)]
#[tokio::test]
async fn nonfinal_gate_keeps_replay_pg() -> anyhow::Result<()> {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(r#"INSERT INTO task_dispatches (id,status,dispatch_type,context) VALUES ('d','completed','phase-gate','{"phase_gate":{"run_id":"r","batch_phase":0,"next_phase":1}}');
            INSERT INTO kv_meta (key,value) VALUES ('reconcile_dispatch:d','d')"#).execute(&pool).await?;
    for _ in 0..2 {
        let effect = consume_native_dispatch_completion_pg(&pool, "d").await?;
        assert_eq!(effect, CompletionEffect::CompatibilityPending);
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}
