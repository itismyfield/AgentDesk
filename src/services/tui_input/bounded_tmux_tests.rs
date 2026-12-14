#![cfg(any(target_os = "macos", target_os = "linux"))]

use super::bounded_tmux::{BoundedTmuxError, spawn_bounded, spawn_with_budget};
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

async fn run_with_budget(
    command: &mut Command,
    budget: Duration,
) -> Result<Output, BoundedTmuxError> {
    spawn_with_budget(&tokio::runtime::Handle::current(), command, budget)?
        .wait()
        .await
}

struct Fixture {
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(crate::runtime_layout::REPO_ROOT).join("target/i01-tmp");
        fs::create_dir_all(&root).unwrap();
        Self {
            directory: tempfile::tempdir_in(root).unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn command(&self, body: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        let spawned_pid = fs::File::create(self.path("spawned-pid")).unwrap();
        // Record the owned PID before exec so early timeouts still prove reaping.
        unsafe {
            command.pre_exec(move || {
                let pid = libc::getpid().to_ne_bytes();
                if libc::write(spawned_pid.as_raw_fd(), pid.as_ptr().cast(), pid.len())
                    != pid.len() as isize
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
            .args([
                "-c",
                &format!("printf '%s\\n' \"$$\" > \"$1\"; {body}"),
                "bounded-tmux-test",
            ])
            .arg(self.path("pids"))
            .arg(self.path("effect"))
            .arg(self.path("ready"));
        command
    }

    fn has_pid(&self) -> bool {
        fs::read_to_string(self.path("pids"))
            .ok()
            .is_some_and(|text| {
                text.lines()
                    .next()
                    .is_some_and(|pid| pid.parse::<libc::pid_t>().is_ok())
            })
    }

    fn pid(&self) -> libc::pid_t {
        libc::pid_t::from_ne_bytes(
            fs::read(self.path("spawned-pid"))
                .unwrap()
                .try_into()
                .unwrap(),
        )
    }

    fn descendant_command(&self, ending: &str) -> Command {
        self.command(&format!(
            "/bin/sh -c 'printf \"%s\\n\" \"$$\" >> \"$1\"; \
             printf ready > \"$3\"; sleep 0.3; printf late > \"$2\"' \
             bounded-tmux-descendant \"$1\" \"$2\" \"$3\" & {ending}"
        ))
    }

    fn assert_timeout(&self, result: Result<Output, BoundedTmuxError>) {
        let error = result.unwrap_err();
        assert!(error.may_have_effect());
        assert!(
            matches!(
                error,
                BoundedTmuxError::Timeout {
                    killed: true,
                    reaped: true
                }
            ),
            "{error:?}"
        );
        self.assert_reaped();
    }

    fn assert_reaped(&self) {
        let mut status = 0;
        let result = unsafe { libc::waitpid(self.pid(), &mut status, libc::WNOHANG) };
        let error = std::io::Error::last_os_error();
        assert_eq!(result, -1, "owned child must already be reaped");
        assert_eq!(error.raw_os_error(), Some(libc::ECHILD));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let Ok(bytes) = fs::read(self.path("spawned-pid")) else {
            return;
        };
        let Ok(bytes) = bytes.try_into() else {
            return;
        };
        let pid = libc::pid_t::from_ne_bytes(bytes);
        let mut status = 0;
        if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == 0 {
            // Failed mutants may leave only this fixture's owned process group alive.
            unsafe { libc::killpg(pid, libc::SIGKILL) };
            while unsafe { libc::waitpid(pid, &mut status, 0) } < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
        }
    }
}

#[test]
fn bounded_tmux_runtime_drop_reaps_before_cleanup_first_poll() {
    let fixture = Fixture::new();
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let mut command = fixture.command("exec /bin/sleep 30");
                let pending = spawn_bounded(runtime.handle(), &mut command).unwrap();
                let until = Instant::now() + Duration::from_secs(1);
                while !fixture.has_pid() {
                    assert!(Instant::now() < until, "controlled child did not start");
                    std::thread::sleep(Duration::from_millis(1));
                }
                drop(runtime);
                fixture.assert_reaped();
                drop(pending);
            })
            .join()
            .unwrap();
    });
}

#[tokio::test]
async fn bounded_tmux_timeout_kills_descendants_before_reaping_live_or_exited_leader() {
    for ending in ["wait", "exit 0"] {
        let mut observed_ready = false;
        for attempt in 1..=20 {
            let fixture = Fixture::new();
            let mut command = fixture.descendant_command(ending);
            let started = Instant::now();
            let result = run_with_budget(&mut command, Duration::from_millis(75)).await;
            let elapsed = started.elapsed();
            let ready = fixture.path("ready").exists();
            fixture.assert_timeout(result);
            assert!(
                elapsed < Duration::from_millis(2250),
                "{ending}: {elapsed:?}"
            );
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert!(
                !fixture.path("effect").exists(),
                "{ending}: descendant escaped"
            );
            if !ready {
                // Startup can consume the budget; prove cleanup and require a ready retry.
                eprintln!("{ending}: timeout before descendant readiness, attempt {attempt}");
                continue;
            }
            assert_eq!(
                fs::read_to_string(fixture.path("pids"))
                    .unwrap()
                    .lines()
                    .count(),
                2
            );
            eprintln!("{ending}: ready descendant killed and leader reaped, attempt {attempt}");
            observed_ready = true;
            break;
        }
        assert!(observed_ready, "{ending}: no ready descendant exercised");
    }
}

#[tokio::test]
async fn bounded_tmux_caller_cancellation_preserves_deadline_cleanup() {
    for attempt in 1..=20 {
        let fixture = Fixture::new();
        let mut command = fixture.descendant_command("wait");
        let caller =
            tokio::spawn(
                async move { run_with_budget(&mut command, Duration::from_millis(75)).await },
            );
        let deadline = Instant::now() + Duration::from_secs(1);
        while !fixture.path("ready").exists() && !caller.is_finished() {
            assert!(Instant::now() < deadline, "controlled child did not start");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let ready = fixture.path("ready").exists();
        if ready {
            assert_eq!(
                fs::read_to_string(fixture.path("pids"))
                    .unwrap()
                    .lines()
                    .count(),
                2
            );
            caller.abort();
        }
        let cancelled = match caller.await {
            Ok(result) => {
                fixture.assert_timeout(result);
                false
            }
            Err(error) => {
                assert!(ready && error.is_cancelled(), "{error:?}");
                true
            }
        };
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!fixture.path("effect").exists());
        fixture.assert_reaped();
        if cancelled {
            return;
        }
        eprintln!("timeout before caller cancellation, attempt {attempt}");
    }
    panic!("no ready descendant exercised caller cancellation");
}
