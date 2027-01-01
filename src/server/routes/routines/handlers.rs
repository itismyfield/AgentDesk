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
    check_here, ensure_routine_runtime_runnable, log_run, normalize_routine_run_limit,
    request_error, routine_bot_http, routine_discord_logger, routine_pool, routines, run_target,
};
use super::{ListRoutinesQuery, ListRunsQuery, RoutineRunArchiveQuery};
use crate::error::{AppError, AppResult};
use crate::services::automation::list::{Automations, forbidden};
use crate::services::routines::discord_log::RoutineDiscordLogStatus;
use crate::services::routines::run_diagnostics::RunEntryPath;
use crate::services::routines::store::{RoutineRequester, RoutineRunRecord, RunPlacement};
use crate::services::routines::{
    AttachRequestError, AttachRoutineBody, PatchRoutineBody, ResumeRoutineBody,
    RoutineLifecycleEvent as LifecycleEvent, RoutineListItem, RoutineRunArchive, Routines,
};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineListResponse {
    routines: Vec<RoutineListItem>,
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

impl ListRoutinesQuery {
    async fn caller(&self, state: &AppState, listing: bool) -> AppResult<RoutineRequester> {
        match (&self.agent_id, self.caller_channel_id) {
            (_, None) if listing => Ok(RoutineRequester::default()),
            (None, None) if self.status.is_none() => Ok(RoutineRequester::default()),
            (Some(agent), Some(channel)) if channel != 0 => {
                Automations::new(state)?
                    .routine_requester(agent, &channel.to_string(), true)
                    .await
            }
            _ => Err(forbidden("routine_caller_required")),
        }
    }
}

pub async fn list_routines(
    State(state): State<AppState>,
    Query(query): Query<ListRoutinesQuery>,
) -> AppResult<Json<RoutineListResponse>> {
    let routines = routines(&state)?
        .list(
            query.agent_id.as_deref(),
            query.status.as_deref(),
            query.caller(&state, true).await?,
            |agent, mode, choice| {
                let state = state.clone();
                Box::pin(async move { overdue_reason(&state, agent, mode, choice).await })
            },
        )
        .await
        .map_err(request_error)?;
    Ok(Json(RoutineListResponse { routines }))
}

async fn overdue_reason(
    state: &AppState,
    agent: Option<&str>,
    mode: Option<&str>,
    choice: &crate::services::routines::provider_choice::ProviderChoice,
) -> &'static str {
    use crate::services::chat::status::routine_ports::{RoutineTarget, scheduled_routine_target};
    const UNKNOWN: &str = "실행할 컴퓨터를 찾지 못했어요.";
    const OFFLINE: &str = "맡은 컴퓨터에 연결할 수 없어요. 연결되면 실행돼요.";
    let Some(pool) = state.pg_pool_ref() else {
        return UNKNOWN;
    };
    if let Ok(Some(_)) = crate::db::global_stop::current(pool).await {
        return "모두 멈춤 상태예요. 다시 시작하면 실행돼요.";
    }
    let node = state.cluster_instance_id.as_deref().unwrap_or_default();
    match scheduled_routine_target(
        pool,
        state.health_registry.as_deref(),
        agent,
        mode,
        choice,
        (node, state.config.cluster.enabled),
    )
    .await
    {
        Ok(RoutineTarget::Unavailable("gateway_unavailable" | "execution_target_unavailable")) => {
            OFFLINE
        }
        Ok(RoutineTarget::Unavailable("channel_owner_not_reconciled" | "bot_unresolved")) => {
            "이 채널의 담당 에이전트가 연결되기를 기다려요."
        }
        Ok(RoutineTarget::Unavailable(
            "agent_channel_unresolved" | "agent_channels_unavailable",
        )) => "담당 에이전트의 채널을 찾지 못했어요. 채널 연결을 확인해 주세요.",
        Ok(RoutineTarget::Node(_) | RoutineTarget::CallerDefault) => {
            "컴퓨터가 예약을 시작하기를 기다려요."
        }
        _ => UNKNOWN,
    }
}

const ROUTINE_RUN_ARCHIVE_MAX_DAYS: i64 = 31;

pub async fn routine_run_archive(
    State(state): State<AppState>,
    Query(query): Query<RoutineRunArchiveQuery>,
) -> AppResult<Json<RoutineRunArchive>> {
    let days = (query.to - query.from).num_days() + 1;
    if !(1..=ROUTINE_RUN_ARCHIVE_MAX_DAYS).contains(&days) {
        return Err(AppError::bad_request(format!(
            "from..to must cover 1 to {ROUTINE_RUN_ARCHIVE_MAX_DAYS} KST days"
        )));
    }
    let limit = normalize_routine_run_limit(query.limit);
    routines(&state)?
        .archive(query.from, query.to, query.date, limit)
        .await
        .map(Json)
        .map_err(request_error)
}

