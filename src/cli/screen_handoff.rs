use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("window").required(true).args(["title", "window_id", "dir", "close"])))]
pub(crate) struct Args {
    #[arg(long, visible_alias = "agent-id", help = "Agent to resume")]
    agent: String,
    #[arg(
        long,
        requires = "task",
        visible_alias = "channel-id",
        help = "Post the card here. Omit for a link only"
    )]
    channel: Option<String>,
    #[arg(long, help = "Public task, one or two lines")]
    task: Option<String>,
    #[arg(long, help = "What you tried before requesting help")]
    tried: Option<String>,
    #[arg(long, help = "Public reason you could not continue, one line")]
    blocked: Option<String>,
    #[arg(
        long,
        help = "Instead of --tried and --blocked: payment, verification (a code sent to the phone or an approval on the phone), captcha or trust. Try the autofill-login skill first for logins and terms"
    )]
    human_only: Option<String>,
    #[arg(long, help = "Unique part of the window title")]
    title: Option<String>,
    #[arg(long, help = "Exact window number")]
    window_id: Option<u64>,
    #[arg(
        long,
        requires = "channel",
        help = "Only post if this text appears in the active view. Use a unique phrase from the page. In ego lite, first bring the workspace forward with task.handOff()"
    )]
    expect_text: Option<String>,
    #[arg(long, requires = "command", help = "Start macOS Terminal here")]
    dir: Option<PathBuf>,
    #[arg(
        long,
        requires = "dir",
        help = "Shell command for the new Terminal window"
    )]
    command: Option<String>,
    #[arg(
        long,
        help = "Hide the preview only while one-time codes or card numbers are visible"
    )]
    no_thumbnail: bool,
    #[arg(
        long,
        value_name = "LINK_OR_CLOSE_ID",
        help = "Close the handoff this agent opened when it is no longer needed. Does not resume the agent"
    )]
    close: Option<String>,
    #[arg(long, default_value = "요청한 작업을 이어서 진행해 주세요.")]
    resume_prompt: String,
}

