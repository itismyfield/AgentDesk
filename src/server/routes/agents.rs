use adk_runtime::services::transcript_view::storage::list_transcripts_pg;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, agents_turn_target::start_metadata};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::server::dto::agents::{
    AgentDispatchedSessionsResponse, AgentSkillsResponse, AgentTimelineResponse,
    AgentTranscriptsResponse,
};
use crate::services::agents::query::{
    AgentQueryLookupError, agent_exists_pg, find_diag_session_pg, list_agent_skills_pg,
    load_agent_dispatched_sessions_pg, load_agent_timeline_pg_json, mark_session_disconnected_pg,
};
use crate::services::agents::turn::{
    AgentTurnLookupError, collect_turn_tool_events, extract_tmux_name, find_agent_turn_session_pg,
    inflight_recent_output, load_agent_turn_status_pg, load_inflight_snapshot, loop_suspicion,
    parse_local_timestamp_to_unix,
};
use crate::services::discord::delegation_card::attach_accept_card;
use crate::services::observability::session_inventory::{
    derive_visual_status, load_child_inventory_by_parent_key_pg,
};
use crate::services::provider::ProviderKind;
use crate::services::turn_lifecycle::{TurnLifecycleTarget, stop_turn_preserving_queue};
use crate::utils::api::bad_request;

mod message;
pub use message::agent_message;

// ── Query types ──────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct TimelineQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct TranscriptQuery {
    pub limit: Option<usize>,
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
    pub thread_parent_id: Option<String>,
    #[serde(default)]
    pub parent_turn_id: Option<String>,
}

fn pg_required_error() -> AppError {
    AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "postgres pool unavailable",
    )
}

