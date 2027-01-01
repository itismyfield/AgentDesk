#[cfg(any(test, feature = "test-support"))]
use super::super::execution_mode::DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT;
use super::super::{
    action::without_engine_state,
    execution_mode::{PROMPT, RunnerSpec, map_definition_write_error},
};
use super::{
    DateTime, ExecutionDefinition, NewRoutine, ProviderChoice, Result, RoutineLifecycle,
    RoutinePatch, RoutineRecord, RoutineStore, Utc, Uuid, anyhow, json, next_due_on,
    normalize_optional_text, source_message_channel, validate_routine_schedule,
};

macro_rules! editable_routine {
    () => {
        r#"
            WHERE id = $1
              AND status <> 'detached'
              AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'screen')
            "#
    };
}

impl RoutinePatch {
    fn display_only(&self) -> bool {
        self.execution_strategy.is_none()
            && self.schedule.is_none()
            && self.next_due_at.is_none()
            && self.checkpoint.is_none()
            && self.discord_thread_id.is_none()
            && self.timeout_secs.is_none()
            && self.fallback_agent_id.is_none()
            && self.max_retries.is_none()
            && self.execution_definition.is_none()
            && self.headless_failure_notice_limit.is_none()
            && self.agent_id.is_none()
            && self.provider_choice.is_none()
            && self.post_prompt.is_none()
            && self.source_message_url.is_none()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("origin_id belongs to another routine")]
pub struct OriginTaken;

async fn finish_write(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    id: &str,
    name: Option<String>,
    description: Option<Option<String>>,
    is_test: Option<bool>,
) -> Result<RoutineRecord> {
    if name.is_some() || description.is_some() || is_test.is_some() {
        let mut fields = json!({});
        if let Some(name) = name {
            fields["name"] = json!(name);
        }
        if let Some(description) = description {
            fields["description"] = json!(description);
        }
        if let Some(is_test) = is_test {
            fields["is_test"] = json!(is_test);
        }
        crate::db::postgres::shared_config::Setting("routine-display", id)
            .put_or_merge(&mut *tx, None, fields)
            .await?;
    }
    let row = RoutineStore::get_routine_on(&mut *tx, id)
        .await?
        .ok_or_else(|| anyhow!("routine {id} missing during write"))?;
    tx.commit().await?;
    Ok(row)
}

impl RoutineStore {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn attach_routine(&self, new_routine: NewRoutine) -> Result<RoutineRecord> {
        self.attach_routine_with_execution(new_routine, None, DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT)
            .await
    }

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
            RoutineLifecycle::default(),
        )
        .await
    }

    pub async fn attach_routine_with_choice(
        &self,
        mut new_routine: NewRoutine,
        execution: Option<&ExecutionDefinition>,
        headless_failure_notice_limit: i32,
        choice: &ProviderChoice,
        hook_token_sha256: Option<&str>,
        lifecycle: RoutineLifecycle,
    ) -> Result<RoutineRecord> {
        if let Some(url) = new_routine.source_message_url.as_deref() {
            source_message_channel(url)?;
        }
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
        let next_due_at = match (new_routine.next_due_at, schedule.as_deref()) {
            (None, Some(schedule)) => Some(self.next_due_from_now(schedule).await?),
            (next_due_at, _) => next_due_at,
        };
        let mut last_result = None;
        let mut runner = execution
            .map(|definition| definition.runner.clone())
            .or_else(|| {
                new_routine
                    .script_ref
                    .as_deref()
                    .filter(|_| hook_token_sha256.is_some() || lifecycle.check_state.is_some())
                    .map(RunnerSpec::quickjs)
            })
            .map(|runner| runner.to_value());
        if let (Some(hash), Some(runner)) = (hook_token_sha256, runner.as_mut()) {
            runner["$adk"] = json!({"hook": {"tokenSha256": hash, "seen": []}});
        }
        if let (Some(serde_json::Value::Object(mut fields)), Some(runner)) =
            (lifecycle.check_state, runner.as_mut())
        {
            if let Some(seed) = fields.remove("initial_progress") {
                new_routine.checkpoint = Some(seed);
            }
            last_result = fields.remove("initial_result");
            for (key, value) in fields {
                runner["$adk"][key] = value;
            }
        }
        let id = match &lifecycle.origin_id {
            Some(origin) => Uuid::new_v5(&Uuid::NAMESPACE_OID, origin.as_bytes()),
            None => Uuid::new_v4(),
        }
        .to_string();
        let asked = lifecycle.origin_id.as_ref().map(|_| {
            let input = runner
                .as_ref()
                .map(|runner| runner["$adk"]["check_input"].clone());
            let channel = lifecycle.requester.channel_id.clone();
            let source = new_routine.source_message_url.clone();
            (new_routine.agent_id.clone(), source, channel, input)
        });
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            r#"
            INSERT INTO routines (
                id, agent_id, script_ref, name, status, execution_strategy,
                schedule, next_due_at, checkpoint, discord_thread_id, timeout_secs,
                fallback_agent_id, max_retries, execution_mode, runner,
                headless_failure_notice_limit, provider, model, wake_on_check, one_shot, expires_at, post_prompt,
                requester_user_id, requester_agent_id, requester_channel_id, source_message_url, last_result
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27)
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        .bind(&id)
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
        .bind(lifecycle.wake_on_check)
        .bind(lifecycle.one_shot)
        .bind(lifecycle.expires_at)
        .bind(new_routine.post_prompt.unwrap_or(true))
        .bind(lifecycle.requester.user_id)
        .bind(lifecycle.requester.agent_id)
        .bind(lifecycle.requester.channel_id)
        .bind(new_routine.source_message_url)
        .bind(last_result.as_ref().and_then(serde_json::Value::as_str))
        .execute(&mut *tx)
        .await
        .map_err(|e| map_definition_write_error("attach routine", e))?;
        if inserted.rows_affected() == 0 {
            let (agent, source, channel, input) = asked.ok_or(OriginTaken)?;
            let same: bool = sqlx::query_scalar(
                "SELECT agent_id IS NOT DISTINCT FROM $2 AND source_message_url IS NOT DISTINCT FROM $3
                    AND requester_channel_id IS NOT DISTINCT FROM $4
                    AND runner #> '{$adk,check_input}' IS NOT DISTINCT FROM $5
                 FROM routines WHERE id = $1",
            )
            .bind(&id)
            .bind(agent)
            .bind(source)
            .bind(channel)
            .bind(input)
            .fetch_one(&mut *tx)
            .await?;
            if !same {
                return Err(OriginTaken.into());
            }
            return finish_write(tx, &id, None, None, None).await;
        }
        finish_write(
            tx,
            &id,
            None,
            new_routine.description.map(Some),
            new_routine.is_test.then_some(true),
        )
        .await
    }

    pub async fn patch_routine(
        &self,
        routine_id: &str,
        patch: RoutinePatch,
    ) -> Result<Option<RoutineRecord>> {
        if patch.display_only() {
            let mut tx = self.pool.begin().await?;
            let editable = sqlx::query(concat!(
                "SELECT id FROM routines ",
                editable_routine!(),
                " FOR UPDATE"
            ))
            .bind(routine_id)
            .fetch_optional(&mut *tx)
            .await?;
            if editable.is_none() {
                return Ok(None);
            }
            return finish_write(tx, routine_id, patch.name, patch.description, patch.is_test)
                .await
                .map(Some);
        }
        if let Some(Some(url)) = patch.source_message_url.as_ref() {
            source_message_channel(url)?;
        }
        if let Some(strategy) = patch.execution_strategy.as_deref() {
            validate_execution_strategy(strategy)?;
        }
        validate_timeout_secs(patch.timeout_secs.flatten())?;
        validate_max_retries(patch.max_retries)?;
        let schedule = patch.schedule.map(normalize_schedule).transpose()?;
        let discord_thread_id = patch.discord_thread_id.map(normalize_optional_text);
        let fallback_agent_id = patch.fallback_agent_id.map(normalize_optional_text);
        let execution = patch.execution_definition;
        let choice = patch.provider_choice;
        let next_due_at = match (patch.next_due_at, &schedule) {
            (None, Some(Some(schedule))) => Some(Some(self.next_due_from_now(schedule).await?)),
            (None, Some(None)) => Some(None),
            (next_due_at, _) => next_due_at,
        };
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(concat!(
            r#"
            UPDATE routines
            SET execution_strategy = CASE WHEN $18::text IS NOT NULL THEN 'fresh'
                                      ELSE COALESCE($3, execution_strategy) END,
                schedule = CASE WHEN $4 THEN $5 ELSE schedule END,
                one_shot = one_shot OR ($4 AND $5::text IS NULL AND script_ref IS NOT DISTINCT FROM $2),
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
                post_prompt = COALESCE($25, post_prompt),
                source_message_url = CASE WHEN $26 THEN $27 ELSE source_message_url END,
                updated_at = NOW()
            "#,
            editable_routine!()
        ))
        .bind(routine_id)
        .bind(PROMPT)
        .bind(patch.execution_strategy)
        .bind(schedule.is_some())
        .bind(schedule.flatten())
        .bind(next_due_at.is_some())
        .bind(next_due_at.flatten())
        .bind(patch.checkpoint.is_some())
        .bind(patch.checkpoint.flatten().map(without_engine_state))
        .bind(discord_thread_id.is_some())
        .bind(discord_thread_id.flatten())
        .bind(patch.timeout_secs.is_some())
        .bind(patch.timeout_secs.flatten())
        .bind(fallback_agent_id.is_some())
        .bind(fallback_agent_id.flatten())
        .bind(patch.max_retries.is_some())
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
        .bind(patch.post_prompt)
        .bind(patch.source_message_url.is_some())
        .bind(patch.source_message_url.flatten())
        .execute(&mut *tx)
        .await
        .map_err(|e| map_definition_write_error(format!("patch routine {routine_id}"), e))?;
        if updated.rows_affected() == 0 {
            return Ok(None);
        }
        if next_due_at.is_some() {
            Self::respect_rest(&mut tx, routine_id, &self.default_timezone).await?;
        }
        finish_write(tx, routine_id, patch.name, patch.description, patch.is_test)
            .await
            .map(Some)
    }

    async fn next_due_from_now(&self, schedule: &str) -> Result<DateTime<Utc>> {
        next_due_on(self.pool(), schedule, &self.default_timezone, None).await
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
    if timeout_secs.is_some_and(|value| value <= 0) {
        return Err(anyhow!("routine timeout_secs must be greater than zero"));
    }
    Ok(())
}

fn validate_max_retries(max_retries: Option<i32>) -> Result<()> {
    if max_retries.is_some_and(|value| value < 0) {
        return Err(anyhow!(
            "routine max_retries must be greater than or equal to zero"
        ));
    }
    Ok(())
}
