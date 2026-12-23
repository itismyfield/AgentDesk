//! Unplaced Pending resolution through the production launch, the socket host and the gate's
//! residue removal, against a server that keeps workspaces, panes and their processes.
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc;

use sqlx::PgPool;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::config::TestEnvVarGuard;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedLookup, HostedOwner, HostedRecord, HostedState,
};
use crate::domain::provider_auth_profile::ProviderAuthOverlay;
use crate::services::claude::herdr_turn::{self, AttachRequest, HerdrTurn, HerdrTurnPorts};
use crate::services::claude_tui::hook_server::HookEvent;
use crate::services::discord::herdr_terminate::route_tests::{current_thread, in_child, switch};
use crate::services::discord::make_shared_data_for_tests;
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::herdr_launch::policy::{
    LaunchGrantStore, PermitFuture, UserDefaultCreateRequest,
};
use crate::services::herdr_launch::unplaced::{ChannelPane, Residue};
use crate::services::herdr_launch::unplaced::{Resolution, Unplaced, resolve_unplaced};
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrLaunchEndpoint, HerdrLaunchHost, HerdrPlacement,
    OwnerPort,
};
use crate::services::herdr_launch::{
    HerdrLaunch, HerdrLaunchCommand, HerdrLaunchOutcome, launch_herdr_session, workspace_marker,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::herdr_for_test::contract::{HerdrTransport, ServerWitness};
use crate::services::session_host::herdr_for_test::launch_host::tests::*;
use crate::services::session_host::herdr_for_test::model::HerdrEndpoint;
use crate::services::session_host::herdr_for_test::observe::RestoreUnverified;
use crate::services::session_host::herdr_for_test::pane_probe::{EvidenceGap, ProcessOs};
use crate::services::session_host::herdr_for_test::provenance::{ProcessStart, StartIdentity};
use crate::services::session_host::herdr_registry_for_test::{
    self as herdr_registry, HerdrRegistry,
};
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within, recv_within};
use poise::serenity_prelude::ChannelId;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, oneshot};

const CHANNEL: u64 = 4_207_563;
const KEY: &str = "AgentDesk-claude-unplaced";
const READS: [&str; 4] = [
    "pane.get",
    "pane.read",
    "pane.process_info",
    "session.snapshot",
];

#[derive(Default)]
struct Tabs {
    child: HashMap<String, (String, String)>,
    duplicate: bool,
    missing: bool,
}

impl Herdr {
    fn snapshot(&self) -> Value {
        let (mut panes, mut tabs, mut spaces) = (vec![], vec![], vec![]);
        for w in &self.workspaces {
            let mut space = w.info();
            let root = format!("{}:t1", w.id);
            let mut root_count = 0;
            let start = tabs.len();
            for p in &w.panes {
                let (tab, cwd) = match self.tabs.child.get(p) {
                    None => {
                        root_count += 1;
                        (root.clone(), "/tmp")
                    }
                    Some((label, cwd)) => {
                        let tab = format!("{p}:child");
                        tabs.push(
                            json!({"workspace_id":w.id,"tab_id":tab,"label":label,"pane_count":1}),
                        );
                        (tab, cwd.as_str())
                    }
                };
                panes.push(
                    json!({"pane_id":p,"workspace_id":w.id,"tab_id":tab,"revision":0,"cwd":cwd}),
                );
            }
            if root_count > 0 {
                tabs.push(json!({"workspace_id":w.id,"tab_id":root,"label":"parent","pane_count":root_count}));
            }
            space["tab_count"] = json!(tabs.len() - start);
            spaces.push(space);
        }
        json!({"type":"session_snapshot","snapshot":{"version":"0.9.3","protocol":22,
            "panes":panes,"workspaces":spaces,"tabs":tabs}})
    }

    fn tab_create(&mut self, params: &Value) -> Value {
        assert_eq!(params["focus"], false);
        let parent = self
            .workspaces
            .iter()
            .find(|w| params["workspace_id"] == w.id)
            .map(|w| w.panes[0].clone());
        let Some(parent) = parent.filter(|_| !self.tabs.missing) else {
            return json!({"error":{"code":"workspace_not_found","message":"missing workspace"}});
        };
        let label = params["label"].as_str().unwrap();
        let cwd = params["cwd"].as_str().unwrap();
        let child = self.split(&parent);
        self.tabs
            .child
            .insert(child.clone(), (label.into(), cwd.into()));
        if self.tabs.duplicate {
            let other = self.split(&parent);
            self.tabs.child.insert(other, (label.into(), cwd.into()));
        }
        let snapshot = self.snapshot();
        let pane = snapshot["snapshot"]["panes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pane_id"] == child)
            .unwrap();
        let tab = snapshot["snapshot"]["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["tab_id"] == pane["tab_id"])
            .unwrap();
        json!({"type":"tab_created","tab":tab,"root_pane":pane})
    }
}

struct Proc {
    parent: u32,
    start: ProcessStart,
    environ: Vec<String>,
    alive: bool,
}

struct Workspace {
    id: String,
    label: String,
    panes: Vec<String>,
    tokens: Value,
}

impl Workspace {
    fn info(&self) -> Value {
        json!({"workspace_id": self.id, "label": self.label, "pane_count": self.panes.len(),
            "tab_count": 1, "tokens": self.tokens})
    }
}

/// What the server holds; a pane write other than input removes its pane.
#[derive(Default)]
struct Herdr {
    tabs: Tabs,
    workspaces: Vec<Workspace>,
    shells: HashMap<String, u32>,
    procs: HashMap<u32, Proc>,
    next: u32,
    lose_reply: Option<&'static str>,
    /// Labels arrive as a launch from before the marker sent them.
    bare_labels: bool,
    /// Removal requests are answered but change nothing.
    ignore_removals: bool,
    creates: usize,
    inputs: usize,
    removed: Vec<String>,
    /// Lets a test drop the launch awaiter before the server acknowledges input.
    on_input: Option<(oneshot::Sender<()>, mpsc::Receiver<()>)>,
}

type Shared = Arc<Mutex<Herdr>>;

fn now_start() -> ProcessStart {
    let wall_clock = SystemTime::now();
    let since = wall_clock.duration_since(SystemTime::UNIX_EPOCH).unwrap();
    ProcessStart {
        identity: StartIdentity::Darwin {
            seconds: since.as_secs(),
            micros: u64::from(since.subsec_micros()),
        },
        wall_clock,
    }
}

impl Herdr {
    fn spawn(&mut self, parent: u32, environ: Vec<String>) -> u32 {
        self.next += 1;
        let pid = 1_000 + self.next;
        let start = now_start();
        let alive = true;
        self.procs.insert(
            pid,
            Proc {
                parent,
                start,
                environ,
                alive,
            },
        );
        pid
    }

