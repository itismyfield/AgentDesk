//! The Herdr turn executor from its entries: provider dispatch behind the switch, and the executor
//! over an in-process Herdr socket, a PG row, the hook receiver and the production attach.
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
    ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, HostedRecord, HostedState,
    SourceRef,
};
use crate::services::claude::herdr_turn::{self, AttachRequest, HerdrTurn, HerdrTurnPorts};
use crate::services::claude::session_handoff::EarlierExecution;
use crate::services::claude_tui::hook_server::HookEvent;
use crate::services::claude_tui::hook_server::observation_ingress::tests::{Ingress, claude, uuid};
use crate::services::herdr_admission::{Admission, ForcedAdmission, force_for_test};
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest, HerdrLaunchEndpoint, HerdrLaunchHost,
};
use crate::services::provider_auth_profile::ProviderAuthOverlay;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::session_host::{
    EvidenceGap, PaneProvider, PaneReading, RestoreResume, ServerWitness, herdr_endpoints,
};
use crate::services::tui_prompt_dedupe::binding_context::HookBindingEnvelope;

const CHANNEL: u64 = 1_479_671_301_387_059_301;
const TOKEN: &str = "discord_0123456789abcdef";
const NONCE: &str = "0123456789abcdef0123456789abcdef";
const LIMIT: Duration = Duration::from_secs(30);

/// The launch's Herdr side: E7 off, one created pane, its evidence; it reports each nonce.
#[derive(Default)]
struct Launcher {
    creates: AtomicUsize,
    nonces: Mutex<Vec<String>>,
    /// The provider is not confirmed: the launch keeps its pane Pending without evidence.
    unconfirmed: AtomicBool,
    /// Set by `with_rig_reads`: evidence is the rig's pane as the production view reads it.
    reads: Mutex<Option<std::sync::mpsc::Sender<PaneRead>>>,
    /// The next create never reaches the server, or its reply is lost after the write.
    create_fails: Mutex<Option<HerdrCreateOutcome>>,
}

/// A pane read the rig answers: the execution's nonce, its recorded pane, and where to reply.
type PaneRead = (String, HostedLocation, std::sync::mpsc::Sender<PaneReading>);

impl HerdrLaunchHost for Launcher {
    fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
        crate::config::session_hosts::EndpointMode::LegacyDedicated
    }

    fn restore_resume(&self, _endpoint: &HerdrLaunchEndpoint) -> RestoreResume {
        RestoreResume::Off {
            witness: ServerWitness::for_test(1),
        }
    }

    fn unplaced_witness(&self, _: &HerdrLaunchEndpoint, _: &str) -> Result<ServerWitness, String> {
        Ok(ServerWitness::for_test(1))
    }

    fn channel_panes(
        &self,
        _: &HerdrLaunchEndpoint,
        _: &str,
        _: &ServerWitness,
    ) -> Result<Vec<crate::services::herdr_launch::unplaced::ChannelPane>, String> {
        Ok(Vec::new())
    }

    fn create(&self, _request: &HerdrCreateRequest) -> HerdrCreateOutcome {
        self.creates.fetch_add(1, Ordering::SeqCst);
        if let Some(failed) = self.create_fails.lock().unwrap().take() {
            return failed;
        }
        HerdrCreateOutcome::Created {
            pane_id: PANE.into(),
        }
    }

    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        let nonce = probe.execution_nonce.clone();
        self.nonces.lock().unwrap().push(nonce.clone());
        if self.unconfirmed.load(Ordering::SeqCst) {
            return Err(EvidenceGap::NoneYet);
        }
        let Some(reads) = self.reads.lock().unwrap().clone() else {
            return Ok(expected(&nonce));
        };
        let (reply, read) = std::sync::mpsc::channel();
        reads
            .send((nonce.clone(), probe.location.clone(), reply))
            .unwrap();
        match read.recv().unwrap() {
            PaneReading::Present {
                root,
                provider: PaneProvider::Execution(provider_process),
            } => Ok(ExpectedExecution {
                binding_provider: "claude".into(),
                binding_nonce: nonce,
                root,
                provider_process,
                provenance: "herdr_launch:ppid+env;exec=?".into(),
            }),
            other => Err(EvidenceGap::ReadFailed(format!("{other:?}"))),
        }
    }
}

