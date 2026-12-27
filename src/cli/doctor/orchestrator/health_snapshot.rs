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

    match crate::cli::client::get_json_at(&base, "/api/health/detail").or_else(|detail_error| {
        if detail_error.status == Some(404) {
            crate::cli::client::get_json_at(&base, "/api/health")
        } else {
            Err(detail_error)
        }
    }) {
        Ok(body) => HealthSnapshot {
            base,
            body: Some(body),
            error: None,
            failure: None,
        },
        Err(e) => {
            let reply = e.reply.unwrap_or_default();
            let answered = e.status == Some(503) && reports_unhealthy(&reply);
            let error = e.status.map_or(e.message, |code| {
                let reason = reply["error"].as_str().unwrap_or_default();
                crate::cli::client::status_error_message(code, reason)
            });
            HealthSnapshot {
                base,
                failure: e.status.filter(|_| !answered).map(HealthFailure::Status),
                error: (!answered).then_some(error),
                body: answered.then_some(reply),
            }
        }
    }
}

fn reports_unhealthy(reply: &Value) -> bool {
    reply["status"] == "unhealthy"
        && reply["version"].is_string()
        && reply["db"].is_boolean()
        && reply["server_up"].is_boolean()
        && reply["degraded_reasons"]
            .as_array()
            .is_some_and(|reasons| reasons.iter().all(Value::is_string))
}

#[cfg(test)]
#[path = "health_snapshot_tests.rs"]
mod tests;