    /// A workspace with one pane whose shell is alone in the foreground.
    fn workspace(&mut self, label: &str) -> String {
        self.next += 1;
        let id = format!("w{}", self.next);
        let pane = format!("{id}:p1");
        let shell = self.spawn(1, vec!["HOME=/x".into()]);
        self.shells.insert(pane.clone(), shell);
        let (label, panes) = (label.to_owned(), vec![pane.clone()]);
        self.workspaces.push(Workspace {
            id,
            label,
            panes,
            tokens: Value::Null,
        });
        pane
    }

    /// Another pane in `pane`'s workspace, as a person splits it.
    fn split(&mut self, pane: &str) -> String {
        let shell = self.spawn(1, vec!["HOME=/x".into()]);
        let workspace = self
            .workspaces
            .iter_mut()
            .find(|w| w.panes.iter().any(|p| p == pane));
        let workspace = workspace.unwrap();
        let split = format!("{}:p{}", workspace.id, workspace.panes.len() + 1);
        workspace.panes.push(split.clone());
        self.shells.insert(split.clone(), shell);
        split
    }

    /// The pane's shell runs a provider whose environment names `context`.
    fn run(&mut self, pane: &str, context: &Path) {
        let shell = self.shells[pane];
        let environ = vec![format!("AGENTDESK_BINDING_CONTEXT={}", context.display())];
        self.spawn(shell, environ);
    }

    fn drop_pane(&mut self, pane: &str) {
        for workspace in &mut self.workspaces {
            workspace.panes.retain(|p| p != pane);
        }
        self.workspaces.retain(|w| !w.panes.is_empty());
        if let Some(shell) = self.shells.remove(pane) {
            for proc in self
                .procs
                .iter_mut()
                .filter(|(pid, p)| **pid == shell || p.parent == shell)
            {
                proc.1.alive = false;
            }
        }
    }

    fn foreground(&self, pane: &str) -> Vec<u32> {
        let shell = self.shells[pane];
        let children: Vec<u32> = self
            .procs
            .iter()
            .filter(|(_, p)| p.alive && p.parent == shell)
            .map(|(pid, _)| *pid)
            .collect();
        if children.is_empty() {
            vec![shell]
        } else {
            children
        }
    }

    fn labels(&self) -> Vec<String> {
        self.workspaces.iter().map(|w| w.label.clone()).collect()
    }

    fn reply(&mut self, request: &Value) -> Value {
        let method = request["method"].as_str().unwrap_or("");
        let params = &request["params"];
        let pane = params["pane_id"].as_str().unwrap_or("").to_owned();
        match method {
            "session.snapshot" => self.snapshot(),
            "tab.create" => self.tab_create(params),
            "pane.process_info" => {
                let foreground: Vec<Value> = self
                    .foreground(&pane)
                    .iter()
                    .map(|pid| json!({"pid": pid}))
                    .collect();
                json!({"type": "pane_process_info", "process_info": {"pane_id": pane,
                    "shell_pid": self.shells[&pane], "foreground_processes": foreground}})
            }
            "workspace.create" => {
                self.creates += 1;
                let label = params["label"].as_str().unwrap();
                let label = match self.bare_labels {
                    true => label.split('#').next().unwrap(),
                    false => label,
                };
                let created = self.workspace(label);
                let cwd = params["cwd"].clone();
                json!({"type": "workspace_created", "root_pane": {"pane_id": created,
                    "workspace_id": created.split(':').next(), "tab_id": "t1", "revision": 0, "cwd": cwd}})
            }
            "workspace.report_metadata" | "workspace.rename" => {
                let workspace = self
                    .workspaces
                    .iter_mut()
                    .find(|workspace| params["workspace_id"] == workspace.id)
                    .unwrap();
                if method == "workspace.rename" {
                    workspace.label = params["label"].as_str().unwrap().to_owned();
                    json!({"type": "workspace_info", "workspace": workspace.info()})
                } else {
                    if !self.bare_labels {
                        workspace.tokens = params["tokens"].clone();
                    }
                    json!({"type": "ok"})
                }
            }
            "pane.send_input" => {
                self.inputs += 1;
                let text = params["text"].as_str().unwrap_or("");
                if let Some(context) = text.strip_prefix("provider ") {
                    self.run(&pane, Path::new(context));
                } else if let Some(script) = text
                    .strip_prefix("bash '")
                    .and_then(|s| s.strip_suffix('\''))
                {
                    let script = std::fs::read_to_string(script.replace("'\\''", "'")).unwrap();
                    let context = script
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("export AGENTDESK_BINDING_CONTEXT='")
                                .and_then(|value| value.strip_suffix('\''))
                        })
                        .unwrap();
                    self.run(&pane, Path::new(&context.replace("'\\''", "'")));
                }
                json!({"type": "ok"})
            }
            method if !READS.contains(&method) && !pane.is_empty() => {
                if !self.ignore_removals {
                    self.removed.push(pane.clone());
                    self.drop_pane(&pane);
                }
                json!({"type": "ok"})
            }
            _ => json!({"type": "ok"}),
        }
    }
}

/// The process table behind the server's panes.
struct RigOs(Shared);

impl ProcessOs for RigOs {
    fn exists(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .procs
            .get(&pid)
            .is_some_and(|p| p.alive))
    }
    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified> {
        let herdr = self.0.lock().unwrap();
        herdr
            .procs
            .get(&pid)
            .map(|p| p.parent)
            .ok_or(RestoreUnverified::ProcessUnreadable)
    }
    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        let herdr = self.0.lock().unwrap();
        herdr
            .procs
            .get(&pid)
            .map(|p| p.start)
            .ok_or(RestoreUnverified::ProcessUnreadable)
    }
    fn environ(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        let herdr = self.0.lock().unwrap();
        let found = herdr.procs.get(&pid).map(|p| p.environ.clone());
        found.ok_or(RestoreUnverified::ProcessUnreadable)
    }
    fn has_children(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .procs
            .values()
            .any(|p| p.alive && p.parent == pid))
    }
    fn exec_path(&self, _pid: u32) -> Option<String> {
        None
    }
}

/// A channel's row on PG, the stateful server and a host over it.
struct Rig {
    _root: crate::config::TestRuntimeRootGuard,
    db: crate::db::test_postgres_db::TestPostgresDb,
    pool: PgPool,
    owner: HostedOwner,
    server: Server,
    herdr: Shared,
}

