use super::*;
use crate::services::routines::action::checkpoint;
use crate::services::routines::{check_window, run_diagnostics, trigger};

pub async fn execute_claimed_script_run(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    claimed: ClaimedRoutineRun,
    pause_on_terminal_failure: bool,
    hook_trigger: Option<Value>,
) -> Result<Option<RoutineRunOutcome>> {
    let spec = store.run_spec(&claimed.run_id).await?;
    let (has_runner, wake, has_deadline) = RoutineStore::run_script_flags(&spec, &claimed);
    if spec["one_shot"] == true
        && let Some(outcome) = store.recover_once(&claimed, bot_http).await?
    {
        return Ok(Some(outcome));
    }
    if has_deadline && store.expire_run_if_due(&claimed.run_id).await? {
        return Ok(Some(expired_outcome(claimed)));
    }
    let state: Value =
        sqlx::query_scalar("SELECT COALESCE(runner->'$adk','{}'::jsonb) FROM routines WHERE id=$1")
            .bind(&claimed.routine_id)
            .fetch_one(store.pool())
            .await?;
    if wake && has_runner && claimed.script_ref.starts_with("builtin/watch-") {
        let action = crate::services::routines::builtin_check::evaluate(
            &claimed.script_ref,
            &claimed.name,
            state,
        )
        .await;
        return finish_tick(
            store,
            bot_http,
            claimed,
            pause_on_terminal_failure,
            has_deadline,
            action,
            None,
        )
        .await;
    }
    let mut script = if has_runner {
        loader.get_script(&claimed.script_ref).and_then(|script| {
            script.ok_or_else(|| {
                anyhow::anyhow!("routine script {} is not loaded", claimed.script_ref)
            })
        })
    } else {
        Err(anyhow::anyhow!(
            "unsupported routine runner or delivery target"
        ))
    };
    if script.as_ref().is_ok_and(|script| {
        crate::services::routines::loader::declares_wake(&script.metadata) != wake
    }) {
        script = Err(anyhow::anyhow!(
            "wake check declaration and routine definition do not match"
        ));
    }
    if wake {
        if !store.heartbeat_run(&claimed.run_id).await? {
            return Ok(None);
        }
        let action = match script {
            Ok(loaded) => {
                tokio::task::spawn_blocking(move || {
                    trigger::wake_action(&loaded, state.get("check_input"))
                })
                .await?
            }
            Err(error) => Err(error),
        };
        return finish_tick(
            store,
            bot_http,
            claimed,
            pause_on_terminal_failure,
            has_deadline,
            action,
            None,
        )
        .await;
    }
    let from_hook = hook_trigger.is_some();
    let mut trigger = match (claimed.screen_generation, hook_trigger) {
        (Some(generation), _) => Some(
            json!({"source": "human_gate", "type": "screen", "outcome": "done", "generation": generation}),
        ),
        (_, Some(trigger)) => Some(trigger),
        _ => store.decision_answer(&claimed.run_id).await?,
    };
    let mut quiet_until = claimed
        .screen_generation
        .and_then(|_| checkpoint::quiet_until(claimed.checkpoint.as_ref()));
    if trigger.is_none()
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
            Ok::<_, &'static str>((
                trigger::run_check(&script, state.get("check_input")),
                window_end,
            ))
        })
        .await?
        {
            Ok((result, window_end)) => {
                trigger = Some(result);
                quiet_until = window_end;
            }
            Err(reason) => {
                let action = RoutineAction::validate(json!({"action": "skip", "reason": reason}))?;
                return close_action(store, bot_http, claimed, action, pause_on_terminal_failure)
                    .await;
            }
        }
    }
    let checkpoint = claimed
        .checkpoint
        .clone()
        .and_then(checkpoint::script_checkpoint);
    let agent = load_tick_agent_context(store, claimed.agent_id.as_deref()).await?;
    let observations = if script.as_ref().is_ok_and(|s| s.needs_observations) {
        match store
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
        }
    } else {
        Vec::new()
    };
    let observation_count = observations.len();
    let observations = (!observations.is_empty()).then_some(observations);
    let automation_inventory = if script.as_ref().is_ok_and(|s| s.needs_inventory) {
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
        automation_inventory
    } else {
        Vec::new()
    };
    let automation_inventory_count = automation_inventory.len();
    let automation_inventory = (!automation_inventory.is_empty()).then_some(automation_inventory);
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

    if !store.heartbeat_run(&claimed.run_id).await? {
        return Ok(None);
    }
    let action = script.and_then(|script| {
        if from_hook && script.metadata["hook"].as_bool() != Some(true) {
            return RoutineAction::validate(
                json!({"action": "skip", "reason": "hook_not_declared"}),
            );
        }
        loader.execute_loaded_tick(&script, context)
    });
    finish_tick(
        store,
        bot_http,
        claimed,
        pause_on_terminal_failure,
        has_deadline,
        action,
        quiet_until,
    )
    .await
}
async fn finish_tick(
    store: &RoutineStore,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    claimed: ClaimedRoutineRun,
    pause_on_terminal_failure: bool,
    has_deadline: bool,
    action: Result<RoutineAction>,
    quiet_until: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Option<RoutineRunOutcome>> {
    if has_deadline && store.expire_run_if_due(&claimed.run_id).await? {
        return Ok(Some(expired_outcome(claimed)));
    }
    let mut action = match action {
        Ok(action) => action,
        Err(error) => {
            return fail_tick(store, claimed, error, pause_on_terminal_failure).await;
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
    close_action(store, bot_http, claimed, action, pause_on_terminal_failure).await
}

pub(super) async fn fail_tick(
    store: &RoutineStore,
    claimed: ClaimedRoutineRun,
    error: anyhow::Error,
    pause_on_terminal_failure: bool,
) -> Result<Option<RoutineRunOutcome>> {
    let diagnostic = error.to_string();
    let (public_reason, result_json) = public_tick_failure(&diagnostic, &claimed.script_ref);
    tracing::error!(
        routine_run_id = %claimed.run_id,
        routine_script = %claimed.script_ref,
        error = %diagnostic,
        "routine tick evaluation failed"
    );
    use crate::services::routines::store::CloseOutcome;
    let pause = terminal_failure_should_pause(pause_on_terminal_failure);
    match store
        .fail_claimed_run(
            &claimed.run_id,
            &public_reason,
            result_json.clone(),
            pause,
            None,
        )
        .await?
    {
        CloseOutcome::Expired => return Ok(Some(expired_outcome(claimed))),
        CloseOutcome::Unchanged => return Ok(None),
        CloseOutcome::Closed => {}
    }
    Ok(Some(RoutineRunOutcome {
        run_id: claimed.run_id,
        routine_id: claimed.routine_id,
        script_ref: claimed.script_ref,
        action: "error".to_string(),
        status: "failed".to_string(),
        result_json,
        error: Some(public_reason),
    }))
}
