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
    validate_routine_schedule,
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
    Ok(RoutineStore::new_with_timezone_and_checkpoint_limit(
        routine_pool(state)?,
        state.config.routines.default_timezone.clone(),
        state.config.routines.max_checkpoint_bytes,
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

pub(super) fn fallback_name(script_ref: &str) -> String {
    std::path::Path::new(script_ref)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

pub(super) fn normalize_script_ref(script_ref: &str) -> AppResult<String> {
    let normalized = script_ref.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err(AppError::bad_request("script_ref is required"));
    }
    Ok(normalized)
}

pub(super) fn validate_run_status_filter(status: &str) -> AppResult<()> {
    match status {
        "running" | "succeeded" | "failed" | "skipped" | "paused" | "interrupted" => Ok(()),
        other => Err(AppError::bad_request(format!(
            "unsupported routine run status '{other}'"
        ))),
    }
}

/// Applies the public routine-run paging policy before store-level clamping.
pub(super) fn normalize_routine_run_limit(limit: Option<i64>) -> i64 {
    const DEFAULT_LIMIT: i64 = 20;

    let requested = limit.unwrap_or(DEFAULT_LIMIT).max(0);
    let requested = usize::try_from(requested).unwrap_or(usize::MAX);
    clamp_api_limit(Some(requested)) as i64
}

pub(super) fn validate_schedule_request(schedule: Option<&str>) -> AppResult<()> {
    let Some(schedule) = schedule else {
        return Ok(());
    };
    validate_routine_schedule(schedule).map_err(|error| AppError::bad_request(error.to_string()))
}

pub(super) async fn validate_agent_id_request(
    state: &AppState,
    field_name: &str,
    agent_id: Option<&str>,
) -> AppResult<Option<String>> {
    let Some(agent_id) = agent_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let pool = routine_pool(state)?;
    match crate::db::agents::resolve_existing_agent_id_with_pg(&pool, agent_id).await {
        Some(existing) => Ok(Some(existing)),
        None => Err(AppError::bad_request(format!(
            "routine {field_name} references unknown agent '{agent_id}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_routine_run_limit;

    #[test]
    fn routine_run_limit_has_explicit_default_and_bounds() {
        assert_eq!(normalize_routine_run_limit(None), 20);
        assert_eq!(normalize_routine_run_limit(Some(i64::MIN)), 1);
        assert_eq!(normalize_routine_run_limit(Some(-1)), 1);
        assert_eq!(normalize_routine_run_limit(Some(0)), 1);
        assert_eq!(normalize_routine_run_limit(Some(1)), 1);
        assert_eq!(normalize_routine_run_limit(Some(250)), 250);
        assert_eq!(normalize_routine_run_limit(Some(2_000)), 2_000);
        assert_eq!(normalize_routine_run_limit(Some(2_001)), 2_000);
        assert_eq!(normalize_routine_run_limit(Some(i64::MAX)), 2_000);
    }
}