impl Rig {
    async fn new() -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = make_shared_data_for_tests();
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: CHANNEL.to_string(),
            logical_key: KEY.into(),
            owner_node: "mac-mini".into(),
            runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
        };
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                   discord_token_hash, channel_id, hosted_execution)
             VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, NULL)",
        )
        .bind(format!(
            "claude/{}/mac-mini:{KEY}",
            owner.discord_token_hash
        ))
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .execute(&pool)
        .await
        .unwrap();
        let herdr = Shared::default();
        let state = herdr.clone();
        let server = serve(Box::new(move |request, _| {
            let (reply, on_input) = {
                let mut herdr = state.lock().unwrap();
                let reply = herdr.reply(request);
                if let Some(method) = herdr.lose_reply
                    && request["method"] == method
                {
                    herdr.lose_reply = None;
                    return Value::Null;
                }
                let on_input = (request["method"] == "pane.send_input")
                    .then(|| herdr.on_input.take())
                    .flatten();
                (reply, on_input)
            };
            if let Some((signal, release)) = on_input {
                signal.send(()).unwrap();
                recv_within(&release, WAIT_CAP);
            }
            reply
        }));
        Self {
            _root: root,
            db,
            pool,
            owner,
            server,
            herdr,
        }
    }

    fn host(&self) -> Arc<dyn HerdrLaunchHost> {
        let mut host = launch_host(&self.server);
        host.set_process_os_for_test(
            Box::new(RigOs(self.herdr.clone())),
            Duration::from_millis(500),
        );
        Arc::new(host)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Herdr> {
        self.herdr.lock().unwrap()
    }

    /// The production launch; its command starts a provider naming the launch's own context.
    async fn launch(
        &self,
        host: &Arc<dyn HerdrLaunchHost>,
    ) -> Result<HerdrLaunchOutcome, crate::services::herdr_launch::HerdrLaunchError> {
        Self::start(
            &self.pool,
            self.owner.clone(),
            launch_endpoint(&self.server),
            host.clone(),
        )
        .await
    }

    async fn start(
        pool: &PgPool,
        owner: HostedOwner,
        endpoint: HerdrLaunchEndpoint,
        host: Arc<dyn HerdrLaunchHost>,
    ) -> Result<HerdrLaunchOutcome, crate::services::herdr_launch::HerdrLaunchError> {
        let (_dir, cwd) = workdir();
        let launch = HerdrLaunch {
            child: None,
            endpoint: Some(endpoint),
            channel_id: owner.channel_id.parse().ok(),
            owner,
            expected_native_session_id: None,
            resume: false,
            provider_root: None,
            resume_start: None,
        };
        let prepare = |prepared: &PreparedIncarnation| {
            Ok(HerdrLaunchCommand {
                cwd: cwd.clone(),
                command: format!("provider {}", prepared.path.display()),
            })
        };
        launch_herdr_session(pool, launch, prepare, host).await
    }

    async fn resolve(&self, host: &Arc<dyn HerdrLaunchHost>, nonce: &str) -> Resolution {
        let shared = make_shared_data_for_tests();
        let lease = UnplacedLease::try_acquire(shared.as_ref(), ChannelId::new(CHANNEL)).unwrap();
        let endpoint = launch_endpoint(&self.server);
        if let Some(grant) = host.grants().load(&endpoint, nonce).await.unwrap() {
            host.remember_grant(grant);
        }
        let target = Unplaced {
            pool: &self.pool,
            owner: &self.owner,
            nonce,
            endpoint: &endpoint,
            host: host.clone(),
            quiet: Duration::ZERO,
            close_unrecorded: crate::services::discord::HERDR_OWNER_PORT.close_unrecorded,
        };
        resolve_unplaced(&lease, &target).await
    }

    async fn record(&self) -> HostedExecution {
        let raw: Option<Value> =
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
                .bind(CHANNEL.to_string())
                .fetch_one(&self.pool)
                .await
                .unwrap();
        match HostedRecord::decode(raw.as_ref()) {
            HostedRecord::Known(record) => record,
            other => panic!("{other:?}"),
        }
    }

    /// A launch whose create reply is lost after the server made its pane.
    async fn lost_create(&self, host: &Arc<dyn HerdrLaunchHost>) -> String {
        self.state().lose_reply = Some("workspace.create");
        let outcome = self.launch(host).await;
        let Ok(HerdrLaunchOutcome::Indeterminate {
            execution_nonce, ..
        }) = outcome
        else {
            panic!("{outcome:?}");
        };
        execution_nonce
    }

    async fn unrecorded_provider(&self) -> HostedExecution {
        let (started, input) = oneshot::channel();
        let (release, resume) = mpsc::channel();
        self.state().on_input = Some((started, resume));
        let (pool, owner, endpoint, host) = (
            self.pool.clone(),
            self.owner.clone(),
            launch_endpoint(&self.server),
            self.host(),
        );
        let launch = tokio::spawn(async move { Self::start(&pool, owner, endpoint, host).await });
        await_within(input, WAIT_CAP).await.unwrap();
        launch.abort();
        assert!(
            await_within(launch, WAIT_CAP)
                .await
                .unwrap_err()
                .is_cancelled()
        );
        release.send(()).unwrap();
        let pending = self.record().await;
        assert_eq!(pending.state, HostedState::Pending);
        assert!(pending.location.is_none());
        pending
    }

    async fn resolve_after_launch(&self, nonce: &str) -> Resolution {
        let host = self.host();
        poll_within(
            async || match self.resolve(&host, nonce).await {
                Resolution::Held(why) if why == "launch in flight" => Err(why),
                resolution => Ok(resolution),
            },
            WAIT_CAP,
            "launch worker to finish",
        )
        .await
        .unwrap()
    }

    async fn end(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

/// Another execution of this channel, launched earlier, with its own context file.
fn parent_identity(
    rig: &Rig,
    pane: &str,
) -> crate::services::herdr_launch::policy::ParentExecutionIdentity {
    use crate::services::session_host::herdr_for_test::pane_probe::start_text;
    let (nonce, path) = other_execution(rig);
    let mut state = rig.state();
    state.run(pane, &path);
    let stamp = |pid: u32| (pid, start_text(state.procs[&pid].start.identity));
    crate::services::herdr_launch::policy::ParentExecutionIdentity {
        pane: pane.into(),
        provider: "claude".into(),
        nonce,
        root: stamp(state.shells[pane]),
        process: stamp(state.foreground(pane)[0]),
    }
}

fn other_execution(rig: &Rig) -> (String, PathBuf) {
    fresh_execution(rig, None)
}

fn fresh_execution(rig: &Rig, parent: Option<u64>) -> (String, PathBuf) {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let context = BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: KEY.into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: rig.owner.runtime_root.clone(),
        host: None,
        expected_native_session_id: parent.map(|_| uuid::Uuid::new_v4().to_string()),
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: parent.map(|id| format!("claude_thread_writer:{id}")),
        resume_start: None,
    };
    (nonce, PreparedIncarnation::create(context).unwrap().path)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_create_reply_leaves_one_shell_that_is_removed_before_one_fresh_launch_pg() {
    let rig = Rig::new().await;
    let host = rig.host();
    let n = rig.lost_create(&host).await;
    let residue = {
        let herdr = rig.state();
        assert_eq!(
            (herdr.inputs, herdr.labels()),
            (0, vec![workspace_marker(KEY, &n)])
        );
        herdr.workspaces[0].panes[0].clone()
    };
    let personal = rig.state().workspace(KEY);
    let pending = rig.record().await;

    // A removal the server does not carry out is not confirmed: the row stays and nothing launches.
    rig.state().ignore_removals = true;
    let held = rig.resolve(&host, &n).await;
    assert!(
        matches!(held, Resolution::Held(ref why) if why.contains("not confirmed")),
        "{held:?}"
    );
    assert_eq!(rig.record().await, pending);
    rig.state().ignore_removals = false;

    assert_eq!(rig.resolve(&host, &n).await, Resolution::Retired);
    assert_eq!(rig.state().removed, vec![residue]);
    assert_eq!(
        rig.state().workspaces[0].panes.as_slice(),
        std::slice::from_ref(&personal)
    );
    assert_eq!(
        (rig.record().await.state, rig.record().await.execution_nonce),
        (HostedState::Retired, n.clone())
    );

    let fresh = rig.launch(&host).await;
    let Ok(HerdrLaunchOutcome::Launched {
        execution_nonce: m,
        evidence: Ok(()),
        ..
    }) = fresh
    else {
        panic!("{fresh:?}");
    };
    {
        let herdr = rig.state();
        assert_eq!(herdr.labels(), [KEY, KEY]);
        assert_eq!(herdr.workspaces[0].panes, [personal]);
        assert_eq!(herdr.workspaces[1].tokens, json!({"adk_launch": m}));
        assert_eq!((herdr.creates, herdr.inputs), (2, 1));
    }
    rig.end().await;
}

struct TurnPorts<'a> {
    rig: &'a Rig,
    host: Arc<dyn HerdrLaunchHost>,
    home: &'a Path,
    before_launch: RefCell<HostedRecord>,
}

impl HerdrTurnPorts for TurnPorts<'_> {
    fn child(
        &self,
        turn: &crate::services::claude::herdr_turn::HerdrTurn<'_>,
        nonce: &str,
    ) -> Result<Option<Arc<dyn crate::services::claude::herdr_turn::ChildExecution>>, String> {
        crate::services::claude::herdr_turn::child::of(turn, nonce)
    }

    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        Some(self.host.clone())
    }

    fn hook_events(&self) -> broadcast::Receiver<HookEvent> {
        // The old row is still visible here, before the next launch installs its Pending.
        let lookup = Handle::current().block_on(herdr_turn::load(&self.rig.pool, &self.rig.owner));
        let HostedLookup::Found(row) = lookup else {
            panic!("{lookup:?}");
        };
        self.before_launch.replace(row.record);
        broadcast::channel(1).1
    }

    fn attach(&self, _: &AttachRequest<'_>) -> Result<bool, String> {
        panic!("no SessionStart hook was delivered");
    }

    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: &HerdrTarget,
    ) -> Result<(), String> {
        panic!("the scenario starts with a fresh channel");
    }

    fn auth_overlay(&self, _: &str) -> Result<ProviderAuthOverlay, String> {
        Ok(ProviderAuthOverlay {
            home: Some(self.home.to_owned()),
            ..ProviderAuthOverlay::default_for(ProviderKind::Claude)
        })
    }

    fn unplaced_lease(&self, _: &HostedOwner) -> Result<UnplacedLease, String> {
        let shared = make_shared_data_for_tests();
        UnplacedLease::try_acquire(shared.as_ref(), ChannelId::new(CHANNEL))
            .map_err(|_| "transition busy".into())
    }

    fn owner_port(&self) -> OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
}

