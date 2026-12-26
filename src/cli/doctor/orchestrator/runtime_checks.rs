use super::{
    BTreeSet, Check, CheckGroup, CheckStatus, CheckTemplate, FixSafety, HealthSnapshot,
    SecurityExposure, Severity, Value, dcserver_log_hint, health, health_detail_endpoint,
    health_endpoint, highest_reason_fix_safety, highest_reason_severity, json, observation_checks,
};
use crate::cli::client::ApiError;

pub(super) fn check_runtime_path() -> Check {
    let tmpl = CheckTemplate::new("runtime_path", CheckGroup::ProviderRuntime, "Runtime PATH");
    let current = std::env::var("PATH").unwrap_or_default();
    match crate::services::platform::merged_runtime_path() {
        Some(merged) if merged == current => tmpl
            .ok("current PATH already matches provider runtime PATH")
            .with_expected_actual("runtime PATH resolved", "runtime PATH matches current PATH"),
        Some(merged) => {
            let entry_count = std::env::split_paths(&merged).count();
            tmpl.ok(format!(
                "provider subprocesses will use merged login-shell PATH ({entry_count} entries)"
            ))
            .with_expected_actual(
                "runtime PATH resolved",
                format!("merged runtime PATH with {entry_count} entries"),
            )
        }
        None => tmpl
            .fail(
                "unable to resolve provider runtime PATH",
                "Could not read the login shell PATH. Compare the service environment PATH with your shell PATH.",
            )
            .with_expected_actual("runtime PATH resolved", "runtime PATH resolution failed")
            .with_next_steps(vec!["echo $PATH".to_string()]),
    }
}

pub(super) fn check_server_running(snapshot: &HealthSnapshot) -> Check {
    let tmpl = CheckTemplate::new("server", CheckGroup::Core, "Server");
    match snapshot.body.as_ref() {
        Some(body) => {
            let ver = body
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let status = body
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    let ok = body.get("ok").and_then(Value::as_bool).unwrap_or(false);
                    let db = body.get("db").and_then(Value::as_bool).unwrap_or(false);
                    Some(if ok && db { "healthy" } else { "degraded" }.to_string())
                })
                .unwrap_or_else(|| "unknown".to_string());
            let detail = format!("{status} v{ver} on {}", snapshot.base);
            let with_path = tmpl.with_path(health_endpoint(&snapshot.base));
            if status == "healthy" {
                with_path.ok(detail).with_expected_actual(
                    "reachable healthy health endpoint",
                    format!("status={status}"),
                )
            } else {
                let observation = health::degraded_reasons(body);
                let reasons = observation.as_deref().unwrap_or(&[]);
                let reason_detail = if let Err(issue) = observation.as_ref() {
                    format!("{detail}; reasons={}", issue.describe())
                } else if reasons.is_empty() {
                    detail.clone()
                } else {
                    format!(
                        "{}; reasons={}",
                        detail,
                        reasons
                            .iter()
                            .map(|reason| reason.raw.clone())
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                with_path
                    .fail(
                        reason_detail.clone(),
                        "The health endpoint responded, but the service status is not healthy. Check the subsystem for each degraded reason first.",
                    )
                    .with_subsystem("health")
                    .with_severity(highest_reason_severity(&reasons))
                    .with_fix_safety(highest_reason_fix_safety(&reasons))
                    .with_security_exposure(SecurityExposure::OperationalMetadata)
                    .with_evidence(match &observation {
                        Ok(reasons) => health::reasons_evidence(reasons),
                        Err(issue) => json!({"measurement_issue": issue}),
                    })
                    .with_expected_actual("reachable healthy health endpoint", reason_detail)
                    .with_next_steps(vec![
                        format!("curl -s {}", health_detail_endpoint(&snapshot.base)),
                        format!("tail -n 200 {}", dcserver_log_hint()),
                    ])
            }
        }
        None => {
            let (status, severity, guidance) = match &snapshot.error {
                Some(ApiError::Status(401 | 403, _)) => (
                    "unauthorized",
                    Severity::Error,
                    "check the auth token or /api/health/detail permissions.",
                ),
                Some(ApiError::RemoteToken) => (
                    "blocked_remote_token",
                    Severity::Critical,
                    "non-loopback URL에 token을 보내려면 명시적으로 --allow-remote를 사용하세요.",
                ),
                _ => (
                    "unreachable",
                    Severity::Error,
                    "Check if the dcserver/axum server is running and if the firewall/port is accessible.",
                ),
            };
            let error = snapshot
                .error
                .as_ref()
                .map_or_else(|| "unknown error".to_string(), ToString::to_string);
            tmpl.fail(format!("{status} — {} ({error})", snapshot.base), guidance)
                .with_subsystem("server")
                .with_severity(severity)
                .with_fix_safety(FixSafety::ExplicitRestartRequired)
                .with_security_exposure(SecurityExposure::OperationalMetadata)
                .with_path(health_detail_endpoint(&snapshot.base))
                .with_expected_actual("reachable health endpoint", error)
                .with_next_steps(vec![
                    "agentdesk doctor --fix --allow-restart".to_string(),
                    format!("curl -s {}", health_endpoint(&snapshot.base)),
                ])
        }
    }
}

