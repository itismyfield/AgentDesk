//! Tmux command abstraction layer.
//!
//! All tmux binary invocations MUST go through this module.
//! Callers in async contexts should use `tokio::task::spawn_blocking`.

use super::binary_resolver;
use crate::services::process::{configure_child_process_group, wait_with_output_timeout};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// Format session name as an exact-match target (prefix with `=`, suffix with
/// `:` so the target also resolves in pane-context commands).
///
/// `=name` alone matches any object with that exact name, but `send-keys` and
/// `display-message` require a target that resolves to a pane. Without the
/// trailing colon, `tmux send-keys -t =SESSION C-c` errors with "can't find
/// pane" and `display-message -t =SESSION '#{pane_pid}'` returns empty —
/// so an exact session target also needs its default window/pane.
/// `=SESSION:` provides both for every tmux command used here.
fn exact_target(session_name: &str) -> String {
    format!("={session_name}:")
}

fn is_blank_session_name(session_name: &str) -> bool {
    session_name.trim().is_empty()
}

fn tmux_command() -> std::io::Result<Command> {
    let mut cmd = binary_resolver::runtime_command("tmux")?;
    // -u forces UTF-8 mode so non-ASCII session names are not masked in output.
    crate::config::test_instance::configure_tmux_command(&mut cmd)?;
    cmd.arg("-u");
    Ok(cmd)
}

fn tmux_output<S: AsRef<std::ffi::OsStr>>(
    args: impl IntoIterator<Item = S>,
) -> std::io::Result<Output> {
    let mut command = tmux_command()?;
    command.args(args);
    instance_scope::validate_command(&command)?;
    command.output()
}

