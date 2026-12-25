//! Backend-neutral output API with authoritative owner fencing.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
};

pub(super) struct Capture {
    pub backend: &'static str,
    pub format: &'static str,
    pub available: bool,
    pub alive: bool,
    pub text: String,
    pub reason: Option<&'static str>,
    pub truncated: bool,
}

fn unattached() -> Capture {
    unavailable("unattached", "unknown", "session_output_not_attached")
}

fn terminal_capture(backend: &'static str, mut text: String, lines: usize) -> Capture {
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
    Capture {
        backend,
        format: "terminal",
        available: true,
        alive: true,
        text,
        reason: None,
        truncated: start > 0,
    }
}

fn unavailable(backend: &'static str, format: &'static str, reason: &'static str) -> Capture {
    Capture {
        backend,
        format,
        available: false,
        alive: false,
        text: String::new(),
        reason: Some(reason),
        truncated: false,
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn windows_missing_process_is_unavailable_instead_of_empty_tmux_success() {
        let capture = super::unattached();
        assert!(!capture.available);
        assert!(!capture.alive);
        assert_eq!(capture.backend, "unattached");
        assert_eq!(capture.reason, Some("session_output_not_attached"));
    }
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

    let capture_clock = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_millis() as i64)
            .unwrap_or(0)
    };
    let reply = |capture: Capture, captured_at_ms: i64| {
        (
            StatusCode::OK,
            Json(json!({
                "session_id": id,
                "session_key": session_key,
                "backend": capture.backend,
                "alive": capture.alive,
                "available": capture.available,
                "output_format": capture.format,
                "unavailable_reason": capture.reason,
                "truncated": capture.truncated,
                "agent_id": agent_id,
                "provider": provider,
                "status": status,
                "lines_requested": requested_lines,
                "lines_effective": effective_lines,
                "recent_output": capture.text,
                "captured_at_ms": captured_at_ms,
            })),
        )
    };

    let key = HostedLookupKey::OutputRow {
        id,
        session_key: &session_key,
        instance_id: owner_instance_id.as_deref(),
    };
    let captured_at_ms = capture_clock();
    match capture_hosted(pool, key, effective_lines).await {
        Ok(capture) => reply(capture.unwrap_or_else(unattached), captured_at_ms),
        Err(reason) => (
            StatusCode::CONFLICT,
            Json(json!({"error": reason, "session_id": id, "session_key": session_key})),
        ),
    }
}

async fn capture_hosted(
    pool: &sqlx::PgPool,
    key: HostedLookupKey<'_>,
    lines: i32,
) -> Result<Option<Capture>, &'static str> {
    let HostedLookup::Found(observed) = load_hosted_execution_pg(pool, key).await else {
        return Err("session output row could not be confirmed");
    };
    let execution = match &observed.record {
        HostedRecord::Known(execution) => execution,
        HostedRecord::Legacy => return Ok(None),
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
    Ok(Some(match screen {
        Ok(text) => terminal_capture(backend, text, lines as usize),
        Err(_) => unavailable(backend, "terminal", "session_output_not_attached"),
    }))
}