fn expected(nonce: &str) -> ExpectedExecution {
    let stamp = |pid, seconds| crate::db::dispatched_sessions::hosted_execution::ProcessStamp {
        pid,
        start: format!("darwin:{seconds}.000000"),
    };
    ExpectedExecution {
        binding_provider: "claude".into(),
        binding_nonce: nonce.into(),
        root: stamp(10, 1_001),
        provider_process: stamp(20, 1_002),
        provenance: "herdr_launch:ppid+env;exec=?".into(),
    }
}

#[path = "provider_dispatch_herdr_exact_close_tests.rs"]
pub(crate) mod exact_close_tests;
use exact_close_tests::OldTmux;

/// The production attach and reconcile, with this test's launch host and hook receiver.
struct Ports<'a> {
    boot: BootPorts<'a>,
    launcher: Arc<Launcher>,
    hooks: Mutex<Option<tokio::sync::broadcast::Receiver<HookEvent>>>,
    rig: &'a HerdrRig,
    started: &'a AtomicBool,
    /// Pane writes and whether SessionStart was sent, as each attach began.
    attaches: Mutex<Vec<(usize, bool)>>,
    /// The turn is cancelled once its attach returns, before its prompt.
    cancel_after_attach: bool,
    cancel: &'a Mutex<Arc<CancelToken>>,
    old_tmux: Arc<OldTmux>,
    overlay: Option<ProviderAuthOverlay>,
    /// The bot whose channel lease an unplaced launch's resolution takes.
    lease: Option<&'a Arc<crate::services::discord::SharedData>>,
}

impl HerdrTurnPorts for Ports<'_> {
    fn owner_port(&self) -> crate::services::herdr_launch::OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
    fn earlier_tmux<'a>(&self, _logical: &'a str) -> Box<dyn EarlierExecution + 'a> {
        self.old_tmux.view()
    }

    fn auth_overlay(&self, logical: &str) -> Result<ProviderAuthOverlay, String> {
        match &self.overlay {
            Some(overlay) => Ok(overlay.clone()),
            None => crate::services::discord::org_schema::overlay_from_tmux_session(
                crate::services::provider::ProviderKind::Claude,
                logical,
            ),
        }
    }

    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        Some(self.launcher.clone())
    }

    fn hook_events(&self) -> tokio::sync::broadcast::Receiver<HookEvent> {
        self.hooks.lock().unwrap().take().unwrap()
    }

    fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
        let seen = (self.rig.sends().len(), self.started.load(Ordering::SeqCst));
        self.attaches.lock().unwrap().push(seen);
        let attached = self.boot.attach(request);
        if self.cancel_after_attach {
            let cancel = self.cancel.lock().unwrap().clone();
            cancel.cancelled.store(true, Ordering::SeqCst);
        }
        attached
    }

    fn confirm_bound(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        target: &crate::services::session_host::HerdrTarget,
    ) -> Result<(), String> {
        self.boot.confirm_bound(owner, record, target)
    }

    fn unplaced_lease(
        &self,
        _: &HostedOwner,
    ) -> Result<crate::services::discord::session_transition::UnplacedLease, String> {
        let shared = self.lease.ok_or("no channel lease")?;
        let channel = poise::serenity_prelude::ChannelId::new(CHANNEL);
        crate::services::discord::session_transition::UnplacedLease::try_acquire(
            shared.as_ref(),
            channel,
        )
        .map_err(|_| "transition_busy".to_string())
    }
}

