use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::agents_turn_target::rotation;
use super::respond::{POOL_UNAVAILABLE, fail, ok, require_db_pool};
use super::{AppState, agents_turn_target::start_metadata};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::domain::outbound::key::ManualOutboundDeliveryId;
use crate::domain::provider::ProviderKind;
use crate::error::{AppError, AppResult};
use crate::services::agents::input_result::metadata_origin_id;
use crate::services::agents::query::{
    AgentQueryLookupError, agent_exists_pg, find_diag_session_pg, list_agent_skills_pg,
    load_agent_dispatched_sessions_pg, load_agent_timeline_pg,
};
use crate::services::agents::serialization::{
    AgentDispatchedSessionsResponse, AgentSkillsResponse, AgentTimelineResponse,
};
use crate::services::agents::turn::{AgentTurnStatus, load_agent_turn_status_pg};
use crate::services::automation::list::Automations;
use crate::services::chat::command_audit::CommandActor;
use crate::services::chat::handoff::{AgentCommandRequest, send_agent_handoff};
use crate::services::chat::status::turn_busy;
use crate::services::observability::session_inventory::{
    derive_visual_status, load_child_inventory_by_parent_key_pg,
};
use crate::utils::api::bad_request;

#[derive(Debug, Deserialize)]
pub struct TimelineQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct StartAgentTurnBody {
    pub prompt: String,
    #[serde(default)]
    pub new_session: bool,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
    pub dm_user_id: Option<Value>,
    #[serde(default)]
    pub origin_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AgentHandoffBody {
    pub from_channel_id: Option<u64>,
    pub from_agent_id: String,
    pub prompt: String,
    #[serde(default)]
    pub channel_kind: Option<String>,
    #[serde(default)]
    pub prefix: Option<bool>,
    #[serde(default)]
    pub expect_reply: Option<bool>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    #[serde(default)]
    pub origin_id: Option<String>,
    #[serde(default)]
    pub delegation: Option<bool>,
    #[serde(default)]
    pub parent_turn_id: Option<String>,
    #[serde(default)]
    pub message_kind: Option<crate::domain::agent_handoff::HandoffMessageKind>,
    #[serde(default)]
    pub interrupt_policy: Option<crate::domain::agent_handoff::InterruptPolicy>,
    #[serde(default)]
    pub requester_channel_id: Option<String>,
    #[serde(default)]
    pub next_check_at: Option<String>,
    #[serde(default)]
    pub supersedes_origin_id: Option<String>,
}

pub async fn agent_diag(
    State(state): State<AppState>,
    Path(identifier): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;

    let session = match find_diag_session_pg(pool, &identifier).await {
        Ok(Some(session)) => session,
        Ok(None) => {
            return Err(AppError::not_found("agent/channel session not found"));
        }
        Err(error) => {
            return Err(AppError::database(format!("query diag session: {error}")));
        }
    };

    let now = Utc::now();
    let last_tool_elapsed_secs = session
        .last_tool_at
        .map(|last| now.signed_duration_since(last).num_seconds().max(0));

    let child_inventory = load_child_inventory_by_parent_key_pg(pool, &session.session_key)
        .await
        .unwrap_or_default();
    let effective_active_children =
        child_inventory.effective_active_children(session.active_children);
    let visual = derive_visual_status(
        session.status.as_deref(),
        turn_busy(session.runtime_channel_id.as_deref()),
        effective_active_children,
    );
    let oldest_child_spawned_at = child_inventory
        .alive
        .iter()
        .filter_map(|child| child.spawned_at)
        .min()
        .map(|value| value.to_rfc3339());

    let session_provider_kind = session.provider.as_deref().and_then(ProviderKind::from_str);
    let watcher_snapshot = match (
        state.health_registry.as_ref(),
        session
            .thread_channel_id
            .as_deref()
            .and_then(|raw| raw.trim().parse::<u64>().ok()),
    ) {
        (Some(registry), Some(channel_num)) => match session_provider_kind {
            Some(provider) => {
                registry
                    .snapshot_watcher_state_for_provider(&provider, channel_num)
                    .await
            }
            None => registry.snapshot_watcher_state(channel_num).await,
        },
        _ => None,
    };
    let watcher_snapshot_json = watcher_snapshot
        .as_ref()
        .and_then(|snapshot| serde_json::to_value(snapshot).ok());
    let relay_stall_state = watcher_snapshot_json
        .as_ref()
        .and_then(|value| value.get("relay_stall_state").cloned());
    let pending_queue_depth = watcher_snapshot_json
        .as_ref()
        .and_then(|value| value.get("relay_health"))
        .and_then(|value| value.get("queue_depth"))
        .and_then(serde_json::Value::as_u64);
    Ok((
        StatusCode::OK,
        Json(json!({
            "target": identifier,
            "agent_id": session.agent_id,
            "agent_name": session.agent_name,
            "provider": session.provider,
            "session_key": session.session_key,
            "status": session.status,
            "visual_status": visual.display(),
            "visual_status_emoji": visual.emoji(),
            "visual_status_code": visual.code(),
            "thread_channel_id": session.thread_channel_id,
            "created_at": session.created_at.map(|value| value.to_rfc3339()),
            "last_tool_at": session.last_tool_at.map(|value| value.to_rfc3339()),
            "last_tool_elapsed_secs": last_tool_elapsed_secs,
            "active_children": effective_active_children,
            "recorded_active_children": session.active_children,
            "oldest_child_spawned_at": oldest_child_spawned_at,
            "children": child_inventory,
            "relay_stall_state": relay_stall_state,
            "pending_queue_depth": pending_queue_depth,
        })),
    ))
}

fn lookup_error(error: impl Into<AgentQueryLookupError>) -> AppError {
    match error.into() {
        AgentQueryLookupError::AgentNotFound => AppError::not_found("agent not found"),
        AgentQueryLookupError::Query(error) => AppError::database(format!("query: {error}")),
    }
}

pub async fn agent_skills(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentSkillsResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    if !agent_exists_pg(pool, &id).await.map_err(lookup_error)? {
        return Err(lookup_error(AgentQueryLookupError::AgentNotFound));
    }
    let skills = list_agent_skills_pg(pool, &id)
        .await
        .map_err(lookup_error)?;
    Ok(ok(AgentSkillsResponse {
        total_count: skills.len(),
        skills,
        shared_skills: Vec::new(),
    }))
}

pub async fn agent_dispatched_sessions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentDispatchedSessionsResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let guild_id = state
        .config
        .onboarding
        .effective_guild_id(&state.config.discord);
    let sessions = load_agent_dispatched_sessions_pg(pool, &id, guild_id)
        .await
        .map_err(lookup_error)?;
    Ok(ok(AgentDispatchedSessionsResponse { sessions }))
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct AgentTurnResponse {
    #[serde(flatten)]
    status: AgentTurnStatus,
    turn_presence: Value,
}

pub async fn agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let (status, bindings) = load_agent_turn_status_pg(pool, &id, turn_busy)
        .await
        .map_err(lookup_error)?;
    Ok(ok(json!(AgentTurnResponse {
        status,
        turn_presence: super::agents_turn_target::turn_presence(&bindings, &id),
    })))
}

