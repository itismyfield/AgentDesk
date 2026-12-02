//! Unplaced Pending resolution through the production launch, the socket host and the gate's
//! residue removal, against a server that keeps workspaces, panes and their processes.
use std::collections::HashMap;
use std::sync::mpsc;

use sqlx::PgPool;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::config::session_hosts::EndpointMode;
use crate::db::dispatched_sessions::hosted_execution::ExpectedExecution;
use crate::db::dispatched_sessions::hosted_execution::workspace_record::{
    DisplayDue, displays_due_pg,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedRecord, HostedState,
};
use crate::services::discord::herdr_terminate::route_tests::{current_thread, in_child, switch};
use crate::services::discord::make_shared_data_for_tests;
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::herdr_launch::unplaced::{ChannelPane, Residue};
use crate::services::herdr_launch::unplaced::{Resolution, Unplaced, resolve_unplaced};
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrLaunchEndpoint, HerdrLaunchHost,
};
use crate::services::herdr_launch::{
    HerdrLaunch, HerdrLaunchCommand, HerdrLaunchOutcome, launch_herdr_session, workspace_marker,
};
use crate::services::herdr_launch::{clear_epoch, unplaced::display};
use crate::services::session_host::herdr_for_test::contract::{HerdrTransport, ServerWitness};
use crate::services::session_host::herdr_for_test::launch_host::tests::*;
use crate::services::session_host::herdr_for_test::model::HerdrEndpoint;
use crate::services::session_host::herdr_for_test::observe::{
    RestoreResume, RestoreUnverified, read_restore_resume_with,
};
use crate::services::session_host::herdr_for_test::pane_probe::{EvidenceGap, ProcessOs};
use crate::services::session_host::herdr_for_test::provenance::{ProcessStart, StartIdentity};
use crate::services::session_host::herdr_registry_for_test::{
    self as herdr_registry, HerdrRegistry,
};
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use poise::serenity_prelude::ChannelId;

const CHANNEL: u64 = 4_207_563;
const KEY: &str = "AgentDesk-claude-unplaced";
const NAME: &str = "unplaced";
const READS: [&str; 4] = [
    "pane.get",
    "pane.read",
    "pane.process_info",
    "session.snapshot",
];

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
}

/// What the server holds; a pane write other than input removes its pane.
#[derive(Default)]
struct Herdr {
    workspaces: Vec<Workspace>,
    shells: HashMap<String, u32>,
    procs: HashMap<u32, Proc>,
    next: u32,
    lose_create_reply: bool,
    /// Labels arrive as a launch from before the marker sent them.
    bare_labels: bool,
    /// Removal requests are answered but change nothing.
    ignore_removals: bool,
    creates: usize,
    inputs: usize,
    removed: Vec<String>,
    /// Signalled when an input arrives; its reply then waits a moment.
    on_input: Option<mpsc::Sender<()>>,
    /// The next rename waits for a send here (three seconds at most) before it applies.
    hold_rename: Option<mpsc::Receiver<()>>,
    /// Renames are answered but change nothing.
    ignore_renames: bool,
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
        self.workspaces.push(Workspace { id, label, panes });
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
            "session.snapshot" => {
                let panes: Vec<Value> = self
                    .workspaces
                    .iter()
                    .flat_map(|w| {
                        w.panes.iter().map(|p| {
                            json!({"pane_id": p, "workspace_id": w.id,
                        "tab_id": format!("{}:t1", w.id), "revision": 0, "cwd": "/tmp"})
                        })
                    })
                    .collect();
                let workspaces: Vec<Value> = self.workspaces.iter().map(|w| json!({
                    "workspace_id": w.id, "label": w.label, "pane_count": w.panes.len(), "tab_count": 1
                })).collect();
                json!({"type": "session_snapshot", "snapshot": {"version": "0.9.3", "protocol": 22,
                    "panes": panes, "workspaces": workspaces}})
            }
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
            "pane.send_input" => {
                self.inputs += 1;
                let text = params["text"].as_str().unwrap_or("");
                if let Some(context) = text.strip_prefix("provider ") {
                    self.run(&pane, Path::new(context));
                }
                json!({"type": "ok"})
            }
            "workspace.rename" => {
                let named = |w: &&mut Workspace| params["workspace_id"] == w.id.as_str();
                let workspace = self.workspaces.iter_mut().find(named).unwrap();
                if !self.ignore_renames {
                    workspace.label = params["label"].as_str().unwrap().into();
                }
                json!({"type": "workspace_info", "workspace": {"workspace_id": workspace.id,
                    "label": workspace.label, "pane_count": 1, "tab_count": 1}})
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
    fn exec_path(&self, _pid: u32) -> Option<String> {
        None
    }
}

/// A channel's row on PG, the stateful server and a host over it.
struct Rig {
    _root: crate::config::TestRuntimeRootGuard,
    db: crate::db::auto_queue::test_support::TestPostgresDb,
    pool: PgPool,
    owner: HostedOwner,
    server: Server,
    herdr: Shared,
}

impl Rig {
    async fn new() -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
            let lost =
                request["method"] == "workspace.create" && state.lock().unwrap().lose_create_reply;
            let input = request["method"] == "pane.send_input";
            let rename = request["method"] == "workspace.rename";
            if let Some(held) = rename
                .then(|| state.lock().unwrap().hold_rename.take())
                .flatten()
            {
                let _ = held.recv_timeout(Duration::from_secs(3));
            }
            let reply = state.lock().unwrap().reply(request);
            let signal = input
                .then(|| state.lock().unwrap().on_input.take())
                .flatten();
            if let (true, Some(signal)) = (input, signal) {
                let _ = signal.send(());
                std::thread::sleep(Duration::from_millis(300));
            }
            if lost {
                std::thread::sleep(Duration::from_millis(800));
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
        let (_dir, cwd) = workdir();
        let launch = HerdrLaunch {
            endpoint: Some(launch_endpoint(&self.server)),
            owner: self.owner.clone(),
            channel_id: Some(CHANNEL),
            channel_name: Some(NAME.to_owned()),
            expected_native_session_id: None,
            resume: false,
            provider_root: None,
            resume_start: None,
            takeover_ended: crate::services::discord::HERDR_OWNER_PORT.takeover_ended,
        };
        let prepare = |prepared: &PreparedIncarnation| {
            Ok(HerdrLaunchCommand {
                cwd: cwd.clone(),
                command: format!("provider {}", prepared.path.display()),
            })
        };
        launch_herdr_session(&self.pool, launch, prepare, host.clone()).await
    }

