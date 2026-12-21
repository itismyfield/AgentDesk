use std::time::Duration;

pub mod db_retention;
pub mod hang_dump_cleanup {

    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use anyhow::Result;
    pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

    #[derive(Debug, Clone)]
    pub struct Config {
        pub logs_dir: PathBuf,
        pub max_age: Duration,
    }

    impl Config {
        pub fn default_runtime() -> Self {
            let logs_dir = crate::config::runtime_root()
                .map(|root| root.join("logs"))
                .unwrap_or_else(|| PathBuf::from("logs"));
            Self {
                logs_dir,
                max_age: DEFAULT_MAX_AGE,
            }
        }
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct CleanupReport {
        pub scanned_files: u64,
        pub deleted_files: u64,
        pub deleted_bytes: u64,
        pub errors: u64,
    }

    pub async fn run(config: Config) -> Result<()> {
        let report = run_inner(&config)?;
        tracing::info!(
            target: "maintenance",
            job = "storage.hang_dump_cleanup",
            logs_dir = %config.logs_dir.display(),
            scanned = report.scanned_files,
            deleted = report.deleted_files,
            deleted_bytes = report.deleted_bytes,
            errors = report.errors,
            "hang_dump_cleanup completed"
        );
        Ok(())
    }

    pub fn run_inner(config: &Config) -> Result<CleanupReport> {
        let mut report = CleanupReport::default();
        if !config.logs_dir.exists() {
            return Ok(report);
        }

        let cutoff = SystemTime::now()
            .checked_sub(config.max_age)
            .unwrap_or(SystemTime::UNIX_EPOCH);

        let Ok(entries) = std::fs::read_dir(&config.logs_dir) else {
            return Ok(report);
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !is_hang_dump(&path) {
                continue;
            }
            report.scanned_files = report.scanned_files.saturating_add(1);

            let Ok(metadata) = entry.metadata() else {
                report.errors = report.errors.saturating_add(1);
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                report.errors = report.errors.saturating_add(1);
                continue;
            };
            if modified >= cutoff {
                continue; // not old enough
            }

            let size = metadata.len();
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    report.deleted_files = report.deleted_files.saturating_add(1);
                    report.deleted_bytes = report.deleted_bytes.saturating_add(size);
                }
                Err(error) => {
                    tracing::warn!(
                        target: "maintenance",
                        path = %path.display(),
                        error = %error,
                        "hang_dump_cleanup: failed to delete file"
                    );
                    report.errors = report.errors.saturating_add(1);
                }
            }
        }

        Ok(report)
    }

    fn is_hang_dump(path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        name.starts_with("adk-hang-") && name.ends_with(".txt")
    }
}
pub mod memento_consolidation;
pub mod target_sweep {

    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use anyhow::Result;

    use crate::utils::format::safe_prefix;
    pub const DISK_THRESHOLD_BYTES: u64 = 50 * 1024 * 1024 * 1024;

    #[derive(Debug, Clone)]
    pub struct Config {
        pub workspace_root: PathBuf,
        pub sweep_time_days: u32,
        pub disk_threshold_bytes: u64,
        pub dry_run: bool,
    }

    impl Config {
        pub fn default_runtime() -> Self {
            let workspace_root = std::env::var_os("CARGO_MANIFEST_DIR")
                .map(PathBuf::from)
                .or_else(|| {
                    crate::config::runtime_root().map(|root| root.join("workspaces/agentdesk"))
                })
                .unwrap_or_else(|| PathBuf::from("."));
            Self {
                workspace_root,
                sweep_time_days: 30,
                disk_threshold_bytes: DISK_THRESHOLD_BYTES,
                dry_run: false,
            }
        }
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct SweepReport {
        pub target_exists: bool,
        pub disk_usage_bytes: u64,
        pub threshold_triggered: bool,
        pub cargo_sweep_available: bool,
        pub invoked_sweep: bool,
        pub removed_files: u64,
        pub removed_bytes: u64,
    }

