use super::*;
use crate::cli::client::ApiError;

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
            error: Some(ApiError::RemoteToken),
        };
    }

    match crate::cli::client::get_json_at(&base, "/api/health/detail").or_else(
        |error| match error {
            ApiError::Status(404, _) => crate::cli::client::get_json_at(&base, "/api/health"),
            error => Err(error),
        },
    ) {
        Ok(mut body) => {
            attach_checker_evidence(&cfg, &mut body, || {
                crate::cli::client::get_json_at(
                    &base,
                    crate::cli::doctor::contract::LATEST_STARTUP_DOCTOR_ENDPOINT,
                )
                .ok()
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
            error: Some(e),
        },
    }
}

fn attach_checker_evidence(
    cfg: &config::Config,
    body: &mut Value,
    fetch: impl FnOnce() -> Option<Value>,
) {
    if cfg.session_hosts.herdr.endpoints.is_empty() {
        return;
    }
    if let Some(doctor) = fetch()
        && let Some(evidence) = doctor.get("herdr_checker")
    {
        body["herdr_checker"] = evidence.clone();
    }
}

#[cfg(test)]
#[path = "health_snapshot_tests.rs"]
mod tests;