pub async fn start_agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    principal: Option<Extension<crate::api_caller_observability::RequestPrincipal>>,
    body: Result<Json<StartAgentTurnBody>, axum::extract::rejection::JsonRejection>,
) -> (StatusCode, Json<serde_json::Value>) {
    let body = match body {
        Ok(Json(body)) => body,
        Err(error) => return fail(StatusCode::BAD_REQUEST, error.body_text()),
    };
    let notice = super::imessage_input_notice::notice_line(body.source.as_deref(), &body.prompt);
    let not_echoed = |channel, reason: &str| {
        super::imessage_input_notice::not_echoed(notice.as_deref(), channel, "start", reason)
    };
    let prompt = body.prompt.trim();
    if prompt.is_empty() {
        not_echoed(0, "empty_prompt");
        return fail(StatusCode::BAD_REQUEST, "prompt is required");
    }
    let metadata =
        start_metadata(body.metadata, body.origin_id, body.dm_user_id).and_then(|metadata| {
            if body.new_session && metadata_origin_id(metadata.as_ref()).is_none() {
                start_metadata(metadata, Some(rotation::new_origin()), None)
            } else {
                Ok(metadata)
            }
        });
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(response) => {
            not_echoed(0, "invalid_target_or_metadata");
            return response;
        }
    };
    let declared = (body.source.as_deref(), metadata.as_ref());
    if let Some(refused) =
        super::agents_turn_deliver::refuse_decision_source(declared.0, declared.1)
    {
        return refused;
    }

    let provider_override = body.provider.as_deref().map(str::trim);
    if let Some(raw) = provider_override
        && crate::domain::provider::ProviderKind::from_str(raw).is_none()
    {
        return fail(
            StatusCode::BAD_REQUEST,
            format!("unsupported provider override: {raw}"),
        );
    }
    let channel_override = body.channel_id.as_deref().map(str::trim);
    if let Some(raw) = channel_override
        && (!raw.bytes().all(|b| b.is_ascii_digit()) || raw.parse::<u64>().unwrap_or(0) == 0)
    {
        return fail(
            StatusCode::FORBIDDEN,
            format!("channel override {raw} is not allowed for agent {id}"),
        );
    }

    if let Some(metadata_agent_id) = metadata
        .as_ref()
        .and_then(|value| value.get("agent_id"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && metadata_agent_id != id.trim()
    {
        not_echoed(0, "agent_identity_mismatch");
        return fail(
            StatusCode::FORBIDDEN,
            format!(
                "metadata.agent_id '{metadata_agent_id}' does not match requested agent '{}'",
                id.trim()
            ),
        );
    }

    let Some(pool) = state.pg_pool_ref() else {
        not_echoed(0, "pool_unavailable");
        return fail(StatusCode::SERVICE_UNAVAILABLE, POOL_UNAVAILABLE);
    };
    let mut target = match super::agents_turn_target::resolve_agent_turn_target(
        pool,
        state.health_registry.as_deref(),
        &id,
        provider_override,
        channel_override,
    )
    .await
    {
        Ok(target) => target,
        Err(response) => {
            not_echoed(0, "invalid_target_or_metadata");
            return response;
        }
    };
    let channel_id_num = target.channel_id;
    if let Some(response) = super::agents_turn_target::check_http_start(
        &mut target,
        (body.source.as_deref(), metadata.as_ref()),
        &id,
        channel_override,
    )
    .await
    {
        not_echoed(channel_id_num, "invalid_target_or_metadata");
        return response;
    }

    let Some(registry) = state.health_registry.as_deref() else {
        not_echoed(channel_id_num, "runtime_unavailable");
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "discord runtime health registry unavailable",
        );
    };

    let origin = metadata_origin_id(metadata.as_ref());
    let caller = principal
        .and_then(|Extension(principal)| principal.claimed_agent_id)
        .unwrap_or_else(|| "anonymous".into());
    let rotation = body.new_session.then(|| rotation::Rotation {
        node: state.cluster_instance_id.clone().unwrap_or_default(),
        agent: id.clone(),
        provider: provider_override.map(str::to_owned),
        channel_id: channel_id_num,
        actor: format!("api:{caller}"),
        prompt: prompt.to_owned(),
        source: body.source.clone(),
        metadata: metadata.clone(),
        cleared: false,
        attempts: 0,
        round: uuid::Uuid::new_v4(),
    });
    let start = match target
        .prepare_http_start(registry, body.source, metadata)
        .await
    {
        Ok(start) => start,
        Err(error) => {
            not_echoed(channel_id_num, "runtime_unavailable");
            return start_error(error);
        }
    };
    let success = |turn_id: String, status: &str, cleared: bool| {
        let mut response = json!({"ok":true, "turn_id":turn_id, "status":status, "channel_id":channel_id_num.to_string()});
        if cleared {
            response["session_cleared"] = json!(true);
        }
        (StatusCode::OK, Json(response))
    };
    let retryable_error = |error: String| {
        not_echoed(channel_id_num, "backend_error");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": error, "retryable": true})),
        )
    };
    let _origin_guard = if let Some(origin) = origin {
        let guard = rotation::STARTS
            .lock_for(&format!("{channel_id_num}:{origin}"))
            .lock_owned()
            .await;
        match start.previous(pool, &origin).await {
            Ok(Some((turn_id, status))) => return success(turn_id, status, false),
            Ok(None) => Some(guard),
            Err(error) => return retryable_error(error),
        }
    } else {
        None
    };
    if let Some(rotation) = rotation {
        match rotation.defer(pool, start.hold().await.is_some()).await {
            Ok(true) => return success(start.turn_id(), "queued", false),
            Ok(false) => {}
            Err(error) => return retryable_error(error),
        }
        if let Err(error) = Box::pin(start.clear(&rotation.actor)).await {
            not_echoed(channel_id_num, "clear_unconfirmed");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok":false, "status":"clear_unconfirmed", "session_cleared":false,
                    "error":error, "retryable":true
                })),
            );
        }
    }
    match Box::pin(start.start(prompt.to_string())).await {
        Ok(outcome) => {
            super::imessage_input_notice::echo(
                pool,
                channel_id_num,
                &format!("turn:{}", outcome.turn_id),
                notice.as_deref(),
            )
            .await;
            success(outcome.turn_id, outcome.status.as_str(), body.new_session)
        }
        Err(error) => {
            not_echoed(channel_id_num, "backend_error");
            start_error(error)
        }
    }
}

