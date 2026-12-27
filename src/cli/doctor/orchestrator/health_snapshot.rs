use super::*;

pub(super) fn fetch_health_snapshot(options: &DoctorOptions) -> HealthSnapshot {
    let cfg = config::runtime_config();
    let base = if options.run_context == RunContext::StartupOnce {
        cfg.server.local_base_url()
    } else {
        crate::cli::client::api_base()
    };
    if cfg
        .server
        .auth_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|token| !token.is_empty())
        && !options.allow_remote
        && !health::is_loopback_base_url(&base)
    {
        return HealthSnapshot {
            base,
            body: None,
            error: Some(
                "non-loopback AGENTDESK_API_URL with configured auth token requires --allow-remote"
                    .into(),
            ),
            failure: Some(HealthFailure::RemoteBlocked),
        };
    }

    let fetched =
        crate::cli::client::get_json_at(&base, "/api/health/detail").or_else(|e| match e.status {
            Some(404) => crate::cli::client::get_json_at(&base, "/api/health"),
            _ => Err(e),
        });
    match fetched.or_else(|e| match e.status {
        Some(503) if reports_unhealthy(&e.reply) => Ok(e.reply),
        _ => Err(e),
    }) {
        Ok(body) => HealthSnapshot {
            base,
            body: Some(body),
            error: None,
            failure: None,
        },
        Err(e) => HealthSnapshot {
            base,
            body: None,
            failure: e.status.map(HealthFailure::Status),
            error: Some(e.status.map_or(e.message, |code| {
                let reason = e.reply["error"].as_str().unwrap_or_default();
                crate::cli::client::status_error_message(code, reason)
            })),
        },
    }
}

fn reports_unhealthy(reply: &Value) -> bool {
    reply["status"] == "unhealthy"
        && reply["version"].is_string()
        && reply["db"].is_boolean()
        && reply["server_up"].is_boolean()
        && health::degraded_reasons(reply).is_ok()
}

#[cfg(test)]
#[path = "health_snapshot_tests.rs"]
mod tests;
