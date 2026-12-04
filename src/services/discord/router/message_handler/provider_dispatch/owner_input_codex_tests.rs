//! The owner's busy Codex tmux branch from `provider_dispatch::execute`: a real pane drawing a
//! captured busy Codex screen under a traced tmux, the owner's actor, and the pane's own record.
use super::tests::{AUTHOR, NAME, PROMPT, Rig};
use super::*;
use crate::services::claude_tui::input::submission::tests::wait;
use crate::services::provider::ProviderKind;
use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
use std::fs;
use std::path::Path;

const ROWS: usize = 40;

fn fixture(name: &str) -> String {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    fs::read_to_string(dir.join(name)).unwrap()
}

/// As `codex_renderer`, with the pane's process started in `dir` when given.
pub(super) fn codex_renderer_in(
    f: &Fixture,
    name: &str,
    idle: bool,
    dir: Option<&Path>,
) -> std::path::PathBuf {
    let root = f.root.path().join(name);
    let script = f.root.path().join("codex-busy-renderer.py");
    let width = write_codex_renderer(&root, &script, idle);
    let command = format!("python3 '{}' '{}'", script.display(), root.display());
    let height = ROWS.to_string();
    let mut session = vec!["new-session", "-d", "-P", "-F", "#{pane_id}", "-s", name];
    let dir = dir.map(|dir| dir.display().to_string());
    if let Some(dir) = dir.as_deref() {
        session.extend(["-c", dir]);
    }
    session.extend(["-x", width, "-y", &height, &command]);
    let pane = f.tmux(&session);
    f.tmux(&["set-window-option", "-t", &pane, "window-size", "manual"]);
    f.tmux(&["resize-window", "-t", &pane, "-x", width, "-y", &height]);
    wait("codex-renderer", || root.join("ready").exists());
    wait("codex-renderer-capture", || {
        f.tmux(&["capture-pane", "-p", "-t", &pane])
            .contains("Ask Codex")
    });
    root
}

fn write_codex_renderer(root: &Path, script: &Path, idle: bool) -> &'static str {
    fs::create_dir(root).unwrap();
    // An idle pane is a captured idle Codex composer at 80 columns, drawn at the pane's bottom.
    let (shown, width) = if idle {
        let idle = Path::new(crate::runtime_layout::REPO_ROOT)
            .join("tests/fixtures/tui_input/codex-status-sol-80-idle.ansi");
        let pad = "\n".repeat(ROWS);
        (pad + &fs::read_to_string(idle).unwrap(), "80")
    } else {
        (fixture("busy_empty.ansi"), "160")
    };
    let lines: Vec<&str> = shown.lines().collect();
    let rows = &lines[lines.len() - ROWS..];
    let plain = |row: &str| crate::services::codex_tui::input::strip_ansi_escape_sequences(row);
    let prompt = rows.iter().rposition(|row| plain(row).starts_with('›'));
    fs::write(root.join("screen"), rows.join("\n")).unwrap();
    fs::write(root.join("prompt-row"), prompt.unwrap().to_string()).unwrap();
    let rollout: String = fixture("model_turn.jsonl")
        .lines()
        .take(11)
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(root.join("transcript"), rollout).unwrap();
    fs::write(
        script,
        r#"import os, pathlib, signal, sys, tty
signal.alarm(int(sys.argv[2]) if len(sys.argv) > 2 else 600)
tty.setraw(0)
root = pathlib.Path(sys.argv[1])
rows = (root / 'screen').read_text().split('\n')
at = int((root / 'prompt-row').read_text())
def render(draft):
    shown = list(rows)
    if draft: shown[at] = '› ' + draft
    out = '\x1b[?2004h\x1b[2J' + ''.join('\x1b[%d;1H%s' % (i + 1, row) for i, row in enumerate(shown))
    os.write(1, (out + '\x1b[%d;%dH' % (at + 1, 3 + len(draft))).encode())
def event(name):
    with (root / 'events').open('a') as out: out.write(name + '\n')
render('')
(root / 'ready').write_text('ready')
pending = b''
while True:
    pending += os.read(0, 65536)
    if pending.startswith(b'\x1b[200~') and b'\x1b[201~' in pending:
        body, pending = pending[6:].split(b'\x1b[201~', 1)
        (root / 'body').write_bytes(body); event('paste')
        render(body.decode().split('\n')[0])
    if b'\r' in pending:
        event('Enter'); render(''); pending = b''
"#,
    )
    .unwrap();
    width
}

#[tokio::test]
async fn codex_renderer_exits_after_test_parent_is_killed() {
    use crate::services::process::{configure_child_process_group, wait_with_output_timeout};
    use crate::test_support::wait::{await_within, poll_within};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, BufReader};

    struct KillTmux(Command);
    impl Drop for KillTmux {
        fn drop(&mut self) {
            if let Ok(child) = self.0.spawn() {
                let _ = wait_with_output_timeout(child, Duration::from_secs(2), "tmux cleanup");
            }
        }
    }

    let lifetime = Duration::from_secs(5);
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let socket = temp.path().join("tmux.sock");
    let root = temp.path().join("renderer");
    let script = temp.path().join("codex-busy-renderer.py");
    let width = write_codex_renderer(&root, &script, false);
    let tmux = {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|path| path.join("tmux"))
            .find(|path| path.is_file())
            .expect("real tmux required")
    };
    let mut cleanup = Command::new(&tmux);
    configure_child_process_group(&mut cleanup);
    cleanup
        .arg("-S")
        .arg(&socket)
        .arg("kill-server")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _cleanup = KillTmux(cleanup);
    // Report the pane PID after tmux starts, then keep this test process alive on its stdin pipe.
    let mut launcher = tokio::process::Command::new("sh");
    launcher
        .args([
            "-c",
            r#"pid=$("$@") || exit; printf '%s\n' "$pid"; read -r unused"#,
            "renderer-parent",
        ])
        .arg(tmux)
        .arg("-S")
        .arg(&socket)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_pid}",
        ])
        .args(["-x", width, "-y", &ROWS.to_string(), "python3"])
        .arg(&script)
        .arg(&root)
        .arg(lifetime.as_secs().to_string())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    // Allow time for the renderer to start and for tmux to reap it after the alarm.
    let exit_deadline = Instant::now() + lifetime + Duration::from_secs(5);
    let mut parent = launcher.spawn().unwrap();
    let mut stdout = BufReader::new(parent.stdout.take().unwrap());
    let mut line = String::new();
    await_within(stdout.read_line(&mut line), lifetime)
        .await
        .unwrap();
    let pid: libc::pid_t = line.trim().parse().expect("renderer pane PID");
    assert!(pid > 0);
    let ready = root.join("ready");
    poll_within(
        async || ready.exists().then_some(()).ok_or("no ready marker".into()),
        lifetime,
        "Codex renderer readiness",
    )
    .await
    .unwrap();
    // A zero signal probes this positive PID without delivering a signal.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "renderer must be alive");
    parent.start_kill().unwrap();
    let status = await_within(parent.wait(), lifetime).await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    poll_within(
        async || {
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return Ok(());
            }
            Err(format!("Codex renderer PID {pid} survived its test parent"))
        },
        exit_deadline.saturating_duration_since(Instant::now()),
        "Codex renderer exit",
    )
    .await
    .unwrap();
}

impl Rig {
    fn codex(&self) -> Result<(), String> {
        self.dispatch(ProviderKind::Codex, target::Phase::Busy, &self.transcript())
    }

    fn frame(&self) -> String {
        busy_inject::frame("discord", AUTHOR, NAME, &self.nonce, PROMPT)
    }
}
