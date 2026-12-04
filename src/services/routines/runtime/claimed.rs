use super::super::{legacy_body_census, run_diagnostics};
use super::*;

pub async fn execute_claimed_script_run(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    agent_executor: Option<&RoutineAgentExecutor>,
    claimed: ClaimedRoutineRun,
    pause_on_terminal_failure: bool,
) -> Result<Option<RoutineRunOutcome>> {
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
    let observations = if legacy_body_census::applies(&claimed.script_ref) {
        vec![legacy_body_census::observation(store).await]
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
        claimed.checkpoint.as_ref(),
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
        checkpoint: claimed.checkpoint.clone(),
        now: chrono::Utc::now(),
        observations,
        automation_inventory,
        limits: ObservationLimits::default(),
    };

    store.heartbeat_run(&claimed.run_id).await?;
    let action = match loader.execute_tick(&claimed.script_ref, context) {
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

    close_action(
        store,
        agent_executor,
        claimed,
        action,
        pause_on_terminal_failure,
    )
    .await
}
