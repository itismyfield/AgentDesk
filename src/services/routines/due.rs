use std::path::PathBuf;

use anyhow::Result;
use serde_json::json;

use super::run_diagnostics::{self, RunEntryPath};
use super::runtime::{RoutineRunOutcome, validate_claimed_migrated_launchd_run};
use super::{
    RoutineAgentExecutor, RoutineDiscordLogger, RoutineScriptLoader, RoutineStore,
    execute_claimed_script_run,
};

pub(crate) struct DueTickOptions<'a> {
    pub(crate) max_due_per_tick: u32,
    pub(crate) pause_on_terminal_failure: bool,
    pub(crate) instance_id: Option<&'a str>,
}

pub async fn run_due_tick(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    routine_dirs: &[PathBuf],
    agent_executor: Option<&RoutineAgentExecutor>,
    discord_logger: Option<&RoutineDiscordLogger>,
    max_due_per_tick: u32,
    pause_on_terminal_failure: bool,
) -> Result<Vec<RoutineRunOutcome>> {
    run_due_tick_with_options(
        store,
        loader,
        routine_dirs,
        agent_executor,
        discord_logger,
        DueTickOptions {
            max_due_per_tick,
            pause_on_terminal_failure,
            instance_id: None,
        },
    )
    .await
}

pub(crate) async fn run_due_tick_with_options(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    routine_dirs: &[PathBuf],
    agent_executor: Option<&RoutineAgentExecutor>,
    discord_logger: Option<&RoutineDiscordLogger>,
    DueTickOptions {
        max_due_per_tick,
        pause_on_terminal_failure,
        instance_id,
    }: DueTickOptions<'_>,
) -> Result<Vec<RoutineRunOutcome>> {
    let claimed = store.claim_due_runs(max_due_per_tick).await?;
    let mut outcomes = Vec::with_capacity(claimed.len());
    for run in claimed {
        run_diagnostics::started(store, &run, RunEntryPath::Scheduled, instance_id).await;
        if let Err(error) = validate_claimed_migrated_launchd_run(loader, &run, routine_dirs) {
            let message = error.to_string();
            tracing::warn!(
                routine_id = %run.routine_id,
                routine_script = %run.script_ref,
                error = %message,
                "routine due run blocked by migrated launchd validation"
            );
            let result_json = Some(json!({
                "error": message.as_str(),
                "script_ref": run.script_ref.as_str(),
                "blocked_by": "migrated_launchd_validation",
            }));
            let closed = store
                .fail_run_and_pause_as_migration_invalid(&run.run_id, &message, result_json.clone())
                .await?;
            if closed {
                let outcome = RoutineRunOutcome {
                    run_id: run.run_id.clone(),
                    routine_id: run.routine_id.clone(),
                    script_ref: run.script_ref.clone(),
                    action: "error".to_string(),
                    status: "failed".to_string(),
                    result_json,
                    error: Some(message),
                    fresh_context_guaranteed: false,
                };
                run_diagnostics::outcome(store, &outcome).await;
                if let Some(logger) = discord_logger {
                    logger.log_run_outcome(store, &outcome).await;
                }
                outcomes.push(outcome);
            } else {
                tracing::warn!(
                    routine_run_id = %run.run_id,
                    "routine due run validation failure could not close claimed run"
                );
            }
            continue;
        }
        match execute_claimed_script_run(
            store,
            loader,
            agent_executor,
            run,
            pause_on_terminal_failure,
        )
        .await
        {
            Ok(Some(outcome)) => {
                run_diagnostics::outcome(store, &outcome).await;
                if let Some(logger) = discord_logger {
                    logger.log_run_outcome(store, &outcome).await;
                }
                outcomes.push(outcome);
            }
            Ok(None) => {
                tracing::info!("routine due run was closed before outcome capture");
            }
            Err(error) => {
                tracing::warn!(error = %error, "routine due run failed before outcome capture");
            }
        }
    }
    Ok(outcomes)
}
