//! SocketHerdrLaunchHost against a scripted socket server that, like Herdr, answers one
//! request per connection, and whose serving process a test can replace.
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::SystemTime;

use serde_json::{Value, json};

use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedLocation;
use crate::services::session_host::herdr::observe::{
    CANONICAL_CONFIG, ConfigRead, ServerProvenance, read_restore_resume_with,
};
use crate::services::session_host::herdr::provenance::{ProcessStart, StartIdentity};
use crate::services::session_host::herdr::wire::LineJsonFraming;

const HOME: &str = "/srv/herdr-home";

#[test]
fn idle_workspace_sweep_closes_only_inactive_owned_workspaces() {
    use std::fs::{File, FileTimes};
    use std::os::fd::FromRawFd;

    use crate::services::session_host::IdleWorkspaceSweep;
    use crate::services::session_host::herdr_host::HerdrHost;

    const KEY: &str = "AgentDesk-codex-test";
    let now = SystemTime::now();
    let mut terminals = Vec::new();
    let mut workspaces = Vec::new();
    let mut panes = Vec::new();
    let mut processes = std::collections::HashMap::new();
    let current_token = format!("{:032x}", 5);
    let current = [("current-pane".into(), format!("{KEY}#{current_token}"))];
    for (index, (id, input, output, status, foreground)) in [
        ("expired", 361, 361, "idle", false),
        ("expired-token", 361, 361, "idle", false),
        ("recent-input", 359, 361, "idle", false),
        ("recent-output", 361, 359, "idle", false),
        ("current-pane", 361, 361, "idle", false),
        ("current-marker", 361, 361, "idle", false),
        ("current-token", 361, 361, "idle", false),
        ("agent-status", 361, 361, "working", false),
        ("agent-process", 361, 361, "idle", true),
        ("foreign", 361, 361, "idle", false),
        ("child-only", 361, 361, "idle", false),
        ("shared", 361, 361, "idle", false),
        ("shared-child", 361, 361, "idle", false),
    ]
    .into_iter()
    .enumerate()
    {
        let (mut master, mut slave) = (-1, -1);
        let mut name = [0; 256];
        // SAFETY: openpty writes the descriptors and a terminal name into live buffers.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                name.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: the successful openpty supplied new descriptors and a NUL-terminated name.
        let (master, slave, tty) = unsafe {
            (
                File::from_raw_fd(master),
                File::from_raw_fd(slave),
                std::ffi::CStr::from_ptr(name.as_ptr()),
            )
        };
        slave
            .set_times(
                FileTimes::new()
                    .set_accessed(now - Duration::from_secs(input * 60))
                    .set_modified(now - Duration::from_secs(output * 60)),
            )
            .unwrap();
        terminals.push((master, slave));
        let label = match id {
            "current-marker" => current[0].1.clone(),
            "current-token" | "expired-token" => KEY.into(),
            "foreign" => format!("{KEY}-personal"),
            _ => format!("{KEY}#{:032x}", index + 100),
        };
        let tokens = match id {
            "current-token" => json!({"adk_launch": current_token}),
            "expired-token" => json!({"adk_launch": format!("{:032x}", index + 100)}),
            _ => Value::Null,
        };
        let workspace = if id == "shared-child" {
            "shared"
        } else {
            let count = if id == "shared" { 2 } else { 1 };
            workspaces.push(
                json!({"workspace_id": id, "label": label, "pane_count": count,
                "tab_count": count, "tokens": tokens}),
            );
            id
        };
        panes.push(json!({"pane_id": id, "workspace_id": workspace, "tab_id": id, "revision": 1, "agent_status": status}));
        let foreground = if foreground {
            json!([{"pid": 11, "name": "codex"}])
        } else {
            json!([{"pid": 10}])
        };
        processes.insert(id, json!({"type": "pane_process_info", "process_info": {
            "pane_id": id, "shell_pid": 10, "foreground_processes": foreground, "tty": tty.to_str().unwrap()
        }}));
    }

    let workspaces = Arc::new(Mutex::new(workspaces));
    let server_workspaces = workspaces.clone();
    let with_tabs = Arc::new(AtomicBool::new(false));
    let complete = with_tabs.clone();
    let server = serve(Box::new(move |request, _| {
        let mut workspaces = server_workspaces.lock().unwrap();
        match request["method"].as_str().unwrap() {
            "session.snapshot" => {
                let present: Vec<_> = panes
                    .iter()
                    .filter(|pane| {
                        workspaces
                            .iter()
                            .any(|workspace| workspace["workspace_id"] == pane["workspace_id"])
                    })
                    .collect();
                let mut snapshot = json!({"version": "0.9.5", "protocol": 22, "workspaces": *workspaces, "panes": present});
                if complete.load(Ordering::SeqCst) {
                    snapshot["tabs"] = Value::Array(present.iter().map(|pane| {
                        let label = match pane["tab_id"].as_str().unwrap() {
                            "child-only" => format!("AgentDesk-codex-child#{:032x}", 201),
                            "shared-child" => format!("AgentDesk-codex-child#{:032x}", 202),
                            _ => "1".into(),
                        };
                        json!({"workspace_id": pane["workspace_id"], "tab_id": pane["tab_id"], "label": label, "pane_count": 1})
                    }).collect());
                }
                json!({"type": "session_snapshot", "snapshot": snapshot})
            }
            "pane.process_info" => {
                processes[request["params"]["pane_id"].as_str().unwrap()].clone()
            }
            "workspace.close" => {
                workspaces.retain(|workspace| {
                    workspace["workspace_id"] != request["params"]["workspace_id"]
                });
                json!({"type": "ok"})
            }
            method => panic!("unexpected fixture request {method}"),
        }
    }));
    let endpoint = HerdrEndpoint::new("mac-mini", "pilot", &server.path, "adk").unwrap();
    let serving = server.serving.clone();
    let transport = HerdrSocketTransport::new_for_test(
        &endpoint,
        HerdrSocketConfig::default(),
        LineJsonFraming,
    )
    .with_peer_reader(Box::new(move |_| {
        let pid = serving.load(Ordering::SeqCst);
        Ok((pid, start_of(pid)))
    }));
    let witness = transport.server_witness().unwrap();
    let host = HerdrHost::new_for_test(endpoint, transport);
    let mut sweep = IdleWorkspaceSweep {
        logical_key: KEY,
        current: &current,
        dispatch_in_flight: true,
        idle_for: Duration::from_secs(360 * 60),
        witness: &witness,
    };
    with_tabs.store(true, Ordering::SeqCst);
    host.sweep_idle_workspaces(&sweep);
    assert_eq!(
        workspaces.lock().unwrap().len(),
        12,
        "dispatch protects the channel"
    );

    sweep.dispatch_in_flight = false;
    with_tabs.store(false, Ordering::SeqCst);
    host.sweep_idle_workspaces(&sweep);
    let incomplete = workspaces.lock().unwrap().len();
    with_tabs.store(true, Ordering::SeqCst);
    host.sweep_idle_workspaces(&sweep);
    let workspaces = workspaces.lock().unwrap();
    let remaining: Vec<_> = workspaces
        .iter()
        .map(|w| w["workspace_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        remaining,
        [
            "recent-input",
            "recent-output",
            "current-pane",
            "current-marker",
            "current-token",
            "agent-status",
            "agent-process",
            "foreign",
            "child-only",
            "shared"
        ]
    );
    assert_eq!(incomplete, 12, "missing tabs must prevent closure");
}

/// Each serving pid has its own start, so a replaced server never reads as the old one.
fn start_of(pid: u32) -> ProcessStart {
    ProcessStart {
        identity: StartIdentity::Darwin {
            seconds: 1_000 + u64::from(pid),
            micros: 0,
        },
        wall_clock: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
    }
}

/// Every process is a bootstrapped server; the scripted socket carries the rest.
pub struct Bootstrapped;

impl ServerProvenance for Bootstrapped {
    fn process_start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        Ok(start_of(pid))
    }

    fn process_env(&self, _pid: u32, key: &str) -> Result<Vec<String>, RestoreUnverified> {
        let value = match key {
            "HERDR_CONFIG_PATH" => format!("{HOME}/config.toml"),
            _ => format!("{HOME}/xdg"),
        };
        Ok(vec![value])
    }

    fn read_config(&self, _path: &Path) -> Result<ConfigRead, RestoreUnverified> {
        Ok(ConfigRead {
            bytes: CANONICAL_CONFIG.to_vec(),
            modified: SystemTime::UNIX_EPOCH,
        })
    }
}

