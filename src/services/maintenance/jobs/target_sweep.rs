use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use crate::services::process::{configure_child_process_group, kill_pid_tree};
use tokio::io::AsyncReadExt;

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
            .or_else(|| crate::config::runtime_root().map(|root| root.join("workspaces/agentdesk")))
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
    let timeout = Duration::from_secs(if cfg!(test) { 1 } else { 300 });
    collect_and_sweep_within(config, timeout).await
}

async fn collect_and_sweep_within(config: Config, timeout: Duration) -> Result<SweepReport> {
    let deadline = tokio::time::Instant::now() + timeout;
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
    let mut command = tokio::process::Command::new("cargo");
    configure_child_process_group(command.as_std_mut());
    command
        .arg("sweep")
        .arg("--time")
        .arg(config.sweep_time_days.to_string())
        .current_dir(&config.workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output: std::io::Result<Output> = async {
        let mut child = command.spawn()?;
        let mut out = child.stdout.take().expect("piped cargo stdout");
        let mut err = child.stderr.take().expect("piped cargo stderr");
        let collect = async {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            tokio::try_join!(out.read_to_end(&mut stdout), err.read_to_end(&mut stderr))?;
            let status = child.wait().await?;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        };
        match tokio::time::timeout_at(deadline, collect).await {
            Ok(result) => result,
            Err(_) => {
                let mut child = tokio::task::spawn_blocking(move || {
                    if let Some(pid) = child.id() {
                        kill_pid_tree(pid);
                    }
                    child
                })
                .await?;
                child.kill().await?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("cargo sweep timed out after {timeout:?}"),
                ))
            }
        }
    }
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
    if let Some(error) = stdout
        .lines()
        .find(|line| line.starts_with("[ERROR] ") || line.starts_with("[WARN] Failed to remove:"))
    {
        anyhow::bail!(
            "cargo sweep reported an error: {}",
            safe_prefix(error, OUTPUT_EXCERPT_BYTES)
        );
    }
    let (removed_files, removed_bytes) = parse_cargo_sweep_output(&stdout).ok_or_else(|| {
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
        run_with_fake_cargo_sweep(script, async |config| {
            check(collect_and_sweep(config).await)
        })
        .await;
    }

    #[cfg(unix)]
    async fn run_with_fake_cargo_sweep(script: &str, run: impl AsyncFnOnce(Config)) {
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
        use std::os::unix::fs::PermissionsExt;

        const FIXTURE_MARKER: &str = ".adk-test-target-sweep";
        let thread = std::thread::current();
        let name = thread.name().expect("named libtest worker");
        let workspace_root = std::env::current_dir().unwrap();
        if workspace_root.join(FIXTURE_MARKER).is_file() {
            await_within(
                run(Config {
                    workspace_root,
                    sweep_time_days: 30,
                    disk_threshold_bytes: DISK_THRESHOLD_BYTES,
                    dry_run: false,
                }),
                WAIT_CAP,
            )
            .await;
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
    const HUNG_SWEEP: &str = "/bin/sleep 60 &\necho $$ $! > sweep.pids\nwait";

    #[cfg(unix)]
    async fn hung_sweep_pids() -> [u32; 2] {
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

        poll_within(
            async || {
                let pids = std::fs::read_to_string("sweep.pids").unwrap_or_default();
                let pids: Vec<u32> = pids
                    .split_whitespace()
                    .filter_map(|pid| pid.parse().ok())
                    .collect();
                <[u32; 2]>::try_from(pids).map_err(|pids| format!("sweep pids {pids:?}"))
            },
            WAIT_CAP,
            "fake sweep start",
        )
        .await
        .unwrap()
    }

    #[cfg(unix)]
    async fn assert_sweep_processes_end(pids: [u32; 2]) {
        use crate::services::process::process_is_alive;
        use adk_test_support::test_support::wait::poll_within;

        poll_within(
            async || match pids.map(process_is_alive) {
                [false, false] => Ok(()),
                alive => Err(format!("cargo and cargo-sweep alive: {alive:?}")),
            },
            Duration::from_secs(15),
            "sweep process cleanup",
        )
        .await
        .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn target_sweep_timeout_ends_cargo_and_its_child() {
        run_with_fake_cargo_sweep(HUNG_SWEEP, async |config| {
            let error = collect_and_sweep_within(config, Duration::from_secs(3))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("timed out"), "{error}");
            assert_sweep_processes_end(hung_sweep_pids().await).await;
        })
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_target_sweep_leaves_no_child_running() {
        run_with_fake_cargo_sweep(HUNG_SWEEP, async |config| {
            let pids = tokio::select! {
                result = collect_and_sweep_within(config, Duration::from_secs(3)) => {
                    panic!("sweep ended before cancellation: {result:?}")
                }
                pids = hung_sweep_pids() => pids,
            };
            assert_sweep_processes_end(pids).await;
        })
        .await;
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