#[test]
fn unplaced_workspace_setup_reply_loss_recovers_on_the_next_turn_pg() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _runtime = rt.enter();
    let old_quiet = crate::services::herdr_launch::unplaced::QUIET.replace(Some(Duration::ZERO));
    let mut failures = Vec::new();
    for method in ["workspace.report_metadata", "workspace.rename"] {
        let rig = rt.block_on(Rig::new());
        let (_dir, cwd) = workdir();
        let home = tempfile::tempdir().unwrap();
        let claude = home.path().join("claude");
        std::fs::write(&claude, "#!/bin/bash\necho '2.1.0 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
        let binary =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
        let ports = TurnPorts {
            rig: &rig,
            host: rig.host(),
            home: home.path(),
            before_launch: RefCell::new(HostedRecord::Legacy),
        };
        let turn = |row: Option<&HostedRecord>| {
            herdr_turn::dispatch::execute(
                HerdrTurn {
                    pool: &rig.pool,
                    owner: rig.owner.clone(),
                    channel_id: CHANNEL,
                    endpoint: launch_endpoint(&rig.server),
                    row,
                    prompt: "hello",
                    working_dir: cwd.to_str().unwrap(),
                    session_id: None,
                    force_fresh: false,
                    system_prompt: None,
                    model: None,
                    effort: None,
                    fast_mode: None,
                    hook_endpoint: Some("http://127.0.0.1:1".into()),
                    cancel: None,
                },
                &ports,
                mpsc::channel().0,
            )
            .unwrap_err()
        };
        let pending = {
            rig.state().lose_reply = Some(method);
            let error = turn(None);
            assert!(error.contains("Indeterminate"), "{method}: {error}");
            rt.block_on(rig.record())
        };
        assert_eq!(pending.state, HostedState::Pending, "{method}");
        let (pane, shell) = {
            let herdr = rig.state();
            assert_eq!(
                (herdr.lose_reply, herdr.creates, herdr.inputs),
                (None, 1, 0),
                "{method}"
            );
            let pane = herdr.workspaces[0].panes[0].clone();
            let shell = herdr.shells[&pane];
            assert_eq!(herdr.foreground(&pane), [shell]);
            (pane, shell)
        };
        let row = HostedRecord::Known(pending.clone());
        let outcome = turn(Some(&row));
        if !outcome.contains("hook events closed") {
            failures.push((method, outcome));
        } else {
            assert!(
                matches!(&*ports.before_launch.borrow(), HostedRecord::Known(retired)
                if retired.state == HostedState::Retired && retired.execution_nonce == pending.execution_nonce),
                "{method}"
            );
            let fresh = rt.block_on(rig.record());
            assert_ne!(fresh.execution_nonce, pending.execution_nonce, "{method}");
            assert!(fresh.expected.is_some(), "{method}: {fresh:?}");
            let herdr = rig.state();
            assert_eq!(herdr.removed, [pane], "{method}");
            assert!(!herdr.procs[&shell].alive, "{method}");
            assert_eq!((herdr.creates, herdr.inputs), (2, 1), "{method}");
            assert_eq!(
                herdr.procs.values().filter(|proc| proc.parent != 1).count(),
                1,
                "{method}"
            );
        }
        drop(binary);
        rt.block_on(rig.end());
    }
    crate::services::herdr_launch::unplaced::QUIET.set(old_quiet);
    assert!(
        failures.is_empty(),
        "the next turn did not recover: {failures:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pre_marker_launch_whose_provider_started_is_adopted_after_a_restart_pg() {
    let rig = Rig::new().await;
    rig.state().bare_labels = true;
    let pending = rig.unrecorded_provider().await;
    assert_eq!(rig.state().labels(), [KEY]);
    assert_eq!(
        rig.resolve_after_launch(&pending.execution_nonce).await,
        Resolution::Adopted
    );
    let adopted = rig.record().await;
    let pane = rig.state().workspaces[0].panes[0].clone();
    assert_eq!(adopted.state, HostedState::Pending);
    assert_eq!(
        adopted.location.map(|location| location.pane_id),
        Some(pane)
    );
    assert!(adopted.expected.is_some());
    {
        let herdr = rig.state();
        assert_eq!(
            (herdr.creates, herdr.removed.len()),
            (1, 0),
            "no retire, removal or fresh launch"
        );
    }
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unrecorded_launch_adopts_its_provider_beside_a_same_named_workspace_pg() {
    let rig = Rig::new().await;
    let personal = rig.state().workspace(KEY);
    let pending = rig.unrecorded_provider().await;
    let pane = {
        let herdr = rig.state();
        assert_eq!(herdr.labels(), [KEY, KEY]);
        assert_eq!(
            herdr.workspaces[1].tokens,
            json!({"adk_launch": pending.execution_nonce})
        );
        herdr.workspaces[1].panes[0].clone()
    };
    assert_eq!(
        rig.resolve_after_launch(&pending.execution_nonce).await,
        Resolution::Adopted
    );
    let adopted = rig.record().await;
    assert_eq!(adopted.execution_nonce, pending.execution_nonce);
    assert_eq!(adopted.location.unwrap().pane_id, pane);
    assert!(adopted.expected.is_some());
    assert_eq!(rig.state().workspaces[0].panes, [personal]);
    assert!(rig.state().removed.is_empty());
    rig.end().await;
}

/// This node's registry over the rig's server and process table, as the terminate service reads it.
fn registry(rig: &Rig) -> HerdrRegistry {
    let mut host = launch_host(&rig.server);
    let (endpoint, transport) = host.pop_endpoint_for_test().unwrap();
    let os: Arc<dyn ProcessOs> = Arc::new(RigOs(rig.herdr.clone()));
    let witness = transport
        .server_witness()
        .map_err(|_| crate::services::session_host::policy::Unverified::Peer);
    HerdrRegistry::with_transport(endpoint, transport).with_reads((witness, os))
}

/// Requests that named `pane`.
fn requests_to(rig: &Rig, pane: &str) -> usize {
    let conns = rig.server.conns.lock().unwrap();
    let named = |request: &Option<Value>| {
        request
            .as_ref()
            .is_some_and(|r| r["params"]["pane_id"] == pane)
    };
    conns.iter().filter(|(request, _)| named(request)).count()
}

/// The row is as it was, no pane was removed and nothing launched again.
async fn unchanged(rig: &Rig, pending: &HostedExecution, why: &str) {
    assert_eq!(&rig.record().await, pending, "{why}");
    let herdr = rig.state();
    assert!(herdr.removed.is_empty() && herdr.creates == 1, "{why}");
}

#[test]
fn panes_the_resolver_cannot_attribute_hold_the_row_and_are_never_written_pg() {
    let path = concat!(
        module_path!(),
        "::panes_the_resolver_cannot_attribute_hold_the_row_and_are_never_written_pg"
    );
    if !in_child(path) {
        return;
    }
    switch(true);
    current_thread().block_on(async {
        let rig = Rig::new().await;
        let _registry = herdr_registry::force_for_test(registry(&rig));
        let host = rig.host();
        let n = rig.lost_create(&host).await;
        let own = rig.state().workspaces[0].panes[0].clone();
        let contexts =
            PathBuf::from(&rig.owner.runtime_root).join("runtime/binding_contexts/claude");
        let own_context = contexts.join(format!("{n}.json"));
        let (m, m_context) = other_execution(&rig);
        let (orphan, elsewhere, earlier, person, user, split) = {
            let mut herdr = rig.state();
            herdr.run(&own, &own_context);
            let orphan = herdr.workspace(&workspace_marker(KEY, &m));
            herdr.run(&orphan, &m_context);
            let elsewhere = herdr.workspace(&workspace_marker("AgentDesk-claude-elsewhere", &m));
            herdr.run(&elsewhere, &m_context);
            let earlier = herdr.workspace(&workspace_marker(
                KEY,
                &uuid::Uuid::new_v4().simple().to_string(),
            ));
            let person = herdr.workspace("notes");
            let user = herdr.workspace(KEY);
            let split = herdr.split(&own);
            (orphan, elsewhere, earlier, person, user, split)
        };
        let pending = rig.record().await;
        let held = rig.resolve(&host, &n).await;
        assert!(
            matches!(held, Resolution::Held(ref reason) if reason.contains("residue_touched")),
            "{held:?}"
        );
        unchanged(&rig, &pending, "residue_touched").await;
        rig.state().drop_pane(&split);
        // A context this runtime cannot read is not someone else's: the row stays held.
        let m_bytes = std::fs::read(&m_context).unwrap();
        std::fs::write(&m_context, b"{").unwrap();
        let held = rig.resolve(&host, &n).await;
        assert!(matches!(held, Resolution::Held(_)), "{held:?}");
        unchanged(&rig, &pending, "unreadable context").await;
        std::fs::write(&m_context, m_bytes).unwrap();
        // M under another launch's marker is not where its create put it: held, nothing closed.
        let stray = {
            let mut herdr = rig.state();
            let k = uuid::Uuid::new_v4().simple().to_string();
            let stray = herdr.workspace(&workspace_marker(KEY, &k));
            herdr.run(&stray, &m_context);
            stray
        };
        let held = rig.resolve(&host, &n).await;
        assert!(
            matches!(held, Resolution::Held(ref why) if why.contains("another launch's label")),
            "{held:?}"
        );
        unchanged(&rig, &pending, "M under another marker").await;
        {
            let herdr = rig.state();
            for pane in [&own, &orphan, &stray] {
                let running = herdr.foreground(pane);
                let provider = |pid: &u32| herdr.procs[pid].alive && herdr.procs[pid].parent != 1;
                assert!(running.iter().all(provider), "{pane} lives");
            }
        }
        rig.state().drop_pane(&stray);
        // Unrecorded execution M is closed only with the switch on and its end confirmed.
        switch(false);
        let held = rig.resolve(&host, &n).await;
        assert!(
            matches!(held, Resolution::Held(ref why) if why.contains("Disabled")),
            "{held:?}"
        );
        unchanged(&rig, &pending, "switch off").await;
        switch(true);
        rig.state().ignore_removals = true;
        let held = rig.resolve(&host, &n).await;
        assert!(
            matches!(held, Resolution::Held(ref why) if why.contains("not closed")),
            "{held:?}"
        );
        unchanged(&rig, &pending, "close not carried out").await;
        rig.state().ignore_removals = false;
        assert_eq!(rig.resolve(&host, &n).await, Resolution::Adopted);
        let adopted = rig.record().await;
        assert_eq!(
            adopted.location.map(|location| location.pane_id),
            Some(own.clone())
        );
        {
            let herdr = rig.state();
            assert_eq!(
                (&herdr.removed, herdr.creates),
                (&vec![orphan.clone()], 1),
                "M closed once, nothing launched"
            );
            let left: Vec<&String> = herdr.workspaces.iter().flat_map(|w| &w.panes).collect();
            for kept in [&earlier, &person, &own, &elsewhere, &user] {
                assert!(left.contains(&kept), "{kept}: {left:?}");
            }
        }
        for outside in [&person, &elsewhere] {
            assert_eq!(
                requests_to(&rig, outside),
                0,
                "a pane outside the channel's labels is never read or closed"
            );
        }
        rig.end().await;
    });
}

/// Delegates to the socket host, pausing before the channel's panes are read.
struct Paused {
    inner: Arc<dyn HerdrLaunchHost>,
    reached: Mutex<Option<mpsc::Sender<()>>>,
    resume: Mutex<Option<mpsc::Receiver<()>>>,
}

impl HerdrLaunchHost for Paused {
    fn create_permit<'a>(&'a self, endpoint: &'a HerdrLaunchEndpoint) -> PermitFuture<'a> {
        self.inner.create_permit(endpoint)
    }
    fn grants(&self) -> &dyn LaunchGrantStore {
        self.inner.grants()
    }
    fn current_witness(&self, endpoint: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
        self.inner.current_witness(endpoint)
    }
    fn remember_grant(
        &self,
        grant: crate::services::session_host::policy::permit::LaunchAdmissionGrant,
    ) {
        self.inner.remember_grant(grant);
    }
    fn create_user_default(&self, request: &UserDefaultCreateRequest) -> HerdrCreateOutcome {
        self.inner.create_user_default(request)
    }
    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        self.inner.launch_evidence(probe)
    }
    fn unplaced_witness(
        &self,
        endpoint: &HerdrLaunchEndpoint,
        nonce: &str,
    ) -> Result<ServerWitness, String> {
        self.inner.unplaced_witness(endpoint, nonce)
    }
    fn channel_panes(
        &self,
        endpoint: &HerdrLaunchEndpoint,
        key: &str,
        witness: &ServerWitness,
    ) -> Result<Vec<ChannelPane>, String> {
        if let Some(reached) = self.reached.lock().unwrap().take() {
            reached.send(()).unwrap();
            let resume = self.resume.lock().unwrap().take().unwrap();
            resume.recv().unwrap();
        }
        self.inner.channel_panes(endpoint, key, witness)
    }
    fn dispose_residue(
        &self,
        endpoint: &HerdrLaunchEndpoint,
        nonce: &str,
        residue: &Residue,
        admission: Option<&crate::services::session_host::herdr_for_test::WriteAdmission>,
    ) -> Result<(), String> {
        self.inner
            .dispose_residue(endpoint, nonce, residue, admission)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resolver_that_holds_the_lease_excludes_the_next_until_it_retires_pg() {
    let rig = Rig::new().await;
    let host = rig.host();
    let n = rig.lost_create(&host).await;
    let (reached, paused) = mpsc::channel();
    let (resume, resumed) = mpsc::channel();
    let paused_host: Arc<dyn HerdrLaunchHost> = Arc::new(Paused {
        inner: host.clone(),
        reached: Mutex::new(Some(reached)),
        resume: Mutex::new(Some(resumed)),
    });
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(CHANNEL);
    let lease = UnplacedLease::try_acquire(shared.as_ref(), channel).unwrap();
    let holder = {
        let (pool, owner, endpoint, nonce) = (
            rig.pool.clone(),
            rig.owner.clone(),
            launch_endpoint(&rig.server),
            n.clone(),
        );
        tokio::spawn(async move {
            let target = Unplaced {
                pool: &pool,
                owner: &owner,
                nonce: &nonce,
                endpoint: &endpoint,
                host: paused_host,
                quiet: Duration::ZERO,
                close_unrecorded: crate::services::discord::HERDR_OWNER_PORT.close_unrecorded,
            };
            resolve_unplaced(&lease, &target).await
        })
    };
    tokio::task::spawn_blocking(move || paused.recv().unwrap())
        .await
        .unwrap();
    let requests = rig.server.methods().len();
    let next = UnplacedLease::acquire(shared.as_ref(), channel).await;
    assert!(
        next.is_err(),
        "R1 entered the critical section while R2 held the lease"
    );
    assert_eq!(
        rig.server.methods().len(),
        requests,
        "the excluded resolver read nothing"
    );
    assert_eq!(rig.record().await.state, HostedState::Pending);
    resume.send(()).unwrap();
    assert_eq!(holder.await.unwrap(), Resolution::Retired);

    let fresh = rig.launch(&host).await;
    let Ok(HerdrLaunchOutcome::Launched {
        execution_nonce: m, ..
    }) = fresh
    else {
        panic!("{fresh:?}");
    };
    let held = rig.resolve(&host, &n).await;
    assert!(matches!(held, Resolution::Held(_)), "{held:?}");
    let current = rig.record().await;
    assert_eq!(
        (current.state, current.execution_nonce.as_str()),
        (HostedState::Pending, m.as_str())
    );
    assert_eq!(rig.state().labels(), [KEY]);
    assert_eq!(
        rig.state().removed.len(),
        1,
        "only the lost create's shell was removed"
    );
    {
        let herdr = rig.state();
        let pane = &herdr.workspaces[0].panes[0];
        assert!(
            herdr
                .foreground(pane)
                .iter()
                .all(|pid| herdr.procs[pid].alive),
            "M lives"
        );
    }
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn child_tab_uses_the_parent_once_and_adopts_only_one_exact_lost_reply_pg() {
    for (lost, missing, duplicate) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, false, true),
    ] {
        let rig = Rig::new().await;
        let host = rig.host();
        let parent = rig.state().workspace("parent");
        let endpoint = launch_endpoint(&rig.server);
        let witness = host.current_witness(&endpoint).unwrap();
        let identity = parent_identity(&rig, &parent);
        let workspace_id = host
            .parent_workspace(&endpoint, &identity, &witness)
            .unwrap()
            .unwrap();
        let (nonce, context) = other_execution(&rig);
        let marker = workspace_marker(KEY, &nonce);
        let (dir, cwd) = workdir();
        {
            let mut state = rig.state();
            state.lose_reply = lost.then_some("tab.create");
            state.tabs.missing = missing;
            state.tabs.duplicate = duplicate;
        }
        let outcome = host.create_user_default(&UserDefaultCreateRequest {
            endpoint: endpoint.clone(),
            label: KEY.into(),
            nonce,
            cwd,
            placement: HerdrPlacement::ParentTab {
                workspace_id,
                parent: identity,
            },
            command: format!("provider {}", context.display()),
            permit: host.create_permit(&endpoint).await.unwrap(),
        });
        let panes = host.child_panes(&endpoint, &marker, &witness);
        if missing || duplicate {
            assert!(!matches!(outcome, HerdrCreateOutcome::Created { .. }));
            if missing {
                assert!(panes.unwrap().is_empty());
            } else {
                assert!(panes.is_err());
            }
            assert_eq!(rig.state().inputs, 0);
        } else {
            let HerdrCreateOutcome::Created { pane_id } = outcome else {
                panic!("{outcome:?}")
            };
            assert_ne!(pane_id, parent);
            let panes = panes.unwrap();
            assert_eq!(panes.len(), 1);
            assert_eq!(panes[0].pane_id, pane_id);
            assert_eq!(rig.state().inputs, 1);
        }
        assert_eq!(rig.state().labels(), ["parent"]);
        assert_eq!(
            rig.state().workspaces[0].panes.len(),
            if missing {
                1
            } else if duplicate {
                3
            } else {
                2
            }
        );
        assert!(rig.state().shells.contains_key(&parent));
        if lost && !duplicate {
            rig.state().drop_pane(&parent);
            let recovered = host.child_panes(&endpoint, &marker, &witness).unwrap();
            assert!(
                matches!(recovered.as_slice(), [pane] if pane.label == marker && pane.pane_id != parent)
            );
        }
        drop(dir);
        rig.end().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unplaced_child_without_a_created_tab_retires_pg() {
    unplaced_child(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unplaced_child_adopts_its_independent_workspace_pg() {
    unplaced_child(true).await;
}

async fn unplaced_child(created: bool) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, install_pending_pg, test_support,
    };
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

    let rig = Rig::new().await;
    let parent = CHANNEL - 1;
    let endpoint = launch_endpoint(&rig.server);
    let config = serde_json::from_value(json!({
        "server": {},
        "cluster": {"instance_id": endpoint.execution_node},
        "agents": [{"id":"a","name":"A","channels":{"claude":{"id":parent.to_string(),"runtime":"tui"}}}],
        "session_hosts": {"herdr": {
            "endpoints": {(endpoint.config_key.clone()): {
                "mode": "user_default",
                "execution_node": endpoint.execution_node,
                "socket_path": endpoint.socket_addr,
                "herdr_home": rig.owner.runtime_root,
                "herdr_session": endpoint.herdr_session
            }},
            "channels": {(parent.to_string()): endpoint.config_key}
        }}
    })).unwrap();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let _relation = force_relation_for_test(CHANNEL, Relation::Child { parent });
    let parent_pane = rig.state().workspace("parent");
    let (nonce, context) = fresh_execution(&rig, Some(parent));
    let HostedLookup::Found(row) = herdr_turn::load(&rig.pool, &rig.owner).await else {
        panic!("missing child session");
    };
    let pending = test_support::pending(&rig.owner, &nonce);
    assert_eq!(
        install_pending_pg(&rig.pool, &row, pending).await.unwrap(),
        HostedCasOutcome::Written
    );
    let host = rig.host();
    let permit = host.create_permit(&endpoint).await.unwrap();
    host.grants()
        .save(permit.grant_for_test(&nonce))
        .await
        .unwrap();
    if created {
        let pane = rig.state().workspace(&workspace_marker(KEY, &nonce));
        rig.state().run(&pane, &context);
        assert_eq!(rig.resolve(&host, &nonce).await, Resolution::Adopted);
        assert_eq!(rig.record().await.location.unwrap().pane_id, pane);
    } else {
        assert_eq!(rig.resolve(&host, &nonce).await, Resolution::Retired);
        let record = rig.record().await;
        assert_eq!(record.execution_nonce, nonce);
        assert_eq!(record.state, HostedState::Retired);
    }
    assert!(rig.state().shells.contains_key(&parent_pane));
    rig.end().await;
}

#[test]
fn fresh_claude_turn_launches_in_the_verified_parent_workspace_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedLookupKey, bind_pg, load_hosted_execution_pg,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::session_host::{
        HostKind, HostPresence, HostSessionRef, test_support::InjectedPresenceGuard,
    };
    use crate::services::tui_o::cutover;
    use crate::services::turn_host::{TurnHost, for_turn};

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .build()
        .unwrap();
    let rig = rt.block_on(Rig::new());
    let endpoint = launch_endpoint(&rig.server);
    let parent = CHANNEL - 1;
    let parent_owner = HostedOwner {
        channel_id: parent.to_string(),
        logical_key: "AgentDesk-claude-parent-tab-fixture".into(),
        ..rig.owner.clone()
    };
    let session_key = |owner: &HostedOwner| {
        format!(
            "claude/{}/mac-mini:{}",
            owner.discord_token_hash, owner.logical_key
        )
    };
    let parent_key = session_key(&parent_owner);
    let key = session_key(&rig.owner);
    let config: crate::config::Config = serde_json::from_value(json!({
        "server": {},
        "cluster": {"instance_id": endpoint.execution_node},
        "agents": [{"id":"a","name":"A","channels":{"claude":{"id":parent.to_string(),"runtime":"tui"}}}],
        "session_hosts": {"herdr": {
            "endpoints": {(endpoint.config_key.clone()): {
                "mode": "user_default",
                "execution_node": endpoint.execution_node,
                "socket_path": endpoint.socket_addr,
                "herdr_home": rig.owner.runtime_root,
                "herdr_session": endpoint.herdr_session
            }},
            "channels": {(parent.to_string()): endpoint.config_key}
        }}
    })).unwrap();
    let _boot = cutover::test_override::force_channels(&[(parent, ClaudeTui)]);
    let guild_thread = serde_json::from_value(json!({
        "id": CHANNEL.to_string(), "parent_id": parent.to_string(),
        "type": 11, "name": "verified-parent"
    }))
    .unwrap();
    assert!(cutover::record_thread_child(&guild_thread, false));
    let boot = cutover::boot_snapshot().unwrap();
    let _presence = InjectedPresenceGuard::set(
        HostSessionRef {
            kind: HostKind::Tmux,
            name: KEY,
        },
        HostPresence::Missing,
    );
    let (store, era) = crate::services::herdr_launch::o_store_for_test(rig._root.path(), &[parent]);
    store
        .open_channel(&era, parent)
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(1)
        .unwrap();
    let install = move || {
        let root = crate::config::runtime_root().unwrap();
        (
            crate::config::session_hosts::force_config_for_test(&config),
            cutover::test_override::force_boot(boot.clone()),
            crate::services::herdr_launch::force_writer_accepts(Some(true)),
            crate::services::herdr_admission::force_for_test(
                crate::services::herdr_admission::Admission::new(
                    true,
                    Some(root.join("herdr/admission-off")),
                ),
            ),
        )
    };
    let _guards = install();
    thread_local! {
        static SCOPE: RefCell<Option<Box<dyn std::any::Any>>> = const { RefCell::new(None) };
    }
    let launch_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .on_thread_start(move || {
            SCOPE.with(|scope| *scope.borrow_mut() = Some(Box::new(install())))
        })
        .on_thread_stop(|| SCOPE.with(|scope| *scope.borrow_mut() = None))
        .build()
        .unwrap();
    launch_runtime.block_on(async {
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                   discord_token_hash, channel_id)
             VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)",
        )
        .bind(&parent_key)
        .bind(&parent_owner.discord_token_hash)
        .bind(&parent_owner.channel_id)
        .execute(&rig.pool)
        .await
        .unwrap();
        let host = rig.host();
        let HerdrLaunchOutcome::Launched {
            execution_nonce,
            location: parent_location,
            evidence: Ok(()),
        } = Rig::start(
            &rig.pool,
            parent_owner.clone(),
            endpoint.clone(),
            host.clone(),
        )
        .await
        .unwrap()
        else {
            panic!("parent did not start with a verified pane");
        };
        let HostedLookup::Found(row) =
            load_hosted_execution_pg(&rig.pool, HostedLookupKey::SessionKey(&parent_key)).await
        else {
            panic!("parent row missing");
        };
        assert_eq!(
            bind_pg(&rig.pool, &row, &parent_owner, &execution_nonce)
                .await
                .unwrap(),
            HostedCasOutcome::Written
        );
        let TurnHost::Herdr(plan) =
            for_turn(Some(&rig.pool), &ProviderKind::Claude, CHANNEL, Some(&key)).await
        else {
            panic!("fresh child of the live writer parent did not select Herdr");
        };
        let (_dir, cwd) = workdir();
        let turn = HerdrTurn {
            pool: &rig.pool,
            owner: rig.owner.clone(),
            channel_id: CHANNEL,
            endpoint: endpoint.clone(),
            row: None,
            prompt: "first input",
            working_dir: cwd.to_str().unwrap(),
            session_id: None,
            force_fresh: false,
            system_prompt: None,
            model: None,
            effort: None,
            fast_mode: None,
            hook_endpoint: None,
            cancel: None,
        };
        let child = turn
            .plan_child(&plan, Some(&key))
            .unwrap()
            .expect("verified parent grants a child plan");
        let HerdrLaunchOutcome::Launched {
            location: child_location,
            evidence: Ok(()),
            ..
        } = launch_herdr_session(
            &rig.pool,
            HerdrLaunch {
                child: Some(child),
                endpoint: Some(endpoint),
                owner: rig.owner.clone(),
                channel_id: Some(CHANNEL),
                expected_native_session_id: Some(uuid::Uuid::new_v4().to_string()),
                resume: false,
                provider_root: None,
                resume_start: None,
            },
            |prepared| {
                Ok(HerdrLaunchCommand {
                    cwd: cwd.clone(),
                    command: format!("provider {}", prepared.path.display()),
                })
            },
            host,
        )
        .await
        .unwrap()
        else {
            panic!("fresh child did not start");
        };
        let herdr = rig.state();
        assert_eq!(herdr.workspaces.len(), 1);
        assert_ne!(child_location.pane_id, parent_location.pane_id);
        assert_eq!(
            herdr.workspaces[0].panes,
            [parent_location.pane_id, child_location.pane_id],
        );
        assert_eq!(herdr.inputs, 2);
    });
    rt.block_on(rig.end());
}