thread_local! {
    /// After this many real E7 readings on this thread, the next one reads as scripted.
    static SCRIPTED_E7: RefCell<Option<(usize, RestoreResume)>> = const { RefCell::new(None) };
}

fn scripted_e7(transport: &HerdrSocketTransport, endpoint: &HerdrEndpoint) -> RestoreResume {
    let scripted = SCRIPTED_E7.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.take() {
            Some((0, reading)) => Some(reading),
            Some((left, reading)) => {
                *slot = Some((left - 1, reading));
                None
            }
            None => None,
        }
    });
    scripted.unwrap_or_else(|| read_restore_resume_with(transport, endpoint, &Bootstrapped))
}

/// The result for one request; it may replace the serving process as it answers.
type Reply = Box<dyn Fn(&Value, &AtomicU32) -> Value + Send + Sync>;

/// One accepted connection: the request it carried, if any, and every byte it sent.
type Conn = (Option<Value>, usize);

pub struct Server {
    path: PathBuf,
    /// The pid of the process accepting connections, as the peer reader reports it.
    serving: Arc<AtomicU32>,
    /// Every connection in accept order: the method it carried, if any, and its bytes.
    pub conns: Arc<Mutex<Vec<Conn>>>,
    /// The result every ping gets.
    pong: Arc<Mutex<Value>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Answers the one request on each connection with `reply`'s result, then closes it.
pub fn serve(reply: Reply) -> Server {
    let name = format!("adk-lh-{}-{}.sock", std::process::id(), socket_number());
    let path = std::env::temp_dir().join(&name);
    let path = if path.as_os_str().len() > 90 {
        Path::new("/tmp").join(name)
    } else {
        path
    };
    serve_at(path, 7, reply)
}

fn serve_at(path: PathBuf, serving_pid: u32, reply: Reply) -> Server {
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let serving = Arc::new(AtomicU32::new(serving_pid));
    let conns = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let pong = Arc::new(Mutex::new(
        json!({"type": "pong", "version": "0.9.3", "protocol": 22}),
    ));
    let (process, seen, stopped) = (serving.clone(), conns.clone(), stop.clone());
    let answered = pong.clone();
    let thread = std::thread::spawn(move || {
        while !stopped.load(Ordering::SeqCst) {
            let Ok((stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let index = {
                let mut seen = seen.lock().unwrap();
                seen.push((None, 0));
                seen.len() - 1
            };
            answer(stream, &reply, &answered, &process, &|conn| {
                seen.lock().unwrap()[index] = conn
            });
        }
    });
    Server {
        path,
        serving,
        conns,
        pong,
        stop,
        thread: Some(thread),
    }
}

fn socket_number() -> u64 {
    static SOCKETS: AtomicU64 = AtomicU64::new(0);
    SOCKETS.fetch_add(1, Ordering::SeqCst)
}

/// `record` runs before the reply goes out, so a client that has its reply finds it logged.
fn answer(
    stream: UnixStream,
    reply: &Reply,
    pong: &Mutex<Value>,
    serving: &AtomicU32,
    record: &dyn Fn((Option<Value>, usize)),
) {
    // Fails with EINVAL once the client has already hung up; the read then sees EOF.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let Ok(request) = serde_json::from_str::<Value>(&line) else {
        return record((None, line.len()));
    };
    record((Some(request.clone()), line.len()));
    let result = match request["method"].as_str() {
        Some("ping") => pong.lock().unwrap().clone(),
        _ => reply(&request, serving),
    };
    if result.is_null() {
        return;
    }
    let body = match result.get("error") {
        Some(error) => json!({"id": request["id"], "error": error}),
        None => json!({"id": request["id"], "result": result}),
    };
    let _ = writer.write_all(format!("{body}\n").as_bytes());
    let _ = writer.shutdown(Shutdown::Write);
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
    record((Some(request), line.len() + rest.len()));
}

impl Server {
    pub fn methods(&self) -> Vec<String> {
        let conns = self.conns.lock().unwrap();
        let method = |request: &Value| request["method"].as_str().unwrap_or("?").to_string();
        conns
            .iter()
            .filter_map(|(request, _)| request.as_ref().map(method))
            .collect()
    }

    fn request(&self, method: &str) -> Option<Value> {
        let conns = self.conns.lock().unwrap();
        let found = conns
            .iter()
            .filter_map(|(request, _)| request.as_ref())
            .find(|request| request["method"] == method);
        found.map(|request| request["params"].clone())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn launch_endpoint(server: &Server) -> HerdrLaunchEndpoint {
    HerdrLaunchEndpoint {
        execution_node: "mac-mini".into(),
        config_key: "pilot".into(),
        socket_addr: server.path.display().to_string(),
        herdr_session: "adk".into(),
    }
}

/// A host whose connections name the server's current serving pid as their peer.
pub fn launch_host(server: &Server) -> SocketHerdrLaunchHost {
    let endpoint = HerdrEndpoint::new("mac-mini", "pilot", &server.path, "adk")
        .unwrap()
        .with_herdr_home(Path::new(HOME))
        .unwrap();
    let config = HerdrSocketConfig {
        io_timeout: Duration::from_millis(500),
        ..HerdrSocketConfig::default()
    };
    let mut host = SocketHerdrLaunchHost::new(vec![endpoint], config);
    host.read_restore = scripted_e7;
    host.sources.clear();
    let (endpoint, transport) = host.endpoints.pop().unwrap();
    let serving = server.serving.clone();
    let transport = Arc::try_unwrap(transport)
        .unwrap_or_else(|_| panic!("unshared test transport"))
        .with_peer_reader(Box::new(move |_stream| {
            let pid = serving.load(Ordering::SeqCst);
            Ok((pid, start_of(pid)))
        }));
    host.endpoints.push((endpoint, Arc::new(transport)));
    host
}

pub fn workdir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let real = std::fs::canonicalize(dir.path()).unwrap();
    (dir, real)
}

/// Answers `workspace.create` with a root pane in `cwd`, after `on_create` has run.
fn created_then(cwd: String, on_create: fn(&AtomicU32)) -> Reply {
    Box::new(move |request, serving| match request["method"].as_str() {
        Some("workspace.create") => {
            on_create(serving);
            json!({"type": "workspace_created", "root_pane": {
                "pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "revision": 0,
                "cwd": cwd
            }})
        }
        Some("workspace.rename") => renamed(request),
        _ => json!({"type": "ok"}),
    })
}

fn renamed(request: &Value) -> Value {
    json!({"type": "workspace_info", "workspace": {
        "workspace_id": request["params"]["workspace_id"], "label": request["params"]["label"],
        "pane_count": 1, "tab_count": 1
    }})
}

fn created(cwd: String) -> Reply {
    created_then(cwd, |_| {})
}

fn verified_request(
    server: &Server,
    host: &SocketHerdrLaunchHost,
    cwd: &Path,
) -> HerdrCreateRequest {
    let endpoint = launch_endpoint(server);
    let reading = host.restore_resume(&endpoint);
    HerdrCreateRequest {
        placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
        endpoint,
        label: "AgentDesk-claude-x".into(),
        nonce: "0123456789abcdef0123456789abcdef".into(),
        cwd: cwd.to_path_buf(),
        command: "bash /run/launch.sh".into(),
        restore_off_witness: reading.admitted_witness().expect("E7 off"),
    }
}

fn unconfirmed_pane(outcome: &HerdrCreateOutcome) -> Option<&str> {
    match outcome {
        HerdrCreateOutcome::CreatedUnconfirmed { pane_id, .. } => Some(pane_id),
        _ => None,
    }
}

// Once the pane exists, a replaced server, a lost or foreign E7 reading, or another cwd
// withholds the command and keeps the pane; nothing is created on a replaced server.
#[test]
fn socket_launch_types_nothing_into_a_replaced_server_and_keeps_the_pane() {
    let (_dir, cwd) = workdir();
    let replace = |serving: &AtomicU32| serving.store(8, Ordering::SeqCst);
    let server = serve(created_then(cwd.display().to_string(), replace));
    let host = launch_host(&server);
    let outcome = host.create(&verified_request(&server, &host, &cwd));
    assert_eq!(unconfirmed_pane(&outcome), Some("w1:p1"), "{outcome:?}");
    assert_eq!(
        server.request("pane.send_input"),
        None,
        "replaced after create"
    );

    let foreign = |server: &Server| RestoreResume::Off {
        witness: ServerWitness {
            socket: server.path.clone(),
            pid: 8,
            start: start_of(8).identity,
        },
    };
    let lost = |_: &Server| RestoreResume::Unverified(RestoreUnverified::ConfigChangedSinceStart);
    for (reading, why) in [
        (
            foreign as fn(&Server) -> RestoreResume,
            "E7 names another server",
        ),
        (lost, "config changed after create"),
    ] {
        let server = serve(created(cwd.display().to_string()));
        let host = launch_host(&server);
        let request = verified_request(&server, &host, &cwd);
        SCRIPTED_E7.with(|slot| *slot.borrow_mut() = Some((1, reading(&server))));
        let outcome = host.create(&request);
        SCRIPTED_E7.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(
            unconfirmed_pane(&outcome),
            Some("w1:p1"),
            "{why}: {outcome:?}"
        );
        assert_eq!(server.request("pane.send_input"), None, "{why}");
    }

    let server = serve(created("/Users/elsewhere".into()));
    let host = launch_host(&server);
    let outcome = host.create(&verified_request(&server, &host, &cwd));
    assert_eq!(unconfirmed_pane(&outcome), Some("w1:p1"), "{outcome:?}");
    assert_eq!(server.request("pane.send_input"), None, "opened elsewhere");

    let server = serve(created(cwd.display().to_string()));
    let host = launch_host(&server);
    let request = verified_request(&server, &host, &cwd);
    server.serving.store(8, Ordering::SeqCst);
    assert!(matches!(
        host.create(&request),
        HerdrCreateOutcome::NotSent(_)
    ));
    assert_eq!(
        server.request("workspace.create"),
        None,
        "verified, then the server was replaced"
    );
}

// An unknown endpoint or a request that fails the local checks reaches no server.
// A readable pong of another protocol is an unsupported server at E7 and in the user-default
// probe, and the probe names what that socket answered last rather than an earlier pong.
#[tokio::test]
async fn a_pong_of_another_protocol_is_unsupported_at_both_gates_and_named_in_the_probe() {
    use crate::services::session_host::herdr::policy::diagnostics;
    let server = serve(Box::new(|_, _| json!({"type": "ok"})));
    let host = launch_host(&server);
    let (endpoint, transport) = &host.endpoints[0];
    let e7 = || read_restore_resume_with(transport.as_ref(), endpoint, &Bootstrapped);
    assert!(matches!(e7(), RestoreResume::Off { .. }));
    for protocol in [23, 21] {
        *server.pong.lock().unwrap() =
            json!({"type": "pong", "version": "0.9.5", "protocol": protocol});
        assert_eq!(
            e7(),
            RestoreResume::Unverified(RestoreUnverified::VersionNotVerified),
            "{protocol}"
        );
        let probe = diagnostics::probe(&server.path, Default::default())
            .await
            .unwrap();
        assert_eq!(
            probe["reason"],
            "next_restart_policy_unverified:Unsupported"
        );
        assert_eq!(probe["next_restart_ready"], false);
        assert_eq!(
            probe["server"],
            format!("herdr 0.9.5 / protocol {protocol}")
        );
    }
    assert_eq!(server.methods().iter().filter(|m| *m != "ping").count(), 0);
}

fn process_info(shell: Value, foreground: Option<&[u32]>) -> Value {
    let mut info =
        json!({"pane_id": "w1:p1", "shell_pid": shell, "foreground_process_group_id": 1});
    if let Some(pids) = foreground {
        let processes: Vec<Value> = pids
            .iter()
            .map(|pid| json!({"pid": pid, "name": "p"}))
            .collect();
        info["foreground_processes"] = json!(processes);
    }
    json!({"type": "pane_process_info", "process_info": info})
}

#[test]
fn launch_evidence_waits_for_unreported_foreground_to_be_listed() {
    use crate::services::session_host::herdr::pane_probe::test_support::{
        FakeOs, NONCE, context, env_naming,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let reads = AtomicU32::new(0);
    let server = serve(Box::new(move |request, _| {
        if request["method"] != "pane.process_info" {
            return json!({"type": "ok"});
        }
        let foreground = (reads.fetch_add(1, Ordering::SeqCst) > 0).then_some(&[20][..]);
        process_info(json!(10), foreground)
    }));
    let mut host = launch_host(&server);
    host.provider_window = Duration::from_secs(2);
    host.os = Box::new(FakeOs::launched(env_naming(&context(NONCE))));
    let probe = EvidenceProbe {
        location: HostedLocation {
            host: "herdr".into(),
            execution_node: "mac-mini".into(),
            endpoint_config_key: "pilot".into(),
            socket_addr: server.path.display().to_string(),
            named_session: "adk".into(),
            pane_id: "w1:p1".into(),
        },
        provider: "claude".into(),
        execution_nonce: NONCE.into(),
        launched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
        witness: host
            .restore_resume(&launch_endpoint(&server))
            .admitted_witness()
            .unwrap(),
    };
    assert_eq!(
        host.launch_evidence(&probe)
            .map(|e| (e.binding_nonce, e.root.pid, e.provider_process.pid)),
        Ok((NONCE.into(), 10, 20))
    );
}

#[tokio::test]
async fn a_recorded_relay_is_evidence_for_its_pane_and_is_never_a_lone_shell() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::OnceLock;
    use tokio::io::{AsyncBufReadExt, BufReader};

    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::test_support::owner;
    use crate::services::agy_acp::lifecycle_tests::fake_launch;
    use crate::services::agy_acp::plan::RecordedStdio;
    use crate::services::agy_acp::relay::launch::RelayLaunch;
    use crate::services::session_host::herdr::pane_probe::{HostOs, PaneOccupant, occupant};
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let entry = dir.path().join("relay-entry");
    std::fs::write(
        &entry,
        "#!/bin/sh\nprintf '%s\\n' \"$$\"\nread -r release\n",
    )
    .unwrap();
    std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o700)).unwrap();
    let observed = Arc::new(OnceLock::<(u32, u32)>::new());
    let processes = Arc::clone(&observed);
    let server = serve(Box::new(move |request, _| {
        if request["method"] == "pane.process_info" {
            let &(shell, foreground) = processes.get().unwrap();
            process_info(json!(shell), Some(&[foreground]))
        } else {
            json!({"type": "ok"})
        }
    }));
    let endpoint = launch_endpoint(&server);
    let mut host = launch_host(&server);
    host.os = Box::new(HostOs);
    host.provider_window = Duration::ZERO;
    let witness = host.restore_resume(&endpoint).admitted_witness().unwrap();
    let owner = crate::db::dispatched_sessions::hosted_execution::HostedOwner {
        provider: "antigravity".into(),
        logical_key: "AgentDesk-antigravity-evidence".into(),
        ..owner("42401")
    };
    let plan = RecordedStdio {
        logical_channel: 42_401,
        endpoint: endpoint.clone(),
        owner,
        identity: SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
        witness: witness.clone(),
    };
    let nonce = plan.nonce();
    let provider = plan.owner.provider.clone();
    let logical = plan.owner.logical_key.clone();
    let launch = fake_launch(dir.path(), "unused");
    let relay = RelayLaunch::prepare(
        &dir.path().join("relays"),
        plan,
        &launch,
        "cfg".into(),
        &entry,
    )
    .unwrap();
    let (before_wrapper, _) = relay.command().split_once("/bin/sh -c ").unwrap();
    assert!(!before_wrapper.contains("AGENTDESK_BINDING_CONTEXT="));
    assert!(!before_wrapper.contains("AGENTDESK_AGY_ACP_RELAY_SPEC="));
    let launched_at = SystemTime::now();
    let mut pane = tokio::process::Command::new("/bin/sh")
        .args([
            "-c",
            &format!("{}; status=$?; exit \"$status\"", relay.command()),
        ])
        .env("HERDR_PANE_ID", "w1:p1")
        .env("AGENTDESK_BINDING_CONTEXT", "/stale-context.json")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let root = pane.id().unwrap();
    let mut output = BufReader::new(pane.stdout.take().unwrap());
    let mut pid = String::new();
    await_within(output.read_line(&mut pid), WAIT_CAP)
        .await
        .unwrap();
    let child = pid.trim().parse().unwrap();
    observed.set((root, child)).unwrap();
    assert_ne!(
        root, child,
        "the relay must leave the pane's root shell alive"
    );

    let incarnation = PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: provider.clone(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: logical,
        channel_id: Some(42401),
        owner_runtime_root: relay.plan().owner.runtime_root.clone(),
        host: None,
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    let location = HostedLocation {
        host: "herdr".into(),
        execution_node: endpoint.execution_node,
        endpoint_config_key: endpoint.config_key,
        socket_addr: endpoint.socket_addr,
        named_session: endpoint.herdr_session,
        pane_id: "w1:p1".into(),
    };
    let probe = EvidenceProbe {
        location,
        provider,
        execution_nonce: nonce.clone(),
        launched_at,
        witness: witness.clone(),
    };
    let evidence = host.launch_evidence(&probe).unwrap();
    assert_eq!(
        (
            evidence.binding_nonce,
            evidence.root.pid,
            evidence.provider_process.pid
        ),
        (nonce, root, child)
    );
    let reading = host.read_processes(&host.endpoints[0].1, "w1:p1");
    assert!(matches!(occupant(reading, &HostOs, &witness),
        PaneOccupant::Provider { context, .. } if Path::new(&context) == incarnation.path));
    drop(pane.stdin.take());
    await_within(pane.wait(), WAIT_CAP).await.unwrap();
}

#[path = "launch_policy_tests.rs"]
mod policy;

struct InstanceBootstrapped;

impl ServerProvenance for InstanceBootstrapped {
    fn process_start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        Bootstrapped.process_start(pid)
    }

    fn process_env(&self, _pid: u32, key: &str) -> Result<Vec<String>, RestoreUnverified> {
        let instance = crate::config::test_instance::current().unwrap().unwrap();
        let path = instance.herdr.home.join(match key {
            "HERDR_CONFIG_PATH" => "config.toml",
            "XDG_CONFIG_HOME" => "xdg",
            _ => return Err(RestoreUnverified::NotBootstrapped),
        });
        Ok(vec![path.display().to_string()])
    }

    fn read_config(&self, path: &Path) -> Result<ConfigRead, RestoreUnverified> {
        Bootstrapped.read_config(path)
    }
}

fn instance_launch(server: &Server) -> HerdrLaunchEndpoint {
    let instance = crate::config::test_instance::current().unwrap().unwrap();
    HerdrLaunchEndpoint {
        execution_node: instance.instance_id.clone(),
        config_key: instance.herdr.endpoint_key.clone(),
        socket_addr: server.path.display().to_string(),
        herdr_session: instance.herdr.session.clone(),
    }
}

fn instance_host(server: &Server, process_reads: Arc<AtomicU32>) -> SocketHerdrLaunchHost {
    let instance = crate::config::test_instance::current().unwrap().unwrap();
    let endpoint = HerdrEndpoint::new(
        &instance.instance_id,
        &instance.herdr.endpoint_key,
        &server.path,
        &instance.herdr.session,
    )
    .unwrap()
    .with_herdr_home(&instance.herdr.home)
    .unwrap();
    let mut host = SocketHerdrLaunchHost::new(
        vec![endpoint],
        HerdrSocketConfig {
            io_timeout: Duration::from_millis(500),
            ..HerdrSocketConfig::default()
        },
    );
    host.read_restore =
        |transport, endpoint| read_restore_resume_with(transport, endpoint, &InstanceBootstrapped);
    host.sources.clear();
    let (endpoint, transport) = host.endpoints.pop().unwrap();
    let serving = server.serving.clone();
    let transport = Arc::try_unwrap(transport)
        .unwrap_or_else(|_| panic!("unshared test transport"))
        .with_peer_reader(Box::new(move |_| {
            process_reads.fetch_add(1, Ordering::SeqCst);
            let pid = serving.load(Ordering::SeqCst);
            Ok((pid, start_of(pid)))
        }));
    host.endpoints.push((endpoint, Arc::new(transport)));
    host
}

fn instance_owner() -> Value {
    let instance = crate::config::test_instance::current().unwrap().unwrap();
    let pid = std::process::id();
    json!({
        "schema_version": 1, "instance_id": instance.instance_id,
        "endpoint": {
            "socket": instance.herdr.socket,
            "home": instance.herdr.home,
            "session": instance.herdr.session,
            "endpoint_key": instance.herdr.endpoint_key,
        },
        "binary_sha256": "0".repeat(64),
        "daemon": {"pid": pid, "start_identity": {
            "platform": "darwin", "seconds": 1_000 + u64::from(pid), "micros": 0
        }},
        "workspaces": []
    })
}

fn write_instance_owner(value: &Value) {
    use std::os::unix::fs::PermissionsExt;
    let instance = crate::config::test_instance::current().unwrap().unwrap();
    let path = instance.root.join("runtime/herdr-owner.json");
    std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

struct WirePaneTarget(Option<&'static str>);

impl super::super::wire::HerdrFraming for WirePaneTarget {
    fn encode(&self, call: &HerdrCall) -> Result<Vec<u8>, String> {
        let mut value = serde_json::to_value(call).map_err(|error| error.to_string())?;
        let params = value["params"].as_object_mut().ok_or("missing params")?;
        match self.0 {
            Some(pane) => {
                params.insert("pane_id".into(), json!(pane));
            }
            None => {
                params.remove("pane_id");
            }
        }
        let mut bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    fn read_frame(
        &self,
        reader: &mut dyn BufRead,
        max_bytes: usize,
    ) -> Result<Vec<u8>, super::super::wire::FrameError> {
        super::super::wire::HerdrFraming::read_frame(&LineJsonFraming, reader, max_bytes)
    }
}

#[test]
fn test_instance_socket_launch_records_owned_pair_before_input_and_fences_foreign_receipts() {
    use crate::config::test_instance;
    if !test_instance::requested() {
        let (_temp, root) = test_instance::test_support::fixture();
        let output = crate::config::test_instance::test_support::command(&root)
            .args(["--exact", concat!(module_path!(),
                "::test_instance_socket_launch_records_owned_pair_before_input_and_fences_foreign_receipts")
                .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::")).unwrap(), "--nocapture"])
            .env("AGENTDESK_TEST_MANIFEST", root.join("manifest.json"))
            .env("AGENTDESK_ROOT_DIR", &root)
            .env("AGENTDESK_CONFIG", root.join("config/agentdesk.yaml"))
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
        return;
    }
    test_instance::initialize().unwrap();
    let instance = test_instance::current().unwrap().unwrap();
    let cwd = instance.root.join("workspace");
    std::fs::create_dir(&cwd).unwrap();
    let label = format!("{}-claude-owned", instance.tmux.prefix);
    let owner_path = instance.root.join("runtime/herdr-owner.json");
    let baseline = instance_owner();
    write_instance_owner(&baseline);
    let pair_before_input = Arc::new(AtomicBool::new(false));
    {
        let protocol = Arc::new(AtomicU32::new(22));
        let snapshot_protocol = protocol.clone();
        let observed = pair_before_input.clone();
        let owner_path = owner_path.clone();
        let server_cwd = cwd.clone();
        let server = serve_at(
            instance.herdr.socket.clone(),
            std::process::id(),
            Box::new(move |request, _| match request["method"].as_str() {
                Some("session.snapshot") => json!({"type":"session_snapshot","snapshot":{
                    "version":"0.9.5","protocol":snapshot_protocol.load(Ordering::SeqCst),"panes":[{
                        "pane_id":"w1:p1","workspace_id":"w1","tab_id":"w1:t1","revision":0
                    }]
                }}),
                Some("pane.process_info") => process_info(json!(10), Some(&[20])),
                Some("workspace.create") => json!({"type":"workspace_created", "root_pane":{
                    "pane_id":"w1:p1","workspace_id":"w1","tab_id":"w1:t1","revision":0,"cwd":server_cwd
                }}),
                Some("workspace.rename") => renamed(request),
                Some("pane.send_input") => {
                    let owner: Value =
                        serde_json::from_slice(&std::fs::read(&owner_path).unwrap()).unwrap();
                    observed.store(
                        owner["workspaces"] == json!([{"workspace_id":"w1","pane_id":"w1:p1"}]),
                        Ordering::SeqCst,
                    );
                    json!({"type":"ok"})
                }
                _ => json!({"type":"ok"}),
            }),
        );
        let process_reads = Arc::new(AtomicU32::new(0));
        let host = instance_host(&server, process_reads.clone());
        let endpoint = instance_launch(&server);
        let witness = host
            .restore_resume(&endpoint)
            .admitted_witness()
            .expect("owned E7 off");
        let before = server.methods();
        let call = host.call(HerdrRequest::PaneSendInput {
            pane_id: "unowned:pane".into(),
            text: "sentinel".into(),
            keys: vec!["enter".into()],
        });
        let transport = &host.endpoint(&endpoint).unwrap().1;
        assert_eq!(
            transport.call_with_witness(&call, &witness),
            Err(contract::HerdrTransportError::NotSent(
                "test Herdr request names an unowned workspace".into()
            ))
        );
        assert_eq!(server.methods(), before, "unjournaled pane issued RPC");
        let call = host.call(HerdrRequest::WorkspaceRename {
            workspace_id: "unowned".into(),
            label: label.clone(),
        });
        assert!(matches!(
            transport.call_with_witness(&call, &witness),
            Err(contract::HerdrTransportError::NotSent(_))
        ));
        assert_eq!(server.methods(), before, "unjournaled workspace issued RPC");
        let request = HerdrCreateRequest {
            placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
            endpoint: endpoint.clone(),
            label: label.clone(),
            nonce: "0123456789abcdef0123456789abcdef".into(),
            cwd: cwd.clone(),
            command: "bash /run/launch.sh".into(),
            restore_off_witness: witness.clone(),
        };
        let guard = test_instance::begin_herdr_create(&endpoint, &witness, &label, &cwd)
            .unwrap()
            .unwrap();
        assert_eq!(
            host.create(&request),
            HerdrCreateOutcome::NotSent("test instance host declaration rejected".into())
        );
        assert_eq!(server.methods(), before, "contended create issued RPC");
        drop(guard);
        assert_eq!(
            host.create(&request),
            HerdrCreateOutcome::Created {
                pane_id: "w1:p1".into()
            }
        );
        assert!(pair_before_input.load(Ordering::SeqCst));
        assert!(process_reads.load(Ordering::SeqCst) > 0);
        {
            use crate::db::dispatched_sessions::hosted_execution::{
                HostedState,
                test_support::{owner, record},
            };
            use crate::services::session_host::herdr::pane_probe::test_support::{
                FakeOs, context, env_naming,
            };
            use crate::services::session_host::{HerdrRegistry, PaneProvider, PaneReading};

            let mut stored = record(&owner("1"), &request.nonce, HostedState::Bound);
            stored.location = Some(HostedLocation {
                host: "herdr".into(),
                execution_node: endpoint.execution_node.clone(),
                endpoint_config_key: endpoint.config_key.clone(),
                socket_addr: endpoint.socket_addr.clone(),
                named_session: endpoint.herdr_session.clone(),
                pane_id: "w1:p1".into(),
            });
            let registry = HerdrRegistry::with_transport(
                host.endpoint(&endpoint).unwrap().0.clone(),
                transport.clone(),
            );
            let os = FakeOs::launched(env_naming(&context(&request.nonce)));
            let view = registry.view(&stored).unwrap().with_os(Arc::new(os));
            let before = server.methods().len();
            let reading = view.read_execution();
            assert!(
                matches!(&reading, PaneReading::Present {
                provider: PaneProvider::Execution(process), root,
            } if process.pid == 20 && root.pid == 10),
                "{reading:?}"
            );
            let calls = server.methods();
            assert_eq!(calls[before], "session.snapshot");
            assert!(
                calls[before + 1..]
                    .iter()
                    .all(|method| method == "pane.process_info")
            );
            protocol.store(21, Ordering::SeqCst);
            assert!(matches!(view.read_execution(), PaneReading::Unreadable(_)));
        }
        for target in [Some("unowned:pane"), None] {
            let configured = HerdrEndpoint::new(
                &instance.instance_id,
                &instance.herdr.endpoint_key,
                &server.path,
                &instance.herdr.session,
            )
            .unwrap();
            let transport = HerdrSocketTransport::new(
                &configured,
                HerdrSocketConfig::default(),
                WirePaneTarget(target),
            )
            .with_peer_reader(Box::new(|_| {
                let pid = std::process::id();
                Ok((pid, start_of(pid)))
            }));
            let call = host.call(HerdrRequest::PaneSendInput {
                pane_id: "w1:p1".into(),
                text: "sentinel".into(),
                keys: vec!["enter".into()],
            });
            let before = server.methods();
            assert!(matches!(
                transport.call_with_witness(&call, &witness),
                Err(contract::HerdrTransportError::NotSent(_))
            ));
            assert_eq!(
                server.methods(),
                before,
                "unowned or missing wire target issued RPC"
            );
        }
        let methods = server.methods();
        let created = methods
            .iter()
            .position(|method| method == "workspace.create")
            .unwrap();
        let input = methods
            .iter()
            .position(|method| method == "pane.send_input")
            .unwrap();
        assert!(created < input, "{methods:?}");
        let before = methods;
        assert!(host.channel_panes(&endpoint, &label, &witness).is_err());
        assert_eq!(
            server.methods(),
            before,
            "existing workspace adoption issued RPC"
        );
    }
    for wrong_pid in [true, false] {
        let mut changed = baseline.clone();
        if wrong_pid {
            changed["daemon"]["pid"] = json!(std::process::id() + 1);
        } else {
            changed["daemon"]["start_identity"]["micros"] = json!(1);
        }
        write_instance_owner(&changed);
        let server = serve_at(
            instance.herdr.socket.clone(),
            std::process::id(),
            created(cwd.display().to_string()),
        );
        let reads = Arc::new(AtomicU32::new(0));
        let host = instance_host(&server, reads.clone());
        assert!(
            host.restore_resume(&instance_launch(&server))
                .admitted_witness()
                .is_none()
        );
        let snapshot = host.call(HerdrRequest::SessionSnapshot {});
        let transport = &host.endpoint(&instance_launch(&server)).unwrap().1;
        assert!(matches!(
            transport.call(&snapshot).0,
            Err(contract::HerdrTransportError::NotSent(_))
        ));
        assert!(server.methods().is_empty(), "mismatched identity sent RPC");
        if wrong_pid {
            assert_eq!(
                reads.load(Ordering::SeqCst),
                0,
                "foreign PID read process identity"
            );
        } else {
            assert!(reads.load(Ordering::SeqCst) > 0);
        }
    }
    write_instance_owner(&baseline);
    {
        let foreign = instance.root.join("foreign.sock");
        let listener = UnixListener::bind(&foreign).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = Server {
            path: foreign,
            serving: Arc::new(AtomicU32::new(std::process::id())),
            conns: Arc::new(Mutex::new(Vec::new())),
            pong: Arc::new(Mutex::new(json!({}))),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        };
        let reads = Arc::new(AtomicU32::new(0));
        let host = instance_host(&server, reads.clone());
        assert!(
            host.restore_resume(&instance_launch(&server))
                .admitted_witness()
                .is_none()
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "foreign socket connected"
        );
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
    write_instance_owner(&baseline);
    {
        let foreign_owner = {
            let mut value = baseline.clone();
            value["instance_id"] = json!(uuid::Uuid::new_v4().to_string());
            value
        };
        let owner_path = owner_path.clone();
        let server_cwd = cwd.clone();
        let server = serve_at(
            instance.herdr.socket.clone(),
            std::process::id(),
            Box::new(move |request, _| {
                if request["method"] == "workspace.create" {
                    std::fs::write(&owner_path, serde_json::to_vec(&foreign_owner).unwrap())
                        .unwrap();
                    json!({"type":"workspace_created", "root_pane":{
                        "pane_id":"w2:p2","workspace_id":"w2","tab_id":"w2:t2","revision":0,"cwd":server_cwd
                    }})
                } else {
                    json!({"type":"ok"})
                }
            }),
        );
        let host = instance_host(&server, Arc::new(AtomicU32::new(0)));
        let endpoint = instance_launch(&server);
        let witness = host.restore_resume(&endpoint).admitted_witness().unwrap();
        let request = HerdrCreateRequest {
            placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
            endpoint,
            label,
            nonce: "0123456789abcdef0123456789abcdef".into(),
            cwd,
            command: "bash /run/launch.sh".into(),
            restore_off_witness: witness,
        };
        assert_eq!(unconfirmed_pane(&host.create(&request)), Some("w2:p2"));
        assert_eq!(
            server.request("pane.send_input"),
            None,
            "foreign receipt accepted after create"
        );
    }
}
