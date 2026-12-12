//! Create and edit routine definitions.
#[cfg(any(test, feature = "test-support"))]
use super::super::execution_mode::DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT;
use super::super::{action::without_engine_state, execution_mode::RunnerSpec};
use super::{
    ExecutionDefinition, NewRoutine, ProviderChoice, Result, RoutinePatch, RoutineRecord,
    RoutineStore, Uuid, anyhow, json, normalize_optional_text, validate_routine_schedule,
};

impl RoutineStore {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn attach_routine(&self, new_routine: NewRoutine) -> Result<RoutineRecord> {
        self.attach_routine_with_execution(new_routine, None, DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT)
            .await
    }

    /// `None` keeps the legacy null-mode contract; an explicit definition stores a fresh routine.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn attach_routine_with_execution(
        &self,
        new_routine: NewRoutine,
        execution: Option<&ExecutionDefinition>,
        headless_failure_notice_limit: i32,
    ) -> Result<RoutineRecord> {
        let choice = ProviderChoice::default();
        self.attach_routine_with_choice(
            new_routine,
            execution,
            headless_failure_notice_limit,
            &choice,
            None,
        )
        .await
    }

    pub async fn attach_routine_with_choice(
        &self,
        new_routine: NewRoutine,
        execution: Option<&ExecutionDefinition>,
        headless_failure_notice_limit: i32,
        choice: &ProviderChoice,
        hook_token_sha256: Option<&str>,
    ) -> Result<RoutineRecord> {
        self.attach_routine_with_placement(
            new_routine,
            execution,
            headless_failure_notice_limit,
            choice,
            None,
            hook_token_sha256,
        )
        .await
    }

    pub async fn attach_routine_with_placement(
        &self,
        mut new_routine: NewRoutine,
        execution: Option<&ExecutionDefinition>,
        headless_failure_notice_limit: i32,
        choice: &ProviderChoice,
        execution_node: Option<String>,
        hook_token_sha256: Option<&str>,
    ) -> Result<RoutineRecord> {
        if execution.is_some() {
            new_routine.execution_strategy = "fresh".to_string();
        }
        validate_execution_strategy(&new_routine.execution_strategy)?;
        let status = normalize_new_routine_status(new_routine.status.as_deref())?;
        let schedule = normalize_schedule(new_routine.schedule)?;
        validate_timeout_secs(new_routine.timeout_secs)?;
        validate_max_retries(new_routine.max_retries)?;
        let discord_thread_id = normalize_optional_text(new_routine.discord_thread_id);
        let fallback_agent_id = normalize_optional_text(new_routine.fallback_agent_id);
        let max_retries = new_routine.max_retries.unwrap_or(0);
        let next_due_at = if let Some(value) = new_routine.next_due_at {
            Some(value)
        } else if let Some(schedule) = schedule.as_deref() {
            Some(self.next_due_from_schedule(schedule).await?)
        } else {
            None
        };
        let mut runner = execution
            .map(|definition| definition.runner.clone())
            .or_else(|| {
                hook_token_sha256.and(new_routine.script_ref.as_deref().map(RunnerSpec::quickjs))
            })
            .map(|runner| runner.to_value());
        if let (Some(hash), Some(runner)) = (hook_token_sha256, runner.as_mut()) {
            runner["$adk"] = json!({"hook": {"tokenSha256": hash, "seen": []}});
        }
        let id = Uuid::new_v4().to_string();
        sqlx::query_as(
            r#"
            INSERT INTO routines (
                id, agent_id, script_ref, name, status, execution_strategy,
                schedule, next_due_at, checkpoint, discord_thread_id, timeout_secs,
                fallback_agent_id, max_retries, execution_mode, runner,
                headless_failure_notice_limit, provider, model, execution_node
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
            RETURNING id, agent_id, script_ref, name, status, execution_strategy,
                      schedule, next_due_at, last_run_at, last_result, checkpoint,
                      discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                      in_flight_run_id, pause_reason,
                      created_at, updated_at
            "#,
        )
        .bind(id)
        .bind(new_routine.agent_id)
        .bind(new_routine.script_ref)
        .bind(new_routine.name)
        .bind(status)
        .bind(new_routine.execution_strategy)
        .bind(schedule)
        .bind(next_due_at)
        .bind(new_routine.checkpoint.map(without_engine_state))
        .bind(discord_thread_id)
        .bind(new_routine.timeout_secs)
        .bind(fallback_agent_id)
        .bind(max_retries)
        .bind(execution.map(|definition| definition.mode.as_str()))
        .bind(runner)
        .bind(headless_failure_notice_limit)
        .bind(&choice.provider)
        .bind(&choice.model)
        .bind(normalize_optional_text(execution_node))
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| anyhow!("attach routine: {e}"))
    }

    pub async fn patch_routine(
        &self,
        routine_id: &str,
        patch: RoutinePatch,
    ) -> Result<Option<RoutineRecord>> {
        if let Some(strategy) = patch.execution_strategy.as_deref() {
            validate_execution_strategy(strategy)?;
        }
        validate_timeout_secs(patch.timeout_secs.flatten())?;
        validate_max_retries(patch.max_retries)?;
        let schedule_was_set = patch.schedule.is_some();
        let schedule = match patch.schedule {
            Some(value) => normalize_schedule(value)?,
            None => None,
        };
        let discord_thread_id_was_set = patch.discord_thread_id.is_some();
        let discord_thread_id = patch
            .discord_thread_id
            .map(|value| normalize_optional_text(value));
        let timeout_secs_was_set = patch.timeout_secs.is_some();
        let timeout_secs = patch.timeout_secs.flatten();
        let fallback_agent_id_was_set = patch.fallback_agent_id.is_some();
        let fallback_agent_id = patch
            .fallback_agent_id
            .map(|value| normalize_optional_text(value));
        let max_retries_was_set = patch.max_retries.is_some();
        let execution = patch.execution_definition;
        let choice = patch.provider_choice;
        let next_due_was_set = patch.next_due_at.is_some();
        let mut next_due_at = patch.next_due_at.flatten();
        let mut update_next_due_at = next_due_was_set;
        if schedule_was_set && schedule.is_some() && !next_due_was_set {
            next_due_at = Some(
                self.next_due_from_schedule(
                    schedule
                        .as_deref()
                        .expect("checked schedule is present after is_some"),
                )
                .await?,
            );
            update_next_due_at = true;
        }
        if schedule_was_set && schedule.is_none() && !next_due_was_set {
            update_next_due_at = true;
        }
        sqlx::query_as(
            r#"
            UPDATE routines
            SET name = COALESCE($2, name),
                execution_strategy = CASE WHEN $18::text IS NOT NULL THEN 'fresh'
                                          ELSE COALESCE($3, execution_strategy) END,
                schedule = CASE WHEN $4 THEN $5 ELSE schedule END,
                next_due_at = CASE WHEN $6 THEN $7 ELSE next_due_at END,
                checkpoint = CASE
                    WHEN NOT $8 THEN checkpoint
                    WHEN checkpoint #> '{$adk,quiet_until}' IS NULL THEN $9
                    WHEN jsonb_typeof($9::jsonb) = 'object' THEN
                        $9 || jsonb_build_object('$adk', jsonb_build_object(
                            'quiet_until', checkpoint #> '{$adk,quiet_until}'))
                    ELSE jsonb_build_object('$adk', jsonb_build_object(
                        'quiet_until', checkpoint #> '{$adk,quiet_until}',
                        'checkpoint', CASE WHEN $9 IS NULL THEN '[]'::jsonb ELSE jsonb_build_array($9) END))
                END,
                -- A new agent or provider gets its own thread under its own channel.
                discord_thread_id = CASE WHEN $10 THEN $11
                                         WHEN $21::text IS DISTINCT FROM agent_id AND $21 IS NOT NULL
                                           OR ($22 AND $23::text IS DISTINCT FROM provider) THEN NULL
                                         ELSE discord_thread_id END,
                agent_id = COALESCE($21, agent_id),
                provider = CASE WHEN $22 THEN $23 ELSE provider END,
                model = CASE WHEN $22 THEN $24 ELSE model END,
                timeout_secs = CASE WHEN $12 THEN $13 ELSE timeout_secs END,
                fallback_agent_id = CASE WHEN $14 THEN $15 ELSE fallback_agent_id END,
                max_retries = CASE WHEN $16 THEN $17 ELSE max_retries END,
                execution_mode = COALESCE($18, execution_mode),
                runner = CASE WHEN $19::jsonb IS NOT NULL AND runner ? '$adk'
                              THEN $19 || jsonb_build_object('$adk', runner->'$adk')
                              ELSE COALESCE($19, runner) END,
                headless_failure_notice_limit = COALESCE($20, headless_failure_notice_limit),
                execution_node = CASE WHEN $25 THEN $26 ELSE execution_node END,
                updated_at = NOW()
            WHERE id = $1
              AND status <> 'detached'
            RETURNING id, agent_id, script_ref, name, status, execution_strategy,
                      schedule, next_due_at, last_run_at, last_result, checkpoint,
                      discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                      in_flight_run_id, pause_reason,
                      created_at, updated_at
            "#,
        )
        .bind(routine_id)
        .bind(patch.name)
        .bind(patch.execution_strategy)
        .bind(schedule_was_set)
        .bind(schedule)
        .bind(update_next_due_at)
        .bind(next_due_at)
        .bind(patch.checkpoint.is_some())
        .bind(patch.checkpoint.flatten().map(without_engine_state))
        .bind(discord_thread_id_was_set)
        .bind(discord_thread_id.flatten())
        .bind(timeout_secs_was_set)
        .bind(timeout_secs)
        .bind(fallback_agent_id_was_set)
        .bind(fallback_agent_id.flatten())
        .bind(max_retries_was_set)
        .bind(patch.max_retries.unwrap_or(0))
        .bind(
            execution
                .as_ref()
                .map(|definition| definition.mode.as_str()),
        )
        .bind(execution.map(|definition| definition.runner.to_value()))
        .bind(patch.headless_failure_notice_limit)
        .bind(patch.agent_id)
        .bind(choice.is_some())
        .bind(choice.as_ref().and_then(|choice| choice.provider.clone()))
        .bind(choice.and_then(|choice| choice.model))
        .bind(patch.execution_node.is_some())
        .bind(normalize_optional_text(patch.execution_node.flatten()))
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("patch routine {routine_id}: {e}"))
    }
}

