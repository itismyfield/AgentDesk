//! Backend-neutral output API with authoritative owner fencing.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
};
use crate::services::session_forwarding::{self, ForwardCallerContext, ForwardResolution};

pub(super) struct Capture {
    pub backend: &'static str,
    pub format: &'static str,
    pub available: bool,
    pub alive: bool,
    pub text: String,
    pub reason: Option<&'static str>,
    pub truncated: bool,
}

pub(super) fn capture(session_name: &str, lines: i32) -> Capture {
    if let Some(output) = crate::services::session_backend::capture_process_output(
        session_name,
        lines.clamp(1, 2000) as usize,
    ) {
        return match output {
            Ok(output) => Capture {
                backend: "process",
                format: "jsonl",
                available: true,
                alive: output.alive,
                text: output.text,
                reason: None,
                truncated: output.truncated,
            },
            Err(reason) => unavailable("process", "jsonl", reason),
        };
    }
    #[cfg(unix)]
    {
        if let Some(text) =
            crate::services::platform::tmux::capture_pane(session_name, -lines.clamp(1, 2000))
        {
            return terminal_capture("tmux", text, None);
        }
    }
    unavailable("unattached", "unknown", "session_output_not_attached")
}

fn terminal_capture(backend: &'static str, mut text: String, lines: Option<usize>) -> Capture {
    let line_start = lines.map_or(0, |lines| {
        let keep: usize = text
            .split_inclusive('\n')
            .rev()
            .take(lines)
            .map(str::len)
            .sum();
        text.len() - keep
    });
    let mut start = line_start.max(text.len().saturating_sub(256 * 1024));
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
        let capture = super::capture("nonexistent-output-fixture", 80);
        assert!(!capture.available);
        assert!(!capture.alive);
        assert_eq!(capture.backend, "unattached");
        assert_eq!(capture.reason, Some("session_output_not_attached"));
    }
}

/// Why a session may not be read by its tmux name; the owner runtime supplies it.
pub(crate) type SessionKeyRefusal = for<'a> fn(
    &'a sqlx::PgPool,
    Option<&'a ProviderKind>,
    Option<u64>,
    &'a str,
    &'a str,
) -> futures::future::BoxFuture<'a, Option<String>>;

pub async fn tmux_output<R>(
    State(state): State<AppState<R>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(params): Query<TmuxOutputQuery>,
    refusal: SessionKeyRefusal,
    allow_hosted: bool,
) -> (StatusCode, Json<serde_json::Value>) {
    let requested_lines = params.lines.unwrap_or(TMUX_OUTPUT_DEFAULT_LINES);
    let effective_lines = requested_lines.max(1).min(TMUX_OUTPUT_MAX_LINES);

    let Some(pool) = state.pg_pool_ref() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "postgres pool unavailable"})),
        );
    };

    // Lookup session row. Prefer Postgres (authoritative) when available.
    let session_row = match dispatched_sessions_db::load_session_by_id_pg(pool, id).await {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error})),
            );
        }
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
    if let Err(response) = session_forwarding::enforce_receiver_fence(
        &headers,
        owner_instance_id.as_deref(),
        forward_context.cluster_instance_id.as_deref(),
    ) {
        return response;
    }
    if !session_forwarding::is_forwarded_request(&headers) {
        match session_forwarding::resolve_forward_target(
            &forward_context,
            owner_instance_id.as_deref(),
            pool,
        )
        .await
        {
            ForwardResolution::Local => {}
            ForwardResolution::Forward(target) => {
                if allow_hosted {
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
                    return session_forwarding::forward_json_response(request, "output", &target)
                        .await;
                }
                return session_forwarding::forward_tmux_output(
                    &forward_context,
                    &target,
                    id,
                    effective_lines,
                )
                .await;
            }
            ForwardResolution::Unavailable { status, body } => {
                return (status, Json(body));
            }
        }
    }

    let capture_clock = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_millis() as i64)
            .unwrap_or(0)
    };
    let reply = |tmux_name: Option<String>, capture: Capture, captured_at_ms: i64| {
        (
            StatusCode::OK,
            Json(json!({
                "session_id": id,
                "session_key": session_key,
                "tmux_name": tmux_name,
                "tmux_alive": capture.backend == "tmux" && capture.alive,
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

    if allow_hosted {
        let key = HostedLookupKey::OutputRow {
            id,
            session_key: &session_key,
            instance_id: owner_instance_id.as_deref(),
        };
        let captured_at_ms = capture_clock();
        match capture_hosted(
            pool,
            key,
            forward_context.cluster_instance_id.as_deref(),
            effective_lines,
        )
        .await
        {
            Ok(Some(capture)) => return reply(None, capture, captured_at_ms),
            Ok(None) => {} // A legacy row still uses the existing by-name guard.
            Err(reason) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error": reason, "session_id": id, "session_key": session_key})),
                );
            }
        }
    }

    let tmux_name = match tmux_name_from_session_key(&session_key) {
        Some(name) => name,
        _ => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": format!(
                        "session #{id} session_key does not follow legacy host:tmux or namespaced provider/token/host:tmux format"
                    ),
                    "session_id": id,
                    "session_key": session_key,
                })),
            );
        }
    };

    // Refused before any capture by name: another host's output is not this tmux pane.
    let provider_kind = provider.as_deref().and_then(ProviderKind::from_str);
    if let Some(reason) =
        refusal(pool, provider_kind.as_ref(), None, &session_key, &tmux_name).await
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": reason,
                "unsupported": "session_host_not_tmux",
                "session_id": id,
                "session_key": session_key,
                "tmux_name": tmux_name,
            })),
        );
    }

    let captured_at_ms = capture_clock();
    let capture_name = tmux_name.clone();
    let capture =
        match tokio::task::spawn_blocking(move || capture(&capture_name, effective_lines)).await {
            Ok(capture) => capture,
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error":"session output capture failed"})),
                );
            }
        };

    reply(Some(tmux_name), capture, captured_at_ms)
}

async fn capture_hosted(
    pool: &sqlx::PgPool,
    key: HostedLookupKey<'_>,
    local_node: Option<&str>,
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
    let HostedLookupKey::OutputRow { instance_id, .. } = key else {
        return Err("session output owner could not be confirmed");
    };
    if instance_id != local_node
        || local_node != Some(execution.owner.owner_node.as_str())
        || execution
            .location
            .as_ref()
            .map(|location| location.execution_node.as_str())
            != local_node
    {
        return Err("session output owner could not be confirmed");
    }

    let execution = execution.clone();
    let (backend, screen) = tokio::task::spawn_blocking(move || {
        crate::services::session_host::herdr_endpoints().capture_execution(&execution, -lines)
    })
    .await
    .map_err(|_| "session output capture failed")?
    .ok_or("session output execution could not be confirmed")?;
    if load_hosted_execution_pg(pool, key).await != HostedLookup::Found(observed) {
        return Err("session output execution changed during capture");
    }
    Ok(Some(match screen {
        Ok(text) => terminal_capture(backend, text, Some(lines as usize)),
        Err(_) => unavailable(backend, "terminal", "session_output_not_attached"),
    }))
}
