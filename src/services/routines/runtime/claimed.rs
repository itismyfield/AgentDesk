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
    let once = spec["one_shot"] == true;
    let seq = match crate::services::routines::execution_mode::next_sequence(
        &claimed.script_ref,
        once,
        claimed.checkpoint.as_ref(),
    ) {
        Ok(seq) => seq,
        Err(error) => return fail_tick(store, claimed, error, pause_on_terminal_failure).await,
    };
    if (once || seq.is_some())
        && let Some(outcome) = store.recover_input(&claimed, bot_http, seq).await?
    {
        return Ok(Some(outcome));
    }
    if has_deadline && store.expire_run_if_due(&claimed.run_id).await? {
        return Ok(Some(expired_outcome(claimed)));
    }
    let finish_tick = |claimed: ClaimedRoutineRun, action: Result<RoutineAction>, quiet_until| async move {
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
    };

    let state = store.check_state(&claimed.routine_id).await?;
    if has_runner && crate::services::routines::builtin_check::recognizes(&claimed.script_ref) {
        let action = crate::services::routines::builtin_check::evaluate(
            &claimed.script_ref,
            &claimed.name,
            state,
            claimed.checkpoint.as_ref(),
            seq,
        )
        .await;
        return finish_tick(claimed, action, None).await;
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
        script = Err(trigger::WakeFailure("wake check declaration mismatch".into(), false).into());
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
        return finish_tick(claimed, action, None).await;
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
    let mut observations = Vec::new();
    let mut automation_inventory = Vec::new();
    if let Ok(script) = &script {
        let warn = |error: anyhow::Error, message: &str| {
            tracing::warn!(error = %error, routine_script = %claimed.script_ref, "{message}");
        };
        if script.needs_observations {
            match store
                .fetch_recent_run_observations(
                    Some(&claimed.script_ref),
                    MAX_OBSERVATIONS_PER_TICK,
                    MAX_OBSERVATION_PAYLOAD_BYTES,
                )
                .await
            {
                Ok(items) => observations = items,
                Err(error) => warn(error, "routine observation provider failed"),
            }
        }
        if script.needs_inventory {
            match store
                .fetch_active_routine_automation_inventory(
                    MAX_AUTOMATION_INVENTORY_ITEMS,
                    MAX_AUTOMATION_INVENTORY_PAYLOAD_BYTES,
                )
                .await
            {
                Ok(items) => automation_inventory = items,
                Err(error) => warn(error, "routine automation inventory provider failed"),
            }
            match loader.inventory_refs(crate::services::routines::builtin_check::available()) {
                Ok(script_refs) => merge_loaded_script_automation_inventory(
                    &mut automation_inventory,
                    script_refs,
                    MAX_AUTOMATION_INVENTORY_ITEMS,
                    MAX_AUTOMATION_INVENTORY_PAYLOAD_BYTES,
                ),
                Err(error) => warn(error, "loaded routine script inventory unavailable"),
            }
        }
    }
    run_diagnostics::inputs(
        store,
        &claimed,
        observations.len(),
        automation_inventory.len(),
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
        observations: (!observations.is_empty()).then_some(observations),
        automation_inventory: (!automation_inventory.is_empty()).then_some(automation_inventory),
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
    finish_tick(claimed, action, quiet_until).await
}

pub(super) async fn fail_tick(
    store: &RoutineStore,
    claimed: ClaimedRoutineRun,
    error: anyhow::Error,
    pause_on_terminal_failure: bool,
) -> Result<Option<RoutineRunOutcome>> {
    let wake = error.downcast_ref::<trigger::WakeFailure>();
    let public_reason = wake.map_or(ROUTINE_TICK_ERROR_PUBLIC_REASON, |e| e.0.as_str());
    let result_json = Some(json!({
        "error": public_reason,
        "reason": wake.map(|_| public_reason),
        "diagnostic_class": public_reason,
        "script_ref": claimed.script_ref,
    }));
    if wake.is_some_and(|trigger::WakeFailure(_, timed_out)| *timed_out) {
        tracing::warn!(
            routine_run_id = %claimed.run_id,
            routine_script = %claimed.script_ref,
            error = %error,
            "routine tick evaluation failed"
        );
    } else {
        tracing::error!(
            routine_run_id = %claimed.run_id,
            routine_script = %claimed.script_ref,
            error = %error,
            "routine tick evaluation failed"
        );
    }
    match store
        .fail_claimed_run(
            &claimed.run_id,
            public_reason,
            result_json.clone(),
            pause_on_terminal_failure,
            None,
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
        error: Some(public_reason.to_owned()),
    }))
}

use crate::services::platform::resolve_self_instance_id_without_config as node;
use crate::services::routines::store::CloseOutcome;
use anyhow::anyhow;

impl RoutineStore {
    pub async fn local_watch_receipt(
        &self,
        run: &str,
        bot: &dyn RoutineBotHttpPort,
    ) -> Result<bool> {
        let spec = self.run_spec(run).await?;
        anyhow::ensure!(spec["node"] == node(), "wrong watch node");
        let provider = spec["input_provider"]
            .as_str()
            .ok_or_else(|| anyhow!("missing provider"))?;
        let channel = spec["input_thread_id"]
            .as_u64()
            .or_else(|| spec["input_channel_id"].as_u64())
            .ok_or_else(|| anyhow!("missing channel"))?;
        let origin = spec["input_origin"]
            .as_str()
            .ok_or_else(|| anyhow!("missing origin"))?;
        bot.previous_input(self.pool(), provider, channel, origin)
            .await
    }

