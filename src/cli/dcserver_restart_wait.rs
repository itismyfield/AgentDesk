use crate::services::chat::restart_report::RestartReportContext;
use crate::services::process::{ProcessGroupProbe, process_presence};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use super::dcserver_restart_marker::{
    QuickRestartMarker, RestartMarkerCreateError, create_quick_restart_marker_for_attempt,
};
use crate::services::chat::restart_terminal_proof::{RestartTerminalProof, terminal_proof};

const DEFERRED_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitTermination {
    AlreadyOwned,
    CreateFailed,
    Persisted,
    Cancelled,
    ProcessGoneWithoutProof,
    TimeoutWithoutProof,
}

impl WaitTermination {
    pub(super) fn into_result(self) -> Result<(), String> {
        let error = match self {
            Self::Persisted => return Ok(()),
            Self::AlreadyOwned => "restart is already owned by another request",
            Self::CreateFailed => "failed to create restart marker",
            Self::Cancelled => "dcserver cancelled this restart",
            Self::ProcessGoneWithoutProof => "dcserver exited without proof for this restart",
            Self::TimeoutWithoutProof => "restart timed out without terminal proof",
        };
        Err(error.to_owned())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuickRestartOutcome {
    Handled(WaitTermination),
    NoRuntimeRoot,
}

impl QuickRestartOutcome {
    #[cfg(test)]
    pub(crate) fn is_persisted(self) -> bool {
        matches!(self, Self::Handled(WaitTermination::Persisted))
    }
}

trait QuickRestartEffects {
    fn monotonic(&self) -> Duration;
    fn sleep(&self, duration: Duration);
    fn process_presence(&self, pid: u32) -> ProcessGroupProbe;
    fn stdout(&self, line: String);
    fn stderr(&self, line: String);
    fn terminal_proof(&self, root: &Path, nonce: &str) -> RestartTerminalProof;
}

struct ProductionEffects(Instant);

impl QuickRestartEffects for ProductionEffects {
    fn monotonic(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn process_presence(&self, pid: u32) -> ProcessGroupProbe {
        process_presence(pid)
    }

    fn stdout(&self, line: String) {
        println!("{line}");
    }

    fn stderr(&self, line: String) {
        eprintln!("{line}");
    }

    fn terminal_proof(&self, root: &Path, nonce: &str) -> RestartTerminalProof {
        terminal_proof(root, nonce)
    }
}

fn process_is_gone(root: &Path, effects: &impl QuickRestartEffects) -> bool {
    let pid_file = root.join("runtime").join("dcserver.pid");
    let Ok(pid_str) = fs::read_to_string(pid_file) else {
        return false;
    };
    let Ok(pid) = pid_str.trim().parse::<u32>() else {
        return false;
    };
    effects.process_presence(pid) == ProcessGroupProbe::Gone
}

fn wait_for_created_marker(
    root: &Path,
    marker: &QuickRestartMarker,
    effects: &impl QuickRestartEffects,
) -> WaitTermination {
    effects.stdout(format!(
        "   ⏳ Restart requested — waiting for dcserver quick-exit (max {}s)",
        DEFERRED_TIMEOUT.as_secs()
    ));

    let start = effects.monotonic();
    let mut reported_missing_marker = false;
    let terminal = || match effects.terminal_proof(root, marker.nonce()) {
        RestartTerminalProof::Persisted => {
            effects.stdout("   ✓ dcserver acknowledged restart marker".to_string());
            Some(WaitTermination::Persisted)
        }
        RestartTerminalProof::Cancelled => {
            effects.stderr("   ⚠ dcserver cancelled this restart".to_string());
            Some(WaitTermination::Cancelled)
        }
        RestartTerminalProof::Pending => None,
    };
    loop {
        if let Some(outcome) = terminal() {
            return outcome;
        }

        if !marker.path().exists() && !reported_missing_marker {
            effects.stdout(
                "   … restart marker disappeared without terminal proof; still waiting".to_string(),
            );
            reported_missing_marker = true;
        }

        if process_is_gone(root, effects) {
            return terminal().unwrap_or_else(|| {
                effects.stderr(
                    "   ⚠ dcserver process exited without terminal proof for this restart"
                        .to_string(),
                );
                WaitTermination::ProcessGoneWithoutProof
            });
        }

        if effects.monotonic().saturating_sub(start) >= DEFERRED_TIMEOUT {
            effects.stderr(
                "   ⚠ Deferred restart timeout without terminal proof; preserving restart marker"
                    .to_string(),
            );
            return WaitTermination::TimeoutWithoutProof;
        }
        effects.sleep(POLL_INTERVAL);
    }
}

fn run_quick_restart(
    root: Option<&Path>,
    version: &str,
    attempt: &str,
    report: Option<&RestartReportContext>,
    effects: &impl QuickRestartEffects,
    after_marker_acquired: impl FnOnce(&QuickRestartMarker),
) -> QuickRestartOutcome {
    let Some(root) = root else {
        return QuickRestartOutcome::NoRuntimeRoot;
    };

    let marker =
        match create_quick_restart_marker_for_attempt(root, version, attempt.to_string(), report) {
            Ok(marker) => marker,
            Err(RestartMarkerCreateError::AlreadyOwned(owner)) => {
                effects.stderr(format!(
                    "   ⚠ restart already owned ({owner}); preserving the existing restart"
                ));
                return QuickRestartOutcome::Handled(WaitTermination::AlreadyOwned);
            }
            Err(error) => {
                effects.stderr(format!(
                    "   ⚠ Failed to write restart marker {}: {error}",
                    root.join("restart_pending").display()
                ));
                return QuickRestartOutcome::Handled(WaitTermination::CreateFailed);
            }
        };

    after_marker_acquired(&marker);
    QuickRestartOutcome::Handled(wait_for_created_marker(root, &marker, effects))
}

pub(super) fn run_quick_restart_with_production_effects(
    root: Option<&Path>,
    version: &str,
    attempt: &str,
    report: Option<&RestartReportContext>,
    after_marker_acquired: impl FnOnce(&QuickRestartMarker),
) -> QuickRestartOutcome {
    let effects = ProductionEffects(Instant::now());
    run_quick_restart(
        root,
        version,
        attempt,
        report,
        &effects,
        after_marker_acquired,
    )
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Debug)]
    enum ProbeAction {
        Alive,
        ProbeError,
        Gone,
        PublishPersistedAndGone(std::path::PathBuf, String),
    }

    struct Recorder {
        now: Cell<Duration>,
        sleep_advance: Duration,
        sleeps: RefCell<Vec<Duration>>,
        stdout: RefCell<Vec<String>>,
        stderr: RefCell<Vec<String>>,
        probe_action: RefCell<ProbeAction>,
    }

    impl Default for Recorder {
        fn default() -> Self {
            Self {
                now: Cell::new(Duration::ZERO),
                sleep_advance: DEFERRED_TIMEOUT,
                sleeps: RefCell::new(Vec::new()),
                stdout: RefCell::new(Vec::new()),
                stderr: RefCell::new(Vec::new()),
                probe_action: RefCell::new(ProbeAction::Alive),
            }
        }
    }

    impl QuickRestartEffects for Recorder {
        fn monotonic(&self) -> Duration {
            self.now.get()
        }

        fn sleep(&self, duration: Duration) {
            self.sleeps.borrow_mut().push(duration);
            self.now.set(self.now.get() + self.sleep_advance);
        }

        fn process_presence(&self, _pid: u32) -> ProcessGroupProbe {
            match std::mem::replace(&mut *self.probe_action.borrow_mut(), ProbeAction::Alive) {
                ProbeAction::Alive => ProcessGroupProbe::Live,
                ProbeAction::ProbeError => ProcessGroupProbe::ProbeError,
                ProbeAction::Gone => ProcessGroupProbe::Gone,
                ProbeAction::PublishPersistedAndGone(root, nonce) => {
                    write_terminal(&root, "restart_persisted", &nonce);
                    ProcessGroupProbe::Gone
                }
            }
        }

        fn stdout(&self, line: String) {
            self.stdout.borrow_mut().push(line);
        }

        fn stderr(&self, line: String) {
            self.stderr.borrow_mut().push(line);
        }

        fn terminal_proof(&self, root: &Path, nonce: &str) -> RestartTerminalProof {
            terminal_proof(root, nonce)
        }
    }

    fn write_pid(root: &Path) {
        let runtime = root.join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("dcserver.pid"), "4242\n").unwrap();
    }

