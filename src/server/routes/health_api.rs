use crate::domain::ids::ChannelId;
use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::net::SocketAddr;

use crate::db::session_status::is_active_status;
use crate::domain::provider::ProviderKind;
use crate::error::{AppError, ErrorCode};
use crate::services::chat::{outbound, startup_doctor, status};
use crate::services::message_outbox::source_registry::SendCallerClass;
use crate::services::{disk_monitor, health_diagnostics};

use super::AppState;

pub(super) mod dashboard_response;
mod db_collection;
mod discord_control;
use discord_control::discord_control_endpoints_allowed;
pub use discord_control::send_to_agent_handler;
#[cfg(test)]
mod db_deadline_tests;
#[cfg(test)]
mod host_guard_tests;
#[cfg(all(test, unix))]
mod presence_unknown_tests;
mod public_projection;
mod response;
pub(in crate::server) use response::ops_sample;
mod runtime_profile;
mod session_repair;
mod writer_readiness;
use runtime_profile::attach_runtime_profile;

const X_AGENTDESK_SOURCE: &str = "x-agentdesk-source";

fn legacy_health_error(error: AppError) -> (StatusCode, Json<serde_json::Value>) {
    let status = error.status();
    let mut body = serde_json::json!({"ok": false, "error": error.message()});
    body.as_object_mut()
        .expect("health error envelope is an object")
        .extend(error.context().clone());
    (status, Json(body))
}

#[derive(Debug, Deserialize)]
struct StaleMailboxRepairRequest {
    channel_id: u64,
    #[serde(default)]
    provider: Option<String>,
    expected_has_cancel_token: Option<bool>,
    expected_execution: Option<status::MailboxExecution>,
    expected_active_user_message_id: Option<u64>,
    #[serde(default)]
    purge: bool,
}

pub(super) fn local_or_configured_control_endpoint_allowed(
    config: &crate::config::Config,
    peer_addr: Option<SocketAddr>,
) -> bool {
    if config
        .server
        .auth_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|token| !token.is_empty())
    {
        return true;
    }

    if peer_addr.is_some_and(|addr| addr.ip().is_loopback()) {
        return true;
    }

    matches!(config.server.host.trim(), "127.0.0.1" | "localhost" | "::1")
}

pub(super) fn read_rejection(
    config: &crate::config::Config,
    peer_addr: SocketAddr,
) -> Option<Response> {
    if local_or_configured_control_endpoint_allowed(config, Some(peer_addr))
        || super::auth::is_tailnet_peer(Some(peer_addr))
    {
        return None;
    }
    Some(non_loopback_rejection())
}

fn non_loopback_rejection() -> Response {
    legacy_health_error(AppError::new(
        StatusCode::FORBIDDEN,
        ErrorCode::Policy,
        "auth_token required for non-loopback host",
    ))
    .into_response()
}

fn standalone_rejection() -> Response {
    legacy_health_error(AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Config,
        "Discord not available (standalone mode)",
    ))
    .into_response()
}

fn provider_deferred_hooks_backlog_recovered(
    live_deferred_hooks: u64,
    degraded_reasons: &[serde_json::Value],
) -> bool {
    live_deferred_hooks == 0
        && !degraded_reasons.iter().any(|reason| {
            reason
                .as_str()
                .is_some_and(startup_doctor::is_provider_deferred_hooks_backlog_reason)
        })
}

fn discord_send_caller_class(peer_addr: SocketAddr, headers: &HeaderMap) -> SendCallerClass {
    let loopback = peer_addr.ip().to_canonical().is_loopback();
    let source_header = headers.get(X_AGENTDESK_SOURCE);
    let header_class = source_header
        .and_then(|value| value.to_str().ok())
        .and_then(SendCallerClass::from_header);
    match header_class {
        Some(SendCallerClass::LoopbackInternal) if !loopback => SendCallerClass::Unknown,
        Some(class) => class,
        None if source_header.is_some() => SendCallerClass::Unknown,
        None if loopback => SendCallerClass::LoopbackInternal,
        None => SendCallerClass::Unknown,
    }
}

struct StartupHealth {
    status: &'static str,
    degraded: bool,
    degraded_reasons: Vec<serde_json::Value>,
    doctor: serde_json::Value,
}

