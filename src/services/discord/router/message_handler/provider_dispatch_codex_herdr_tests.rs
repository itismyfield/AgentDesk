//! The Codex Herdr turn from its entries: both switches at intake and dispatch, then the cold
//! start over an in-process Herdr socket, a PG row, the hook receiver and the production attach.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::PgPool;

use super::herdr::BootPorts;
use super::*;
use crate::config::{TestEnvVarGuard as Guard, TestRuntimeRootGuard};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedOwner, HostedRecord, HostedState,
};
use crate::services::claude_tui::hook_server::observation_ingress::tests::Ingress;
use crate::services::codex::herdr_turn::{self, CodexHerdrPorts, CodexHerdrTurn};
use crate::services::herdr_admission::{Admission, ForcedAdmission, force_for_test};
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest, HerdrLaunchEndpoint, HerdrLaunchHost,
};
use crate::services::session_host::herdr_socket_rig_tests::{
    HerdrRig, KEY, NODE, PANE, PROVIDER, SESSION,
};
use crate::services::session_host::{self, EvidenceGap, HerdrTarget, RestoreResume, ServerWitness};
use crate::services::tui_o::writer::test_support::{O_CHANNEL, ODrive};
use crate::services::tui_prompt_dedupe::binding_context::HookBindingEnvelope;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;

const CHANNEL: u64 = O_CHANNEL;
const TOKEN: &str = "discord_0123456789abcdef";
const LIMIT: Duration = Duration::from_secs(30);
/// An empty compact composer as Codex 0.160 draws it: a bare `›` with the status row below.
const READY: &str = "earlier output\n\n›\n\n  gpt-5.5 xhigh · /fixture/workspace";
/// The launch's Herdr side: E7 off, one created pane, its evidence; it reports each nonce.
struct Launcher {
    rig: Arc<HerdrRig>,
    parent: Option<u64>,
    creates: AtomicUsize,
    nonces: Mutex<Vec<String>>,
    /// The next create never reaches the server.
    unsent: AtomicBool,
}

impl HerdrLaunchHost for Launcher {
    fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
        crate::config::session_hosts::EndpointMode::LegacyDedicated
    }

    fn restore_resume(&self, _endpoint: &HerdrLaunchEndpoint) -> RestoreResume {
        RestoreResume::Off {
            witness: ServerWitness::for_test(1),
        }
    }

    fn parent_workspace(
        &self,
        _: &HerdrLaunchEndpoint,
        parent: &crate::services::herdr_launch::policy::ParentExecutionIdentity,
        _: &ServerWitness,
    ) -> Result<String, String> {
        if parent.pane == "parent-pane" {
            Ok("parent-workspace".into())
        } else {
            Err("unknown parent pane".into())
        }
    }

    fn create(&self, request: &HerdrCreateRequest) -> HerdrCreateOutcome {
        if self.parent.is_some()
            && !matches!(&request.placement, crate::services::herdr_launch::HerdrPlacement::ParentTab { workspace_id, parent } if workspace_id == "parent-workspace" && parent.pane == "parent-pane")
        {
            return HerdrCreateOutcome::NotSent("expected tab in parent workspace".into());
        }
        self.creates.fetch_add(1, Ordering::SeqCst);
        if self.unsent.swap(false, Ordering::SeqCst) {
            return HerdrCreateOutcome::NotSent("connect refused".into());
        }
        HerdrCreateOutcome::Created {
            pane_id: PANE.into(),
        }
    }

    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        let nonce = probe.execution_nonce.clone();
        self.rig.run_provider(&context_of(&nonce), false);
        self.rig.foreground(&[PROVIDER]);
        self.rig.show_panes(&[PANE]);
        self.rig.answer("pane.read", Value::Null);
        self.nonces.lock().unwrap().push(nonce.clone());
        let stamp = |pid, seconds| crate::db::dispatched_sessions::hosted_execution::ProcessStamp {
            pid,
            start: format!("darwin:{seconds}.000000"),
        };
        Ok(ExpectedExecution {
            binding_provider: "codex".into(),
            binding_nonce: nonce,
            root: stamp(10, 1_001),
            provider_process: stamp(20, 1_002),
            provenance: "herdr_launch:ppid+env;exec=?".into(),
        })
    }
}

