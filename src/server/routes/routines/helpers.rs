use std::path::PathBuf;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::Value;

use crate::error::{AppError, AppResult, ErrorCode};
use crate::server::routine_services;
use crate::services::discord::health::routine_ports::{
    build_routine_discord_logger, build_routine_session_controller,
};
use crate::services::routines::session_control::RoutineRuntimeReset;
use crate::services::routines::{
    RoutineAgentExecutor, RoutineDiscordLogger, RoutineScriptLoader, RoutineSessionController,
    RoutineStore, is_migrated_launchd_script_ref, validate_routine_runtime_config,
    validate_routine_schedule,
};
use crate::utils::api::clamp_api_limit;

use super::super::AppState;
use super::responses::store_error;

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

pub(super) async fn validate_migrated_launchd_for_state(
    state: &AppState,
    script_ref: &str,
    checkpoint: Option<&Value>,
) -> AppResult<()> {
    if !is_migrated_launchd_script_ref(script_ref) {
        return Ok(());
    }
    let loader = load_run_now_scripts(&state.config.routines.script_dirs()).await?;
    validate_migrated_launchd(&loader, script_ref, checkpoint)
}

pub(super) fn validate_migrated_launchd(
    loader: &RoutineScriptLoader,
    script_ref: &str,
    checkpoint: Option<&Value>,
) -> AppResult<()> {
    if !is_migrated_launchd_script_ref(script_ref) {
        return Ok(());
    }
    let script = loader
        .get_script(script_ref)
        .map_err(store_error)?
        .ok_or_else(|| {
            AppError::conflict(format!(
                "migrated routine {script_ref} is invalid: routine script not loaded"
            ))
        })?;
    crate::services::routines::validate_migrated_launchd_activation(
        script_ref,
        checkpoint,
        Some(&script.metadata),
        script.root(),
    )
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
    )
    .with_claim_node(
        state.cluster_instance_id.as_deref(),
        state.config.cluster.lease_ttl_secs,
    ))
}

pub(super) fn routine_agent_executor(state: &AppState) -> AppResult<RoutineAgentExecutor> {
    Ok(routine_services::agent_executor(
        routine_pool(state)?,
        state.health_registry.clone(),
        &state.config.routines,
    ))
}

pub(super) fn routine_discord_logger(state: &AppState) -> AppResult<RoutineDiscordLogger> {
    Ok(build_routine_discord_logger(
        routine_pool(state)?,
        state.health_registry.clone(),
    ))
}

pub(super) fn routine_session_controller(
    state: &AppState,
) -> AppResult<(RoutineSessionController, Option<&dyn RoutineRuntimeReset>)> {
    let runtime_reset = state
        .health_registry
        .as_deref()
        .map(|registry| registry as &dyn RoutineRuntimeReset);
    let controller =
        build_routine_session_controller(routine_pool(state)?, state.health_registry.clone());
    Ok((controller, runtime_reset))
}

pub(super) fn fallback_name(script_ref: &str) -> String {
    std::path::Path::new(script_ref)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

pub(super) fn initial_attach_status(script_ref: &str) -> &'static str {
    if is_migrated_launchd_script_ref(script_ref) {
        "paused"
    } else {
        "enabled"
    }
}

pub(super) fn normalize_script_ref(script_ref: &str) -> AppResult<String> {
    let normalized = script_ref.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err(AppError::bad_request("script_ref is required"));
    }
    Ok(normalized)
}

pub(super) fn validate_execution_strategy_request(strategy: &str) -> AppResult<()> {
    match strategy {
        "fresh" | "persistent" => Ok(()),
        other => Err(AppError::bad_request(format!(
            "unsupported routine execution_strategy '{other}'; expected fresh or persistent"
        ))),
    }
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

pub(super) fn validate_timeout_request(timeout_secs: Option<i32>) -> AppResult<()> {
    if matches!(timeout_secs, Some(value) if value <= 0) {
        return Err(AppError::bad_request(
            "routine timeout_secs must be greater than zero",
        ));
    }
    Ok(())
}

pub(super) fn validate_max_retries_request(max_retries: Option<i32>) -> AppResult<()> {
    if matches!(max_retries, Some(value) if value < 0) {
        return Err(AppError::bad_request(
            "routine max_retries must be greater than or equal to zero",
        ));
    }
    Ok(())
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
    use super::{
        RoutineScriptLoader, initial_attach_status, normalize_routine_run_limit,
        validate_migrated_launchd,
    };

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

    #[test]
    fn migrated_attach_resume_validation_uses_the_selected_operator_root() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("default");
        let selected = temp.path().join("operator");
        std::fs::create_dir(&base).unwrap();
        std::fs::create_dir_all(selected.join("migrated-launchd")).unwrap();
        let script = selected.join("migrated-launchd/weekly.js");
        std::fs::write(
            &script,
            r#"agentdesk.routines.register({
            name: "Operator maintenance",
            metadata: { portable: { entrypoint: "maintenance.sh" } },
            tick: () => ({ action: "complete", result: true })
        });"#,
        )
        .unwrap();
        std::fs::write(base.join("maintenance.sh"), "").unwrap();

        let loader = RoutineScriptLoader::new().unwrap();
        let reference = loader.load_script(&selected, &script).unwrap();
        let error = validate_migrated_launchd(&loader, &reference, None).unwrap_err();
        assert_eq!(error.status(), axum::http::StatusCode::CONFLICT);
        std::fs::write(selected.join("maintenance.sh"), "").unwrap();
        validate_migrated_launchd(&loader, &reference, None).unwrap();
        assert_eq!(initial_attach_status(&reference), "paused");
    }

    #[test]
    fn migrated_launchd_attach_defaults_to_paused() {
        assert_eq!(
            initial_attach_status("migrated-launchd/memory-merge.js"),
            "paused"
        );
        assert_eq!(
            initial_attach_status("migrated-launchd/queue-stability-batch.js"),
            "paused"
        );
        assert_eq!(
            initial_attach_status("monitoring/automation-candidate-detector.js"),
            "enabled"
        );
    }
}
