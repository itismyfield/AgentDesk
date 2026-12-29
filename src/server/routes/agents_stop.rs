use super::super::respond;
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

pub async fn stop_agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    let Some(pool) = state.pg_pool_ref() else {
        return respond::pool_unavailable();
    };
    let query_error = |error: sqlx::Error| {
        respond::error(StatusCode::INTERNAL_SERVER_ERROR, format!("query: {error}"))
    };
    match agent_exists_pg(pool, &id).await {
        Ok(true) => {}
        Ok(false) => return respond::error(StatusCode::NOT_FOUND, "agent not found"),
        Err(error) => return query_error(error),
    }
    let session = match find_agent_turn_session_pg(pool, &id).await {
        Ok(session) => session,
        Err(error) => return query_error(error),
    };

    let reply = |status: StatusCode, details, agent_id, session_key, success| {
        let ok = status.is_success();
        (
            status,
            Json(json!(AgentTurnStopResponse {
                details,
                ok,
                agent_id,
                session_key,
                status: if ok { success } else { "refused" },
            })),
        )
    };

    #[cfg(unix)]
    if let Some(session) = session.as_ref().filter(|candidate| candidate.is_working)
        && let Some(expected) = &session.hosted_stop
        && let Some(registry) = state.health_registry.as_deref()
    {
        let stop = crate::services::chat::run_hosted_agent_stop;
        if let Some(mut body) = stop(registry, expected).await {
            let status = match body["intent"].as_str() {
                Some("recorded" | "already_recorded") => StatusCode::OK,
                _ => StatusCode::CONFLICT,
            };
            body["queue_preserved"] = json!(true);
            body["turn_completed_at"] = serde_json::Value::Null;
            return reply(status, body, id, session.session_key.clone(), "stopping");
        }
    }

    if let Some(session) = session.as_ref() {
        let reason = session.host_unsupported.as_deref();
        #[cfg(unix)]
        let reason = reason.or(session
            .hosted_stop
            .as_ref()
            .map(|_| "no matching Hosted holder turn"));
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
        return respond::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "active session is missing session_key",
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
    reply(status, details, id, session.session_key, "stopped")
}
