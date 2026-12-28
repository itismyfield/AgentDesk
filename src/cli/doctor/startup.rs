use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::services::discord::startup_doctor::{
    RunContext, StartupDoctorEffects, current_boot_id, startup_artifact_root,
};

const STARTUP_DOCTOR_HTTP_BIND_TIMEOUT: Duration = Duration::from_secs(30);
const STARTUP_DOCTOR_HTTP_BIND_POLL_INTERVAL: Duration = Duration::from_millis(200);
const STARTUP_DOCTOR_HTTP_BIND_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

async fn wait_for_local_http_bind(api_port: u16) {
    let start = tokio::time::Instant::now();
    let addr = format!("127.0.0.1:{api_port}");
    loop {
        if let Ok(Ok(_stream)) = tokio::time::timeout(
            STARTUP_DOCTOR_HTTP_BIND_PROBE_TIMEOUT,
            tokio::net::TcpStream::connect(&addr),
        )
        .await
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            let elapsed_ms = start.elapsed().as_millis();
            tracing::info!("  [{ts}] ✓ startup_doctor http bind ready ({addr}, {elapsed_ms}ms)");
            return;
        }
        if start.elapsed() >= STARTUP_DOCTOR_HTTP_BIND_TIMEOUT {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ startup_doctor http bind not observed within {:?} ({addr}) — running anyway",
                STARTUP_DOCTOR_HTTP_BIND_TIMEOUT
            );
            return;
        }
        tokio::time::sleep(STARTUP_DOCTOR_HTTP_BIND_POLL_INTERVAL).await;
    }
}

#[async_trait::async_trait]
impl StartupDoctorEffects for crate::cli::dcserver::ProcessStartupDoctorEffects {
    async fn record_skip(&self) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        let startup_doctor = tokio::task::spawn_blocking(|| {
            record_startup_diagnostic_skipped(NO_PROVIDER_RUNTIMES_SKIP_REASON)
        })
        .await;
        report_diagnostic(
            startup_doctor,
            &ts,
            "⏭ startup_doctor skipped — no provider runtimes registered; wrote",
            "⏭ startup_doctor skipped — no provider runtimes registered; already recorded for this boot",
            "startup_doctor skipped but artifact write failed",
            "startup_doctor skipped but artifact task failed",
        );
    }

    async fn run_now(&self) {
        wait_for_local_http_bind(self.api_port).await;

        let startup_doctor = tokio::task::spawn_blocking(run_startup_diagnostic_once).await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        report_diagnostic(
            startup_doctor,
            &ts,
            "✓ startup_doctor wrote",
            "✓ startup_doctor already recorded for this boot",
            "startup_doctor_failed",
            "startup_doctor_failed",
        );
    }

    async fn upgrade_skip(&self) {
        wait_for_local_http_bind(self.api_port).await;

        let startup_doctor =
            tokio::task::spawn_blocking(rerun_startup_diagnostic_after_late_registration).await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        report_diagnostic(
            startup_doctor,
            &ts,
            "✓ startup_doctor replaced the no-provider skip with",
            "✓ startup_doctor left this boot's artifact alone — it is no longer the no-provider skip",
            "startup_doctor_failed",
            "startup_doctor_failed",
        );
    }
}

fn report_diagnostic<E: std::fmt::Display>(
    result: Result<Result<Option<std::path::PathBuf>, E>, tokio::task::JoinError>,
    ts: &impl std::fmt::Display,
    wrote: &str,
    unchanged: &str,
    write_failed: &str,
    task_failed: &str,
) {
    match result {
        Ok(Ok(Some(path))) => tracing::info!("  [{ts}] {wrote} {}", path.display()),
        Ok(Ok(None)) => tracing::info!("  [{ts}] {unchanged}"),
        Ok(Err(error)) => tracing::warn!("  [{ts}] ⚠ {write_failed}: {error}"),
        Err(error) => tracing::warn!("  [{ts}] ⚠ {task_failed}: {error}"),
    }
}

const NO_PROVIDER_RUNTIMES_SKIP_REASON: &str = "no_provider_runtimes_registered";

fn run_startup_diagnostic_once() -> Result<Option<PathBuf>, String> {
    write_startup_doctor_artifact(None, false)
}

fn record_startup_diagnostic_skipped(reason: &str) -> Result<Option<PathBuf>, String> {
    write_startup_doctor_artifact(Some(reason), false)
}

fn rerun_startup_diagnostic_after_late_registration() -> Result<Option<PathBuf>, String> {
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
            allow_remote: false,
            profile: None,
            run_context: RunContext::StartupOnce,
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
    use crate::services::discord::startup_doctor::{
        latest_startup_artifact_path, latest_startup_doctor_health_json,
    };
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

        std::fs::write(
            &artifact_path,
            serde_json::to_string(&json!({"skipped": true, "skipped_reason": "other_reason"}))
                .unwrap(),
        )
        .unwrap();
        assert!(!artifact_is_no_provider_skip(&artifact_path));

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
