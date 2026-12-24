//! Herdr termination fixture with a scripted OS and a fake socket server.

use crate::services::session_host;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::config::session_hosts::BootSessionHosts;
pub use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, ProcessStamp, SourceRef,
};
use crate::services::session_host::herdr_for_test::contract::HerdrTransport;
use crate::services::session_host::herdr_for_test::model::HerdrEndpoint;
use crate::services::session_host::herdr_for_test::observe::RestoreUnverified;
use crate::services::session_host::herdr_for_test::pane_probe::{
    ProcessOs,
    test_support::{FakeOs, NONCE, context, env_naming},
};
use crate::services::session_host::herdr_for_test::provenance::{ProcessStart, StartIdentity};
use crate::services::session_host::herdr_gate_for_test::{HerdrGateRefusal, Mutation};
use crate::services::session_host::herdr_registry_for_test::{
    self as herdr_registry, HerdrRegistry,
};
use crate::services::session_host::herdr_socket_rig_tests::CANONICAL_CONFIG;

pub use super::herdr_termination_rig_socket::{LAUNCHED_PANE, SINGLE_PANE_TERMINATION};
use super::herdr_termination_rig_socket::{
    PANE, PROVIDER, PlacedWorkspace, SHELL, Server, join_for_cleanup, serve,
};

pub const NODE: &str = "mac-mini";
pub const EXECUTION: &str = NONCE;
const FRESH: u32 = 11;
pub(super) const LOGICAL: &str = "AgentDesk-claude-herdr";
pub(super) const TERMINATE_TEST_CHILD: &str = "ADK_HERDR_TERMINATE_TEST_CHILD";

type CloseHook = Box<dyn FnOnce() + Send>;

pub(super) fn start(seconds: u64) -> ProcessStart {
    ProcessStart {
        identity: StartIdentity::Darwin { seconds, micros: 0 },
        wall_clock: UNIX_EPOCH + Duration::from_secs(seconds),
    }
}

fn stamp(pid: u32, seconds: u64) -> ProcessStamp {
    ProcessStamp {
        pid,
        start: format!("darwin:{seconds}.000000"),
    }
}

pub(super) fn stored(server: &Server, state: HostedState) -> HostedExecution {
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: LOGICAL.into(),
        owner_node: "mac-mini".into(),
        runtime_root: "test".into(),
    };
    HostedExecution {
        ownership: Default::default(),
        launch: None,
        schema: 1,
        state,
        execution_nonce: NONCE.into(),
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: "mac-mini".into(),
            endpoint_config_key: "mini".into(),
            socket_addr: server.path.display().to_string(),
            named_session: "agentdesk".into(),
            pane_id: PANE.into(),
        }),
        expected: Some(ExpectedExecution {
            binding_provider: "claude".into(),
            binding_nonce: NONCE.into(),
            root: stamp(SHELL, 1_001),
            provider_process: stamp(PROVIDER, 1_002),
            provenance: "herdr_launch:ppid+env;exec=?".into(),
        }),
        source_ref: SourceRef {
            runtime_root: "test".into(),
            channel: "1".into(),
            provider: "claude".into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: NONCE.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner,
    }
}

pub(super) fn input_hold_active(nonce: &str) -> bool {
    crate::services::claude::herdr_turn::input_holds()
        .unwrap()
        .iter()
        .any(|(held, _)| held == nonce)
}

pub(super) struct LiveTerminateSwitch(crate::config::Config);

impl LiveTerminateSwitch {
    pub(super) fn new() -> Self {
        assert!(std::env::var_os(TERMINATE_TEST_CHILD).is_some());
        let previous = crate::config_live_reload::current()
            .map(|c| (*c).clone())
            .unwrap_or_default();
        let guard = Self(previous);
        guard.set(Some(true));
        guard
    }

    pub(super) fn set(&self, enabled: Option<bool>) {
        let mut config = self.0.clone();
        config.runtime.herdr_terminate_enabled = enabled;
        crate::config_live_reload::install(config);
    }
}

impl Drop for LiveTerminateSwitch {
    fn drop(&mut self) {
        crate::config_live_reload::install(self.0.clone());
    }
}

