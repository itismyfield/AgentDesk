use super::*;
use crate::services::routines::action::checkpoint;
use crate::services::routines::execution_mode::RunnerSpec;
use crate::services::routines::{check_window, command_runner, run_diagnostics, trigger};

pub(super) async fn detach_command_run(
    store: &RoutineStore,
    claimed: ClaimedRoutineRun,
) -> Result<Option<ClaimedRoutineRun>> {
    let Some(RunnerSpec::Command { program, args, cwd }) =
        store.run_runner(&claimed.run_id).await?
    else {
        return Ok(Some(claimed));
    };
    let store = store.clone();
    tokio::spawn(async move {
        match command_runner::execute(&store, claimed, program, args, cwd).await {
            Ok(Some(outcome)) => run_diagnostics::outcome(&store, &outcome).await,
            Ok(None) => {}
            Err(error) => tracing::warn!(error = %error, "routine command run close failed"),
        }
    });
    Ok(None)
}

pub async fn execute_claimed_script_run(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    routine_dirs: &[PathBuf],
    agent_executor: Option<&RoutineAgentExecutor>,
    claimed: ClaimedRoutineRun,
    pause_on_terminal_failure: bool,
    hook_trigger: Option<Value>,
) -> Result<Option<RoutineRunOutcome>> {
    if let Some(RunnerSpec::Command { program, args, cwd }) =
        store.run_runner(&claimed.run_id).await?
    {
        return command_runner::execute(store, claimed, program, args, cwd).await;
    }
    let script = loader.get_script(&claimed.script_ref).and_then(|script| {
        script.ok_or_else(|| anyhow::anyhow!("routine script {} is not loaded", claimed.script_ref))
    });
    if let Err(message) = validate_claimed_migrated_launchd_run(&script, &claimed, routine_dirs) {
        let result_json = Some(json!({
            "error": message, "script_ref": claimed.script_ref,
            "blocked_by": "migrated_launchd_validation",
        }));
        let closed = store
            .fail_run_and_pause_as_migration_invalid(&claimed.run_id, &message, result_json.clone())
            .await?;
        return Ok(closed.then_some(RoutineRunOutcome {
            run_id: claimed.run_id,
            routine_id: claimed.routine_id,
            script_ref: claimed.script_ref,
            action: "error".into(),
            status: "failed".into(),
            result_json,
            error: Some(message),
            fresh_context_guaranteed: false,
        }));
    }
    let from_hook = hook_trigger.is_some();
    let mut trigger = hook_trigger;
    let mut quiet_until = None;
    if !from_hook
        && let Ok(script) = &script
        && script.metadata.get("check").is_some()
    {
        let script = script.clone();
        let clock_override = check_window::clock_override();
        let previous_quiet_until = checkpoint::quiet_until(claimed.checkpoint.as_ref());
        match tokio::task::spawn_blocking(move || {
            let window_end = check_window::allow_check(
                &script.metadata["check"],
                clock_override.unwrap_or_else(chrono::Utc::now),
                previous_quiet_until,
            )?;
            Ok::<_, &'static str>((trigger::run_check(&script), window_end))
        })
        .await?
        {
            Ok((result, window_end)) => {
                trigger = Some(result);
                quiet_until = window_end;
            }
            Err(reason) => {
                let action = RoutineAction::validate(json!({"action": "skip", "reason": reason}))?;
                return close_action(
                    store,
                    agent_executor,
                    claimed,
                    action,
                    pause_on_terminal_failure,
                )
                .await;
            }
        }
    }
    let checkpoint = claimed
        .checkpoint
        .clone()
        .and_then(checkpoint::script_checkpoint);
    let fresh_context_guaranteed = pre_provider_fresh_context_guaranteed();
    let agent = load_tick_agent_context(store, claimed.agent_id.as_deref()).await?;
    let observations = match store
        .fetch_recent_run_observations(
            Some(&claimed.script_ref),
            MAX_OBSERVATIONS_PER_TICK,
            MAX_OBSERVATION_PAYLOAD_BYTES,
        )
        .await
    {
        Ok(observations) => observations,
        Err(error) => {
            tracing::warn!(
                error = %error,
                routine_script = %claimed.script_ref,
                "routine observation provider failed"
            );
            Vec::new()
        }
    };
    let observations =
        if crate::services::routines::legacy_body_census::applies(&claimed.script_ref) {
            vec![crate::services::routines::legacy_body_census::observation(store).await]
        } else {
            observations
        };
    let observation_count = observations.len();
    let observations = if observations.is_empty() {
        None
    } else {
        Some(observations)
    };
    let mut automation_inventory = match store
        .fetch_active_routine_automation_inventory(
            MAX_AUTOMATION_INVENTORY_ITEMS,
            MAX_AUTOMATION_INVENTORY_PAYLOAD_BYTES,
        )
        .await
    {
        Ok(inventory) => inventory,
        Err(error) => {
            tracing::warn!(
                error = %error,
                routine_script = %claimed.script_ref,
                "routine automation inventory provider failed"
            );
            Vec::new()
        }
    };
    match loader.script_refs() {
        Ok(script_refs) => merge_loaded_script_automation_inventory(
            &mut automation_inventory,
            script_refs,
            MAX_AUTOMATION_INVENTORY_ITEMS,
            MAX_AUTOMATION_INVENTORY_PAYLOAD_BYTES,
        ),
        Err(error) => {
            tracing::warn!(
                error = %error,
                routine_script = %claimed.script_ref,
                "loaded routine script inventory unavailable"
            );
        }
    }
    let automation_inventory_count = automation_inventory.len();
    let automation_inventory = if automation_inventory.is_empty() {
        None
    } else {
        Some(automation_inventory)
    };
    run_diagnostics::inputs(
        store,
        &claimed,
        observation_count,
        automation_inventory_count,
        checkpoint.as_ref(),
        trigger.as_ref(),
    )
    .await;
    let context = RoutineTickContext {
        routine: RoutineTickRoutine {
            id: claimed.routine_id.clone(),
            agent_id: claimed.agent_id.clone(),
            script_ref: claimed.script_ref.clone(),
            name: claimed.name.clone(),
            execution_strategy: claimed.execution_strategy.clone(),
            fresh_context_guaranteed,
        },
        run: RoutineTickRun {
            id: claimed.run_id.clone(),
            lease_expires_at: claimed.lease_expires_at,
        },
        agent,
        checkpoint,
        trigger,
        now: check_window::clock_override().unwrap_or_else(chrono::Utc::now),
        observations,
        automation_inventory,
        limits: ObservationLimits::default(),
    };

    store.heartbeat_run(&claimed.run_id).await?;
    let action = script.and_then(|script| {
        if from_hook && script.metadata["hook"].as_bool() != Some(true) {
            return RoutineAction::validate(
                json!({"action": "skip", "reason": "hook_not_declared"}),
            );
        }
        loader.execute_loaded_tick(&script, context)
    });
    let mut action = match action {
        Ok(action) => action,
        Err(error) => {
            let diagnostic = error.to_string();
            let (public_reason, result_json) =
                public_tick_failure(&diagnostic, &claimed.script_ref);
            tracing::error!(
                routine_run_id = %claimed.run_id,
                routine_script = %claimed.script_ref,
                error = %diagnostic,
                "routine tick evaluation failed"
            );
            let closed = if terminal_failure_should_pause(pause_on_terminal_failure) {
                store
                    .fail_run_and_pause_routine(
                        &claimed.run_id,
                        &public_reason,
                        result_json.clone(),
                    )
                    .await?
            } else {
                store
                    .fail_run(&claimed.run_id, &public_reason, result_json.clone(), None)
                    .await?
            };
            if !closed {
                return Ok(None);
            }
            return Ok(Some(RoutineRunOutcome {
                run_id: claimed.run_id,
                routine_id: claimed.routine_id,
                script_ref: claimed.script_ref,
                action: "error".to_string(),
                status: "failed".to_string(),
                result_json,
                error: Some(public_reason),
                fresh_context_guaranteed: pre_provider_fresh_context_guaranteed(),
            }));
        }
    };
    run_diagnostics::action(
        store,
        &claimed,
        action.action_name(),
        action_detail(&action).as_deref(),
        action_prompt(&action),
        action_has_checkpoint(&action),
    )
    .await;

    check_window::stage_agent_checkpoint(&mut action, quiet_until);
    close_action(
        store,
        agent_executor,
        claimed,
        action,
        pause_on_terminal_failure,
    )
    .await
}

pub(super) fn validate_claimed_migrated_launchd_run(
    script: &Result<super::super::loader::LoadedRoutineScript>,
    claimed: &ClaimedRoutineRun,
    dirs: &[PathBuf],
) -> Result<(), String> {
    if !is_migrated_launchd_script_ref(&claimed.script_ref) {
        return Ok(());
    }
    let script = script.as_ref().map_err(ToString::to_string)?;
    let root = script.root();
    let qualified = root.canonicalize().ok().is_some_and(|root| {
        dirs.iter()
            .any(|dir| dir.canonicalize().is_ok_and(|dir| dir == root))
    });
    if !qualified {
        return Err(format!(
            "migrated routine {} is not in a configured root",
            claimed.script_ref
        ));
    }
    validate_migrated_launchd_activation(
        &claimed.script_ref,
        claimed.checkpoint.as_ref(),
        Some(&script.metadata),
        root,
    )
    .map_err(|error| error.to_string())
}
