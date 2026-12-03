use axum::{Json, http::StatusCode};
use serde_json::{Value, json};

use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::routines::execution_mode::is_definition_constraint_violation;
use crate::services::routines::provider_choice;
use crate::services::routines::store::RoutineRecord;
use crate::services::routines::{
    DeleteRoutineResult, RoutineStore, is_resume_routine_requires_next_due_at,
};

pub(super) fn delete_routine_response(
    routine_id: &str,
    result: DeleteRoutineResult,
) -> AppResult<(StatusCode, Json<Value>)> {
    match result {
        DeleteRoutineResult::Deleted {
            run_history_deleted,
            ..
        } => Ok((
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "routine_id": routine_id,
                "run_history_deleted": run_history_deleted,
            })),
        )),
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
            caller_agent_id: Some(caller),
        } => Err(AppError::new(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            format!(
                "routine {routine_id} belongs to agent {owner}; caller agent {caller} cannot delete it"
            ),
        )),
        DeleteRoutineResult::Forbidden {
            owner,
            caller_agent_id: None,
        } => Err(AppError::new(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            format!(
                "routine {routine_id} belongs to agent {owner}; caller agent scope could not be resolved"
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
    let choice = store
        .load_provider_choices(std::slice::from_ref(&routine.id))
        .await
        .map_err(store_error)?
        .remove(&routine.id)
        .unwrap_or_default();
    let inherited = match routine.agent_id.as_deref() {
        Some(agent_id) => crate::db::agents::load_agent_channel_bindings_pg(store.pool(), agent_id)
            .await
            .map_err(|error| store_error(error.into()))?
            .and_then(|bindings| bindings.resolved_primary_provider_kind()),
        None => None,
    };
    let mut view = json!(routine);
    if let (Some(object), Some(execution)) = (view.as_object_mut(), execution)
        && let Value::Object(fields) = json!(execution)
    {
        object.extend(fields);
    }
    if let (Some(object), Value::Object(fields)) = (
        view.as_object_mut(),
        provider_choice::projection(&choice, inherited.as_ref()),
    ) {
        object.extend(fields);
    }
    Ok(view)
}

pub(super) fn store_error(error: anyhow::Error) -> AppError {
    if is_resume_routine_requires_next_due_at(&error) {
        return AppError::conflict(error.to_string());
    }
    AppError::internal(error.to_string()).with_code(ErrorCode::Database)
}

pub(super) fn session_control_error(error: anyhow::Error) -> AppError {
    let message = error.to_string();
    if message.contains("not found") {
        AppError::not_found(message)
    } else if message.contains("not configured")
        || message.contains("not attached")
        || message.contains("invalid")
        || message.contains("requires execution_strategy")
    {
        AppError::conflict(message)
    } else {
        AppError::internal(message)
    }
}