/// An OS whose launch evidence can be swapped between requests and whose answer for the
/// recorded provider's existence is scripted.
pub(super) struct ScriptedOs {
    inner: Mutex<Arc<dyn ProcessOs>>,
    exists: Result<bool, RestoreUnverified>,
    next_exists: Mutex<Option<Result<bool, RestoreUnverified>>>,
    on_exists: Mutex<Option<CloseHook>>,
}

impl ScriptedOs {
    pub(super) fn new(
        inner: Arc<dyn ProcessOs>,
        exists: Result<bool, RestoreUnverified>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(inner),
            exists,
            next_exists: Mutex::new(None),
            on_exists: Mutex::new(None),
        })
    }
    pub(super) fn swap(&self, inner: Arc<dyn ProcessOs>) {
        *self.inner.lock().unwrap() = inner;
    }
    /// Runs once, inside the next read of whether the recorded provider still exists.
    fn on_exists(&self, hook: CloseHook) {
        *self.on_exists.lock().unwrap() = Some(hook);
    }
    fn fail_next_read(&self) {
        *self.next_exists.lock().unwrap() = Some(Err(RestoreUnverified::ProcessUnreadable));
    }
    fn os(&self) -> Arc<dyn ProcessOs> {
        self.inner.lock().unwrap().clone()
    }
}

impl ProcessOs for ScriptedOs {
    fn has_children(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        self.os().has_children(pid)
    }

    fn exists(&self, _: u32) -> Result<bool, RestoreUnverified> {
        if let Some(hook) = self.on_exists.lock().unwrap().take() {
            hook();
        }
        self.next_exists
            .lock()
            .unwrap()
            .take()
            .unwrap_or(self.exists)
    }
    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified> {
        self.os().parent(pid)
    }
    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        self.os().start(pid)
    }
    fn environ(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        self.os().environ(pid)
    }
    fn exec_path(&self, pid: u32) -> Option<String> {
        self.os().exec_path(pid)
    }
}