fn pg_required_response() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "postgres pool unavailable"})),
    )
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
    let Some(pool) = state.pg_pool_ref() else {
        return Err(pg_required_error());
    };

    let session = match find_diag_session_pg(pool, &identifier).await {
        Ok(Some(session)) => session,
        Ok(None) => {
            return Err(AppError::not_found("agent/channel session not found"));
        }
        Err(error) => {
            return Err(AppError::internal(format!("query diag session: {error}"))
                .with_code(ErrorCode::Database));
        }
    };

    let now = Utc::now();
    let last_tool_elapsed_secs = session
        .last_tool_at
        .map(|last| now.signed_duration_since(last).num_seconds().max(0));

    let tmux_name = extract_tmux_name(&session.session_key);
    let (provider, channel) = (
        session.provider.as_deref(),
        session.thread_channel_id.as_deref(),
    );
    let diag = crate::services::discord::admin_host_guard::row_unsupported;
    let unsupported = diag(
        pool,
        provider,
        channel,
        &session.session_key,
        tmux_name.as_deref(),
    )
    .await;
    let inflight = load_inflight_snapshot(session.provider.as_deref(), tmux_name.as_deref());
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
        session.last_tool_at,
        effective_active_children,
        now,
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
            "tmux_relay_adoption": unsupported,
            // #tui-hook-ttl-buffer (TSK-P1-003 surfaced early per the missing
            // output-schema contract): additive, process-global snapshot of the
            // in-memory hook registry. New top-level field — existing diag
            // consumers are unaffected. Shape is `HookRegistrySnapshot`
            // (keys_tracked, buffered_event_count, claimed_keys, *_total
            // counters, keys_with_unclaimed_stop). `null` only if serialization
            // fails (it cannot for this plain struct).
            "hook_registry": serde_json::to_value(
                crate::services::claude_tui::hook_registry::global_snapshot()
            ).ok(),
            // #tui-hook-ttl-buffer (REQ-004): per-session unclaimed-Stop
            // diagnostic for THIS key. `null` when no Stop is retained unclaimed
            // for the session, when no key can be formed, or when the registry is
            // disabled. Diagnostic only — nothing finalizes/syncs on it in P0.
            "hook_unclaimed_stop": hook_unclaimed_stop_json(
                session.provider.as_deref(),
                tmux_name.as_deref(),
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

/// #tui-hook-ttl-buffer (REQ-004): per-session unclaimed-Stop diagnostic for the
/// diag payload. The hook receiver keys the registry by the `session_id` it
/// observed (the provider session id when the hook reported one, else the tmux
/// session name passed via the query string), so we probe both candidate keys —
/// provider session id first, then tmux name — and return the first retained
/// unclaimed Stop. Platform-independent (no tmux capture). `None` when none is retained.
fn hook_unclaimed_stop_json(
    provider: Option<&str>,
    tmux_name: Option<&str>,
    provider_session_id: Option<&str>,
) -> Option<Value> {
    use crate::services::claude_tui::hook_registry;
    let provider = provider.map(str::trim).filter(|value| !value.is_empty())?;
    let registry = hook_registry::global();
    // Probe provider session id first, then the tmux fallback — whichever key
    // the hook actually used wins.
    [provider_session_id, tmux_name]
        .into_iter()
        .flatten()
        .filter_map(|candidate| hook_registry::RegistryKey::new(provider, Some(candidate), None))
        .find_map(|key| registry.unclaimed_stop_diagnostic(&key))
        .and_then(|diag| serde_json::to_value(diag).ok())
}

/// GET /api/agents/:id/skills
pub async fn agent_skills(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentSkillsResponse>)> {
    let pool = state.pg_pool_ref().ok_or_else(pg_required_error)?;
    match agent_exists_pg(pool, &id).await {
        Ok(true) => {}
        Ok(false) => return Err(AppError::not_found("agent not found")),
        Err(e) => {
            return Err(AppError::internal(format!("query: {e}")).with_code(ErrorCode::Database));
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
        .map_err(|e| AppError::internal(format!("query: {e}")).with_code(ErrorCode::Database))
}

/// GET /api/agents/:id/dispatched-sessions
pub async fn agent_dispatched_sessions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentDispatchedSessionsResponse>)> {
    let pool = state.pg_pool_ref().ok_or_else(pg_required_error)?;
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
        Err(AgentQueryLookupError::Query(e)) => {
            Err(AppError::internal(format!("query: {e}")).with_code(ErrorCode::Database))
        }
    }
}

/// GET /api/agents/:id/turn
pub async fn agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = state.pg_pool_ref().ok_or_else(pg_required_error)?;
    let refusal = crate::services::discord::admin_host_guard::row_snapshot_refusal;
    match load_agent_turn_status_pg(pool, &id, refusal).await {
        Ok((mut body, bindings)) => {
            body["turn_presence"] = super::agents_turn_target::turn_presence(&bindings, &id);
            Ok((StatusCode::OK, Json(body)))
        }
        Err(AgentTurnLookupError::AgentNotFound) => Err(AppError::not_found("agent not found")),
        Err(AgentTurnLookupError::Query(error)) => {
            Err(AppError::internal(format!("query: {error}")).with_code(ErrorCode::Database))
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
pub use stop::stop_agent_turn;

/// GET /api/agents/:id/timeline?limit=30
pub async fn agent_timeline(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<TimelineQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(pg_required_error());
    };

    let limit = params.limit.unwrap_or(30);
    match load_agent_timeline_pg_json(pool, &id, limit).await {
        Ok(events) => Ok((
            StatusCode::OK,
            Json(json!(AgentTimelineResponse { events })),
        )),
        Err(AgentQueryLookupError::AgentNotFound) => Err(AppError::not_found("agent not found")),
        Err(AgentQueryLookupError::Query(e)) => {
            Err(AppError::internal(format!("query: {e}")).with_code(ErrorCode::Database))
        }
    }
}

/// GET /api/agents/:id/transcripts?limit=10
pub async fn agent_transcripts(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<TranscriptQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(pg_required_error());
    };
    match agent_exists_pg(pool, &id).await {
        Ok(true) => {}
        Ok(false) => return Err(AppError::not_found("agent not found")),
        Err(e) => {
            return Err(AppError::internal(format!("query: {e}")).with_code(ErrorCode::Database));
        }
    }

    match list_transcripts_pg(pool, &id, params.limit.unwrap_or(8)).await {
        Ok(transcripts) => Ok((
            StatusCode::OK,
            Json(json!(AgentTranscriptsResponse {
                agent_id: id,
                transcripts,
            })),
        )),
        Err(e) => {
            Err(AppError::internal(format!("transcripts: {e}")).with_code(ErrorCode::Database))
        }
    }
}

async fn worker_handoff(
    state: &AppState,
    agent: &str,
    body: &AgentHandoffBody,
    parent: &str,
    (headers, peer): (&axum::http::HeaderMap, Option<std::net::SocketAddr>),
) -> (StatusCode, Json<Value>) {
    use super::agents_turn_target::target_error as fail;
    use crate::domain::agent_handoff::AgentHandoffChannelKind;
    use crate::services::discord::agent_handoff::thread_worker::{self, Request};
    let parent =
        match super::agents_turn_deliver::verified_worker_parent(state, parent, headers, peer) {
            Ok(parent) => parent,
            Err(response) => return response,
        };
    if agent.trim() != body.from_agent_id.trim() || body.delegation != Some(true) {
        return fail(StatusCode::FORBIDDEN, "thread_worker_context_mismatch");
    }
    if body.metadata.is_some()
        || body.source.is_some()
        || body.expect_reply.is_some()
        || body.prefix.is_some()
    {
        return fail(StatusCode::BAD_REQUEST, "thread_worker_options_invalid");
    }
    let origin_id = body.origin_id.as_deref().unwrap_or_default().trim();
    if origin_id.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "thread_worker_origin_required");
    };
    let kind = match body
        .channel_kind
        .as_deref()
        .map(|kind| AgentHandoffChannelKind::parse(Some(kind)))
        .transpose()
    {
        Ok(kind) => kind,
        Err(error) => return fail(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.pg_pool_ref() else {
        return pg_required_response();
    };
    let unavailable = |error: &str| fail(StatusCode::SERVICE_UNAVAILABLE, error);
    let Some(registry) = state.health_registry.as_ref() else {
        return unavailable("thread_worker_runtime_unavailable");
    };
    let agent = agent.trim();
    let bindings = match crate::db::agents::load_agent_channel_bindings_pg(pool, agent).await {
        Ok(Some(bindings)) => bindings,
        Ok(None) => return fail(StatusCode::FORBIDDEN, "thread_worker_parent_forbidden"),
        Err(_) => return unavailable("thread_worker_bindings_unavailable"),
    };
    let parent_turn_id = super::agents_turn_target::handoff_parent_turn_id(
        pool,
        registry,
        Some(&bindings),
        agent,
        body.parent_turn_id.as_deref(),
    )
    .await;
    match thread_worker::run(
        registry,
        pool,
        Request {
            agent,
            bindings: &bindings,
            parent_turn_id: parent_turn_id.as_deref(),
            parent: poise::serenity_prelude::ChannelId::new(parent),
            origin_id,
            prompt: &body.prompt,
            channel_kind: kind,
        },
    )
    .await
    {
        Ok((mut value, card)) => {
            if let Some((delegation, channel)) = card {
                attach_accept_card(registry, &delegation, channel, &mut value).await;
            }
            (StatusCode::OK, Json(value))
        }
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
    headers: axum::http::HeaderMap,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    axum::Json(body): axum::Json<AgentHandoffBody>,
) -> (StatusCode, Json<serde_json::Value>) {
    if let Some(parent) = body.thread_parent_id.as_deref() {
        let peer = peer.map(|axum::Extension(axum::extract::ConnectInfo(peer))| peer);
        return worker_handoff(&state, &to_agent_id, &body, parent, (&headers, peer)).await;
    }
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
        return pg_required_response();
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

    use crate::services::agents::delegation::{HandoffOrigin, handoff_origin};
    let delegation_error =
        |status, error: &str| (status, Json(json!({"ok": false, "error": error})));
    let HandoffOrigin {
        requester_bindings,
        metadata,
        delegation,
        mut route,
    } = match handoff_origin(
        pool,
        &body.from_agent_id,
        &to_agent_id,
        body.delegation == Some(true),
        body.origin_id.as_deref(),
        body.metadata,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err((status, error)) => {
            super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "handoff", error);
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
            return delegation_error(status, error);
        }
    };

    let parent_turn_id = super::agents_turn_target::handoff_parent_turn_id(
        pool,
        registry,
        requester_bindings.as_ref(),
        &body.from_agent_id,
        body.parent_turn_id.as_deref(),
    )
    .await;
    let started = crate::services::discord::agent_handoff::start_agent_handoff_turn(
        registry,
        pool,
        &body.from_agent_id,
        &to_agent_id,
        &body.prompt,
        channel_kind,
        body.prefix.unwrap_or(true),
        body.expect_reply,
        body.source,
        metadata,
        parent_turn_id.as_deref(),
        route.as_mut(),
    )
    .await;
    if let Some(route) = route {
        // An unavailable start may have reached the owner before its response was lost.
        let keep_route = started
            .as_ref()
            .err()
            .is_none_or(|error| error.status() == StatusCode::SERVICE_UNAVAILABLE);
        if settle_delegation_route(route, keep_route).await.is_err() {
            return delegation_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "delegation_route_unavailable",
            );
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
            let mut value = response.to_value();
            if let Some(delegation) = delegation {
                attach_accept_card(registry, &delegation, response.channel_id_num, &mut value)
                    .await;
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
    }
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
