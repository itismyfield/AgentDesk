use super::discord_checks;
use super::runtime_checks::{check_degraded_reasons, check_runtime_root, check_server_running};
use super::service_manager::check_service_manager;
use super::*;

pub(super) fn build_core_checks(
    cfg: &config::Config,
    snapshot: &HealthSnapshot,
    current_audit: Option<Check>,
) -> Vec<Check> {
    let mut checks = vec![
        check_server_running(snapshot),
        discord_checks::check_discord_bot(snapshot),
        check_degraded_reasons(snapshot),
        check_health_db_dashboard(snapshot),
        current_audit.unwrap_or_else(|| check_config_audit(snapshot)),
        api_exposure::check_server_api_exposure(cfg),
        check_runtime_root(),
        config_dir_checks::check_data_dir(cfg),
        config_dir_checks::check_routine_script_registration(cfg),
        check_service_manager(),
        db_checks::check_postgres_connection(cfg),
        check_disk_usage(),
    ];
    #[cfg(target_os = "macos")]
    checks.push(fd_headroom::check_file_descriptor_headroom());
    checks.extend(check_mailbox_consistency(snapshot));
    checks.extend(configuration_audit::checks(cfg));
    if let Some(check) = user_default_check(cfg, snapshot) {
        checks.push(check);
    }
    checks
}

fn user_default_check(cfg: &config::Config, snapshot: &HealthSnapshot) -> Option<Check> {
    if cfg.session_hosts.herdr.endpoints.is_empty() {
        return None;
    }
    let health = snapshot.body.as_ref().and_then(|body| body.get("herdr"));
    let evidence = health
        .cloned()
        .unwrap_or_else(|| json!({"reason": "health_unavailable"}));
    let ready = health.is_some_and(|view| {
        !view
            .get("migration_refused")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && !view
                .get("restart_required")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            && cfg.session_hosts.herdr.endpoints.keys().all(|key| {
                view.get("endpoints")
                    .and_then(|v| v.get(key))
                    .and_then(|v| v.get("policy"))
                    .and_then(|v| v.get("next_restart_ready"))
                    .and_then(Value::as_bool)
                    == Some(true)
            })
    });
    let detail = format!(
        "UserDefault last observed fresh readiness={ready}; startup proof is independent. {}",
        evidence
    );
    let mut evidence = evidence;
    if let Some(checker) = snapshot
        .body
        .as_ref()
        .and_then(|body| body.get("herdr_checker"))
    {
        evidence["checker_evidence"] = checker.clone();
    }
    let tmpl = CheckTemplate::new(
        "herdr_user_default",
        CheckGroup::Core,
        "Herdr user server policy",
    )
    .with_subsystem("health")
    .with_fix_safety(FixSafety::NotFixable)
    .with_evidence(evidence);
    let check = if ready {
        tmpl.ok(detail)
    } else {
        tmpl.warn(
            detail,
            "Inspect each endpoint's node, next_restart_ready, startup_proof, reason/action and checker diagnostics. Run bare herdr manually on its execution node if absent; repair its user config and retry. Doctor does not write config, create a daemon, or restart servers.",
        )
    };
    Some(check)
}

fn check_health_db_dashboard(snapshot: &HealthSnapshot) -> Check {
    let base = CheckTemplate::new(
        "health_db_dashboard",
        CheckGroup::Core,
        "DB/Dashboard Health",
    )
    .with_subsystem("health");
    let Some(body) = snapshot.body.as_ref() else {
        return base
            .fail(
                "health payload unavailable",
                "The dcserver health detail endpoint must be reachable to summarize DB/dashboard status.",
            )
            .with_fix_safety(FixSafety::NotFixable)
            .with_security_exposure(SecurityExposure::OperationalMetadata);
    };

    let db_ok = body.get("db").and_then(Value::as_bool);
    let dashboard_ok = body.get("dashboard").and_then(Value::as_bool);
    let detail = format!(
        "db={} dashboard={}",
        db_ok.map_or("unknown".to_string(), |ok| ok.to_string()),
        dashboard_ok.map_or("unknown".to_string(), |ok| ok.to_string())
    );
    let evidence = json!({
        "db": db_ok,
        "dashboard": dashboard_ok,
        "server_up": body.get("server_up").and_then(Value::as_bool)
    });
    let tmpl = base
        .with_path(health_detail_endpoint(&snapshot.base))
        .with_evidence(evidence);

    match (db_ok, dashboard_ok) {
        (Some(true), Some(true)) => tmpl
            .ok(detail.clone())
            .with_expected_actual("db=true dashboard=true", detail),
        (Some(false), _) => tmpl
            .fail(
                detail.clone(),
                "DB health is false. Check the Postgres source-of-truth status first.",
            )
            .with_severity(Severity::Error)
            .with_expected_actual("db=true", detail)
            .with_security_exposure(SecurityExposure::OperationalMetadata),
        (_, Some(false)) => tmpl
            .warn(
                detail.clone(),
                "Dashboard dist is missing or unreadable. Even if the API is working, check the UI asset deployment status.",
            )
            .with_expected_actual("dashboard=true", detail)
            .with_security_exposure(SecurityExposure::OperationalMetadata),
        _ => tmpl
            .warn(
                detail.clone(),
                "The health detail payload does not provide a DB/dashboard summary.",
            )
            .with_expected_actual("db/dashboard fields present", detail),
    }
}