/// Re-runs test `path` in a child owning its boot section, O writer list and Herdr
/// provenance (config written before it started); returns whether this is that child.
pub fn in_child(path: &str, channel: u64) -> bool {
    let name = path.split_once("::").unwrap().1;
    if let Some(child) = std::env::var_os(TERMINATE_TEST_CHILD) {
        assert_eq!(child, name);
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let output = child_command(path, channel, home.path()).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.lines().any(|line| line
                .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")),
        "{name}: {}\n{stdout}\n{stderr}",
        output.status
    );
    eprintln!("isolated child verified: {name}; selected=1");
    false
}

pub struct P11TerminationRig {
    server: Server,
    boot: BootSessionHosts,
    os: Arc<ScriptedOs>,
    channel: u64,
}

impl P11TerminationRig {
    /// The server and the boot section for `channel`, installed for this whole child
    /// process; nothing under the runtime root is written yet.
    pub fn boot(channel: u64) -> Self {
        Self::boot_with(channel, false)
    }

    /// As `boot`, with the recorded provider's process read as alive when `provider_alive`.
    pub fn boot_with(channel: u64, provider_alive: bool) -> Self {
        assert!(std::env::var_os(TERMINATE_TEST_CHILD).is_some());
        let server = serve();
        server.vanish_on_close.store(true, Ordering::SeqCst);
        let home = PathBuf::from(std::env::var_os("HERDR_CONFIG_PATH").unwrap());
        let config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "cluster": {"instance_id": NODE},
            "agents": [{"id": "p11-m2", "name": "P11", "channels": {
                "claude": {"id": channel.to_string(), "runtime": "tui"}
            }}],
            "session_hosts": {"herdr": {
                "endpoints": {"mini": {
                    "mode": "user_default",
                    "execution_node": NODE,
                    "socket_path": server.path,
                    "herdr_home": home.parent().unwrap(),
                    "herdr_session": "agentdesk"
                }},
                "channels": {channel.to_string(): "mini"}
            }}
        }))
        .unwrap();
        let boot = BootSessionHosts::from_config(&config).unwrap();
        crate::config::session_hosts::install(&config).unwrap();
        let pending: Arc<dyn ProcessOs> = Arc::new(FakeOs::launched(Vec::new()));
        Self {
            server,
            boot,
            os: ScriptedOs::new(pending, Ok(provider_alive)),
            channel,
        }
    }

    /// Installs this node's registry and an accepting O writer on the calling thread for the
    /// rest of its life; a runtime runs it on every thread it starts.
    pub fn thread_installer(&self) -> impl Fn() + Send + Sync + 'static {
        let (boot, os) = (self.boot.clone(), self.os.clone());
        let mut witness =
            crate::services::session_host::ServerWitness::for_test(std::process::id());
        witness.socket = self.server.path.clone();
        witness.start =
            crate::services::session_host::herdr_for_test::provenance::process_start_for_test(
                std::process::id(),
            )
            .unwrap()
            .identity;
        move || {
            let os: Arc<dyn ProcessOs> = os.clone();
            let registry = HerdrRegistry::build(&boot)
                .with_own_process_policy_for_test()
                .with_reads((Ok(witness.clone()), os));
            std::mem::forget(herdr_registry::force_for_test(registry));
            std::mem::forget(crate::services::herdr_launch::force_writer_accepts(Some(
                true,
            )));
            // Intake's own O readiness read, as a writer that accepts answers it.
            std::mem::forget(
                crate::services::tui_o::cutover::intake_route::test_probe::answer_with(|_| true),
            );
        }
    }

    /// Execution `EXECUTION` in `state` on the server's pane under `session_key`, provider
    /// alive and, unless retired, its hold taken; the live terminate and turn switches on.
    pub async fn bind(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
        state: HostedState,
    ) -> LiveSwitches {
        let held = state != HostedState::Retired;
        self.insert(pool, (token_hash, session_key), state, held, true)
            .await
    }

    /// As `bind` for a Pending execution no attach ever took: no hold, evidence recorded.
    pub async fn bind_never_attached(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
    ) -> LiveSwitches {
        let pending = HostedState::Pending;
        self.insert(pool, (token_hash, session_key), pending, false, true)
            .await
    }

    /// As `bind_never_attached` for a launch whose provider was never proven: no evidence.
    pub async fn bind_without_evidence(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
    ) -> LiveSwitches {
        let pending = HostedState::Pending;
        self.insert(pool, (token_hash, session_key), pending, false, false)
            .await
    }

    /// An existing channel identity whose first hosted execution will come from the launch.
    pub async fn bind_legacy(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
    ) -> LiveSwitches {
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
            .bind(session_key).bind(token_hash).bind(self.channel.to_string())
            .execute(pool).await.unwrap();
        let switches = LiveSwitches(LiveTerminateSwitch::new());
        switches.set_terminate(Some(true));
        switches
    }

    fn record_at_runtime_root(&self, state: HostedState) -> HostedExecution {
        let mut record = stored(&self.server, state);
        record.owner.runtime_root = crate::config::runtime_root()
            .expect("a runtime root for the termination fixture")
            .display()
            .to_string();
        record
            .source_ref
            .runtime_root
            .clone_from(&record.owner.runtime_root);
        record
    }

    async fn insert(
        &self,
        pool: &sqlx::PgPool,
        (token_hash, session_key): (&str, &str),
        state: HostedState,
        held: bool,
        evidence: bool,
    ) -> LiveSwitches {
        let logical = session_key.rsplit_once(':').unwrap().1;
        let marker = session_host::session_temp_path(logical, "host_kind");
        std::fs::write(marker, "herdr").unwrap();
        self.os
            .swap(Arc::new(FakeOs::launched(env_naming(&context(NONCE)))));
        let provider = session_key.split_once('/').unwrap().0;
        let mut record = self.record_as((token_hash, session_key), state, provider);
        if !evidence {
            record.expected = None;
        }
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, $5, 'idle', 'discord_channel', $2, $3, $4)")
            .bind(session_key).bind(token_hash).bind(self.channel.to_string())
            .bind(serde_json::to_value(&record).unwrap()).bind(provider)
            .execute(pool).await.unwrap();
        if held {
            crate::services::claude::herdr_turn::hold(NONCE).unwrap();
        }
        let switches = LiveSwitches(LiveTerminateSwitch::new());
        switches.set_terminate(Some(true));
        switches
    }

    /// The record `bind` stored, as a fresh input target would read it.
    pub fn record(&self, token_hash: &str, session_key: &str) -> HostedExecution {
        let logical = session_key.rsplit_once(':').unwrap().1;
        let mut record = self.record_at_runtime_root(HostedState::Bound);
        record.owner.discord_token_hash = token_hash.into();
        record.owner.channel_id = self.channel.to_string();
        record.owner.logical_key = logical.into();
        record
    }

    /// As `bind`, for an execution of `provider` whose launch context file is `context`.
    pub async fn bind_as(
        &self,
        pool: &sqlx::PgPool,
        (token_hash, session_key): (&str, &str),
        state: HostedState,
        provider: &str,
        context: &std::path::Path,
    ) -> LiveSwitches {
        let logical = session_key.rsplit_once(':').unwrap().1;
        let marker = session_host::session_temp_path(logical, "host_kind");
        std::fs::write(marker, "herdr").unwrap();
        self.os
            .swap(Arc::new(FakeOs::launched(env_naming(context))));
        let record = self.record_as((token_hash, session_key), state, provider);
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5)")
            .bind(session_key).bind(provider).bind(token_hash).bind(self.channel.to_string())
            .bind(serde_json::to_value(&record).unwrap())
            .execute(pool).await.unwrap();
        if state != HostedState::Retired {
            crate::services::claude::herdr_turn::hold(NONCE).unwrap();
        }
        let switches = LiveSwitches(LiveTerminateSwitch::new());
        let mut config = switches.0.0.clone();
        config.runtime.herdr_terminate_enabled = Some(true);
        config.runtime.herdr_turn_enabled = Some(true);
        crate::config_live_reload::install(config);
        switches
    }

    /// The record `bind_as` stores for `provider` in `state`.
    pub fn record_as(
        &self,
        (token_hash, session_key): (&str, &str),
        state: HostedState,
        provider: &str,
    ) -> HostedExecution {
        let logical = session_key.rsplit_once(':').unwrap().1;
        let mut record = self.record_at_runtime_root(state);
        record.owner.provider = provider.into();
        record.owner.discord_token_hash = token_hash.into();
        record.owner.channel_id = self.channel.to_string();
        record.owner.logical_key = logical.into();
        record.expected.as_mut().unwrap().binding_provider = provider.into();
        record.source_ref.provider = provider.into();
        record.source_ref.channel = self.channel.to_string();
        record.source_ref.logical_key = logical.into();
        record
    }

    /// Every write the server received, as `(method, params)`, in order.
    pub fn writes_with_params(&self) -> Vec<(String, Value)> {
        let method = |m: &Value| m["method"].as_str().unwrap_or("").to_owned();
        let writes = self.server.mutations().into_iter();
        writes.map(|m| (method(&m), m["params"].clone())).collect()
    }

    /// Holds the next provider-existence read, which only the service's end check makes
    /// after its close: `arrived` fires there and the read waits until `release` is sent.
    pub fn pause_end_check(&self) -> EndCheckPause {
        let (arrived_tx, arrived) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        self.os.on_exists(Box::new(move || {
            let _ = arrived_tx.send(());
            let _ = wait.recv_timeout(Duration::from_secs(60));
        }));
        EndCheckPause { arrived, release }
    }

    pub fn fail_next_process_read(&self) {
        self.os.fail_next_read();
    }

    /// The recorded pane's provider now names another execution's launch context.
    pub fn run_other_execution(&self) {
        let other = context("fedcba9876543210fedcba9876543210");
        self.os.swap(Arc::new(FakeOs::launched(env_naming(&other))));
    }

    /// A restarted server restored the pane as shell `FRESH` alone.
    pub fn restore_shell(&self) {
        let os = FakeOs::launched(Vec::new()).starting(FRESH, &[start(2_000)]);
        self.os.swap(Arc::new(os));
        let info = json!({"pane_id": PANE, "shell_pid": FRESH,
            "foreground_process_group_id": FRESH, "foreground_processes": [{"pid": FRESH}]});
        let reply = json!({"result": {"type": "pane_process_info", "process_info": info}});
        *self.server.process_info.lock().unwrap() = Some(reply);
    }

    pub fn show_child_tab(&self, logical: &str, nonce: &str, with_parent: bool) {
        *self.server.placed_workspace.lock().unwrap() = Some(PlacedWorkspace {
            label: crate::services::herdr_launch::workspace_marker(logical, nonce),
            token: None,
            child_with_parent: Some(with_parent),
        });
    }

    pub fn pane_gone(&self) -> bool {
        self.server.gone.load(Ordering::SeqCst)
    }

    pub fn show_placed(&self, logical: &str, nonce: &str, token: Option<&str>, live: bool) {
        let label = match token {
            Some(_) => logical.to_owned(),
            None => crate::services::herdr_launch::workspace_marker(logical, nonce),
        };
        *self.server.placed_workspace.lock().unwrap() = Some(PlacedWorkspace {
            label,
            token: token.map(str::to_owned),
            child_with_parent: None,
        });
        self.server.gone.store(false, Ordering::SeqCst);
        let env = if live {
            let context =
                crate::services::tui_prompt_dedupe::binding_context::context_path("claude", nonce)
                    .unwrap();
            env_naming(&context)
        } else {
            Vec::new()
        };
        let seconds = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let mut os = FakeOs::launched(env).starting(SHELL, &[start(seconds)]);
        if !live {
            os.parents.remove(&PROVIDER);
            let info = json!({"pane_id": PANE, "shell_pid": SHELL,
                "foreground_process_group_id": SHELL, "foreground_processes": [{"pid": SHELL}]});
            *self.server.process_info.lock().unwrap() =
                Some(json!({"result": {"type": "pane_process_info", "process_info": info}}));
        } else {
            *self.server.process_info.lock().unwrap() = None;
        }
        self.os.swap(Arc::new(os));
    }

    /// Every write the server received, as `(method, pane_id)`, in order.
    pub fn writes(&self) -> Vec<(String, String)> {
        self.server
            .mutations()
            .into_iter()
            .map(|m| {
                let method = m["method"].as_str().unwrap_or("").to_owned();
                let pane = m["params"]["pane_id"].as_str().unwrap_or("").to_owned();
                (method, pane)
            })
            .collect()
    }
}

