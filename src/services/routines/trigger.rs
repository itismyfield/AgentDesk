use std::{
    path::{Component, Path},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::command_runner::isolated_command;
use super::loader::LoadedRoutineScript;
use crate::services::process::{
    GroupOutput, GroupStop, capture_group_output, configure_child_process_group,
};
use crate::utils::format::safe_prefix;

const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const CHECK_OUTPUT_LIMIT: usize = 4096;

pub(super) fn run_check(script: &LoadedRoutineScript) -> (Value, Option<String>) {
    let started = Instant::now();
    let mut hash = None;
    let mut trigger = match check_output(script) {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout.bytes);
            let truncated = output.capture_incomplete
                || output.stdout.dropped() > 0
                || stdout.len() > CHECK_OUTPUT_LIMIT;
            if !truncated && matches!(output.status.code(), Some(0 | 2)) {
                hash = Some(format!("{:x}", Sha256::digest(&output.stdout.bytes)));
            }
            json!({
                "status": "exited", "exitCode": output.status.code(),
                "stdout": safe_prefix(&stdout, CHECK_OUTPUT_LIMIT),
                "stdoutTruncated": truncated,
                "stderr": safe_prefix(&String::from_utf8_lossy(&output.stderr.bytes), 1024),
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

fn check_output(script: &LoadedRoutineScript) -> Result<GroupOutput, &'static str> {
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
    let mut command = isolated_command(&path, &root);
    configure_child_process_group(&mut command);
    let child = command.spawn().map_err(|_| "spawn_failed")?;
    match capture_group_output(child, CHECK_TIMEOUT, CHECK_OUTPUT_LIMIT, || false) {
        Ok(output) if output.stop == GroupStop::TimedOut => Err("timeout"),
        Ok(output) => Ok(output),
        Err(_) => Err("wait_failed"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use super::run_check;
    use crate::services::routines::RoutineScriptLoader;

    #[test]
    fn check_returns_within_the_drain_window_when_a_descendant_holds_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("check.js");
        std::fs::write(
            &script,
            r#"agentdesk.routines.register({
                 name: "check",
                 metadata: { check: { entrypoint: "check.sh" } },
                 tick() { return { action: "complete" }; }
               });"#,
        )
        .unwrap();
        let check = dir.path().join("check.sh");
        std::fs::write(
            &check,
            "#!/bin/sh\npython3 -c 'import os, time; os.setsid(); open(\"escaped\", \"w\").write(str(os.getpid())); time.sleep(60)' &\nwhile [ ! -s escaped ]; do sleep 0.05; done\necho ready\n",
        )
        .unwrap();
        std::fs::set_permissions(&check, std::fs::Permissions::from_mode(0o755)).unwrap();
        let loader = RoutineScriptLoader::new().unwrap();
        loader.load_script(dir.path(), &script).unwrap();
        let loaded = loader.get_script("check.js").unwrap().unwrap();

        let started = Instant::now();
        let (result, hash) = run_check(&loaded);
        let elapsed = started.elapsed();
        if let Ok(pid) = std::fs::read_to_string(dir.path().join("escaped")) {
            unsafe {
                libc::kill(-pid.trim().parse::<i32>().unwrap(), libc::SIGKILL);
            }
        }

        assert_eq!(result["status"], "exited", "{result}");
        assert_eq!(result["stdout"], "ready\n");
        assert_eq!(result["stdoutTruncated"], true);
        assert!(hash.is_none());
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    }
}
