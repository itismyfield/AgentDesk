use axum::http::StatusCode;
use serde_json::{Value, json};

use super::super::respond::{Reply, ok};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::routines::execution_mode::is_definition_constraint_violation;
use crate::services::routines::store::RoutineRecord;
use crate::services::routines::{
    DeleteRoutineResult, RoutineStore, is_resume_routine_requires_next_due_at,
};

pub(super) fn delete_routine_response(
    routine_id: &str,
    result: DeleteRoutineResult,
) -> AppResult<Reply> {
    match result {
        DeleteRoutineResult::Deleted {
            run_history_deleted,
            ..
        } => Ok(ok(json!({
            "ok": true,
            "routine_id": routine_id,
            "run_history_deleted": run_history_deleted,
        }))),
        DeleteRoutineResult::NotFound { .. } => Err(AppError::not_found(format!(
            "routine {routine_id} not found"
        ))),
        DeleteRoutineResult::NotDetached { status, .. } => Err(AppError::conflict(format!(
            "routine {routine_id} must be detached before delete; current status is {status}"
        ))),
        DeleteRoutineResult::InFlight { .. } => Err(AppError::conflict(format!(
            "routine {routine_id} has an in-flight run and cannot be deleted"
        ))),
        DeleteRoutineResult::Forbidden {
            owner,
            caller_agent_id,
        } => Err(AppError::new(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            format!(
                "routine {routine_id} belongs to agent {owner}; {}",
                caller_agent_id.map_or_else(
                    || "caller agent scope could not be resolved".to_string(),
                    |caller| format!("caller agent {caller} cannot delete it")
                )
            ),
        )),
    }
}

pub(super) fn unprocessable(message: String) -> AppError {
    AppError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::Validation,
        message,
    )
}

/// A concurrent writer can still trip the definition CHECKs after the API checks passed.
pub(super) fn definition_store_error(error: anyhow::Error) -> AppError {
    if is_definition_constraint_violation(&error) {
        return AppError::conflict(error.to_string());
    }
    store_error(error)
}

/// A routine record with its explicit/effective execution definition beside it.
pub(super) async fn routine_view(store: &RoutineStore, routine: RoutineRecord) -> AppResult<Value> {
    let execution = store
        .load_execution_definitions(std::slice::from_ref(&routine.id))
        .await
        .map_err(store_error)?
        .remove(&routine.id)
        .map(|row| row.projection());
    let mut view = json!(public_record(routine));
    if let (Some(object), Some(execution)) = (view.as_object_mut(), execution)
        && let Value::Object(fields) = json!(execution)
    {
        object.extend(fields);
    }
    Ok(view)
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct PublicRoutineRecord {
    id: String,
    agent_id: Option<String>,
    script_ref: Option<String>,
    name: String,
    status: String,
    schedule: Option<String>,
    next_due_at: Option<chrono::DateTime<chrono::Utc>>,
    last_run_at: Option<chrono::DateTime<chrono::Utc>>,
    last_result: Option<String>,
    checkpoint: Option<Value>,
    discord_thread_id: Option<String>,
    in_flight_run_id: Option<String>,
    pause_reason: Option<String>,
    post_prompt: bool,
    wake_on_check: bool,
    one_shot: bool,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

pub(super) fn public_record(routine: RoutineRecord) -> PublicRoutineRecord {
    PublicRoutineRecord {
        id: routine.id,
        agent_id: routine.agent_id,
        script_ref: routine.script_ref,
        name: routine.name,
        status: routine.status,
        schedule: routine.schedule,
        next_due_at: routine.next_due_at,
        last_run_at: routine.last_run_at,
        last_result: routine.last_result,
        checkpoint: routine.checkpoint,
        discord_thread_id: routine.discord_thread_id,
        in_flight_run_id: routine.in_flight_run_id,
        pause_reason: routine.pause_reason,
        post_prompt: routine.post_prompt,
        wake_on_check: routine.wake_on_check,
        one_shot: routine.one_shot,
        expires_at: routine.expires_at,
        created_at: routine.created_at,
        updated_at: routine.updated_at,
    }
}

pub(super) fn store_error(error: anyhow::Error) -> AppError {
    if is_resume_routine_requires_next_due_at(&error) {
        return AppError::conflict(error.to_string());
    }
    AppError::database(error.to_string())
}
