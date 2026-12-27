use std::path::PathBuf;
use std::sync::Arc;

use axum::http::StatusCode;

use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::discord::health::routine_ports::{
    RoutineTarget, build_routine_discord_logger, routine_bot_http_port, routine_target,
};
use crate::services::routines::discord_port::RoutineBotHttpPort;
use crate::services::routines::{
    RoutineDiscordLogger, RoutineScriptLoader, RoutineStore, validate_routine_runtime_config,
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

pub(super) async fn load_run_now_scripts(dirs: &[PathBuf]) -> AppResult<RoutineScriptLoader> {
    let dirs = dirs.to_vec();
    tokio::task::spawn_blocking(move || {
        let loader = RoutineScriptLoader::new_shared(&dirs)?;
        loader.load_dirs(&dirs)?;
        Ok::<_, anyhow::Error>(loader)
    })
    .await
    .map_err(|error| AppError::internal(format!("routine loader task failed: {error}")))?
    .map_err(|error| {
        AppError::internal(format!("routine script registry load failed: {error}"))
            .with_code(ErrorCode::Config)
    })
}

fn routine_pool(state: &AppState) -> AppResult<Arc<sqlx::PgPool>> {
    state.pg_pool.clone().map(Arc::new).ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable; routines require postgresql",
        )
    })
}

pub(super) fn routine_store(state: &AppState) -> AppResult<RoutineStore> {
    Ok(crate::services::routines::store_from_config(
        routine_pool(state)?,
        &state.config.routines,
    ))
}

pub(super) async fn run_target(
    state: &AppState,
    store: &RoutineStore,
    placement: &crate::services::routines::store::RunPlacement,
    local: &str,
) -> anyhow::Result<Result<String, &'static str>> {
    let target = routine_target(
        store.pool(),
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

pub(super) fn normalize_routine_run_limit(limit: Option<i64>) -> i64 {
    const DEFAULT_LIMIT: i64 = 20;

    let requested = limit.unwrap_or(DEFAULT_LIMIT).max(0);
    let requested = usize::try_from(requested).unwrap_or(usize::MAX);
    clamp_api_limit(Some(requested)) as i64
}