/// The production attach, with this test's launch host; each attach logs the pane writes and
/// whether SessionStart was sent as it began, and may first let O post what it owes.
struct Ports<'a> {
    boot: BootPorts<'a>,
    endpoint: HerdrLaunchEndpoint,
    launcher: Arc<Launcher>,
    rig: &'a HerdrRig,
    started: &'a AtomicBool,
    attaches: Mutex<Vec<(usize, bool)>>,
    o: Option<&'a Mutex<Option<ODrive>>>,
    posted_before_attach: Mutex<Vec<Vec<String>>>,
}

impl CodexHerdrPorts for Ports<'_> {
    fn owner_port(&self) -> crate::services::herdr_launch::OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        Some(self.launcher.clone())
    }

    fn save_settings_resume(
        &self,
        record: &HostedExecution,
        native: String,
    ) -> Result<String, String> {
        self.boot.save_settings_resume(record, native)
    }

    fn cancel_settings_resume(&self, operation: String) -> Result<(), String> {
        self.boot.cancel_settings_resume(operation)
    }

    fn effort_resume(&self) -> Result<Option<herdr_turn::restart_intent::EffortResume>, String> {
        self.boot.effort_resume()
    }

    fn unplaced_lease(
        &self,
        owner: &HostedOwner,
    ) -> Result<crate::services::discord::session_transition::UnplacedLease, String> {
        CodexHerdrPorts::unplaced_lease(&self.boot, owner)
    }

    fn attach(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        source: &SourceId,
        target: &HerdrTarget,
    ) -> Result<bool, String> {
        let seen = (self.rig.sends().len(), self.started.load(Ordering::SeqCst));
        self.attaches.lock().unwrap().push(seen);
        if let Some(o) = self.o {
            let mut o = o.lock().unwrap();
            let drive = o.get_or_insert_with(ODrive::new);
            let posts = tokio::runtime::Handle::current().block_on(drive.step());
            self.posted_before_attach.lock().unwrap().push(posts);
        }
        CodexHerdrPorts::attach(&self.boot, owner, record, source, target)
    }

    fn confirm_bound(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        target: &HerdrTarget,
    ) -> Result<(), String> {
        CodexHerdrPorts::confirm_bound(&self.boot, owner, record, target)
    }
}

/// A Codex channel's canonical row on PG, its Herdr endpoint, hook receiver, Codex home and a
/// Codex CLI that advertises hooks and daemon isolation unless `help` says otherwise.
struct Fixture {
    ingress: Ingress,
    rt: tokio::runtime::Runtime,
    db: Option<crate::db::test_postgres_db::TestPostgresDb>,
    pool: PgPool,
    owner: HostedOwner,
    rig: Arc<HerdrRig>,
    cwd: PathBuf,
    home: PathBuf,
    started: AtomicBool,
    finished: AtomicBool,
    cancel: Mutex<Arc<CancelToken>>,
    /// Installs C2a for the next turns whatever the tag says; each strict turn logs its attempts.
    strict: AtomicBool,
    attempts: Mutex<Vec<i64>>,
    /// The next turns are the retired canary's bootstrap launch.
    bootstrap: AtomicBool,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    _endpoint: crate::services::claude_tui::hook_server::HookEndpointGuard,
    _guards: Vec<Guard>,
    _endpoint_lock: std::sync::MutexGuard<'static, ()>,
    _root: TestRuntimeRootGuard,
}

impl Fixture {
    fn with_root(tag: &str, root: TestRuntimeRootGuard) -> Self {
        Self::with_parent(tag, root, None)
    }