fn latest_startup_health(backlog_recovered: Option<bool>, detailed: bool) -> StartupHealth {
    let (doctor, counts) =
        startup_doctor::latest_startup_doctor_health(detailed, backlog_recovered);
    let status = startup_status_from_doctor(&doctor);
    let mut degraded_reasons = startup_doctor_count_reasons(counts.failed, counts.warned);
    if matches!(status, "doctor_pending" | "doctor_error") {
        degraded_reasons.push(serde_json::json!(format!("startup_{status}")));
    }
    let degraded = startup_status_is_degraded(status) || !degraded_reasons.is_empty();
    StartupHealth {
        status,
        degraded,
        degraded_reasons,
        doctor,
    }
}

fn startup_status_from_doctor(doctor: &serde_json::Value) -> &'static str {
    match doctor
        .get("doctor_status")
        .and_then(serde_json::Value::as_str)
    {
        Some("pending") => "doctor_pending",
        Some("missing") => "doctor_missing",
        Some("error") => "doctor_error",
        Some("failed") => "doctor_failed",
        Some("warned") => "doctor_warned",
        Some("passed") => "doctor_passed",
        Some("skipped") => "doctor_skipped",
        _ => "doctor_unknown",
    }
}

fn startup_status_is_degraded(status: &str) -> bool {
    matches!(
        status,
        "doctor_pending" | "doctor_error" | "doctor_failed" | "doctor_warned"
    )
}

fn startup_doctor_count_reasons(failed_count: u64, warned_count: u64) -> Vec<serde_json::Value> {
    let mut reasons = Vec::new();
    if failed_count > 0 {
        reasons.push(serde_json::json!(format!(
            "startup_doctor_failed:{}",
            failed_count
        )));
    }
    if warned_count > 0 {
        reasons.push(serde_json::json!(format!(
            "startup_doctor_warned:{}",
            warned_count
        )));
    }
    reasons
}

fn missing_mailbox(reason: &'static str, provider: Option<&str>) -> Response {
    let mut body = session_repair::skipped(
        crate::domain::fix_safety::FixSafety::SafeLocalRepair,
        "mailbox_not_found",
        reason,
        &serde_json::Value::Null,
        &serde_json::Value::Null,
    );
    if let Some(provider) = provider {
        body["provider"] = serde_json::Value::String(provider.to_owned());
    }
    (StatusCode::NOT_FOUND, Json(body)).into_response()
}

pub(crate) async fn delete_owned_message(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    principal: Option<axum::Extension<crate::api_caller_observability::RequestPrincipal>>,
    axum::extract::Path((channel, message)): axum::extract::Path<(String, String)>,
) -> axum::response::Result<super::respond::Reply> {
    use crate::domain::ids::MessageId;
    use crate::services::automation::list::{Automations, forbidden};
    let registry =
        discord_control_registry(&state, peer, &headers).map_err(|response| *response)?;
    let channel = channel
        .parse::<ChannelId>()
        .map_err(|_| AppError::bad_request("invalid channel id"))?;
    let message = message
        .parse::<MessageId>()
        .map_err(|_| AppError::bad_request("invalid message id"))?;
    let principal = principal.ok_or_else(|| forbidden("caller_required"))?.0;
    let agent = principal
        .claimed_agent_id
        .ok_or_else(|| forbidden("caller_agent_required"))?;
    let origin = principal
        .claimed_channel_id
        .ok_or_else(|| forbidden("caller_channel_required"))?;
    let caller = Automations::new(&state)?
        .routine_requester(&agent, &origin, true)
        .await?;
    let parent = caller
        .registered_channel
        .ok_or_else(|| forbidden("channel_not_owned"))?;
    let origin = caller
        .channel_id
        .ok_or_else(|| forbidden("caller_channel_required"))?;
    if origin != parent.to_string() && origin != channel.get().to_string() {
        return Err(forbidden("channel_not_owned").into());
    }
    crate::services::chat::button_cards::delete_owned_message(
        registry,
        state.require_pg_pool()?,
        &agent,
        ChannelId::new(parent),
        channel,
        message,
    )
    .await
    .map_err(|(status, reason)| AppError::new(status, ErrorCode::Discord, reason))?;
    Ok(super::respond::ok(
        serde_json::json!({"ok": true, "channel_id":channel.get().to_string(), "message_id":message.get().to_string()}),
    ))
}

fn discord_control_registry<'a>(
    state: &'a AppState,
    peer_addr: SocketAddr,
    headers: &HeaderMap,
) -> Result<&'a status::HealthRegistry, Box<Response>> {
    if !discord_control_endpoints_allowed(&state.config, Some(peer_addr), headers) {
        return Err(Box::new(non_loopback_rejection()));
    }
    state
        .health_registry
        .as_deref()
        .ok_or_else(|| Box::new(standalone_rejection()))
}