/// Restores the live config the child started with.
pub struct LiveSwitches(LiveTerminateSwitch);

impl LiveSwitches {
    /// The live terminate switch set to `enabled`, the turn switch on.
    pub fn set_terminate(&self, enabled: Option<bool>) {
        let mut config = self.0.0.clone();
        config.runtime.herdr_terminate_enabled = enabled;
        config.runtime.herdr_turn_enabled = Some(true);
        crate::config_live_reload::install(config);
    }
}

/// A held end check: the service waits between its close and its retire CAS.
pub struct EndCheckPause {
    pub arrived: tokio::sync::oneshot::Receiver<()>,
    pub release: std::sync::mpsc::Sender<()>,
}

/// Whether the execution's input hold is still taken.
pub fn held() -> bool {
    input_hold_active(NONCE)
}

/// The execution `session_key`'s row records, if it is a readable known record.
pub async fn row(pool: &sqlx::PgPool, session_key: &str) -> Option<(HostedState, String)> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    let lookup = load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(session_key)).await;
    match lookup {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) => Some((record.state, record.execution_nonce)),
            _ => None,
        },
        _ => None,
    }
}

/// A fresh input target of the execution, refused while its termination fence is shut.
pub fn input_pin(record: &HostedExecution) -> Result<(), HerdrGateRefusal> {
    let target = herdr_registry::registry()
        .target(record)
        .ok_or(HerdrGateRefusal::NoStoredExecution)?;
    let pinned = target.pin(Mutation::Input);
    target.discard_pin();
    pinned
}

