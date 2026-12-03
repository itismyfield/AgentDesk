use std::{collections::BTreeMap, fmt::Display};

use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

use crate::db::auto_queue::{
    phase_gate_verdict::{expected_pass_verdict, resolve_verdict, verdict_matches},
    phase_gates::authoritative_phase_gate_context_on_pg_tx,
};
use crate::error::{AppError, AppResult, ErrorCode};

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PhaseGateView {
    pub id: i64,
    pub phase: i64,
    pub status: String,
    pub dispatch_id: Option<String>,
    pub failure_reason: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    #[sqlx(skip)]
    pub required_inputs: Vec<String>,
    #[sqlx(skip)]
    pub satisfied_inputs: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct GateRow {
    #[sqlx(flatten)]
    gate: PhaseGateView,
    sibling_id: Option<String>,
    dispatch_status: Option<String>,
    dispatch_context: Option<String>,
    dispatch_result: Option<String>,
}

#[derive(Default)]
struct PhaseInputs {
    required: Vec<String>,
    satisfied: Vec<String>,
}

pub(super) async fn query_phase_gates_pg(
    pool: &PgPool,
    run_id: &str,
) -> AppResult<Vec<PhaseGateView>> {
    // Keep the dispatch evidence and persisted legacy context provenance with the gate rows.
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .await
        .map_err(|error| load_error(run_id, error))?;
    let rows = sqlx::query_as::<_, GateRow>(
        "SELECT pg.id::BIGINT AS id, pg.phase::BIGINT AS phase,
                pg.status, pg.dispatch_id, pg.failure_reason,
                pg.created_at::text AS created_at, pg.updated_at::text AS updated_at,
                td.id AS sibling_id, td.status AS dispatch_status,
                td.context::text AS dispatch_context, td.result::text AS dispatch_result
         FROM auto_queue_phase_gates pg
         LEFT JOIN task_dispatches td ON td.id = pg.dispatch_id
         WHERE pg.run_id = $1
         ORDER BY pg.phase, pg.id",
    )
    .bind(run_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| load_error(run_id, error))?;

    let mut inputs_by_phase = BTreeMap::<i64, PhaseInputs>::new();
    let mut gates = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(id) = &row.sibling_id {
            let inputs = inputs_by_phase.entry(row.gate.phase).or_default();
            inputs.required.push(id.clone());
            if dispatch_passed(&mut tx, run_id, &row).await? {
                inputs.satisfied.push(id.clone());
            }
        }
        gates.push(row.gate);
    }
    tx.commit()
        .await
        .map_err(|error| load_error(run_id, error))?;

    for gate in &mut gates {
        if let Some(inputs) = inputs_by_phase.get(&gate.phase) {
            gate.required_inputs.clone_from(&inputs.required);
            gate.satisfied_inputs.clone_from(&inputs.satisfied);
        }
    }
    Ok(gates)
}

async fn dispatch_passed(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    row: &GateRow,
) -> AppResult<bool> {
    if row.dispatch_status.as_deref() != Some("completed") {
        return Ok(false);
    }
    let Some(result) = row.dispatch_result.as_deref().and_then(parse_json) else {
        return Ok(false);
    };
    let context = row.dispatch_context.as_deref().and_then(parse_json);
    let context =
        authoritative_phase_gate_context_on_pg_tx(tx, run_id, row.gate.phase, context.as_ref())
            .await
            .map_err(|error| load_error(run_id, error))?;
    let verdict = resolve_verdict(context.as_ref(), &result);
    Ok(verdict_matches(
        verdict.verdict(),
        &expected_pass_verdict(context.as_ref()),
        context.as_ref(),
        Some(&result),
    ))
}

fn parse_json(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

fn load_error(run_id: &str, error: impl Display) -> AppError {
    AppError::internal(format!("load phase gates: {error}"))
        .with_code(ErrorCode::Database)
        .with_operation("query_phase_gates_pg")
        .with_context("run_id", run_id)
}