fn validate_execution_strategy(strategy: &str) -> Result<()> {
    match strategy {
        "fresh" | "persistent" => Ok(()),
        other => Err(anyhow!(
            "unsupported routine execution_strategy '{other}'; expected fresh or persistent"
        )),
    }
}

fn normalize_schedule(schedule: Option<String>) -> Result<Option<String>> {
    schedule
        .map(|schedule| {
            let schedule = schedule.trim().to_string();
            validate_routine_schedule(&schedule)?;
            Ok(schedule)
        })
        .transpose()
}

fn normalize_new_routine_status(status: Option<&str>) -> Result<&'static str> {
    match status.map(str::trim).filter(|value| !value.is_empty()) {
        None | Some("enabled") => Ok("enabled"),
        Some("paused") => Ok("paused"),
        Some(other) => Err(anyhow!(
            "routine initial status must be enabled or paused, got {other}"
        )),
    }
}

fn validate_timeout_secs(timeout_secs: Option<i32>) -> Result<()> {
    if let Some(value) = timeout_secs
        && value <= 0
    {
        return Err(anyhow!("routine timeout_secs must be greater than zero"));
    }
    Ok(())
}

fn validate_max_retries(max_retries: Option<i32>) -> Result<()> {
    if let Some(value) = max_retries
        && value < 0
    {
        return Err(anyhow!(
            "routine max_retries must be greater than or equal to zero"
        ));
    }
    Ok(())
}
