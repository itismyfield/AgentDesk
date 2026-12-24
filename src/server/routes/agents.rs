use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{AppState, agents_turn_target::start_metadata, respond::require_db_pool};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::domain::outbound::key::ManualOutboundDeliveryId;
use crate::error::{AppError, AppResult};
use crate::services::agents::query::{
    AgentQueryLookupError, agent_exists_pg, find_diag_session_pg, list_agent_skills_pg,
    load_agent_dispatched_sessions_pg, load_agent_timeline_pg,
};
use crate::services::agents::serialization::{
    AgentDispatchedSessionsResponse, AgentSkillsResponse, AgentTimelineResponse,
};
use crate::services::agents::turn::{
    AgentTurnStatus, collect_turn_tool_events, inflight_recent_output, load_agent_turn_status_pg,
    load_inflight_snapshot, loop_suspicion, parse_local_timestamp_to_unix,
};
use crate::services::discord::agent_handoff::{AgentCommandRequest, send_agent_handoff};
use crate::services::discord::command_audit::CommandActor;
use crate::services::discord::health::turn_busy;
use crate::services::observability::session_inventory::{
    derive_visual_status, load_child_inventory_by_parent_key_pg,
};
use crate::services::provider::ProviderKind;
use crate::utils::api::bad_request;

// ── Query types ──────────────────────────────────────────────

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
    /// Optional provider override: "claude" or "codex".
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional explicit channel override (Discord channel id or alias).
    /// Takes precedence over `provider` when both are set.
    #[serde(default)]
    pub channel_id: Option<String>,
    pub dm_user_id: Option<Value>,
    /// Accepted-input id the execution's receipt names; any source may send one.
    #[serde(default)]
    pub origin_id: Option<String>,
}

/// #3556 — turn-trigger handoff. Unlike `AgentMessageBody` (announce post),
/// this reserves a headless turn on the target's cc/cdx mailbox and never posts
/// an announce message, so the receiving agent is authoritatively woken.
#[derive(Debug, Deserialize)]
pub struct AgentHandoffBody {
    pub from_agent_id: String,
    pub prompt: String,
    #[serde(default)]
    pub channel_kind: Option<String>,
    #[serde(default)]
    pub prefix: Option<bool>,
    /// Reply-expectation contract appended to the handoff body. `Some(true)` →
    /// 회신 필수, `Some(false)` → 회신 불필요, omitted → no contract (default).
    #[serde(default)]
    pub expect_reply: Option<bool>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    /// Accepted-input id the execution's receipt names, as on turn/start.
    #[serde(default)]
    pub origin_id: Option<String>,
    /// A delegation reports back to the requester and mints an origin when none is supplied.
    #[serde(default)]
    pub delegation: Option<bool>,
    #[serde(default)]
    pub parent_turn_id: Option<String>,
    #[serde(default)]
    pub report_by: Option<crate::services::agents::delegation::ReportBy>,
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

fn resolve_channel_identifier(value: &str) -> Option<u64> {
    crate::config::resolve_channel_alias(value).or_else(|| value.trim().parse::<u64>().ok())
}

pub(super) fn channel_identifier_matches(left: &str, right: &str) -> bool {
    let left_trimmed = left.trim();
    let right_trimmed = right.trim();
    if left_trimmed.eq_ignore_ascii_case(right_trimmed) {
        return true;
    }

    match (
        resolve_channel_identifier(left_trimmed),
        resolve_channel_identifier(right_trimmed),
    ) {
        (Some(left_id), Some(right_id)) => left_id == right_id,
        _ => false,
    }
}

pub(super) fn channel_override_is_allowed(
    override_channel: &str,
    bindings: &crate::db::agents::AgentChannelBindings,
) -> bool {
    bindings
        .all_channels()
        .into_iter()
        .any(|channel| channel_identifier_matches(&channel, override_channel))
}

// ── Handlers ─────────────────────────────────────────────────

/// GET /api/agents/diag/:identifier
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

    let inflight = load_inflight_snapshot(
        session.provider.as_deref(),
        session.thread_channel_id.as_deref(),
        &session.session_key,
    );
    let recent_output = inflight.as_ref().and_then(inflight_recent_output);
    let events = collect_turn_tool_events(recent_output.as_deref(), inflight.as_ref());
    let last_tool = events.iter().rev().find(|event| event.kind == "tool");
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

