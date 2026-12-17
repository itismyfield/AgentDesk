use super::ansi::strip_ansi_escape_sequences;
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};

#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::bounded_tmux::{BoundedTmuxError, spawn_bounded, spawn_with_budget};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{
    fs,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::PathBuf,
    process::{Command, Output},
    time::{Duration, Instant},
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn run_with_budget(
    command: &mut Command,
    budget: Duration,
) -> Result<Output, BoundedTmuxError> {
    spawn_with_budget(&tokio::runtime::Handle::current(), command, budget)?
        .wait()
        .await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct Fixture {
    directory: tempfile::TempDir,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[test]
fn ansi_capture_stripping_is_total_and_rendered_text_is_idempotent() {
    let scalar = prop_oneof![
        any::<char>(),
        Just('\x1b'),
        Just('\x07'),
        Just('\r'),
        Just('\n'),
        Just('['),
        Just(']'),
        Just('\\'),
        Just('한'),
        Just('🙂'),
    ];
    let cases = (
        proptest::collection::vec((0u8..4, scalar), 0..=64),
        prop_oneof![8 => Just(1usize), 1 => Just(32)],
    );
    TestRunner::new(ProptestConfig {
        cases: 128,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        max_shrink_iters: 128,
        ..Default::default()
    })
    .run(&cases, |(sample, copies)| {
        let mut styled = "\x1b[2m한글🙂\x1b[0m\r\n".to_owned();
        let mut expected = "한글🙂\n".to_owned();
        let mut mixed = String::new();
        for (style, scalar) in sample {
            let (open, close) = [
                ("", ""),
                ("\x1b[38;5;22m", "\x1b[0m"),
                ("\x1b]8;;about:blank\x07", "\x1b]8;;\x07"),
                ("\x1b]8;;about:blank\x1b\\", "\x1b]8;;\x1b\\"),
            ][usize::from(style)];
            mixed.push_str(open);
            mixed.push(scalar);
            mixed.push_str(close);
            let visible = if scalar == '\x1b' { '␛' } else { scalar };
            styled.push_str(open);
            styled.push(visible);
            styled.push_str(close);
            if visible != '\r' {
                expected.push(visible);
            }
        }
        let rendered = strip_ansi_escape_sequences(&styled.repeat(copies));
        prop_assert_eq!(&rendered, &expected.repeat(copies));
        prop_assert_eq!(strip_ansi_escape_sequences(&rendered), rendered);

        let mixed = mixed.repeat(copies);
        for partial in ["\x1b[12;", "\x1b]8;;about:blank", "\x1b"] {
            let capture = format!("{mixed}{partial}");
            let plain = strip_ansi_escape_sequences(&capture);
            prop_assert_eq!(&plain, &strip_ansi_escape_sequences(&capture));
            prop_assert!(!plain.contains('\r'));
            let mut original = capture.chars();
            prop_assert!(
                plain
                    .chars()
                    .all(|character| original.by_ref().any(|seen| seen == character))
            );
        }
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}