#[cfg(unix)]
fn failed_output(stderr: &str) -> Output {
    use std::os::unix::process::ExitStatusExt;

    Output {
        status: std::process::ExitStatus::from_raw(64 << 8),
        stdout: Vec::new(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

#[cfg(windows)]
fn failed_output(stderr: &str) -> Output {
    use std::os::windows::process::ExitStatusExt;

    Output {
        status: std::process::ExitStatus::from_raw(64),
        stdout: Vec::new(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

fn wait_for_tmux_output(
    mut command: Command,
    timeout: Duration,
    label: &str,
) -> Result<Output, String> {
    instance_scope::validate_command(&command).map_err(|e| e.to_string())?;
    configure_child_process_group(&mut command);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = command
        .spawn()
        .map_err(|e| format!("{label} spawn failed: {e}"))?;
    wait_with_output_timeout(child, timeout, label)
}

mod instance_scope;
pub use instance_scope::validate_target;
pub(crate) mod session_identity;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod session_identity_tests;

pub fn has_session(session_name: &str) -> bool {
    if is_blank_session_name(session_name) {
        return false;
    }
    let Ok(mut command) = tmux_command() else {
        return false;
    };
    command.args(["has-session", "-t", &exact_target(session_name)]);
    wait_for_tmux_output(command, Duration::from_secs(3), "tmux has-session")
        .is_ok_and(|output| output.status.success())
}

pub fn create_session_with_identity(
    session_name: &str,
    working_dir: Option<&str>,
    shell_command: &str,
    identity: &crate::domain::session_identity::managed::ManagedIdentity,
) -> Result<Output, String> {
    validate_target(session_name).map_err(|e| e.to_string())?;
    let mut cmd = tmux_command().map_err(|e| format!("Failed to create tmux session: {e}"))?;
    cmd.args(["new-session", "-d", "-s", session_name]);
    cmd.args(["-e", &identity.environment_assignment()?]);
    if let Some(dir) = working_dir {
        cmd.args(["-c", dir]);
    }
    cmd.arg(shell_command);
    cmd.env_remove("CLAUDECODE");
    cmd.output()
        .map_err(|e| format!("Failed to create tmux session: {e}"))
}

fn log_kill_request(session_name: &str, reason: &str) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!("  [{ts}] ✂ tmux kill requested: session={session_name} reason={reason}");
}

fn log_kill_result(session_name: &str, reason: &str, output: &Output) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    if output.status.success() {
        tracing::info!("  [{ts}] ✂ tmux kill succeeded: session={session_name} reason={reason}");
        return;
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        tracing::warn!(
            "  [{ts}] ⚠ tmux kill failed: session={session_name} reason={reason} status={}",
            output.status
        );
    } else {
        tracing::warn!(
            "  [{ts}] ⚠ tmux kill failed: session={session_name} reason={reason} status={} stderr={}",
            output.status,
            stderr
        );
    }
}

fn kill_session_output_internal(session_name: &str, reason: &str) -> std::io::Result<Output> {
    if is_blank_session_name(session_name) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!("  [{ts}] ⚠ refusing tmux kill for blank session name reason={reason}");
        return Ok(failed_output("refusing tmux kill for blank session name\n"));
    }
    if let Err(error) = session_identity::require_managed(session_name) {
        return Ok(failed_output(&error));
    }
    log_kill_request(session_name, reason);
    let output = tmux_output(["kill-session", "-t", &exact_target(session_name)]);
    match &output {
        Ok(output) => log_kill_result(session_name, reason, output),
        Err(error) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ tmux kill spawn failed: session={session_name} reason={reason} error={error}"
            );
        }
    }
    output
}

/// Kill a tmux session. Returns true if the kill command succeeded.
pub fn kill_session(session_name: &str, reason: &str) -> bool {
    kill_session_output_internal(session_name, reason)
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Set a tmux session option. Errors are silently ignored (fire-and-forget).
pub fn set_option(session_name: &str, key: &str, value: &str) {
    let _ = tmux_output(["set-option", "-t", &exact_target(session_name), key, value]);
}

#[cfg(test)]
mod target_safety_tests {
    use super::*;

    #[test]
    fn tmux_command_enables_utf8_mode() {
        assert_eq!(
            tmux_command().expect("tmux on PATH").get_args().next(),
            Some(std::ffi::OsStr::new("-u")),
            "every tmux invocation must request UTF-8 output",
        );
    }

    #[test]
    fn blank_session_name_is_not_a_valid_target() {
        assert!(!has_session(""));
        assert!(!kill_session("", "unit test blank guard"));
    }
}

#[cfg(all(test, unix))]
mod timeout_tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    struct PathOverride {
        _guard: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
    }

    impl PathOverride {
        fn prepend(path: &std::path::Path) -> Self {
            let guard = crate::config::shared_test_env_lock()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let previous = std::env::var_os("PATH");
            let joined = match &previous {
                Some(old) => {
                    let mut paths = vec![path.to_path_buf()];
                    paths.extend(std::env::split_paths(old));
                    std::env::join_paths(paths).expect("join PATH")
                }
                None => path.as_os_str().to_os_string(),
            };
            unsafe { std::env::set_var("PATH", joined) };
            Self {
                _guard: guard,
                previous,
            }
        }
    }

    impl Drop for PathOverride {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var("PATH", value) },
                None => unsafe { std::env::remove_var("PATH") },
            }
        }
    }

    fn write_fake_tmux(dir: &std::path::Path, body: &str) {
        let path = dir.join("tmux");
        let mut file = std::fs::File::create(&path).expect("fake tmux");
        writeln!(file, "#!/bin/sh").expect("shebang");
        // tmux_command prepends global option flags (currently -u for UTF-8
        // mode) before the subcommand; drop them so stub bodies can keep
        // matching the subcommand positionally via $1.
        writeln!(file, "while [ \"${{1#-}}\" != \"$1\" ]; do shift; done")
            .expect("flag skip preamble");
        writeln!(file, "{body}").expect("body");
        let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).expect("chmod");
    }

    #[test]
    fn tmux_command_names_runtime_path_tmux_by_absolute_path() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        write_fake_tmux(temp.path(), "exit 0");
        let _path = PathOverride::prepend(temp.path());

        let command = tmux_command().expect("fake tmux on PATH");
        assert_eq!(command.get_program(), temp.path().join("tmux").as_os_str());
        assert!(std::path::Path::new(command.get_program()).is_absolute());
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == "PATH" && value.is_some())
        );
    }
}