    // #1671: surface `relay_stall_state`, `pending_queue_depth`,
    // `inflight_age_secs`, and `task_notification_kind` directly on the diag
    // payload. Operators previously had to call
    // `/api/channels/{id}/watcher-state` to see these signals; folding them
    // into `agentdesk diag` shortens the same-class incident playbook.
    //
    // codex P2 — scope the watcher-state snapshot to *this* session's
    // provider. The unscoped helper returns the FIRST registered provider
    // that knows the channel, so when multiple providers share a Discord
    // channel the diag would surface another runtime's state for the same
    // channel (silently misleading). When the session row has no provider
    // recorded, fall back to the unscoped lookup so we still report
    // something useful instead of forcing a hard `null`.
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
    let inflight_age_secs = inflight
        .as_ref()
        .and_then(|state| state.updated_at.as_deref())
        .and_then(parse_local_timestamp_to_unix)
        .map(|unix| Utc::now().timestamp().saturating_sub(unix).max(0));
    let task_notification_kind = inflight
        .as_ref()
        .and_then(|state| state.task_notification_kind.clone());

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
            "hook_registry": serde_json::to_value(
                crate::services::claude_tui::hook_registry::global_snapshot()
            ).ok(),
            // #tui-hook-ttl-buffer (REQ-004): per-session unclaimed-Stop
            // diagnostic for THIS key. `null` when no Stop is retained unclaimed
            // for the session, when no key can be formed, or when the registry is
            // disabled. Diagnostic only — nothing finalizes/syncs on it in P0.
            "hook_unclaimed_stop": hook_unclaimed_stop_json(
                session.provider.as_deref(),
                session.provider_session_id.as_deref(),
            ),
            "last_tool": last_tool.map(|event| json!({
                "tool_name": event.tool_name,
                "summary": event.summary,
                "status": event.status,
                "line": event.line,
            })),
            "recent_loop_suspicion": loop_suspicion(&events),
            // #1671 — observability fields lifted from the watcher-state
            // endpoint. `null` when the registry/channel is unavailable.
            "relay_stall_state": relay_stall_state,
            "inflight_age_secs": inflight_age_secs,
            "pending_queue_depth": pending_queue_depth,
            "task_notification_kind": task_notification_kind,
        })),
    ))
}

fn hook_unclaimed_stop_json(
    provider: Option<&str>,
    provider_session_id: Option<&str>,
) -> Option<Value> {
    use crate::services::claude_tui::hook_registry;
    let key = hook_registry::RegistryKey::new(provider?, provider_session_id, None)?;
    let diagnostic = hook_registry::global().unclaimed_stop_diagnostic(&key)?;
    serde_json::to_value(diagnostic).ok()
}

/// GET /api/agents/:id/skills
pub async fn agent_skills(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentSkillsResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    match agent_exists_pg(pool, &id).await {
        Ok(true) => {}
        Ok(false) => return Err(AppError::not_found("agent not found")),
        Err(e) => {
            return Err(AppError::database(format!("query: {e}")));
        }
    }

    list_agent_skills_pg(pool, &id)
        .await
        .map(|skills| {
            let total_count = skills.len();
            (
                StatusCode::OK,
                Json(AgentSkillsResponse {
                    skills,
                    shared_skills: Vec::new(),
                    total_count,
                }),
            )
        })
        .map_err(|e| AppError::database(format!("query: {e}")))
}

