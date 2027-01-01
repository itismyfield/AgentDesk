use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Days, Duration, NaiveDate, NaiveTime, Utc};
use futures::future::BoxFuture;
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::discord_port::RoutineBotHttpPort;
use super::execution_mode::{
    DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT, ExecutionProjection, PROMPT, RoutineExecutionMode,
    definition_for_create, definition_for_patch, is_definition_constraint_violation,
};
use super::loader::{LoadedRoutineScript, RoutineScriptLoader, declares_wake};
use super::provider_choice::{
    AgentProviderChannels, KnownModel, ProviderChoice, ProviderRouteError, requested_choice,
};
use super::run_diagnostics::{self, RunEntryPath};
use super::runtime::{RoutineRunOutcome, execute_claimed_script_run};
use super::store::{
    ClaimedRoutineRun, DetachOutcome, HookClaim, NewRoutine, RoutineLifecycle, RoutinePatch,
    RoutineRecord, RoutineRequester, RoutineRunDayCounts, RoutineRunRecord, RoutineRunSearchRecord,
    RoutineRunSummary, RoutineStore, RunPlacement, hook_token_hash,
    is_resume_routine_requires_next_due_at, source_message_channel, validate_routine_schedule,
};
use super::{builtin_check, script_refs, trigger};
use crate::config::RoutinesConfig;
use crate::services::session_forwarding::AuditCaller;