    fn with_parent(tag: &str, root: TestRuntimeRootGuard, parent: Option<u64>) -> Self {
        let help = "--dangerously-bypass-hook-trust --no-daemon";
        let endpoint_lock = crate::services::claude_tui::hook_server::ENDPOINT_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap().join("codex-home");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        let codex = dir.path().join("codex");
        let stub = format!(
            "#!/bin/bash\nif [ \"$1\" = --version ]; then echo 'codex-cli 0.160.0'\n\
             elif [ \"$1 $2\" = 'resume --help' ]; then echo '{help}'\n\
             else printf 'home=%s\\n' \"$CODEX_HOME\"; printf 'arg=%s\\n' \"$@\"; env; fi\n"
        );
        std::fs::write(&codex, stub).unwrap();
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(&codex, executable).unwrap();
        let guards = vec![
            Guard::set_path_after_shared_test_env_lock("AGENTDESK_CODEX_PATH", &codex),
            Guard::set_path_after_shared_test_env_lock("CODEX_HOME", &home),
            Guard::set_value_after_shared_test_env_lock(
                "AGENTDESK_CODEX_DIRECT_TUI_HOOKS",
                "1".as_ref(),
            ),
        ];
        let endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
            "http://127.0.0.1:9".into(),
        );
        let ingress = Ingress::new();
        let rig = Arc::new(HerdrRig::start());
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        if let Some(parent) = parent {
            let rig = rig.clone();
            thread_local! {
                static CHILD_SCOPE: std::cell::RefCell<Option<Box<dyn std::any::Any>>> = const { std::cell::RefCell::new(None) };
            }
            builder
                .on_thread_start(move || {
                    CHILD_SCOPE.set(Some(Box::new(followup::child_scope(parent, &rig))));
                })
                .on_thread_stop(|| CHILD_SCOPE.set(None));
        }
        let rt = builder.worker_threads(2).enable_all().build().unwrap();
        let owner = HostedOwner {
            provider: "codex".into(),
            discord_token_hash: TOKEN.into(),
            channel_id: CHANNEL.to_string(),
            logical_key: format!("AgentDesk-codex-p10-{tag}"),
            owner_node: NODE.into(),
            runtime_root: "/adk/runtime".into(),
        };
        let (db, pool) = rt.block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id)
                 VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3)",
            )
            .bind(format!("codex/{TOKEN}/{NODE}:{}", owner.logical_key))
            .bind(TOKEN)
            .bind(CHANNEL.to_string())
            .execute(&pool)
            .await
            .unwrap();
            (db, pool)
        });
        let cwd = tempfile::tempdir().unwrap();
        Self {
            ingress,
            rt,
            db: Some(db),
            pool,
            owner,
            rig,
            cwd: cwd.path().canonicalize().unwrap(),
            home,
            started: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            cancel: Mutex::new(Arc::new(CancelToken::new())),
            strict: AtomicBool::new(false),
            attempts: Mutex::default(),
            bootstrap: AtomicBool::new(false),
            _dirs: (dir, cwd),
            _endpoint: endpoint,
            _guards: guards,
            _endpoint_lock: endpoint_lock,
            _root: root,
        }
    }

    fn admitted(tag: &str) -> Self {
        Self::with_root(tag, TestRuntimeRootGuard::new())
    }

    fn model_selection_env(
        &self,
        terminate: Option<bool>,
    ) -> (Guard, Guard, crate::config_live_reload::TestLiveGuard) {
        let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config_live_reload::current()
            .map(|config| (*config).clone())
            .unwrap_or_default();
        config.runtime.herdr_codex_turn_enabled = Some(true);
        config.runtime.herdr_terminate_enabled = terminate;
        crate::config_live_reload::install(config);
        (
            Guard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG"),
            Guard::set_path_after_shared_test_env_lock("HOME", &self.home),
            live,
        )
    }

    fn reasoning_effort(&self, effort: &str) -> Guard {
        Guard::set_value_after_shared_test_env_lock(
            "AGENTDESK_CODEX_REASONING_EFFORT",
            effort.as_ref(),
        )
    }

    fn logical(&self) -> &str {
        &self.owner.logical_key
    }

    fn launcher(&self, parent: Option<u64>) -> Arc<Launcher> {
        Arc::new(Launcher {
            rig: self.rig.clone(),
            parent,
            creates: AtomicUsize::new(0),
            nonces: Mutex::default(),
            unsent: AtomicBool::new(false),
        })
    }

    fn ports<'a>(&'a self, launcher: &Arc<Launcher>) -> Ports<'a> {
        Ports {
            endpoint: HerdrLaunchEndpoint {
                execution_node: NODE.into(),
                config_key: KEY.into(),
                socket_addr: self.rig.socket().display().to_string(),
                herdr_session: SESSION.into(),
            },
            boot: BootPorts {
                pool: &self.pool,
                channel_id: CHANNEL,
                shared: None,
            },
            launcher: launcher.clone(),
            rig: &self.rig,
            started: &self.started,
            attaches: Mutex::default(),
            o: None,
            posted_before_attach: Mutex::default(),
        }
    }

    fn record(&self) -> HostedRecord {
        let raw: Option<Value> = self.rt.block_on(async {
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
                .bind(CHANNEL.to_string())
                .fetch_one(&self.pool)
                .await
                .unwrap()
        });
        HostedRecord::decode(raw.as_ref())
    }

    fn row(&self) -> Option<HostedState> {
        match self.record() {
            HostedRecord::Known(record) => Some(record.state),
            _ => None,
        }
    }

    /// The launched pane runs its provider and shows a ready composer; `None` once the turn ended.
    fn start_provider(&self, launcher: &Launcher, ready: bool) -> Option<String> {
        if !wait_for(&self.finished, "launch evidence", || {
            !launcher.nonces.lock().unwrap().is_empty()
        }) {
            return None;
        }
        let nonce = launcher.nonces.lock().unwrap()[0].clone();
        if ready {
            self.rig.answer("pane.read", screen(READY));
        }
        Some(nonce)
    }

    /// A new rollout of `session` under the Codex home, holding only its header.
    fn rollout(&self, session: &str) -> PathBuf {
        let path = self.home.join(format!(
            "sessions/2026/10/07/rollout-2026-10-07T07-00-00-{session}.jsonl"
        ));
        let header = json!({"timestamp": "2026-10-07T07:00:00.000Z", "type": "session_meta",
            "payload": {"id": session, "session_id": session, "cwd": self.cwd,
                "originator": "codex-tui", "cli_version": "0.160.0", "source": "cli"}});
        append(&path, &[header]);
        path
    }

    /// SessionStart(startup) of `session`, relayed with the launch context at `context`.
    fn session_start(&self, context: &Path, session: &str, path: &Path) -> u16 {
        self.session_hook(context, session, path, "startup")
    }

    fn session_hook(&self, context: &Path, session: &str, path: &Path, source: &str) -> u16 {
        let envelope = HookBindingEnvelope::capture_from_env("codex", |name| {
            (name == "AGENTDESK_BINDING_CONTEXT").then(|| context.as_os_str().to_owned())
        });
        let payload = json!({"session_id": session, "source": source,
            "hook_event_name": "SessionStart", "cwd": self.cwd, "transcript_path": path});
        let uri = format!("/hooks/codex/SessionStart?session_id={session}");
        self.started.store(true, Ordering::SeqCst);
        let envelope = envelope.encode().unwrap();
        self.ingress
            .send_envelope(&uri, &payload, None, Some(&envelope))
            .0
    }

    /// The pane's provider takes the one prompt, logs its start, then answers it in full.
    fn answer(&self, nonce: &str) -> Option<(String, PathBuf)> {
        if !wait_for(&self.finished, "the prompt", || self.rig.sends().len() == 2) {
            return None;
        }
        let session = uuid::Uuid::new_v4().to_string();
        let path = self.rollout(&session);
        assert_eq!(self.session_start(&context_of(nonce), &session, &path), 202);
        append(&path, &answer_lines());
        Some((session, path))
    }

    /// Runs one turn on its own thread, as provider dispatch does on a blocking thread, while
    /// `codex` plays the pane's provider on this one.
    fn turn(
        &self,
        row: &HostedRecord,
        ports: &Ports<'_>,
        codex: impl FnOnce(),
    ) -> (Result<(), String>, Vec<StreamMessage>) {
        self.drive(row, ports, false, codex)
    }

    fn drive(
        &self,
        row: &HostedRecord,
        ports: &Ports<'_>,
        replacement: bool,
        codex: impl FnOnce(),
    ) -> (Result<(), String>, Vec<StreamMessage>) {
        crate::services::discord::health::test_support::install_runtime_ports_for_tests();
        let (rt, rig, pool) = (&self.rt, &self.rig, &self.pool);
        let (owner, cwd) = (self.owner.clone(), self.cwd.clone());
        let endpoint = ports.endpoint.clone();
        let finished = &self.finished;
        finished.store(false, Ordering::SeqCst);
        let log_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
        let cancel = Arc::new(CancelToken::new());
        *self.cancel.lock().unwrap() = cancel.clone();
        let token = cancel.clone();
        let (strict, attempts) = (self.strict.load(Ordering::SeqCst), &self.attempts);
        let bootstrap = self.bootstrap.load(Ordering::SeqCst);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let (model, effort, fast_mode, goals, compact_token_limit) = match ports.boot.shared {
            Some(shared) => rt.block_on(followup::settings(shared)),
            None => Default::default(),
        };
        std::thread::scope(|scope| {
            let executor = scope.spawn(move || {
                let _capture = tracing::dispatcher::set_default(&dispatch);
                let _runtime = rt.enter();
                crate::services::tui_prompt_dedupe::binding_events::set_test_root(
                    log_root.as_deref(),
                );
                let _registry = rig.registry_on_this_thread();
                let _admission = open_admission();
                let (sender, receiver) = std::sync::mpsc::channel();
                let owner_for_strict = owner.logical_key.clone();
                let turn = CodexHerdrTurn {
                    pool,
                    owner,
                    channel_id: CHANNEL,
                    endpoint,
                    row: Some(row),
                    prompt: "질문",
                    working_dir: cwd.to_str().unwrap(),
                    system_prompt: None,
                    allowed_tools: &[],
                    model: model.as_deref(),
                    effort: effort.as_deref(),
                    fast_mode,
                    goals,
                    compact_token_limit,
                    cancel: Some(token),
                    bootstrap,
                };
                let owner_hook = replacement.then(|| followup::replacement_owner(row, turn.prompt.to_owned()));
                let strict_pin = if strict || owner_for_strict.contains("strict-") {
                    use crate::services::tui_o::exact_episode::{EpisodeEvidence, EpisodeMetadata};
                    let EpisodeEvidence::Pin(mut pin) = crate::services::tui_o::exact_episode::tests::fixture().remove(0).evidence else { panic!("pin fixture"); };
                    pin.episode = uuid::Uuid::new_v4();
                    pin.owner = owner_for_strict.clone();
                    pin.source = None;
                    rt.block_on(crate::services::tui_o::exact_pg::record_episode_evidence(true, pool, &EpisodeMetadata::new(pin.episode, uuid::Uuid::new_v4(), EpisodeEvidence::Pin(pin.clone())))).unwrap();
                    Some(pin)
                } else { None };
                let _strict = strict_pin.clone().map(|pin| crate::services::tui_o::exact_submission::install(pool.clone(), pin));
                let child_scope = ports.launcher.parent.map(|parent| followup::child_scope(parent, rig));
                let child = if child_scope.is_some() && (matches!(row, HostedRecord::Legacy)
                    || matches!(row, HostedRecord::Known(record) if record.state == HostedState::Retired)) {
                    let key = format!("codex/{TOKEN}/{NODE}:{}", turn.owner.logical_key);
                    use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedLookupKey, load_hosted_execution_pg};
                    let HostedLookup::Found(observed) = rt.block_on(load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key))) else {
                        panic!("missing child session")
                    };
                    let plan = crate::services::turn_host::HerdrTurnPlan {
                        endpoint: turn.endpoint.clone(),
                        row: Some(observed),
                        bootstrap: false,
                    };
                    plan.codex_child(CHANNEL, Some(&key), &turn.owner).unwrap()
                } else { None };
                let result = crate::services::tui_o::exact_submission::dispatch(|| herdr_turn::execute_planned(turn, child, ports, sender));
                let result = match owner_hook {
                    Some(guard) => guard.finish(result, || "NotSent(\"launch_not_owned\")".into()),
                    None => result,
                };
                if let Some(pin) = strict_pin {
                    rt.block_on(async {
                        let mut connection = pool.acquire().await.unwrap();
                        let resolution = crate::services::tui_o::exact_pg::resolve_in_tx(&mut connection, pin.episode).await.unwrap();
                        let attempted: i64 = sqlx::query_scalar("SELECT count(*) FROM public.delivery_journal_events WHERE canonical_payload->>'episode'=$1 AND canonical_payload->'evidence'->>'type'='InputAttemptBegun'").bind(pin.episode.to_string()).fetch_one(&mut *connection).await.unwrap();
                        attempts.lock().unwrap().push(attempted);
                        if attempted == 0 {
                            assert_eq!(resolution.authority(), crate::services::tui_o::exact_episode::Authority::Policy);
                        } else {
                            assert_eq!(resolution.authority(), crate::services::tui_o::exact_episode::Authority::Pending);
                        }
                    });
                }
                finished.store(true, Ordering::SeqCst);
                (result, receiver.try_iter().collect())
            });
            let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(codex));
            let deadline = Instant::now() + LIMIT;
            while played.is_ok() && !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let outlived = played.is_ok() && !finished.load(Ordering::SeqCst);
            if played.is_err() || outlived {
                cancel.cancelled.store(true, Ordering::SeqCst);
            }
            let (result, messages) = executor.join().unwrap();
            if let Err(panic) = played {
                std::panic::resume_unwind(panic);
            }
            let result = match outlived {
                true => Err(format!("the turn outlived its provider: {result:?}")),
                false => result,
            };
            (result, messages)
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let (db, pool) = (self.db.take().unwrap(), self.pool.clone());
        self.rt.block_on(async {
            pool.close().await;
            db.drop().await;
        });
    }
}