pub(super) fn check_config_file() -> Check {
    let path = config::resolved_config_path();
    let base = CheckTemplate::new("config_audit", CheckGroup::Core, "Config Audit")
        .with_subsystem("config_audit")
        .with_path(path.display().to_string())
        .with_security_exposure(SecurityExposure::LocalPath);
    let report = (|| -> anyhow::Result<_> {
        let cfg = config::load_from_path(&path)?;
        config::session_hosts::audit_tui_hosts(&cfg)
            .map_err(|error| anyhow::anyhow!("Invalid config {}: {error:#}", path.display()))?;
        let root =
            config::runtime_root().ok_or_else(|| anyhow::anyhow!("runtime root unavailable"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(runtime.block_on(
            crate::services::discord_config_audit::audit_config_for_doctor(
                &root,
                path.clone(),
                cfg,
            ),
        ))
    })();
    match report {
        Err(error) => base.fail(
            crate::utils::redact::redact_known_secrets(&format!("{error:#}")),
            "Fix the configuration file and run agentdesk doctor again.",
        ),
        Ok(report) => {
            let detail = format!(
                "status={} warnings={} actions={}",
                report.status,
                report.warnings_count,
                report.actions.len()
            );
            let base = base.with_evidence(config_audit_evidence(&json!(&report)));
            if report.warnings.is_empty() {
                base.ok(detail)
            } else {
                base.warn(
                    crate::utils::redact::redact_known_secrets(&format!(
                        "{detail}; {}",
                        report.warnings.join("; ")
                    )),
                    "Review the current configuration and stored agent roster.",
                )
            }
        }
    }
}

fn check_config_audit(snapshot: &HealthSnapshot) -> Check {
    let base = CheckTemplate::new("config_audit", CheckGroup::Core, "Config Audit")
        .with_subsystem("config_audit");
    let Some(body) = snapshot.body.as_ref() else {
        return base
            .fail(
                "health payload unavailable",
                "Cannot read config audit report.",
            )
            .with_fix_safety(FixSafety::NotFixable);
    };
    let endpoint = health_detail_endpoint(&snapshot.base);
    let with_path = base.with_path(&endpoint);
    let Some(report) = body.get("config_audit") else {
        return with_path
            .warn(
                "no persisted config audit report in health detail",
                "The dcserver startup config audit has not run yet, or there is no persisted report.",
            )
            .with_expected_actual("config_audit report present", "missing");
    };
    let status = report
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let warnings_count = report
        .get("warnings_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let actions_count = report
        .get("actions")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let evidence = config_audit_evidence(report);
    let detail = format!("status={status} warnings={warnings_count} actions={actions_count}");
    let tmpl = with_path
        .with_evidence(evidence)
        .with_security_exposure(SecurityExposure::OperationalMetadata);
    if status == "ok" && warnings_count == 0 {
        tmpl.ok(detail.clone())
            .with_expected_actual("config audit ok", detail)
    } else {
        tmpl.warn(
            detail.clone(),
            "agentdesk.yaml/legacy role map/bot settings drift summary를 확인하세요. public health에는 raw source path를 노출하지 않습니다.",
        )
        .with_expected_actual("config audit ok", detail)
        .with_next_steps(vec![format!("curl -s {endpoint}")])
    }
}

fn config_audit_evidence(report: &Value) -> Value {
    let status = report
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let warnings_count = report
        .get("warnings_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let actions_count = report
        .get("actions")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let db = report.get("db").cloned().unwrap_or_else(|| json!({}));
    json!({
        "status": status,
        "warnings_count": warnings_count,
        "actions_count": actions_count,
        "db": {
            "missing_agents": db.get("missing_agents").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "extra_agents": db.get("extra_agents").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "mismatched_agents": db.get("mismatched_agents").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "synced_agents": db.get("synced_agents").cloned().unwrap_or(Value::Null)
        }
    })
}

#[cfg(test)]
#[path = "herdr_policy_tests.rs"]
mod tests;