type RequestResult<T> = Result<T, RoutineRequestError>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachRoutineBody {
    pub hook: Option<bool>,
    pub agent_id: Option<String>,
    pub script_ref: Option<String>,
    pub prompt: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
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
    pub delivery_channel_id: Option<String>,
    pub wake_on_check: Option<bool>,
    pub one_shot: Option<bool>,
    pub expires_at: Option<DateTime<Utc>>,
    pub origin_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchRoutineBody {
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    wake_on_check: Option<bool>,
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
    provider: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    post_prompt: Option<Option<bool>>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ResumeRoutineBody {
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    next_due_at: Option<Option<DateTime<Utc>>>,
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

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub enum RoutineRequestError {
    Invalid(String),
    BadRequest(String),
    Conflict(String),
    Database(String),
    Missing(String),
    LoaderTask(String),
    ScriptRegistry(String),
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub enum AttachRequestError<E> {
    Definition(#[from] RoutineRequestError),
    Requester(E),
}

pub fn definition_failure(error: anyhow::Error) -> RoutineRequestError {
    if is_definition_constraint_violation(&error) {
        return RoutineRequestError::Conflict(error.to_string());
    }
    error.into()
}

impl From<anyhow::Error> for RoutineRequestError {
    fn from(error: anyhow::Error) -> Self {
        if is_resume_routine_requires_next_due_at(&error) {
            return Self::Conflict(error.to_string());
        }
        Self::Database(error.to_string())
    }
}

fn invalid(message: impl ToString) -> RoutineRequestError {
    RoutineRequestError::Invalid(message.to_string())
}

fn missing_routine(status: &str, routine_id: &str) -> RoutineRequestError {
    RoutineRequestError::Missing(format!("{status}routine {routine_id} not found"))
}

fn validate_source_message(url: Option<&str>, requester: &RoutineRequester) -> RequestResult<()> {
    if let Some(url) = url {
        let channel = source_message_channel(url).map_err(invalid)?;
        if requester
            .channel_id
            .as_deref()
            .is_some_and(|id| id != channel)
        {
            return Err(invalid(
                "source_message_url must match the requester channel",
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

fn normalize_script_ref(script_ref: &str) -> RequestResult<String> {
    script_refs::normalize_script_ref(script_ref)
        .ok_or_else(|| RoutineRequestError::BadRequest("script_ref is required".into()))
}

fn validate_schedule_request(schedule: Option<&str>) -> RequestResult<()> {
    let Some(schedule) = schedule else {
        return Ok(());
    };
    validate_routine_schedule(schedule)
        .map_err(|error| RoutineRequestError::BadRequest(error.to_string()))
}

async fn validate_agent_id_request(
    pool: &sqlx::PgPool,
    agent_id: Option<&str>,
) -> RequestResult<Option<String>> {
    let Some(agent_id) = agent_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match crate::db::agents::resolve_existing_agent_id_with_pg(pool, agent_id).await {
        Some(existing) => Ok(Some(existing)),
        None => Err(RoutineRequestError::BadRequest(format!(
            "routine agent_id references unknown agent '{agent_id}'"
        ))),
    }
}

fn issue_hook_token() -> String {
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    URL_SAFE_NO_PAD.encode(secret)
}

fn validate_post_prompt(value: Option<Option<bool>>) -> RequestResult<()> {
    if value == Some(None) {
        return Err(invalid("post_prompt cannot be cleared"));
    }
    Ok(())
}

fn kst_day_start(date: NaiveDate) -> DateTime<Utc> {
    date.and_time(NaiveTime::MIN).and_utc() - Duration::hours(9)
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
struct PublicRoutineRecord {
    id: String,
    agent_id: Option<String>,
    script_ref: Option<String>,
    name: String,
    description: Option<String>,
    script_description: Option<String>,
    is_test: bool,
    schedule_timezone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    user_stopped_until: Option<DateTime<Utc>>,
    status: String,
    schedule: Option<String>,
    next_due_at: Option<DateTime<Utc>>,
    last_run_at: Option<DateTime<Utc>>,
    last_result: Option<String>,
    checkpoint: Option<Value>,
    discord_thread_id: Option<String>,
    in_flight_run_id: Option<String>,
    pause_reason: Option<String>,
    post_prompt: bool,
    source_message_url: Option<String>,
    wake_on_check: bool,
    one_shot: bool,
    expires_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineListItem {
    #[serde(flatten)]
    routine: PublicRoutineRecord,
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    #[serde(flatten)]
    execution: Option<ExecutionProjection>,
    #[cfg_attr(feature = "dashboard-ts", ts(inline))]
    last_run: Option<RoutineRunSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    overdue_reason: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineRunArchive {
    timezone: &'static str,
    from: NaiveDate,
    to: NaiveDate,
    days: Vec<RoutineRunDayCounts>,
    date: Option<NaiveDate>,
    limit: i64,
    runs: Vec<RoutineRunSearchRecord>,
}

pub enum HookRun {
    Finished(Box<RoutineRunOutcome>),
    Duplicate,
    Busy,
    NotFound,
}

pub struct Routines<'a> {
    store: RoutineStore,
    config: &'a RoutinesConfig,
    bot_http: Option<&'a dyn RoutineBotHttpPort>,
    node: Option<&'a str>,
    known_model: KnownModel,
}

impl<'a> Routines<'a> {
    pub fn new(
        pool: Arc<sqlx::PgPool>,
        config: &'a RoutinesConfig,
        bot_http: Option<&'a dyn RoutineBotHttpPort>,
        node: Option<&'a str>,
        known_model: KnownModel,
    ) -> Self {
        Self {
            store: RoutineStore::new_with_timezone_and_checkpoint_limit(
                pool,
                config.default_timezone.clone(),
                config.max_checkpoint_bytes,
            ),
            config,
            bot_http,
            node,
            known_model,
        }
    }

    pub fn store(&self) -> &RoutineStore {
        &self.store
    }

    pub async fn list(
        &self,
        agent_id: Option<&str>,
        status: Option<&str>,
        caller: RoutineRequester,
        explain: impl for<'e> Fn(
            Option<&'e str>,
            Option<&'e str>,
            &'e ProviderChoice,
        ) -> BoxFuture<'e, &'static str>,
    ) -> RequestResult<Vec<RoutineListItem>> {
        let routines = self.store.list_routines(agent_id, status, caller).await?;
        let ids: Vec<String> = routines.iter().map(|routine| routine.id.clone()).collect();
        let mut last_runs: HashMap<String, RoutineRunSummary> = self
            .store
            .latest_runs(&ids)
            .await?
            .into_iter()
            .map(|run| (run.routine_id.clone(), run))
            .collect();
        let mut executions = self.store.load_execution_definitions(&ids).await?;
        let loader = self.shared_scripts();
        let threshold = Utc::now() - Duration::minutes(1);
        let mut items = Vec::with_capacity(routines.len());
        let default_choice = ProviderChoice::default();
        let mut reasons = HashMap::new();
        for routine in routines {
            let execution = executions.remove(&routine.id);
            let last_run = last_runs.remove(&routine.id);
            let overdue_reason = if routine.status == "enabled"
                && routine.next_due_at.is_some_and(|due| due < threshold)
                && routine.in_flight_run_id.is_none()
                && !last_run.as_ref().is_some_and(|run| run.status == "running")
            {
                let choice = execution
                    .as_ref()
                    .map_or(&default_choice, |row| &row.choice);
                let key = (
                    routine.agent_id.clone(),
                    routine.execution_mode.clone(),
                    choice.provider.clone(),
                    choice.model.clone(),
                );
                let reason = match reasons.get(&key) {
                    Some(reason) => *reason,
                    None => {
                        let reason = explain(
                            routine.agent_id.as_deref(),
                            routine.execution_mode.as_deref(),
                            choice,
                        )
                        .await;
                        reasons.insert(key, reason);
                        reason
                    }
                };
                Some(reason.to_owned())
            } else {
                None
            };
            items.push(RoutineListItem {
                last_run,
                overdue_reason,
                execution: execution.map(|row| row.projection()),
                routine: self.public_record(loader.as_ref(), routine),
            });
        }
        Ok(items)
    }

    pub async fn view(&self, routine: RoutineRecord) -> RequestResult<Value> {
        let execution = self
            .store
            .load_execution_definitions(std::slice::from_ref(&routine.id))
            .await?
            .remove(&routine.id)
            .map(|row| row.projection());
        let mut view = json!(self.public_record(self.shared_scripts().as_ref(), routine));
        if let (Some(object), Some(execution)) = (view.as_object_mut(), execution)
            && let Value::Object(fields) = json!(execution)
        {
            object.extend(fields);
        }
        Ok(view)
    }

    fn shared_scripts(&self) -> Option<RoutineScriptLoader> {
        RoutineScriptLoader::new_shared(&self.config.script_dirs()).ok()
    }

    fn public_record(
        &self,
        loader: Option<&RoutineScriptLoader>,
        routine: RoutineRecord,
    ) -> PublicRoutineRecord {
        PublicRoutineRecord {
            id: routine.id,
            agent_id: routine.agent_id,
            script_description: loader
                .and_then(|loader| script_description(loader, routine.script_ref.as_deref()?)),
            description: routine.description,
            is_test: routine.is_test,
            schedule_timezone: self.config.default_timezone.clone(),
            script_ref: routine.script_ref,
            name: routine.name,
            user_stopped_until: routine
                .user_stopped_until
                .filter(|_| routine.status == "enabled"),
            status: routine.status,
            schedule: routine.schedule,
            next_due_at: routine.next_due_at,
            last_run_at: routine.last_run_at,
            last_result: routine.last_result,
            checkpoint: routine.checkpoint,
            discord_thread_id: routine.discord_thread_id,
            in_flight_run_id: routine.in_flight_run_id,
            pause_reason: routine.pause_reason,
            post_prompt: routine.post_prompt,
            source_message_url: routine.source_message_url,
            wake_on_check: routine.wake_on_check,
            one_shot: routine.one_shot,
            expires_at: routine.expires_at,
            created_at: routine.created_at,
            updated_at: routine.updated_at,
        }
    }

    pub async fn archive(
        &self,
        from: NaiveDate,
        to: NaiveDate,
        date: Option<NaiveDate>,
        limit: i64,
    ) -> RequestResult<RoutineRunArchive> {
        let mut counts: HashMap<_, _> = self
            .store
            .run_day_counts(kst_day_start(from), kst_day_start(to + Days::new(1)))
            .await?
            .into_iter()
            .map(|day| (day.date, day))
            .collect();
        let days = from
            .iter_days()
            .take_while(|day| *day <= to)
            .map(|date| {
                counts.remove(&date).unwrap_or(RoutineRunDayCounts {
                    date,
                    ..Default::default()
                })
            })
            .collect();
        let runs = match date {
            Some(date) => {
                self.store
                    .runs_started_between(
                        kst_day_start(date),
                        kst_day_start(date + Days::new(1)),
                        limit,
                    )
                    .await?
            }
            None => Vec::new(),
        };
        Ok(RoutineRunArchive {
            timezone: "Asia/Seoul",
            from,
            to,
            days,
            date,
            limit,
            runs,
        })
    }

    pub async fn runs(&self, routine_id: &str, limit: i64) -> RequestResult<Vec<RoutineRunRecord>> {
        self.store
            .get_routine(routine_id)
            .await?
            .ok_or_else(|| missing_routine("", routine_id))?;
        Ok(self.store.list_runs(routine_id, limit).await?)
    }

    pub async fn watch_receipt(
        &self,
        run: &str,
        bot_http: &dyn RoutineBotHttpPort,
    ) -> RequestResult<bool> {
        Ok(self.store.local_watch_receipt(run, bot_http).await?)
    }

    async fn resolve_wake(
        &self,
        name: &str,
        requested: Option<bool>,
        stored: Option<bool>,
    ) -> RequestResult<(bool, Option<LoadedRoutineScript>)> {
        let loaded = if builtin_check::recognizes(name) || name.is_empty() {
            None
        } else {
            self.load_scripts().await?.get_script(name)?
        };
        let fallback = stored.or(requested).unwrap_or(false);
        let (wake, source) = if let Some(script) = &loaded {
            let declared = declares_wake(&script.metadata);
            (declared, "script metadata.check.wake_on_check")
        } else {
            (fallback, "stored wake_on_check")
        };
        if let Some(saved) = stored.filter(|&value| value != wake) {
            return Err(invalid(format!(
                "stored wake_on_check={saved} but {source}={wake}. Restore the script declaration to {saved} or register a new routine."
            )));
        }
        if let Some(value) = requested.filter(|&value| value != wake) {
            return Err(invalid(format!(
                "request wake_on_check={value} but {source}={wake}. Please omit wake_on_check or set it to {wake}."
            )));
        }
        Ok((wake, loaded))
    }

    async fn first_check(
        name: &str,
        loaded: Option<LoadedRoutineScript>,
        state: Option<&Value>,
        local: Option<impl Future<Output = anyhow::Result<bool>>>,
    ) -> RequestResult<Value> {
        let Some(local) = local.filter(|_| !builtin_check::recognizes(name)) else {
            return Ok(Value::Null);
        };
        if !local.await? {
            let reason = "execution_node_not_local_or_unavailable";
            return Ok(json!({"status": "skipped", "reason": reason}));
        }
        let script = loaded.ok_or_else(|| invalid("wake check script not loaded"))?;
        let input = state.and_then(|s| s.get("check_input")).cloned();
        let result =
            tokio::task::spawn_blocking(move || trigger::wake_check(&script, input.as_ref()))
                .await
                .map_err(|e| RoutineRequestError::LoaderTask(e.to_string()))?
                .map_err(invalid)?;
        Ok(json!({
            "status": result["status"],
            "exitCode": result["exitCode"],
            "durationMs": result["durationMs"],
        }))
    }

    pub async fn attach<E, F: Future<Output = Result<RoutineRequester, E>> + Send>(
        &self,
        mut body: AttachRoutineBody,
        local: impl AsyncFnOnce(Option<&str>, Option<&str>, &ProviderChoice) -> anyhow::Result<bool>,
        resolve_requester: impl Fn(String, String) -> F + Send,
    ) -> Result<(RoutineRecord, Option<String>, Value), AttachRequestError<E>> {
        validate_post_prompt(body.post_prompt)?;
        let prompt = body.prompt.take();
        let origin_id = body.origin_id.take().map(|origin| origin.trim().to_owned());
        if let Some(origin) = &origin_id
            && (prompt.is_none() || origin.is_empty() || origin.len() > 128)
        {
            return Err(invalid("origin_id requires prompt and 1 to 128 bytes").into());
        }
        let mut choice = requested_choice(
            self.known_model,
            body.provider.as_deref(),
            body.model.as_deref(),
        )
        .map_err(invalid)?;
        if let Some(prompt) = &prompt {
            if body.script_ref.is_some()
                || body.runner.is_some()
                || body.check_input.is_some()
                || body.wake_on_check.is_some()
                || body.hook.is_some()
            {
                return Err(invalid("prompt cannot be combined with script_ref, runner, check_input, wake_on_check or hook").into());
            }
            if body
                .agent_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
                || (body.schedule.is_none() && body.next_due_at.is_none())
            {
                return Err(invalid("prompt requires agent_id and schedule or next_due_at").into());
            }
            if body.schedule.is_none() {
                let now = Utc::now();
                if let Some(due) = body
                    .next_due_at
                    .filter(|due| *due < now - Duration::minutes(2))
                {
                    return Err(invalid(format!(
                        "next_due_at {} is already past; the server time is {}",
                        due.to_rfc3339(),
                        now.to_rfc3339()
                    ))
                    .into());
                }
                body.one_shot = Some(true);
            }
            if body.one_shot == Some(true) && prompt.trim().chars().count() <= 80 {
                body.post_prompt.get_or_insert(Some(false));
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
            return Err(invalid("use prompt instead of script_ref: builtin/prompt").into());
        }
        validate_schedule_request(body.schedule.as_deref())?;
        let agent_id =
            validate_agent_id_request(self.store.pool(), body.agent_id.as_deref()).await?;
        let mode = body.execution_mode.as_deref();
        let execution =
            definition_for_create(mode, body.runner.as_ref(), None, script_ref.as_deref())
                .map_err(invalid)?;
        let requester = match body.requester_channel_id {
            Some(channel) => {
                let agent = agent_id
                    .clone()
                    .ok_or_else(|| invalid("requester_channel_id requires agent_id"))?;
                resolve_requester(agent, channel)
                    .await
                    .map_err(AttachRequestError::Requester)?
            }
            None => RoutineRequester::default(),
        };
        validate_source_message(body.source_message_url.as_deref(), &requester)?;
        let channel_mode = mode == Some(RoutineExecutionMode::Channel.as_str());
        let explicit = body.delivery_channel_id.is_some();
        let mut destination = requester.clone();
        if let Some(channel) = body.delivery_channel_id.take() {
            let agent = agent_id.clone().filter(|_| channel_mode);
            let agent =
                agent.ok_or_else(|| invalid("delivery_channel_id requires a channel agent"))?;
            let resolved = resolve_requester(agent, channel).await;
            destination = resolved.map_err(AttachRequestError::Requester)?;
        }
        let registered = destination.registered_channel.filter(|_| channel_mode);
        let mut input_thread = None;
        if choice.provider.is_some() || prompt.is_some() || registered.is_some() {
            let agent = agent_id
                .as_deref()
                .ok_or_else(|| invalid("provider requires agent_id"))?;
            let channels = self.agent_channels(agent).await?;
            if let Some(id) = registered.filter(|_| choice.provider.is_none()) {
                let primary = channels.primary_provider();
                let owner = channels.registered_parent(id, primary.as_ref());
                let other = owner.filter(|(provider, _)| primary.as_ref() != Some(provider));
                choice.provider = other.map(|(provider, _)| provider.as_str().into());
            }
            let route = channels.route(agent, &choice).map_err(invalid)?;
            if crate::config::channel_snowflake(&route.channel).is_none() {
                return Err(invalid(format!(
                    "agent {agent} has no valid {} channel for this routine",
                    route.provider.as_str()
                ))
                .into());
            }
            let reached = crate::config::channel_snowflake(&route.channel) == registered;
            if explicit && !reached {
                return Err(
                    invalid("delivery_channel_id is not under the provider channel").into(),
                );
            }
            input_thread = (destination.channel_id)
                .filter(|id| reached && crate::config::channel_snowflake(id) != registered);
            if choice.fixed_provider().is_some() {
                choice.provider = Some(route.provider.as_str().into());
            }
        }
        let name = script_ref.as_deref().unwrap_or_default();
        let one_shot = body.one_shot.unwrap_or(false);
        let (wake_on_check, script) = self.resolve_wake(name, body.wake_on_check, None).await?;
        let can_wake = agent_id.is_some() && mode != Some(RoutineExecutionMode::Script.as_str());
        if (wake_on_check || one_shot) && !can_wake {
            return Err(invalid("a wake routine requires a channel or thread agent").into());
        }
        if wake_on_check && (script_ref.is_none() || body.hook == Some(true)) {
            return Err(
                invalid("wake_on_check requires a scheduled script_ref and no webhook").into(),
            );
        }
        let mut check_state =
            builtin_check::prepare(name, body.check_input, wake_on_check, one_shot)
                .await
                .map_err(invalid)?;
        let trial = wake_on_check.then(|| local(agent_id.as_deref(), mode, &choice));
        let first_check = Self::first_check(name, script, check_state.as_ref(), trial).await?;
        if let Some(id) = requester.channel_id.as_deref()
            && crate::config::channel_snowflake(id) != requester.registered_channel
            && requester.channel_id != input_thread
        {
            check_state.get_or_insert_with(|| json!({}))["requested_in_thread"] = json!(true);
        }
        if let Some(thread) = input_thread {
            check_state.get_or_insert_with(|| json!({}))["input_thread_id"] = json!(thread);
        }
        let name = body.name.unwrap_or_else(|| fallback_name(name));
        let token = body.hook.filter(|hook| *hook).map(|_| issue_hook_token());
        let token_hash = token.as_deref().map(hook_token_hash);
        let asked = (agent_id.clone(), body.source_message_url.clone());
        let routine = self
            .store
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
                RoutineLifecycle {
                    requester,
                    check_state,
                    wake_on_check,
                    one_shot,
                    expires_at: body.expires_at,
                    origin_id,
                },
            )
            .await
            .map_err(definition_failure)?;
        if (&routine.agent_id, &routine.source_message_url) != (&asked.0, &asked.1) {
            return Err(RoutineRequestError::Conflict(
                "origin_id belongs to another routine".into(),
            )
            .into());
        }
        Ok((routine, token, first_check))
    }

    async fn agent_channels(&self, agent: &str) -> RequestResult<AgentProviderChannels> {
        AgentProviderChannels::load(self.store.pool(), agent)
            .await
            .map_err(|error| match error {
                ProviderRouteError::Database(_) => anyhow::Error::from(error).into(),
                _ => invalid(error),
            })
    }

    pub async fn patch(
        &self,
        routine_id: String,
        body: PatchRoutineBody,
        local: impl AsyncFnOnce(Option<&str>, Option<&str>, &ProviderChoice) -> anyhow::Result<bool>,
    ) -> RequestResult<(Value, Value)> {
        validate_post_prompt(body.post_prompt)?;
        validate_schedule_request(body.schedule.as_ref().and_then(Option::as_deref))?;
        if let Some(Some(url)) = &body.source_message_url {
            let requester = self
                .store
                .requester(&routine_id)
                .await?
                .ok_or_else(|| missing_routine("", &routine_id))?;
            validate_source_message(Some(url), &requester)?;
        }
        let agent_id = match body.agent_id.as_ref() {
            Some(None) => return Err(invalid("agent_id cannot be cleared")),
            Some(Some(agent_id)) => {
                validate_agent_id_request(self.store.pool(), Some(agent_id)).await?
            }
            None => None,
        };
        let current = self
            .store
            .load_execution_definitions(std::slice::from_ref(&routine_id))
            .await?
            .remove(&routine_id)
            .ok_or_else(|| missing_routine("", &routine_id))?;
        let mode = body.execution_mode.as_ref().map(Option::as_deref);
        let runner = body.runner.as_ref().map(Option::as_ref);
        let execution_definition =
            definition_for_patch(mode, runner, None, &current).map_err(invalid)?;
        let name = current.script_ref.as_deref().unwrap_or_default();
        let requested = body.wake_on_check;
        let (wake, script) = self
            .resolve_wake(name, requested, Some(current.wake_on_check))
            .await?;
        let agent = agent_id.as_deref().or(current.agent_id.as_deref());
        let mode = mode.flatten().or(current.execution_mode.as_deref());
        let provider_choice = match (&body.provider, &body.model) {
            (None, None) => None,
            (provider, model) => {
                let saved = &current.choice;
                let kept =
                    || (saved.fixed_model().filter(|_| provider.is_none())).map(str::to_owned);
                let choice = requested_choice(
                    self.known_model,
                    provider
                        .clone()
                        .unwrap_or(saved.provider.clone())
                        .as_deref(),
                    model.clone().unwrap_or_else(kept).as_deref(),
                )
                .map_err(invalid)?;
                if choice.provider.is_some() {
                    let agent = agent.ok_or_else(|| invalid("provider requires agent_id"))?;
                    self.agent_channels(agent)
                        .await?
                        .route(agent, &choice)
                        .map_err(invalid)?;
                }
                Some(choice)
            }
        };
        let check = requested.is_some()
            || execution_definition.is_some()
            || agent_id.is_some()
            || provider_choice.is_some();
        let placed = provider_choice.as_ref().unwrap_or(&current.choice);
        let state = current.runner.as_ref().and_then(|r| r.get("$adk"));
        let trial = (wake && check).then(|| local(agent, mode, placed));
        let first_check = Self::first_check(name, script, state, trial).await?;
        let patch = RoutinePatch {
            execution_definition,
            agent_id,
            provider_choice,
            post_prompt: body.post_prompt.flatten(),
            source_message_url: body.source_message_url,
            name: body.name,
            description: body.description,
            is_test: body.is_test,
            schedule: body.schedule,
            next_due_at: body.next_due_at,
            checkpoint: body.checkpoint,
            discord_thread_id: body.discord_thread_id,
            ..Default::default()
        };
        let routine = self
            .store
            .patch_routine(&routine_id, patch)
            .await
            .map_err(definition_failure)?
            .ok_or_else(|| missing_routine("", &routine_id))?;
        Ok((self.view(routine).await?, first_check))
    }

    pub async fn pause(&self, routine_id: &str, caller: RoutineRequester) -> RequestResult<()> {
        if !self.store.pause_routine(routine_id, caller).await? {
            return Err(missing_routine("enabled ", routine_id));
        }
        Ok(())
    }

    pub async fn resume(
        &self,
        routine_id: &str,
        body: ResumeRoutineBody,
        caller: RoutineRequester,
    ) -> RequestResult<()> {
        if !self
            .store
            .resume_routine(routine_id, body.next_due_at, caller)
            .await
            .map_err(definition_failure)?
        {
            return Err(missing_routine("paused ", routine_id));
        }
        Ok(())
    }

    pub async fn detach(&self, routine_id: &str, caller: RoutineRequester) -> RequestResult<()> {
        let reason = match self.store.detach_routine(routine_id, caller).await? {
            DetachOutcome::Detached => return Ok(()),
            DetachOutcome::Missing => "routine_missing",
            DetachOutcome::AlreadyDetached => "routine_already_detached",
            DetachOutcome::Running => "routine_running",
        };
        Err(RoutineRequestError::Conflict(reason.into()))
    }

    pub async fn run_now_placement(&self, routine_id: &str) -> RequestResult<RunPlacement> {
        let placement = self
            .store
            .run_placement(routine_id, None)
            .await?
            .ok_or_else(|| missing_routine("", routine_id))?;
        Ok(placement)
    }

    pub async fn restart_watch(&self, id: &str, placement: &RunPlacement) -> RequestResult<()> {
        if !self
            .store
            .restart_watch(id, &placement.request)
            .await
            .map_err(Self::claim_error)?
        {
            return Err(RoutineRequestError::Conflict(
                "wake_on_check runs only on its scheduled execution node".into(),
            ));
        }
        Ok(())
    }

    pub async fn hook_placement(
        &self,
        routine_id: &str,
        token: &str,
    ) -> RequestResult<Option<RunPlacement>> {
        Ok(self.store.run_placement(routine_id, Some(token)).await?)
    }

    fn claim_error(error: anyhow::Error) -> RoutineRequestError {
        if error.is::<super::store::UserStopped>() {
            RoutineRequestError::Conflict(error.to_string())
        } else {
            error.into()
        }
    }

    pub async fn run_now(
        &self,
        routine_id: &str,
        placement: &RunPlacement,
        caller: AuditCaller,
    ) -> RequestResult<RoutineRunOutcome> {
        let loader = self.load_scripts().await?;
        let claimed = self
            .store
            .claim_placed_run_now(routine_id, placement, Some(caller))
            .await
            .map_err(Self::claim_error)?
            .ok_or_else(|| {
                RoutineRequestError::Conflict(format!(
                    "routine {routine_id} is not enabled or already running"
                ))
            })?;
        self.run_claimed(&loader, claimed, RunEntryPath::Manual, None)
            .await
    }

    pub async fn run_hook(
        &self,
        routine_id: &str,
        token: &str,
        key: &str,
        placement: &RunPlacement,
        trigger: Value,
    ) -> RequestResult<HookRun> {
        let claimed = match self
            .store
            .claim_hook_run(routine_id, token, key, placement)
            .await
            .map_err(Self::claim_error)?
        {
            HookClaim::NotFound => return Ok(HookRun::NotFound),
            HookClaim::Duplicate => return Ok(HookRun::Duplicate),
            HookClaim::Busy => return Ok(HookRun::Busy),
            HookClaim::Claimed(claimed) => *claimed,
        };
        let loader = self.load_scripts().await;
        if let Err(error) = &loader {
            self.store
                .fail_run(&claimed.run_id, &error.to_string(), None, None)
                .await?;
        }
        let outcome = self
            .run_claimed(&loader?, claimed, RunEntryPath::Hook, Some(trigger))
            .await?;
        Ok(HookRun::Finished(Box::new(outcome)))
    }

    async fn load_scripts(&self) -> RequestResult<RoutineScriptLoader> {
        let dirs = self.config.script_dirs();
        tokio::task::spawn_blocking(move || {
            let loader = RoutineScriptLoader::new_shared(&dirs)?;
            loader.load_dirs(&dirs)?;
            Ok::<_, anyhow::Error>(loader)
        })
        .await
        .map_err(|error| {
            RoutineRequestError::LoaderTask(format!("routine loader task failed: {error}"))
        })?
        .map_err(|error| {
            RoutineRequestError::ScriptRegistry(format!(
                "routine script registry load failed: {error}"
            ))
        })
    }

    async fn run_claimed(
        &self,
        loader: &RoutineScriptLoader,
        claimed: ClaimedRoutineRun,
        entry_path: RunEntryPath,
        hook: Option<Value>,
    ) -> RequestResult<RoutineRunOutcome> {
        let store = &self.store;
        run_diagnostics::started(store, &claimed, entry_path, self.node).await;
        let run_id = claimed.run_id.clone();
        let Some(outcome) = execute_claimed_script_run(
            store,
            loader,
            self.bot_http,
            claimed,
            self.config.failure_pause_auto_resume_secs > 0,
            hook,
        )
        .await?
        else {
            return Err(RoutineRequestError::Conflict(format!(
                "routine run {run_id} was already closed before outcome capture"
            )));
        };
        run_diagnostics::outcome(store, &outcome).await;
        Ok(outcome)
    }
}

fn script_description(loader: &RoutineScriptLoader, script_ref: &str) -> Option<String> {
    let key = script_refs::normalize_script_ref(script_ref)?;
    let script = loader.get_script(&key).ok()??;
    let text = script.metadata.get("description")?.as_str()?.trim();
    (!text.is_empty() && !text.contains(['\r', '\n', '\u{2028}', '\u{2029}']))
        .then(|| text.to_string())
}