/// GET /api/agents/:id/dispatched-sessions
pub async fn agent_dispatched_sessions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentDispatchedSessionsResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let guild_id = state
        .config
        .onboarding
        .effective_guild_id(&state.config.discord);
    match load_agent_dispatched_sessions_pg(pool, &id, guild_id).await {
        Ok(sessions) => Ok((
            StatusCode::OK,
            Json(AgentDispatchedSessionsResponse { sessions }),
        )),
        Err(AgentQueryLookupError::AgentNotFound) => Err(AppError::not_found("agent not found")),
        Err(AgentQueryLookupError::Query(e)) => Err(AppError::database(format!("query: {e}"))),
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct AgentTurnResponse {
    #[serde(flatten)]
    status: AgentTurnStatus,
    turn_presence: Value,
}

/// GET /api/agents/:id/turn
pub async fn agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    match load_agent_turn_status_pg(pool, &id, turn_busy).await {
        Ok((status, bindings)) => Ok((
            StatusCode::OK,
            Json(json!(AgentTurnResponse {
                status,
                turn_presence: super::agents_turn_target::turn_presence(&bindings, &id),
            })),
        )),
        Err(AgentQueryLookupError::AgentNotFound) => Err(AppError::not_found("agent not found")),
        Err(AgentQueryLookupError::Query(error)) => {
            Err(AppError::database(format!("query: {error}")))
        }
    }
}

/// POST /api/agents/:id/turn/start
pub async fn start_agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    principal: Option<Extension<crate::api_caller_observability::RequestPrincipal>>,
    body: Result<Json<StartAgentTurnBody>, axum::extract::rejection::JsonRejection>,
) -> (StatusCode, Json<serde_json::Value>) {
    let body = match body {
        Ok(Json(body)) => body,
        Err(error) => return super::respond::fail(StatusCode::BAD_REQUEST, error.body_text()),
    };
    let notice = super::imessage_input_notice::notice_line(body.source.as_deref(), &body.prompt);
    let prompt = body.prompt.trim();
    if prompt.is_empty() {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "start", "empty_prompt");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "prompt is required"})),
        );
    }
    let metadata = match start_metadata(body.metadata, body.origin_id, body.dm_user_id) {
        Ok(metadata) => metadata,
        Err(response) => {
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                0,
                "start",
                "invalid_target_or_metadata",
            );
            return response;
        }
    };
    // Checked on the metadata the turn stores, so a top-level origin is refused like a nested one.
    let declared = (body.source.as_deref(), metadata.as_ref());
    if let Some(refused) =
        super::agents_turn_deliver::refuse_decision_source(declared.0, declared.1)
    {
        return refused;
    }

    let provider_override = body.provider.as_deref().map(str::trim);
    if let Some(raw) = provider_override
        && crate::services::provider::ProviderKind::from_str(raw).is_none()
    {
        return super::respond::fail(
            StatusCode::BAD_REQUEST,
            format!("unsupported provider override: {raw}"),
        );
    }
    let channel_override = body.channel_id.as_deref().map(str::trim);
    if let Some(raw) = channel_override
        && (!raw.bytes().all(|b| b.is_ascii_digit()) || raw.parse::<u64>().unwrap_or(0) == 0)
    {
        return super::respond::fail(
            StatusCode::FORBIDDEN,
            format!("channel override {raw} is not allowed for agent {id}"),
        );
    }

    // Security: this endpoint runs the turn as the path agent `:id`. Client
    // metadata must not be able to rebind the turn to another agent's identity
    // via the routine `agent_id` field (which `routine_metadata_role_binding`
    // would otherwise honor with precedence), so reject a mismatch. The
    // in-process routine executor does not go through this HTTP handler and
    // sets its own server-trusted metadata.
    if let Some(metadata_agent_id) = metadata
        .as_ref()
        .and_then(|value| value.get("agent_id"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && metadata_agent_id != id.trim()
    {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            0,
            "start",
            "agent_identity_mismatch",
        );
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": format!(
                    "metadata.agent_id '{metadata_agent_id}' does not match requested agent '{}'",
                    id.trim()
                ),
            })),
        );
    }

    let Some(pool) = state.pg_pool_ref() else {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "start", "pool_unavailable");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": "postgres pool unavailable"})),
        );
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
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                0,
                "start",
                "invalid_target_or_metadata",
            );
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
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            channel_id_num,
            "start",
            "invalid_target_or_metadata",
        );
        return response;
    }

    let Some(registry) = state.health_registry.as_deref() else {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            channel_id_num,
            "start",
            "runtime_unavailable",
        );
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": "discord runtime health registry unavailable"})),
        );
    };

    let origin = crate::services::agents::input_result::metadata_origin_id(metadata.as_ref());
    let start = match target
        .prepare_http_start(registry, body.source, metadata)
        .await
    {
        Ok(start) => start,
        Err(error) => {
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                channel_id_num,
                "start",
                "runtime_unavailable",
            );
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
    let _origin_guard = if let Some(origin) = origin {
        use super::receipt::KeyedLocks;
        static STARTS: std::sync::LazyLock<KeyedLocks> =
            std::sync::LazyLock::new(KeyedLocks::default);
        let guard = STARTS
            .lock_for(&format!("{channel_id_num}:{origin}"))
            .lock_owned()
            .await;
        match start.previous(pool, &origin).await {
            Ok(Some((turn_id, status))) => return success(turn_id, status, false),
            Ok(None) => Some(guard),
            Err(error) => {
                super::imessage_input_notice::not_echoed(
                    notice.as_deref(),
                    channel_id_num,
                    "start",
                    "backend_error",
                );
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"ok":false,"error":error,"retryable":true})),
                );
            }
        }
    } else {
        None
    };
    if body.new_session {
        let caller = principal
            .and_then(|Extension(principal)| principal.claimed_agent_id)
            .unwrap_or_else(|| "anonymous".into());
        if let Err(error) = Box::pin(start.clear(&format!("api:{caller}"))).await {
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                channel_id_num,
                "start",
                "clear_unconfirmed",
            );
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
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                channel_id_num,
                "start",
                "backend_error",
            );
            start_error(error)
        }
    }
}