/// A Claude channel's canonical row on PG, its Herdr endpoint, hook receiver and project dir.
struct Fixture {
    ingress: Ingress,
    rt: tokio::runtime::Runtime,
    db: Option<crate::db::auto_queue::test_support::TestPostgresDb>,
    pool: PgPool,
    owner: HostedOwner,
    rig: HerdrRig,
    cwd: tempfile::TempDir,
    started: AtomicBool,
    finished: AtomicBool,
    cancel: Mutex<Arc<CancelToken>>,
    /// Installs C2a for the next turns whatever the tag says; each strict turn logs its attempts.
    strict: AtomicBool,
    attempts: Mutex<Vec<i64>>,
    /// Each turn runs under the provider context dispatch installs, naming the row's session key.
    dispatched: AtomicBool,
    /// The provider session the channel's turns carry, as dispatch passes it.
    session: Mutex<Option<String>>,
    /// The account the channel's launches run under; the configured one when `None`.
    overlay: Mutex<Option<ProviderAuthOverlay>>,
    /// The next turn's greeting successor record, asked on its executor thread.
    successor: Mutex<Option<crate::services::claude_tui::owner_input::Successor>>,
    _home: (Guard, tempfile::TempDir, Guard),
    _root: TestRuntimeRootGuard,
}

impl Fixture {
    fn new(tag: &str, hosted: Option<Value>) -> Self {
        Self::with_root(tag, hosted, TestRuntimeRootGuard::new())
    }