fn start_error(error: crate::services::chat::HeadlessTurnStartError) -> (StatusCode, Json<Value>) {
    match error {
        crate::services::chat::HeadlessTurnStartError::Conflict(error)
        | crate::services::chat::HeadlessTurnStartError::SetupFailed(error) => (
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "error": error, "status": "conflict"})),
        ),
        crate::services::chat::HeadlessTurnStartError::InvalidTarget(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"ok": false, "error": error, "status": "invalid_target"})),
        ),
        crate::services::chat::HeadlessTurnStartError::Internal(error) => {
            fail(StatusCode::SERVICE_UNAVAILABLE, error)
        }
    }
}

#[path = "agents_stop.rs"]
mod stop;
#[cfg(test)]
pub(crate) use stop::AgentTurnStopResponse;
pub use stop::stop_agent_turn;

pub async fn agent_timeline(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<TimelineQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;

    let limit = params.limit.unwrap_or(30);
    let events = load_agent_timeline_pg(pool, &id, limit)
        .await
        .map_err(lookup_error)?;
    Ok(ok(json!(AgentTimelineResponse { events })))
}

#[cfg(all(test, unix))]
mod live_transcript_tests;
mod transcripts;
pub use transcripts::{
    LiveTurns, agent_live_transcripts, agent_transcript_detail, agent_transcripts,
};