fn legacy_json_response(status_str: &str, response_body: &str) -> Response {
    let status = parse_status_code(status_str);
    let json: serde_json::Value =
        serde_json::from_str(response_body).unwrap_or(serde_json::json!({"error": "internal"}));
    (status, Json(json)).into_response()
}

fn stale_mailbox_repair_applied(removed_token: bool, session_disconnected_count: usize) -> bool {
    removed_token || session_disconnected_count > 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegistryPurgeDecision {
    NotRequested,
    Run,
    Skip(&'static str),
}

fn registry_purge_decision(purge_requested: bool, repair_status: &str) -> RegistryPurgeDecision {
    if !purge_requested {
        return RegistryPurgeDecision::NotRequested;
    }
    if repair_status == "applied" {
        RegistryPurgeDecision::Run
    } else {
        RegistryPurgeDecision::Skip("repair_not_fully_applied")
    }
}

fn apply_worker_recovery_reasons(
    status: &mut status::HealthStatus,
    degraded_reasons: &mut Vec<serde_json::Value>,
) {
    for reason in crate::server::worker_recovery::recovery_health_reasons() {
        *status = status.worsen(status::HealthStatus::Degraded);
        degraded_reasons.push(serde_json::json!(reason));
    }
}

pub async fn health_handler(State(state): State<AppState>) -> Response {
    response::health_response(&state, false).await
}

pub async fn health_detail_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
) -> Response {
    if let Some(response) = read_rejection(&state.config, peer_addr) {
        return response;
    }
    response::health_response(&state, true).await
}

pub async fn startup_doctor_latest_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
) -> Response {
    if let Some(response) = read_rejection(&state.config, peer_addr) {
        return response;
    }

    Json(startup_doctor::latest_startup_doctor_response_json()).into_response()
}