fn start_error(
    error: crate::services::discord::HeadlessTurnStartError,
) -> (StatusCode, Json<Value>) {
    match error {
        crate::services::discord::HeadlessTurnStartError::Conflict(error) => (
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "error": error, "status": "conflict"})),
        ),
        crate::services::discord::HeadlessTurnStartError::InvalidTarget(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"ok": false, "error": error, "status": "invalid_target"})),
        ),
        crate::services::discord::HeadlessTurnStartError::Internal(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": error,
            })),
        ),
    }
}

#[path = "agents_stop.rs"]
mod stop;
#[cfg(test)]
pub(crate) use stop::AgentTurnStopResponse;
pub use stop::stop_agent_turn;

/// GET /api/agents/:id/timeline?limit=30
pub async fn agent_timeline(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<TimelineQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;

    let limit = params.limit.unwrap_or(30);
    match load_agent_timeline_pg(pool, &id, limit).await {
        Ok(events) => Ok((
            StatusCode::OK,
            Json(json!(AgentTimelineResponse { events })),
        )),
        Err(AgentQueryLookupError::AgentNotFound) => Err(AppError::not_found("agent not found")),
        Err(AgentQueryLookupError::Query(e)) => Err(AppError::database(format!("query: {e}"))),
    }
}

mod transcripts;
pub use transcripts::{agent_transcript_detail, agent_transcripts};

#[derive(Debug, Deserialize)]
pub struct AgentMessageBody {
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

    match send_agent_handoff(
        registry,
        pool,
        AgentCommandRequest {
            from_agent_id: &body.from_agent_id,
            to_agent_id: &to_agent_id,
            message: &body.message,
            channel_kind,
            prefix: body.prefix.unwrap_or(true),
            expect_reply: body.expect_reply,
            delivery_id,
        },
        CommandActor::from(principal.map_or(AuthStrength::None, |p| p.0.auth_strength)),
    )
    .await
    {
        Ok(response) => (StatusCode::OK, Json(response.to_value())),
        Err(error) => (error.status(), Json(error.body())),
    }
}

