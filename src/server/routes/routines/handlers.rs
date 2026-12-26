use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use super::super::AppState;
use super::helpers::{
    ensure_routine_runtime_runnable, fallback_name, load_run_now_scripts,
    normalize_routine_run_limit, normalize_script_ref, routine_bot_http, routine_discord_logger,
    routine_store, validate_agent_id_request, validate_run_status_filter,
    validate_schedule_request,
};
use super::hook::issue_hook_token;
use super::responses::{
    definition_store_error, public_record, routine_view, store_error, unprocessable,
};
use super::{
    AttachRoutineBody, ListRoutinesQuery, ListRunsQuery, PatchRoutineBody, ResumeRoutineBody,
    RoutineMetricsQuery, RoutineRunArchiveQuery, SearchRoutineRunResultsQuery,
};
use crate::error::{AppError, AppResult};
use crate::services::automation::list::Automations;
use crate::services::routines::discord_log::RoutineDiscordLogStatus;
use crate::services::routines::execution_mode::{
    DEFAULT_HEADLESS_FAILURE_NOTICE_LIMIT, ExecutionProjection, RoutineExecutionMode,
    definition_for_create,
};
use crate::services::routines::provider_choice::{
    AgentProviderChannels, ProviderChoice, ProviderRouteError,
};
use crate::services::routines::run_diagnostics::{self, RunEntryPath};
use crate::services::routines::runtime::RoutineRunOutcome;
use crate::services::routines::store::{
    ClaimedRoutineRun, RoutineLifecycle, RoutineRecord, RoutineRequester, RoutineRunDayCounts,
    RoutineRunRecord,
};
use crate::services::routines::{
    NewRoutine, RoutineLifecycleEvent, RoutineScriptLoader, RoutineStore,
    execute_claimed_script_run, hook_token_hash,
};
use std::collections::HashMap;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineListResponse {
    routines: Vec<RoutineListItem>,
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
    let loader = RoutineScriptLoader::new_shared(&state.config.routines.script_dirs()).ok();
    let routines: Vec<RoutineListItem> = routines
        .into_iter()
        .map(|routine| RoutineListItem {
            last_run: last_runs.remove(&routine.id),
            execution: executions.remove(&routine.id).map(|row| row.projection()),
            routine: public_record(&state.config.routines, loader.as_ref(), routine),
        })
        .collect();
    Ok(Json(RoutineListResponse { routines }))
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(crate) struct RoutineListItem {
    #[serde(flatten)]
    routine: super::responses::PublicRoutineRecord,
    #[cfg_attr(test, ts(skip))]
    #[serde(flatten)]
    execution: Option<ExecutionProjection>,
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
    Ok(Json(RoutineMetricsResponse {
        metrics,
        filters: query,
    }))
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
    Ok(Json(RoutineRunArchive {
        timezone: "Asia/Seoul",
        from: query.from,
        to: query.to,
        days,
        date: query.date,
        limit,
        runs,
    }))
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
    Ok(Json(RoutineRunsResponse { runs }))
}

pub async fn watch_receipt(
    State(state): State<AppState>,
    Path(run): Path<String>,
) -> AppResult<Json<bool>> {
    let bot = routine_bot_http(&state).ok_or_else(|| AppError::conflict("input unavailable"))?;
    routine_store(&state)?
        .local_watch_receipt(&run, bot)
        .await
        .map(Json)
        .map_err(store_error)
}

pub async fn attach_routine(
    State(state): State<AppState>,
    Json(mut body): Json<AttachRoutineBody>,
) -> AppResult<(StatusCode, HeaderMap, Json<Value>)> {
    use crate::services::routines::execution_mode::PROMPT;
    let store = routine_store(&state)?;
    if body.post_prompt == Some(None) {
        return Err(unprocessable("post_prompt cannot be cleared".into()));
    }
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
            return Err(unprocessable("prompt cannot be combined with script_ref, runner, check_input, wake_on_check or hook".into()));
        }
        if body
            .agent_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
            || (body.schedule.is_none() && body.next_due_at.is_none())
        {
            return Err(unprocessable(
                "prompt requires agent_id and schedule or next_due_at".into(),
            ));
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
        return Err(unprocessable(
            "use prompt instead of script_ref: builtin/prompt".into(),
        ));
    }
    validate_schedule_request(body.schedule.as_deref())?;
    let agent_id = validate_agent_id_request(&state, "agent_id", body.agent_id.as_deref()).await?;
    if choice.provider.is_some() || prompt.is_some() {
        let agent = agent_id
            .as_deref()
            .ok_or_else(|| unprocessable("provider requires agent_id".into()))?;
        let channels = AgentProviderChannels::load(store.pool(), agent)
            .await
            .map_err(|error| match error {
                ProviderRouteError::Database(_) => store_error(error.into()),
                _ => unprocessable(error.to_string()),
            })?;
        let route = channels
            .route(agent, &choice)
            .map_err(|error| unprocessable(error.to_string()))?;
        if crate::config::channel_snowflake(&route.channel).is_none() {
            return Err(unprocessable(format!(
                "agent {agent} has no valid {} channel for this routine",
                route.provider.as_str()
            )));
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
    .map_err(unprocessable)?;
    let requester = match body.requester_channel_id.as_deref() {
        Some(channel) => {
            let agent = agent_id
                .as_deref()
                .ok_or_else(|| unprocessable("requester_channel_id requires agent_id".into()))?;
            Automations::new(&state)?
                .routine_requester(agent, channel)
                .await?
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
        return Err(unprocessable(
            "a wake routine requires a channel or thread agent".into(),
        ));
    }
    if lifecycle.wake_on_check && (script_ref.is_none() || body.hook == Some(true)) {
        return Err(unprocessable(
            "wake_on_check requires a scheduled script_ref and no webhook".into(),
        ));
    }
    lifecycle.check_state = crate::services::routines::builtin_check::prepare(
        script_ref.as_deref().unwrap_or_default(),
        body.check_input,
        lifecycle.wake_on_check,
        lifecycle.one_shot,
    )
    .await
    .map_err(|e| unprocessable(e.to_string()))?;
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
        .map_err(definition_store_error)?;
    let discord_log = routine_discord_logger(&state)?
        .log_routine_event_by_id(&store, &routine.id, RoutineLifecycleEvent::Attached)
        .await;
    let routine = routine_view(&state.config.routines, &store, routine).await?;
    let mut body = json!({ "routine": routine, "discord_log": discord_log });
    let mut headers = HeaderMap::new();
    if let Some(token) = token {
        let id = routine["id"].as_str().expect("routine view includes id");
        body["hook"] = json!({"path": format!("/api/routines/{id}/hook/{token}")});
        headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    Ok((StatusCode::CREATED, headers, Json(body)))
}

fn validate_source_message(url: Option<&str>, requester: &RoutineRequester) -> AppResult<()> {
    if let Some(url) = url {
        let channel = crate::services::routines::store::source_message_channel(url)
            .map_err(|error| unprocessable(error.to_string()))?;
        if requester
            .channel_id
            .as_deref()
            .is_some_and(|id| id != channel)
        {
            return Err(unprocessable(
                "source_message_url must match the requester channel".into(),
            ));
        }
    }
    Ok(())
}

pub async fn patch_routine(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    Json(body): Json<PatchRoutineBody>,
) -> AppResult<Json<Value>> {
    let store = routine_store(&state)?;
    if body.post_prompt == Some(None) {
        return Err(unprocessable("post_prompt cannot be cleared".into()));
    }
    if let Some(Some(schedule)) = body.schedule.as_ref() {
        validate_schedule_request(Some(schedule))?;
    }
    if let Some(Some(url)) = &body.source_message_url {
        let requester = store
            .requester(&routine_id)
            .await
            .map_err(store_error)?
            .ok_or_else(|| missing("", &routine_id))?;
        validate_source_message(Some(url), &requester)?;
    }
    let agent_id = match body.agent_id.as_ref() {
        Some(None) => return Err(unprocessable("agent_id cannot be cleared".into())),
        Some(Some(agent_id)) => {
            validate_agent_id_request(&state, "agent_id", Some(agent_id)).await?
        }
        None => None,
    };
    let current = store
        .load_execution_definitions(std::slice::from_ref(&routine_id))
        .await
        .map_err(store_error)?
        .remove(&routine_id)
        .ok_or_else(|| missing("", &routine_id))?;
    let execution = body
        .execution_definition_patch(&current)
        .map_err(unprocessable)?;
    let mut patch = body.into_patch(execution);
    patch.agent_id = agent_id;
    let routine = store
        .patch_routine(&routine_id, patch)
        .await
        .map_err(definition_store_error)?
        .ok_or_else(|| missing("", &routine_id))?;
    let routine = routine_view(&state.config.routines, &store, routine).await?;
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
    Ok(Json(RoutineLifecycleResult {
        ok: true,
        routine_id,
        discord_log,
    }))
}

pub(super) enum ForwardRun<'a> {
    Manual(crate::services::session_forwarding::AuditCaller),
    Hook(&'a str, Bytes),
}

pub(super) async fn forward_run(
    state: &AppState,
    store: &RoutineStore,
    id: &str,
    placement: &crate::services::routines::store::RunPlacement,
    headers: &HeaderMap,
    entry: ForwardRun<'_>,
) -> AppResult<Option<Response>> {
    use crate::services::session_forwarding::{
        ForwardCallerContext, ForwardResolution, encode_path_segment, enforce_receiver_fence,
        resolve_forward_target, trusted_request,
    };
    if !state.config.cluster.enabled {
        return Ok(None);
    }
    let local = state
        .cluster_instance_id
        .as_deref()
        .filter(|id| !id.trim().is_empty());
    let entry_path = match &entry {
        ForwardRun::Manual(_) => RunEntryPath::Manual,
        ForwardRun::Hook(_, _) => RunEntryPath::Hook,
    };
    let unavailable = |reason| {
        entry_path.record_unavailable(id, reason);
        AppError::conflict("routine execution node unavailable")
    };
    let local = local.ok_or_else(|| unavailable("local_instance_unconfigured"))?;
    let target = super::helpers::run_target(state, store, placement, local)
        .await
        .map_err(store_error)?
        .map_err(unavailable)?;
    if let Err(error) = enforce_receiver_fence(headers, Some(&target), Some(local)) {
        return Ok(Some(error.into_response()));
    }
    let context = ForwardCallerContext::from(state);
    let peer = match resolve_forward_target(&context, Some(&target), store.pool()).await {
        ForwardResolution::Local => return Ok(None),
        ForwardResolution::Unavailable { status, body } => {
            entry_path.record_unavailable(
                id,
                body["code"].as_str().unwrap_or("forwarding_unavailable"),
            );
            return Ok(Some((status, Json(body)).into_response()));
        }
        ForwardResolution::Forward(peer) => peer,
    };
    let suffix = match &entry {
        ForwardRun::Manual(_) => "run-now".to_owned(),
        ForwardRun::Hook(token, _) => format!("hook/{}", encode_path_segment(token)),
    };
    let path = format!("/api/routines/{}/{suffix}", encode_path_segment(id));
    let mut request = match trusted_request(&context, &peer, reqwest::Method::POST, &path) {
        Ok(request) => request,
        Err(error) => return Ok(Some(error.into_response())),
    };
    match entry {
        ForwardRun::Manual(caller) => request = caller.forward(request),
        ForwardRun::Hook(_, body) => {
            for name in ["content-type", "idempotency-key", "x-github-delivery"] {
                if let Some(value) = headers.get(name) {
                    request = request.header(name, value.clone());
                }
            }
            request = request.body(body);
        }
    }
    let failed = |_| {
        AppError::new(
            StatusCode::BAD_GATEWAY,
            crate::error::ErrorCode::Dispatch,
            "routine forwarding failed",
        )
    };
    let result = request.send().await.map_err(failed)?;
    let status = result.status();
    let mut response_headers = HeaderMap::new();
    for name in [header::CONTENT_TYPE, header::RETRY_AFTER] {
        if let Some(value) = result.headers().get(&name) {
            response_headers.insert(name, value.clone());
        }
    }
    Ok(Some(
        (
            status,
            response_headers,
            result.bytes().await.map_err(failed)?,
        )
            .into_response(),
    ))
}

pub async fn run_routine_now(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    headers: HeaderMap,
    principal: Option<axum::Extension<crate::api_caller_observability::RequestPrincipal>>,
) -> AppResult<Response> {
    let caller = crate::api_caller_observability::RequestPrincipal::audit_caller(
        principal.as_ref().map(|p| &p.0),
        &headers,
    );
    ensure_routine_runtime_runnable(&state.config.routines)?;

    let store = routine_store(&state)?;
    let routine = store
        .run_placement(&routine_id, None)
        .await
        .map_err(store_error)?
        .ok_or_else(|| missing("", &routine_id))?;
    if routine.wake_on_check {
        return Err(AppError::conflict(
            "wake_on_check runs only on its scheduled execution node",
        ));
    }
    if let Some(response) = forward_run(
        &state,
        &store,
        &routine_id,
        &routine,
        &headers,
        ForwardRun::Manual(caller.clone()),
    )
    .await?
    {
        return Ok(response);
    }
    let dirs = state.config.routines.script_dirs();
    let loader = load_run_now_scripts(&dirs).await?;

    let claimed = store
        .claim_placed_run_now(&routine_id, &routine, Some(caller))
        .await
        .map_err(store_error)?
        .ok_or_else(|| {
            AppError::conflict(format!(
                "routine {routine_id} is not enabled or already running"
            ))
        })?;

    let (outcome, discord_log) = run_now_core(&state, &store, &loader, claimed, None).await?;
    Ok(Json(json!({ "outcome": outcome, "discord_log": discord_log })).into_response())
}

pub(super) async fn run_now_core(
    state: &AppState,
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    claimed: ClaimedRoutineRun,
    hook: Option<Value>,
) -> AppResult<(RoutineRunOutcome, RoutineDiscordLogStatus)> {
    let bot_http = routine_bot_http(state);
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
        bot_http,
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