    fn write_terminal(root: &Path, name: &str, nonce: &str) {
        fs::write(
            root.join(format!("{name}.{nonce}")),
            format!("nonce={nonce}\n"),
        )
        .unwrap();
    }

    #[test]
    fn s5b_already_owned_preserves_owner_and_refuses_restart() {
        let root = tempfile::tempdir().unwrap();
        let existing = "nonce=owner-nonce\nsource=deploy-release\nscope=release\n";
        fs::write(root.path().join("restart_pending"), existing).unwrap();
        let recorder = Recorder::default();
        let callback_called = Cell::new(false);
        let result = run_quick_restart(
            Some(root.path()),
            "test",
            "attempt",
            None,
            &recorder,
            |_| callback_called.set(true),
        );
        assert_eq!(
            result,
            QuickRestartOutcome::Handled(WaitTermination::AlreadyOwned)
        );
        assert!(!callback_called.get());
        assert_eq!(
            fs::read_to_string(root.path().join("restart_pending")).unwrap(),
            existing
        );
        assert_eq!(
            *recorder.stderr.borrow(),
            vec![
                "   ⚠ restart already owned (source=deploy-release, scope=release, nonce=owner-nonce); preserving the existing restart".to_string()
            ]
        );
    }

    #[test]
    fn s5b_create_io_failure_is_handled_without_direct_kill() {
        let root_file = tempfile::NamedTempFile::new().unwrap();
        let recorder = Recorder::default();
        let callback_called = Cell::new(false);
        let result = run_quick_restart(
            Some(root_file.path()),
            "test",
            "attempt",
            None,
            &recorder,
            |_| callback_called.set(true),
        );
        assert_eq!(
            result,
            QuickRestartOutcome::Handled(WaitTermination::CreateFailed)
        );
        assert!(!callback_called.get());
        assert!(recorder.stderr.borrow()[0].starts_with("   ⚠ Failed to write restart marker "));
    }