    fn with_root(tag: &str, hosted: Option<Value>, root: TestRuntimeRootGuard) -> Self {
        let home = tempfile::tempdir().unwrap();
        let env = Guard::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", home.path());
        let claude_bin = home.path().join("claude");
        std::fs::write(&claude_bin, "#!/bin/bash\necho '2.1.0 (Claude Code)'\n").unwrap();
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(&claude_bin, executable).unwrap();
        let bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude_bin);
        let ingress = Ingress::new();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: TOKEN.into(),
            channel_id: CHANNEL.to_string(),
            logical_key: format!("AgentDesk-claude-p9b3b-{tag}"),
            owner_node: NODE.into(),
            runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
        };
        let (db, pool) = rt.block_on(async {
            let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind(session_key(&owner))
            .bind(TOKEN)
            .bind(CHANNEL.to_string())
            .bind(hosted)
            .execute(&pool)
            .await
            .unwrap();
            (db, pool)
        });
        let rig = HerdrRig::start();
        rig.answer(
            "pane.read",
            json!({
                "type": "pane_read",
                "read": {
                    "pane_id": PANE,
                    "source": "recent_unwrapped",
                    "text": std::fs::read_to_string(
                        std::path::Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/tui_input/claude-2.1.293-idle.txt"),
                    )
                    .expect("read claude-2.1.293-idle.txt fixture"),
                    "revision": 1,
                    "truncated": false,
                },
            }),
        );
        Self {
            ingress,
            rt,
            db: Some(db),
            pool,
            owner,
            rig,
            cwd: tempfile::tempdir().unwrap(),
            started: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            cancel: Mutex::new(Arc::new(CancelToken::new())),
            strict: AtomicBool::new(false),
            attempts: Mutex::default(),
            dispatched: AtomicBool::new(false),
            session: Mutex::default(),
            overlay: Mutex::default(),
            successor: Mutex::default(),
            _home: (env, home, bin),
            _root: root,
        }
    }

    fn endpoint(&self) -> HerdrLaunchEndpoint {
        HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: self.rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        }
    }

    fn logical(&self) -> &str {
        &self.owner.logical_key
    }

    /// A Bound execution of `NONCE` on the rig's pane, its `.host_kind` marker and attached source,
    /// as a launched turn leaves them.
    fn bound(&self) -> HostedExecution {
        let marker = crate::services::tmux_common::session_temp_path(self.logical(), "host_kind");
        std::fs::write(marker, "herdr").unwrap();
        let session = uuid();
        let transcript = self.ingress.transcript(&session);
        append(
            &transcript,
            &[
                json!({"type":"user","sessionId":session,"message":{"role":"user","content":"previous turn"}}),
                json!({"type":"assistant","sessionId":session,"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}),
                json!({"type":"system","subtype":"turn_duration","sessionId":session}),
            ],
        );
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            self.logical(),
            claude(&transcript, &session),
        );
        crate::services::claude_tui::readiness::test_support::pre_source(
            self.logical(),
            &transcript,
        );
        HostedExecution {
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: NONCE.into(),
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: self.rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: PANE.into(),
            }),
            expected: Some(expected(NONCE)),
            source_ref: SourceRef {
                runtime_root: self.owner.runtime_root.clone(),
                channel: self.owner.channel_id.clone(),
                provider: "claude".into(),
                logical_key: self.owner.logical_key.clone(),
                execution_nonce: NONCE.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
            owner: self.owner.clone(),
        }
    }

    fn row(&self) -> Option<HostedState> {
        let raw: Option<Value> = self.rt.block_on(async {
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
                .bind(CHANNEL.to_string())
                .fetch_one(&self.pool)
                .await
                .unwrap()
        });
        match HostedRecord::decode(raw.as_ref()) {
            HostedRecord::Known(record) => Some(record.state),
            _ => None,
        }
    }

    fn ports(&self, launcher: &Arc<Launcher>) -> Ports<'_> {
        Ports {
            boot: BootPorts {
                pool: &self.pool,
                channel_id: CHANNEL,
                shared: None,
            },
            launcher: launcher.clone(),
            hooks: Mutex::new(Some(self.ingress.state.subscribe())),
            rig: &self.rig,
            started: &self.started,
            attaches: Mutex::default(),
            cancel_after_attach: false,
            cancel: &self.cancel,
            old_tmux: Arc::new(OldTmux::new(
                self.logical(),
                self.session.lock().unwrap().clone(),
            )),
            overlay: self.overlay.lock().unwrap().clone(),
            lease: None,
        }
    }

    /// The Claude home of the channel's account; the daemon's when `None`.
    fn home(&self) -> Option<PathBuf> {
        let overlay = self.overlay.lock().unwrap();
        overlay.as_ref().and_then(|overlay| overlay.home.clone())
    }

    /// Cancels the turn now running.
    fn cancel_now(&self) {
        let cancel = self.cancel.lock().unwrap().clone();
        cancel.cancelled.store(true, Ordering::SeqCst);
    }

    /// The row as the turn host reads it.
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

    /// `record` written to the row.
    fn store(&self, record: &HostedExecution) {
        self.rt.block_on(async {
            sqlx::query("UPDATE sessions SET hosted_execution = $1 WHERE channel_id = $2")
                .bind(serde_json::to_value(record).unwrap())
                .bind(CHANNEL.to_string())
                .execute(&self.pool)
                .await
                .unwrap();
        });
    }

    /// Plays a launched pane's provider once its launch is evidenced, up to its SessionStart
    /// when `start`; `None` once the turn ended first.
    fn start_provider(&self, launcher: &Launcher, start: bool) -> Option<Started> {
        self.start_provider_as(launcher, start, "startup")
    }

    /// As `start_provider`, with its SessionStart naming `source`.
    fn start_provider_as(&self, launcher: &Launcher, start: bool, source: &str) -> Option<Started> {
        if !wait_for(&self.finished, "launch evidence", || {
            !launcher.nonces.lock().unwrap().is_empty()
        }) {
            return None;
        }
        let nonce = launcher.nonces.lock().unwrap()[0].clone();
        let context = context_of(&nonce);
        self.rig.run_provider(&context, false);
        let launched = crate::services::tui_prompt_dedupe::binding_context::execution_context(
            "claude", &nonce,
        )
        .unwrap();
        let session = launched.expected_native_session_id.unwrap();
        let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            self.cwd.path(),
            &session,
            self.home().as_deref(),
        )
        .unwrap();
        // The pane's hook relay names the launch context its environment carries.
        let envelope = HookBindingEnvelope::capture_from_env("claude", |name| {
            (name == "AGENTDESK_BINDING_CONTEXT").then(|| context.clone().into_os_string())
        });
        let started = Started {
            session,
            path,
            envelope: envelope.encode().unwrap(),
        };
        if start {
            let payload = json!({"session_id": started.session, "source": source,
                "transcript_path": started.path});
            self.started.store(true, Ordering::SeqCst);
            assert_eq!(started.hook(self, "SessionStart", &payload), 202);
        }
        Some(started)
    }

    /// The provider's answer to the prompt once its paste and Enter arrived.
    fn answer(&self, started: &Started) {
        self.answer_after(started, 0);
    }

    fn answer_with_submit_before_transcript(&self, started: &Started) {
        self.answer_with_submit_order(started, 0, true);
    }

    /// `answer` for a later turn on the same rig, whose earlier turns made `earlier` pane writes.
    fn answer_after(&self, started: &Started, earlier: usize) {
        self.answer_with_submit_order(started, earlier, false);
    }

    fn answer_with_submit_order(&self, started: &Started, earlier: usize, submit_first: bool) {
        if !wait_for(&self.finished, "the prompt", || {
            self.rig.sends().len() == earlier + 2
        }) {
            return;
        }
        let session = &started.session;
        let user = json!({"type": "user", "sessionId": session, "timestamp": chrono::Utc::now().to_rfc3339(),
            "message": {"role": "user", "content": "질문"}});
        let payload =
            json!({"session_id": session, "prompt": "질문", "transcript_path": started.path});
        let submit = || assert_eq!(started.hook(self, "UserPromptSubmit", &payload), 202);
        if submit_first {
            submit();
        }
        append(&started.path, &[user]);
        if !submit_first {
            submit();
        }
        let answer = json!({"type": "assistant", "sessionId": session, "message": {
            "role": "assistant", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "답"}]}});
        let done = json!({"type": "system", "subtype": "turn_duration", "sessionId": session});
        append(&started.path, &[answer, done]);
    }

    /// Runs one turn on its own thread, as provider dispatch does on a blocking thread, while
    /// `claude` plays the pane's provider on this one.
    fn turn(
        &self,
        row: &HostedRecord,
        ports: &Ports<'_>,
        claude: impl FnOnce(),
    ) -> (Result<(), String>, Vec<StreamMessage>) {
        self.turn_on_token(row, ports, Arc::new(CancelToken::new()), claude)
    }

    fn turn_on_token(
        &self,
        row: &HostedRecord,
        ports: &Ports<'_>,
        cancel: Arc<CancelToken>,
        claude: impl FnOnce(),
    ) -> (Result<(), String>, Vec<StreamMessage>) {
        crate::services::discord::health::test_support::install_runtime_ports_for_tests();
        // The receiver stays on this thread; the executor takes only what it shares.
        let (rt, rig, pool) = (&self.rt, &self.rig, &self.pool);
        let (owner, endpoint, cwd) = (self.owner.clone(), self.endpoint(), self.cwd.path());
        let finished = &self.finished;
        finished.store(false, Ordering::SeqCst);
        let log_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
        *self.cancel.lock().unwrap() = cancel.clone();
        let token = cancel.clone();
        let (strict, attempts) = (self.strict.load(Ordering::SeqCst), &self.attempts);
        let session = self.session.lock().unwrap().clone();
        let dispatched = self.dispatched.load(Ordering::SeqCst).then(|| {
            crate::services::provider_cli::ProviderExecutionContext {
                provider: "claude".into(),
                session_key: Some(session_key(&owner)),
                ..Default::default()
            }
        });
        let successor = self.successor.lock().unwrap().take();
        std::thread::scope(|scope| {
            let executor = scope.spawn(move || {
                let _runtime = rt.enter();
                if let Some(record) = successor {
                    crate::services::claude_tui::owner_input::install_successor(record);
                }
                crate::services::tui_prompt_dedupe::binding_events::set_test_root(
                    log_root.as_deref(),
                );
                let _registry = rig.registry_on_this_thread();
                let _admission = open_admission();
                crate::services::herdr_launch::unplaced::QUIET.with(|quiet| quiet.set(Some(Duration::ZERO)));
                let (sender, receiver) = std::sync::mpsc::channel();
                let owner_for_strict = owner.logical_key.clone();
                let turn = HerdrTurn {
                    pool,
                    owner,
                    channel_id: CHANNEL,
                    endpoint,
                    row: Some(row),
                    prompt: "질문",
                    working_dir: cwd.to_str().unwrap(),
                    session_id: session.as_deref(),
                    force_fresh: false,
                    system_prompt: None,
                    model: None,
                    hook_endpoint: Some("http://127.0.0.1:1".into()),
                    cancel: Some(token),
                };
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
                let run = || crate::services::tui_o::exact_submission::dispatch(|| herdr_turn::execute(turn, ports, sender));
                let result = match dispatched {
                    Some(context) => crate::services::platform::with_provider_execution_context(context, run),
                    None => run(),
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
            // A provider that gave up, or a turn still reading after it, is cancelled, so the
            // executor never outlives the test; an overrun turns into the turn's error.
            let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(claude));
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
    let stop = std::env::temp_dir().join(format!("adk-ht-none-{}", uuid::Uuid::new_v4()));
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

fn prompt_sends() -> Vec<Value> {
    vec![
        json!({"pane_id": PANE, "text": "\u{1b}[200~질문\u{1b}[201~"}),
        json!({"pane_id": PANE, "keys": ["enter"]}),
    ]
}

/// A launched provider's session, transcript and the hook envelope its pane relays.
struct Started {
    session: String,
    path: PathBuf,
    envelope: String,
}

impl Started {
    fn hook(&self, fx: &Fixture, event: &str, payload: &Value) -> u16 {
        let uri = format!("/hooks/claude/{event}?session_id={}", self.session);
        let request_id = uuid();
        let sent = fx
            .ingress
            .send_envelope(&uri, payload, Some(&request_id), Some(&self.envelope));
        sent.0
    }
}

/// The channel's canonical session key, as the row stores it and dispatch names it.
fn session_key(owner: &HostedOwner) -> String {
    format!("claude/{TOKEN}/{NODE}:{}", owner.logical_key)
}

/// Runs `body` while a thread carrying the rig's registry answers `launcher`'s evidence reads
/// through the production pane view: a launch probes on a blocking thread that carries none.
fn with_rig_reads<R>(fx: &Fixture, launcher: &Launcher, body: impl FnOnce() -> R) -> R {
    fx.rig.show_panes(&[PANE]);
    let (reads, read) = std::sync::mpsc::channel::<PaneRead>();
    *launcher.reads.lock().unwrap() = Some(reads);
    let done = AtomicBool::new(false);
    let (rig, owner, done_ref) = (&fx.rig, &fx.owner, &done);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let _registry = rig.registry_on_this_thread();
            while !done_ref.load(Ordering::SeqCst) {
                let Ok((nonce, location, reply)) = read.recv_timeout(Duration::from_millis(20))
                else {
                    continue;
                };
                let record = pending_on(owner, &nonce, Some(location), None);
                let view = herdr_endpoints().view(&record).expect("the rig's endpoint");
                let _ = reply.send(view.read_execution());
            }
        });
        let result = body();
        *launcher.reads.lock().unwrap() = None;
        done.store(true, Ordering::SeqCst);
        result
    })
}

/// Execution `nonce` of `owner` in Pending, at `location` with `expected`, as a launch writes it.
fn pending_on(
    owner: &HostedOwner,
    nonce: &str,
    location: Option<HostedLocation>,
    expected: Option<ExpectedExecution>,
) -> HostedExecution {
    HostedExecution {
        schema: 1,
        state: HostedState::Pending,
        execution_nonce: nonce.into(),
        owner: owner.clone(),
        location,
        expected,
        source_ref: SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: "claude".into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
    }
}

/// A first turn whose launch left its pane Pending without evidence and no start logged, as the
/// operations case did; returns the execution's nonce.
fn never_attached(fx: &Fixture, launcher: &Arc<Launcher>) -> String {
    launcher.unconfirmed.store(true, Ordering::SeqCst);
    let (first, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(launcher), || {});
    assert!(first.unwrap_err().contains("herdr launch did not complete"));
    launcher.unconfirmed.store(false, Ordering::SeqCst);
    let HostedRecord::Known(pending) = fx.record() else {
        panic!("no stored execution");
    };
    assert_eq!(
        (pending.state, pending.expected),
        (HostedState::Pending, None)
    );
    assert!(pending.location.is_some());
    pending.execution_nonce
}

/// The rig's process reads that reached its socket, by method.
fn process_reads(fx: &Fixture) -> usize {
    let requests = fx.rig.requests().into_iter();
    requests
        .filter(|request| request["method"] == "pane.process_info")
        .count()
}

/// Where a launch writes execution `nonce`'s context.
fn context_of(nonce: &str) -> PathBuf {
    let root = crate::config::runtime_root().unwrap();
    root.join(format!("runtime/binding_contexts/claude/{nonce}.json"))
}

// A create whose reply was lost after the write may have made a pane no row names: the next turn
// holds the channel's lease, finds nothing of the launch on the server, retires it and launches once.
#[test]
fn a_lost_create_reply_is_resolved_by_the_next_turn_which_launches_once_pg() {
    let fx = Fixture::new("create-lost", None);
    let launcher = Arc::new(Launcher::default());
    *launcher.create_fails.lock().unwrap() = Some(HerdrCreateOutcome::Indeterminate(
        "reply EOF after the request was written".into(),
    ));
    let (first, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(&launcher), || {});
    assert!(first.unwrap_err().contains("Indeterminate"));
    let kept = fx.record();
    let HostedRecord::Known(pending) = &kept else {
        panic!("no stored execution");
    };
    assert_eq!(
        (pending.state, &pending.location),
        (HostedState::Pending, &None)
    );
    // Without the channel's lease nothing is read or written and the turn says why.
    let (held, _) = fx.turn(&kept, &fx.ports(&launcher), || {});
    let held = held.unwrap_err();
    assert!(held.contains("no recorded pane and is held"), "{held}");
    assert_eq!(fx.record(), kept);
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    let mut ports = fx.ports(&launcher);
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().token_hash = TOKEN.into();
    ports.lease = Some(&shared);
    let (second, _) = fx.turn(&kept, &ports, || {
        if let Some(started) = fx.start_provider(&launcher, true) {
            fx.answer(&started);
        }
    });
    assert_eq!(second, Ok(()));
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 2);
    assert_eq!(fx.row(), Some(HostedState::Bound));
    let HostedRecord::Known(fresh) = fx.record() else {
        panic!("no stored execution");
    };
    assert_ne!(fresh.execution_nonce, pending.execution_nonce);
}