#[tokio::test(flavor = "multi_thread")]
async fn reused_parent_pane_cannot_receive_a_child_tab_pg() {
    let rig = Rig::new().await;
    let host = rig.host();
    let parent = rig.state().workspace("parent");

    let endpoint = launch_endpoint(&rig.server);
    let witness = host.current_witness(&endpoint).unwrap();
    let identity = parent_identity(&rig, &parent);
    let workspace_id = host
        .parent_workspace(&endpoint, &identity, &witness)
        .unwrap()
        .unwrap();
    let (_, replacement) = other_execution(&rig);
    {
        let mut state = rig.state();
        let shell = state.spawn(1, vec!["HOME=/x".into()]);
        state.shells.insert(parent.clone(), shell);
        state.run(&parent, &replacement);
    }
    let rejected = host
        .parent_workspace(&endpoint, &identity, &witness)
        .is_err();
    let (nonce, context) = other_execution(&rig);
    let (_dir, cwd) = workdir();
    let outcome = host.create_user_default(&UserDefaultCreateRequest {
        endpoint: endpoint.clone(),
        label: KEY.into(),
        nonce,
        cwd,
        placement: HerdrPlacement::ParentTab {
            workspace_id,
            parent: identity,
        },
        command: format!("provider {}", context.display()),
        permit: host.create_permit(&endpoint).await.unwrap(),
    });
    assert_eq!(rig.state().workspaces[0].panes.len(), 1);
    assert_eq!(rig.state().inputs, 0);
    assert!(rejected && !matches!(outcome, HerdrCreateOutcome::Created { .. }));
    rig.end().await;
}