    pub async fn run(config: Config) -> Result<()> {
        let report = collect_and_sweep(config).await?;
        tracing::info!(
            target: "maintenance",
            job = "storage.target_sweep",
            target_exists = report.target_exists,
            disk_usage_bytes = report.disk_usage_bytes,
            threshold_triggered = report.threshold_triggered,
            cargo_sweep_available = report.cargo_sweep_available,
            invoked_sweep = report.invoked_sweep,
            removed_files = report.removed_files,
            removed_bytes = report.removed_bytes,
            "target_sweep completed"
        );
        Ok(())
    }
    pub async fn collect_and_sweep(config: Config) -> Result<SweepReport> {
        let target_dir = config.workspace_root.join("target");
        let disk_threshold_bytes = config.disk_threshold_bytes;
        let dry_run = config.dry_run;
        let (target_exists, disk_usage_bytes, cargo_sweep_available) =
            tokio::task::spawn_blocking(move || {
                let target_exists = target_dir.exists();
                let disk_usage_bytes = target_exists
                    .then(|| measure_dir_size(&target_dir).unwrap_or(0))
                    .unwrap_or(0);
                (
                    target_exists,
                    disk_usage_bytes,
                    which::which("cargo-sweep").is_ok(),
                )
            })
            .await
            .map_err(|error| anyhow::anyhow!("target sweep filesystem task failed: {error}"))?;

        if !target_exists {
            return Ok(SweepReport {
                target_exists: false,
                ..SweepReport::default()
            });
        }

        let threshold_triggered = disk_usage_bytes >= disk_threshold_bytes;

        if dry_run || !cargo_sweep_available {
            return Ok(SweepReport {
                target_exists: true,
                disk_usage_bytes,
                threshold_triggered,
                cargo_sweep_available,
                invoked_sweep: false,
                removed_files: 0,
                removed_bytes: 0,
            });
        }

        tracing::info!(
            target: "maintenance",
            job = "storage.target_sweep",
            "cargo sweep child started"
        );
        let started = Instant::now();
        let output = tokio::process::Command::new("cargo")
            .arg("sweep")
            .arg("--time")
            .arg(config.sweep_time_days.to_string())
            .current_dir(&config.workspace_root)
            .output()
            .await;
        let elapsed_ms = started.elapsed().as_millis();
        match &output {
            Ok(output) => tracing::info!(
                target: "maintenance",
                job = "storage.target_sweep",
                elapsed_ms,
                exit_status = %output.status,
                "cargo sweep child exited"
            ),
            Err(error) => tracing::warn!(
                target: "maintenance",
                job = "storage.target_sweep",
                elapsed_ms,
                io_error_kind = ?error.kind(),
                "cargo sweep child I/O failed"
            ),
        }
        let output = output?;

        const OUTPUT_EXCERPT_BYTES: usize = 512;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "cargo sweep failed ({}): {}",
                output.status,
                safe_prefix(stderr.trim(), OUTPUT_EXCERPT_BYTES)
            );
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(error) = stdout.lines().find(|line| {
            line.starts_with("[ERROR] ") || line.starts_with("[WARN] Failed to remove:")
        }) {
            anyhow::bail!(
                "cargo sweep reported an error: {}",
                safe_prefix(error, OUTPUT_EXCERPT_BYTES)
            );
        }
        let (removed_files, removed_bytes) =
            parse_cargo_sweep_output(&stdout).ok_or_else(|| {
                anyhow::anyhow!(
                    "unrecognized cargo sweep output: {}",
                    safe_prefix(stdout.trim(), OUTPUT_EXCERPT_BYTES)
                )
            })?;

        Ok(SweepReport {
            target_exists: true,
            disk_usage_bytes,
            threshold_triggered,
            cargo_sweep_available: true,
            invoked_sweep: true,
            removed_files,
            removed_bytes,
        })
    }
    #[cfg(any(test, feature = "test-support"))]
    static MEASURE_THREAD_OBSERVER: std::sync::Mutex<
        Option<std::sync::mpsc::Sender<std::thread::ThreadId>>,
    > = std::sync::Mutex::new(None);

