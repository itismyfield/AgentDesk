//! Against a real protocol-22 Herdr run from its own home under `/private/tmp/herdr-093-p9a`:
//! E7, create, input bytes, the provider env, and refusals that leave no effect.
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use std::path::Path;
use std::time::Duration;

use crate::services::herdr_launch::unset_herdr_env_before_exec;
use crate::services::herdr_launch::{HerdrCreateOutcome, HerdrLaunchEndpoint, HerdrLaunchHost};
use crate::services::session_host::herdr_for_test::contract::{
    self, HerdrTransport, ServerWitness,
};
use crate::services::session_host::herdr_for_test::launch_host::*;
use crate::services::session_host::herdr_for_test::model::{
    HerdrCall, HerdrEndpoint, HerdrRequest,
};
use crate::services::session_host::herdr_for_test::model::{HerdrResult, HerdrSnapshot};
use crate::services::session_host::herdr_for_test::observe::CANONICAL_CONFIG;
use crate::services::session_host::herdr_for_test::transport::{
    HerdrSocketConfig, HerdrSocketTransport,
};

const BASE: &str = "/private/tmp/herdr-093-p9a";

/// Logs raw tty bytes to `<out>` until the bytes so far end in QUITPROBE, then writes
/// `<out>.done`; `<out>.ready` marks that raw mode is on.
const KEYLOG: &str = r#"import os, sys, tty, termios
out = sys.argv[1]
fd = sys.stdin.fileno(); old = termios.tcgetattr(fd); tty.setraw(fd)
sys.stdout.write('\x1b[?2004h'); sys.stdout.flush()
open(out + '.ready', 'w').close()
seen = b''
try:
    with open(out, 'ab') as f:
        while not seen.endswith(b'QUITPROBE'):
            b = os.read(fd, 4096)
            if not b: break
            seen += b
            f.write(b); f.flush()
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
    open(out + '.done', 'w').close()
"#;

/// One isolated server directory; the server in it can be replaced by a new process on
/// the same socket. Dropping it stops that server through its own socket and reaps it.
struct RealServer {
    bin: PathBuf,
    dir: PathBuf,
    child: Arc<Mutex<Option<Child>>>,
}

fn server_command(bin: &Path, dir: &Path) -> Command {
    let mut command = Command::new(bin);
    let at = |sub: &str| dir.join(sub);
    command.env_clear().envs([
        ("PATH", PathBuf::from("/usr/bin:/bin")),
        ("HOME", at("home")),
        ("XDG_CONFIG_HOME", at("home/.config")),
        ("XDG_STATE_HOME", at("state")),
        ("XDG_DATA_HOME", at("data")),
        ("XDG_CACHE_HOME", at("cache")),
        ("XDG_RUNTIME_DIR", at("run")),
        ("HERDR_CONFIG_PATH", at("home/.config/herdr/config.toml")),
        ("HERDR_SOCKET_PATH", at("h.sock")),
        ("TERM", PathBuf::from("xterm-256color")),
        ("LANG", PathBuf::from("en_US.UTF-8")),
        ("SHELL", PathBuf::from("/bin/sh")),
    ]);
    command
}

/// Starts the server in `dir` and waits until it listens and is older than its config.
fn spawn_server(bin: &Path, dir: &Path) -> Child {
    let log = std::fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("server.out"))
        .unwrap();
    std::thread::sleep(Duration::from_millis(1_200));
    let child = server_command(bin, dir)
        .arg("server")
        .stdout(log)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let socket = dir.join("h.sock");
    let ready = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < ready, "no server at {}", socket.display());
        std::thread::sleep(Duration::from_millis(100));
    }
    child
}

/// Stops the server in `dir` through its socket and reaps `child`, killing it if needed.
fn shut_down_server(bin: &Path, dir: &Path, mut child: Child) {
    let _ = server_command(bin, dir).args(["server", "stop"]).output();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let status = child.wait();
    eprintln!(
        "herdr server {} pid {} stopped: {status:?}",
        dir.display(),
        child.id()
    );
}

impl RealServer {
    fn start(name: &str, config: &[u8]) -> Self {
        let bin = PathBuf::from(std::env::var("ADK_TEST_HERDR_BIN").expect("ADK_TEST_HERDR_BIN"));
        let dir = Path::new(BASE).join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["home/.config", "state", "data", "cache", "run", "work"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::os::unix::fs::symlink(&dir, dir.join("home/.config/herdr")).unwrap();
        let config_path = dir.join("home/.config/herdr/config.toml");
        std::fs::write(&config_path, config).unwrap();
        age(&config_path);
        let child = spawn_server(&bin, &dir);
        Self {
            bin,
            dir,
            child: Arc::new(Mutex::new(Some(child))),
        }
    }

    /// Stops this directory's server and starts a new process on the same socket.
    fn replace_handle(&self) -> impl FnOnce() + 'static {
        let (bin, dir, child) = (self.bin.clone(), self.dir.clone(), self.child.clone());
        move || {
            let old = child.lock().unwrap().take().expect("a running server");
            shut_down_server(&bin, &dir, old);
            *child.lock().unwrap() = Some(spawn_server(&bin, &dir));
        }
    }

