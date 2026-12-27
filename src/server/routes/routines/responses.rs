use serde_json::{Value, json};

use crate::config::RoutinesConfig;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::routines::RoutineScriptLoader;
use crate::services::routines::RoutineStore;
use crate::services::routines::store::RoutineRecord;
use crate::services::routines::{
    RoutineRequestError, definition_failure, missing_routine, store_failure,
};
use axum::http::StatusCode;

pub(super) async fn routine_view(
    config: &RoutinesConfig,
    store: &RoutineStore,
    routine: RoutineRecord,
) -> AppResult<Value> {
    let execution = store
        .load_execution_definitions(std::slice::from_ref(&routine.id))
        .await
        .map_err(store_error)?
        .remove(&routine.id)
        .map(|row| row.projection());
    let loader = RoutineScriptLoader::new_shared(&config.script_dirs()).ok();
    let mut view = json!(public_record(config, loader.as_ref(), routine));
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
    description: Option<String>,
    script_description: Option<String>,
    is_test: bool,
    schedule_timezone: String,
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
    source_message_url: Option<String>,
    wake_on_check: bool,
    one_shot: bool,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

fn script_description(loader: &RoutineScriptLoader, script_ref: &str) -> Option<String> {
    let key = crate::services::routines::script_refs::normalize_script_ref(script_ref)?;
    let script = loader.get_script(&key).ok()??;
    let text = script.metadata.get("description")?.as_str()?.trim();
    (!text.contains(['\r', '\n', '\u{2028}', '\u{2029}'])
        && text.chars().any(|ch| ('가'..='힣').contains(&ch)))
    .then(|| text.to_string())
}

pub(super) fn public_record(
    config: &RoutinesConfig,
    loader: Option<&RoutineScriptLoader>,
    routine: RoutineRecord,
) -> PublicRoutineRecord {
    PublicRoutineRecord {
        id: routine.id,
        agent_id: routine.agent_id,
        script_description: loader
            .and_then(|loader| script_description(loader, routine.script_ref.as_deref()?)),
        description: routine.description,
        is_test: routine.is_test,
        schedule_timezone: config.default_timezone.clone(),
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
        source_message_url: routine.source_message_url,
        wake_on_check: routine.wake_on_check,
        one_shot: routine.one_shot,
        expires_at: routine.expires_at,
        created_at: routine.created_at,
        updated_at: routine.updated_at,
    }
}

pub(super) fn request_error(error: RoutineRequestError) -> AppError {
    match error {
        RoutineRequestError::Invalid(message) => AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Validation,
            message,
        ),
        RoutineRequestError::BadRequest(message) => AppError::bad_request(message),
        RoutineRequestError::Conflict(message) => AppError::conflict(message),
        RoutineRequestError::Database(message) => AppError::database(message),
        RoutineRequestError::Missing(message) => AppError::not_found(message),
    }
}

pub(super) fn definition_store_error(error: anyhow::Error) -> AppError {
    request_error(definition_failure(error))
}

pub(super) fn store_error(error: anyhow::Error) -> AppError {
    request_error(store_failure(error))
}

pub(super) fn missing(status: &str, routine_id: &str) -> AppError {
    request_error(missing_routine(status, routine_id))
}