pub async fn list_routine_runs(
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    Query(query): Query<ListRunsQuery>,
) -> AppResult<Json<RoutineRunsResponse>> {
    let runs = routines(&state)?
        .runs(&routine_id, normalize_routine_run_limit(query.limit))
        .await
        .map_err(request_error)?;
    Ok(Json(RoutineRunsResponse { runs }))
}

pub async fn watch_receipt(
    State(state): State<AppState>,
    Path(run): Path<String>,
) -> AppResult<Json<bool>> {
    let bot = routine_bot_http(&state).ok_or_else(|| AppError::conflict("input unavailable"))?;
    routines(&state)?
        .watch_receipt(&run, bot)
        .await
        .map(Json)
        .map_err(request_error)
}

pub async fn attach_routine(
    State(state): State<AppState>,
    Json(body): Json<AttachRoutineBody>,
) -> AppResult<(StatusCode, HeaderMap, Json<Value>)> {
    let routines = routines(&state)?;
    let (routine, token, first_check) = routines
        .attach(
            body,
            async |agent, mode, choice| check_here(&state, agent, mode, choice).await,
            async |agent, channel| {
                Automations::new(&state)?
                    .routine_requester(&agent, &channel, false)
                    .await
            },
        )
        .await
        .map_err(|error| match error {
            AttachRequestError::Definition(error) => request_error(error),
            AttachRequestError::Requester(error) => error,
        })?;
    let id = routine.id.clone();
    let Json(logged) = logged(&state, &routines, id, LifecycleEvent::Attached).await?;
    let routine = routines.view(routine).await.map_err(request_error)?;
    let mut body = json!({
        "routine": routine,
        "discord_log": logged.discord_log,
        "first_check": first_check,
    });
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
    let (routine, first_check) = routines(&state)?
        .patch(routine_id, body, async |agent, mode, choice| {
            check_here(&state, agent, mode, choice).await
        })
        .await
        .map_err(request_error)?;
    Ok(Json(
        json!({ "routine": routine, "first_check": first_check }),
    ))
}

pub async fn pause_routine(
    State(state): State<AppState>,
    Query(query): Query<ListRoutinesQuery>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let routines = routines(&state)?;
    routines
        .pause(&routine_id, query.caller(&state, false).await?)
        .await
        .map_err(request_error)?;
    logged(&state, &routines, routine_id, LifecycleEvent::Paused).await
}

pub async fn resume_routine(
    State(state): State<AppState>,
    Query(query): Query<ListRoutinesQuery>,
    Path(routine_id): Path<String>,
    Json(body): Json<ResumeRoutineBody>,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let routines = routines(&state)?;
    routines
        .resume(&routine_id, body, query.caller(&state, false).await?)
        .await
        .map_err(request_error)?;
    logged(&state, &routines, routine_id, LifecycleEvent::Resumed).await
}

pub async fn detach_routine(
    State(state): State<AppState>,
    Query(query): Query<ListRoutinesQuery>,
    Path(routine_id): Path<String>,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let routines = routines(&state)?;
    let caller = query.caller(&state, false).await?;
    if caller.user_id.is_none()
        && query.caller_channel_id.is_some()
        && caller.registered_channel == query.caller_channel_id
    {
        return Err(forbidden("routine_requester_thread_required"));
    }
    routines
        .detach(&routine_id, caller)
        .await
        .map_err(request_error)?;
    logged(&state, &routines, routine_id, LifecycleEvent::Detached).await
}

async fn logged(
    state: &AppState,
    routines: &Routines<'_>,
    routine_id: String,
    event: LifecycleEvent,
) -> AppResult<Json<RoutineLifecycleResult>> {
    let discord_log = routine_discord_logger(state)?
        .log_routine_event_by_id(routines.store(), &routine_id, event)
        .await;
    Ok(Json(RoutineLifecycleResult {
        ok: true,
        routine_id,
        discord_log,
    }))
}

