use std::{
    path::{Component, Path},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result as AnyResult, bail};
use serde_json::{Value, json};

use super::RoutineAction;
use super::loader::{DETECTION_HEADER, LoadedRoutineScript, WAKE_PROMPT_LIMIT, wake_prompt};
use crate::services::process::{
    GroupOutput, GroupStop, capture_group_output, configure_child_process_group,
};
use crate::utils::format::safe_prefix;

pub(super) const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const CHECK_OUTPUT_LIMIT: usize = 4096;
const STDERR_LIMIT: usize = 1024;

pub(super) fn diagnostic_output(result: &Value, stdout: bool) -> String {
    let (key, truncated, limit) = if stdout {
        ("stdout", "stdoutTruncated", CHECK_OUTPUT_LIMIT)
    } else {
        ("stderr", "stderrTruncated", STDERR_LIMIT)
    };
    let text = result[key].as_str().unwrap_or_default();
    if result[truncated] == true || result["captureIncomplete"] == true || text.len() > limit {
        return "[truncated output omitted]".into();
    }
    let masked = crate::utils::redact::redact_known_secrets(text);
    let Some(masked) = crate::domain::tool_summary::safe_section(&masked) else {
        return "[unsafe output omitted]".into();
    };
    safe_prefix(&masked, limit).to_owned()
}

pub(super) fn wake_action(
    script: &LoadedRoutineScript,
    input: Option<&Value>,
) -> AnyResult<RoutineAction> {
    let result = run_check(script, input);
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
        return RoutineAction::validate(json!({
            "action": "skip", "reason": "check_not_met",
            "result": {"reason": "check_not_met", "exitCode": result["exitCode"], "stderr": diagnostic_output(&result, false)}
        }));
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

pub(super) fn run_check(script: &LoadedRoutineScript, input: Option<&Value>) -> Value {
    let started = Instant::now();
    let mut trigger = match check_output(script, input) {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout.bytes);
            let stderr = String::from_utf8_lossy(&output.stderr.bytes);
            json!({
                "status": "exited", "exitCode": output.status.code(),
                "stdout": safe_prefix(&stdout, CHECK_OUTPUT_LIMIT),
                "stdoutTruncated": output.stdout.dropped() != 0 || stdout.len() > CHECK_OUTPUT_LIMIT,
                "stderr": safe_prefix(&stderr, STDERR_LIMIT),
                "stderrTruncated": output.stderr.dropped() != 0 || stderr.len() > STDERR_LIMIT,
                "captureIncomplete": output.capture_incomplete,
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

fn check_output(
    script: &LoadedRoutineScript,
    input: Option<&Value>,
) -> Result<GroupOutput, &'static str> {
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
    capture(isolated_command(&path, &root), input)
}

pub(super) fn capture(
    mut command: Command,
    input: Option<&Value>,
) -> Result<GroupOutput, &'static str> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_process_group(&mut command);
    let mut child = command.spawn().map_err(|_| "spawn_failed")?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        use std::io::Write;
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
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
        .envs(
            crate::utils::home_path::env_first_login_identity()
                .into_iter()
                .flatten(),
        );
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    command
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use super::{isolated_command, run_check};
    use crate::config::{TestEnvVarGuard, test_env_lock};
    use crate::services::routines::RoutineScriptLoader;

    #[test]
    fn a_routine_check_receives_the_server_login_identity_or_the_os_one() {
        let _lock = test_env_lock::acquire_shared_test_env_lock();
        let _user = TestEnvVarGuard::capture_after_shared_test_env_lock("USER");
        let _logname = TestEnvVarGuard::capture_after_shared_test_env_lock("LOGNAME");
        let cwd = tempfile::tempdir().unwrap();
        let os_user = r#"os=$(/usr/bin/id -un); test "$USER" = "$os" && test "$LOGNAME" = "$os""#;
        let server = r#"test "$USER" = server-user && test "$LOGNAME" = server-logname"#;
        for (identity, check) in [
            (Some(("server-user", "server-logname")), server),
            (None, os_user),
        ] {
            unsafe {
                match identity {
                    Some((user, logname)) => {
                        std::env::set_var("USER", user);
                        std::env::set_var("LOGNAME", logname);
                    }
                    None => {
                        std::env::remove_var("USER");
                        std::env::remove_var("LOGNAME");
                    }
                }
            }
            let shell = std::path::Path::new("/bin/sh");
            let mut command = isolated_command(shell, cwd.path());
            assert!(command.args(["-c", check]).status().unwrap().success());
        }
    }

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
        let result = run_check(&loaded, None);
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
