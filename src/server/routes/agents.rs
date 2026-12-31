use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

use super::agents_turn_deliver::refuse_decision_source;
use super::agents_turn_target::rotation;
use super::respond::{self, Reply, fail, ok, require_db_pool};
use super::{AppState, agents_turn_target::start_metadata};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::domain::agent_handoff::AgentHandoffChannelKind;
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
use crate::services::chat::status::{HealthRegistry, turn_busy};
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

pub async fn agent_diag(
    State(state): State<AppState>,
    Path(identifier): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;

    let session = find_diag_session_pg(pool, &identifier)
        .await
        .map_err(|error| AppError::database(format!("query diag session: {error}")))?
        .ok_or_else(|| AppError::not_found("agent/channel session not found"))?;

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

    let provider = session.provider.as_deref().and_then(ProviderKind::from_str);
    let channel = session
        .thread_channel_id
        .as_deref()
        .and_then(|raw| raw.trim().parse().ok());
    let watcher_snapshot = match channel {
        Some(channel) => {
            super::watcher_snapshot(state.health_registry.as_deref(), provider.as_ref(), channel)
                .await
        }
        None => None,
    };
    let watcher = serde_json::to_value(watcher_snapshot).unwrap_or_default();
    let relay_stall_state = watcher.get("relay_stall_state");
    let pending_queue_depth = watcher["relay_health"]["queue_depth"].as_u64();
    Ok(ok(json!({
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
    })))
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
    let (status, turn_presence) = load_agent_turn_status_pg(
        pool,
        &id,
        turn_busy,
        super::agents_turn_target::turn_presence,
    )
    .await
    .map_err(lookup_error)?;
    Ok(ok(json!(AgentTurnResponse {
        status,
        turn_presence,
    })))
}