pub async fn stale_mailbox_repair_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !local_or_configured_control_endpoint_allowed(&state.config, Some(peer_addr)) {
        return non_loopback_rejection();
    }

    let body_str = String::from_utf8_lossy(&body);
    let request = match serde_json::from_str::<StaleMailboxRepairRequest>(&body_str) {
        Ok(request) => request,
        Err(error) => {
            return legacy_health_error(AppError::bad_request(format!("invalid request: {error}")))
                .into_response();
        }
    };

    let provider_filter =
        if let Some(raw) = super::respond::trimmed_nonempty(request.provider.as_deref()) {
            let Some(provider) = ProviderKind::from_str(raw) else {
                return legacy_health_error(
                    AppError::bad_request("invalid provider").with_context("provider", raw),
                )
                .into_response();
            };
            Some(provider)
        } else {
            None
        };
    let channel_id = ChannelId::new(request.channel_id);
    let channel = channel_id.get();
    let registry = state.health_registry.as_deref();
    let provider = provider_filter.as_ref().map(ProviderKind::as_str);
    let global = match provider {
        Some(_) if registry.is_none() => {
            return missing_mailbox("provider-scoped mailbox registry unavailable", None);
        }
        Some(_) => None,
        None => {
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel_id)
        }
    };
    let mailbox = || async {
        match provider {
            Some(name) => status::provider_channel_mailbox_state(registry?, name, channel).await,
            None => {
                let snapshot = global.as_ref()?.snapshot().await;
                Some(status::ProviderMailboxState::from_snapshot(
                    channel, &snapshot,
                ))
            }
        }
    };
    let Some(before) = mailbox().await else {
        let detail = if provider.is_some() {
            "no provider-scoped mailbox exists for channel"
        } else {
            "no mailbox handle exists for channel"
        };
        return missing_mailbox(detail, provider);
    };
    let conflict = if request
        .expected_has_cancel_token
        .is_some_and(|expected| expected != before.has_cancel_token)
    {
        Some((
            "expected_evidence_mismatch",
            "mailbox evidence changed before repair",
        ))
    } else if before.holds_input || before.recovery_started {
        Some(("queue_not_empty", "live queue evidence exists"))
    } else {
        None
    };
    if let Some((gate, reason)) = conflict {
        let body = session_repair::skipped(
            crate::domain::fix_safety::FixSafety::SafeLocalRepair,
            gate,
            reason,
            &before,
            &serde_json::Value::Null,
        );
        return (StatusCode::CONFLICT, Json(body)).into_response();
    }

    let pool = state.pg_pool_ref();
    let watcher = || super::watcher_snapshot(registry, provider_filter.as_ref(), channel);
    let session = || health_diagnostics::load_channel_session_state(pool, channel);
    let before_watcher_inflight = watcher().await;
    let guarded = request.expected_execution.is_some();
    let scoped_provider = provider_filter.as_ref();
    let initial_watcher = &before_watcher_inflight;
    session_repair::with_session(
        session(),
        &before,
        &before_watcher_inflight,
        || {
            if !guarded
                && before_watcher_inflight.as_ref().is_some_and(|snapshot| {
                    snapshot.attached
                        || snapshot.tmux_session.is_some()
                        || snapshot.mailbox_active_user_msg_id.is_some()
                })
            {
                return Err(session_repair::unverified_execution(
                    &before,
                    &before_watcher_inflight,
                ));
            }
            Ok(())
        },
        |before_session_state, ()| async move {
            let (had_active_turn, session_disconnected_count, session_disconnect_error) =
                if let Some(expected) = request.expected_execution.as_ref() {
                    let refused = || {
                        session_repair::unverified_execution(&before, initial_watcher)
                            .into_response()
                    };
                    let (Some(registry), Some(kind), Some(has_token)) =
                        (registry, scoped_provider, request.expected_has_cancel_token)
                    else {
                        return refused();
                    };
                    if request.purge
                        || before_session_state.as_ref().is_some_and(|session| {
                            session.provider.as_deref() != Some(kind.as_str())
                                || matches!(
                                    session.status.as_deref(),
                                    Some("awaiting_bg" | "awaiting_user")
                                )
                        })
                        || (!has_token
                            && !before_session_state
                                .as_ref()
                                .and_then(|s| s.status.as_deref())
                                .is_some_and(is_active_status))
                    {
                        return refused();
                    }
                    match status::repair_ended_mailbox(
                        registry,
                        kind,
                        channel_id,
                        expected,
                        request.expected_active_user_message_id,
                        has_token,
                    )
                    .await
                    {
                        Ok(Some(count)) => (has_token, count as usize, None),
                        Ok(None) => return refused(),
                        Err(status::MailboxRepairError::AfterRelease(error)) => {
                            tracing::warn!(%error, channel, "session commit unconfirmed after mailbox release");
                            (true, 0, Some("session change could not be confirmed".to_owned()))
                        }
                        Err(status::MailboxRepairError::BeforeRelease(error)) => {
                            tracing::warn!(%error, channel, "mailbox repair could not commit");
                            return (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(session_repair::skipped(
                                    crate::domain::fix_safety::FixSafety::NotFixable,
                                    "measurement_unavailable",
                                    "session change could not be confirmed",
                                    &before,
                                    initial_watcher,
                                )),
                            )
                                .into_response();
                        }
                    }
                } else {
                    let source = "stale_mailbox_repair";
                    let stopped = if provider.is_some() {
                        status::stop_runtime_turn_preserving_watcher(
                            registry,
                            provider,
                            Some(channel),
                            None,
                            source,
                        )
                        .await
                    } else {
                        status::stop_providerless_runtime_turn_preserving_watcher_strict_ownership(
                            registry, channel, source,
                        )
                        .await
                    };
                    let session_disconnect_result =
                        health_diagnostics::mark_channel_sessions_disconnected(pool, channel).await;
                    let (session_disconnected_count, session_disconnect_error) =
                        match session_disconnect_result {
                            Ok(count) => (count, None),
                            Err(error) => (0, Some(error)),
                        };
                    (
                        stopped.had_active_turn,
                        session_disconnected_count,
                        session_disconnect_error,
                    )
                };
            let after_watcher_inflight = watcher().await;
            let after = mailbox()
                .await
                .unwrap_or_else(|| status::ProviderMailboxState::empty(channel));
            let (after_session_state, session_lookup_error) =
                session_repair::post_session(session().await);
            let residual_inflight = after_watcher_inflight.as_ref().is_some_and(|snapshot| {
                (!guarded && snapshot.attached)
                    || snapshot.mailbox_active_user_msg_id.is_some()
                    || snapshot.tmux_session_alive == Some(true)
            });
            let residual_working_session = after_session_state
                .as_ref()
                .and_then(|session| session.status.as_deref())
                .is_some_and(is_active_status);
            let status = session_repair::post_status(
                residual_inflight,
                residual_working_session,
                session_disconnect_error.as_deref(),
                session_lookup_error.as_deref(),
            );
            let (registry_entry_removed, registry_purge_skipped_reason) =
                match registry_purge_decision(request.purge, status) {
                    RegistryPurgeDecision::NotRequested => (false, None),
                    RegistryPurgeDecision::Skip(reason) => (false, Some(reason)),
                    RegistryPurgeDecision::Run => match registry {
                        Some(registry) => {
                            let purge = status::purge_idle_channel_mailbox_registry_entry(
                                registry, provider, channel,
                            )
                            .await;
                            (purge.removed, purge.skipped_reason)
                        }
                        None => (false, Some("registry_unavailable")),
                    },
                };
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": status == "applied",
                    "status": status,
                    "applied": stale_mailbox_repair_applied(
                        had_active_turn,
                        session_disconnected_count
                    ),
                    "skipped": false,
                    "fix_safety": crate::domain::fix_safety::FixSafety::SafeLocalRepair,
                    "safety_gate": "no_live_work_evidence",
                    "session_disconnected_count": session_disconnected_count,
                    "session_disconnect_error": session_disconnect_error,
                    "pre_repair_session": before_session_state,
                    "post_repair_session": after_session_state,
                    "post_repair_session_error": session_lookup_error,
                    "delivery_completed": false,
                    "registry_entry_removed": registry_entry_removed,
                    "registry_purge_skipped_reason": registry_purge_skipped_reason,
                    "post_repair_mailbox": after,
                    "post_repair_watcher_inflight": after_watcher_inflight
                })),
            )
                .into_response()
        },
    )
    .await
}

