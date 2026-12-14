use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::runtime_layout::boot_id::current_boot_id_at;

pub(crate) const LATEST_STARTUP_DOCTOR_ENDPOINT: &str = "/api/doctor/startup/latest";

pub(crate) fn startup_artifact_root() -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join("runtime").join("doctor").join("startup"))
}

pub(crate) fn record_census_start(root: &std::path::Path) -> Result<(), String> {
    let id = current_boot_id_at(root)?;
    if id
        .split_once('-')
        .and_then(|(pid, _)| pid.parse::<u32>().ok())
        != Some(std::process::id())
    {
        return Err("startup inventory PID mismatch".into());
    }
    let doctor = root.join("runtime/doctor");
    let dir = doctor.join("startup");
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{id}.boot"));
    let start = json!({"schema_version":1,"kind":"boot_start","boot_id":id,
        "started_at":chrono::Utc::now().to_rfc3339()});
    let mut draft = tempfile::NamedTempFile::new_in(&dir).map_err(|error| error.to_string())?;
    draft
        .write_all(start.to_string().as_bytes())
        .and_then(|()| draft.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    draft
        .persist_noclobber(&path)
        .map_err(|error| error.error.to_string())?;
    for entry in [&path, &dir, &doctor] {
        crate::domain::file_sync::fsync_parent_dir(entry).map_err(|error| error.to_string())?;
    }
    Ok(())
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

pub(crate) fn latest_startup_artifact_lock_path() -> Option<PathBuf> {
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

fn count_checks_with_status(report: &Value, status: &str) -> u64 {
    report
        .get("checks")
        .and_then(Value::as_array)
        .map(|checks| {
            checks
                .iter()
                .filter(|check| check.get("status").and_then(Value::as_str) == Some(status))
                .count() as u64
        })
        .unwrap_or(0)
}

fn summary_count(report: &Value, key: &str, fallback_status: &str) -> u64 {
    report
        .get("summary")
        .and_then(|summary| summary.get(key))
        .and_then(Value::as_u64)
        .unwrap_or_else(|| count_checks_with_status(report, fallback_status))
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
    if check.get("id").and_then(Value::as_str) == Some("herdr_user_default")
        && let Some(evidence) = check.get_mut("evidence").and_then(Value::as_object_mut)
    {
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

fn effective_count_checks_with_status(
    report: &Value,
    status: &str,
    suppress_recovered_provider_deferred_hooks_backlog: bool,
) -> Option<u64> {
    let checks = report.get("checks").and_then(Value::as_array)?;
    Some(
        checks
            .iter()
            .filter(|check| check.get("status").and_then(Value::as_str) == Some(status))
            .filter(|check| {
                !suppress_recovered_provider_deferred_hooks_backlog
                    || !check_only_reports_provider_deferred_hooks_backlog(check)
            })
            .count() as u64,
    )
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

fn followup_context() -> &'static str {
    super::contract::RunContext::RestartFollowup.as_str()
}

fn startup_doctor_summary_json(path: &PathBuf, report: &Value, detailed: bool) -> Value {
    let failed_count = summary_count(report, "failed", "fail");
    let warned_count = summary_count(report, "warned", "warn");
    let skipped = report
        .get("skipped")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let doctor_status = if skipped {
        "skipped"
    } else {
        startup_doctor_status(failed_count, warned_count)
    };
    // Use "doctor_status" (not "status") to avoid conflicting with the top-level
    // "status" field in /api/health when the no-jq regex fallback takes the first match.
    let mut summary = json!({
        "available": true,
        "doctor_status": doctor_status,
        "started_at": report.get("started_at").cloned().unwrap_or(Value::Null),
        "completed_at": report.get("completed_at").cloned().unwrap_or(Value::Null),
        "summary": report.get("summary").cloned().unwrap_or(Value::Null),
        "failed_count": failed_count,
        "warned_count": warned_count,
        "detail_endpoint": LATEST_STARTUP_DOCTOR_ENDPOINT,
        "skipped": skipped,
        "skipped_reason": report.get("skipped_reason").cloned().unwrap_or(Value::Null),
    });

    if detailed {
        // artifact_path and boot_id are internal metadata; expose only on protected paths.
        summary["artifact_path"] = Value::String(path.display().to_string());
        summary["boot_id"] = report.get("boot_id").cloned().unwrap_or(Value::Null);
        summary["run_context"] = report.get("run_context").cloned().unwrap_or(Value::Null);
        summary["non_fatal"] = report.get("non_fatal").cloned().unwrap_or(Value::Null);
        summary["failed_checks"] = filtered_checks(report, "fail");
        summary["warned_checks"] = filtered_checks(report, "warn");
        summary["followup_context"] = json!(followup_context());
    }

    summary
}

/// Counts startup doctor checks that should still worsen live `/api/health`.
/// A provider deferred-hook backlog found during startup is transient if the
/// current live provider snapshot has already drained it; keep the artifact
/// visible, but do not let that recovered boot-time check latch top-level
/// health forever.
pub(crate) fn latest_startup_doctor_effective_counts(
    suppress_recovered_provider_deferred_hooks_backlog: bool,
) -> (u64, u64) {
    match load_latest_startup_doctor_artifact() {
        LatestStartupDoctorArtifact::Available { report, .. } => {
            let failed = effective_count_checks_with_status(
                &report,
                "fail",
                suppress_recovered_provider_deferred_hooks_backlog,
            )
            .unwrap_or_else(|| summary_count(&report, "failed", "fail"));
            let warned = effective_count_checks_with_status(
                &report,
                "warn",
                suppress_recovered_provider_deferred_hooks_backlog,
            )
            .unwrap_or_else(|| summary_count(&report, "warned", "warn"));
            (failed, warned)
        }
        LatestStartupDoctorArtifact::Pending { .. }
        | LatestStartupDoctorArtifact::Missing { .. }
        | LatestStartupDoctorArtifact::Error { .. } => (0, 0),
    }
}

pub(crate) fn latest_startup_doctor_health_json(detailed: bool) -> Value {
    match load_latest_startup_doctor_artifact() {
        LatestStartupDoctorArtifact::Available { path, report } => {
            startup_doctor_summary_json(&path, &report, detailed)
        }
        LatestStartupDoctorArtifact::Pending {
            path,
            lock_path,
            reason,
        } => {
            let mut summary = json!({
                "available": false,
                "doctor_status": "pending",
                "summary": Value::Null,
                "failed_count": 0,
                "warned_count": 0,
                "detail_endpoint": LATEST_STARTUP_DOCTOR_ENDPOINT,
                "reason": reason,
                "artifact_path": if detailed { path_json(path.as_ref()) } else { Value::Null },
            });
            if detailed {
                summary["lock_path"] = path_json(lock_path.as_ref());
                summary["followup_context"] = json!(followup_context());
            }
            summary
        }
        LatestStartupDoctorArtifact::Missing { path, reason } => json!({
            "available": false,
            "doctor_status": "missing",
            "summary": Value::Null,
            "failed_count": 0,
            "warned_count": 0,
            "detail_endpoint": LATEST_STARTUP_DOCTOR_ENDPOINT,
            "reason": reason,
            // artifact_path only on detailed paths to avoid leaking internal filesystem layout
            "artifact_path": if detailed { path_json(path.as_ref()) } else { Value::Null },
        }),
        LatestStartupDoctorArtifact::Error {
            path,
            error,
            detail: _,
        } => json!({
            "available": false,
            "doctor_status": "error",
            "summary": Value::Null,
            "failed_count": 0,
            "warned_count": 0,
            "detail_endpoint": LATEST_STARTUP_DOCTOR_ENDPOINT,
            "error": error,
            "artifact_path": if detailed { path_json(path.as_ref()) } else { Value::Null },
        }),
    }
}

/// The protected doctor response alone carries the retained checker streams.
pub(crate) fn doctor_json(config: &crate::config::Config) -> Value {
    let mut response = latest_startup_doctor_response_json();
    let evidence = crate::services::session_host::policy::diagnostics::doctor_evidence(config);
    if evidence.as_object().is_some_and(|value| !value.is_empty()) {
        response["herdr_checker"] = evidence;
    }
    response
}

pub(crate) fn latest_startup_doctor_response_json() -> Value {
    match load_latest_startup_doctor_artifact() {
        LatestStartupDoctorArtifact::Available { path, report } => json!({
            "ok": true,
            "available": true,
            "artifact_path": path.display().to_string(),
            "detail_source": "startup_doctor_artifact",
            "followup_context": followup_context(),
            "summary": report.get("summary").cloned().unwrap_or(Value::Null),
            "artifact": report,
        }),
        LatestStartupDoctorArtifact::Pending {
            path,
            lock_path,
            reason,
        } => json!({
            "ok": true,
            "available": false,
            "artifact_path": path_json(path.as_ref()),
            "lock_path": path_json(lock_path.as_ref()),
            "detail_source": "startup_doctor_artifact",
            "followup_context": followup_context(),
            "reason": reason,
            "artifact": Value::Null,
        }),
        LatestStartupDoctorArtifact::Missing { path, reason } => json!({
            "ok": true,
            "available": false,
            "artifact_path": path_json(path.as_ref()),
            "detail_source": "startup_doctor_artifact",
            "followup_context": followup_context(),
            "reason": reason,
            "artifact": Value::Null,
        }),
        LatestStartupDoctorArtifact::Error {
            path,
            error,
            detail,
        } => json!({
            "ok": false,
            "available": false,
            "artifact_path": path_json(path.as_ref()),
            "detail_source": "startup_doctor_artifact",
            "followup_context": followup_context(),
            "error": error,
            "detail": detail,
            "artifact": Value::Null,
        }),
    }
}

/// The one skip reason a later provider registration can falsify: the reconcile
/// barrier released before any provider runtime had registered (#5449).
pub(crate) const NO_PROVIDER_RUNTIMES_SKIP_REASON: &str = "no_provider_runtimes_registered";

pub(crate) fn run_startup_diagnostic_once() -> Result<Option<PathBuf>, String> {
    write_startup_doctor_artifact(None, false)
}

/// Record an intentional startup doctor skip as the artifact for the current
/// boot. The artifact path is keyed by pid+pidfile mtime and every writer here is
/// idempotent, so this is terminal against all of them — the one exception is
/// `rerun_startup_diagnostic_after_late_registration`, which replaces a
/// `NO_PROVIDER_RUNTIMES_SKIP_REASON` skip whose premise a later provider
/// registration falsified (#5449).
pub(crate) fn record_startup_diagnostic_skipped(reason: &str) -> Result<Option<PathBuf>, String> {
    write_startup_doctor_artifact(Some(reason), false)
}

/// Run the real diagnostic for a boot whose artifact is the
/// `no_provider_runtimes_registered` skip, replacing that skip in place (#5449).
///
/// The skip is recorded the moment the barrier observes an empty registry, so
/// readers keyed on `skipped_reason` (the deploy-readiness rescue of #4348) still
/// see it immediately. A provider runtime that registers after that decision
/// falsifies the skip, so the doctor reruns and replaces it. ONLY that exact skip
/// is replaced: a completed report, or a skip recorded for any other reason, is
/// left alone — the artifact stays terminal for every other writer.
pub(crate) fn rerun_startup_diagnostic_after_late_registration() -> Result<Option<PathBuf>, String>
{
    write_startup_doctor_artifact(None, true)
}

fn artifact_is_no_provider_skip(path: &std::path::Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|value| {
            value
                .get("skipped_reason")
                .and_then(Value::as_str)
                .map(|reason| reason == NO_PROVIDER_RUNTIMES_SKIP_REASON)
        })
        .unwrap_or(false)
}

fn write_startup_doctor_artifact(
    skipped_reason: Option<&str>,
    replace_no_provider_skip: bool,
) -> Result<Option<PathBuf>, String> {
    let artifact_root = startup_artifact_root()
        .ok_or_else(|| "AGENTDESK runtime root is not resolvable".to_string())?;
    fs::create_dir_all(&artifact_root).map_err(|error| {
        format!(
            "create startup doctor dir {}: {error}",
            artifact_root.display()
        )
    })?;
    let boot_id = current_boot_id()?;
    let artifact_path = artifact_root.join(format!("{boot_id}.json"));
    let replacing_skip = artifact_path.exists()
        && replace_no_provider_skip
        && artifact_is_no_provider_skip(&artifact_path);
    if artifact_path.exists() && !replacing_skip {
        return Ok(None);
    }

    let in_progress_path = artifact_root.join(format!("{boot_id}.lock"));
    let mut lock = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&in_progress_path)
    {
        Ok(lock) => lock,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(error) => {
            return Err(format!(
                "preclaim startup doctor lock {}: {error}",
                in_progress_path.display()
            ));
        }
    };
    // Remove lock on all exit paths (early error returns, panics).
    struct LockGuard(std::path::PathBuf);
    impl Drop for LockGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _lock_guard = LockGuard(in_progress_path.clone());

    let started_at = chrono::Local::now().to_rfc3339();
    let _ = writeln!(lock, "started_at={started_at}");
    let payload = if let Some(reason) = skipped_reason {
        let completed_at = chrono::Local::now().to_rfc3339();
        json!({
            "schema_version": 1,
            "version": "doctor/v1",
            "ok": true,
            "boot_id": boot_id,
            "started_at": started_at,
            "completed_at": completed_at,
            "run_context": "startup_once",
            "artifact_path": artifact_path.display().to_string(),
            "profile": Value::Null,
            "fix_requested": false,
            "fix_applied": false,
            "auto_fixes": [],
            "fixes": [],
            "summary": {"passed": 1, "warned": 0, "failed": 0, "total": 1},
            "checks": [{
                "id": "startup_doctor_skipped",
                "group": "server",
                "name": "Startup doctor skipped",
                "status": "pass",
                "severity": "info",
                "subsystem": "startup",
                "ok": true,
                "detail": format!("startup doctor skipped: {reason}"),
                "guidance": Value::Null,
                "path": Value::Null,
                "expected": Value::Null,
                "actual": Value::Null,
                "next_steps": [],
                "evidence": {"reason": reason},
                "fix_safety": "read_only",
                "security_exposure": "none"
            }],
            "skipped": true,
            "skipped_reason": reason,
            "non_fatal": true
        })
    } else {
        let options = super::DoctorOptions {
            fix: true,
            json: true,
            allow_restart: false,
            repair_sqlite_cache: false,
            allow_remote: false,
            profile: None,
            run_context: super::contract::RunContext::StartupOnce,
            artifact_path: Some(artifact_path.clone()),
        };

        let result = super::run_doctor_report(options);
        let completed_at = chrono::Local::now().to_rfc3339();
        match result {
            Ok(report) => serde_json::to_value(report)
                .map(|mut value| {
                    value["schema_version"] = json!(1);
                    value["boot_id"] = json!(boot_id);
                    value["started_at"] = json!(started_at);
                    value["completed_at"] = json!(completed_at);
                    value["non_fatal"] = json!(true);
                    value
                })
                .map_err(|error| format!("serialize startup doctor report: {error}"))?,
            Err(error) => json!({
                "schema_version": 1,
                "boot_id": boot_id,
                "started_at": started_at,
                "completed_at": completed_at,
                "run_context": "startup_once",
                "version": "doctor/v1",
                "ok": false,
                "artifact_path": artifact_path.display().to_string(),
                "profile": Value::Null,
                "fix_requested": true,
                "fix_applied": false,
                "auto_fixes": [],
                "fixes": [],
                "summary": {"passed": 0, "warned": 0, "failed": 1, "total": 1},
                "checks": [],
                "error": error,
                "non_fatal": true
            }),
        }
    };

    let tmp_path = artifact_root.join(format!(
        ".{boot_id}.{}.tmp",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    let json = serde_json::to_string_pretty(&payload)
        .map_err(|error| format!("serialize startup doctor artifact: {error}"))?;
    fs::write(&tmp_path, json)
        .map_err(|error| format!("write startup doctor tmp {}: {error}", tmp_path.display()))?;
    if replacing_skip {
        // `fs::rename` onto an existing path is not portable, so the skip is
        // unlinked first. The gap is covered by the lock this write still holds:
        // `load_latest_startup_doctor_artifact` reports
        // `startup_doctor_artifact_in_progress` rather than a missing artifact.
        let _ = fs::remove_file(&artifact_path);
    }
    fs::rename(&tmp_path, &artifact_path).map_err(|error| {
        format!(
            "commit startup doctor artifact {} -> {}: {error}",
            tmp_path.display(),
            artifact_path.display()
        )
    })?;
    Ok(Some(artifact_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

    fn env_lock() -> MutexGuard<'static, ()> {
        crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set_path(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(key);
            unsafe { std::env::set_var(key, value) };
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    #[test]
    fn census_start_is_independent_of_a_completed_diagnostic() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("runtime");
        fs::create_dir(&runtime).unwrap();
        fs::write(runtime.join("dcserver.pid"), std::process::id().to_string()).unwrap();
        record_census_start(root.path()).unwrap();
        let boot_id = current_boot_id_at(root.path()).unwrap();
        let dir = runtime.join("doctor/startup");
        let stamp = dir.join(format!("{boot_id}.boot"));
        let bytes = fs::read(&stamp).unwrap();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["boot_id"], boot_id);
        assert_eq!(data["kind"], "boot_start");
        assert!(chrono::DateTime::parse_from_rfc3339(data["started_at"].as_str().unwrap()).is_ok());
        assert!(!dir.join(format!("{boot_id}.json")).exists());
        assert!(record_census_start(root.path()).is_err());
        assert_eq!(fs::read(stamp).unwrap(), bytes);
    }

    #[test]
    fn skipped_startup_doctor_writes_current_boot_artifact() {
        let _env_lock = env_lock();
        let runtime_root = tempfile::tempdir().unwrap();
        let _root_guard = EnvVarGuard::set_path(AGENTDESK_ROOT_DIR_ENV, runtime_root.path());
        let runtime_dir = runtime_root.path().join("runtime");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::write(runtime_dir.join("dcserver.pid"), "12345\n").unwrap();

        let artifact_path = record_startup_diagnostic_skipped("no_provider_runtimes_registered")
            .unwrap()
            .expect("first skip should write artifact");
        let content = std::fs::read_to_string(&artifact_path).unwrap();
        let json: Value = serde_json::from_str(&content).unwrap();

        assert_eq!(artifact_path, latest_startup_artifact_path().unwrap());
        assert_eq!(json["skipped"], true);
        assert_eq!(json["skipped_reason"], "no_provider_runtimes_registered");
        assert_eq!(json["summary"]["failed"], 0);
        assert_eq!(json["summary"]["passed"], 1);
        assert_eq!(json["ok"], true);
        assert_eq!(json["version"], "doctor/v1");
        assert_eq!(
            latest_startup_doctor_health_json(true)["doctor_status"],
            "skipped"
        );
        assert_eq!(latest_startup_doctor_health_json(true)["skipped"], true);
        assert!(
            record_startup_diagnostic_skipped("no_provider_runtimes_registered")
                .unwrap()
                .is_none(),
            "second skip for the same boot is idempotent"
        );
    }

    /// #5449: the late-registration rerun is the ONLY writer allowed to replace an
    /// existing artifact, and only when that artifact is the no-provider skip a
    /// late registration falsifies. Any other artifact — a completed report, or a
    /// skip recorded for a different reason — stays terminal for the boot.
    #[test]
    fn only_the_no_provider_skip_is_replaceable() {
        let _env_lock = env_lock();
        let runtime_root = tempfile::tempdir().unwrap();
        let _root_guard = EnvVarGuard::set_path(AGENTDESK_ROOT_DIR_ENV, runtime_root.path());
        let runtime_dir = runtime_root.path().join("runtime");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::write(runtime_dir.join("dcserver.pid"), "12345\n").unwrap();

        let artifact_path = record_startup_diagnostic_skipped(NO_PROVIDER_RUNTIMES_SKIP_REASON)
            .unwrap()
            .expect("skip should write artifact");
        assert!(artifact_is_no_provider_skip(&artifact_path));

        // A skip recorded for any other reason is not replaceable.
        std::fs::write(
            &artifact_path,
            serde_json::to_string(&json!({"skipped": true, "skipped_reason": "other_reason"}))
                .unwrap(),
        )
        .unwrap();
        assert!(!artifact_is_no_provider_skip(&artifact_path));

        // Neither is a completed report, which carries no `skipped_reason`.
        std::fs::write(
            &artifact_path,
            serde_json::to_string(&json!({"ok": true, "summary": {"failed": 0}})).unwrap(),
        )
        .unwrap();
        assert!(!artifact_is_no_provider_skip(&artifact_path));
        assert!(
            rerun_startup_diagnostic_after_late_registration()
                .unwrap()
                .is_none(),
            "a completed report must not be replaced by the late-registration rerun"
        );
        let preserved: Value =
            serde_json::from_str(&std::fs::read_to_string(&artifact_path).unwrap()).unwrap();
        assert_eq!(preserved["summary"]["failed"], 0);
    }
}

#[cfg(test)]
#[path = "startup/herdr_checker_tests.rs"]
mod herdr_checker_tests;