/// The server's reply to the next write, withheld until `release` is sent or dropped;
/// `reached` fires once that write is at the server. Reads pass straight through.
pub struct WriteHold {
    pub reached: tokio::sync::oneshot::Receiver<()>,
    pub release: std::sync::mpsc::Sender<()>,
    stop: Arc<AtomicBool>,
    /// The server's own socket, moved aside while the relay owns its path.
    real: PathBuf,
    path: PathBuf,
    thread: Option<JoinHandle<()>>,
}

impl Drop for WriteHold {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // A reply still held is let go, so the relay thread can end.
        drop(std::mem::replace(
            &mut self.release,
            std::sync::mpsc::channel().0,
        ));
        if let Some(thread) = self.thread.take() {
            join_for_cleanup(thread);
        }
        let _ = std::fs::rename(&self.real, &self.path);
    }
}

type Held = Option<(
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
)>;

/// Carries one connection's request to `real` and its reply back, holding a write's reply;
/// with `hide`, snapshots list no pane.
fn relay(client: UnixStream, real: &std::path::Path, held: &mut Held, hide: bool) {
    let _ = client.set_nonblocking(false);
    let _ = client.set_read_timeout(Some(Duration::from_secs(3)));
    let mut request = String::new();
    let _ = BufReader::new(&client).read_line(&mut request);
    let Ok(mut server) = UnixStream::connect(real) else {
        return;
    };
    let _ = server.write_all(request.as_bytes());
    let mut reply = String::new();
    let _ = BufReader::new(&server).read_line(&mut reply);
    if let Ok(mut parsed) = serde_json::from_str::<Value>(&reply)
        && hide
        && parsed["result"]["type"] == "session_snapshot"
    {
        parsed["result"]["snapshot"]["panes"] = json!([]);
        reply = format!("{parsed}\n");
    }
    // A witness-only dial carries no request; only a named write is held.
    let write = serde_json::from_str::<Value>(&request).is_ok_and(|request| {
        request["method"].as_str().is_some_and(|method| {
            !matches!(method, "ping" | "session.snapshot" | "pane.process_info")
        })
    });
    if write && let Some((reached, release)) = held.take() {
        let _ = reached.send(());
        let _ = release.recv_timeout(Duration::from_secs(60));
    }
    let mut client = client;
    let _ = client.write_all(reply.as_bytes());
    let _ = client.shutdown(Shutdown::Write);
}

