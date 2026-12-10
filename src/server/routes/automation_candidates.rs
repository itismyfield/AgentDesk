use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};

use super::AppState;
use super::respond::Reply;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::automation_candidate_materializer::{
    AutomationCandidateMaterializer, IterationResultInput, MaterializeCandidateInput,
    MaterializerError, PrepareWorktreeOutput,
};

fn materializer(state: &AppState) -> AppResult<AutomationCandidateMaterializer> {
    let pool = state.pg_pool_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "postgres pool not configured",
        )
    })?;
    Ok(AutomationCandidateMaterializer::new(pool.clone()))
}

fn created_or_ok(created: bool) -> StatusCode {
    if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    }
}

fn database_error(error: impl Into<String>) -> AppError {
    AppError::internal(error).with_code(ErrorCode::Database)
}

/// Contract refusals keep their `{"error", "code", ...}` bodies; missing cards and storage stay `AppError`.
fn materializer_error_response(error: MaterializerError) -> AppResult<Reply> {
    let (status, error, code, extra) = match error {
        MaterializerError::CardNotFound => {
            return Err(AppError::not_found("automation candidate card not found"));
        }
        MaterializerError::Database(msg) => return Err(database_error(msg)),
        MaterializerError::MissingProgram(msg) => (
            StatusCode::BAD_REQUEST,
            msg,
            "MISSING_PROGRAM_CONTRACT",
            json!({}),
        ),
        MaterializerError::MissingChangedPathsReport => (
            StatusCode::BAD_REQUEST,
            "allowed_write_paths_used is required and must be non-empty".to_string(),
            "MISSING_CHANGED_PATHS_REPORT",
            json!({}),
        ),
        MaterializerError::AllowedPathsViolation { path } => (
            StatusCode::FORBIDDEN,
            format!("path '{path}' is not in allowed_write_paths"),
            "ALLOWED_PATHS_VIOLATION",
            json!({"path": path}),
        ),
        MaterializerError::DuplicateIteration => (
            StatusCode::CONFLICT,
            "iteration result already recorded for this card/iteration".to_string(),
            "DUPLICATE_ITERATION",
            json!({}),
        ),
        MaterializerError::InactiveLoopState { status } => (
            StatusCode::CONFLICT,
            format!("automation candidate is not executable in status '{status}'"),
            "INACTIVE_AUTOMATION_CANDIDATE",
            json!({"status": status}),
        ),
        MaterializerError::IterationOutOfSequence { expected, actual } => (
            StatusCode::CONFLICT,
            format!("iteration out of sequence: expected {expected}, got {actual}"),
            "ITERATION_OUT_OF_SEQUENCE",
            json!({"expected": expected, "actual": actual}),
        ),
        MaterializerError::IterationBudgetExceeded { max, actual } => (
            StatusCode::CONFLICT,
            format!("iteration exceeds budget: max iteration {max}, got {actual}"),
            "ITERATION_BUDGET_EXCEEDED",
            json!({"max": max, "actual": actual}),
        ),
        MaterializerError::WorktreeError(msg) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            msg,
            "WORKTREE_ERROR",
            json!({}),
        ),
    };
    let mut body = json!({"error": error, "code": code});
    if let (Some(body), Value::Object(extra)) = (body.as_object_mut(), extra) {
        body.extend(extra);
    }
    Ok((status, Json(body)))
}

/// POST /api/automation-candidates
///
/// Materialize a loop-enabled automation candidate Kanban card. It enters the executor loop only with
/// `pipeline_stage_id='automation-candidate'` and the required `metadata.program` contract fields.
pub async fn materialize_candidate(
    State(state): State<AppState>,
    Json(body): Json<MaterializeCandidateInput>,
) -> AppResult<Reply> {
    let output = match materializer(&state)?.materialize_candidate(body).await {
        Ok(output) => output,
        Err(error) => return materializer_error_response(error),
    };
    crate::eventbus::emit_event(
        &state.broadcast_tx,
        "automation_candidate_materialized",
        json!({
            "card_id": output.card_id,
            "created": output.created,
            "status": output.status,
            "start_ready": output.start_ready,
        }),
    );
    Ok((
        created_or_ok(output.created),
        Json(json!({
            "card_id": output.card_id,
            "created": output.created,
            "status": output.status,
            "pipeline_stage_id": output.pipeline_stage_id,
            "start_ready": output.start_ready,
            "discriminator": output.discriminator,
        })),
    ))
}