    fn pid(&self) -> u32 {
        self.child.lock().unwrap().as_ref().unwrap().id()
    }

    fn endpoint(&self) -> HerdrEndpoint {
        HerdrEndpoint::new_for_test("mac-mini", "real", &self.dir.join("h.sock"), "adk").unwrap()
    }

    fn launch_endpoint(&self) -> HerdrLaunchEndpoint {
        HerdrLaunchEndpoint {
            execution_node: "mac-mini".into(),
            config_key: "real".into(),
            socket_addr: self.dir.join("h.sock").display().to_string(),
            herdr_session: "adk".into(),
        }
    }

    fn panes(&self, transport: &HerdrSocketTransport) -> Vec<String> {
        let call = HerdrCall {
            id: "count".into(),
            request: HerdrRequest::SessionSnapshot {},
        };
        match transport.call(&call).0.map(|reply| reply.body) {
            Ok(Ok(HerdrResult::SessionSnapshot {
                snapshot: HerdrSnapshot { panes, .. },
            })) => panes.into_iter().map(|pane| pane.pane_id).collect(),
            other => panic!("snapshot {other:?}"),
        }
    }
}

impl Drop for RealServer {
    fn drop(&mut self) {
        if let Some(child) = self.child.lock().unwrap().take() {
            shut_down_server(&self.bin, &self.dir, child);
        }
    }
}

fn age(path: &Path) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
}

