use std::{
    io::ErrorKind,
    path::{Component, Path},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::loader::LoadedRoutineScript;
use crate::services::process::{configure_child_process_group, wait_with_bounded_output_timeout};
use crate::utils::format::safe_prefix;

const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const CHECK_OUTPUT_LIMIT: usize = 4096;

pub(super) fn run_check(script: &LoadedRoutineScript) -> (Value, Option<String>) {
    let started = Instant::now();
    let mut hash = None;
    let mut trigger = match check_output(script) {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let truncated =
                output.stdout.len() > CHECK_OUTPUT_LIMIT || stdout.len() > CHECK_OUTPUT_LIMIT;
            if !truncated && matches!(output.status.code(), Some(0 | 2)) {
                hash = Some(format!("{:x}", Sha256::digest(&output.stdout)));
            }
            json!({
                "status": "exited", "exitCode": output.status.code(),
                "stdout": safe_prefix(&stdout, CHECK_OUTPUT_LIMIT),
                "stdoutTruncated": truncated,
                "stderr": safe_prefix(&String::from_utf8_lossy(&output.stderr), 1024),
            })
        }
        Err(error) => {
            let mut result = json!({
                "status": "timeout", "exitCode": null,
                "stdout": "", "stdoutTruncated": false, "stderr": "",
            });
            if error != "timeout" {
                result["status"] = json!("error");
                result["error"] = json!(error);
            }
            result
        }
    };
    trigger["source"] = json!("check");
    trigger["durationMs"] = json!(started.elapsed().as_millis());
    (trigger, hash)
}

fn check_output(script: &LoadedRoutineScript) -> Result<Output, &'static str> {
    let entrypoint = script.metadata["check"]["entrypoint"]
        .as_str()
        .ok_or("entrypoint_invalid")?;
    let path = Path::new(entrypoint);
    if !path
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("entrypoint_invalid");
    }
    let root = std::fs::canonicalize(&script.root).map_err(|_| "entrypoint_invalid")?;
    let path = std::fs::canonicalize(root.join(path)).map_err(|_| "entrypoint_invalid")?;
    if !path.starts_with(&root) {
        return Err("entrypoint_outside_root");
    }
    let metadata = path.metadata().map_err(|_| "entrypoint_invalid")?;
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    if !metadata.is_file() || !executable {
        return Err("not_executable");
    }
    let mut command = Command::new(path);
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    configure_child_process_group(&mut command);
    let child = command.spawn().map_err(|_| "spawn_failed")?;
    wait_with_bounded_output_timeout(
        child,
        CHECK_TIMEOUT,
        "routine check",
        CHECK_OUTPUT_LIMIT + 1,
    )
    .map_err(|error| {
        if error.kind() == ErrorKind::TimedOut {
            "timeout"
        } else {
            "wait_failed"
        }
    })
}