fn open_admission() -> ForcedAdmission {
    let stop = std::env::temp_dir().join(format!("adk-cx-none-{}", uuid::Uuid::new_v4()));
    force_for_test(Admission::new(true, Some(stop)))
}

/// `false` once the executor ended first; its result then tells why.
fn wait_for(finished: &AtomicBool, what: &str, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        if finished.load(Ordering::SeqCst) {
            return false;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn append(path: &Path, lines: &[Value]) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

fn answer_lines() -> Vec<Value> {
    turn_lines("t1", "답")
}

/// Turn `turn` of the rollout: its start, one assistant message `text` and its completion.
fn turn_lines(turn: &str, text: &str) -> Vec<Value> {
    let mut lines = started_lines(turn, text);
    lines.push(
        json!({"type": "event_msg", "payload": {"type": "task_complete",
        "turn_id": turn, "last_agent_message": text}}),
    );
    lines
}

/// Turn `turn` started with one assistant message `text`, not complete yet.
fn started_lines(turn: &str, text: &str) -> Vec<Value> {
    vec![
        json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": turn}}),
        json!({"type": "response_item", "timestamp": "2026-10-07T07:00:01.000Z", "payload": {
            "type": "message", "role": "assistant", "id": format!("msg_{turn}_{text}"),
            "content": [{"type": "output_text", "text": text}]}}),
    ]
}

#[test]
fn codex_herdr_bound_session_restores_lost_selector_pg() {
    use super::super::provider_isolation::restore_live_tui_provider_session_from_binding;
    use poise::serenity_prelude::ChannelId;
    let fx = Fixture::admitted("restore-selector");
    let launcher = fx.launcher(None);
    let mut source = None;
    let (result, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(&launcher), || {
        let nonce = fx.start_provider(&launcher, true).unwrap();
        source = fx.answer(&nonce);
    });
    assert_eq!(result, Ok(()));
    assert_eq!(fx.row(), Some(HostedState::Bound));
    let (sid, _) = source.unwrap();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let shared = stop_runtime(&fx);
    let key = format!("codex/{TOKEN}/{NODE}:{}", fx.logical());
    let recovered = fx
        .rt
        .block_on(restore_live_tui_provider_session_from_binding(
            &shared,
            ChannelId::new(CHANNEL),
            &ProviderKind::Codex,
            Some(fx.logical()),
            Some(&key),
            None,
        ));
    assert_eq!(recovered.map(|(id, _)| id), Some(sid));
}

#[test]
fn stale_codex_herdr_turn_releases_only_after_its_own_rollout_completion_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, load_hosted_execution_pg,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::{self, inflight, router::thread_guard_test_api};
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use std::os::unix::fs::MetadataExt;

    let fx = Fixture::admitted("stale-release");
    let launcher = fx.launcher(None);
    let mut source = None;
    let (result, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(&launcher), || {
        let nonce = fx.start_provider(&launcher, true).unwrap();
        source = fx.answer(&nonce);
    });
    assert_eq!(result, Ok(()));
    let (session, path) = source.unwrap();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let channel = ChannelId::new(CHANNEL);
    let provider = ProviderKind::Codex;
    let message = MessageId::new(7_968_301);
    let event = |kind, turn| json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}});
    let sends = fx.rig.sends().len();
    fx.rt.block_on(async {
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
        let own = Arc::get_mut(&mut shared).unwrap();
        own.provider = provider.clone();
        own.token_hash = TOKEN.into();
        let generation_path = discord::runtime_store::generation_path().unwrap();
        std::fs::create_dir_all(generation_path.parent().unwrap()).unwrap();
        std::fs::write(generation_path, "1").unwrap();
        own.restart.current_generation = discord::runtime_store::process_generation();
        shared.restart.reconcile_done.store(true, Ordering::Release);
        let mailbox = shared.mailbox(channel);
        let actor = Arc::new(CancelToken::new());
        mailbox
            .restore_active_turn(actor.clone(), UserId::new(7), message)
            .await;
        let key = format!("codex/{TOKEN}/{NODE}:{}", fx.logical());
        let HostedLookup::Found(found) =
            load_hosted_execution_pg(&fx.pool, HostedLookupKey::SessionKey(&key)).await
        else {
            panic!("the Codex execution must be bound to its session row");
        };
        let HostedRecord::Known(record) = &found.record else {
            panic!("the hosted record must identify the running provider");
        };
        let before = std::fs::metadata(&path).unwrap();
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            CHANNEL,
            Some("stale-codex-holder".into()),
            7,
            message.get(),
            0,
            "the already running turn".into(),
            Some(session),
            Some(fx.logical().into()),
            Some(path.display().to_string()),
            None,
            0,
        );
        row.session_key = Some(key);
        row.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        row.turn_nonce = actor.turn_nonce().map(str::to_owned);
        row.hosted_record_id = Some(found.session_id());
        row.hosted_execution_nonce = Some(record.execution_nonce.clone());
        row.herdr_turn_start = serde_json::from_value(json!({
            "turn_nonce": row.turn_nonce, "execution_nonce": record.execution_nonce,
            "source": path, "file": [before.dev(), before.ino()], "offset": before.len(),
            "submitted_at": null,
        }))
        .unwrap();
        inflight::save_inflight_state(&row).unwrap();
        let row_path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &provider,
            CHANNEL,
        );
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&row_path).unwrap()).unwrap();
        saved["updated_at"] = json!(
            (chrono::Local::now() - chrono::Duration::minutes(6))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        );
        std::fs::write(row_path, serde_json::to_vec(&saved).unwrap()).unwrap();
        append(
            &path,
            &[event("task_started", "own"), event("task_complete", "t1")],
        );
        fx.rig.answer("pane.read", Value::Null);
        let before = fx.rig.requests().len();
        assert!(thread_guard_test_api::queue_guard_active(&shared, &provider, channel).await);
        assert!(mailbox.has_active_turn().await.unwrap());

        append(&path, &[event("task_complete", "own")]);
        assert!(
            !thread_guard_test_api::queue_guard_active(&shared, &provider, channel).await,
            "the pinned Codex turn's own completion releases the stale mailbox"
        );
        assert!(!mailbox.has_active_turn().await.unwrap());
        assert!(inflight::load_inflight_state_read_only(&provider, CHANNEL).is_none());
        assert!(
            fx.rig.requests()[before..]
                .iter()
                .all(|call| call["method"] != "pane.read")
        );
    });
    assert_eq!(fx.rig.sends().len(), sends);
}

