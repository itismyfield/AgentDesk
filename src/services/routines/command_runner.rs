use std::{
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use serde_json::{Value, json};

use super::runtime::{RoutineRunOutcome, pre_provider_fresh_context_guaranteed};
use super::store::{ClaimedRoutineRun, RoutineStore};
use crate::services::process::{CapturedStream, GroupOutput, GroupStop, capture_group_output};
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::stream_json_cli::child_ownership::{DaemonChildAdmission, spawn_daemon_child};

const OUTPUT_LIMIT: usize = 64 * 1024;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_TIMEOUT: Duration = Duration::from_secs(25 * 60);

pub(super) fn isolated_command(program: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    command
}

#[derive(Debug)]
pub(super) struct CommandResult {
    pub status: &'static str,
    pub error: Option<String>,
    pub result_json: Value,
}

struct CancelOnDrop(Option<Arc<CancelToken>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() {
            token.publish_cancel("routine_runner_dropped");
        }
    }
}

pub(super) async fn run(
    program: String,
    args: Vec<String>,
    cwd: String,
    timeout: Duration,
) -> (CommandResult, Option<DaemonChildAdmission>) {
    let cancel = Arc::new(CancelToken::new());
    let mut guard = CancelOnDrop(Some(cancel.clone()));
    let task = tokio::task::spawn_blocking(move || {
        let mut command = isolated_command(Path::new(&program), Path::new(&cwd));
        command.args(&args);
        let (child, admission) = match spawn_daemon_child(&mut command, &cancel) {
            Ok(spawned) => spawned,
            Err(error) => return (failure("spawn_error", error.to_string()), None),
        };
        let output = capture_group_output(child, timeout, OUTPUT_LIMIT, || {
            cancel_requested(Some(&cancel))
        });
        let result = match output {
            Ok(output) => terminal(output),
            Err(error) => failure("wait_error", error.to_string()),
        };
        (result, Some(admission))
    });
    let result = task
        .await
        .unwrap_or_else(|error| (failure("wait_error", error.to_string()), None));
    guard.0 = None;
    result
}

fn failure(kind: &'static str, error: String) -> CommandResult {
    CommandResult {
        status: "failed",
        error: Some(format!("{kind}: {error}")),
        result_json: json!({ "status": kind, "error": error }),
    }
}

fn stream_json(stream: &CapturedStream) -> (String, u64, u64) {
    (
        String::from_utf8_lossy(&stream.bytes).into_owned(),
        stream.total,
        stream.dropped(),
    )
}

fn terminal(output: GroupOutput) -> CommandResult {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&output.status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    let exit_code = output.status.code();
    let (status, kind, error) = match (output.stop, exit_code, signal) {
        (GroupStop::Cancelled, ..) => ("interrupted", "cancelled", Some("cancelled".into())),
        (GroupStop::TimedOut, ..) => ("failed", "timed_out", Some("timed_out".into())),
        (GroupStop::Exited, Some(0), _) => ("succeeded", "exited", None),
        (GroupStop::Exited, Some(code), _) => {
            ("failed", "exited", Some(format!("exit_code: {code}")))
        }
        (GroupStop::Exited, None, signal) => (
            "failed",
            "signal",
            Some(format!("signal: {}", signal.unwrap_or_default())),
        ),
    };
    let (stdout, stdout_bytes, stdout_dropped) = stream_json(&output.stdout);
    let (stderr, stderr_bytes, stderr_dropped) = stream_json(&output.stderr);
    CommandResult {
        status,
        error,
        result_json: json!({
            "status": kind,
            "exit_code": exit_code,
            "signal": signal,
            "timed_out": output.stop == GroupStop::TimedOut,
            "capture_incomplete": output.capture_incomplete,
            "stdout": stdout,
            "stdout_bytes": stdout_bytes,
            "stdout_dropped_bytes": stdout_dropped,
            "stderr": stderr,
            "stderr_bytes": stderr_bytes,
            "stderr_dropped_bytes": stderr_dropped,
        }),
    }
}

pub(super) async fn execute(
    store: &RoutineStore,
    claimed: ClaimedRoutineRun,
    program: String,
    args: Vec<String>,
    cwd: String,
) -> Result<Option<RoutineRunOutcome>> {
    let timeout = claimed
        .timeout_secs
        .and_then(|secs| u64::try_from(secs).ok())
        .filter(|secs| *secs > 0)
        .map_or(DEFAULT_TIMEOUT, Duration::from_secs)
        .min(MAX_TIMEOUT);
    let (result, mut admission) = run(program, args, cwd, timeout).await;
    let closed = store
        .close_command_run(
            &claimed.run_id,
            result.status,
            result.error.as_deref(),
            result.result_json.clone(),
        )
        .await;
    if closed.is_ok()
        && let Some(admission) = &mut admission
    {
        admission.settle();
    }
    drop(admission);
    if !closed? {
        return Ok(None);
    }
    Ok(Some(RoutineRunOutcome {
        run_id: claimed.run_id,
        routine_id: claimed.routine_id,
        script_ref: claimed.script_ref,
        action: "command".into(),
        status: result.status.into(),
        result_json: Some(result.result_json),
        error: result.error,
        fresh_context_guaranteed: pre_provider_fresh_context_guaranteed(),
    }))
}

#[cfg(all(test, unix))]
mod tests;