    fn measure_dir_size(dir: &Path) -> Result<u64> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = MEASURE_THREAD_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            let _ = observer.send(std::thread::current().id());
        }
        let mut total = 0u64;
        let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
        while let Some(path) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if metadata.is_dir() {
                    stack.push(entry.path());
                } else if metadata.is_file() {
                    total = total.saturating_add(metadata.len());
                }
            }
        }
        Ok(total)
    }

    fn parse_cargo_sweep_output(stdout: &str) -> Option<(u64, u64)> {
        let mut removed_files = 0u64;
        let mut removed_bytes = None;
        for line in stdout.lines() {
            let line = line.strip_prefix("[INFO] ").unwrap_or(line);
            if let Some(summary) = line.strip_prefix("Cleaned ") {
                let (amount, _) = summary.split_once(" from ")?;
                removed_bytes = Some(parse_cleaned_amount(amount)?);
            } else if let Some(rest) = line.strip_prefix("Total bytes cleaned:") {
                let amount = rest.split_whitespace().next()?.replace(['_', ','], "");
                removed_bytes = Some(amount.parse().ok()?);
            } else if line.to_ascii_lowercase().contains("removing") {
                removed_files = removed_files.saturating_add(1);
            }
        }
        Some((removed_files, removed_bytes?))
    }

    fn parse_cleaned_amount(amount: &str) -> Option<u64> {
        if amount == "nothing" {
            return Some(0);
        }
        let (value, unit) = amount.split_once(' ')?;
        let power = match unit {
            "B" => 0,
            "KiB" => 1,
            "MiB" => 2,
            "GiB" => 3,
            "TiB" => 4,
            _ => return None,
        };
        let bytes = value.parse::<f64>().ok()? * 1024_f64.powi(power);
        (0.0..u64::MAX as f64)
            .contains(&bytes)
            .then_some(bytes.round() as u64)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::mpsc;

        #[tokio::test(flavor = "current_thread")]
        async fn target_walk_runs_off_runtime_and_preserves_report() {
            let root = tempfile::tempdir().unwrap();
            let target = root.path().join("target");
            std::fs::create_dir_all(target.join("nested")).unwrap();
            std::fs::write(target.join("nested/artifact"), vec![0u8; 17]).unwrap();
            let runtime_thread = std::thread::current().id();
            let (sender, receiver) = mpsc::channel();
            *MEASURE_THREAD_OBSERVER
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(sender);

            let report = collect_and_sweep(Config {
                workspace_root: root.path().to_path_buf(),
                sweep_time_days: 30,
                disk_threshold_bytes: 10,
                dry_run: true,
            })
            .await
            .unwrap();
            let walk_thread = receiver.recv().unwrap();
            *MEASURE_THREAD_OBSERVER
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = None;

            assert_ne!(walk_thread, runtime_thread);
            assert!(report.target_exists);
            assert_eq!(report.disk_usage_bytes, 17);
            assert!(report.threshold_triggered);
            assert!(!report.invoked_sweep);
        }

        #[cfg(unix)]
        async fn with_fake_cargo_sweep(script: &str, check: impl FnOnce(Result<SweepReport>)) {
            use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
            use std::os::unix::fs::PermissionsExt;

            const FIXTURE_MARKER: &str = ".adk-test-target-sweep";
            let thread = std::thread::current();
            let name = thread.name().expect("named libtest worker");
            let workspace_root = std::env::current_dir().unwrap();
            if workspace_root.join(FIXTURE_MARKER).is_file() {
                check(
                    await_within(
                        collect_and_sweep(Config {
                            workspace_root,
                            sweep_time_days: 30,
                            disk_threshold_bytes: DISK_THRESHOLD_BYTES,
                            dry_run: false,
                        }),
                        WAIT_CAP,
                    )
                    .await,
                );
                return;
            }

            let root = tempfile::tempdir().unwrap();
            std::fs::File::create(root.path().join(FIXTURE_MARKER)).unwrap();
            std::fs::create_dir(root.path().join("target")).unwrap();
            for program in ["cargo", "cargo-sweep"] {
                let path = root.path().join(program);
                std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", name, "--nocapture"])
                .current_dir(root.path())
                .env("PATH", root.path())
                .kill_on_drop(true);
            let output = await_within(child.output(), WAIT_CAP).await.unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{name}: {stdout}\n{stderr}");
            assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn target_sweep_reports_nonzero_exit_and_stderr() {
            with_fake_cargo_sweep(
                "printf '[INFO] Cleaned nothing from target\\n'\n\
             printf 'sweep could not remove artifact\\n' >&2\n\
             exit 1",
                |result| {
                    let error = result.unwrap_err().to_string();
                    assert!(error.contains("exit status: 1"), "{error}");
                    assert!(error.contains("sweep could not remove artifact"), "{error}");
                },
            )
            .await;
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn i8454_target_sweep_observes_child_exit() {
            use tracing::instrument::WithSubscriber;

            let log = tempfile::NamedTempFile::new().unwrap();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(log.reopen().unwrap())
                .finish();
            with_fake_cargo_sweep(
                "printf 'sweep stdout fixture\\n'\nprintf 'sweep stderr fixture\\n' >&2\nexit 17",
                |result| {
                    let error = result.unwrap_err().to_string();
                    assert_eq!(
                        error,
                        "cargo sweep failed (exit status: 17): sweep stderr fixture"
                    );

                    let logs = std::fs::read_to_string(log.path()).unwrap();
                    let events: Vec<_> = logs
                        .lines()
                        .filter(|line| line.contains("cargo sweep child"))
                        .collect();
                    let [started, exited] = events.as_slice() else {
                        panic!("expected one cargo sweep child start and one exit, got {events:?}");
                    };
                    assert!(started.contains("cargo sweep child started"), "{started}");
                    assert!(exited.contains("cargo sweep child exited"), "{exited}");
                    assert!(exited.contains("exit_status=exit status: 17"), "{exited}");
                    assert!(
                        exited.split_whitespace().any(|field| {
                            field
                                .strip_prefix("elapsed_ms=")
                                .is_some_and(|ms| ms.parse::<u128>().is_ok())
                        }),
                        "{exited}"
                    );
                    assert!(
                        !logs.contains("sweep stdout fixture")
                            && !logs.contains("sweep stderr fixture"),
                        "{logs}"
                    );
                },
            )
            .with_subscriber(subscriber)
            .await;
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn target_sweep_rejects_remove_warning_with_success_exit() {
            with_fake_cargo_sweep(
            "printf '[WARN] Failed to remove: \"target/debug/deps/example\" Permission denied\\n'\n\
             printf '[INFO] Cleaned 1.50 GiB from \"target\"\\n'\n\
             exit 0",
            |result| {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("[WARN] Failed to remove:"), "{error}");
                assert!(error.contains("Permission denied"), "{error}");
            },
        )
        .await;
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn target_sweep_accepts_other_warning_with_success_exit() {
            with_fake_cargo_sweep(
            "printf '%s\\n' '[WARN] unrelated diagnostic' '[INFO] Cleaned 1.50 KiB from target'\n\
             exit 0",
            |result| {
                let report = result.unwrap();
                assert!(report.invoked_sweep);
                assert_eq!(report.removed_bytes, 1536);
            },
        )
        .await;
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn target_sweep_rejects_unrecognized_output() {
            with_fake_cargo_sweep("printf 'unexpected output\\n'", |result| {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("cargo sweep output"), "{error}");
            })
            .await;
        }
    }
}
pub mod tmp_pipeline_sweep {
    use crate::services::git::worktree_cleanup::{PreservedCounts, record_preserved};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use anyhow::Result;

    mod runtime_results {
        use crate::services::maintenance::runtime_retention;
        use std::{
            fs::{self, OpenOptions},
            io::{self, ErrorKind},
            path::Path,
            time::SystemTime,
        };

        pub(super) fn sweep(root: &Path, now: SystemTime) {
            let Some(cutoff) = runtime_retention::cutoff(now) else {
                return;
            };
            let runtime = root.join("runtime");
            if !fs::symlink_metadata(&runtime).is_ok_and(|meta| meta.is_dir()) {
                return;
            }
            let deploy = prune(&runtime.join("self_hosted_deploy"), cutoff, |name| {
                name.starts_with("deploy-release-")
                    && (name.ends_with(".sh") || name.ends_with(".log"))
            });
            let review = prune(
                &runtime.join("review_passed"),
                cutoff,
                crate::runtime_layout::is_valid_commit_sha,
            );
            let doctor = runtime.join("doctor");
            let startup = if fs::symlink_metadata(&doctor).is_ok_and(|meta| meta.is_dir())
                && let Ok(current) = crate::runtime_layout::boot_id::current_boot_id_at(root)
            {
                prune(&doctor.join("startup"), cutoff, |name| {
                    let Some((stem, suffix)) = name.split_once('.') else {
                        return false;
                    };
                    matches!(suffix, "json" | "lock" | "boot")
                        && stem != current
                        && is_boot_id(stem)
                })
            } else {
                0
            };
            let checkpoints = last_message_checkpoints(&runtime.join("last_message"));
            tracing::info!(
                deploy,
                review,
                startup,
                checkpoints,
                "runtime result retention completed"
            );
        }
        fn last_message_checkpoints(root: &Path) -> usize {
            let Ok(providers) = fs::read_dir(root) else {
                return 0;
            };
            providers
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| {
            crate::services::maintenance::checkpoint_retention::prune_stale_checkpoint_files(
                &entry.path(),
                runtime_retention::RETENTION,
            )
        })
        .sum()
        }

        fn is_boot_id(stem: &str) -> bool {
            stem.split_once('-').is_some_and(|(pid, timestamp)| {
                pid.parse::<u32>().is_ok() && timestamp.parse::<u64>().is_ok()
            })
        }

        fn prune(dir: &Path, cutoff: SystemTime, accepts: impl Fn(&str) -> bool) -> usize {
            let entries = fs::symlink_metadata(dir).and_then(|meta| {
                if meta.is_dir() {
                    fs::read_dir(dir).map(Some)
                } else {
                    Ok(None)
                }
            });
            let entries = match entries {
                Ok(Some(entries)) => entries,
                Ok(None) => return 0,
                Err(error) if error.kind() == ErrorKind::NotFound => return 0,
                Err(error) => {
                    tracing::warn!(dir = %dir.display(), %error, "runtime result retention listing failed");
                    return 0;
                }
            };
            let mut removed = 0;
            for entry in entries {
                let result = entry.and_then(|entry| {
                    if entry.file_name().to_str().is_some_and(&accepts) {
                        remove_expired(&entry.path(), cutoff)
                    } else {
                        Ok(false)
                    }
                });
                match result {
                    Ok(true) => removed += 1,
                    Ok(false) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => {
                        tracing::warn!(dir = %dir.display(), %error, "runtime result removal failed")
                    }
                }
            }
            removed
        }

        fn remove_expired(path: &Path, cutoff: SystemTime) -> io::Result<bool> {
            if !runtime_retention::regular_file_expired(path, cutoff) {
                return Ok(false);
            }
            let mut options = OpenOptions::new();
            options.read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(path)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => return Ok(false),
                Err(fs::TryLockError::Error(error)) => return Err(error),
            }
            let locked = same_file::Handle::from_file(file)?;
            let current = same_file::Handle::from_file(options.open(path)?)?;
            if locked != current || !runtime_retention::regular_file_expired(path, cutoff) {
                return Ok(false);
            }
            crate::runtime_layout::remove_file_if_present(path)
        }
    }

    use super::worktree_orphan_sweep::{
        collect_live_host_paths, has_live_host_owner, remove_orphan_worktree,
    };

    const APPROVED_NAME_PREFIXES: &[&str] = &["adk-", "agentdesk-"];
    const DEFAULT_MIN_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
    const MINIMUM_MIN_AGE: Duration = Duration::from_secs(60 * 60);
    const MAX_ACTIVITY_WALK_DEPTH: usize = 8;
    const MAX_ACTIVITY_WALK_ENTRIES: usize = 1_024;

    #[derive(Debug, Clone)]
    pub struct Config {
        pub tmp_root: PathBuf,
        pub name_prefixes: Vec<String>,
        pub min_age: Duration,
        pub dry_run: bool,
    }

    impl Config {
        pub fn default_runtime() -> Self {
            Self {
                tmp_root: std::env::temp_dir(),
                name_prefixes: APPROVED_NAME_PREFIXES
                    .iter()
                    .map(|prefix| (*prefix).to_string())
                    .collect(),
                min_age: DEFAULT_MIN_AGE,
                dry_run: false,
            }
        }
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct SweepReport {
        pub scanned: u64,
        pub keep_active: u64,
        pub keep_fresh: u64,
        pub keep_non_matching: u64,
        pub removed: u64,
        pub errors: u64,
        pub preserved: PreservedCounts,
    }
    pub(crate) fn is_sweep_candidate(basename: &str, prefixes: &[String]) -> bool {
        APPROVED_NAME_PREFIXES.iter().any(|approved| {
            prefixes.iter().any(|configured| configured == approved)
                && basename.starts_with(approved)
        })
    }
    pub(crate) fn is_stale(last_activity: SystemTime, now: SystemTime, min_age: Duration) -> bool {
        now.duration_since(last_activity)
            .map(|age| age > min_age)
            .unwrap_or(false)
    }
    pub(crate) fn tmp_root_within_allowed_base(
        canonical_root: &Path,
        canonical_base: &Path,
    ) -> bool {
        canonical_root.starts_with(canonical_base)
    }

    fn effective_min_age(configured_min_age: Duration) -> Duration {
        configured_min_age.max(MINIMUM_MIN_AGE)
    }
    pub(crate) fn should_remove(candidate: bool, stale: bool, has_live_owner: bool) -> bool {
        candidate && stale && !has_live_owner
    }

    pub async fn run(config: Config, pool: Option<&sqlx::PgPool>) -> Result<()> {
        let dry_run = config.dry_run;
        tokio::task::spawn_blocking(move || {
            if !dry_run && let Some(root) = crate::config::runtime_root() {
                runtime_results::sweep(&root, SystemTime::now());
            }
        })
        .await?;
        let report = run_inner(&config, pool).await?;
        tracing::info!(
            target: "maintenance",
            job = "storage.tmp_pipeline_sweep",
            tmp_root = %config.tmp_root.display(),
            scanned = report.scanned,
            keep_active = report.keep_active,
            keep_fresh = report.keep_fresh,
            keep_non_matching = report.keep_non_matching,
            removed = report.removed,
            errors = report.errors,
            preserved = ?report.preserved,
            dry_run = config.dry_run,
            "tmp_pipeline_sweep completed"
        );
        Ok(())
    }

    async fn run_inner(config: &Config, pool: Option<&sqlx::PgPool>) -> Result<SweepReport> {
        let mut report = SweepReport::default();

        let canonical_base = match std::fs::canonicalize(std::env::temp_dir()) {
            Ok(path) => path,
            Err(error) => {
                tracing::warn!(
                    target: "maintenance",
                    job = "storage.tmp_pipeline_sweep",
                    allowed_tmp_base = ?std::env::temp_dir(),
                    error = %error,
                    "failed to canonicalize approved tmp pipeline sweep base; skipping"
                );
                report.errors = report.errors.saturating_add(1);
                return Ok(report);
            }
        };
        let canonical_root = match std::fs::canonicalize(&config.tmp_root) {
            Ok(path) => path,
            Err(error) => {
                tracing::warn!(
                    target: "maintenance",
                    job = "storage.tmp_pipeline_sweep",
                    tmp_root = %config.tmp_root.display(),
                    error = %error,
                    "failed to canonicalize tmp pipeline sweep root; skipping"
                );
                report.errors = report.errors.saturating_add(1);
                return Ok(report);
            }
        };
        if !tmp_root_within_allowed_base(&canonical_root, &canonical_base) {
            tracing::warn!(
                target: "maintenance",
                job = "storage.tmp_pipeline_sweep",
                tmp_root = %config.tmp_root.display(),
                canonical_tmp_root = %canonical_root.display(),
                allowed_tmp_base = %canonical_base.display(),
                "tmp pipeline sweep root is outside the approved base; skipping"
            );
            return Ok(report);
        }

        let Some(live_host_paths) = collect_live_host_paths(pool).await? else {
            tracing::warn!(
                target: "maintenance",
                job = "storage.tmp_pipeline_sweep",
                tmp_root = %config.tmp_root.display(),
                "host inventory unavailable; skipping tmp pipeline sweep (fail-closed)"
            );
            return Ok(report);
        };

        let entries = match std::fs::read_dir(&canonical_root) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(
                    target: "maintenance",
                    job = "storage.tmp_pipeline_sweep",
                    tmp_root = %canonical_root.display(),
                    error = %error,
                    "failed to read tmp pipeline sweep root"
                );
                report.errors = report.errors.saturating_add(1);
                return Ok(report);
            }
        };

        let now = SystemTime::now();
        let min_age = effective_min_age(config.min_age);
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(
                        target: "maintenance",
                        job = "storage.tmp_pipeline_sweep",
                        error = %error,
                        "failed to inspect tmp pipeline sweep entry"
                    );
                    report.errors = report.errors.saturating_add(1);
                    continue;
                }
            };

            let basename = entry.file_name();
            let Some(basename) = basename.to_str() else {
                report.keep_non_matching = report.keep_non_matching.saturating_add(1);
                continue;
            };
            if !is_sweep_candidate(basename, &config.name_prefixes) {
                report.keep_non_matching = report.keep_non_matching.saturating_add(1);
                continue;
            }

            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    tracing::warn!(
                        target: "maintenance",
                        job = "storage.tmp_pipeline_sweep",
                        path = %entry.path().display(),
                        error = %error,
                        "failed to read tmp pipeline candidate type"
                    );
                    report.errors = report.errors.saturating_add(1);
                    continue;
                }
            };
            if !file_type.is_dir() {
                continue;
            }

            let dir = entry.path();
            report.scanned = report.scanned.saturating_add(1);

            let activity = match bounded_recursive_last_activity(&dir) {
                Ok(activity) => activity,
                Err(_) => {
                    record_preserved(&mut report.preserved, &dir, "activity_query_failed");
                    report.errors += 1;
                    continue;
                }
            };
            if activity.traversal_errors > 0 {
                record_preserved(&mut report.preserved, &dir, "activity_query_failed");
                report.errors += activity.traversal_errors;
                report.keep_fresh += 1;
                continue;
            }
            let stale = is_stale(activity.last_activity, now, min_age);
            if !stale {
                report.keep_fresh = report.keep_fresh.saturating_add(1);
                record_preserved(&mut report.preserved, &dir, "fresh");
                continue;
            }

            let has_owner = has_live_host_owner(&dir, &live_host_paths);
            if !should_remove(true, stale, has_owner) {
                report.keep_active = report.keep_active.saturating_add(1);
                record_preserved(&mut report.preserved, &dir, "host_owner");
                continue;
            }

            if config.dry_run {
                record_preserved(&mut report.preserved, &dir, "dry_run");
                continue;
            }

            match remove_orphan_worktree(&dir).await {
                Ok(Ok(())) => report.removed += 1,
                Ok(Err(reason)) => {
                    *report.preserved.entry(reason).or_default() += 1;
                    report.errors += u64::from(reason.ends_with("_remove_failed"));
                }
                Err(_) => {
                    record_preserved(&mut report.preserved, &dir, "worker_failed");
                    report.errors += 1;
                }
            }
        }

        Ok(report)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct ActivityWalk {
        last_activity: SystemTime,
        traversal_errors: u64,
    }
    fn is_real_directory(metadata: &std::fs::Metadata) -> bool {
        metadata.file_type().is_dir()
    }
    fn bounded_recursive_last_activity(dir: &Path) -> std::io::Result<ActivityWalk> {
        bounded_recursive_last_activity_with_limits(
            dir,
            MAX_ACTIVITY_WALK_DEPTH,
            MAX_ACTIVITY_WALK_ENTRIES,
        )
    }

    fn bounded_recursive_last_activity_with_limits(
        dir: &Path,
        max_depth: usize,
        max_entries: usize,
    ) -> std::io::Result<ActivityWalk> {
        bounded_recursive_last_activity_with_probe(dir, max_depth, max_entries, |_, _| true)
    }

    fn bounded_recursive_last_activity_with_probe(
        dir: &Path,
        max_depth: usize,
        max_entries: usize,
        may_remove: impl Fn(&Path, &std::fs::Metadata) -> bool,
    ) -> std::io::Result<ActivityWalk> {
        let mut latest = std::fs::symlink_metadata(dir)?.modified()?;
        let mut pending = vec![(dir.to_path_buf(), 0usize)];
        let mut visited_entries = 0usize;
        let mut traversal_errors = 0u64;

        while let Some((current_dir, depth)) = pending.pop() {
            let entries = match std::fs::read_dir(&current_dir) {
                Ok(entries) => entries,
                Err(_) => {
                    latest = SystemTime::now();
                    traversal_errors = traversal_errors.saturating_add(1);
                    continue;
                }
            };

            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        latest = SystemTime::now();
                        traversal_errors = traversal_errors.saturating_add(1);
                        continue;
                    }
                };
                visited_entries = visited_entries.saturating_add(1);
                if visited_entries > max_entries {
                    return Ok(ActivityWalk {
                        last_activity: SystemTime::now(),
                        traversal_errors,
                    });
                }

                let metadata = match std::fs::symlink_metadata(entry.path()) {
                    Ok(metadata) => metadata,
                    Err(_) => {
                        latest = SystemTime::now();
                        traversal_errors = traversal_errors.saturating_add(1);
                        continue;
                    }
                };
                if !may_remove(&entry.path(), &metadata) {
                    return Ok(ActivityWalk {
                        last_activity: SystemTime::now(),
                        traversal_errors,
                    });
                }
                let modified = match metadata.modified() {
                    Ok(modified) => modified,
                    Err(_) => {
                        latest = SystemTime::now();
                        traversal_errors = traversal_errors.saturating_add(1);
                        continue;
                    }
                };
                if modified > latest {
                    latest = modified;
                }
                if is_real_directory(&metadata) {
                    if depth >= max_depth {
                        return Ok(ActivityWalk {
                            last_activity: SystemTime::now(),
                            traversal_errors,
                        });
                    }
                    pending.push((entry.path(), depth + 1));
                }
            }
        }

        Ok(ActivityWalk {
            last_activity: latest,
            traversal_errors,
        })
    }

    #[cfg(test)]
    mod tests {
        use std::fs;
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        use std::path::Path;
        use std::time::{Duration, SystemTime};

        use filetime::{FileTime, set_file_mtime};

        use super::{
            APPROVED_NAME_PREFIXES, bounded_recursive_last_activity, is_stale, is_sweep_candidate,
            tmp_root_within_allowed_base,
        };

        #[tokio::test]
        async fn runtime_hygiene_daily_maintenance_prunes_old_result_files() {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("runtime");
            let guard = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("dcserver.pid"), "42").unwrap();
            let boot = crate::runtime_layout::boot_id::current_boot_id_at(temp.path()).unwrap();
            let old = SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
            let mut paths = Vec::new();
            for name in [
                "self_hosted_deploy/deploy-release-test.log",
                "self_hosted_deploy/deploy-release-test.sh",
                "review_passed/0123456",
                "doctor/startup/41-1.json",
                "doctor/startup/41-1.lock",
                "review_passed/abcdef0",
            ] {
                let path = root.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, "").unwrap();
                if !name.ends_with("abcdef0") {
                    set_mtime(&path, old);
                }
                paths.push(path);
            }
            let locked = root.join("doctor/startup/43-1.lock");
            let lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&locked)
                .unwrap();
            lock.lock().unwrap();
            set_mtime(&locked, old);
            let scans = ["31", "32", "33"].map(|channel| {
                let path = root.join(format!("last_message/claude/{channel}.sweep.json"));
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, "{}").unwrap();
                if channel != "32" {
                    set_mtime(&path, old);
                }
                path
            });
            let scan_lock = fs::File::create(scans[2].with_extension("json.lock")).unwrap();
            scan_lock.lock().unwrap();
            let current = root.join(format!("doctor/startup/{boot}.json"));
            fs::write(&current, "{}").unwrap();
            set_mtime(&current, old);

            let current_lock = current.with_extension("lock");
            let producer_lock = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&current_lock)
                .unwrap();
            set_mtime(&current_lock, old);

            super::run(
                super::Config {
                    tmp_root: temp.path().into(),
                    ..super::Config::default_runtime()
                },
                None,
            )
            .await
            .unwrap();

            assert_eq!((current.exists(), current_lock.exists()), (true, true));
            assert!(paths[5].exists() && locked.exists());
            assert!(paths[..5].iter().all(|path| !path.exists()));
            assert_eq!(scans.map(|path| path.exists()), [false, true, true]);
            drop((scan_lock, producer_lock, lock, guard));
        }

        fn prefixes() -> Vec<String> {
            APPROVED_NAME_PREFIXES
                .iter()
                .map(|prefix| (*prefix).to_string())
                .collect()
        }

        #[test]
        fn basename_whitelist_excludes_non_pipeline_tmp_content() {
            let prefixes = prefixes();

            for name in [
                "claude-501",
                "__pycache__",
                "4254-mut-state",
                "CookingHeart-pr191-review",
            ] {
                assert!(
                    !is_sweep_candidate(name, &prefixes),
                    "non-pipeline tmp entry {name:?} must never be a deletion candidate"
                );
            }
            assert!(is_sweep_candidate("adk-impl-4173", &prefixes));
            assert!(is_sweep_candidate("agentdesk-pr123", &prefixes));
        }

        #[test]
        fn canonical_tmp_root_must_stay_within_approved_base() {
            let base = Path::new("/private/tmp");

            assert!(tmp_root_within_allowed_base(base, base));
            assert!(tmp_root_within_allowed_base(
                Path::new("/private/tmp/adk-impl-4173"),
                base
            ));
            assert!(!tmp_root_within_allowed_base(Path::new("/var/tmp"), base));
            assert!(!tmp_root_within_allowed_base(Path::new("/"), base));
            assert!(!tmp_root_within_allowed_base(
                Path::new("/private/tmpfoo"),
                base
            ));
        }

        #[test]
        fn deep_recent_activity_keeps_an_old_candidate_fresh() {
            let temp = tempfile::tempdir().unwrap();
            let candidate = temp.path().join("adk-candidate");
            let nested = candidate.join("src/deep");
            fs::create_dir_all(&nested).unwrap();
            let active_file = nested.join("active.rs");
            fs::write(&active_file, "recent activity").unwrap();

            let now = SystemTime::now();
            let old = now.checked_sub(Duration::from_secs(2 * 60 * 60)).unwrap();
            let recent = now.checked_sub(Duration::from_secs(60)).unwrap();
            set_mtime(&candidate, old);
            set_mtime(candidate.join("src"), old);
            set_mtime(&nested, old);
            set_mtime(&active_file, recent);

            let activity = bounded_recursive_last_activity(&candidate).unwrap();

            assert!(
                !is_stale(activity.last_activity, now, Duration::from_secs(60 * 60)),
                "recent depth-two file activity must prevent stale removal even when directory mtimes are old"
            );
        }

        #[cfg(unix)]
        #[test]
        fn symlinked_subtrees_do_not_contribute_activity() {
            let temp = tempfile::tempdir().unwrap();
            let candidate = temp.path().join("adk-candidate");
            let target = temp.path().join("external-target");
            fs::create_dir_all(&candidate).unwrap();
            fs::create_dir_all(&target).unwrap();
            let recent_file = target.join("recent.rs");
            fs::write(&recent_file, "recent activity outside candidate").unwrap();
            symlink(&target, candidate.join("linked-target")).unwrap();

            let now = SystemTime::now();
            let old = now.checked_sub(Duration::from_secs(2 * 60 * 60)).unwrap();
            set_mtime(&candidate, old);
            set_mtime_nofollow(candidate.join("linked-target"), old);
            set_mtime(&recent_file, now);

            let activity = bounded_recursive_last_activity(&candidate).unwrap();

            assert!(
                is_stale(activity.last_activity, now, Duration::from_secs(60 * 60)),
                "recent activity below a symlink target must not make the candidate fresh"
            );
        }

        fn set_mtime(path: impl AsRef<Path>, modified: SystemTime) {
            set_file_mtime(path, FileTime::from_system_time(modified)).unwrap();
        }

        #[cfg(unix)]
        fn set_mtime_nofollow(path: impl AsRef<Path>, modified: SystemTime) {
            let modified = FileTime::from_system_time(modified);
            filetime::set_symlink_file_times(path, modified, modified).unwrap();
        }
    }
}
pub mod worktree_orphan_sweep;
pub const STORAGE_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
