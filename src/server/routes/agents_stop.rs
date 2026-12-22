use super::*;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct AgentTurnStopResponse {
    #[serde(flatten)]
    #[cfg_attr(test, ts(skip))]
    detail: Value,
    ok: bool,
    agent_id: String,
    session_key: String,
    status: &'static str,
}

/// POST /api/agents/:id/turn/stop
pub async fn stop_agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    let Some(pool) = state.pg_pool_ref() else {
        return super::super::respond::pool_unavailable();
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
            body["queue_preserved"] = json!(true);
            body["turn_completed_at"] = Value::Null;
            return (
                if accepted {
                    StatusCode::OK
                } else {
                    StatusCode::CONFLICT
                },
                Json(json!(AgentTurnStopResponse {
                    detail: body,
                    ok: accepted,
                    agent_id: id,
                    session_key: session.session_key.clone(),
                    status: if accepted { "stopping" } else { "refused" },
                })),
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

        let detail = json!({
            "tmux_session": tmux_name,
            "tmux_killed": lifecycle.tmux_killed,
            "lifecycle_path": lifecycle.lifecycle_path,
            "queued_remaining": lifecycle.queue_depth,
            "queue_preserved": lifecycle.queue_preserved,
        });
        (
            StatusCode::OK,
            Json(json!(AgentTurnStopResponse {
                detail,
                ok: true,
                agent_id: id,
                session_key,
                status: "stopped",
            })),
        )
    }
}