#[path = "provider_dispatch_herdr_reconnect_tests.rs"]
mod reconnect;

#[path = "provider_dispatch_herdr_busy_entry_tests.rs"]
mod busy_entry_tests;
#[path = "provider_dispatch_herdr_clear_fence_tests.rs"]
mod clear_fence_tests;

impl Fixture {
    /// A tmux-era session of this channel, as a channel moving to Herdr has it: its transcript in
    /// the project dir, its source logged for the pane and, with `cursor`, O reading that file.
    fn seed_resumable(&self, cursor: bool) -> (String, PathBuf) {
        use crate::services::tui_o::store::spool::{Cursor, source_key};
        use std::os::unix::fs::MetadataExt;
        let session = uuid();
        let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            self.cwd.path(),
            &session,
            self.home().as_deref(),
        )
        .unwrap();
        let said = json!({"type": "user", "sessionId": session, "timestamp": "2026-10-01T00:00:00Z",
            "message": {"role": "user", "content": "기억해: alpha"}});
        let answered = json!({"type": "assistant", "sessionId": session,
            "timestamp": "2026-10-01T00:00:01Z", "message": {"role": "assistant",
            "stop_reason": "end_turn", "content": [{"type": "text", "text": "alpha"}]}});
        let done = json!({"type":"system","subtype":"turn_duration","sessionId":session});
        append(&path, &[said, answered, done]);
        let marker = crate::services::tmux_common::session_temp_path(self.logical(), "host_kind");
        std::fs::write(marker, "tmux").unwrap();
        crate::services::tui_prompt_dedupe::register_tmux_channel(self.logical(), CHANNEL);
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            self.logical(),
            claude(&path, &session),
        );
        if cursor {
            let meta = std::fs::metadata(&path).unwrap();
            let source = crate::services::tui_o::shadow::SourceId {
                session_id: session.clone(),
                path: path.clone(),
                dev: meta.dev(),
                ino: meta.ino(),
            };
            let root = crate::config::runtime_root().unwrap();
            let dir = root
                .join("o_store")
                .join(CHANNEL.to_string())
                .join("cursor");
            std::fs::create_dir_all(&dir).unwrap();
            let cursor = Cursor {
                source: source.clone(),
                captured_through: meta.len(),
                prefix_hash: "00".into(),
                retired: false,
                transition_cleanup: None,
            };
            let file = dir.join(format!("{}.json", source_key(&source)));
            std::fs::write(file, serde_json::to_vec(&cursor).unwrap()).unwrap();
        }
        *self.session.lock().unwrap() = Some(session.clone());
        (session, path)
    }

    /// The binding records execution `nonce` logged for the pane.
    fn logged_by(
        &self,
        nonce: &str,
    ) -> Vec<crate::services::tui_prompt_dedupe::binding_events::BindingEvent> {
        let events =
            crate::services::tui_prompt_dedupe::binding_events::binding_events_since(CHANNEL, 0)
                .unwrap();
        let own = |event: &crate::services::tui_prompt_dedupe::binding_events::BindingEvent| {
            event.execution_nonce.as_deref() == Some(nonce)
        };
        let logged: Vec<_> = events.into_iter().filter(own).collect();
        let [launch, promotion] = logged.as_slice() else {
            panic!("one resume and one verified promotion are required: {logged:#?}");
        };
        use crate::services::tui_prompt_dedupe::binding_events::{BindingCause, BindingTarget};
        assert_eq!(launch.cause, BindingCause::Resume);
        assert!(matches!(launch.new, BindingTarget::Source(_)));
        assert_eq!(
            promotion.new, launch.new,
            "the same exact source is verified"
        );
        assert_eq!(launch.execution_nonce.as_deref(), Some(nonce));
        assert_eq!(promotion.execution_nonce, launch.execution_nonce);
        assert_eq!(launch.evidence.hook_event.as_deref(), Some("session_start"));
        assert_eq!(
            promotion.evidence.hook_event.as_deref(),
            Some("user_prompt_submit")
        );
        assert_eq!(
            serde_json::to_value(promotion.cause).unwrap(),
            json!("same_session_verified")
        );
        let log_root = crate::services::tui_prompt_dedupe::binding_events::test_root().unwrap();
        let path = log_root
            .join(crate::services::tui_prompt_dedupe::binding_events::BINDING_EVENTS_DIR)
            .join(format!("{CHANNEL}.log"));
        let flags: Vec<_> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["execution_nonce"] == json!(nonce))
            .map(|line| {
                line.get("verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(flags, [false, true], "only the promotion row is verified");
        logged
    }

    fn launch_script(&self) -> String {
        let ext = crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT;
        let path = crate::services::tmux_common::session_temp_path(self.logical(), ext);
        std::fs::read_to_string(path).unwrap()
    }

}

