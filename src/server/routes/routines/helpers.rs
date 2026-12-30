use std::sync::Arc;

use axum::http::StatusCode;

use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::chat::status::routine_ports::{
    RoutineTarget, build_routine_discord_logger, routine_bot_http_port, routine_target,
};
use crate::services::routines::discord_log::RoutineDiscordLogStatus;
use crate::services::routines::discord_port::RoutineBotHttpPort;
use crate::services::routines::provider_choice::ProviderChoice;
use crate::services::routines::runtime::RoutineRunOutcome;
use crate::services::routines::store::RunPlacement;
use crate::services::routines::{
    RoutineDiscordLogger, RoutineRequestError, Routines, validate_routine_runtime_config,
};
use crate::utils::api::clamp_api_limit;

use super::super::AppState;

pub(super) fn ensure_routine_runtime_runnable(
    config: &crate::config::RoutinesConfig,
) -> AppResult<()> {
    if !config.enabled {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "routines are disabled by config",
        ));
    }
    if let Err(error) = validate_routine_runtime_config(config) {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            format!("routine runtime is not runnable: {}", error.message()),
        ));
    }
    Ok(())
}

pub(super) fn routine_pool(state: &AppState) -> AppResult<Arc<sqlx::PgPool>> {
    state.pg_pool.clone().map(Arc::new).ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable; routines require postgresql",
        )
    })
}

pub(super) fn routines(state: &AppState) -> AppResult<Routines<'_>> {
    Ok(Routines::new(
        routine_pool(state)?,
        &state.config.routines,
        routine_bot_http(state),
        state.cluster_instance_id.as_deref(),
    ))
}

#[cfg(test)]
pub(super) fn routine_store(
    state: &AppState,
) -> AppResult<crate::services::routines::RoutineStore> {
    Ok(routines(state)?.store().clone())
}

pub(super) fn check_here(
    state: &AppState,
) -> impl AsyncFnOnce(Option<&str>, Option<&str>, &ProviderChoice) -> anyhow::Result<bool> {
    async move |agent: Option<&str>, mode: Option<&str>, choice: &ProviderChoice| {
        if !state.config.cluster.enabled {
            return Ok(true);
        }
        let pool = routine_pool(state)?;
        let target =
            routine_target(&pool, state.health_registry.as_deref(), agent, mode, choice).await?;
        let here = state.cluster_instance_id.as_deref().unwrap_or_default();
        Ok(matches!(target, RoutineTarget::Node(id) if !id.is_empty() && id == here))
    }
}

pub(super) async fn run_target(
    state: &AppState,
    pool: &sqlx::PgPool,
    placement: &RunPlacement,
    local: &str,
) -> anyhow::Result<Result<String, &'static str>> {
    let target = routine_target(
        pool,
        state.health_registry.as_deref(),
        placement.agent_id.as_deref(),
        placement.execution_mode.as_deref(),
        &placement.choice,
    )
    .await?;
    Ok(match target {
        RoutineTarget::CallerDefault => Ok(local.to_owned()),
        RoutineTarget::Node(node) if !node.trim().is_empty() => Ok(node),
        RoutineTarget::Node(_) => Err("empty_execution_target"),
        RoutineTarget::Unavailable(reason) => Err(reason),
    })
}

pub(super) fn routine_bot_http(state: &AppState) -> Option<&dyn RoutineBotHttpPort> {
    routine_bot_http_port(state.health_registry.as_deref())
}

pub(super) fn routine_discord_logger(state: &AppState) -> AppResult<RoutineDiscordLogger> {
    Ok(build_routine_discord_logger(
        routine_pool(state)?,
        state.health_registry.clone(),
    ))
}

pub(super) async fn log_run(
    state: &AppState,
    routines: &Routines<'_>,
    outcome: &RoutineRunOutcome,
) -> AppResult<RoutineDiscordLogStatus> {
    let logger = routine_discord_logger(state)?;
    let discord_log = logger.log_run_outcome(routines.store(), outcome).await;
    let threshold = state.config.routines.max_consecutive_failures;
    logger
        .alert_consecutive_failures(routines.store(), outcome, threshold)
        .await;
    Ok(discord_log)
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
        RoutineRequestError::LoaderTask(message) => AppError::internal(message),
        RoutineRequestError::ScriptRegistry(message) => {
            AppError::internal(message).with_code(ErrorCode::Config)
        }
    }
}

pub(super) fn normalize_routine_run_limit(limit: Option<i64>) -> i64 {
    const DEFAULT_LIMIT: i64 = 20;

    let requested = limit.unwrap_or(DEFAULT_LIMIT).max(0);
    let requested = usize::try_from(requested).unwrap_or(usize::MAX);
    clamp_api_limit(Some(requested)) as i64
}
