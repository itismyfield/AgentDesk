#![cfg(unix)]

use super::*;
use crate::config::TestEnvVarGuard as Env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const EXIT_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Fixture {
    _env: [Env; 4],
    pub root: tempfile::TempDir,
    pub real: PathBuf,
    pub socket: String,
    _lock: Option<crate::config::test_env_lock::SharedTestEnvLockGuard>,
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn write_receiver(root: &Path) {
    std::fs::write(
        root.join("receiver.py"),
        r#"import os, pathlib, signal, sys, tty
signal.alarm(int(sys.argv[3]) if len(sys.argv) > 3 else 600)
tty.setraw(0)
root = pathlib.Path(sys.argv[1])
screen = (root / 'screen').read_bytes().decode() if (root / 'screen').exists() else sys.argv[2] + '\r\n'
os.write(1, ('\x1b[?2004h\x1b[2J\x1b[H' + screen).encode())
(root / 'ready').write_text('ready')
while True:
    with (root / 'received').open('ab') as f:
        f.write(os.read(0, 65536))
"#,
    )
    .unwrap();
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self::with_lock(Some(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        ))
    }

    pub fn after_shared_test_env_lock() -> Self {
        Self::with_lock(None)
    }

    fn with_lock(lock: Option<crate::config::test_env_lock::SharedTestEnvLockGuard>) -> Self {
        let root = tempfile::Builder::new()
            .prefix("cgb2-")
            .tempdir_in("/tmp")
            .unwrap();
        Self::with_root(root, lock)
    }

    fn with_root(
        root: tempfile::TempDir,
        lock: Option<crate::config::test_env_lock::SharedTestEnvLockGuard>,
    ) -> Self {
        let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|p| p.join("tmux"))
            .find(|p| p.is_file())
            .expect("real tmux required");
        let socket = format!("cgb2-{}", std::process::id());
        let config = root.path().join("tmux.conf");
        // The last pane can close after the test process is killed. Let tmux unlink
        // its socket, with a deadline for cases that deliberately retain a dead pane.
        std::fs::write(
            &config,
            r#"set-option -s exit-empty off
set-hook -g session-closed {
    if-shell -F '#{==:#{server_sessions},0}' {
        run-shell 'rm -f -- #{q:socket_path}'
        kill-server
    }
}
run-shell -bC -d 600 {
    run-shell 'rm -f -- #{q:socket_path}'
    kill-server
}
"#,
        )
        .unwrap();
        let shim = root.path().join("tmux");
        std::fs::write(
            &shim,
            format!(
                r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = capture-pane ] && [ "$(cat {mode} 2>/dev/null)" = capture_resize ]; then
    {real} -L {socket} resize-window -t =capture-race: -x 80 -y 24
  fi
done
exec {real} -L {socket} -f {config} "$@"
"#,
                mode = quoted(&root.path().join("mode")),
                real = quoted(&real),
                config = quoted(&config),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700)).unwrap();
        write_receiver(root.path());
        let env = [
            Env::prepend_path_after_shared_test_env_lock(root.path()),
            Env::set_path_after_shared_test_env_lock("TMUX_TMPDIR", root.path()),
            Env::capture_after_shared_test_env_lock("TMUX"),
            Env::capture_after_shared_test_env_lock("TMUX_PANE"),
        ];
        // Host admission must observe the fixture socket, even in an attached tmux lane.
        unsafe {
            std::env::remove_var("TMUX");
            std::env::remove_var("TMUX_PANE");
        }
        Self {
            _lock: lock,
            root,
            _env: env,
            real,
            socket,
        }
    }

    /// Run fixture commands before the shim forwards the original tmux arguments.
    pub fn prepend_shim_commands(&self, commands: &str) {
        const SHEBANG: &str = "#!/bin/sh\n";
        let path = self.root.path().join("tmux");
        let script = std::fs::read_to_string(&path).unwrap();
        let body = script.strip_prefix(SHEBANG).expect("fixture tmux shim");
        std::fs::write(path, format!("{SHEBANG}{commands}\n{body}")).unwrap();
    }

    fn command(&self, socket: &str) -> Command {
        let mut command = Command::new(&self.real);
        command
            .args(["-L", socket, "-f"])
            .arg(self.root.path().join("tmux.conf"))
            .env("TMUX_TMPDIR", self.root.path())
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        command
    }

    pub fn tmux(&self, args: &[&str]) -> String {
        let mut command = self.command(&self.socket);
        if args.first() == Some(&"new-session") {
            let identity = crate::services::session_identity_metadata::runtime_identity(
                "managed-transport-fixture",
            )
            .unwrap();
            command
                .args([
                    "new-session",
                    "-e",
                    &identity.environment_assignment().unwrap(),
                ])
                .args(&args[1..]);
        } else {
            command.args(args);
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "tmux {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub fn receiver(&self, label: &str) -> String {
        let dir = self.root.path().join(label);
        std::fs::create_dir(&dir).unwrap();
        format!(
            "exec python3 {} {} {label}",
            quoted(&self.root.path().join("receiver.py")),
            quoted(&dir)
        )
    }

    pub(crate) fn session(&self, name: &str) -> String {
        self.session_with_screen(name, &format!("{name}\r\n"))
    }

    pub fn session_with_screen(&self, name: &str, screen: &str) -> String {
        let command = self.receiver(name);
        std::fs::write(self.root.path().join(name).join("screen"), screen).unwrap();
        let pane = self.tmux(&[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            name,
            "-x",
            "160",
            "-y",
            "40",
            &command,
        ]);
        self.tmux(&["set-window-option", "-t", &pane, "window-size", "manual"]);
        self.wait_ready(name);
        wait_until(|| {
            self.tmux(&["capture-pane", "-p", "-t", &pane])
                .contains(screen.lines().next().unwrap().trim_end())
        });
        pane
    }

    pub(crate) fn wait_ready(&self, label: &str) {
        wait_until(|| self.root.path().join(label).join("ready").exists());
    }

    pub(crate) fn count(&self, label: &str) -> usize {
        self.received(label).iter().filter(|b| **b == b'\r').count()
    }

    pub(crate) fn received(&self, label: &str) -> Vec<u8> {
        std::fs::read(self.root.path().join(label).join("received")).unwrap_or_default()
    }

    pub fn assert_enter(&self, label: &str, expected: usize) {
        if expected > 0 {
            wait_until(|| self.count(label) >= expected);
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(self.count(label), expected, "actual CR receipt for {label}");
    }

    fn control(&self) {
        self.session("control");
        let pinned = SubmissionTmux.pin_guarded("control").unwrap();
        assert!(pinned.capture_draft().unwrap().contains("control"));
    }

    /// `kill-server` returns before the server process exits; a client started in that gap
    /// fails with "server exited unexpectedly", so wait until the old server is gone.
    fn kill_server(&self) {
        self.reap_fixture_tmux(&self.socket).unwrap();
    }

    pub fn attach(&self, session: &str) {
        self.attach_with_target(session, session, &format!("{}-driver", self.socket));
    }

    fn attach_with_target(&self, session: &str, target: &str, driver: &str) {
        let stderr_path = self.root.path().join("attach.stderr");
        let command = format!(
            "exec env -u TMUX -u TMUX_PANE {} -N -L {} attach -t '={target}' 2>{}",
            quoted(&self.real),
            self.socket,
            quoted(&stderr_path)
        );
        // Exiting the attach client must close the driver's only pane and session.
        let started = self
            .command(driver)
            .args(["new-session", "-d", "-s", "driver", &command])
            .output()
            .unwrap();
        assert!(
            started.status.success(),
            "attach failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let state = self
                .command(driver)
                .args([
                    "-N",
                    "display-message",
                    "-p",
                    "-t",
                    "=driver:",
                    "#{pane_dead}|#{pane_dead_status}|#{pane_tty}",
                ])
                .output()
                .unwrap();
            let pane_status = String::from_utf8_lossy(&state.stdout);
            if !state.status.success() || pane_status.trim().split('|').next() != Some("0") {
                let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                let diagnostic = if stderr.trim().is_empty() {
                    format!(
                        "driver pane dead/status={:?}; {}",
                        pane_status.trim(),
                        String::from_utf8_lossy(&state.stderr).trim()
                    )
                } else {
                    stderr.trim().to_owned()
                };
                panic!("attach failed: {diagnostic}");
            }
            let tty = pane_status
                .trim()
                .split('|')
                .nth(2)
                .filter(|tty| !tty.is_empty())
                .expect("driver tty unavailable");
            if self
                .tmux(&[
                    "list-clients",
                    "-t",
                    &format!("={session}:"),
                    "-F",
                    "#{client_tty}",
                ])
                .lines()
                .any(|client| client == tty)
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "attach failed: driver did not attach before deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn server(&self, name: &str) -> Result<Option<FixtureServer>, String> {
        let uid = unsafe { libc::getuid() };
        let socket = self.root.path().join(format!("tmux-{uid}")).join(name);
        if !socket.exists() {
            return Ok(None);
        }
        let output = teardown_command(self.command(name).args([
            "-N",
            "display-message",
            "-p",
            "#{pid}",
            ";",
            "list-panes",
            "-a",
            "-F",
            "#{pane_dead} #{pane_pid}",
        ]))?;
        if !output.status.success() {
            return if socket.exists() {
                Err(format!(
                    "cannot inspect {socket:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                ))
            } else {
                Ok(None)
            };
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut lines = stdout.lines();
        let pid = parse_fixture_pid(lines.next().unwrap_or_default())?;
        let panes = lines
            .filter_map(|pane| pane.strip_prefix("0 "))
            .map(parse_fixture_pid)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(FixtureServer { socket, pid, panes }))
    }

    fn reap_fixture_tmux(&self, name: &str) -> Result<(), String> {
        let observed = self.server(name);
        if matches!(observed, Ok(None)) {
            return Ok(());
        }
        let shutdown = teardown_command(self.command(name).args(["-N", "kill-server"]));
        let server = observed
            .map_err(|err| format!("{err}; kill-server: {shutdown:?}"))?
            .expect("socket presence checked");
        let deadline = Instant::now() + EXIT_TIMEOUT;
        while let Some(pid) = server.running_pid() {
            if Instant::now() >= deadline {
                return Err(format!(
                    "PID {pid} from {:?} is still present; kill-server: {shutdown:?}",
                    server.socket
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        match std::fs::remove_file(&server.socket) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("cannot remove {:?}: {err}", server.socket)),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let errors: Vec<_> = [
            format!("{}-bad-driver", self.socket),
            format!("{}-driver", self.socket),
            self.socket.clone(),
        ]
        .iter()
        .filter_map(|name| self.reap_fixture_tmux(name).err())
        .collect();
        if !errors.is_empty() {
            if std::thread::panicking() {
                eprintln!("cgb2 fixture teardown: {}", errors.join(", "));
            } else {
                panic!("cgb2 fixture teardown: {}", errors.join(", "));
            }
        }
    }
}

fn teardown_command(command: &mut Command) -> Result<Output, String> {
    use crate::services::process::{configure_child_process_group, wait_with_output_timeout};
    configure_child_process_group(command);
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot start {command:?}: {err}"))?;
    wait_with_output_timeout(child, EXIT_TIMEOUT, "cgb2 fixture tmux")
}

fn parse_fixture_pid(value: &str) -> Result<libc::pid_t, String> {
    value
        .parse::<libc::pid_t>()
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| format!("invalid cgb2 fixture PID: {value:?}"))
}

fn fixture_pid_exists(pid: libc::pid_t) -> bool {
    let result = unsafe { libc::kill(pid, 0) };
    result != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[derive(Debug)]
#[cfg_attr(test, derive(serde::Deserialize, serde::Serialize))]
struct FixtureServer {
    socket: PathBuf,
    pid: libc::pid_t,
    panes: Vec<libc::pid_t>,
}

impl FixtureServer {
    fn running_pid(&self) -> Option<libc::pid_t> {
        std::iter::once(self.pid)
            .chain(self.panes.iter().copied())
            .find(|pid| fixture_pid_exists(*pid))
    }

    #[cfg(test)]
    fn exited(&self) -> Result<(), String> {
        if let Some(pid) = self.running_pid() {
            return Err(format!("PID {pid} from {:?} is still present", self.socket));
        }
        if self.socket.exists() {
            return Err(format!("socket {:?} is still present", self.socket));
        }
        Ok(())
    }
}

#[tokio::test]
async fn cgb2_fixture_reaps_owned_servers_and_renderers() {
    verify_cgb2_fixture_teardown(false).await;
}

#[tokio::test]
#[ignore = "measures the real 600-second fixture limit"]
async fn cgb2_fixture_reaps_after_sigkill_within_600_seconds() {
    verify_cgb2_fixture_teardown(true).await;
}

#[cfg(test)]
async fn verify_cgb2_fixture_teardown(full_lifetime: bool) {
    use crate::test_support::wait::{await_within, poll_within};
    use std::os::unix::process::ExitStatusExt;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use tokio::io::{AsyncBufReadExt, BufReader};

    const CHILD: &str = "cgb2-fixture-child=";
    const READY: &str = "cgb2-fixture-ready ";
    const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

    fn attached(fixture: &Fixture, alarm: Option<u64>) -> [FixtureServer; 2] {
        let mut command = fixture.receiver("renderer");
        if let Some(alarm) = alarm {
            command.push_str(&format!(" {alarm}"));
        }
        fixture.tmux(&["new-session", "-d", "-s", "renderer", &command]);
        fixture.wait_ready("renderer");
        fixture.attach("renderer");
        [fixture.socket.clone(), format!("{}-driver", fixture.socket)].map(|name| {
            let server = fixture.server(&name).unwrap().unwrap();
            assert!(server.socket.exists(), "{server:?}");
            assert!(fixture_pid_exists(server.pid), "{server:?}");
            assert_eq!(server.panes.len(), 1, "{server:?}");
            assert!(fixture_pid_exists(server.panes[0]), "{server:?}");
            server
        })
    }

    // Re-execute this test so SIGKILL bypasses Drop on the real fixture.
    if let Some(parent_dir) =
        std::env::args().find_map(|arg| arg.strip_prefix(CHILD).map(PathBuf::from))
    {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::Builder::new()
            .prefix("cgb2-")
            .tempdir_in(parent_dir)
            .unwrap();
        let fixture = Fixture::with_root(root, Some(lock));
        let servers = attached(&fixture, (!full_lifetime).then_some(5));
        println!("\n{READY}{}", serde_json::to_string(&servers).unwrap());
        std::io::stdin().read_line(&mut String::new()).unwrap();
        return;
    }

    let fixture = Fixture::new();
    let servers = attached(&fixture, Some(10));
    drop(fixture);
    for server in &servers {
        server.exited().expect("normal Drop must finish teardown");
    }

    let mut servers = None;
    let unwind = catch_unwind(AssertUnwindSafe(|| {
        let fixture = Fixture::new();
        servers = Some(attached(&fixture, Some(10)));
        resume_unwind(Box::new("fixture unwind"));
    }));
    assert_eq!(
        unwind.unwrap_err().downcast_ref::<&str>(),
        Some(&"fixture unwind")
    );
    for server in servers.unwrap() {
        server
            .exited()
            .expect("unwinding Drop must finish teardown");
    }

    let root = tempfile::tempdir_in("/tmp").unwrap();
    let mut parent = {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        if full_lifetime {
            command.args([
                "services::tui_input::submission_tmux::guarded::transport_tests::cgb2_fixture_reaps_after_sigkill_within_600_seconds",
                "--ignored",
            ]);
        } else {
            command.arg("cgb2_fixture_reaps_owned_servers_and_renderers");
        }
        command
            .args([
                "--nocapture",
                "--skip",
                &format!("{CHILD}{}", root.path().display()),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let mut lines = BufReader::new(parent.stdout.take().unwrap()).lines();
    let servers: [FixtureServer; 2] = await_within(
        async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if let Some(json) = line.strip_prefix(READY) {
                    return serde_json::from_str(json).unwrap();
                }
            }
            panic!("fixture subprocess exited before attaching");
        },
        CHILD_TIMEOUT,
    )
    .await;
    let killed_at = Instant::now();
    parent.start_kill().unwrap();
    let status = await_within(parent.wait(), CHILD_TIMEOUT).await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert!(
        fixture_pid_exists(servers[0].panes[0]),
        "renderer must survive its parent to hit its alarm"
    );
    let cap = if full_lifetime {
        Duration::from_secs(600).saturating_sub(killed_at.elapsed())
    } else {
        CHILD_TIMEOUT
    };
    poll_within(
        async || servers.iter().try_for_each(FixtureServer::exited),
        cap,
        "cgb2 fixture exit after renderer alarm",
    )
    .await
    .unwrap();
    if full_lifetime {
        println!(
            "SIGKILL fixture elapsed_ms={} orphan_processes=0 orphan_state_sockets=0",
            killed_at.elapsed().as_millis()
        );
    }
}

#[tokio::test]
async fn receiver_exits_after_parent_is_killed() {
    use crate::test_support::wait::{await_within, poll_within};
    use std::os::unix::process::ExitStatusExt;
    use tokio::process::Command as AsyncCommand;

    struct IsolatedServer {
        tmux: PathBuf,
        socket: PathBuf,
    }

    impl IsolatedServer {
        fn command(&self) -> Command {
            let mut command = Command::new(&self.tmux);
            command
                .arg("-S")
                .arg(&self.socket)
                .args(["-f", "/dev/null"])
                .env_remove("TMUX")
                .env_remove("TMUX_PANE");
            command
        }
    }

    impl Drop for IsolatedServer {
        fn drop(&mut self) {
            if self.socket.exists() {
                let _ = self.command().arg("kill-server").output();
            }
        }
    }

    let (tmux, python) = {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        (
            which::which("tmux").unwrap(),
            which::which("python3").unwrap(),
        )
    };
    let root = tempfile::Builder::new()
        .prefix("receiver-lifetime-")
        .tempdir_in("/tmp")
        .unwrap();
    write_receiver(root.path());
    let server = IsolatedServer {
        tmux,
        socket: root.path().join("tmux.sock"),
    };
    // Keep the launcher alive without attaching a client to the receiver pane.
    let mut parent = AsyncCommand::from(server.command())
        .args(["new-session", "-d", "-s", "receiver"])
        .arg(python)
        .arg(root.path().join("receiver.py"))
        .arg(root.path())
        .args(["receiver", "5", ";", "wait-for", "receiver-parent"])
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let startup = Duration::from_secs(3);
    let ready = root.path().join("ready");
    poll_within(
        async || {
            ready
                .exists()
                .then_some(())
                .ok_or("ready file missing".into())
        },
        startup,
        "receiver startup",
    )
    .await
    .unwrap();
    let panes = await_within(
        AsyncCommand::from(server.command())
            .args(["list-panes", "-a", "-F", "#{pane_pid} #{pid}"])
            .kill_on_drop(true)
            .output(),
        startup,
    )
    .await
    .unwrap();
    assert!(panes.status.success(), "list receiver pane: {panes:?}");
    let pids = String::from_utf8(panes.stdout).unwrap();
    let (pane_pid, server_pid) = pids.trim().split_once(' ').unwrap();
    let pane_pid: libc::pid_t = pane_pid.parse().unwrap();
    let server_pid: libc::pid_t = server_pid.parse().unwrap();
    assert!(pane_pid > 0 && server_pid > 0);

    parent.start_kill().unwrap();
    let status = await_within(parent.wait(), startup).await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert_eq!(
        unsafe { libc::kill(pane_pid, 0) },
        0,
        "receiver survived parent SIGKILL"
    );

    poll_within(
        async || {
            for (process, pid) in [("receiver", pane_pid), ("tmux server", server_pid)] {
                if unsafe { libc::kill(pid, 0) } == 0
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
                {
                    return Err(format!("{process} PID {pid} still exists"));
                }
            }
            Ok(())
        },
        Duration::from_secs(8),
        "receiver and isolated tmux server exit",
    )
    .await
    .unwrap();
}

#[test]
fn cg_b2b_modes_and_attached_writer_refuse_pin_and_capture() {
    let f = Fixture::new();
    f.control();
    for mode in ["copy", "input-off", "attached"] {
        let pane = f.session(mode);
        let pinned = SubmissionTmux.pin_guarded(mode).unwrap();
        match mode {
            "copy" => {
                f.tmux(&["copy-mode", "-t", &pane]);
            }
            "input-off" => {
                f.tmux(&["select-pane", "-d", "-t", &pane]);
            }
            _ => f.attach(mode),
        }
        assert!(
            SubmissionTmux.pin_guarded(mode).is_err(),
            "pin admitted {mode}"
        );
        assert!(pinned.capture_draft().is_none(), "snapshot admitted {mode}");
        f.assert_enter(mode, 0);
    }
}

#[test]
fn cg_b2b_capture_rechecks_snapshot_in_same_tmux_command() {
    let f = Fixture::new();
    f.control();
    f.session("capture-race");
    let pinned = SubmissionTmux.pin_guarded("capture-race").unwrap();
    std::fs::write(f.root.path().join("mode"), "capture_resize").unwrap();
    assert!(
        pinned.capture_draft().is_none(),
        "changed geometry was used as ownership capture"
    );
    f.assert_enter("capture-race", 0);
}

#[test]
fn cg_b2b_linked_window_writer_is_never_admitted() {
    let f = Fixture::new();
    f.control();
    f.session("linked-original");
    let pinned = SubmissionTmux.pin_guarded("linked-original").unwrap();
    f.tmux(&["new-session", "-d", "-s", "linked-peer", "sleep 30"]);
    f.tmux(&[
        "link-window",
        "-s",
        "=linked-original:",
        "-t",
        "=linked-peer:",
        "-a",
    ]);
    f.tmux(&["select-window", "-t", "=linked-peer:1"]);
    f.attach("linked-peer");
    assert_eq!(
        f.tmux(&[
            "display-message",
            "-p",
            "-t",
            "=linked-original:",
            "#{session_attached}"
        ]),
        "0"
    );
    assert!(SubmissionTmux.pin_guarded("linked-original").is_err());
    assert!(pinned.capture_draft().is_none());
    f.assert_enter("linked-original", 0);
    assert!(f.received("linked-original").is_empty());
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(Instant::now() < until, "fixture did not become ready");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn cg_b2a_replaced_same_name_and_dead_identity_never_capture() {
    let f = Fixture::new();
    f.control();
    let old = f.session("replacement");
    let pinned = SubmissionTmux.pin_guarded("replacement").unwrap();
    // Keep this server alive so replacing a session cannot recycle pane ids.
    f.session("keepalive");
    f.tmux(&["kill-session", "-t", "=replacement"]);
    let command = f.receiver("new-receiver");
    let new = f.tmux(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-s",
        "replacement",
        "-x",
        "160",
        "-y",
        "40",
        &command,
    ]);
    f.tmux(&["set-window-option", "-t", &new, "window-size", "manual"]);
    f.wait_ready("new-receiver");
    assert_ne!(old, new);
    assert!(pinned.capture_draft().is_none());
    f.assert_enter("new-receiver", 0);
    let pane = f.session("post-dead");
    let pinned = SubmissionTmux.pin_guarded("post-dead").unwrap();
    f.tmux(&["set-window-option", "-t", &pane, "remain-on-exit", "on"]);
    f.tmux(&["respawn-pane", "-k", "-t", &pane, "true"]);
    wait_until(|| f.tmux(&["display-message", "-p", "-t", &pane, "#{pane_dead}"]) == "1");
    assert!(pinned.capture_draft().is_none());
    f.assert_enter("post-dead", 0);
    let pane = f.session("respawn-original");
    let pinned = SubmissionTmux.pin_guarded("respawn-original").unwrap();
    let command = f.receiver("respawn-new");
    f.tmux(&["respawn-pane", "-k", "-t", &pane, &command]);
    f.wait_ready("respawn-new");
    assert!(pinned.capture_draft().is_none());
    f.assert_enter("respawn-new", 0);
    f.kill_server();
    let old = f.session("restart");
    let pinned = SubmissionTmux.pin_guarded("restart").unwrap();
    f.kill_server();
    let command = f.receiver("restart-new");
    let new = f.tmux(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-s",
        "restart",
        "-x",
        "160",
        "-y",
        "40",
        &command,
    ]);
    f.tmux(&["set-window-option", "-t", &new, "window-size", "manual"]);
    f.wait_ready("restart-new");
    assert_eq!(old, new, "server restart recycles textual pane ids");
    assert!(pinned.capture_draft().is_none());
    f.assert_enter("restart-new", 0);
}

#[test]
fn cg_b2a_capture_stays_on_pinned_pane_after_active_window_change() {
    let f = Fixture::new();
    f.session("original");
    let pinned = SubmissionTmux.pin_guarded("original").unwrap();
    let command = f.receiver("other-window");
    let other = f.tmux(&[
        "new-window",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        "=original:",
        &command,
    ]);
    f.wait_ready("other-window");
    let command = f.receiver("other-pane");
    f.tmux(&["split-window", "-t", &other, &command]);
    f.wait_ready("other-pane");
    let capture = pinned.capture_draft().unwrap();
    assert!(capture.contains("original"), "{capture:?}");
    assert!(!capture.contains("other-"), "{capture:?}");
    f.assert_enter("original", 0);
    f.assert_enter("other-window", 0);
    f.assert_enter("other-pane", 0);
}

#[test]
fn cg_b2c_attach_requires_this_driver_even_with_another_client() {
    let f = Fixture::new();
    f.session("attach-identity");
    f.attach("attach-identity");
    assert_eq!(
        f.tmux(&[
            "display-message",
            "-p",
            "-t",
            "=attach-identity:",
            "#{session_attached}"
        ]),
        "1"
    );
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        f.attach_with_target(
            "attach-identity",
            "absent-target",
            &format!("{}-bad-driver", f.socket),
        );
    }));
    assert!(
        stopped.is_err(),
        "a different client's attachment cannot prove this driver succeeded"
    );
}