/// The pane's provider answers turn `turn` with `text` once `sends` pane writes arrived.
fn reply(fx: &Fixture, path: &Path, sends: usize, turn: &str, text: &str) {
    if wait_for(&fx.finished, "the follow-up", || {
        fx.rig.sends().len() == sends
    }) {
        append(path, &turn_lines(turn, text));
    }
}

fn texts(messages: &[StreamMessage]) -> Vec<&str> {
    fn text(m: &StreamMessage) -> Option<&str> {
        match m {
            StreamMessage::Text { content } => Some(content.trim()),
            _ => None,
        }
    }
    messages.iter().filter_map(text).collect()
}

fn screen(text: &str) -> Value {
    json!({"type": "pane_read", "read": {
        "pane_id": PANE, "workspace_id": "w1", "tab_id": "w1:1", "source": "recent_unwrapped",
        "format": "text", "text": text, "revision": 3, "truncated": false
    }})
}

fn prompt_sends() -> Vec<Value> {
    vec![
        json!({"pane_id": PANE, "text": "질문"}),
        json!({"pane_id": PANE, "keys": ["enter"]}),
    ]
}

fn context_of(nonce: &str) -> PathBuf {
    let root = crate::config::runtime_root().unwrap();
    root.join(format!("runtime/binding_contexts/codex/{nonce}.json"))
}