pub(super) enum ForwardRun<'a> {
    Manual(
        crate::services::session_forwarding::AuditCaller,
        Option<(&'a str, u64)>,
    ),
    Hook(&'a str, Bytes),
}

const RESTART_KEY: &str = "x-agentdesk-restart-key";

pub(super) async fn forward_run(
    state: &AppState,
    id: &str,
    placement: &RunPlacement,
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
        ForwardRun::Manual(..) => RunEntryPath::Manual,
        ForwardRun::Hook(_, _) => RunEntryPath::Hook,
    };
    let unavailable = |reason| {
        entry_path.record_unavailable(id, reason);
        AppError::conflict("routine execution node unavailable")
    };
    let local = local.ok_or_else(|| unavailable("local_instance_unconfigured"))?;
    let pool = routine_pool(state)?;
    let target = run_target(state, &pool, placement, local)
        .await
        .map_err(|error| AppError::database(error.to_string()))?
        .map_err(unavailable)?;
    if let Err(error) = enforce_receiver_fence(headers, Some(&target), Some(local)) {
        return Ok(Some(error.into_response()));
    }
    let context = ForwardCallerContext::from(state);
    let peer = match resolve_forward_target(&context, Some(&target), &pool).await {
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
        ForwardRun::Manual(..) => "run-now".to_owned(),
        ForwardRun::Hook(token, _) => format!("hook/{}", encode_path_segment(token)),
    };
    let path = format!("/api/routines/{}/{suffix}", encode_path_segment(id));
    let mut request = match trusted_request(&context, &peer, reqwest::Method::POST, &path) {
        Ok(request) => request,
        Err(error) => return Ok(Some(error.into_response())),
    };
    match entry {
        ForwardRun::Manual(caller, source) => {
            request = caller.forward(request);
            if let Some((agent, channel)) = source {
                request = request.query(&[
                    ("agent_id", agent),
                    ("caller_channel_id", &channel.to_string()),
                ]);
            }
            use crate::services::routines::store::RunRequest;
            if matches!(placement.request, RunRequest::Direct | RunRequest::Card(_)) {
                request = request.header("x-agentdesk-dashboard-action", "1");
                if let RunRequest::Card(at) = &placement.request {
                    request = request.header(RESTART_KEY, at.to_rfc3339());
                }
            }
        }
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
    dashboard: Option<axum::Extension<crate::api_caller_observability::DashboardAction>>,
    State(state): State<AppState>,
    Path(routine_id): Path<String>,
    Query(query): Query<ListRoutinesQuery>,
    headers: HeaderMap,
    principal: Option<axum::Extension<crate::api_caller_observability::RequestPrincipal>>,
) -> AppResult<Response> {
    let caller = crate::api_caller_observability::RequestPrincipal::audit_caller(
        principal.as_ref().map(|p| &p.0),
        &headers,
    );
    ensure_routine_runtime_runnable(&state.config.routines)?;

    let routines = routines(&state)?;
    let mut placement = routines
        .run_now_placement(&routine_id)
        .await
        .map_err(request_error)?;
    let source = query
        .agent_id
        .as_deref()
        .zip(query.caller_channel_id)
        .filter(|(agent, channel)| {
            *channel != 0 && headers.get("x-agent-id").is_none_or(|v| v == *agent)
        });
    if dashboard.is_some() && query.agent_id.is_none() && query.caller_channel_id.is_none() {
        placement.request = match headers.get(RESTART_KEY) {
            Some(value) => RunRequest::Card(
                value
                    .to_str()
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| AppError::bad_request("invalid restart time"))?,
            ),
            None => RunRequest::Direct,
        };
    } else if headers.contains_key(RESTART_KEY) {
        return Err(forbidden("routine_restart_requires_dashboard"));
    }
    if let Some(response) = forward_run(
        &state,
        &routine_id,
        &placement,
        &headers,
        ForwardRun::Manual(caller.clone(), source),
    )
    .await?
    {
        return Ok(response);
    }
    use crate::services::routines::store::RunRequest;
    if let Some((agent, channel)) = source
        && let Ok(automations) = Automations::new(&state)
        && let Ok((_, Some(turn))) = automations
            .routine_turn(agent, &channel.to_string(), true)
            .await
        && let Some(at) = turn.human_message_at()
    {
        placement.request = RunRequest::Message(at);
    }
    if placement.wake_on_check {
        routines
            .restart_watch(&routine_id, &placement)
            .await
            .map_err(request_error)?;
        return Ok((
            axum::http::StatusCode::ACCEPTED,
            Json(json!({"outcome":{"routine_id":routine_id,"action":"check","status":"queued"}})),
        )
            .into_response());
    }
    let outcome = routines
        .run_now(&routine_id, &placement, caller)
        .await
        .map_err(request_error)?;
    let discord_log = log_run(&state, &routines, &outcome).await?;
    Ok(Json(json!({ "outcome": outcome, "discord_log": discord_log })).into_response())
}
