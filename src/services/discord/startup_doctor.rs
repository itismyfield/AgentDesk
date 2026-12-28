use crate::runtime_layout::boot_id::current_boot_id_at;
use serde::Serialize;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

pub(crate) const LATEST_STARTUP_DOCTOR_ENDPOINT: &str = "/api/doctor/startup/latest";

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum RunContext {
        ManualCli => "manual_cli",
        StartupOnce => "startup_once",
        RestartFollowup => "restart_followup",
    }
    pub(crate) fn as_str(self) -> &'static str
);

#[async_trait::async_trait]
pub(crate) trait StartupDoctorEffects: Send + Sync + 'static {
    async fn record_skip(&self);
    async fn run_now(&self);
    async fn upgrade_skip(&self);
}

pub(crate) fn startup_artifact_root() -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join("runtime").join("doctor").join("startup"))
}

pub(crate) fn current_boot_id() -> Result<String, String> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| "AGENTDESK runtime root is not resolvable".to_string())?;
    current_boot_id_at(&root)
}

pub(crate) fn latest_startup_artifact_path() -> Option<PathBuf> {
    let root = startup_artifact_root()?;
    let boot_id = current_boot_id().ok()?;
    Some(root.join(format!("{boot_id}.json")))
}

fn latest_startup_artifact_lock_path() -> Option<PathBuf> {
    let root = startup_artifact_root()?;
    let boot_id = current_boot_id().ok()?;
    Some(root.join(format!("{boot_id}.lock")))
}

enum LatestStartupDoctorArtifact {
    Available {
        path: PathBuf,
        report: Value,
    },
    Pending {
        path: Option<PathBuf>,
        lock_path: Option<PathBuf>,
        reason: &'static str,
    },
    Missing {
        path: Option<PathBuf>,
        reason: &'static str,
    },
    Error {
        path: Option<PathBuf>,
        error: &'static str,
        detail: String,
    },
}

fn load_latest_startup_doctor_artifact() -> LatestStartupDoctorArtifact {
    let Some(path) = latest_startup_artifact_path() else {
        return LatestStartupDoctorArtifact::Missing {
            path: None,
            reason: "startup_doctor_runtime_root_unavailable",
        };
    };

    if !path.exists() {
        let lock_path = latest_startup_artifact_lock_path();
        if lock_path.as_ref().is_some_and(|path| path.exists()) {
            return LatestStartupDoctorArtifact::Pending {
                path: Some(path),
                lock_path,
                reason: "startup_doctor_artifact_in_progress",
            };
        }
        return LatestStartupDoctorArtifact::Missing {
            path: Some(path),
            reason: "startup_doctor_artifact_missing",
        };
    }

    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) => {
            return LatestStartupDoctorArtifact::Error {
                path: Some(path),
                error: "startup_doctor_artifact_read_failed",
                detail: error.to_string(),
            };
        }
    };

    match serde_json::from_str::<Value>(&content) {
        Ok(report) => LatestStartupDoctorArtifact::Available { path, report },
        Err(error) => LatestStartupDoctorArtifact::Error {
            path: Some(path),
            error: "invalid_startup_doctor_artifact",
            detail: error.to_string(),
        },
    }
}

