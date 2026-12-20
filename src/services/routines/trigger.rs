use std::{
    path::{Component, Path},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result as AnyResult, anyhow, bail};
use serde_json::{Value, json};

use super::RoutineAction;
use super::loader::LoadedRoutineScript;
use crate::services::process::{
    GroupOutput, GroupStop, capture_group_output, configure_child_process_group,
};
use crate::utils::format::safe_prefix;

const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const CHECK_OUTPUT_LIMIT: usize = 4096;
const WAKE_PROMPT_LIMIT: usize = 1975;
const DETECTION_HEADER: &str = "\n[감지 내용]\n";

pub(super) fn declares_wake(metadata: &Value) -> bool {
    metadata["check"]["wake_on_check"] == true
}

pub(super) fn wake_prompt(metadata: &Value) -> AnyResult<&str> {
    let check = &metadata["check"];
    let prompt = check["prompt"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("wake check requires a prompt"))?;
    if check["entrypoint"].as_str().is_none_or(str::is_empty)
        || prompt.encode_utf16().count() + DETECTION_HEADER.encode_utf16().count()
            >= WAKE_PROMPT_LIMIT
    {
        bail!("wake check requires an entrypoint and a prompt that leaves room for output");
    }
    Ok(prompt)
}

pub(super) fn wake_action(script: &LoadedRoutineScript) -> AnyResult<RoutineAction> {
    let result = run_check(script);
    if result["status"] != "exited" {
        bail!(
            "wake check {}",
            result["error"].as_str().unwrap_or("timeout")
        );
    }
    if result["exitCode"].as_i64().is_none() {
        bail!("wake check terminated without an exit code");
    }
    if result["exitCode"] != 0 {
        return RoutineAction::validate(json!({"action": "skip", "reason": "check_not_met"}));
    }
    let mut prompt = wake_prompt(&script.metadata)?.to_owned();
    let output = result["stdout"].as_str().unwrap_or_default();
    if !output.is_empty() {
        prompt.push_str(DETECTION_HEADER);
        let room = WAKE_PROMPT_LIMIT - prompt.encode_utf16().count();
        if result["stdoutTruncated"] == true || output.encode_utf16().count() > room {
            let mut room = room - 1;
            prompt.extend(
                output
                    .chars()
                    .take_while(|ch| match room.checked_sub(ch.len_utf16()) {
                        Some(left) => {
                            room = left;
                            true
                        }
                        None => false,
                    }),
            );
            prompt.push('…');
        } else {
            prompt.push_str(output);
        }
    }
    RoutineAction::validate(json!({"action": "agent", "prompt": prompt}))
}

pub(super) fn run_check(script: &LoadedRoutineScript) -> Value {
    let started = Instant::now();
    let mut trigger = match check_output(script) {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout.bytes);
            json!({
                "status": "exited", "exitCode": output.status.code(),
                "stdout": safe_prefix(&stdout, CHECK_OUTPUT_LIMIT),
                "stdoutTruncated": stdout.len() > CHECK_OUTPUT_LIMIT,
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
    trigger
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
    match capture_group_output(child, CHECK_TIMEOUT, CHECK_OUTPUT_LIMIT + 1, || false) {
        Ok(output) if output.stop == GroupStop::TimedOut => Err("timeout"),
        Ok(output) => Ok(output),
        Err(_) => Err("wait_failed"),
    }
}

fn isolated_command(program: &Path, cwd: &Path) -> Command {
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
        let result = run_check(&loaded);
        let elapsed = started.elapsed();
        if let Ok(pid) = std::fs::read_to_string(dir.path().join("escaped")) {
            unsafe {
                libc::kill(-pid.trim().parse::<i32>().unwrap(), libc::SIGKILL);
            }
        }

        assert_eq!(result["status"], "exited", "{result}");
        assert_eq!(result["stdout"], "ready\n");
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    }
}
