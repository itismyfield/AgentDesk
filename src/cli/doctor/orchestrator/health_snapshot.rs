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

    let get = |path| crate::cli::client::get_json_at(&base, path, true);
    match get("/api/health/detail").or_else(|detail_error| {
        if detail_error.status == Some(404) {
            get("/api/health")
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
        Err(e) => HealthSnapshot {
            base,
            body: None,
            failure: e.status.map(HealthFailure::Status),
            error: Some(e.message),
        },
    }
}

#[cfg(test)]
#[path = "health_snapshot_tests.rs"]
mod tests;