    async fn resolve(&self, host: &Arc<dyn HerdrLaunchHost>, nonce: &str) -> Resolution {
        let shared = make_shared_data_for_tests();
        let lease = UnplacedLease::try_acquire(shared.as_ref(), ChannelId::new(CHANNEL)).unwrap();
        let endpoint = launch_endpoint(&self.server);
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
        self.state().lose_create_reply = true;
        let outcome = self.launch(host).await;
        self.state().lose_create_reply = false;
        let Ok(HerdrLaunchOutcome::Indeterminate {
            execution_nonce, ..
        }) = outcome
        else {
            panic!("{outcome:?}");
        };
        // The server's late reply has gone out before anything reads it again.
        tokio::time::sleep(Duration::from_millis(400)).await;
        execution_nonce
    }

    /// A launch whose pane and provider are both recorded.
    async fn launched(&self) -> (String, HostedLocation) {
        let outcome = self.launch(&self.host()).await;
        let Ok(HerdrLaunchOutcome::Launched {
            execution_nonce,
            location,
            evidence: Ok(()),
        }) = outcome
        else {
            panic!("{outcome:?}");
        };
        (execution_nonce, location)
    }

    /// Creates and inputs the server has taken.
    fn calls(&self) -> (usize, usize) {
        let herdr = self.state();
        (herdr.creates, herdr.inputs)
    }

