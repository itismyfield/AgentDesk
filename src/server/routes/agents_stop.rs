use super::super::respond;
use super::*;
use crate::services::agents::turn::find_agent_turn_session_matching_pg;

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

#[derive(Default, serde::Deserialize)]
struct StopAgentTurnBody {
    channel_id: Option<String>,
}

pub async fn stop_agent_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    dashboard: Option<axum::Extension<crate::api_caller_observability::DashboardAction>>,
    body: axum::body::Bytes,
) -> (StatusCode, Json<serde_json::Value>) {
    let requested_channel = if body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        let parsed = match serde_json::from_slice::<StopAgentTurnBody>(&body) {
            Ok(parsed) => parsed,
            Err(_) => return respond::error(StatusCode::BAD_REQUEST, "invalid_body"),
        };
        match parsed.channel_id {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return respond::error(StatusCode::BAD_REQUEST, "invalid_channel_id");
                }
                Some(trimmed.to_owned())
            }
            None => None,
        }
    };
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
    let matches_channel = |channel: Option<&str>| {
        requested_channel.as_deref().is_none_or(|requested| {
            channel.is_some_and(|channel| {
                super::super::agents_turn_target::channel_identifier_matches(channel, requested)
            })
        })
    };
    let session = match find_agent_turn_session_matching_pg(pool, &id, matches_channel).await {
        Ok(session) => session,
        Err(error) => return query_error(error),
    };
    if let Some(requested) = requested_channel.as_deref()
        && let Some(active) = session.as_ref()
        && !matches_channel(active.runtime_channel_id.as_deref())
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": "active turn belongs to another channel",
                "code": "channel_mismatch",
                "agent_id": id,
                "channel_id": requested,
            })),
        );
    }

    let origins = if dashboard.is_some()
        && let Some(session) = session.as_ref().filter(|s| s.is_working)
        && let Some(channel) = session
            .runtime_channel_id
            .as_deref()
            .and_then(|c| c.parse().ok())
        && let Ok(service) = crate::services::automation::list::Automations::new(&state)
        && let Ok(Some(input)) = service.channel_turn(channel).await
        && session.provider.as_deref() == Some(&input.provider)
    {
        input.origins
    } else {
        Vec::new()
    };
    let record_stop = async || {
        if !origins.is_empty()
            && let Err(error) =
                crate::services::automation::stop::user_stopped(pool, "dashboard", &origins).await
        {
            tracing::warn!(%error, "dashboard stop was not saved");
        }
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
            if body["intent"] == "recorded" && body["delivery"] == "sent" {
                record_stop().await;
            }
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
            "지금 실행 중인 대화를 찾지 못했어요. 새로고침한 뒤 다시 멈춰 주세요.",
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
    if status.is_success() {
        record_stop().await;
    }
    reply(status, details, id, session.session_key, "stopped")
}