fn windows(filter: Value) -> Result<Value, String> {
    use crate::services::platform::binary_resolver::desktop_driver_path;
    use crate::services::process::{configure_child_process_group, wait_with_output_timeout};
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(desktop_driver_path().ok_or("cua-driver unavailable")?);
    cmd.args(["call", "list_windows"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_child_process_group(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(filter.to_string().as_bytes());
    }
    let out = wait_with_output_timeout(child, Duration::from_secs(4), "list_windows")?;
    let mut reply: Value =
        serde_json::from_slice(&out.stdout).map_err(|_| "invalid list_windows reply")?;
    if !out.status.success() || reply["isError"] == true {
        return Err("list_windows failed".into());
    }
    if let Some(body) = reply.get_mut("structuredContent") {
        return Ok(body.take());
    }
    Ok(reply)
}

#[cfg(target_os = "macos")]
fn terminal(dir: &std::path::Path, command: &str) -> Result<(tempfile::TempDir, String), String> {
    use crate::services::process::shell_escape;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let open = || -> std::io::Result<_> {
        let dir = dir.canonicalize()?;
        let dir = dir
            .to_str()
            .filter(|_| dir.is_dir())
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let temp = tempfile::tempdir()?;
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let script = temp.path().join("handoff.command");
        let source = format!(
            r#"#!/bin/zsh -f
cd -- {} || exit 1
printf '\033]0;{}\007'
while [[ -f "$0" && ! -f "$0.go" ]]; do sleep 0.1; done
[[ -f "$0.go" ]] || exit 1
/bin/mv "$0.go" "$0.started" || exit 1
{}
"#,
            shell_escape(dir),
            tag,
            command
        );
        fs::write(&script, source)?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let status = std::process::Command::new("/usr/bin/open")
            .args(["-g", "-a", "Terminal"])
            .arg(script)
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("Terminal did not open"));
        }
        Ok((temp, tag))
    };
    open().map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn terminal(_: &std::path::Path, _: &str) -> Result<(tempfile::TempDir, String), String> {
    Err("Terminal requires macOS".into())
}

fn select(args: &Args) -> Result<(i32, u64), String> {
    let launched = args
        .dir
        .as_deref()
        .zip(args.command.as_deref())
        .map(|(dir, command)| terminal(dir, command))
        .transpose()?;
    let title = launched
        .as_ref()
        .map(|(_, tag)| tag.as_str())
        .or(args.title.as_deref());
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let reply = windows(if launched.is_some() {
            json!({"app":"com.apple.Terminal"})
        } else {
            json!({})
        });
        #[cfg(target_os = "macos")]
        let reply = reply.or_else(|error| {
            if args.channel.is_none() {
                return Err(error);
            }
            crate::server::routes::desktop_handoff::window_list(
                launched.is_some(),
                title.is_some(),
                None,
                0,
            )
            .ok_or(error)
        });
        let reply = reply?;
        let rows = reply
            .get("windows")
            .unwrap_or(&reply)
            .as_array()
            .ok_or("missing windows")?;
        let mut found = rows.iter().filter_map(|row| {
            let id = row["window_id"].as_u64()?;
            let pid = i32::try_from(row["pid"].as_i64()?).ok()?;
            if pid <= 0
                || id == 0
                || matches!(
                    row["kind"].as_str(),
                    Some("window_sharing_indicator" | "passive_popup")
                )
            {
                return None;
            }
            (args.window_id == Some(id)
                || title.is_some_and(|text| {
                    !text.trim().is_empty()
                        && row["title"].as_str().is_some_and(|t| t.contains(text))
                }))
            .then_some((pid, id))
        });
        if let Some(window) = found.next() {
            if found.next().is_some() {
                return Err("일치하는 창이 여럿이에요. --window-id로 골라 주세요.".into());
            }
            if let Some((temp, _)) = &launched {
                std::fs::write(temp.path().join("handoff.command.go"), [])
                    .map_err(|e| e.to_string())?;
                while !temp.path().join("handoff.command.started").exists() {
                    if Instant::now() >= until {
                        return Err("Terminal did not start the command".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            return Ok(window);
        }
        if launched.is_none() || Instant::now() >= until {
            return Err("창을 찾지 못했으니 열린 창의 제목(--title)이나 번호(--window-id)를 다시 입력해 주세요.".into());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn post(path: &str, body: &Value) -> Result<(), String> {
    let (status, reply) = super::client::post_json_local_at(&super::client::api_base(), path, body)
        .map_err(|_| "로컬 서버의 응답을 받지 못했어요. 채널을 확인해 주세요.")?;
    if !(200..300).contains(&status) {
        return Err(reply["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| super::utils::reply_error(&reply, "screen-handoff", status)));
    }
    super::client::print_json(&reply);
    Ok(())
}

pub(super) fn run(args: Args) -> Result<(), String> {
    if let Some(link) = &args.close {
        let id = link.rsplit('/').next();
        return post(
            "/api/handoffs/close",
            &json!({"agent_id":args.agent,"id":id}),
        );
    }
    if args.channel.is_some() && args.task.as_ref().is_none_or(|s| s.trim().is_empty()) {
        return Err("--channel requires --task".into());
    }
    crate::server::routes::desktop_handoff::handoff_reason(
        args.tried.as_deref(),
        args.blocked.as_deref(),
        args.human_only.as_deref(),
    )
    .map_err(|why| format!("--tried, --blocked / --human-only: {why}"))?;
    let (pid, window) = select(&args)?;
    let mut body = json!({"agent_id":args.agent,"channel_id":args.channel,"task":args.task,
        "tried":args.tried,"blocked":args.blocked,"human_only":args.human_only,
        "pid":pid,"window_id":window,"no_thumbnail":args.no_thumbnail,"resume_prompt":args.resume_prompt});
    if let Some(text) = args.expect_text {
        body["expect_text"] = Value::String(text);
    }
    post("/api/handoffs", &body)
}
