use super::*;
use crate::services::agents::turn::find_agent_turn_session_pg;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct AgentTurnStopResponse {
    #[cfg_attr(test, ts(skip))]
    #[serde(flatten)]
    details: Value,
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

        match find_agent_turn_session_pg(pool, &id).await {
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
            body["turn_completed_at"] = serde_json::Value::Null;
            return (
                if accepted {
                    StatusCode::OK
                } else {
                    StatusCode::CONFLICT
                },
                Json(json!(AgentTurnStopResponse {
                    details: body,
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
            let (unsupported, key) = ("session_host_unverified", &session.session_key);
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

    let Some(nonce) = session.turn_nonce.as_deref() else {
        return (
            StatusCode::CONFLICT,
            Json(
                json!({"error": "no verified active execution", "session_key": session.session_key}),
            ),
        );
    };
    let (status, Json(details)) = crate::services::dispatched_sessions::stop_agent_process(
        &state,
        &session.session_key,
        nonce,
        &format!("사용자가 {id} 에이전트 턴 수동 중단"),
    )
    .await;
    let ok = status.is_success();
    (
        status,
        Json(json!(AgentTurnStopResponse {
            details,
            ok,
            agent_id: id,
            session_key: session.session_key,
            status: if ok { "stopped" } else { "refused" },
        })),
    )
}