    /// The labels once no workspace shows a marker, or as they stand after five seconds.
    async fn shown_labels(&self) -> Vec<String> {
        for _ in 0..100 {
            if !self
                .state()
                .labels()
                .iter()
                .any(|label| label.contains('#'))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.state().labels()
    }

    /// `nonce`'s workspace record once its display is settled: workspace, successor and display.
    async fn kept(&self, nonce: &str) -> (Option<String>, Option<String>, String) {
        let read = "SELECT workspace_id, successor_nonce, display_state
            FROM herdr_execution_workspaces WHERE execution_nonce = $1";
        let mut kept: (Option<String>, Option<String>, String) = Default::default();
        for _ in 0..100 {
            kept = sqlx::query_as(read)
                .bind(nonce)
                .fetch_one(&self.pool)
                .await
                .unwrap();
            if kept.2 != "requested" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        kept
    }

    async fn end(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

/// Another execution of this channel, launched earlier, with its own context file.
fn other_execution(rig: &Rig) -> (String, PathBuf) {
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
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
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
    assert!(rig.state().workspaces.is_empty());
    assert_eq!(
        (rig.record().await.state, rig.record().await.execution_nonce),
        (HostedState::Retired, n.clone())
    );

    let fresh = rig.launch(&host).await;
    let Ok(HerdrLaunchOutcome::Launched {
        evidence: Ok(()), ..
    }) = fresh
    else {
        panic!("{fresh:?}");
    };
    assert_eq!(rig.shown_labels().await, [NAME], "one pane for the channel");
    assert_eq!(rig.calls(), (2, 1));
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pre_marker_launch_whose_provider_started_is_adopted_after_a_restart_pg() {
    let rig = Rig::new().await;
    rig.state().bare_labels = true;
    let (started, input) = mpsc::channel();
    rig.state().on_input = Some(started);
    let first = rig.host();
    let launch = {
        let (pool, owner, endpoint) = (
            rig.pool.clone(),
            rig.owner.clone(),
            launch_endpoint(&rig.server),
        );
        let host = first.clone();
        tokio::spawn(async move {
            let (_dir, cwd) = workdir();
            let launch = HerdrLaunch {
                endpoint: Some(endpoint),
                owner,
                channel_id: Some(CHANNEL),
                channel_name: Some(NAME.to_owned()),
                expected_native_session_id: None,
                resume: false,
                provider_root: None,
                resume_start: None,
                takeover_ended: crate::services::discord::HERDR_OWNER_PORT.takeover_ended,
            };
            let prepare = |prepared: &PreparedIncarnation| {
                Ok(HerdrLaunchCommand {
                    cwd: cwd.clone(),
                    command: format!("provider {}", prepared.path.display()),
                })
            };
            launch_herdr_session(&pool, launch, prepare, host).await
        })
    };
    // The process ends after the provider started and before its pane is recorded.
    tokio::task::spawn_blocking(move || input.recv().unwrap())
        .await
        .unwrap();
    launch.abort();
    assert!(launch.await.is_err());
    tokio::time::sleep(Duration::from_millis(600)).await;
    let pending = rig.record().await;
    assert_eq!(
        (pending.state, &pending.location),
        (HostedState::Pending, &None)
    );
    assert_eq!(rig.state().labels(), vec![KEY.to_string()]);

    let restarted = rig.host();
    assert_eq!(
        rig.resolve(&restarted, &pending.execution_nonce).await,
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
async fn a_proven_launch_eventually_shows_only_the_channel_name_pg() {
    let rig = Rig::new().await;
    let (nonce, location) = rig.launched().await;
    assert_eq!(rig.shown_labels().await, [NAME]);
    assert_eq!(rig.calls(), (1, 1));
    let workspace = location.pane_id.split(':').next().map(str::to_owned);
    assert_eq!(rig.kept(&nonce).await, (workspace, None, "shown".into()));
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn display_request_write_failure_does_not_orphan_a_launch_pg() {
    let rig = Rig::new().await;
    sqlx::raw_sql(
        "CREATE SEQUENCE display_request_attempt;
         CREATE FUNCTION fail_first_display_request() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF OLD.display_state = 'none' AND NEW.display_state = 'requested'
                AND nextval('display_request_attempt') = 1 THEN
                 RAISE EXCEPTION 'injected display request write failure';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER fail_first_display_request BEFORE UPDATE ON herdr_execution_workspaces
         FOR EACH ROW EXECUTE FUNCTION fail_first_display_request();",
    )
    .execute(&rig.pool)
    .await
    .unwrap();

    let host = rig.host();
    let nonce = match rig.launch(&host).await {
        Err(crate::services::herdr_launch::HerdrLaunchError::Pending(error)) => {
            assert!(error.contains("injected display request write failure"));
            let pending: bool = sqlx::query_scalar(
                "SELECT hosted_execution IS NOT NULL FROM sessions WHERE channel_id = $1",
            )
            .bind(CHANNEL.to_string())
            .fetch_one(&rig.pool)
            .await
            .unwrap();
            assert!(
                !pending,
                "the failed write must roll back pending installation"
            );
            assert_eq!(rig.calls(), (0, 0));
            rig.launched().await.0
        }
        Ok(HerdrLaunchOutcome::Launched {
            execution_nonce,
            evidence: Ok(()),
            ..
        }) => execution_nonce,
        other => panic!("{other:?}"),
    };
    assert_eq!(rig.calls(), (1, 1));
    assert_eq!(rig.shown_labels().await, [NAME]);
    assert_eq!(rig.record().await.execution_nonce, nonce);
    assert_eq!(rig.kept(&nonce).await.2, "shown");
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn display_change_does_not_delay_launch_evidence_pg() {
    let rig = Rig::new().await;
    let (release, held) = mpsc::channel();
    rig.state().hold_rename = Some(held);
    let launched = tokio::time::timeout(Duration::from_secs(3), rig.launched()).await;
    let (nonce, _) = launched.expect("the launch does not wait for its name");
    assert!(rig.record().await.expected.is_some());
    assert_eq!(rig.state().labels(), [workspace_marker(KEY, &nonce)]);
    release.send(()).unwrap();
    assert_eq!(rig.shown_labels().await, [NAME]);
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn clear_drains_or_invalidates_display_effect_pg() {
    let rig = Rig::new().await;
    let (release, held) = mpsc::channel();
    rig.state().hold_rename = Some(held);
    let launching = clear_epoch::Launching::enter_for_test(&rig.owner).unwrap();
    let (nonce, location) = rig.launched().await;
    // The turn's first input is done, so only the display's own permit can hold the clear.
    launching.scope_for_test().finish_start_for_test();
    tokio::time::timeout(Duration::from_secs(5), async {
        while rig.state().hold_rename.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the server received the rename");
    let owner = &rig.owner;
    let clear = clear_epoch::begin_clear(&owner.provider, &owner.discord_token_hash, CHANNEL);
    let idle = clear.wait_idle();
    tokio::pin!(idle);
    let waited = tokio::time::timeout(Duration::from_millis(200), &mut idle).await;
    assert!(waited.is_err(), "a rename already sent is drained");
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), idle)
        .await
        .expect("the sent rename drained");
    // A display the clear came before is not sent.
    let marker = workspace_marker(KEY, &nonce);
    rig.state().workspaces[0].label = marker.clone();
    let name = NAME.to_string();
    let due = DisplayDue {
        owner: owner.clone(),
        nonce,
        location,
        name: Some(name),
    };
    assert!(display::retry(&rig.pool, &rig.host(), &due).await.is_err());
    assert_eq!(rig.state().labels(), [marker]);
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn clear_during_pg_display_admission_sends_no_rename() {
    let rig = Rig::new().await;
    sqlx::raw_sql(
        "CREATE FUNCTION hold_display_admission() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock(853701);
             RETURN NEW;
         END $$;
         CREATE TRIGGER hold_display_admission BEFORE UPDATE OF workspace_id
             ON herdr_execution_workspaces FOR EACH ROW
             WHEN (OLD.workspace_id IS NULL AND NEW.workspace_id IS NOT NULL)
             EXECUTE FUNCTION hold_display_admission()",
    )
    .execute(&rig.pool)
    .await
    .unwrap();
    let mut gate = rig.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(853701)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let (nonce, _) = rig.launched().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let admission_waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event = 'advisory'
                   AND query LIKE 'UPDATE herdr_execution_workspaces%')",
            )
            .fetch_one(&rig.pool)
            .await
            .unwrap();
            if admission_waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("display worker reached its DB admission");

    let owner = &rig.owner;
    let clear = clear_epoch::begin_clear(&owner.provider, &owner.discord_token_hash, CHANNEL);
    assert!(clear.overlapped_startup());
    gate.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), clear.wait_idle())
        .await
        .expect("display worker drained");

    let renames = rig
        .server
        .methods()
        .iter()
        .filter(|method| *method == "workspace.rename")
        .count();
    let labels = rig.state().labels();
    rig.end().await;
    assert_eq!(renames, 0, "clear won while DB admission was blocked");
    assert_eq!(labels, [workspace_marker(KEY, &nonce)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn renamed_predecessor_survives_successor_commit_and_row_delete_pg() {
    let rig = Rig::new().await;
    let (m, location) = rig.launched().await;
    assert_eq!(rig.shown_labels().await, [NAME]);
    let retire = "UPDATE sessions SET hosted_execution =
        jsonb_set(hosted_execution, '{state}', '\"retired\"')";
    sqlx::query(retire).execute(&rig.pool).await.unwrap();
    let (n, _) = rig.launched().await;
    assert_eq!(rig.shown_labels().await, [NAME, NAME]);
    let workspace = location.pane_id.split(':').next().map(str::to_owned);
    let kept = (workspace, Some(n.clone()), "shown".to_string());
    assert_eq!(rig.kept(&m).await, kept);
    let delete = "DELETE FROM sessions";
    sqlx::query(delete).execute(&rig.pool).await.unwrap();
    assert_eq!(rig.kept(&m).await, kept);
    let address = "SELECT location FROM herdr_execution_workspaces WHERE execution_nonce = $1";
    let kept_at: Value = sqlx::query_scalar(address)
        .bind(&m)
        .fetch_one(&rig.pool)
        .await
        .unwrap();
    assert_eq!(kept_at, serde_json::to_value(&location).unwrap());
    assert_eq!(rig.kept(&n).await.2, "shown");
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn adopt_and_probe_again_retry_display_in_same_process_pg() {
    let rig = Rig::new().await;
    let host = rig.host();
    let refuse = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
          IF NEW.hosted_execution->'location'->>'pane_id' IS NOT NULL THEN RAISE 'refused'; END IF;
          RETURN NEW; END $$;
        CREATE TRIGGER refuse BEFORE UPDATE ON sessions FOR EACH ROW EXECUTE FUNCTION refuse()";
    sqlx::raw_sql(refuse).execute(&rig.pool).await.unwrap();
    let outcome = rig.launch(&host).await;
    let Ok(HerdrLaunchOutcome::Indeterminate {
        execution_nonce: n, ..
    }) = outcome
    else {
        panic!("{outcome:?}");
    };
    let allow = "DROP TRIGGER refuse ON sessions";
    sqlx::raw_sql(allow).execute(&rig.pool).await.unwrap();
    // The first rename after the adoption does not take; the record keeps asking for it.
    rig.state().ignore_renames = true;
    assert_eq!(rig.resolve(&host, &n).await, Resolution::Adopted);
    let tried = || {
        let tail = [
            "workspace.rename".to_string(),
            "session.snapshot".to_string(),
        ];
        rig.server.methods().ends_with(&tail)
    };
    for _ in 0..300 {
        if tried() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(tried(), "the adoption asks for the name");
    rig.state().ignore_renames = false;
    let due = displays_due_pg(&rig.pool, "mac-mini").await.unwrap();
    assert_eq!(due.iter().map(|due| &due.nonce).collect::<Vec<_>>(), [&n]);
    assert_eq!(
        display::retry(&rig.pool, &host, &due[0]).await,
        Ok(NAME.into())
    );
    assert_eq!(rig.state().labels(), [NAME]);
    assert_eq!(rig.calls(), (1, 1));
    assert!(
        displays_due_pg(&rig.pool, "mac-mini")
            .await
            .unwrap()
            .is_empty()
    );
    rig.end().await;
}

/// This node's registry over the rig's server and process table, as the terminate service reads it.
fn registry(rig: &Rig) -> HerdrRegistry {
    let mut host = launch_host(&rig.server);
    let (endpoint, transport) = host.pop_endpoint_for_test().unwrap();
    let os: Arc<dyn ProcessOs> = Arc::new(RigOs(rig.herdr.clone()));
    HerdrRegistry::with_transport(endpoint, transport).with_reads((bootstrapped_e7, os))
}

fn bootstrapped_e7(transport: &dyn HerdrTransport, endpoint: &HerdrEndpoint) -> RestoreResume {
    read_restore_resume_with(transport, endpoint, &Bootstrapped)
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
        for (why, removed) in [("residue_touched", split), ("legacy_unattributed", user)] {
            let held = rig.resolve(&host, &n).await;
            assert!(
                matches!(held, Resolution::Held(ref reason) if reason.contains(why)),
                "{why}: {held:?}"
            );
            unchanged(&rig, &pending, why).await;
            rig.state().drop_pane(&removed);
        }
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
            for kept in [&earlier, &person, &own, &elsewhere] {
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
    fn mode(&self, endpoint: &HerdrLaunchEndpoint) -> EndpointMode {
        self.inner.mode(endpoint)
    }
    fn restore_resume(&self, endpoint: &HerdrLaunchEndpoint) -> RestoreResume {
        self.inner.restore_resume(endpoint)
    }
    fn create(
        &self,
        request: &crate::services::herdr_launch::HerdrCreateRequest,
    ) -> HerdrCreateOutcome {
        self.inner.create(request)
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
    ) -> Result<(), String> {
        self.inner.dispose_residue(endpoint, nonce, residue)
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
    assert_eq!(rig.shown_labels().await, [NAME]);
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