/// POST /api/automation-candidates/{card_id}/iteration-result
///
/// LLM submits iteration result after running against the card's program contract.
/// Rust computes the keep/discard verdict deterministically; LLM cannot override it.
pub async fn submit_iteration_result(
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(body): Json<IterationResultInput>,
) -> AppResult<Reply> {
    let materializer = materializer(&state)?;
    if body.iteration < 1 {
        return Err(AppError::bad_request("iteration must be >= 1"));
    }
    if body.branch.trim().is_empty() {
        return Err(AppError::bad_request("branch is required"));
    }
    let output = match materializer.submit_iteration_result(&card_id, body).await {
        Ok(output) => output,
        Err(error) => return materializer_error_response(error),
    };
    crate::eventbus::emit_event(
        &state.broadcast_tx,
        "automation_candidate_iteration",
        json!({
            "card_id": card_id,
            "verdict": output.verdict,
            "action": output.action,
            "child_card_id": output.child_card_id,
        }),
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "record": output.record,
            "verdict": output.verdict,
            "action": output.action,
            "child_card_id": output.child_card_id,
        })),
    ))
}

/// GET /api/automation-candidates/{card_id}/iterations
///
/// List all iteration records for a card in chronological order.
pub async fn list_iterations(
    State(state): State<AppState>,
    Path(card_id): Path<String>,
) -> AppResult<Reply> {
    let records = materializer(&state)?
        .list_iterations(&card_id)
        .await
        .map_err(database_error)?;
    Ok((StatusCode::OK, Json(json!({"iterations": records}))))
}

/// POST /api/automation-candidates/{card_id}/approve
///
/// Human (or auto_apply_after_green) approves the final iteration: `review_status = 'approved'`.
/// `final_gate` tells callers whether to wait for CI (`auto_apply_after_green`) or just notify.
pub async fn approve_candidate(
    State(state): State<AppState>,
    Path(card_id): Path<String>,
) -> AppResult<Reply> {
    let output = match materializer(&state)?.approve_candidate(&card_id).await {
        Ok(output) => output,
        Err(error) => return materializer_error_response(error),
    };
    crate::eventbus::emit_event(
        &state.broadcast_tx,
        "automation_candidate_approved",
        json!({
            "card_id": card_id,
            "final_gate": output.final_gate,
            "effective_final_gate": output.effective_final_gate,
            "safe_for_auto_apply": output.side_effect_simulation.safe_for_auto_apply,
        }),
    );
    Ok((
        StatusCode::OK,
        Json(json!({
            "status": "approved",
            "card_id": card_id,
            "final_gate": output.final_gate,
            "effective_final_gate": output.effective_final_gate,
            "next_action": output.next_action,
            "side_effect_simulation": output.side_effect_simulation,
        })),
    ))
}

#[derive(serde::Deserialize)]
pub struct PrepareWorktreeRequest {
    pub iteration: i32,
}

/// GET /api/automation-candidates/{card_id}/automation-inventory
///
/// Per-card iteration history in the `ctx.automationInventory[cardId]` shape the automation executor
/// prompt summarises (`iteration`, `status`, `metric_before`, `metric_after`, `description`).
pub async fn get_automation_inventory(
    State(state): State<AppState>,
    Path(card_id): Path<String>,
) -> AppResult<Reply> {
    let records = materializer(&state)?
        .list_iterations(&card_id)
        .await
        .map_err(database_error)?;
    Ok((
        StatusCode::OK,
        Json(json!({"card_id": card_id, "iterations": records})),
    ))
}

/// POST /api/automation-candidates/{card_id}/prepare-worktree
///
/// Creates (or returns the existing) git worktree for the iteration so the dispatched agent commits on
/// an isolated branch. Requires `metadata.program.repo_dir` on the card.
pub async fn prepare_worktree(
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(body): Json<PrepareWorktreeRequest>,
) -> AppResult<Reply> {
    let materializer = materializer(&state)?;
    match materializer
        .prepare_worktree(&card_id, body.iteration)
        .await
    {
        Ok(PrepareWorktreeOutput {
            path,
            branch,
            commit,
            created,
        }) => Ok((
            created_or_ok(created),
            Json(json!({"path": path, "branch": branch, "commit": commit, "created": created})),
        )),
        Err(error) => materializer_error_response(error),
    }
}