pub async fn start_agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    principal: Option<Extension<crate::api_caller_observability::RequestPrincipal>>,
    dashboard: Option<Extension<crate::api_caller_observability::DashboardAction>>,
    body: Result<Json<StartAgentTurnBody>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, Reply> {
    let Json(body) = body.map_err(|error| fail(StatusCode::BAD_REQUEST, error.body_text()))?;
    let notice = super::imessage_input_notice::notice_line(body.source.as_deref(), &body.prompt);
    let not_echoed = |channel, reason: &str| {
        super::imessage_input_notice::not_echoed(notice.as_deref(), channel, "start", reason)
    };
    let prompt = body.prompt.trim();
    if prompt.is_empty() {
        not_echoed(0, "empty_prompt");
        return Err(fail(StatusCode::BAD_REQUEST, "prompt is required"));
    }
    let metadata =
        start_metadata(body.metadata, body.origin_id, body.dm_user_id).and_then(|metadata| {
            if body.new_session && metadata_origin_id(metadata.as_ref()).is_none() {
                start_metadata(metadata, Some(rotation::new_origin()), None)
            } else {
                Ok(metadata)
            }
        });
    let invalid_target = |_: &Reply| not_echoed(0, "invalid_target_or_metadata");
    let mut metadata = metadata.inspect_err(invalid_target)?;
    if let Some(fields) = metadata.as_mut().and_then(Value::as_object_mut) {
        fields.remove("auto_conversation");
        fields.remove("auto_conversation_text");
    }
    if let Some(refused) = refuse_decision_source(body.source.as_deref(), metadata.as_ref()) {
        return Err(refused);
    }

    let provider_override = body.provider.as_deref().map(str::trim);
    if let Some(raw) = provider_override
        && crate::domain::provider::ProviderKind::from_str(raw).is_none()
    {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            format!("unsupported provider override: {raw}"),
        ));
    }
    let channel_override = body.channel_id.as_deref().map(str::trim);
    if let Some(raw) = channel_override
        && (!raw.bytes().all(|b| b.is_ascii_digit()) || raw.parse::<u64>().unwrap_or(0) == 0)
    {
        return Err(fail(
            StatusCode::FORBIDDEN,
            format!("channel override {raw} is not allowed for agent {id}"),
        ));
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
        return Err(fail(
            StatusCode::FORBIDDEN,
            format!(
                "metadata.agent_id '{metadata_agent_id}' does not match requested agent '{}'",
                id.trim()
            ),
        ));
    }

    let pool = respond::turn_pool(state.pg_pool_ref())
        .inspect_err(|_| not_echoed(0, "pool_unavailable"))?;
    let mut target = super::agents_turn_target::resolve_agent_turn_target(
        pool,
        state.health_registry.as_deref(),
        &id,
        provider_override,
        channel_override,
    )
    .await
    .inspect_err(invalid_target)?;
    let channel_id_num = target.channel_id;
    let logical_channel = target.logical_channel();
    let automatic = provider_override.is_none()
        && (dashboard.is_some()
            || principal
                .as_ref()
                .is_some_and(|p| p.0.auth_strength != AuthStrength::None))
        && crate::services::chat::models::auto::ordinary_api_source(
            body.source.as_deref(),
            metadata.as_ref(),
        );
    let (auto_mode, existing_assignment) = if automatic {
        crate::db::agents::auto_channel_status(pool, channel_id_num, logical_channel)
            .await
            .map_err(|_| {
                fail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "automatic channel state unavailable",
                )
            })?
    } else {
        (false, None)
    };
    let pick_before_start = auto_mode && !body.new_session;
    let precheck = if pick_before_start {
        super::agents_turn_target::check_http_start_permission(
            &mut target,
            metadata.as_ref(),
            &id,
            channel_override,
        )
        .await
    } else {
        super::agents_turn_target::check_http_start(
            &mut target,
            metadata.as_ref(),
            &id,
            channel_override,
        )
        .await
    };
    if let Some(response) = precheck {
        not_echoed(channel_id_num, "invalid_target_or_metadata");
        return Err(response);
    }

    let Some(registry) = state.health_registry.as_deref() else {
        not_echoed(channel_id_num, "runtime_unavailable");
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "discord runtime health registry unavailable",
        ));
    };

    if auto_mode || existing_assignment.is_some() {
        let share_text = dashboard.is_some();
        let fields = metadata.get_or_insert_with(|| json!({}));
        fields["auto_conversation"] = true.into();
        fields["auto_conversation_text"] = share_text.into();
    }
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
        notified_reasons: Default::default(),
        round: uuid::Uuid::new_v4(),
    });
    let success = |turn_id: String, status: &str, cleared: bool| {
        let mut response = json!({"ok":true, "turn_id":turn_id, "status":status, "channel_id":channel_id_num.to_string()});
        if cleared {
            response["session_cleared"] = json!(true);
        }
        Ok(Json(response))
    };
    let retryable_error = |error: String| {
        not_echoed(channel_id_num, "backend_error");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": error, "retryable": true})),
        )
    };
    let _origin_guard = if let Some(origin) = origin.as_deref() {
        Some(
            rotation::STARTS
                .lock_for(&format!("{channel_id_num}:{origin}"))
                .lock_owned()
                .await,
        )
    } else {
        None
    };
    let mut already_accepted = false;
    if pick_before_start && let Some(origin) = origin.as_deref() {
        use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
        let channels = [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ]
        .map(|provider| OriginChannel {
            provider: provider.as_str().into(),
            channel_id: channel_id_num,
        });
        match lookup(pool, &id, origin, &channels)
            .await
            .map_err(retryable_error)?
        {
            Some(InputResult::Terminal(receipt) | InputResult::Retained(receipt)) => {
                return success(receipt.turn_id, "started", false);
            }
            Some(InputResult::Running { execution_id, .. }) => {
                return success(execution_id, "started", false);
            }
            Some(InputResult::Accepted { .. }) => already_accepted = true,
            None => {}
        }
    }
    let selected_early = pick_before_start && !already_accepted;
    let mut start = if selected_early {
        super::agents_turn_target::prepare_automatic_http_start(
            pool,
            registry,
            &id,
            channel_id_num,
            prompt,
            (body.source.clone(), metadata.clone()),
        )
        .await
        .map_err(|(status, error)| fail(status, error))?
    } else {
        target
            .prepare_http_start(registry, body.source.clone(), metadata.clone())
            .await
            .map_err(|error| {
                not_echoed(channel_id_num, "runtime_unavailable");
                start_error(error)
            })?
    };
    if let Some(origin) = origin.as_deref() {
        if let Some((turn_id, status)) = start
            .previous(pool, origin)
            .await
            .map_err(retryable_error)?
        {
            return success(turn_id, status, false);
        }
        if already_accepted {
            return Err(retryable_error(
                "기존 요청의 접수를 확인하고 있어요. 같은 번호로 다시 확인해 주세요.".into(),
            ));
        }
    }
    if let Some(rotation) = rotation {
        let held = start.hold().await.is_some();
        if rotation.defer(pool, held).await.map_err(retryable_error)? {
            return success(start.turn_id(), "queued", false);
        }
        if let Err(error) = Box::pin(start.clear(&rotation.actor)).await {
            not_echoed(channel_id_num, "clear_unconfirmed");
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok":false, "status":"clear_unconfirmed", "session_cleared":false,
                    "error":error, "retryable":true
                })),
            ));
        }
    }
    if automatic
        && body.new_session
        && crate::db::agents::auto_channel_mode(pool, channel_id_num, logical_channel)
            .await
            .map_err(|error| retryable_error(error.to_string()))?
    {
        start = super::agents_turn_target::prepare_automatic_http_start(
            pool,
            registry,
            &id,
            channel_id_num,
            prompt,
            (body.source.clone(), metadata.clone()),
        )
        .await
        .map_err(|(status, error)| fail(status, error))?;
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
            Err(start_error(error))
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

fn handoff_context<'a>(
    state: &'a AppState,
    kind: Option<&str>,
    not_echoed: impl Fn(&str),
) -> Result<(&'a PgPool, &'a HealthRegistry, AgentHandoffChannelKind), Reply> {
    let pool = state.pg_pool_ref().ok_or_else(|| {
        not_echoed("pool_unavailable");
        respond::pool_unavailable()
    })?;
    let registry = state.health_registry.as_deref().ok_or_else(|| {
        not_echoed("runtime_unavailable");
        respond::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Discord not available (standalone mode)",
        )
    })?;
    let kind = AgentHandoffChannelKind::parse(kind).map_err(|error| {
        not_echoed("invalid_channel_kind");
        bad_request(error)
    })?;
    Ok((pool, registry, kind))
}

