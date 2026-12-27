pub mod action;
#[cfg(any(test, feature = "test-support"))]
pub mod agent_executor;
pub mod builtin_check;
mod channel_input;
mod check_window;
pub mod discord_log;
pub mod discord_port;
pub mod execution_mode;
pub mod loader;
pub mod provider_choice;
pub mod run_diagnostics;
pub mod runtime;
pub mod runtime_config;
pub mod script_refs;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod text;

pub use action::{RoutineAction, validate_routine_action};
#[cfg(any(test, feature = "test-support"))]
pub use check_window::CHECK_NOW;
pub use discord_log::{RoutineDiscordLogger, RoutineLifecycleEvent};
pub use loader::{
    RoutineScriptLoader, discover_routine_script_refs, unregistered_routine_script_refs,
};
pub use runtime::{after_startup_grace, execute_claimed_script_run, execute_due_runs};
pub use runtime_config::validate_routine_runtime_config;
pub use script_refs::registered_routine_script_refs;
pub use store::{
    HookClaim, NewRoutine, RoutinePatch, RoutineStore, hook_token_hash,
    is_resume_routine_requires_next_due_at, validate_routine_schedule,
};

mod trigger;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use execution_mode::{
    DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT, ExecutionDefinition, PROMPT, RoutineExecutionMode,
    StoredExecutionDefinition, definition_for_create, definition_for_patch,
    is_definition_constraint_violation,
};
use provider_choice::{AgentProviderChannels, ProviderChoice, ProviderRouteError};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use store::{RoutineLifecycle, RoutineRecord, RoutineRequester, source_message_channel};

pub fn store_from_config(
    pool: std::sync::Arc<sqlx::PgPool>,
    config: &crate::config::RoutinesConfig,
) -> RoutineStore {
    RoutineStore::new_with_timezone_and_checkpoint_limit(
        pool,
        config.default_timezone.clone(),
        config.max_checkpoint_bytes,
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachRoutineBody {
    pub hook: Option<bool>,
    pub agent_id: Option<String>,
    pub script_ref: Option<String>,
    pub prompt: Option<String>,
    pub provider: Option<String>,
    #[serde(default, deserialize_with = "optional_line")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "optional_line")]
    pub description: Option<String>,
    #[serde(default)]
    pub is_test: bool,
    pub schedule: Option<String>,
    pub next_due_at: Option<DateTime<Utc>>,
    pub checkpoint: Option<Value>,
    pub discord_thread_id: Option<String>,
    pub source_message_url: Option<String>,
    pub execution_mode: Option<String>,
    pub runner: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    post_prompt: Option<Option<bool>>,
    pub check_input: Option<Value>,
    pub requester_channel_id: Option<String>,
    pub wake_on_check: Option<bool>,
    pub one_shot: Option<bool>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchRoutineBody {
    #[serde(default, deserialize_with = "required_name")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "description_patch")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    pub is_test: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    schedule: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    next_due_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    checkpoint: Option<Option<Value>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    discord_thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    source_message_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    execution_mode: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    runner: Option<Option<Value>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    agent_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    post_prompt: Option<Option<bool>>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ResumeRoutineBody {
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    next_due_at: Option<Option<DateTime<Utc>>>,
}

impl ResumeRoutineBody {
    pub fn next_due_at_update(&self) -> Option<Option<DateTime<Utc>>> {
        self.next_due_at
    }
}

fn deserialize_patch_field<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn optional_line<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(d)?;
    let line = value.as_deref().unwrap_or_default().trim();
    if line.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
        return Err(serde::de::Error::custom("한 줄로 입력해 주세요."));
    }
    Ok((!line.is_empty()).then(|| line.to_owned()))
}

fn required_name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let name = optional_line(d)?;
    if name.is_none() {
        return Err(serde::de::Error::custom("이름을 입력해 주세요."));
    }
    Ok(name)
}

fn description_patch<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    optional_line(d).map(Some)
}

