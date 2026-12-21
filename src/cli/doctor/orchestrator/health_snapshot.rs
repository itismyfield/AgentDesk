//! Resolve startup diagnostics against the local process listener.
use super::*;

pub(super) fn fetch_health_snapshot(options: &DoctorOptions) -> HealthSnapshot {
    let cfg = config::runtime_config();
    // Startup diagnostics describe this process, even when the user's CLI
    // target is a remote leader. Manual doctor keeps its remote opt-in gate.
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
                    .to_string(),
            ),
        };
    }

    match crate::cli::client::get_json_at(&base, "/api/health/detail").or_else(|detail_error| {
        if detail_error.contains("(404)") {
            crate::cli::client::get_json_at(&base, "/api/health")
        } else {
            Err(detail_error)
        }
    }) {
        Ok(mut body) => {
            attach_checker_evidence(&cfg, &mut body, || {
                crate::cli::client::get_json_at(
                    &base,
                    crate::cli::doctor::contract::LATEST_STARTUP_DOCTOR_ENDPOINT,
                )
            });
            HealthSnapshot {
                base,
                body: Some(body),
                error: None,
            }
        }
        Err(e) => HealthSnapshot {
            base,
            body: None,
            error: Some(e.to_string()),
        },
    }
}

fn attach_checker_evidence(
    cfg: &config::Config,
    body: &mut Value,
    fetch: impl FnOnce() -> Result<Value, String>,
) {
    if !cfg
        .session_hosts
        .herdr
        .endpoints
        .values()
        .any(|endpoint| endpoint.mode == crate::config::session_hosts::EndpointMode::UserDefault)
    {
        return;
    }
    if let Ok(doctor) = fetch()
        && let Some(evidence) = doctor.get("herdr_checker")
    {
        body["herdr_checker"] = evidence.clone();
    }
}

#[cfg(test)]
#[path = "health_snapshot_tests.rs"]
mod tests;