impl P11TerminationRig {
    /// Puts a relay at the server's path that holds the next write's reply.
    pub fn hold_next_write(&self) -> WriteHold {
        self.relay(true, false)
    }

    /// Puts a relay at the server's path under which every pane is gone.
    pub fn hide_panes(&self) -> WriteHold {
        self.relay(false, true)
    }

    fn relay(&self, hold: bool, hide: bool) -> WriteHold {
        let real = self.server.path.with_extension("held");
        std::fs::rename(&self.server.path, &real).unwrap();
        let listener = UnixListener::bind(&self.server.path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (reached_tx, reached) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, target) = (stop.clone(), real.clone());
        let thread = thread::spawn(move || {
            let mut held: Held = hold.then_some((reached_tx, wait));
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((client, _)) => relay(client, &target, &mut held, hide),
                    Err(_) => thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        WriteHold {
            reached,
            release,
            stop,
            real,
            path: self.server.path.clone(),
            thread: Some(thread),
        }
    }

    /// While `required`, a close is answered as Herdr 0.9.3 answers a worktree-group
    /// parent's last pane, and the pane stays.
    pub fn require_confirmation(&self, required: bool) {
        let reply = json!({"error": {
            "code": "confirmation_required",
            "message": "closing this pane would close a worktree group"
        }});
        *self.server.close_reply.lock().unwrap() = required.then_some(reply);
        self.server
            .vanish_on_close
            .store(!required, Ordering::SeqCst);
    }
}

/// The child `in_child` would start for test `path`, its Herdr config written under `home`,
/// for a caller that judges the child's exit itself.
pub fn child_command(path: &str, channel: u64, home: &std::path::Path) -> std::process::Command {
    let name = path.split_once("::").unwrap().1;
    let config = home.join("config.toml");
    std::fs::write(&config, CANONICAL_CONFIG).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(3_600);
    let file = std::fs::File::options().write(true).open(&config).unwrap();
    file.set_modified(old).unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(TERMINATE_TEST_CHILD, name)
        .env("HERDR_CONFIG_PATH", &config)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env_remove(crate::services::herdr_admission::ADMISSION_ENV)
        .env(
            crate::services::tui_o::cutover::test_override::CHANNELS_ENV,
            format!("[[{channel},\"claude_tui\"]]"),
        );
    command
}

/// Whether this process is a terminate test's child.
pub fn is_child() -> bool {
    std::env::var_os(TERMINATE_TEST_CHILD).is_some()
}

/// This thread sees no Herdr endpoint until its installer runs again.
pub fn clear_endpoints_here() {
    let none = BootSessionHosts::from_config(&crate::config::Config::default()).unwrap();
    std::mem::forget(herdr_registry::force_for_test(HerdrRegistry::build(&none)));
}
