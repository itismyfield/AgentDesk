//! Health observations describe readiness without fixing config or controlling a server.

use super::discord_checks;
use super::runtime_checks::{check_degraded_reasons, check_runtime_root, check_server_running};
use super::service_manager::check_service_manager;
use super::*;

pub(super) fn build_core_checks(cfg: &config::Config, snapshot: &HealthSnapshot) -> Vec<Check> {
    let mut checks = vec![
        check_server_running(snapshot),
        discord_checks::check_discord_bot(snapshot),
        check_degraded_reasons(snapshot),
        check_health_db_dashboard(snapshot),
        check_config_audit(snapshot),
        api_exposure::check_server_api_exposure(cfg),
        check_runtime_root(),
        config_dir_checks::check_data_dir(cfg),
        config_dir_checks::check_routine_script_registration(cfg),
        check_service_manager(),
        db_checks::check_postgres_connection(cfg),
        db_checks::check_db_integrity(cfg),
        db_checks::check_stale_zero_byte_db_files(cfg),
        check_github_repo_registry(cfg),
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
    use crate::config::session_hosts::EndpointMode;
    if !cfg
        .session_hosts
        .herdr
        .endpoints
        .values()
        .any(|e| e.mode == EndpointMode::UserDefault)
    {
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
            && cfg
                .session_hosts
                .herdr
                .endpoints
                .iter()
                .filter(|(_, e)| e.mode == EndpointMode::UserDefault)
                .all(|(key, _)| {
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
    let check = if ready {
        Check::ok(
            "herdr_user_default",
            CheckGroup::Core,
            "Herdr user server policy",
            detail,
        )
    } else {
        Check::warn(
            "herdr_user_default",
            CheckGroup::Core,
            "Herdr user server policy",
            detail,
            "Inspect each endpoint's node, next_restart_ready, startup_proof, reason/action and checker diagnostics. Run bare herdr manually on its execution node if absent; repair its user config and retry. Doctor does not write config, create a daemon, or restart servers.",
        )
    };
    let mut evidence = evidence;
    if let Some(checker) = snapshot
        .body
        .as_ref()
        .and_then(|body| body.get("herdr_checker"))
    {
        evidence["checker_evidence"] = checker.clone();
    }
    Some(
        check
            .with_subsystem("health")
            .with_fix_safety(FixSafety::NotFixable)
            .with_evidence(evidence),
    )
}

fn check_health_db_dashboard(snapshot: &HealthSnapshot) -> Check {
    let Some(body) = snapshot.body.as_ref() else {
        return Check::fail(
            "health_db_dashboard",
            CheckGroup::Core,
            "DB/Dashboard Health",
            "health payload unavailable",
            "The dcserver health detail endpoint must be reachable to summarize DB/dashboard status.",
        )
        .with_subsystem("health")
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

    match (db_ok, dashboard_ok) {
        (Some(true), Some(true)) => Check::ok(
            "health_db_dashboard",
            CheckGroup::Core,
            "DB/Dashboard Health",
            detail.clone(),
        )
        .with_subsystem("health")
        .with_path(health_detail_endpoint(&snapshot.base))
        .with_expected_actual("db=true dashboard=true", detail)
        .with_evidence(evidence),
        (Some(false), _) => Check::fail(
            "health_db_dashboard",
            CheckGroup::Core,
            "DB/Dashboard Health",
            detail.clone(),
            "DB health is false. Check the Postgres source-of-truth status first.",
        )
        .with_subsystem("health")
        .with_severity(Severity::Error)
        .with_path(health_detail_endpoint(&snapshot.base))
        .with_expected_actual("db=true", detail)
        .with_evidence(evidence)
        .with_security_exposure(SecurityExposure::OperationalMetadata),
        (_, Some(false)) => Check::warn(
            "health_db_dashboard",
            CheckGroup::Core,
            "DB/Dashboard Health",
            detail.clone(),
            "Dashboard dist is missing or unreadable. Even if the API is working, check the UI asset deployment status.",
        )
        .with_subsystem("health")
        .with_path(health_detail_endpoint(&snapshot.base))
        .with_expected_actual("dashboard=true", detail)
        .with_evidence(evidence)
        .with_security_exposure(SecurityExposure::OperationalMetadata),
        _ => Check::warn(
            "health_db_dashboard",
            CheckGroup::Core,
            "DB/Dashboard Health",
            detail.clone(),
            "The health detail payload does not provide a DB/dashboard summary.",
        )
        .with_subsystem("health")
        .with_path(health_detail_endpoint(&snapshot.base))
        .with_expected_actual("db/dashboard fields present", detail)
        .with_evidence(evidence),
    }
}

fn check_config_audit(snapshot: &HealthSnapshot) -> Check {
    let Some(body) = snapshot.body.as_ref() else {
        return Check::fail(
            "config_audit",
            CheckGroup::Core,
            "Config Audit",
            "health payload unavailable",
            "Cannot read config audit report.",
        )
        .with_subsystem("config_audit")
        .with_fix_safety(FixSafety::NotFixable);
    };
    let Some(report) = body.get("config_audit") else {
        return Check::warn(
            "config_audit",
            CheckGroup::Core,
            "Config Audit",
            "no persisted config audit report in health detail",
            "The dcserver startup config audit has not run yet, or there is no persisted report.",
        )
        .with_subsystem("config_audit")
        .with_path(health_detail_endpoint(&snapshot.base))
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
    let db = report.get("db").cloned().unwrap_or_else(|| json!({}));
    let evidence = json!({
        "status": status,
        "warnings_count": warnings_count,
        "actions_count": actions_count,
        "db": {
            "missing_agents": db.get("missing_agents").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "extra_agents": db.get("extra_agents").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "mismatched_agents": db.get("mismatched_agents").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
            "synced_agents": db.get("synced_agents").cloned().unwrap_or(Value::Null)
        }
    });
    let detail = format!("status={status} warnings={warnings_count} actions={actions_count}");
    if status == "ok" && warnings_count == 0 {
        Check::ok(
            "config_audit",
            CheckGroup::Core,
            "Config Audit",
            detail.clone(),
        )
        .with_subsystem("config_audit")
        .with_path(health_detail_endpoint(&snapshot.base))
        .with_expected_actual("config audit ok", detail)
        .with_evidence(evidence)
        .with_security_exposure(SecurityExposure::OperationalMetadata)
    } else {
        Check::warn(
            "config_audit",
            CheckGroup::Core,
            "Config Audit",
            detail.clone(),
            "agentdesk.yaml/legacy role map/bot settings drift summary를 확인하세요. public health에는 raw source path를 노출하지 않습니다.",
        )
        .with_subsystem("config_audit")
        .with_path(health_detail_endpoint(&snapshot.base))
        .with_expected_actual("config audit ok", detail)
        .with_evidence(evidence)
        .with_security_exposure(SecurityExposure::OperationalMetadata)
        .with_next_steps(vec![format!("curl -s {}", health_detail_endpoint(&snapshot.base))])
    }
}

fn check_github_repo_registry(cfg: &config::Config) -> Check {
    let db_path = cfg.data.dir.join(&cfg.data.db_name);
    if crate::db::postgres::database_enabled(cfg) {
        return Check::ok(
            "github_repo_registry",
            CheckGroup::Core,
            "Legacy SQLite GitHub Repo Registry",
            "demoted while Postgres is enabled",
        )
        .with_subsystem("sqlite_cache")
        .with_fix_safety(FixSafety::ReadOnly)
        .with_security_exposure(SecurityExposure::OperationalMetadata)
        .with_path(db_path.display().to_string())
        .with_expected_actual(
            "Postgres source-of-truth active; SQLite github_repos is non-authoritative",
            "legacy SQLite registry check demoted",
        );
    }
    return Check::warn(
        "github_repo_registry",
        CheckGroup::Core,
        "Legacy SQLite GitHub Repo Registry",
        "retired from normal builds",
        "Postgres is the AgentDesk source-of-truth; legacy SQLite github_repos comparison is no longer compiled.",
    )
    .with_subsystem("sqlite_cache")
    .with_fix_safety(FixSafety::ReadOnly)
    .with_security_exposure(SecurityExposure::OperationalMetadata)
    .with_path(db_path.display().to_string())
    .with_expected_actual("Postgres source-of-truth active", "SQLite registry check retired");
}

#[cfg(test)]
#[path = "herdr_policy_tests.rs"]
mod tests;