pub async fn agent_message(
    State(state): State<AppState>,
    Path(to_agent_id): Path<String>,
    principal: Option<Extension<RequestPrincipal>>,
    Json(body): Json<AgentMessageBody>,
) -> Result<Json<Value>, Reply> {
    let delivery_id = ManualOutboundDeliveryId::parse_optional(
        body.correlation_id.as_deref(),
        body.semantic_event_id.as_deref(),
    );
    let delivery_id = delivery_id.map_err(bad_request)?;
    let kind = body.channel_kind.as_deref();
    let (pool, registry, channel_kind) = handoff_context(&state, kind, |_| {})?;

    let (strength, claimed) = principal.map_or((AuthStrength::None, None), |p| {
        (p.0.auth_strength, p.0.claimed_caller())
    });
    let claimed = claimed.or_else(|| Some(body.from_agent_id.trim().to_owned()));
    send_agent_handoff(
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
    .map(|response| Json(response.to_value()))
    .map_err(|error| (error.status(), Json(error.body())))
}

mod handoff;
pub use handoff::AgentHandoffRequest;

pub async fn agent_handoff(
    State(state): State<super::AppState>,
    Path(to_agent_id): Path<String>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<AgentHandoffRequest>,
) -> Reply {
    let mut admission = None;
    let reply = submit_handoff(&state, to_agent_id, headers, request, &mut admission).await;
    if let Some(lock) = admission
        && let Err(error) = lock.unlock().await
    {
        tracing::warn!(%error, "delegation admission unlock failed");
    }
    reply.unwrap_or_else(std::convert::identity)
}

async fn submit_handoff(
    state: &AppState,
    mut to_agent_id: String,
    headers: axum::http::HeaderMap,
    request: AgentHandoffRequest,
    admission: &mut Option<crate::db::postgres::PooledAdvisoryLock>,
) -> Result<Reply, Reply> {
    use crate::services::agents::delegation::user_stop;
    use crate::services::session_forwarding as forward;
    use handoff::Requester;
    let mut restart = None;
    let (mut body, approved) = match request {
        AgentHandoffRequest::Restart { restart_ticket } => {
            let pool = state.pg_pool_ref().ok_or_else(respond::pool_unavailable)?;
            let (key, value) =
                crate::db::chat_cards::take_delegation(pool, &to_agent_id, &restart_ticket)
                    .await
                    .map_err(|_| {
                        fail(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "delegation_state_unavailable",
                        )
                    })?
                    .ok_or_else(|| fail(StatusCode::FORBIDDEN, "invalid_restart"))?;
            restart = Some(key);
            (
                serde_json::from_value(value).map_err(|_| bad_request("invalid_restart"))?,
                None,
            )
        }
        AgentHandoffRequest::Direct(body) => (*body, None),
        AgentHandoffRequest::Forwarded(work) => {
            let pool = state.pg_pool_ref().ok_or_else(respond::pool_unavailable)?;
            let (body, requester) = work.receive(pool, &headers, &to_agent_id).await?;
            (body, Some(requester))
        }
    };
    let routing_prompt = body.routing_prompt.take();
    if body.select_only {
        if to_agent_id.trim() != "auto"
            || approved.is_some()
            || body.origin_id.is_some()
            || !body.prompt.is_empty()
            || respond::trimmed_nonempty(routing_prompt.as_deref()).is_none()
        {
            return Err(bad_request("invalid_selection"));
        }
    } else if body.prompt.is_empty() {
        return Err(fail(StatusCode::UNPROCESSABLE_ENTITY, "prompt_required"));
    }
    if let Some(refused) = refuse_decision_source(body.source.as_deref(), body.metadata.as_ref()) {
        return Err(refused);
    }
    let notice = super::imessage_input_notice::notice_line(body.source.as_deref(), &body.prompt);
    let not_echoed = |reason: &str| {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "handoff", reason)
    };
    let kind = body.channel_kind.as_deref();
    let (pool, registry, channel_kind) = handoff_context(state, kind, not_echoed)?;
    use crate::services::agents::delegation::{
        DelegationTerms, HandoffOrigin, bound_worker, forget_refused, handoff_origin,
        require_superseded_stopped,
        thread_worker::{key_hash, runs_in_own_thread},
    };
    use crate::services::chat::handoff::{ThreadWorkerHandoff, start_agent_handoff_turn};
    let delegates =
        body.delegation == Some(true) || body.source.as_deref().map(str::trim) != Some("imessage");
    let refuse = |(status, error): (u16, &str)| {
        not_echoed(error);
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
        fail(status, error)
    };
    let key = body.requester_key.take_if(|key| !key.trim().is_empty());
    let key = key.map(|key| key_hash(&key));
    let unavailable = || refuse((503, "delegation_state_unavailable"));
    let forwarded = approved.is_some();
    let mut release = None;
    let (prepared, requester) = if let Some(work) = approved {
        let origin = work
            .resume(pool, &mut body, &to_agent_id)
            .await
            .map_err(refuse)?;
        (origin, work)
    } else {
        let from = body.from_agent_id.trim();
        let supersedes = body.supersedes_origin_id.as_deref();
        let terms = DelegationTerms::from_request(
            delegates,
            from,
            body.expect_reply,
            body.next_check_at.as_deref(),
            supersedes,
        )
        .map_err(|error| refuse((400, error)))?;
        use super::agents_turn_target::{
            authorize_delegation, delegation_requester, delegation_worker,
            resolve_agent_turn_target,
        };
        if delegates && body.requester_channel_id.is_none() {
            body.requester_channel_id = body.from_channel_id.map(|id| id.to_string());
        }
        let requested = body.requester_channel_id.as_deref();
        let mut requester =
            delegation_requester(pool, registry, from, delegates, requested).await?;
        let metadata = match body.interrupt_policy {
            Some(policy) => Some(
                policy
                    .place(body.metadata.clone())
                    .map_err(|e| refuse((400, e)))?,
            ),
            None => body.metadata.clone(),
        };
        let caller = respond::trimmed_nonempty(body.origin_id.as_deref());
        if delegates && let Some(id) = caller {
            use crate::db::postgres::PooledAdvisoryLock;
            if id.contains('\0') {
                return Err(refuse((400, "origin_id_invalid")));
            }
            *admission = Some(
                PooledAdvisoryLock::acquire(pool, "delegation_accept", id)
                    .await
                    .map_err(|_| unavailable())?,
            );
            if to_agent_id.trim() == "auto"
                && let Some(worker) = bound_worker(pool, id).await.map_err(|_| unavailable())?
            {
                to_agent_id = worker;
            }
        }
        let auto = to_agent_id.trim() == "auto";
        let mut known_key = None;
        if auto {
            if !delegates {
                return Err(refuse((400, "delegation_required")));
            }
            let target = match requester {
                Some(target) => target,
                None => resolve_agent_turn_target(pool, Some(registry), from, None, None).await?,
            };
            known_key = authorize_delegation(pool, from, target.channel_id, key.as_deref())
                .await
                .map_err(refuse)?;
            requester = Some(target);
            let text = routing_prompt.as_deref().unwrap_or(&body.prompt);
            to_agent_id = handoff::pick_agent(pool, from, text.to_owned()).await?;
            if body.select_only {
                return Ok(ok(json!({"ok":true,"to_agent_id":to_agent_id})));
            }
        }
        let mut prepared = handoff_origin(
            pool,
            from,
            &to_agent_id,
            delegates,
            caller,
            metadata,
            requester
                .as_ref()
                .map(|target| (target.channel_id, target.provider.clone())),
        )
        .await
        .map_err(refuse)?;
        let mut reused = None;
        if !auto {
            let own = runs_in_own_thread(delegates, from, &to_agent_id);
            (reused, known_key) = delegation_worker(pool, from, &mut prepared, own, key.as_deref())
                .await
                .map_err(refuse)?;
        }
        let requested_parent = body.parent_turn_id.as_deref();
        let parent_turn_id = match &requester {
            Some(target) => {
                target
                    .handoff_parent_turn_id(pool, registry, from, requested_parent)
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
        terms.requester_key = known_key;
        let thread_parent = requester.as_ref().map(|target| target.logical_channel());
        if let Some(d) = &prepared.delegation {
            terms.requester_channel = d.origin.requester_channel;
            terms.requester_provider = d.requester_provider.as_str().to_owned();
            let task = respond::trimmed_nonempty(routing_prompt.as_deref());
            terms.set_request(&body.prompt, task);
            let mut human = None;
            if let Ok(automations) = Automations::new(state) {
                let turn = automations
                    .channel_turn(terms.requester_channel)
                    .await
                    .ok()
                    .flatten();
                terms.requester_user = automations.turn_user(turn.as_ref()).await.ok().flatten();
                human = turn
                    .as_ref()
                    .filter(|turn| {
                        requested_parent.is_none_or(|parent| {
                            parent.trim()
                                == crate::db::turns::discord_turn_id(
                                    turn.channel_id,
                                    turn.message_id,
                                )
                        })
                    })
                    .and_then(|turn| turn.human_message_at());
            }
            release = Some(
                user_stop::Admission::check(
                    pool,
                    &terms,
                    &d.origin.worker_agent,
                    [caller, supersedes],
                    human,
                    restart.as_deref(),
                )
                .await
                .map_err(|error| {
                    if error.is::<sqlx::Error>() {
                        unavailable()
                    } else {
                        refuse((409, &error.to_string()))
                    }
                })?,
            );
            require_superseded_stopped(pool, from, supersedes)
                .await
                .map_err(refuse)?;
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
    let own_thread = runs_in_own_thread(delegates, &body.from_agent_id, &to_agent_id);
    let HandoffOrigin {
        metadata,
        delegation,
        accept_card_message_id: card_id,
        mut route,
        ..
    } = prepared;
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
            let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, agent)
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(|| refuse((404, "agent not found")))?;
            let (_, provider, channel) = handoff_channel(&bindings, agent, channel_kind)
                .map_err(|e| (e.status(), Json(e.body())))?;
            target_bindings = Some(bindings);
            (provider, channel)
        };
        let mut context = forward::ForwardCallerContext::from(state);
        if context.cluster_instance_id.is_none() {
            context.cluster_instance_id = crate::config::session_hosts::local_node();
        }
        let local = context.cluster_instance_id.as_deref();
        use super::agents_turn_deliver::card::handoff_owner;
        let raw = channel.to_string();
        let owner = handoff_owner(&context, pool, agent, provider.as_str(), &raw).await?;
        let owner = owner.or_else(|| {
            let logical = reused.map_or(channel, |w| w.parent);
            thread_host::execution_for(logical, &provider)
                .endpoint()
                .map(|e| e.execution_node)
        });
        if owner.is_some() && local.is_none_or(|id| id.trim().is_empty()) {
            return Err(unavailable());
        }
        forward::enforce_receiver_fence(&headers, owner.as_deref(), local)?;
        if let Some(owner) = owner
            && Some(owner.trim()) != local.map(str::trim)
        {
            remote = Some((context, owner));
        }
    }
    let restart_body = (!forwarded && delegation.is_some() && card_id.is_none()).then(|| json!({
        "from_agent_id": body.from_agent_id, "prompt": body.prompt, "channel_kind": body.channel_kind,
        "prefix": body.prefix, "expect_reply": body.expect_reply, "message_kind": body.message_kind,
        "requester_channel_id":requester.terms.requester_channel.to_string(),"delegation":true
    }));
    let result = async {
        if let Some((context, owner)) = remote {
            drop(route);
            body.delegation = Some(true);
            body.metadata = metadata;
            body.interrupt_policy = None;
            return requester
                .forward(pool, &context, to_agent_id.trim(), &owner, body)
                .await;
        }
        let Requester {
            mut terms,
            private,
            reused,
            ..
        } = requester;
        if delegation.is_some() && terms.title.is_empty() {
            terms.set_request(&body.prompt, None);
        }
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
    let (worker, mut value) = result?;
    if let Some(release) = release {
        release.accepted(pool).await.map_err(|_| unavailable())?;
    }
    if let Some(d) = delegation {
        use crate::services::agents::delegation::{RequestStage, observe_request_stage};
        if matches!(
            value["status"].as_str(),
            Some("accepted" | "queued" | "injected" | "started" | "consumed")
        ) {
            observe_request_stage(
                pool,
                &[d.origin.id(), d.origin.reference()],
                worker,
                RequestStage::Queued,
            )
            .await;
        }
        value["origin_id"] = json!(d.origin.id());
        if forwarded {
            value["channel_id"] = json!(worker.to_string());
        } else {
            use crate::services::chat::delegation_card::accept_card;
            let card = accept_card(pool, registry, &d, worker, card_id, thread_parent).await;
            value["accept_card"] = match card {
                Ok(message_id) => {
                    if let Some(body) = restart_body
                        && let Err(error) =
                            user_stop::keep_request(pool, &d, &message_id, thread_parent, body)
                                .await
                    {
                        tracing::warn!(%error,"delegation restart request unavailable");
                    }
                    json!({"message_id": message_id})
                }
                Err(error) => json!({"error": error}),
            };
        }
    }
    Ok(ok(value))
}

#[cfg(all(test, unix))]
#[path = "agents_host_guard_tests.rs"]
mod host_guard_tests;