fn wait_for(path: &Path, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{what}: {} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn create_request(
    server: &RealServer,
    permit: crate::services::session_host::policy::permit::CreatePermit,
    command: String,
) -> crate::services::herdr_launch::policy::UserDefaultCreateRequest {
    crate::services::herdr_launch::policy::UserDefaultCreateRequest {
        placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
        endpoint: server.launch_endpoint(),
        label: "adk-real".into(),
        nonce: "0123456789abcdef0123456789abcdef".into(),
        cwd: server.dir.join("work"),
        command,
        permit,
    }
}

fn create_permit(
    host: &SocketHerdrLaunchHost,
    server: &RealServer,
) -> crate::services::session_host::policy::permit::CreatePermit {
    tests::fixture_create_permit(host, &server.launch_endpoint())
}
fn touch(marker: &Path) -> String {
    format!("touch {}", marker.display())
}

fn created(outcome: HerdrCreateOutcome) -> String {
    match outcome {
        HerdrCreateOutcome::Created { pane_id } => pane_id,
        other => panic!("{other:?}"),
    }
}

#[test]
#[ignore = "needs ADK_TEST_HERDR_BIN: an isolated protocol-22 Herdr binary"]
fn herdr_real_server_launch_input_bytes_and_refusals() {
    let server = RealServer::start("r2", CANONICAL_CONFIG);
    let dir = server.dir.clone();
    let host = SocketHerdrLaunchHost::new(vec![server.endpoint()], HerdrSocketConfig::default());
    let transport = host.endpoint_transport_for_test(0);

    let first = host.current_witness(&server.launch_endpoint()).unwrap();
    assert_eq!(first.pid, server.pid());
    assert_eq!(transport.server_witness(), Ok(first.clone()));
    assert_eq!(transport.server_witness(), Ok(first.clone()));

    let script = "#!/bin/sh\nexport CLAUDE_CONFIG_DIR=/cfg\nexport ANTHROPIC_API_KEY=k\n\
                  export AGENTDESK_BINDING_CONTEXT=/b\nexec /usr/bin/env > ENV\n";
    let script = unset_herdr_env_before_exec(
        &script.replace("ENV", &dir.join("env.txt").display().to_string()),
    );
    std::fs::write(dir.join("launch.sh"), script.unwrap()).unwrap();
    let command = format!("sh {}", dir.join("launch.sh").display());
    let pane = created(host.create_user_default(&create_request(
        &server,
        create_permit(&host, &server),
        command,
    )));
    wait_for(&dir.join("env.txt"), "provider env");
    std::thread::sleep(Duration::from_millis(200));
    let env = std::fs::read_to_string(dir.join("env.txt")).unwrap();
    let mut herdr: Vec<&str> = env
        .lines()
        .filter(|line| line.starts_with("HERDR_"))
        .collect();
    herdr.sort_unstable();
    assert_eq!(herdr, ["HERDR_ENV=1", &format!("HERDR_PANE_ID={pane}")]);
    for kept in [
        "CLAUDE_CONFIG_DIR=/cfg",
        "ANTHROPIC_API_KEY=k",
        "AGENTDESK_BINDING_CONTEXT=/b",
        "TERM_PROGRAM=herdr",
    ] {
        assert!(
            env.lines().any(|line| line == kept),
            "{kept} missing: {env}"
        );
    }

    // Keys, interrupt, paste, a line and text arrive as exactly these bytes, in order.
    std::fs::write(dir.join("keylog.py"), KEYLOG).unwrap();
    let log = dir.join("kl");
    let command = format!(
        "python3 {} {}",
        dir.join("keylog.py").display(),
        log.display()
    );
    let pane = created(host.create_user_default(&create_request(
        &server,
        create_permit(&host, &server),
        command,
    )));
    wait_for(&dir.join("kl.ready"), "keylog raw mode");
    let witness = host.current_witness(&server.launch_endpoint()).unwrap();
    let requests = [
        HerdrRequest::PaneSendKeys {
            pane_id: pane.clone(),
            keys: [
                "enter",
                "esc",
                "ctrl+u",
                "ctrl+e",
                "left",
                "right",
                "backspace",
                "ctrl+c",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        },
        HerdrRequest::PaneSendText {
            pane_id: pane.clone(),
            text: "\x1b[200~첫줄\n둘째줄 ✓\x1b[201~".into(),
        },
        HerdrRequest::PaneSendInput {
            pane_id: pane.clone(),
            text: "/clear".into(),
            keys: vec!["enter".into()],
        },
        HerdrRequest::PaneSendText {
            pane_id: pane.clone(),
            text: "QUITPROBE".into(),
        },
    ];
    for (index, request) in requests.into_iter().enumerate() {
        let call = HerdrCall {
            id: format!("keylog-{index}"),
            request,
        };
        let reply = transport.call_with_witness(&call, &witness).unwrap();
        assert!(matches!(reply.body, Ok(HerdrResult::Ok)));
    }
    wait_for(&dir.join("kl.done"), "keylog QUITPROBE");
    let mut expected = b"\r\x1b\x15\x05\x1b[D\x1b[C\x7f\x03".to_vec();
    expected.extend_from_slice("\x1b[200~첫줄\n둘째줄 ✓\x1b[201~".as_bytes());
    // `pane.send_input` text arrives as a paste because the program turned bracketed paste on.
    expected.extend_from_slice(b"\x1b[200~/clear\x1b[201~\rQUITPROBE");
    assert_eq!(std::fs::read(&log).unwrap(), expected, "received bytes");

    let config = dir.join("home/.config/herdr/config.toml");
    let changed = dir.join("config-changed-ran");
    let request = create_request(&server, create_permit(&host, &server), touch(&changed));
    std::fs::write(&config, b"[session]\nresume_agents_on_restore=true\n").unwrap();
    let panes = server.panes(transport);
    let outcome = host.create_user_default(&request);
    assert!(matches!(outcome, HerdrCreateOutcome::NotSent(_)));
    assert_eq!(server.panes(transport), panes);
    std::fs::write(&config, CANONICAL_CONFIG).unwrap();
    age(&config);

    let missing = dir.join("missing-ran");
    let mut lost = create_request(&server, create_permit(&host, &server), touch(&missing));
    lost.cwd = dir.join("missing");
    assert!(matches!(
        host.create_user_default(&lost),
        HerdrCreateOutcome::NotSent(_)
    ));
    assert_eq!(server.panes(transport), panes);

    let old = host.current_witness(&server.launch_endpoint()).unwrap();
    let stale = dir.join("stale-ran");
    let request = create_request(&server, create_permit(&host, &server), touch(&stale));
    server.replace_handle()();
    let new = host.current_witness(&server.launch_endpoint()).unwrap();
    assert_eq!(new.pid, server.pid());
    assert_ne!(new, old);
    let panes = server.panes(transport);
    assert!(matches!(
        host.create_user_default(&request),
        HerdrCreateOutcome::NotSent(_)
    ));
    let call = HerdrCall {
        id: "stale-input".into(),
        request: HerdrRequest::PaneSendInput {
            pane_id: panes.first().cloned().unwrap_or_else(|| pane.clone()),
            text: touch(&stale),
            keys: vec!["enter".into()],
        },
    };
    let outcome = transport.call_with_witness(&call, &old);
    assert!(
        matches!(outcome, Err(contract::HerdrTransportError::NotSent(_))),
        "{outcome:?}"
    );
    assert_eq!(
        server.panes(transport),
        panes,
        "nothing created on the new server"
    );

    std::thread::sleep(Duration::from_millis(1_500));
    for marker in [&changed, &missing, &stale] {
        assert!(!marker.exists(), "{} ran", marker.display());
    }
    drop(server);

    // A non-canonical config, here a broken file whose text still says false, is never Off.
    let broken = b"[session]\nresume_agents_on_restore = false\n[[[broken\n";
    let server = RealServer::start("r2-broken", broken);
    let host = SocketHerdrLaunchHost::new(vec![server.endpoint()], HerdrSocketConfig::default());
    let endpoint = server.launch_endpoint();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert!(rt.block_on(host.observe_policy(&endpoint)).is_err());
    drop(server);
}