#[derive(Debug, Deserialize)]
pub struct AgentMessageBody {
    pub from_channel_id: Option<u64>,
    pub from_agent_id: String,
    pub message: String,
    #[serde(default)]
    pub channel_kind: Option<String>,
    #[serde(default)]
    pub prefix: Option<bool>,
    #[serde(default)]
    pub expect_reply: Option<bool>,
    pub correlation_id: Option<String>,
    pub semantic_event_id: Option<String>,
}

pub async fn agent_message(
    State(state): State<super::AppState>,
    axum::extract::Path(to_agent_id): axum::extract::Path<String>,
    principal: Option<axum::Extension<RequestPrincipal>>,
    axum::Json(body): axum::Json<AgentMessageBody>,
) -> (StatusCode, Json<serde_json::Value>) {
    let delivery_id = match ManualOutboundDeliveryId::parse_optional(
        body.correlation_id.as_deref(),
        body.semantic_event_id.as_deref(),
    ) {
        Ok(id) => id,
        Err(error) => return bad_request(error),
    };
    let Some(pool) = state.pg_pool_ref() else {
        return super::respond::pool_unavailable();
    };
    let Some(registry) = state.health_registry.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Discord not available (standalone mode)"})),
        );
    };

    let channel_kind = match crate::domain::agent_handoff::AgentHandoffChannelKind::parse(
        body.channel_kind.as_deref(),
    ) {
        Ok(channel_kind) => channel_kind,
        Err(error) => return bad_request(error),
    };

    let (strength, claimed) = principal.map_or((AuthStrength::None, None), |p| {
        (p.0.auth_strength, p.0.claimed_caller())
    });
    let claimed = claimed.or_else(|| Some(body.from_agent_id.trim().to_owned()));
    match send_agent_handoff(
        registry,
        pool,
        AgentCommandRequest {
            from_channel_id: body.from_channel_id,
            from_agent_id: &body.from_agent_id,
            to_agent_id: &to_agent_id,
            message: &body.message,
            channel_kind,
            prefix: body.prefix.unwrap_or(true),
            expect_reply: body.expect_reply,
            delivery_id,
        },
        CommandActor::new(strength, claimed),
    )
    .await
    {
        Ok(response) => (StatusCode::OK, Json(response.to_value())),
        Err(error) => (error.status(), Json(error.body())),
    }
}