fn path_json(path: Option<&PathBuf>) -> Value {
    path.map(|path| json!(path.display().to_string()))
        .unwrap_or(Value::Null)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct StartupCounts {
    pub failed: u64,
    pub warned: u64,
}

fn startup_counts(
    report: &Value,
    backlog_recovered: Option<bool>,
) -> (StartupCounts, StartupCounts) {
    let failed = report["summary"]["failed"].as_u64();
    let warned = report["summary"]["warned"].as_u64();
    let checks = report["checks"].as_array();
    let mut original = StartupCounts::default();
    let mut effective = StartupCounts::default();
    if let Some(checks) = checks
        && (backlog_recovered.is_some() || failed.is_none() || warned.is_none())
    {
        for check in checks {
            let (total, active) = match check["status"].as_str() {
                Some("fail") => (&mut original.failed, &mut effective.failed),
                Some("warn") => (&mut original.warned, &mut effective.warned),
                _ => continue,
            };
            *total += 1;
            if backlog_recovered != Some(true)
                || !check_only_reports_provider_deferred_hooks_backlog(check)
            {
                *active += 1;
            }
        }
    }
    original.failed = failed.unwrap_or(original.failed);
    original.warned = warned.unwrap_or(original.warned);
    if backlog_recovered.is_none() || checks.is_none() {
        effective = original;
    }
    (original, effective)
}

fn filtered_checks(report: &Value, status: &str) -> Value {
    report
        .get("checks")
        .and_then(Value::as_array)
        .map(|checks| {
            Value::Array(
                checks
                    .iter()
                    .filter(|check| check.get("status").and_then(Value::as_str) == Some(status))
                    .cloned()
                    .map(without_checker_evidence)
                    .collect(),
            )
        })
        .unwrap_or_else(|| Value::Array(Vec::new()))
}

fn without_checker_evidence(mut check: Value) -> Value {
    if let Some(evidence) = check.get_mut("evidence").and_then(Value::as_object_mut) {
        evidence.remove("checker_evidence");
    }
    check
}

pub(crate) fn is_provider_deferred_hooks_backlog_reason(raw: &str) -> bool {
    let parts: Vec<&str> = raw.split(':').collect();
    matches!(
        parts.as_slice(),
        ["provider", _, "deferred_hooks_backlog", count] if count.parse::<u64>().unwrap_or(0) > 0
    )
}

fn check_only_reports_provider_deferred_hooks_backlog(check: &Value) -> bool {
    let Some(reasons) = check
        .get("evidence")
        .and_then(|evidence| evidence.get("degraded_reasons"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    !reasons.is_empty()
        && reasons.iter().all(|reason| {
            reason
                .get("raw")
                .and_then(Value::as_str)
                .is_some_and(is_provider_deferred_hooks_backlog_reason)
        })
}

fn startup_doctor_status(failed_count: u64, warned_count: u64) -> &'static str {
    if failed_count > 0 {
        "failed"
    } else if warned_count > 0 {
        "warned"
    } else {
        "passed"
    }
}

fn startup_doctor_summary_json(
    path: &PathBuf,
    report: &Value,
    detailed: bool,
    backlog_recovered: Option<bool>,
) -> (Value, StartupCounts) {
    let (original, effective) = startup_counts(report, backlog_recovered);
    let skipped = report
        .get("skipped")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let doctor_status = if skipped {
        "skipped"
    } else {
        startup_doctor_status(original.failed, original.warned)
    };
    let mut summary = json!({
        "available": true,
        "doctor_status": doctor_status,
        "started_at": report.get("started_at").cloned().unwrap_or(Value::Null),
        "completed_at": report.get("completed_at").cloned().unwrap_or(Value::Null),
        "summary": report.get("summary").cloned().unwrap_or(Value::Null),
        "failed_count": original.failed,
        "warned_count": original.warned,
        "detail_endpoint": LATEST_STARTUP_DOCTOR_ENDPOINT,
        "skipped": skipped,
        "skipped_reason": report.get("skipped_reason").cloned().unwrap_or(Value::Null),
    });

    if detailed {
        summary["artifact_path"] = Value::String(path.display().to_string());
        summary["boot_id"] = report.get("boot_id").cloned().unwrap_or(Value::Null);
        summary["run_context"] = report.get("run_context").cloned().unwrap_or(Value::Null);
        summary["non_fatal"] = report.get("non_fatal").cloned().unwrap_or(Value::Null);
        summary["failed_checks"] = filtered_checks(report, "fail");
        summary["warned_checks"] = filtered_checks(report, "warn");
        summary["followup_context"] = json!(RunContext::RestartFollowup.as_str());
    }

    (summary, effective)
}

fn unavailable_startup_health_json(
    status: &'static str,
    path: Option<&PathBuf>,
    detailed: bool,
) -> Value {
    json!({
        "available": false,
        "doctor_status": status,
        "summary": Value::Null,
        "failed_count": 0,
        "warned_count": 0,
        "detail_endpoint": LATEST_STARTUP_DOCTOR_ENDPOINT,
        "artifact_path": if detailed { path_json(path) } else { Value::Null },
    })
}

fn unavailable_startup_response_json(ok: bool, path: Option<&PathBuf>) -> Value {
    json!({
        "ok": ok,
        "available": false,
        "artifact_path": path_json(path),
        "detail_source": "startup_doctor_artifact",
        "followup_context": RunContext::RestartFollowup.as_str(),
        "artifact": Value::Null,
    })
}

pub(crate) fn latest_startup_doctor_health_json(detailed: bool) -> Value {
    latest_startup_doctor_health(detailed, None).0
}

pub(crate) fn latest_startup_doctor_health(
    detailed: bool,
    backlog_recovered: Option<bool>,
) -> (Value, StartupCounts) {
    let summary = match load_latest_startup_doctor_artifact() {
        LatestStartupDoctorArtifact::Available { path, report } => {
            return startup_doctor_summary_json(&path, &report, detailed, backlog_recovered);
        }
        LatestStartupDoctorArtifact::Pending {
            path,
            lock_path,
            reason,
        } => {
            let mut summary = unavailable_startup_health_json("pending", path.as_ref(), detailed);
            summary["reason"] = json!(reason);
            if detailed {
                summary["lock_path"] = path_json(lock_path.as_ref());
                summary["followup_context"] = json!(RunContext::RestartFollowup.as_str());
            }
            summary
        }
        LatestStartupDoctorArtifact::Missing { path, reason } => {
            let mut summary = unavailable_startup_health_json("missing", path.as_ref(), detailed);
            summary["reason"] = json!(reason);
            summary
        }
        LatestStartupDoctorArtifact::Error {
            path,
            error,
            detail: _,
        } => {
            let mut summary = unavailable_startup_health_json("error", path.as_ref(), detailed);
            summary["error"] = json!(error);
            summary
        }
    };
    (summary, StartupCounts::default())
}

pub(crate) fn latest_startup_doctor_response_json() -> Value {
    match load_latest_startup_doctor_artifact() {
        LatestStartupDoctorArtifact::Available { path, report } => json!({
            "ok": true,
            "available": true,
            "artifact_path": path.display().to_string(),
            "detail_source": "startup_doctor_artifact",
            "followup_context": RunContext::RestartFollowup.as_str(),
            "summary": report.get("summary").cloned().unwrap_or(Value::Null),
            "artifact": report,
        }),
        LatestStartupDoctorArtifact::Pending {
            path,
            lock_path,
            reason,
        } => {
            let mut response = unavailable_startup_response_json(true, path.as_ref());
            response["lock_path"] = path_json(lock_path.as_ref());
            response["reason"] = json!(reason);
            response
        }
        LatestStartupDoctorArtifact::Missing { path, reason } => {
            let mut response = unavailable_startup_response_json(true, path.as_ref());
            response["reason"] = json!(reason);
            response
        }
        LatestStartupDoctorArtifact::Error {
            path,
            error,
            detail,
        } => {
            let mut response = unavailable_startup_response_json(false, path.as_ref());
            response["error"] = json!(error);
            response["detail"] = json!(detail);
            response
        }
    }
}

#[cfg(test)]
mod checker_tests;
