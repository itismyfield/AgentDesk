use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
};
use serde_json::{Value, json};

use super::super::AppState;
use super::audit::audit_routine_delete;
use super::helpers::{
    ensure_routine_runtime_runnable, fallback_name, initial_attach_status, load_run_now_scripts,
    normalize_routine_run_limit, normalize_script_ref, routine_agent_executor,
    routine_discord_logger, routine_session_controller, routine_store, validate_agent_id_request,
    validate_execution_strategy_request, validate_max_retries_request, validate_migrated_launchd,
    validate_migrated_launchd_for_state, validate_run_status_filter, validate_schedule_request,
    validate_timeout_request,
};
use super::hook::issue_hook_token;
use super::responses::{
    definition_store_error, delete_routine_response, routine_view, session_control_error,
    store_error, unprocessable,
};
use super::{
    AttachRoutineBody, ListRoutinesQuery, ListRunsQuery, PatchRoutineBody, ResumeRoutineBody,
    RoutineMetricsQuery, RoutineRunArchiveQuery, SearchRoutineRunResultsQuery,
};
use crate::api_caller_observability::RequestPrincipal;
use crate::error::{AppError, AppResult};
use crate::services::agent_recovery::validate_distinct_fallback_agent;
use crate::services::routines::discord_log::RoutineDiscordLogStatus;
use crate::services::routines::execution_mode::{
    ExecutionProjection, definition_for_create, notice_limit_for_create,
};
use crate::services::routines::provider_choice::{self, ProviderChoice, choice_for_request};
use crate::services::routines::run_diagnostics::{self, RunEntryPath};
use crate::services::routines::runtime::RoutineRunOutcome;
use crate::services::routines::store::{
    ClaimedRoutineRun, RoutineRecord, RoutineRunDayCounts, RoutineRunRecord,
};
use crate::services::routines::{
    NewRoutine, RoutineLifecycleEvent, RoutineScriptLoader, RoutineSessionCommand, RoutineStore,
    execute_claimed_script_run, hook_token_hash,
};
use std::collections::HashMap;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineListResponse {
    routines: Vec<RoutineListItem>,
    default_timeout_secs: u64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineMetricsResponse {
    metrics: crate::services::routines::store::RoutineMetrics,
    filters: RoutineMetricsQuery,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineRunsResponse {
    runs: Vec<RoutineRunRecord>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineLifecycleResult {
    ok: bool,
    routine_id: String,
    discord_log: RoutineDiscordLogStatus,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineRunArchive {
    timezone: &'static str,
    from: chrono::NaiveDate,
    to: chrono::NaiveDate,
    days: Vec<RoutineRunDayCounts>,
    date: Option<chrono::NaiveDate>,
    limit: i64,
    runs: Vec<crate::services::routines::store::RoutineRunSearchRecord>,
}

pub async fn list_routines(
    State(state): State<AppState>,
    Query(query): Query<ListRoutinesQuery>,
) -> AppResult<Json<RoutineListResponse>> {
    let store = routine_store(&state)?;
    let routines = store
        .list_routines(query.agent_id.as_deref(), query.status.as_deref())
        .await
        .map_err(store_error)?;
    let ids: Vec<String> = routines.iter().map(|routine| routine.id.clone()).collect();
    let mut last_runs: HashMap<String, RoutineRunRecord> = store
        .latest_runs(&ids)
        .await
        .map_err(store_error)?
        .into_iter()
        .map(|run| (run.routine_id.clone(), run))
        .collect();
    let mut executions = store
        .load_execution_definitions(&ids)
        .await
        .map_err(store_error)?;
    let mut choices = store
        .load_provider_choices(&ids)
        .await
        .map_err(store_error)?;
    let bindings = crate::db::agents::load_all_agent_channel_bindings_pg(store.pool())
        .await
        .map_err(|error| store_error(error.into()))?;
    let routines: Vec<RoutineListItem> = routines
        .into_iter()
        .map(|routine| RoutineListItem {
            last_run: last_runs.remove(&routine.id),
            execution: executions.remove(&routine.id).map(|row| row.projection()),
            provider: provider_choice::projection(
                &choices.remove(&routine.id).unwrap_or_default(),
                routine
                    .agent_id
                    .as_ref()
                    .and_then(|agent_id| bindings.get(agent_id))
                    .and_then(|bindings| bindings.resolved_primary_provider_kind())
                    .as_ref(),
            ),
            routine,
        })
        .collect();
    Ok(Json(RoutineListResponse { routines, default_timeout_secs: state.config.routines.agent_timeout_secs }))
}

/// A provider choice is stored only when every agent the run may start on owns that channel.
async fn refuse_unrunnable_choice(
    store: &crate::services::routines::RoutineStore,
    choice: &ProviderChoice,
    agents: &[Option<&str>],
) -> AppResult<()> {
    let refusal = provider_choice::refusal_for_agents(store.pool(), choice, agents)
        .await
        .map_err(store_error)?;
    refusal.map_or(Ok(()), |reason| Err(unprocessable(reason)))
}

/// A listed routine with its newest run (`null` before the first run).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(crate) struct RoutineListItem {
    #[serde(flatten)]
    routine: RoutineRecord,
    #[cfg_attr(test, ts(skip))]
    #[serde(flatten)]
    execution: Option<ExecutionProjection>,
    #[serde(flatten)]
    provider: provider_choice::RoutineProviderProjection,
    last_run: Option<RoutineRunRecord>,
}

pub async fn routine_metrics(
    State(state): State<AppState>,
    Query(query): Query<RoutineMetricsQuery>,
) -> AppResult<Json<RoutineMetricsResponse>> {
    let store = routine_store(&state)?;
    let metrics = store
        .metrics(query.agent_id.as_deref(), query.since)
        .await
        .map_err(store_error)?;
    Ok(Json(RoutineMetricsResponse {metrics, filters: query}))
}

const ROUTINE_RUN_ARCHIVE_MAX_DAYS: usize = 31;

fn kst_day_start(date: chrono::NaiveDate) -> chrono::DateTime<chrono::Utc> {
    date.and_time(chrono::NaiveTime::MIN).and_utc() - chrono::Duration::hours(9)
}

pub async fn routine_run_archive(
    State(state): State<AppState>,
    Query(query): Query<RoutineRunArchiveQuery>,
) -> AppResult<Json<RoutineRunArchive>> {
    let days: Vec<_> = query
        .from
        .iter_days()
        .take_while(|day| *day <= query.to)
        .take(ROUTINE_RUN_ARCHIVE_MAX_DAYS + 1)
        .collect();
    if days.is_empty() || days.len() > ROUTINE_RUN_ARCHIVE_MAX_DAYS {
        return Err(AppError::bad_request(format!(
            "from..to must cover 1 to {ROUTINE_RUN_ARCHIVE_MAX_DAYS} KST days"
        )));
    }
    let store = routine_store(&state)?;
    let mut counts: HashMap<_, _> = store
        .run_day_counts(
            kst_day_start(query.from),
            kst_day_start(query.to + chrono::Days::new(1)),
        )
        .await
        .map_err(store_error)?
        .into_iter()
        .map(|day| (day.date, day))
        .collect();
    let days: Vec<RoutineRunDayCounts> = days
        .into_iter()
        .map(|date| {
            counts.remove(&date).unwrap_or(RoutineRunDayCounts {
                date,
                ..Default::default()
            })
        })
        .collect();
    let limit = normalize_routine_run_limit(query.limit);
    let runs = match query.date {
        Some(date) => store
            .runs_started_between(
                kst_day_start(date),
                kst_day_start(date + chrono::Days::new(1)),
                limit,
            )
            .await
            .map_err(store_error)?,
        None => Vec::new(),
    };
    Ok(Json(RoutineRunArchive {timezone:"Asia/Seoul", from:query.from,to:query.to,days,date:query.date,limit,runs}))
}

pub async fn search_routine_run_results(
    State(state): State<AppState>,
    Query(query): Query<SearchRoutineRunResultsQuery>,
) -> AppResult<Json<Value>> {
    let q = query.q.trim();
    if q.is_empty() {
        return Err(AppError::bad_request("q is required"));
    }
    if let Some(status) = query.status.as_deref() {
        validate_run_status_filter(status)?;
    }
    let store = routine_store(&state)?;
    let limit = normalize_routine_run_limit(query.limit);
    let runs = store
        .search_run_results(
            q,
            query.agent_id.as_deref(),
            query.status.as_deref(),
            query.since,
            limit,
        )
        .await
        .map_err(store_error)?;
    Ok(Json(json!({
        "runs": runs,
        "filters": {
            "q": q,
            "agent_id": query.agent_id,
            "status": query.status,
            "since": query.since,
            "limit": limit,
        },
    })))
}

pub async fn get_routine(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<Value>> {
    let store = routine_store(&state)?;
    let routine = require_routine(&store, &routine_id).await?;
    let routine = routine_view(&store, routine).await?;
    Ok(Json(json!({
        "routine": routine,
        "default_timeout_secs": state.config.routines.agent_timeout_secs,
    })))
}

pub async fn list_routine_runs(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    Query(query): Query<ListRunsQuery>,
) -> AppResult<Json<RoutineRunsResponse>> {
    let store = routine_store(&state)?;
    require_routine(&store, &routine_id).await?;
    let limit = normalize_routine_run_limit(query.limit);
    let runs = store
        .list_runs(&routine_id, limit)
        .await
        .map_err(store_error)?;
    Ok(Json(RoutineRunsResponse {runs}))
}

pub async fn attach_routine(
    State(state): State<AppState>,
    Json(body): Json<AttachRoutineBody>,
) -> AppResult<(StatusCode, HeaderMap, Json<Value>)> {
    let store = routine_store(&state)?;
    let script_ref = body
        .script_ref
        .as_deref()
        .map(normalize_script_ref)
        .transpose()?;
    let execution_strategy = body
        .execution_strategy
        .unwrap_or_else(|| "fresh".to_string());
    validate_execution_strategy_request(&execution_strategy)?;
    validate_schedule_request(body.schedule.as_deref())?;
    validate_timeout_request(body.timeout_secs)?;
    validate_max_retries_request(body.max_retries)?;
    let agent_id = validate_agent_id_request(&state, "agent_id", body.agent_id.as_deref()).await?;
    let fallback_agent_id = validate_agent_id_request(
        &state,
        "fallback_agent_id",
        body.fallback_agent_id.as_deref(),
    )
    .await?;
    validate_distinct_fallback_agent(agent_id.as_deref(), fallback_agent_id.as_deref())?;
    let execution = definition_for_create(
        body.execution_mode.as_deref(),
        body.runner.as_ref(),
        Some(&execution_strategy),
        script_ref.as_deref(),
    )
    .map_err(unprocessable)?;
    let source = execution
        .as_ref()
        .map(|definition| definition.runner.source())
        .or(script_ref.as_deref())
        .unwrap_or_default();
    if !execution
        .as_ref()
        .is_some_and(|definition| definition.runner.is_command())
    {
        validate_migrated_launchd_for_state(&state, source, body.checkpoint.as_ref()).await?;
    }
    let name = body.name.unwrap_or_else(|| fallback_name(source));
    let initial_status = initial_attach_status(source).to_string();
    let notice_limit =
        notice_limit_for_create(body.headless_failure_notice_limit).map_err(unprocessable)?;
    let choice = choice_for_request(body.provider.as_deref(), body.model.as_deref())
        .map_err(unprocessable)?;
    refuse_unrunnable_choice(
        &store,
        &choice,
        &[agent_id.as_deref(), fallback_agent_id.as_deref()],
    )
    .await?;
    let token = body.hook.filter(|hook| *hook).map(|_| issue_hook_token());
    let token_hash = token.as_deref().map(hook_token_hash);
    let routine = store
        .attach_routine_with_choice(
            NewRoutine {
                agent_id,
                fallback_agent_id,
                max_retries: body.max_retries,
                script_ref,
                name,
                status: Some(initial_status),
                execution_strategy,
                schedule: body.schedule,
                next_due_at: body.next_due_at,
                checkpoint: body.checkpoint,
                discord_thread_id: body.discord_thread_id,
                timeout_secs: body.timeout_secs,
            },
            execution.as_ref(),
            notice_limit,
            &choice,
            token_hash.as_deref(),
        )
        .await
        .map_err(definition_store_error)?;
    let discord_log = routine_discord_logger(&state)?
        .log_routine_event_with_store(&store, &routine, RoutineLifecycleEvent::Attached)
        .await;
    let routine = routine_view(&store, routine).await?;
    let mut body = json!({ "routine": routine, "discord_log": discord_log });
    let mut headers = HeaderMap::new();
    if let Some(token) = token {
        let id = routine["id"].as_str().expect("routine view includes id");
        body["hook"] = json!({"path": format!("/api/routines/{id}/hook/{token}")});
        headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    Ok((StatusCode::CREATED, headers, Json(body)))
}

pub async fn patch_routine(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    Json(body): Json<PatchRoutineBody>,
) -> AppResult<Json<Value>> {
    let store = routine_store(&state)?;
    if let Some(strategy) = body.execution_strategy.as_deref() {
        validate_execution_strategy_request(strategy)?;
    }
    if let Some(Some(schedule)) = body.schedule.as_ref() {
        validate_schedule_request(Some(schedule))?;
    }
    if let Some(timeout_secs) = body.timeout_secs.flatten() {
        validate_timeout_request(Some(timeout_secs))?;
    }
    validate_max_retries_request(body.max_retries)?;
    let agent_id = match body.agent_id.as_ref() {
        Some(None) => return Err(unprocessable("agent_id cannot be cleared".into())),
        Some(Some(agent_id)) => {
            validate_agent_id_request(&state, "agent_id", Some(agent_id)).await?
        }
        None => None,
    };
    let fallback_agent_id = match body.fallback_agent_id.as_ref() {
        Some(fallback) => {
            Some(validate_agent_id_request(&state, "fallback_agent_id", fallback.as_deref()).await?)
        }
        None => None,
    };
    let mut choice = None;
    if agent_id.is_some()
        || fallback_agent_id.is_some()
        || body.provider.as_ref().is_some()
        || body.model.as_ref().is_some()
    {
        let current = require_routine(&store, &routine_id).await?;
        let agent = agent_id.as_deref().or(current.agent_id.as_deref());
        let fallback = match &fallback_agent_id {
            Some(fallback) => fallback.as_deref(),
            None => current.fallback_agent_id.as_deref(),
        };
        if agent_id.is_some() || fallback_agent_id.is_some() {
            validate_distinct_fallback_agent(agent, fallback)?;
        }
        let current_choice = store
            .load_provider_choices(std::slice::from_ref(&routine_id))
            .await
            .map_err(store_error)?
            .remove(&routine_id)
            .unwrap_or_default();
        choice = body
            .provider_choice_patch(&current_choice)
            .map_err(unprocessable)?;
        let effective = choice.as_ref().unwrap_or(&current_choice);
        refuse_unrunnable_choice(&store, effective, &[agent, fallback]).await?;
    }
    let current = store
        .load_execution_definitions(std::slice::from_ref(&routine_id))
        .await
        .map_err(store_error)?
        .remove(&routine_id)
        .ok_or_else(|| missing("", &routine_id))?;
    let (execution, notice_limit) = body
        .execution_definition_patch(&current)
        .map_err(unprocessable)?;
    let mut patch = body.into_patch(execution, notice_limit);
    patch.agent_id = agent_id;
    patch.provider_choice = choice;
    let routine = store
        .patch_routine(&routine_id, patch)
        .await
        .map_err(definition_store_error)?
        .ok_or_else(|| missing("", &routine_id))?;
    let routine = routine_view(&store, routine).await?;
    Ok(Json(json!({ "routine": routine })))
}

pub async fn pause_routine(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let store = routine_store(&state)?;
    if !store
        .pause_routine(&routine_id)
        .await
        .map_err(store_error)?
    {
        return Err(missing("enabled ", &routine_id));
    }
    lifecycle_reply(&state, &store, routine_id, RoutineLifecycleEvent::Paused).await
}

pub async fn resume_routine(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    Json(body): Json<ResumeRoutineBody>,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let store = routine_store(&state)?;
    let routine = store
        .get_routine(&routine_id)
        .await
        .map_err(store_error)?
        .filter(|routine| routine.status == "paused")
        .ok_or_else(|| missing("paused ", &routine_id))?;
    if let Some(script_ref) = routine.script_ref.as_deref() {
        validate_migrated_launchd_for_state(&state, script_ref, routine.checkpoint.as_ref())
            .await?;
    }
    let changed = store
        .resume_routine(&routine_id, body.next_due_at_update())
        .await
        .map_err(definition_store_error)?;
    if !changed {
        return Err(missing("paused ", &routine_id));
    }
    lifecycle_reply(&state, &store, routine_id, RoutineLifecycleEvent::Resumed).await
}

pub async fn detach_routine(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let store = routine_store(&state)?;
    if !store
        .detach_routine(&routine_id)
        .await
        .map_err(store_error)?
    {
        return Err(AppError::conflict(format!(
            "routine {routine_id} is missing, already detached, or currently running"
        )));
    }
    lifecycle_reply(&state, &store, routine_id, RoutineLifecycleEvent::Detached).await
}

fn missing(status: &str, routine_id: &str) -> AppError {
    AppError::not_found(format!("{status}routine {routine_id} not found"))
}

async fn require_routine(store: &RoutineStore, routine_id: &str) -> AppResult<RoutineRecord> {
    store
        .get_routine(routine_id)
        .await
        .map_err(store_error)?
        .ok_or_else(|| missing("", routine_id))
}

async fn lifecycle_reply(
    state: &AppState,
    store: &RoutineStore,
    routine_id: String,
    event: RoutineLifecycleEvent,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let discord_log = routine_discord_logger(state)?
        .log_routine_event_by_id(store, &routine_id, event)
        .await;
    Ok(Json(RoutineLifecycleResult {ok:true,routine_id,discord_log}))
}

pub async fn delete_routine(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    headers: HeaderMap,
    principal: Option<Extension<RequestPrincipal>>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let store = routine_store(&state)?;
    let caller_agent_id =
        crate::services::agents::request_identity::resolve_requesting_agent_id_with_pg(
            store.pool(),
            &headers,
        )
        .await;
    let result = store
        .delete_detached_routine(
            &routine_id,
            caller_agent_id.as_deref(),
            principal.as_ref().map(|Extension(principal)| principal),
        )
        .await
        .map_err(store_error)?;
    audit_routine_delete(&routine_id, &result);
    delete_routine_response(&routine_id, result)
}

pub async fn run_routine_now(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<Value>> {
    ensure_routine_runtime_runnable(&state.config.routines)?;

    let store = routine_store(&state)?;
    let routine = require_routine(&store, &routine_id).await?;
    let dirs = state.config.routines.script_dirs();
    let loader = load_run_now_scripts(&dirs).await?;
    if let Some(script_ref) = routine.script_ref.as_deref() {
        validate_migrated_launchd(&loader, script_ref, routine.checkpoint.as_ref())?;
    }

    let claimed = store
        .claim_run_now(&routine_id)
        .await
        .map_err(store_error)?
        .ok_or_else(|| {
            AppError::conflict(format!(
                "routine {routine_id} is not enabled or already running"
            ))
        })?;

    let (outcome, discord_log) = run_now_core(&state, &store, &loader, claimed, None).await?;
    Ok(Json(
        json!({ "outcome": outcome, "discord_log": discord_log }),
    ))
}

pub(super) async fn run_now_core(
    state: &AppState,
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    claimed: ClaimedRoutineRun,
    hook: Option<Value>,
) -> AppResult<(RoutineRunOutcome, RoutineDiscordLogStatus)> {
    let agent_executor = routine_agent_executor(state)?;
    let discord_logger = routine_discord_logger(state)?;
    let entry_path = if hook.is_some() {
        RunEntryPath::Hook
    } else {
        RunEntryPath::Manual
    };
    run_diagnostics::started(
        store,
        &claimed,
        entry_path,
        state.cluster_instance_id.as_deref(),
    )
    .await;
    let run_id = claimed.run_id.clone();
    let pause_on_terminal_failure = state.config.routines.failure_pause_auto_resume_secs > 0;
    let Some(outcome) = execute_claimed_script_run(
        store,
        loader,
        &state.config.routines.script_dirs(),
        Some(&agent_executor),
        claimed,
        pause_on_terminal_failure,
        hook,
    )
    .await
    .map_err(store_error)?
    else {
        return Err(AppError::conflict(format!(
            "routine run {run_id} was already closed before outcome capture"
        )));
    };
    run_diagnostics::outcome(store, &outcome).await;
    let discord_log = discord_logger.log_run_outcome(store, &outcome).await;
    let threshold = state.config.routines.max_consecutive_failures;
    discord_logger
        .alert_consecutive_failures(store, &outcome, threshold)
        .await;
    Ok((outcome, discord_log))
}

pub async fn reset_routine_session(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<Value>> {
    control_routine_session(&state, routine_id, RoutineSessionCommand::Reset).await
}

pub async fn kill_routine_session(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<Value>> {
    control_routine_session(&state, routine_id, RoutineSessionCommand::Kill).await
}

async fn control_routine_session(
    state: &AppState,
    routine_id: String,
    command: RoutineSessionCommand,
) -> AppResult<Json<Value>> {
    let store = routine_store(state)?;
    let routine = require_routine(&store, &routine_id).await?;
    let reason = format!(
        "routine persistent session {} via POST /api/routines/{}/session/{}",
        command.as_str(),
        routine_id,
        command.as_str()
    );
    let (controller, runtime_reset) = routine_session_controller(state)?;
    let session = controller
        .control_persistent_session(&routine, command, &reason, runtime_reset)
        .await
        .map_err(session_control_error)?;
    Ok(Json(json!({
        "ok": true,
        "session": session,
        "interrupted_run_id": session.interrupted_run_id,
    })))
}