pub(super) fn check_runtime_root() -> Check {
    let tmpl = CheckTemplate::new("runtime_root", CheckGroup::Core, "Runtime Root");
    match crate::config::runtime_root() {
        Some(path) if path.exists() && path.is_dir() => tmpl
            .ok(format!("{}", path.display()))
            .with_path(path.display().to_string())
            .with_expected_actual("runtime root exists", "runtime root exists"),
        Some(path) => tmpl
            .fail(
                format!("{} — missing", path.display()),
                "you can create the default runtime directory with agentdesk doctor --fix.",
            )
            .with_path(path.display().to_string())
            .with_expected_actual("runtime root exists", "runtime root missing")
            .with_next_steps(vec!["agentdesk doctor --fix".to_string()]),
        None => tmpl
            .fail(
                "unable to determine runtime root",
                "check AGENTDESK_ROOT_DIR or the default ~/.adk/release path.",
            )
            .with_expected_actual(
                "runtime root path resolvable",
                "runtime root path unresolved",
            ),
    }
}

pub(super) fn check_degraded_reasons(snapshot: &HealthSnapshot) -> Check {
    let tmpl = CheckTemplate::new(
        "health_degraded_reasons",
        CheckGroup::Core,
        "Health Reasons",
    )
    .with_subsystem("health");
    let Some(body) = snapshot.body.as_ref() else {
        return tmpl
            .fail(
                snapshot.error.as_ref().map_or_else(
                    || "health endpoint unavailable".to_string(),
                    ToString::to_string,
                ),
                "could not classify degraded reasons because the health endpoint is unavailable.",
            )
            .with_security_exposure(SecurityExposure::OperationalMetadata)
            .with_fix_safety(FixSafety::NotFixable);
    };
    let reasons = match health::degraded_reasons(body) {
        Ok(reasons) => reasons,
        Err(issue) => {
            return observation_checks::unmeasured_check("health_degraded_reasons", &issue);
        }
    };
    if reasons.is_empty() {
        return tmpl
            .ok("no degraded reasons")
            .with_path(health_detail_endpoint(&snapshot.base))
            .with_expected_actual("degraded_reasons classified", "none");
    }

    let detail = reasons
        .iter()
        .map(|reason| reason.summary.clone())
        .collect::<Vec<_>>()
        .join("; ");
    let next_steps = reasons
        .iter()
        .map(|reason| reason.next_step.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let status = if reasons
        .iter()
        .any(|reason| matches!(reason.severity, Severity::Error | Severity::Critical))
    {
        CheckStatus::Fail
    } else {
        CheckStatus::Warn
    };
    let mut check = match status {
        CheckStatus::Pass => unreachable!(),
        CheckStatus::Warn => tmpl.warn(
            detail.clone(),
            "check health degraded reasons by subsystem.",
        ),
        CheckStatus::Fail => tmpl.fail(
            detail.clone(),
            "resolve error/critical degraded reasons first.",
        ),
    };
    check = check
        .with_subsystem(
            reasons
                .first()
                .map(|reason| reason.subsystem)
                .unwrap_or("health"),
        )
        .with_severity(highest_reason_severity(&reasons))
        .with_evidence(health::reasons_evidence(&reasons))
        .with_security_exposure(SecurityExposure::OperationalMetadata)
        .with_fix_safety(highest_reason_fix_safety(&reasons))
        .with_expected_actual("no degraded reasons", detail)
        .with_next_steps(next_steps);
    check
}