pub async fn send_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let registry = match discord_control_registry(&state, peer_addr, &headers) {
        Ok(registry) => registry,
        Err(response) => return *response,
    };

    let body_str = String::from_utf8_lossy(&body);
    let caller_class = discord_send_caller_class(peer_addr, &headers);
    use crate::services::chat::outbound::send_api;
    let (status_str, response_body) = if caller_class == SendCallerClass::LoopbackInternal {
        send_api::handle_send(registry, state.pg_pool_ref(), &body_str).await
    } else {
        send_api::handle_send_with_caller(registry, state.pg_pool_ref(), &body_str, caller_class)
            .await
    };
    legacy_json_response(status_str, &response_body)
}

#[cfg(test)]
mod tests;

use crate::utils::http_status::parse_health_status_code as parse_status_code;

pub async fn card_handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let registry = match discord_control_registry(&state, peer, &headers) {
        Ok(registry) => registry,
        Err(response) => return *response,
    };
    let Some(pool) = state.pg_pool_ref() else {
        return standalone_rejection();
    };
    let channel = ChannelId::deserialize(&body["channel_id"]).ok();
    let Some(id) = channel.filter(|id| id.get() <= i64::MAX as u64) else {
        let error = serde_json::json!({"error":"invalid_channel"});
        return (StatusCode::BAD_REQUEST, Json(error)).into_response();
    };
    let bot = match body.get("bot") {
        None => None,
        Some(serde_json::Value::String(bot)) => Some(bot.as_str()),
        Some(_) => {
            return super::respond::fail(StatusCode::BAD_REQUEST, "invalid_bot").into_response();
        }
    };
    let until = serde_json::from_value::<Option<chrono::DateTime<chrono::Utc>>>(
        body["answerable_until"].clone(),
    );
    let Ok(until) = until else {
        return super::respond::fail(StatusCode::BAD_REQUEST, "invalid_answerable_until")
            .into_response();
    };
    let card = &body["card"];
    card_response(
        crate::services::chat::button_cards::post(registry, pool, id, card, bot, until).await,
    )
}

fn card_response(
    result: Result<serde_json::Value, crate::services::chat::button_cards::PostError>,
) -> Response {
    use crate::services::chat::button_cards::PostError;
    match result {
        Ok(receipt) => Json(receipt).into_response(),
        Err(PostError::InteractiveBotMismatch) => super::respond::fail(
            StatusCode::BAD_REQUEST,
            "interactive_card_requires_channel_bot",
        )
        .into_response(),
        Err(PostError::Invalid(reason)) => {
            let body =
                serde_json::json!({"ok":false,"error":"invalid_card","detail":reason.to_string()});
            (StatusCode::BAD_REQUEST, Json(body)).into_response()
        }
        Err(PostError::Status(status)) => {
            let error = match status {
                StatusCode::FORBIDDEN => "card_channel_disabled",
                StatusCode::BAD_REQUEST => "invalid_card",
                _ => "card_post_failed",
            };
            super::respond::fail(status, error).into_response()
        }
    }
}