fn hold_of(nonce: &str) -> PathBuf {
    let root = crate::config::runtime_root().unwrap();
    root.join("runtime/herdr_input_holds").join(nonce)
}

// N1: a first write that may have landed although its reply never came keeps the hold, though no
// write was confirmed and no Enter tried; the next turn writes nothing.
#[test]
fn an_unclear_first_write_keeps_the_hold_and_the_next_prompt_writes_nothing_pg() {
    let fx = Fixture::admitted("unclear");
    let launcher = fx.launcher(None);
    fx.rig.leave_sends_unanswered(true);
    let (first, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(&launcher), || {
        fx.start_provider(&launcher, true);
    });
    assert!(first.is_err());
    assert_eq!(fx.rig.sends(), prompt_sends()[..1]);
    let nonce = launcher.nonces.lock().unwrap()[0].clone();
    assert!(hold_of(&nonce).exists());
    fx.rig.leave_sends_unanswered(false);
    let (second, _) = fx.turn(&fx.record(), &fx.ports(&launcher), || {});
    assert!(second.unwrap_err().contains("input held"));
    assert_eq!(fx.rig.sends(), prompt_sends()[..1]);
    assert_eq!(fx.row(), Some(HostedState::Pending));
}

#[path = "provider_dispatch_codex_herdr_followup_tests.rs"]
mod followup;

