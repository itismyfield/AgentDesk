use super::{
    BTreeSet, Check, CheckGroup, CheckTemplate, FixSafety, HealthFailure, HealthSnapshot,
    SecurityExposure, Severity, Value, dcserver_log_hint, health, health_detail_endpoint,
    health_endpoint, highest_reason_fix_safety, highest_reason_severity, json, observation_checks,
};

pub(super) fn build_check_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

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
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let status = body
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_else(|| {
                    if super::snapshot_is_healthy(snapshot) {
                        "healthy"
                    } else {
                        "degraded"
                    }
                });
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
                    detail
                } else {
                    format!(
                        "{}; reasons={}",
                        detail,
                        reasons
                            .iter()
                            .map(|reason| reason.raw.as_str())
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
                    .with_severity(highest_reason_severity(reasons))
                    .with_fix_safety(highest_reason_fix_safety(reasons))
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
            let error = snapshot.error.as_deref().unwrap_or("unknown error");
            let (status, severity, guidance) = match snapshot.failure {
                Some(HealthFailure::Status(401 | 403)) => (
                    "unauthorized",
                    Severity::Error,
                    "check the auth token or /api/health/detail permissions.",
                ),
                Some(HealthFailure::RemoteBlocked) => (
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
                snapshot
                    .error
                    .as_deref()
                    .unwrap_or("health endpoint unavailable"),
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

    let detail = Check::reason_summary(&reasons);
    let severity = highest_reason_severity(&reasons);
    let check = match severity {
        Severity::Error | Severity::Critical => {
            tmpl.fail(&detail, "resolve error/critical degraded reasons first.")
        }
        Severity::Info | Severity::Warning => {
            tmpl.warn(&detail, "check health degraded reasons by subsystem.")
        }
    };
    check
        .with_expected_actual("no degraded reasons", detail)
        .with_severity(severity)
        .with_degraded_reasons(&reasons)
}

impl Check {
    pub(super) fn reason_summary(reasons: &[health::ClassifiedReason]) -> String {
        reasons
            .iter()
            .map(|reason| reason.summary.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub(super) fn with_degraded_reasons(self, reasons: &[health::ClassifiedReason]) -> Self {
        let next_steps = reasons
            .iter()
            .map(|reason| reason.next_step.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let subsystem = reasons
            .first()
            .map_or(self.subsystem, |reason| reason.subsystem);
        self.with_subsystem(subsystem)
            .with_evidence(health::reasons_evidence(reasons))
            .with_security_exposure(SecurityExposure::OperationalMetadata)
            .with_fix_safety(highest_reason_fix_safety(reasons))
            .with_next_steps(next_steps)
    }
}