    #[test]
    fn s5b_persisted_proof_acknowledges_after_marker_disappears() {
        let root = tempfile::tempdir().unwrap();
        let marker = create_quick_restart_marker_for_attempt(
            root.path(),
            "test",
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .unwrap();
        fs::remove_file(marker.path()).unwrap();
        write_terminal(root.path(), "restart_persisted", marker.nonce());
        let recorder = Recorder::default();
        let result = wait_for_created_marker(root.path(), &marker, &recorder);
        assert_eq!(result, WaitTermination::Persisted);
        assert!(recorder.stderr.borrow().is_empty());
    }

    #[test]
    fn s5b_cancelled_proof_is_non_success() {
        let root = tempfile::tempdir().unwrap();
        let marker = create_quick_restart_marker_for_attempt(
            root.path(),
            "test",
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .unwrap();
        write_terminal(root.path(), "restart_cancelled", marker.nonce());
        let recorder = Recorder::default();
        let result = wait_for_created_marker(root.path(), &marker, &recorder);
        assert_eq!(result, WaitTermination::Cancelled);
        assert!(marker.path().exists());
        assert!(
            recorder
                .stdout
                .borrow()
                .iter()
                .all(|line| !line.contains("acknowledged"))
        );
    }

    #[test]
    fn s5b_disappeared_pending_is_diagnostic_then_times_out() {
        let root = tempfile::tempdir().unwrap();
        let marker = create_quick_restart_marker_for_attempt(
            root.path(),
            "test",
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .unwrap();
        fs::remove_file(marker.path()).unwrap();
        let recorder = Recorder::default();
        let result = wait_for_created_marker(root.path(), &marker, &recorder);
        assert_eq!(result, WaitTermination::TimeoutWithoutProof);
        assert!(
            recorder
                .stdout
                .borrow()
                .iter()
                .any(|line| line.contains("disappeared without terminal proof"))
        );
        assert!(
            recorder
                .stdout
                .borrow()
                .iter()
                .all(|line| !line.contains("acknowledged"))
        );
    }

    #[test]
    fn s5b_persisted_proof_published_during_liveness_probe_wins() {
        let root = tempfile::tempdir().unwrap();
        write_pid(root.path());
        let marker = create_quick_restart_marker_for_attempt(
            root.path(),
            "test",
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .unwrap();
        let recorder = Recorder::default();
        *recorder.probe_action.borrow_mut() = ProbeAction::PublishPersistedAndGone(
            root.path().to_path_buf(),
            marker.nonce().to_string(),
        );

        let result = wait_for_created_marker(root.path(), &marker, &recorder);

        assert_eq!(result, WaitTermination::Persisted);
        assert!(marker.path().exists());
        assert_eq!(
            recorder
                .stdout
                .borrow()
                .iter()
                .filter(|line| line.contains("acknowledged"))
                .count(),
            1
        );
    }

    #[test]
    fn s5b_timeout_preserves_canonical_marker_bytes() {
        let root = tempfile::tempdir().unwrap();
        let marker = create_quick_restart_marker_for_attempt(
            root.path(),
            "test",
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .unwrap();
        let before = fs::read(marker.path()).unwrap();
        let recorder = Recorder::default();
        let result = wait_for_created_marker(root.path(), &marker, &recorder);
        assert_eq!(result, WaitTermination::TimeoutWithoutProof);
        assert_eq!(fs::read(marker.path()).unwrap(), before);
        assert_eq!(*recorder.sleeps.borrow(), vec![POLL_INTERVAL]);
    }

    #[test]
    fn probe_error_keeps_waiting_while_gone_terminates_without_proof() {
        let root = tempfile::tempdir().unwrap();
        write_pid(root.path());
        let marker = create_quick_restart_marker_for_attempt(
            root.path(),
            "test",
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .unwrap();

        let recorder = Recorder::default();
        *recorder.probe_action.borrow_mut() = ProbeAction::ProbeError;
        let result = wait_for_created_marker(root.path(), &marker, &recorder);
        assert_eq!(result, WaitTermination::TimeoutWithoutProof);
        assert_eq!(*recorder.sleeps.borrow(), vec![POLL_INTERVAL]);

        let gone_recorder = Recorder::default();
        *gone_recorder.probe_action.borrow_mut() = ProbeAction::Gone;
        let gone_result = wait_for_created_marker(root.path(), &marker, &gone_recorder);
        assert_eq!(gone_result, WaitTermination::ProcessGoneWithoutProof);
    }

    #[tokio::test]
    async fn production_liveness_probe_does_not_treat_unreadable_or_eperm_pid_as_gone() {
        use crate::test_support::wait::{WAIT_CAP, poll_within};

        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        let pid_path = runtime.join("dcserver.pid");
        let effects = ProductionEffects(Instant::now());

        fs::write(&pid_path, format!("{}\n", u32::MAX)).unwrap();
        assert!(
            !process_is_gone(root.path(), &effects),
            "out-of-range unreadable PID must not be reported as gone"
        );

        #[cfg(unix)]
        {
            // SAFETY: signal 0 performs only a kernel existence/permission check on PID 1.
            let rc = unsafe { libc::kill(1, 0) };
            if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
                fs::write(&pid_path, "1\n").unwrap();
                assert!(
                    !process_is_gone(root.path(), &effects),
                    "EPERM on live PID must not be reported as gone"
                );
            }
        }

        fs::write(&pid_path, "0\n").unwrap();
        assert!(
            !process_is_gone(root.path(), &effects),
            "zero PID probe error must not be reported as gone"
        );

        fs::write(&pid_path, format!("{}\n", std::process::id())).unwrap();
        assert!(
            !process_is_gone(root.path(), &effects),
            "current live process must not be reported as gone"
        );

        let child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit 0"])
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("true").spawn().unwrap()
        };
        let dead_pid = child.id();
        let child = RefCell::new(child);
        poll_within(
            async || match child.borrow_mut().try_wait() {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("child has not exited yet".into()),
                Err(error) => Err(format!("try_wait failed: {error}")),
            },
            WAIT_CAP,
            "reap short-lived child process",
        )
        .await
        .unwrap();
        fs::write(&pid_path, format!("{dead_pid}\n")).unwrap();
        assert!(
            process_is_gone(root.path(), &effects),
            "reaped child PID must be reported as gone"
        );
    }
}