/// Codex at work, as a stop delivery reads its pane.
const WORKING: &str = "• Working (1s • esc to interrupt)";

/// A runtime whose user stops this fixture's channel: its token hash, the pane's Herdr marker.
fn stop_runtime(fx: &Fixture) -> Arc<crate::services::discord::SharedData> {
    let pool = Some(fx.pool.clone());
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
    Arc::get_mut(&mut shared).unwrap().token_hash = TOKEN.into();
    let marker = session_host::session_temp_path(fx.logical(), "host_kind");
    std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(&marker, "herdr").unwrap();
    shared
}

fn mailbox_turn(
    fx: &Fixture,
    shared: &Arc<crate::services::discord::SharedData>,
    token: Arc<CancelToken>,
) {
    let channel = poise::serenity_prelude::ChannelId::new(CHANNEL);
    let (user, message) = (
        poise::serenity_prelude::UserId::new(7),
        poise::serenity_prelude::MessageId::new(CHANNEL + 1),
    );
    let start =
        crate::services::discord::mailbox_try_start_turn(shared, channel, token, user, message);
    assert!(fx.rt.block_on(start));
}

fn escapes(fx: &Fixture) -> usize {
    let escape = json!({"pane_id": PANE, "keys": ["esc"]});
    fx.rig
        .sends()
        .iter()
        .filter(|send| **send == escape)
        .count()
}

/// Waits up to five seconds for `n` Escapes, then a moment more for any extra one.
fn settle_escapes(fx: &Fixture, n: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(5);
    while escapes(fx) < n.max(1) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(500));
    escapes(fx)
}
