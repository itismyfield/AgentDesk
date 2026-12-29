use super::{Check, CheckGroup, CheckTemplate, SecurityExposure};
#[cfg(test)]
use super::{CheckStatus, Severity};
use crate::config;

pub(super) fn check_server_api_exposure(cfg: &config::Config) -> Check {
    let token_configured = cfg
        .server
        .auth_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|token| !token.is_empty());
    let non_loopback = !crate::utils::loopback_url::is_loopback_host(&cfg.server.host);

    let (detail, next_steps) = if !non_loopback || token_configured {
        (
            "The configured server bind is loopback or has a server.auth_token.".to_string(),
            Vec::new(),
        )
    } else if cfg.server.allow_insecure_nonloopback_bind {
        (
            format!(
                "INFO: server.host={} is intentionally exposed without server.auth_token by server.allow_insecure_nonloopback_bind=true.",
                cfg.server.host
            ),
            vec![
                "See docs/operational-api-trust-boundary.md for the accepted trust boundary."
                    .into(),
            ],
        )
    } else {
        (
            format!(
                "INFO: server.host={} has no server.auth_token; the startup guard will bind to loopback.",
                cfg.server.host
            ),
            vec!["See docs/operational-api-trust-boundary.md for the bind policy.".into()],
        )
    };

    CheckTemplate::new("server_api_exposure", CheckGroup::Core, "API bind exposure")
        .ok(detail)
        .with_path("docs/operational-api-trust-boundary.md")
        .with_next_steps(next_steps)
        .with_security_exposure(SecurityExposure::PublicSurface)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenless_non_loopback_bind_reports_opt_in_or_fallback() {
        let mut cfg = config::Config::default();
        cfg.server.host = "0.0.0.0".into();
        cfg.server.auth_token = None;
        for (opted_in, detail) in [
            (true, "intentionally exposed"),
            (false, "will bind to loopback"),
        ] {
            cfg.server.allow_insecure_nonloopback_bind = opted_in;
            let check = check_server_api_exposure(&cfg);
            assert_eq!(check.status, CheckStatus::Pass, "{opted_in}");
            assert_eq!(check.severity, Severity::Info, "{opted_in}");
            assert_eq!(
                check.path.as_deref(),
                Some("docs/operational-api-trust-boundary.md"),
                "{opted_in}"
            );
            assert_eq!(check.next_steps.len(), 1, "{opted_in}");
            assert!(
                check.detail.contains(detail),
                "{opted_in}: {}",
                check.detail
            );
        }
    }
}
