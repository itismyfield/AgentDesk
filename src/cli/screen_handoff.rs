use super::client::LocalPostError;
use crate::services::process::{configure_child_process_group, output_within};
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const WAITING: &str = "handoff.command.done";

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
        help = "Instead of --tried and --blocked: payment, verification, captcha or trust (try autofill-login first for logins)"
    )]
    human_only: Option<String>,
    #[arg(long, help = "Unique part of the window title")]
    title: Option<String>,
    #[arg(long, help = "Exact window number")]
    window_id: Option<u64>,
    #[arg(
        long,
        requires = "channel",
        help = "Required for browser cards unless --ego-space is set. Verified before posting and when opened"
    )]
    expect_text: Option<String>,
    #[arg(
        long,
        requires = "channel",
        requires = "ego_tab",
        conflicts_with = "expect_text",
        help = "Exact ego lite task space name (required with --ego-tab for ego lite cards; do not call task.handOff() first)"
    )]
    ego_space: Option<String>,
    #[arg(
        long,
        requires = "ego_space",
        help = "Page label in that task space, such as p1"
    )]
    ego_tab: Option<String>,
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
        allow_hyphen_values = true,
        help = "Close the handoff this agent opened when it is no longer needed. Does not resume the agent"
    )]
    close: Option<String>,
    #[arg(long, default_value = "요청한 작업을 이어서 진행해 주세요.")]
    resume_prompt: String,
}

#[derive(Debug, thiserror::Error)]
enum DriverError {
    #[error("화면 조작 프로그램이 꺼져 있어요. CuaDriver를 켠 뒤 다시 시도해 주세요.")]
    Stopped,
    #[error("화면 조작 프로그램(cua-driver)을 찾지 못했어요. 설치 여부를 확인해 주세요.")]
    Missing,
    #[error("화면 조작 프로그램에 필요한 권한이 없어요. 실행 및 화면 접근 권한을 확인해 주세요.")]
    Permission,
    #[error("화면 조작 프로그램의 응답 시간이 초과됐어요. 잠시 후 다시 시도해 주세요.")]
    Timeout,
    #[error("화면 조작 프로그램에서 창 목록을 읽지 못했어요.")]
    Failed,
}

impl From<io::Error> for DriverError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::PermissionDenied => Self::Permission,
            io::ErrorKind::TimedOut => Self::Timeout,
            _ => Self::Failed,
        }
    }
}

fn driver_error(output: &std::process::Output) -> DriverError {
    let message = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .to_ascii_lowercase()
    .replace(['_', '-'], " ");
    let mentions = |words: &[&str]| words.iter().any(|word| message.contains(word));
    if mentions(&[
        "permission denied",
        "permission required",
        "permissions required",
        "missing permission",
        "access denied",
        "not permitted",
        "not authorized",
        "not granted",
    ]) {
        DriverError::Permission
    } else if mentions(&["timed out", "timeout"]) {
        DriverError::Timeout
    } else if mentions(&["not running", "connection refused", "daemon unavailable"]) {
        DriverError::Stopped
    } else {
        DriverError::Failed
    }
}