/// POST /api/agents/{id}/handoff
/// #3556 — agent-to-agent turn-trigger handoff. Resolves the target's cc/cdx
/// mailbox and reserves a headless turn directly on it. Unlike
/// `/api/agents/{id}/message`, no announce message is posted: the turn is the
/// authoritative effect, so success/failure carry turn semantics (200 started,
/// 409 mailbox busy, 404 not found, 422 channel_kind unset, 503 unavailable).
/// This is the "execution intent" counterpart to the announce-only "notify"
/// path, and it cannot trip the #3576 announce-trigger double-run because it
/// never lands a message on the cc channel.
pub async fn agent_handoff(
    State(state): State<super::AppState>,
    axum::extract::Path(to_agent_id): axum::extract::Path<String>,
    axum::Json(body): axum::Json<AgentHandoffBody>,
) -> (StatusCode, Json<serde_json::Value>) {
    let declared = (body.source.as_deref(), body.metadata.as_ref());
    if let Some(refused) =
        super::agents_turn_deliver::refuse_decision_source(declared.0, declared.1)
    {
        return refused;
    }
    let notice = super::imessage_input_notice::notice_line(body.source.as_deref(), &body.prompt);
    let Some(pool) = state.pg_pool_ref() else {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            0,
            "handoff",
            "pool_unavailable",
        );
        return super::respond::pool_unavailable();
    };
    let Some(registry) = state.health_registry.as_ref() else {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            0,
            "handoff",
            "runtime_unavailable",
        );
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
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                0,
                "handoff",
                "invalid_channel_kind",
            );
            return bad_request(error);
        }
    };

    use crate::services::agents::delegation::{
        DelegationTerms, HandoffOrigin, forget_next_check, handoff_origin, keep_accept_card,
        require_superseded_stopped,
        thread_worker::{reuse_thread_worker, runs_in_own_thread, worker_channels},
    };
    use crate::services::discord::agent_handoff::{ThreadWorkerHandoff, start_agent_handoff_turn};
    let delegates = body.delegation == Some(true);
    let own_thread = runs_in_own_thread(delegates, &body.from_agent_id, &to_agent_id);
    let delegation_error =
        |status, error: &str| (status, Json(json!({"ok": false, "error": error})));
    let refuse = |(status, error): (u16, &str)| {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "handoff", error);
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
        delegation_error(status, error)
    };
    let supersedes = body.supersedes_origin_id.as_deref();
    let terms = DelegationTerms::from_request(
        delegates,
        &body.from_agent_id,
        body.report_by,
        body.next_check_at.as_deref(),
        supersedes,
    )
    .map_err(|error| (400, error));
    let admitted = match terms {
        Ok(terms) => require_superseded_stopped(pool, &body.from_agent_id, supersedes)
            .await
            .map(|()| terms),
        Err(refusal) => Err(refusal),
    };
    let terms = match admitted {
        Ok(terms) => terms,
        Err(refusal) => return refuse(refusal),
    };
    use super::agents_turn_target::delegation_requester;
    let requested = body.requester_channel_id.as_deref();
    let (requester_parent, reply_to) =
        match delegation_requester(pool, registry, &body.from_agent_id, delegates, requested).await
        {
            Ok(requester) => requester.unzip(),
            Err(refused) => return refused,
        };
    let metadata = match body.interrupt_policy {
        Some(policy) => match policy.place(body.metadata) {
            Ok(metadata) => Some(metadata),
            Err(error) => return delegation_error(StatusCode::BAD_REQUEST, error),
        },
        None => body.metadata,
    };
    let prompt = match body.message_kind {
        Some(kind) => kind.quoted(body.prompt),
        None => body.prompt,
    };
    let mut admission = None;
    if delegates
        && let Some(id) = body
            .origin_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.contains('\0'))
    {
        use crate::db::postgres::PooledAdvisoryLock;
        admission = match PooledAdvisoryLock::acquire(pool, "delegation_accept", id).await {
            Ok(lock) => Some(lock),
            Err(_) => return refuse((503, "delegation_state_unavailable")),
        };
    }
    let HandoffOrigin {
        requester_bindings,
        metadata,
        delegation,
        accept_card_message_id,
        mut route,
    } = match handoff_origin(
        pool,
        &body.from_agent_id,
        &to_agent_id,
        delegates,
        body.origin_id.as_deref(),
        metadata,
        reply_to,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(refusal) => return refuse(refusal),
    };

    let reused = match route.as_mut() {
        Some(tx) if own_thread => match reuse_thread_worker(tx, metadata.as_ref()).await {
            Ok(worker) => worker,
            Err(reason) => return refuse(reason),
        },
        _ => None,
    };
    if let Some(request) = &delegation
        && reused.is_none()
    {
        use crate::services::turn_orchestrator::ChannelMailboxRegistry;
        use poise::serenity_prelude::ChannelId;
        let workers = match worker_channels(pool, &body.from_agent_id).await {
            Ok(channels) => channels,
            Err(reason) => return refuse(reason),
        };
        for channel in workers {
            let denied = (403, "delegation_worker_cannot_delegate");
            if channel == request.origin.requester_channel {
                return refuse(denied);
            }
            if let Some(handle) = ChannelMailboxRegistry::global_handle(ChannelId::new(channel)) {
                let Ok(state) = handle.try_snapshot().await else {
                    return refuse((503, "delegation_state_unavailable"));
                };
                if state.active_user_message_id.is_some()
                    || state.cancel_token.is_some()
                    || state.pending_user_dispatch.is_some()
                {
                    return refuse(denied);
                }
            }
        }
    }
    let parent_turn_id = super::agents_turn_target::handoff_parent_turn_id(
        pool,
        registry,
        requester_bindings.as_ref(),
        &body.from_agent_id,
        body.parent_turn_id.as_deref(),
    )
    .await;
    let terms = terms.with_parent(parent_turn_id.as_deref());
    let prefix = body.prefix.unwrap_or(true);
    let started = match &delegation {
        Some(delegation) if own_thread => {
            let handoff = ThreadWorkerHandoff {
                agent_id: &to_agent_id,
                prompt: &prompt,
                prefix,
                expect_reply: body.expect_reply,
                source: body.source,
                metadata,
                terms,
                delegation,
                parent: requester_parent.map_or(delegation.origin.requester_channel, |(id, _)| id),
                private: requester_parent.is_some_and(|(_, private)| private),
                reused,
            };
            Box::pin(handoff.start(registry, pool, route.take())).await
        }
        _ => {
            start_agent_handoff_turn(
                registry,
                pool,
                &body.from_agent_id,
                &to_agent_id,
                &prompt,
                channel_kind,
                prefix,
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
    if let (true, None, Some(delegation)) = (never_started && !own_thread, &route, &delegation)
        && let Err(error) = forget_next_check(pool, &delegation.origin).await
    {
        tracing::warn!(%error, "refused delegation keeps its next check");
    }
    if let Some(route) = route {
        // An unavailable start may have reached the owner before its response was lost.
        if settle_delegation_route(route, !never_started)
            .await
            .is_err()
        {
            return delegation_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "delegation_route_unavailable",
            );
        }
    }
    let reply = match started {
        Ok(response) => {
            super::imessage_input_notice::echo(
                pool,
                response.channel_id_num,
                &format!("turn:{}", response.turn_id),
                notice.as_deref(),
            )
            .await;
            let mut value = response.to_value();
            if let Some(delegation) = delegation {
                use crate::services::discord::delegation_card::post_accept_card;
                let card = match accept_card_message_id {
                    Some(message_id) => Ok(message_id),
                    None => match post_accept_card(registry, &delegation, response.channel_id_num)
                        .await
                    {
                        Ok(id) => {
                            let id = id.to_string();
                            keep_accept_card(pool, &delegation.origin, &id)
                                .await
                                .map(|()| id)
                        }
                        Err(error) => Err(error),
                    },
                };
                value["origin_id"] = json!(delegation.origin.id());
                value["accept_card"] = match card {
                    Ok(message_id) => json!({"message_id": message_id}),
                    Err(error) => json!({"error": error}),
                };
            }
            (StatusCode::OK, Json(value))
        }
        Err(error) => {
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                0,
                "handoff",
                "backend_error",
            );
            (error.status(), Json(error.body()))
        }
    };
    if let Some(lock) = admission
        && let Err(error) = lock.unlock().await
    {
        tracing::warn!(%error, "delegation admission unlock failed");
    }
    reply
}

#[tracing::instrument(skip_all, level = "debug", err(Debug))]
async fn settle_delegation_route(
    route: sqlx::Transaction<'_, sqlx::Postgres>,
    keep: bool,
) -> Result<(), anyhow::Error> {
    let result = if keep {
        route.commit().await
    } else {
        route.rollback().await
    };
    result.map_err(|error| anyhow::Error::new(error).context("delegation route settlement failed"))
}

#[cfg(all(test, unix))]
#[path = "agents_host_guard_tests.rs"]
mod host_guard_tests;