impl PatchRoutineBody {
    fn execution_definition_patch(
        &self,
        current: &StoredExecutionDefinition,
    ) -> Result<Option<ExecutionDefinition>, String> {
        definition_for_patch(
            self.execution_mode.as_ref().map(|value| value.as_deref()),
            self.runner.as_ref().map(Option::as_ref),
            None,
            current,
        )
    }

    fn into_patch(self, execution_definition: Option<ExecutionDefinition>) -> RoutinePatch {
        RoutinePatch {
            execution_definition,
            agent_id: self.agent_id.flatten(),
            post_prompt: self.post_prompt.flatten(),
            source_message_url: self.source_message_url,
            name: self.name,
            description: self.description,
            is_test: self.is_test,
            schedule: self.schedule,
            next_due_at: self.next_due_at,
            checkpoint: self.checkpoint,
            discord_thread_id: self.discord_thread_id,
            ..Default::default()
        }
    }
}

#[derive(Debug)]
pub enum RoutineRequestError {
    Invalid(String),
    BadRequest(String),
    Conflict(String),
    Database(String),
    Missing(String),
}

#[derive(Debug)]
pub enum AttachRequestError<E> {
    Definition(RoutineRequestError),
    Requester(E),
}

impl<E> From<RoutineRequestError> for AttachRequestError<E> {
    fn from(error: RoutineRequestError) -> Self {
        Self::Definition(error)
    }
}

pub fn definition_failure(error: anyhow::Error) -> RoutineRequestError {
    if is_definition_constraint_violation(&error) {
        return RoutineRequestError::Conflict(error.to_string());
    }
    store_failure(error)
}

pub fn store_failure(error: anyhow::Error) -> RoutineRequestError {
    if is_resume_routine_requires_next_due_at(&error) {
        return RoutineRequestError::Conflict(error.to_string());
    }
    RoutineRequestError::Database(error.to_string())
}

pub fn missing_routine(status: &str, routine_id: &str) -> RoutineRequestError {
    RoutineRequestError::Missing(format!("{status}routine {routine_id} not found"))
}

fn validate_source_message(
    url: Option<&str>,
    requester: &RoutineRequester,
) -> Result<(), RoutineRequestError> {
    if let Some(url) = url {
        let channel = source_message_channel(url)
            .map_err(|error| RoutineRequestError::Invalid(error.to_string()))?;
        if requester
            .channel_id
            .as_deref()
            .is_some_and(|id| id != channel)
        {
            return Err(RoutineRequestError::Invalid(
                "source_message_url must match the requester channel".into(),
            ));
        }
    }
    Ok(())
}

