use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
};

struct Capture {
    backend: &'static str,
    format: &'static str,
    text: Option<String>,
}

fn output_tail(mut text: String, lines: usize) -> (String, bool) {
    let keep: usize = text
        .split_inclusive('\n')
        .rev()
        .take(lines)
        .map(str::len)
        .sum();
    let mut start = (text.len() - keep).max(text.len().saturating_sub(256 * 1024));
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if start > 0 {
        text = text.split_off(start);
    }
    (text, start > 0)
}

pub async fn session_output<R>(
    State(state): State<AppState<R>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(params): Query<SessionOutputQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    let requested_lines = params.lines.unwrap_or(SESSION_OUTPUT_DEFAULT_LINES);
    let effective_lines = requested_lines.max(1).min(SESSION_OUTPUT_MAX_LINES);

    let Some(pool) = state.pg_pool_ref() else {
        return error_reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            "postgres pool unavailable",
        );
    };

    let session_row = match dispatched_sessions_db::load_session_by_id_pg(pool, id).await {
        Ok(value) => value,
        Err(error) => return error_reply(StatusCode::INTERNAL_SERVER_ERROR, error),
    };

    let Some((session_key, agent_id, provider, status, owner_instance_id)) = session_row else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": format!("session #{id} not found"),
                "session_id": id,
            })),
        );
    };

    let forward_context = ForwardCallerContext::from(&state);
    let owner = owner_instance_id.as_deref();
    match resolve_forwarded_session(&forward_context, &headers, owner, pool).await {
        Ok(ForwardResolution::Forward(target)) => {
            let endpoint = format!("/api/sessions/{id}/output");
            let request = match session_forwarding::trusted_request(
                &forward_context,
                &target,
                reqwest::Method::GET,
                &endpoint,
            ) {
                Ok(request) => request.query(&[("lines", requested_lines)]),
                Err(response) => return response,
            };
            return session_forwarding::forward_json_response(request, "output", &target).await;
        }
        Ok(_) => {}
        Err(reply) => return reply,
    }

    let key = HostedLookupKey::OutputRow {
        id,
        session_key: &session_key,
        instance_id: owner_instance_id.as_deref(),
    };
    let captured_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0);
    let capture = match capture_hosted(pool, key, effective_lines).await {
        Ok(capture) => capture,
        Err(reason) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": reason, "session_id": id, "session_key": session_key})),
            );
        }
    };
    let available = capture.text.is_some();
    let (text, truncated) = output_tail(capture.text.unwrap_or_default(), effective_lines as usize);
    (
        StatusCode::OK,
        Json(json!({
            "session_id": id,
            "session_key": session_key,
            "backend": capture.backend,
            "alive": available,
            "available": available,
            "output_format": capture.format,
            "unavailable_reason": (!available).then_some("session_output_not_attached"),
            "truncated": truncated,
            "agent_id": agent_id,
            "provider": provider,
            "status": status,
            "lines_requested": requested_lines,
            "lines_effective": effective_lines,
            "recent_output": text,
            "captured_at_ms": captured_at_ms,
        })),
    )
}

async fn capture_hosted(
    pool: &sqlx::PgPool,
    key: HostedLookupKey<'_>,
    lines: i32,
) -> Result<Capture, &'static str> {
    let HostedLookup::Found(observed) = load_hosted_execution_pg(pool, key).await else {
        return Err("session output row could not be confirmed");
    };
    let execution = match &observed.record {
        HostedRecord::Known(execution) => execution,
        HostedRecord::Legacy => {
            return Ok(Capture {
                backend: "unattached",
                format: "unknown",
                text: None,
            });
        }
        HostedRecord::Unknown(_) => return Err("session output execution could not be confirmed"),
    };
    let local_node = crate::config::session_hosts::local_node();
    if local_node.as_deref() != Some(execution.owner.owner_node.as_str())
        || execution
            .location
            .as_ref()
            .map(|location| location.execution_node.as_str())
            != local_node.as_deref()
    {
        return Err("session output owner could not be confirmed");
    }

    let execution = execution.clone();
    let (backend, screen) = tokio::task::spawn_blocking(move || {
        crate::services::session_host::registry::capture_execution(&execution, lines.unsigned_abs())
    })
    .await
    .map_err(|_| "session output capture failed")?
    .ok_or("session output execution could not be confirmed")?;
    if load_hosted_execution_pg(pool, key).await != HostedLookup::Found(observed) {
        return Err("session output execution changed during capture");
    }
    Ok(Capture {
        backend,
        format: "terminal",
        text: screen.ok(),
    })
}
