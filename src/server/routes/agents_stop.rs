use super::*;

use crate::services::agents::delegation::{DelegationIncarnation, ExactStop, ForwardedExactStop};
use crate::services::session_forwarding::ForwardCallerContext;

pub(crate) async fn stop_agent_turn_request(
    caller: Result<super::auth::HumanInputCaller, axum::response::Response>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    if body.is_empty() {
        return stop_agent_turn(State(state), Path(id)).await;
    }
    if caller.is_err() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"caller_not_allowed"})),
        );
    }
    let Ok(input) = serde_json::from_slice::<ExactStop>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"error":"delegation_stop_invalid"})),
        );
    };
    exact(&state, &id, input, &headers, None).await
}

pub(crate) async fn stop_forwarded_agent_turn(
    caller: Result<super::auth::HumanInputCaller, axum::response::Response>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ForwardedExactStop>,
) -> (StatusCode, Json<Value>) {
    if caller.is_err() || !crate::services::session_forwarding::is_forwarded_request(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"caller_not_allowed"})),
        );
    }
    exact(&state, &id, body.input, &headers, Some(body.incarnation)).await
}

async fn exact(
    state: &AppState,
    agent: &str,
    input: ExactStop,
    headers: &axum::http::HeaderMap,
    expected: Option<DelegationIncarnation>,
) -> (StatusCode, Json<Value>) {
    let Some(registry) = state.health_registry.as_deref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok":false,"error":"delegation_stop_unavailable"})),
        );
    };
    let forwarded = ForwardCallerContext {
        pg_pool: state.pg_pool.clone(),
        config: state.config.clone(),
        cluster_instance_id: state.cluster_instance_id.clone().or_else(|| {
            Some(crate::services::cluster::node_registry::resolve_self_instance_id_without_config())
        }),
    };
    match crate::services::discord::delegation_card::stop_exact(
        &forwarded,
        registry,
        headers,
        (agent, input),
        expected,
    )
    .await
    {
        Ok(body) => (StatusCode::OK, Json(body)),
        Err((status, body)) => (status, Json(body)),
    }
}

/// POST /api/agents/:id/turn/stop
pub async fn stop_agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    let Some(pool) = state.pg_pool_ref() else {
        return pg_required_response();
    };
    let session = {
        match agent_exists_pg(pool, &id).await {
            Ok(true) => {}
            Ok(false) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "agent not found"})),
                );
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": format!("query: {e}")})),
                );
            }
        }

        let refusal = crate::services::discord::admin_host_guard::row_refusal_port;
        match find_agent_turn_session_pg(pool, &id, refusal).await {
            Ok(session) => session,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": format!("query: {e}")})),
                );
            }
        }
    };

    #[cfg(unix)]
    if let Some(session) = session.as_ref().filter(|candidate| candidate.is_working)
        && let Some(expected) = &session.herdr_stop
        && let Some(registry) = state.health_registry.as_deref()
    {
        let stop = crate::services::discord::run_herdr_agent_stop;
        if let Some(mut body) = stop(registry, expected).await {
            let accepted = matches!(
                body["intent"].as_str(),
                Some("recorded" | "already_recorded")
            );
            body["ok"] = json!(accepted);
            body["agent_id"] = json!(id);
            body["session_key"] = json!(session.session_key);
            body["status"] = json!(if accepted { "stopping" } else { "refused" });
            body["queue_preserved"] = json!(true);
            body["turn_completed_at"] = serde_json::Value::Null;
            return (
                if accepted {
                    StatusCode::OK
                } else {
                    StatusCode::CONFLICT
                },
                Json(body),
            );
        }
    }

    // A session the host check refuses, working or idle, is neither stopped nor marked.
    if let Some(session) = session.as_ref() {
        let reason = session.host_unsupported.as_deref();
        #[cfg(unix)]
        let reason = reason.or(session
            .herdr_stop
            .as_ref()
            .map(|_| "no matching Herdr holder turn"));
        if let Some(reason) = reason {
            let (unsupported, key) = ("session_host_not_tmux", &session.session_key);
            let body = json!({"error": reason, "unsupported": unsupported, "session_key": key});
            return (StatusCode::CONFLICT, Json(body));
        }
    }
    let Some(session) = session.filter(|candidate| candidate.is_working) else {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "no active turn found for agent",
                "agent_id": id,
                "status": "idle",
            })),
        );
    };

    if session.session_key.trim().is_empty() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "active session is missing session_key"})),
        );
    }

    {
        let session_key = session.session_key.clone();
        let tmux_name = extract_tmux_name(&session_key).unwrap_or_else(|| session_key.clone());
        let lifecycle = stop_turn_preserving_queue(
            state.health_registry.as_deref(),
            &TurnLifecycleTarget {
                provider: session.provider.as_deref().and_then(ProviderKind::from_str),
                channel_id: session
                    .runtime_channel_id
                    .as_deref()
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(poise::serenity_prelude::ChannelId::new),
                tmux_name: tmux_name.clone(),
            },
            &format!("사용자가 {id} 에이전트 턴 수동 중단 (POST /api/agents/{id}/turn/stop)"),
        )
        .await;
        // A turn the host guard kept is running on: its session is not marked disconnected.
        if lifecycle.host_guard_kept() {
            let reason = lifecycle.refusal_reason();
            if reason.starts_with("native_stop_") {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": reason, "stop_disposition": reason, "session_key": session_key,
                    })),
                );
            }
            let (error, unsupported) = ("session host is not legacy tmux", "session_host_not_tmux");
            let body =
                json!({"error": error, "unsupported": unsupported, "session_key": session_key});
            return (StatusCode::CONFLICT, Json(body));
        }

        mark_session_disconnected_pg(pool, &session_key).await;

        let status = StatusCode::OK;
        let Json(mut body) = Json(json!({
            "ok": true,
            "session_key": session_key,
            "tmux_session": tmux_name,
            "tmux_killed": lifecycle.tmux_killed,
            "lifecycle_path": lifecycle.lifecycle_path,
            "queued_remaining": lifecycle.queue_depth,
            "queue_preserved": lifecycle.queue_preserved,
        }));
        body["agent_id"] = json!(id);
        body["session_key"] = json!(session_key);
        body["status"] = json!(if status == StatusCode::OK {
            "stopped"
        } else {
            "error"
        });
        (status, Json(body))
    }
}