mod handoff;
pub use handoff::AgentHandoffRequest;

pub async fn agent_handoff(
    State(state): State<super::AppState>,
    axum::extract::Path(to_agent_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<AgentHandoffRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    use crate::services::session_forwarding as forward;
    use handoff::Requester;
    let (mut body, approved) = match request {
        AgentHandoffRequest::Direct(body) => (*body, None),
        AgentHandoffRequest::Forwarded(work) => {
            match work.receive(&state, &headers, &to_agent_id).await {
                Ok((body, requester)) => (body, Some(requester)),
                Err(error) => return error,
            }
        }
    };
    let declared = (body.source.as_deref(), body.metadata.as_ref());
    if let Some(refused) =
        super::agents_turn_deliver::refuse_decision_source(declared.0, declared.1)
    {
        return refused;
    }
    let notice = super::imessage_input_notice::notice_line(body.source.as_deref(), &body.prompt);
    let not_echoed = |reason: &str| {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "handoff", reason)
    };
    let Some(pool) = state.pg_pool_ref() else {
        not_echoed("pool_unavailable");
        return super::respond::pool_unavailable();
    };
    let Some(registry) = state.health_registry.as_ref() else {
        not_echoed("runtime_unavailable");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Discord not available (standalone mode)"})),
        );
    };

    let channel_kind = match crate::domain::agent_handoff::AgentHandoffChannelKind::parse(
        body.channel_kind.as_deref(),
    ) {
        Ok(channel_kind) => channel_kind,
        Err(error) => {
            not_echoed("invalid_channel_kind");
            return bad_request(error);
        }
    };

    use crate::services::agents::delegation::{
        DelegationTerms, HandoffOrigin, forget_refused, handoff_origin, require_superseded_stopped,
        thread_worker::runs_in_own_thread,
    };
    use crate::services::chat::handoff::{ThreadWorkerHandoff, start_agent_handoff_turn};
    let delegates = body.delegation == Some(true);
    let own_thread = runs_in_own_thread(delegates, &body.from_agent_id, &to_agent_id);
    let refuse = |(status, error): (u16, &str)| {
        not_echoed(error);
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
        fail(status, error)
    };
    let mut admission = None;
    let unavailable = || refuse((503, "delegation_state_unavailable"));
    let forwarded = approved.is_some();
    let (prepared, requester) = if let Some(work) = approved {
        match work.resume(pool, &mut body, &to_agent_id).await {
            Ok(origin) => (origin, work),
            Err(reason) => return refuse(reason),
        }
    } else {
        let supersedes = body.supersedes_origin_id.as_deref();
        let terms = match DelegationTerms::from_request(
            delegates,
            &body.from_agent_id,
            body.expect_reply,
            body.next_check_at.as_deref(),
            supersedes,
        ) {
            Ok(terms) => terms,
            Err(error) => return refuse((400, error)),
        };
        if let Err(refusal) =
            require_superseded_stopped(pool, &body.from_agent_id, supersedes).await
        {
            return refuse(refusal);
        }
        use super::agents_turn_target::{delegation_requester, delegation_worker};
        let requested = body.requester_channel_id.as_deref();
        let requester =
            match delegation_requester(pool, registry, &body.from_agent_id, delegates, requested)
                .await
            {
                Ok(requester) => requester,
                Err(refused) => return refused,
            };
        let metadata = match body.interrupt_policy {
            Some(policy) => match policy.place(body.metadata.clone()) {
                Ok(metadata) => Some(metadata),
                Err(error) => return fail(StatusCode::BAD_REQUEST, error),
            },
            None => body.metadata.clone(),
        };
        let caller = body.origin_id.as_deref().map(str::trim);
        if delegates && let Some(id) = caller.filter(|id| !id.is_empty() && !id.contains('\0')) {
            use crate::db::postgres::PooledAdvisoryLock;
            admission = match PooledAdvisoryLock::acquire(pool, "delegation_accept", id).await {
                Ok(lock) => Some(lock),
                Err(_) => return refuse((503, "delegation_state_unavailable")),
            };
        }
        let mut prepared = match handoff_origin(
            pool,
            &body.from_agent_id,
            &to_agent_id,
            delegates,
            body.origin_id.as_deref(),
            metadata,
            requester
                .as_ref()
                .map(|target| (target.channel_id, target.provider.clone())),
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(refusal) => return refuse(refusal),
        };

        let reused =
            match delegation_worker(pool, &body.from_agent_id, &mut prepared, own_thread).await {
                Ok(worker) => worker,
                Err(reason) => return refuse(reason),
            };
        let requested_parent = body.parent_turn_id.as_deref();
        let parent_turn_id = match &requester {
            Some(target) => {
                target
                    .handoff_parent_turn_id(pool, registry, &body.from_agent_id, requested_parent)
                    .await
            }
            None => {
                super::agents_turn_target::handoff_parent_turn_id(
                    pool,
                    registry,
                    prepared.requester_bindings.as_ref(),
                    &body.from_agent_id,
                    requested_parent,
                )
                .await
            }
        };
        let mut terms = terms.with_parent(parent_turn_id.as_deref());
        let thread_parent = requester.as_ref().map(|target| target.logical_channel());
        if let Some(d) = &prepared.delegation {
            terms.title = crate::services::agents::delegation::request_title(&body.prompt);
            terms.requester_channel = d.origin.requester_channel;
            terms.requester_provider = d.requester_provider.as_str().to_owned();
            if let Ok(automations) = Automations::new(&state) {
                terms.requester_user = automations.channel_user(terms.requester_channel).await;
            }
        }
        let private = requester.as_ref().is_some_and(|target| target.private());
        (
            prepared,
            Requester {
                terms,
                parent: thread_parent,
                private,
                reused,
            },
        )
    };
    let HandoffOrigin {
        metadata,
        delegation,
        accept_card_message_id: card_id,
        mut route,
        ..
    } = prepared;
    let card_title = requester.terms.title.clone();
    let thread_parent = requester.parent;
    let reused = requester.reused.as_ref();
    let mut remote = None;
    let mut target_bindings = None;
    if let Some(d) = &delegation {
        use crate::services::chat::handoff::handoff_channel;
        use crate::services::session_host::thread_host;
        let agent = to_agent_id.trim();
        let (provider, channel) = if own_thread {
            let parent = thread_parent.unwrap_or(d.origin.requester_channel);
            (
                d.requester_provider.clone(),
                reused.map_or(parent, |w| w.thread),
            )
        } else {
            let bindings =
                match crate::db::agents::load_agent_channel_bindings_pg(pool, agent).await {
                    Ok(Some(bindings)) => bindings,
                    Ok(None) => return refuse((404, "agent not found")),
                    Err(_) => return unavailable(),
                };
            let (_, provider, channel) = match handoff_channel(&bindings, agent, channel_kind) {
                Ok(target) => target,
                Err(error) => return (error.status(), Json(error.body())),
            };
            target_bindings = Some(bindings);
            (provider, channel)
        };
        let mut context = forward::ForwardCallerContext::from(&state);
        if context.cluster_instance_id.is_none() {
            context.cluster_instance_id = crate::config::session_hosts::local_node();
        }
        let local = context.cluster_instance_id.as_deref();
        use super::agents_turn_deliver::card::handoff_owner;
        let raw = channel.to_string();
        let owner = match handoff_owner(&context, pool, agent, provider.as_str(), &raw).await {
            Ok(node) => node,
            Err(error) => return error,
        };
        let owner = owner.or_else(|| {
            let logical = reused.map_or(channel, |w| w.parent);
            thread_host::execution_for(logical, &provider)
                .endpoint()
                .map(|e| e.execution_node)
        });
        if owner.is_some() && local.is_none_or(|id| id.trim().is_empty()) {
            return unavailable();
        }
        if let Err(error) = forward::enforce_receiver_fence(&headers, owner.as_deref(), local) {
            return error;
        }
        if let Some(owner) = owner
            && Some(owner.trim()) != local.map(str::trim)
        {
            remote = Some((context, owner));
        }
    }
    let result = async {
        if let Some((context, owner)) = remote {
            drop(route);
            body.metadata = metadata;
            body.interrupt_policy = None;
            return requester
                .forward(pool, &context, to_agent_id.trim(), &owner, body)
                .await;
        }
        let Requester {
            terms,
            private,
            reused,
            ..
        } = requester;
        let header = body
            .prefix
            .unwrap_or(true)
            .then_some(body.message_kind.unwrap_or_default());
        let minted = route.is_none();
        let started = match &delegation {
            Some(delegation) if own_thread => {
                let handoff = ThreadWorkerHandoff {
                    agent_id: &to_agent_id,
                    prompt: &body.prompt,
                    header,
                    expect_reply: body.expect_reply,
                    source: body.source,
                    metadata,
                    terms,
                    delegation,
                    parent: thread_parent.unwrap_or(delegation.origin.requester_channel),
                    private,
                    reused,
                };
                Box::pin(handoff.start(registry, pool, route.take())).await
            }
            _ => {
                start_agent_handoff_turn(
                    registry,
                    pool,
                    body.from_channel_id,
                    &body.from_agent_id,
                    &to_agent_id,
                    target_bindings,
                    &body.prompt,
                    channel_kind,
                    header,
                    body.expect_reply,
                    body.source,
                    metadata,
                    &terms,
                    route.as_mut(),
                )
                .await
            }
        };
        let never_started = (started.as_ref().err())
            .is_some_and(|error| error.status() != StatusCode::SERVICE_UNAVAILABLE);
        if let (true, Some(delegation)) = (never_started && minted, &delegation)
            && let Err(error) = forget_refused(pool, &delegation.origin).await
        {
            tracing::warn!(%error, "refused delegation keeps its record");
        }
        if let Some(route) = route {
            let settled = if never_started {
                route.rollback().await
            } else {
                route.commit().await
            };
            if let Err(error) = settled {
                tracing::warn!(%error, "delegation route settlement failed");
                return Err(fail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "delegation_route_unavailable",
                ));
            }
        }
        match started {
            Ok(response) => {
                super::imessage_input_notice::echo(
                    pool,
                    response.channel_id_num,
                    &format!("turn:{}", response.turn_id),
                    notice.as_deref(),
                )
                .await;
                Ok((response.channel_id_num, response.to_value()))
            }
            Err(error) => {
                not_echoed("backend_error");
                Err((error.status(), Json(error.body())))
            }
        }
    }
    .await;
    let reply = match result {
        Ok((worker, mut value)) => {
            if let Some(d) = delegation {
                value["origin_id"] = json!(d.origin.id());
                if forwarded {
                    value["channel_id"] = json!(worker.to_string());
                } else {
                    use crate::services::chat::delegation_card::accept_card;
                    let card = accept_card(
                        pool,
                        registry,
                        &d,
                        worker,
                        card_id,
                        &card_title,
                        thread_parent,
                    )
                    .await;
                    value["accept_card"] = match card {
                        Ok(message_id) => json!({"message_id": message_id}),
                        Err(error) => json!({"error": error}),
                    };
                }
            }
            (StatusCode::OK, Json(value))
        }
        Err(error) => error,
    };
    if let Some(lock) = admission
        && let Err(error) = lock.unlock().await
    {
        tracing::warn!(%error, "delegation admission unlock failed");
    }
    reply
}

#[cfg(all(test, unix))]
#[path = "agents_host_guard_tests.rs"]
mod host_guard_tests;