    async fn previous_receipt(
        &self,
        run: &str,
        owner: &str,
        bot: Option<&dyn RoutineBotHttpPort>,
    ) -> Result<bool> {
        if owner == node() {
            return self
                .local_watch_receipt(run, bot.ok_or_else(|| anyhow!("input unavailable"))?)
                .await;
        }
        let path = format!("/api/routines/runs/{run}/receipt");
        crate::services::routines::discord_port::forward_receipt(self.pool(), owner, &path).await
    }

    pub(in crate::services::routines) async fn recover_input(
        &self,
        claimed: &ClaimedRoutineRun,
        bot: Option<&dyn RoutineBotHttpPort>,
        seq: Option<u64>,
    ) -> Result<Option<RoutineRunOutcome>> {
        let origin = super::super::store::routine_input_origin(
            &claimed.routine_id,
            &claimed.run_id,
            seq.is_none(),
            seq,
        );
        let Some((run, mut location)) = self.interrupted_input(claimed, &origin).await? else {
            return Ok(None);
        };
        let receipt = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let owner = location["node"]
                .as_str()
                .ok_or_else(|| anyhow!("missing watch node"))?;
            if seq.is_some() {
                crate::db::postgres::PooledAdvisoryLock::acquire(
                    self.pool(),
                    super::super::store::INPUT_LOCK,
                    &origin,
                )
                .await?
                .unlock()
                .await?;
            }
            self.previous_receipt(&run, owner, bot).await
        })
        .await;
        let (action, status, result) = match receipt {
            Ok(Ok(false)) => {
                if seq.is_some() {
                    self.confirmed_input_absent(&run).await?;
                }
                return Ok(None);
            }
            Ok(Ok(true)) => {
                let mut result = json!({"reason":"input_enqueued","recovered_run":run});
                if let Some(tracking) = location.get("answer_tracking") {
                    result["answer_tracking"] = tracking.clone();
                    result["answer_state"] = json!("pending");
                    result["start_status"] = json!("recovered");
                    result["completion_evidence"] = json!("input_enqueued");
                    result["agent_id"] = tracking["agent"].clone();
                    result["provider"] = tracking["provider"].clone();
                    if tracking["channel"] != tracking["parent"] {
                        result["input_thread_id"] = tracking["channel"].clone();
                    }
                }
                if !self.claim_agent_input(&claimed.run_id).await? {
                    let rejected = self.reject_input(claimed, false).await?;
                    anyhow::ensure!(rejected.is_some(), "lost recovery claim");
                    return Ok(rejected);
                }
                let ai = location
                    .as_object_mut()
                    .and_then(|location| location.remove("ai"));
                if let Some(ai) = ai {
                    self.pin_run_ai(&claimed.run_id, &serde_json::from_value(ai)?)
                        .await?;
                }
                let next = location.get("watch_checkpoint").cloned();
                if let Some(seq) = seq {
                    anyhow::ensure!(
                        next.as_ref().and_then(|v| v["seq"].as_u64()) == Some(seq),
                        "invalid interrupted watch checkpoint"
                    );
                    self.pin_input(claimed, location).await?;
                }
                let closed = self
                    .complete_agent_input(&claimed.run_id, result.clone(), next, None)
                    .await?;
                anyhow::ensure!(closed == CloseOutcome::Closed, "lost recovery claim");
                ("agent", "succeeded", result)
            }
            _ => {
                let result = json!({"reason":"delivery_unconfirmed"});
                let closed = self
                    .skip_input(claimed, false, "delivery_unconfirmed", false)
                    .await?;
                match closed {
                    CloseOutcome::Closed => ("skip", "skipped", result),
                    CloseOutcome::Expired => ("skip", "skipped", json!({"reason":"expired"})),
                    CloseOutcome::Unchanged => anyhow::bail!("lost recovery claim"),
                }
            }
        };
        Ok(Some(outcome(claimed, action, status, result)))
    }

    pub(in crate::services::routines) async fn reject_input(
        &self,
        claimed: &ClaimedRoutineRun,
        reserved: bool,
    ) -> Result<Option<RoutineRunOutcome>> {
        let mut result = json!({"reason":"stopped"});
        match self.skip_input(claimed, reserved, "stopped", true).await? {
            CloseOutcome::Unchanged => return Ok(None),
            CloseOutcome::Expired => result["reason"] = json!("expired"),
            CloseOutcome::Closed => {}
        }
        Ok(Some(outcome(claimed, "skip", "skipped", result)))
    }
}

fn outcome(
    claimed: &ClaimedRoutineRun,
    action: &str,
    status: &str,
    result: Value,
) -> RoutineRunOutcome {
    RoutineRunOutcome {
        run_id: claimed.run_id.clone(),
        routine_id: claimed.routine_id.clone(),
        script_ref: claimed.script_ref.clone(),
        action: action.into(),
        status: status.into(),
        result_json: Some(result),
        error: None,
    }
}