fn fallback_name(script_ref: &str) -> String {
    std::path::Path::new(script_ref)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

fn normalize_script_ref(script_ref: &str) -> Result<String, RoutineRequestError> {
    script_refs::normalize_script_ref(script_ref)
        .ok_or_else(|| RoutineRequestError::BadRequest("script_ref is required".into()))
}

fn validate_schedule_request(schedule: Option<&str>) -> Result<(), RoutineRequestError> {
    let Some(schedule) = schedule else {
        return Ok(());
    };
    validate_routine_schedule(schedule)
        .map_err(|error| RoutineRequestError::BadRequest(error.to_string()))
}

async fn validate_agent_id_request(
    pool: &sqlx::PgPool,
    field_name: &str,
    agent_id: Option<&str>,
) -> Result<Option<String>, RoutineRequestError> {
    let Some(agent_id) = agent_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match crate::db::agents::resolve_existing_agent_id_with_pg(pool, agent_id).await {
        Some(existing) => Ok(Some(existing)),
        None => Err(RoutineRequestError::BadRequest(format!(
            "routine {field_name} references unknown agent '{agent_id}'"
        ))),
    }
}

fn issue_hook_token() -> String {
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    URL_SAFE_NO_PAD.encode(secret)
}

fn validate_post_prompt(value: Option<Option<bool>>) -> Result<(), RoutineRequestError> {
    if value == Some(None) {
        return Err(RoutineRequestError::Invalid(
            "post_prompt cannot be cleared".into(),
        ));
    }
    Ok(())
}

pub async fn attach_request<E, F>(
    store: &RoutineStore,
    mut body: AttachRoutineBody,
    resolve_requester: impl FnOnce(String, String) -> F + Send,
) -> Result<(RoutineRecord, Option<String>), AttachRequestError<E>>
where
    F: std::future::Future<Output = Result<RoutineRequester, E>> + Send,
{
    validate_post_prompt(body.post_prompt)?;
    let prompt = body.prompt.take();
    let mut choice = ProviderChoice {
        provider: body.provider.take(),
        model: None,
    };
    if let Some(prompt) = &prompt {
        if body.script_ref.is_some()
            || body.runner.is_some()
            || body.check_input.is_some()
            || body.wake_on_check.is_some()
            || body.hook.is_some()
        {
            return Err(RoutineRequestError::Invalid("prompt cannot be combined with script_ref, runner, check_input, wake_on_check or hook".into()).into());
        }
        if body
            .agent_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
            || (body.schedule.is_none() && body.next_due_at.is_none())
        {
            return Err(RoutineRequestError::Invalid(
                "prompt requires agent_id and schedule or next_due_at".into(),
            )
            .into());
        }
        if body.schedule.is_none() {
            body.one_shot = Some(true);
        }
        body.script_ref = Some(PROMPT.into());
        body.execution_mode.get_or_insert_with(|| "channel".into());
        body.name.get_or_insert_with(|| {
            prompt
                .trim()
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(80)
                .collect()
        });
        body.check_input = Some(json!({"prompt": prompt}));
    }
    let script_ref = body
        .script_ref
        .as_deref()
        .map(normalize_script_ref)
        .transpose()?;
    if prompt.is_none() && script_ref.as_deref() == Some(PROMPT) {
        return Err(RoutineRequestError::Invalid(
            "use prompt instead of script_ref: builtin/prompt".into(),
        )
        .into());
    }
    validate_schedule_request(body.schedule.as_deref())?;
    let agent_id =
        validate_agent_id_request(store.pool(), "agent_id", body.agent_id.as_deref()).await?;
    if choice.provider.is_some() || prompt.is_some() {
        let agent = agent_id
            .as_deref()
            .ok_or_else(|| RoutineRequestError::Invalid("provider requires agent_id".into()))?;
        let channels = AgentProviderChannels::load(store.pool(), agent)
            .await
            .map_err(|error| match error {
                ProviderRouteError::Database(_) => store_failure(error.into()),
                _ => RoutineRequestError::Invalid(error.to_string()),
            })?;
        let route = channels
            .route(agent, &choice)
            .map_err(|error| RoutineRequestError::Invalid(error.to_string()))?;
        if crate::config::channel_snowflake(&route.channel).is_none() {
            return Err(RoutineRequestError::Invalid(format!(
                "agent {agent} has no valid {} channel for this routine",
                route.provider.as_str()
            ))
            .into());
        }
        if choice.provider.is_some() {
            choice.provider = Some(route.provider.as_str().into());
        }
    }
    let execution = definition_for_create(
        body.execution_mode.as_deref(),
        body.runner.as_ref(),
        None,
        script_ref.as_deref(),
    )
    .map_err(RoutineRequestError::Invalid)?;
    let requester = match body.requester_channel_id.as_deref() {
        Some(channel) => {
            let agent = agent_id.as_deref().ok_or_else(|| {
                RoutineRequestError::Invalid("requester_channel_id requires agent_id".into())
            })?;
            resolve_requester(agent.to_owned(), channel.to_owned())
                .await
                .map_err(AttachRequestError::Requester)?
        }
        None => RoutineRequester::default(),
    };
    validate_source_message(body.source_message_url.as_deref(), &requester)?;
    let mut lifecycle = RoutineLifecycle {
        requester,
        check_state: None,
        wake_on_check: body.wake_on_check.unwrap_or(false),
        one_shot: body.one_shot.unwrap_or(false),
        expires_at: body.expires_at,
    };
    if (lifecycle.wake_on_check || lifecycle.one_shot)
        && (agent_id.is_none()
            || execution
                .as_ref()
                .is_some_and(|definition| definition.mode == RoutineExecutionMode::Script))
    {
        return Err(RoutineRequestError::Invalid(
            "a wake routine requires a channel or thread agent".into(),
        )
        .into());
    }
    if lifecycle.wake_on_check && (script_ref.is_none() || body.hook == Some(true)) {
        return Err(RoutineRequestError::Invalid(
            "wake_on_check requires a scheduled script_ref and no webhook".into(),
        )
        .into());
    }
    lifecycle.check_state = builtin_check::prepare(
        script_ref.as_deref().unwrap_or_default(),
        body.check_input,
        lifecycle.wake_on_check,
        lifecycle.one_shot,
    )
    .await
    .map_err(|e| RoutineRequestError::Invalid(e.to_string()))?;
    let name = body
        .name
        .unwrap_or_else(|| fallback_name(script_ref.as_deref().unwrap_or_default()));
    let token = body.hook.filter(|hook| *hook).map(|_| issue_hook_token());
    let token_hash = token.as_deref().map(hook_token_hash);
    let routine = store
        .attach_routine_with_choice(
            NewRoutine {
                agent_id,
                description: body.description,
                is_test: body.is_test,
                fallback_agent_id: None,
                max_retries: None,
                script_ref,
                name,
                status: None,
                execution_strategy: "fresh".into(),
                schedule: body.schedule,
                next_due_at: body.next_due_at,
                checkpoint: body.checkpoint,
                discord_thread_id: body.discord_thread_id,
                timeout_secs: None,
                post_prompt: body.post_prompt.flatten(),
                source_message_url: body.source_message_url,
            },
            execution.as_ref(),
            DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT,
            &choice,
            token_hash.as_deref(),
            lifecycle,
        )
        .await
        .map_err(definition_failure)?;
    Ok((routine, token))
}

pub async fn patch_request(
    store: &RoutineStore,
    routine_id: String,
    body: PatchRoutineBody,
) -> Result<RoutineRecord, RoutineRequestError> {
    validate_post_prompt(body.post_prompt)?;
    if let Some(Some(schedule)) = body.schedule.as_ref() {
        validate_schedule_request(Some(schedule))?;
    }
    if let Some(Some(url)) = &body.source_message_url {
        let requester = store
            .requester(&routine_id)
            .await
            .map_err(store_failure)?
            .ok_or_else(|| missing_routine("", &routine_id))?;
        validate_source_message(Some(url), &requester)?;
    }
    let agent_id = match body.agent_id.as_ref() {
        Some(None) => {
            return Err(RoutineRequestError::Invalid(
                "agent_id cannot be cleared".into(),
            ));
        }
        Some(Some(agent_id)) => {
            validate_agent_id_request(store.pool(), "agent_id", Some(agent_id)).await?
        }
        None => None,
    };
    let current = store
        .load_execution_definitions(std::slice::from_ref(&routine_id))
        .await
        .map_err(store_failure)?
        .remove(&routine_id)
        .ok_or_else(|| missing_routine("", &routine_id))?;
    let execution = body
        .execution_definition_patch(&current)
        .map_err(RoutineRequestError::Invalid)?;
    let mut patch = body.into_patch(execution);
    patch.agent_id = agent_id;
    let routine = store
        .patch_routine(&routine_id, patch)
        .await
        .map_err(definition_failure)?
        .ok_or_else(|| missing_routine("", &routine_id))?;
    Ok(routine)
}