#[cfg(target_os = "macos")]
fn start_driver() -> Result<(), DriverError> {
    let mut open = Command::new("/usr/bin/open");
    open.args(["-g", "-a", "CuaDriver", "--args", "serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child_process_group(&mut open);
    let result = output_within(open.spawn()?, Duration::from_secs(4), "open CuaDriver")?;
    if !result.status.success() {
        return Err(DriverError::Stopped);
    }
    std::thread::sleep(Duration::from_secs(3));
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn start_driver() -> Result<(), DriverError> {
    Err(DriverError::Stopped)
}

fn window_rows(mut reply: Value) -> Option<Vec<Value>> {
    for field in ["structuredContent", "windows"] {
        if reply["isError"] == true || reply["ok"] == false || !reply["error"].is_null() {
            return None;
        }
        if let Some(body) = reply.get_mut(field) {
            reply = body.take();
        }
    }
    match reply {
        Value::Array(rows) => Some(rows),
        _ => None,
    }
}

fn windows(driver: Option<&Path>, filter: &Value) -> Result<Vec<Value>, DriverError> {
    use std::io::Write;
    let mut cmd = Command::new(driver.ok_or(DriverError::Missing)?);
    cmd.args(["call", "list_windows"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_process_group(&mut cmd);
    let mut child = cmd.spawn()?;
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(filter.to_string().as_bytes());
    }
    let out = output_within(child, Duration::from_secs(4), "list_windows")?;
    if !out.status.success() {
        return Err(driver_error(&out));
    }
    serde_json::from_slice(&out.stdout)
        .ok()
        .and_then(window_rows)
        .ok_or_else(|| driver_error(&out))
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
window=$(<"$0.go")
/usr/bin/mkfifo -m 600 "$0.done" || exit 1
/bin/mv "$0.go" "$0.started" || exit 1
trap : INT
(
{}
)
answer=
[[ -p "$0.done" ]] && exec 3<>"$0.done" && read -r -u 3 answer
/bin/rm -f -- "$0" "$0.started" "$0.done"
/bin/rmdir -- "${{0:h}}" 2>/dev/null
[[ "$answer" == close && "$window" == <-> ]] || exit 0
/usr/bin/nohup /bin/zsh -fc 'sleep 2; exec /usr/bin/osascript -e "tell application \"Terminal\"
set mine to window id $1
if (count of tabs of mine) is 1 and not (busy of tab 1 of mine) then close mine saving no
end tell"' close "$window" </dev/null >/dev/null 2>&1 &!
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

fn window_choices<'a>(message: &str, windows: impl Iterator<Item = (i32, u64, &'a str)>) -> String {
    use std::fmt::Write;
    let mut result = message.to_owned();
    for (_, id, title) in windows {
        let _ = write!(result, "\n  --window-id {id}  {title:?}");
    }
    result
}

fn choose(
    rows: &[Value],
    args: &Args,
    title: Option<&str>,
) -> Result<Option<(i32, u64, bool)>, String> {
    let candidates = rows.iter().filter_map(|row| {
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
        Some((pid, id, row))
    });
    let matching = candidates.clone().filter(|(_, id, row)| {
        let name = row["title"].as_str().unwrap_or_default();
        args.window_id == Some(*id)
            || title.is_some_and(|text| !text.trim().is_empty() && name.contains(text))
    });
    let mut found = matching.clone();
    if let Some((pid, id, row)) = found.next() {
        if found.next().is_none() {
            let browser = crate::server::routes::desktop_handoff::is_browser_window(row, None);
            return Ok(Some((pid, id, browser)));
        }
        let message = "일치하는 창이 여럿이에요. --window-id로 골라 주세요.";
        return Err(if args.title.is_some() {
            window_choices(
                message,
                matching.map(|(pid, id, row)| (pid, id, row["title"].as_str().unwrap_or_default())),
            )
        } else {
            message.into()
        });
    }
    if args.title.is_none() {
        return Ok(None);
    }
    if candidates.clone().next().is_none() {
        return Err("선택할 수 있는 열린 창이 없어요. 창을 연 뒤 다시 시도해 주세요.".into());
    }
    Err(window_choices(
        "제목과 일치하는 창이 없어요. 열린 창 중 하나를 --window-id로 골라 주세요.",
        candidates.map(|(pid, id, row)| (pid, id, row["title"].as_str().unwrap_or_default())),
    ))
}

fn select(
    args: &Args,
    driver: Option<&Path>,
    start: impl FnOnce() -> Result<(), DriverError>,
) -> Result<(i32, u64, Option<tempfile::TempDir>), String> {
    let mut launched = args
        .dir
        .as_deref()
        .zip(args.command.as_deref())
        .map(|(dir, command)| terminal(dir, command))
        .transpose()?;
    let title = launched
        .as_ref()
        .map(|(_, tag)| tag.as_str())
        .or(args.title.as_deref());
    let filter = if launched.is_some() {
        json!({"app":"com.apple.Terminal"})
    } else {
        json!({})
    };
    let list = || windows(driver, &filter);
    let mut start = Some(start);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let mut reply = list();
        if matches!(reply, Err(DriverError::Stopped))
            && let Some(launch) = start.take()
        {
            reply = launch().and_then(|()| list());
        }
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
            .and_then(window_rows)
            .ok_or(error)
        });
        let rows = reply.map_err(|e| e.to_string())?;
        if let Some((pid, window, browser)) = choose(&rows, args, title)? {
            let missing_browser_target = args
                .expect_text
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
                && args
                    .ego_space
                    .as_deref()
                    .is_none_or(|name| name.trim().is_empty());
            if args.channel.is_some() && browser && missing_browser_target {
                return Err(crate::server::routes::desktop_handoff::BROWSER_TARGET_REQUIRED.into());
            }
            let mut terminal = None;
            if let Some((temp, _)) = launched.take() {
                let ready = temp.path().join("handoff.command.ready");
                std::fs::write(&ready, window.to_string()).map_err(|e| e.to_string())?;
                std::fs::rename(ready, temp.path().join("handoff.command.go"))
                    .map_err(|e| e.to_string())?;
                while !temp.path().join("handoff.command.started").exists() {
                    if Instant::now() >= until {
                        return Err("Terminal did not start the command".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                terminal = Some(temp);
            }
            return Ok((pid, window, terminal));
        }
        if launched.is_none() || Instant::now() >= until {
            return Err("창을 찾지 못했으니 열린 창의 제목(--title)이나 번호(--window-id)를 다시 입력해 주세요.".into());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

type Sent = Result<(u16, Value), LocalPostError>;

fn send(path: &str, body: &Value) -> Sent {
    super::client::post_json_local_at(&super::client::api_base(), path, body)
}

fn hand_over_terminal(terminal: tempfile::TempDir, sent: &Sent) {
    let refused = match sent {
        Ok((200..300, _)) => {
            let _ = terminal.keep();
            return;
        }
        Ok(_) | Err(LocalPostError::NotLoopback | LocalPostError::Redirect(_)) => true,
        Err(LocalPostError::Transport(_) | LocalPostError::Body(_)) => false,
    };
    crate::server::routes::desktop_handoff::release_terminal(
        &terminal.path().join(WAITING),
        refused,
    );
}

fn report(sent: Sent) -> Result<(), String> {
    let (status, reply) =
        sent.map_err(|_| "로컬 서버의 응답을 받지 못했어요. 채널을 확인해 주세요.")?;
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
        return report(send(
            "/api/handoffs/close",
            &json!({"agent_id":args.agent,"id":id}),
        ));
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
    let driver = crate::services::platform::binary_resolver::desktop_driver_path();
    let (pid, window, terminal) = select(&args, driver.as_deref(), start_driver)?;
    let mut body = json!({"agent_id":args.agent,"channel_id":args.channel,"task":args.task,
        "tried":args.tried,"blocked":args.blocked,"human_only":args.human_only,
        "pid":pid,"window_id":window,"terminal":terminal.as_ref().map(|dir| dir.path().join(WAITING)),"no_thumbnail":args.no_thumbnail,"resume_prompt":args.resume_prompt});
    if let Some(text) = args.expect_text {
        body["expect_text"] = Value::String(text);
    }
    if let Some(name) = args.ego_space {
        body["space"] = json!({"name":name,"tab":args.ego_tab});
    }
    let sent = send("/api/handoffs", &body);
    if let Some(terminal) = terminal {
        hand_over_terminal(terminal, &sent);
    }
    report(sent)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use clap::Parser;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    fn select_window(driver: &Path, flag: &str, value: &str) -> Result<(i32, u64), String> {
        let Cli { args } =
            Cli::try_parse_from(["screen-handoff", "--agent", "test", flag, value]).unwrap();
        select(&args, Some(driver), || {
            Command::new(driver)
                .arg("serve")
                .status()?
                .success()
                .then_some(())
                .ok_or(DriverError::Stopped)
        })
        .map(|(pid, window, _)| (pid, window))
    }

    fn fake_driver(dir: &Path, script: &str) -> PathBuf {
        let bin = dir.join("cua-driver");
        std::fs::write(&bin, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        bin
    }

    #[test]
    fn stopped_driver_recovers_but_permission_denial_stays_private() {
        let dir = tempfile::tempdir().unwrap();
        let driver = fake_driver(
            dir.path(),
            r#"
if [ "$1" = serve ]; then : > "$0.running"; exit 0; fi
if [ ! -f "$0.running" ]; then
    echo 'Cua Driver daemon is not running on /private/socket. Start it with: cua-driver permissions grant'
    exit 1
fi
echo '{"structuredContent":{"windows":[{"window_id":41,"pid":7,"title":"새 탭"}]}}'
"#,
        );
        assert_eq!(select_window(&driver, "--title", "새 탭"), Ok((7, 41)));

        let stopped = tempfile::tempdir().unwrap();
        let driver = fake_driver(
            stopped.path(),
            r#"
if [ "$1" = serve ]; then exit 0; fi
echo 'Cua Driver daemon is not running on /private/socket.' >&2
exit 1
"#,
        );
        let error = select_window(&driver, "--window-id", "41").unwrap_err();
        assert!(error.contains("꺼져") && !error.contains("private"));

        let denied = tempfile::tempdir().unwrap();
        let driver = fake_driver(
            denied.path(),
            r#"
if [ "$1" = serve ]; then : > "$0.running"; exit 0; fi
echo 'Permission denied: /private/socket' >&2
exit 1
"#,
        );
        let error = select_window(&driver, "--title", "새 탭").unwrap_err();
        assert!(error.contains("권한") && !error.contains("private"));
        assert!(!denied.path().join("cua-driver.running").exists());
    }

    #[test]
    fn failed_request_never_leaves_the_terminal_waiting() {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let lost = || Err(LocalPostError::Transport("timed out".into()));
        for (sent, answer) in [
            (Ok((503, json!({}))), Some("close\n")),
            (lost(), Some("stay\n")),
            (Ok((201, json!({}))), None),
        ] {
            let terminal = tempfile::tempdir().unwrap();
            let dir = terminal.path().to_path_buf();
            let made = Command::new("mkfifo").arg(dir.join(WAITING)).status();
            assert!(made.unwrap().success());
            let mut options = std::fs::OpenOptions::new();
            options
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK);
            let mut shell = options.open(dir.join(WAITING)).unwrap();
            hand_over_terminal(terminal, &sent);
            let mut word = [0; 16];
            let read = shell.read(&mut word).ok();
            let read = read.map(|size| std::str::from_utf8(&word[..size]).unwrap());
            assert_eq!(read, answer);
            assert_eq!(dir.exists(), answer.is_none());
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn title_miss_and_ambiguity_offer_selectable_window_ids() {
        let dir = tempfile::tempdir().unwrap();
        let driver = fake_driver(
            dir.path(),
            r#"
echo '{"windows":[{"window_id":41,"pid":7,"title":"새 탭"},
                  {"window_id":53,"pid":9,"title":"새 문서"},
                  {"window_id":64,"pid":9,"title":"본문"},
                  {"window_id":68,"pid":7,"title":"비공개","kind":"passive_popup"}]}'
"#,
        );
        for title in ["페이지 제목", "새"] {
            let error = select_window(&driver, "--title", title).unwrap_err();
            assert!(
                error.contains("--window-id") && error.contains("41") && error.contains("새 탭")
            );
            assert!(error.contains("53") && error.contains("새 문서"));
            assert_eq!(error.contains("본문"), title == "페이지 제목");
            assert!(!error.contains("비공개"));
        }
        assert_eq!(select_window(&driver, "--window-id", "53"), Ok((9, 53)));
        let error = select_window(&driver, "--window-id", "68").unwrap_err();
        assert!(!error.contains("새 탭") && !error.contains("본문"));
    }

    #[test]
    fn browser_window_card_requires_expect_text_or_ego_space() {
        let dir = tempfile::tempdir().unwrap();
        let driver = fake_driver(
            dir.path(),
            r#"
echo '{"windows":[
  {"window_id":11,"pid":101,"title":"로그인","bundle_id":"com.apple.Safari"},
  {"window_id":12,"pid":102,"title":"예약","app":"ego lite"},
  {"window_id":13,"pid":103,"title":"결제","app_name":"Google Chrome"},
  {"window_id":14,"pid":104,"title":"Safari - zsh","bundle_id":"com.apple.Terminal","app":"Terminal"},
  {"window_id":15,"pid":105,"title":"메모","app":"Obsidian","bundle_id":"md.obsidian"}
]}'
"#,
        );
        let run_select = |extra: &[&str]| {
            let mut argv = vec!["screen-handoff", "--agent", "test"];
            argv.extend_from_slice(extra);
            let Cli { args } = Cli::try_parse_from(argv).unwrap();
            select(&args, Some(&driver), || Ok(())).map(|(pid, window, _)| (pid, window))
        };
        for (wid, expected) in [
            ("11", Err("--expect-text")),
            ("12", Err("--ego-space")),
            ("13", Err("--expect-text")),
            ("14", Ok((104, 14))),
            ("15", Ok((105, 15))),
        ] {
            let result = run_select(&["--channel", "42", "--task", "확인", "--window-id", wid]);
            match expected {
                Ok(target) => assert_eq!(result, Ok(target), "window {wid}"),
                Err(needle) => {
                    let error = result.unwrap_err();
                    assert!(error.contains(needle), "window {wid}: {error}");
                }
            }
        }
        assert_eq!(
            run_select(&[
                "--channel",
                "42",
                "--task",
                "확인",
                "--window-id",
                "11",
                "--expect-text",
                "본인 확인",
            ]),
            Ok((101, 11))
        );
        assert_eq!(
            run_select(&[
                "--channel",
                "42",
                "--task",
                "확인",
                "--window-id",
                "12",
                "--ego-space",
                "trip",
                "--ego-tab",
                "p1",
            ]),
            Ok((102, 12))
        );
        assert_eq!(run_select(&["--window-id", "11"]), Ok((101, 11)));
    }
}
