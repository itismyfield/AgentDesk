//! Busy source decisions through the owner's real intake, with only a Herdr socket behind it.
use super::*;
use crate::services::discord::queue_io::input_owner::admission::{
    Admission as OwnerAdmission, AdmissionTicket, admit,
};
use crate::services::discord::queue_io::input_owner::claude_handoff;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{self as discord, SharedData, inflight};
use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
use crate::services::tui_o::cutover::{self, test_override};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, binding_reader::source_id_for};
use crate::services::tui_o::writer::adoption::{LegacyCursor, LegacyView};
use crate::services::tui_o::writer::host::{
    self, Custody, FencedFacts, HostIo, HostParts, ManagedWriterHandle,
    test_io::{Alarms, Posts, TestHost},
};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, OwnerFront, PendingQueueItem};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::os::unix::fs::PermissionsExt;

#[path = "provider_dispatch_herdr_http_start_tests.rs"]
mod http_start;
#[path = "provider_dispatch_herdr_missing_input_tests.rs"]
mod missing_input;

const MESSAGE: u64 = 1_570_000_811_403_001_001;
const INPUT: &str = "join the running Herdr turn now";
const THREAD_PARENT_NAME: &str = "thread-http-parent";

struct DeliveredLegacy {
    logical: String,
    path: PathBuf,
    end: u64,
}

impl LegacyView for DeliveredLegacy {
    fn started(&self) -> bool {
        true
    }
    fn cursor(&self, logical: &str) -> LegacyCursor {
        match logical == self.logical {
            true => LegacyCursor::Bound {
                path: self.path.clone(),
                offset: self.end,
            },
            false => LegacyCursor::NoPane,
        }
    }
    fn late_cursor(&self, logical: &str) -> Result<LegacyCursor, String> {
        Ok(self.cursor(logical))
    }
    fn frontier(&self, channel: u64, logical: &str, eof: u64) -> Option<u64> {
        (channel == CHANNEL && logical == self.logical && eof >= self.end).then_some(self.end)
    }
    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

thread_local! {
    static WORKER_GUARDS: std::cell::RefCell<Vec<Box<dyn std::any::Any>>> = const { std::cell::RefCell::new(Vec::new()) };
}

// Restore PATH before discarding this fixture's process-wide probe answer.
struct ScopedTmuxPath(Option<Guard>);

impl Drop for ScopedTmuxPath {
    fn drop(&mut self) {
        drop(self.0.take());
        crate::services::platform::tmux::invalidate_availability_cache();
    }
}

struct SourceHost {
    io: Arc<TestHost>,
    shared: Arc<SharedData>,
}

impl HostIo for SourceHost {
    type Port = <TestHost as HostIo>::Port;
    type Lease = <TestHost as HostIo>::Lease;
    type Alarms = <TestHost as HostIo>::Alarms;
    type Bindings = crate::services::tui_o::writer::binding::ChannelBindingLog;

    fn port(&self) -> impl std::future::Future<Output = Arc<Self::Port>> + Send {
        self.io.port()
    }
    fn lease(&self) -> Self::Lease {
        self.io.lease()
    }
    fn alarms(&self) -> Self::Alarms {
        self.io.alarms()
    }
    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<Self::Bindings> {
        Arc::new(Self::Bindings::new(channel, provider))
    }
    fn native_inputs(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Option<crate::services::tui_o::writer::actor::native_input::NativePort> {
        Some(discord::turn_finalizer::native_prepare::supply_port(
            channel,
            self.shared.clone(),
            self.bindings(channel, provider),
        ))
    }
    fn activation_facts(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl std::future::Future<
        Output = Result<crate::services::tui_o::writer::activation::ActivationFacts, String>,
    > + Send {
        self.io.activation_facts(channel, provider)
    }
    fn intake_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl std::future::Future<Output = Result<FencedFacts, String>> + Send {
        self.io.intake_fence(channel, provider)
    }
    fn local_custody(&self, channel: u64, provider: ShadowProvider) -> Result<Custody, String> {
        self.io.local_custody(channel, provider)
    }
    fn legacy(&self) -> Arc<dyn LegacyView> {
        self.io.legacy()
    }
    fn legacy_busy(&self, channel: u64) -> impl std::future::Future<Output = bool> + Send {
        self.io.legacy_busy(channel)
    }
    fn relaying(&self, channel: u64) -> bool {
        self.io.relaying(channel)
    }
}

struct Intake {
    shared: Arc<SharedData>,
    mailbox: ChannelMailboxHandle,
    runtime: tokio::runtime::Runtime,
    hosts: Vec<ManagedWriterHandle>,
    alarms: Alarms,
    posts: Arc<Posts>,
    listener_started: std::sync::atomic::AtomicBool,
    mock: discord_mock::DiscordMockState,
    server: tokio::task::JoinHandle<()>,
    _api: discord::admin_host_guard::tests::Recorder,
    _config: (
        Guard,
        crate::config::session_hosts::ForcedSessionHosts,
        crate::config_live_reload::TestLiveGuard,
    ),
    _routing: Guard,
    _tmux: ScopedTmuxPath,
    _boot: test_override::ChannelsGuard,
}

fn assert_idle_source(
    fx: &Fixture,
    started: &Started,
    shared: &Arc<SharedData>,
    host: &crate::services::turn_host::TurnHost,
) {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::claude_tui::host_input::busy::BusyState;
    use crate::services::claude_tui::source_verify::{self, Observation, PinJudgment};
    use crate::services::tui_prompt_dedupe::{self, binding_events};
    use std::os::unix::fs::MetadataExt;

    let crate::services::turn_host::TurnHost::Herdr(plan) = host else {
        panic!("the initial source belongs to a resolved Herdr plan");
    };
    let HostedRecord::Known(record) = &plan.row.as_ref().unwrap().record else {
        panic!("the initial execution row is known");
    };
    assert_eq!(record.state, HostedState::Bound);
    assert_eq!(
        record.owner, fx.owner,
        "the launched execution keeps its full owner"
    );
    assert_eq!(record.source_ref.execution_nonce, record.execution_nonce);
    assert_eq!(record.source_ref.logical_key, fx.logical());
    assert_eq!(record.owner.discord_token_hash, shared.token_hash);
    assert_eq!(record.owner.owner_node, plan.endpoint.execution_node);
    assert_eq!(
        Path::new(&record.owner.runtime_root),
        crate::config::runtime_root().unwrap()
    );
    let target = herdr_endpoints()
        .target(record)
        .expect("the exact Bound location resolves");
    assert!(
        target.execution_alive(),
        "the captured physical execution is still alive"
    );
    let capture = target
        .capture_ansi(-80)
        .expect("the initial physical pane remains readable");
    assert!(
        !crate::services::claude_tui::busy_inject::modal(&capture),
        "the initial pane is not modal"
    );
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(CHANNEL, Some(RuntimeHandoffKind::ClaudeTui)),
        Ok(true)
    );
    assert!(
        host::channel_accepts(CHANNEL),
        "the actual O writer still accepts this source"
    );
    let (pin, history) =
        binding_events::claude_history_at(CHANNEL, fx.logical(), Some(&record.execution_nonce))
            .expect("the initial execution's binding log is readable");
    let (pin, pinned_at) = pin.expect("the initial pane has a verified global pin");
    assert!(
        history.complete,
        "the initial nonce-scoped history is complete: {history:?}"
    );
    assert!(
        history.awaiting.is_none(),
        "the initial source is not awaiting a clear: {history:?}"
    );
    let current = history
        .current
        .as_ref()
        .expect("the initial nonce owns a current source");
    assert_eq!(
        current.pin.as_ref(),
        Some(&pin),
        "the nonce's current pin equals the global pin"
    );
    assert_eq!(current.session, pin.session_id);
    assert_eq!(pin.session_id, started.session);
    assert_eq!(pin.path, started.path);
    let binding = tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical())
        .expect("the initial source has its actual current runtime binding");
    assert_eq!(binding.runtime_kind, RuntimeHandoffKind::ClaudeTui);
    assert_eq!(
        binding.session_id.as_deref(),
        Some(started.session.as_str())
    );
    assert_eq!(Path::new(&binding.output_path), started.path);
    let opened = source_verify::observe_transcript(&pin.path);
    assert_eq!(
        source_verify::judge_pin(
            Some(&pin),
            pinned_at,
            &pin.session_id,
            &pin.path,
            Observation::Opened(opened.as_ref())
        ),
        PinJudgment::Verified(pin.clone())
    );
    let file = std::fs::metadata(&pin.path).unwrap();
    assert_eq!((file.dev(), file.ino()), (pin.dev, pin.ino));
    assert_eq!(
        crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&started.path),
        crate::services::tui_turn_state::TuiTurnState::Idle,
        "the launch completed before a later fixture changes the source"
    );
    assert_eq!(
        claude_handoff::observe_busy(CHANNEL, fx.logical(), host, &shared.token_hash).state(),
        BusyState::Idle,
        "the complete initial source reaches the same actual busy observer"
    );
}

impl Intake {
    fn new(fx: &Fixture, started: &Started) -> Self {
        Self::with_engine(fx, started, None)
    }

    fn with_engine(
        fx: &Fixture,
        started: &Started,
        engine: Option<crate::engine::PolicyEngine>,
    ) -> Self {
        assert_eq!(
            started.hook(
                fx,
                "Stop",
                &json!({"session_id":started.session,"transcript_path":started.path}),
            ),
            202,
            "the first native terminal's authentic Stop verifies the completed registration"
        );
        Self::with_launch(
            fx,
            started,
            ExpectedPin::Verified,
            Arc::default(),
            (false, None),
            engine,
        )
    }

    fn with_launch(
        fx: &Fixture,
        started: &Started,
        expected: ExpectedPin,
        output_gate: Arc<http_start::OutputGate>,
        (launch, thread_parent): (bool, Option<u64>),
        engine: Option<crate::engine::PolicyEngine>,
    ) -> Self {
        let generation = discord::runtime_store::generation_path().unwrap();
        std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
        std::fs::write(generation, "1").unwrap();
        // The bootstrap transcript has the identities native Claude rows carry before O reopens it.
        let records = std::fs::read_to_string(&started.path).unwrap();
        let records: Vec<_> = records
            .lines()
            .enumerate()
            .map(|(index, line)| {
                let mut row: Value = serde_json::from_str(line).unwrap();
                let identity = format!("fixture-bootstrap-{}-{index}", started.session);
                if matches!(row["type"].as_str(), Some("user" | "assistant"))
                    && row["uuid"].is_null()
                {
                    row["uuid"] = json!(identity);
                }
                if row["type"] == "assistant" {
                    if row["apiBlockIndex"].is_null() {
                        row["apiBlockIndex"] = json!(0);
                    }
                    if row["message"]["id"].is_null() {
                        row["message"]["id"] = json!(identity);
                    }
                }
                serde_json::to_string(&row).unwrap()
            })
            .collect();
        std::fs::write(&started.path, records.join("\n") + "\n").unwrap();
        let live_guard = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let label = fx.logical().strip_prefix("AgentDesk-claude-").unwrap();
        let configured_channel = thread_parent.unwrap_or(CHANNEL);
        let configured_name = thread_parent.map_or(label, |_| THREAD_PARENT_NAME);
        let provider_default = if thread_parent.is_some() {
            "legacy"
        } else {
            "tui"
        };
        let config: crate::config::Config = serde_json::from_value(json!({
            "server": {}, "providers": {"claude": {"runtime": provider_default}},
            "agents": [{"id": "busy-entry", "name": "Busy entry", "provider": "claude",
                "channels": {"claude": {"id": configured_channel.to_string(), "name": configured_name, "runtime": "tui"}}}],
            "cluster": {"instance_id": NODE}, "runtime": {"herdr_turn_enabled": true},
            "session_hosts": {"herdr": {
                "endpoints": {(KEY): {"execution_node": NODE, "socket_path": fx.rig.socket(),
                    "herdr_home": "/adk/herdr", "herdr_session": SESSION}},
                "channels": {(configured_channel.to_string()): KEY}}},
            "tui_o": {"writer": {"channels": [configured_channel]}, "turn": {"all_owned": false}}
        }))
        .unwrap();
        let path = fx.cwd.path().join("i8114-entry-fixture.yml");
        std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
        let configured = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &path);
        let routing = Guard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            std::ffi::OsStr::new("disabled"),
        );
        let tmux = fx.cwd.path().join("tmux");
        std::fs::write(
            &tmux,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AGENTDESK_ROOT_DIR/i8114-tmux.calls\"\necho 'fixture has no tmux host' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700)).unwrap();
        let no_tmux = ScopedTmuxPath(Some(Guard::prepend_path_after_shared_test_env_lock(
            fx.cwd.path(),
        )));
        crate::services::platform::tmux::invalidate_availability_cache();
        let session_hosts_guard = crate::config::session_hosts::force_config_for_test(&config);
        crate::config_live_reload::install(config.clone());
        let boot = BootChannels::validate(&config)
            .unwrap()
            .adopted(Adoption::Pending);
        let worker_boot = boot.clone();
        let worker_config = config.clone();
        let on_thread = fx.rig.thread_installer(NODE, KEY, fx.rig.socket(), SESSION);
        let launch_on_thread = fx.rig.thread_installer_with_launch(NODE, KEY, SESSION);
        let log_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(move || {
                if launch {
                    launch_on_thread();
                    crate::services::herdr_launch::unplaced::QUIET
                        .with(|quiet| quiet.set(Some(Duration::ZERO)));
                } else {
                    on_thread();
                }
                crate::services::tui_prompt_dedupe::binding_events::set_test_root(
                    log_root.as_deref(),
                );
                WORKER_GUARDS.with(|guards| {
                    guards.borrow_mut().extend([
                        Box::new(test_override::force_boot(worker_boot.clone()))
                            as Box<dyn std::any::Any>,
                        Box::new(open_admission()),
                        Box::new(crate::config::session_hosts::force_config_for_test(
                            &worker_config,
                        )),
                    ]);
                });
            })
            .on_thread_stop(|| WORKER_GUARDS.with(|guards| guards.borrow_mut().clear()))
            .build()
            .unwrap();
        let boot_guard = test_override::force_boot(boot);
        let (shared, mailbox, hosts, server, api, alarms, posts, mock) = runtime.block_on(async {
            let api = discord::admin_host_guard::tests::Recorder::start().await;
            let mock = discord_mock::DiscordMockState::new();
            mock.allow_channel(CHANNEL);
            if let Some(parent) = thread_parent {
                mock.allow_channel(parent);
                mock.name_channel(parent, THREAD_PARENT_NAME);
                mock.add_thread(CHANNEL, parent);
            } else {
                mock.name_channel(CHANNEL, label);
            }
            mock.park_first_placeholder.store(false, Ordering::SeqCst);
            let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
            let ctx = discord_mock::serenity_context(proxy, gateway).await;
            if thread_parent.is_some() {
                let channel = ChannelId::new(CHANNEL).to_channel(&ctx.http).await.unwrap();
                let poise::serenity_prelude::Channel::Guild(child) = channel else {
                    panic!("expected a Discord thread");
                };
                // The fixture has just created the Discord thread with no Legacy body offers.
                assert!(cutover::record_thread_child(&child, true));
            }
            let mut shared =
                discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
            let own = Arc::get_mut(&mut shared).unwrap();
            own.restart.current_generation = 1;
            let generation = discord::runtime_store::generation_path().unwrap();
            std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
            std::fs::write(generation, "1").unwrap();
            own.provider = ProviderKind::Claude;
            own.restart.current_generation = discord::runtime_store::process_generation();
            own.token_hash = TOKEN.into();
            own.api_port = api.port;
            own.policy.engine = engine;
            shared.settings.write().await.provider = ProviderKind::Claude;
            shared.restart.reconcile_done.store(true, Ordering::Release);
            shared.http.cached_serenity_ctx.set(ctx).unwrap();
            shared
                .http
                .cached_bot_token
                .set("busy-entry-token".into())
                .unwrap();
            let channel = ChannelId::new(CHANNEL);
            discord::host_defer_gate::tests::map_channel(&shared, channel, label).await;
            {
                let mut core = shared.core.lock().await;
                let session = core.sessions.get_mut(&channel).unwrap();
                session.current_path = Some(fx.cwd.path().display().to_string());
                session.session_id = Some(started.session.clone());
            }
            let canonical_key = discord::adk_session::build_adk_session_key(
                &shared, channel, &ProviderKind::Claude, None,
            ).await.expect("the mapped channel has its actual session key");
            let changed = sqlx::query(
                "UPDATE sessions SET session_key=$1 WHERE provider='claude' AND channel_id=$2 AND discord_token_hash=$3",
            ).bind(&canonical_key).bind(CHANNEL.to_string()).bind(TOKEN)
                .execute(&fx.pool).await.unwrap();
            assert_eq!(changed.rows_affected(), 1, "the canonical key names the launched fixture row");
            let source = source_id_for(&started.session, &started.path).unwrap();
            let io = TestHost::new([(CHANNEL, source)]);
            *io.legacy.lock().unwrap() = Some(Arc::new(DeliveredLegacy {
                logical: fx.logical().into(),
                path: started.path.clone(),
                end: std::fs::metadata(&started.path).unwrap().len(),
            }));
            io.sessions
                .lock()
                .unwrap()
                .insert(CHANNEL, fx.logical().into());
            let gate = Arc::new(OwnershipGate::default());
            let alarms = io.alarms.clone();
            let posts = io.posts.clone();
            let parts = HostParts {
                io: Arc::new(SourceHost { io, shared: shared.clone() }),
                runtime_root: Some(crate::config::runtime_root().unwrap()),
                gate: gate.clone(),
                readiness: host::process_readiness(),
            };
            let hosts = http_start::start_writer(parts, output_gate);
            assert_eq!(hosts.len(), 1, "the fixture starts a real O writer");
            gate.acquired();
            tokio::time::timeout(LIMIT, async {
                while !host::channel_accepts(CHANNEL) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "the O writer resumes its source: {:?}",
                    alarms.0.lock().unwrap()
                )
            });
            assert_eq!(discord::adk_session::turn_session_key(&shared, channel, &ProviderKind::Claude).await,
                Some(canonical_key.clone()));
            let host = crate::services::turn_host::for_turn(Some(&fx.pool), &ProviderKind::Claude,
                CHANNEL, Some(&canonical_key)).await;
            assert!(matches!(host, crate::services::turn_host::TurnHost::Herdr(ref plan)
                if plan.row.as_ref().is_some_and(|row| matches!(&row.record,
                    HostedRecord::Known(record) if record.state == HostedState::Bound
                        && record.owner.logical_key == fx.logical()))),
                "the real turn judge resolves the canonical row as the same Bound Herdr pane");
            match expected {
                ExpectedPin::Verified => assert_idle_source(fx, started, &shared, &host),
                ExpectedPin::Registered => assert_registered_source_unverified(fx, started, &shared, &host),
            }
            let mailbox = shared.mailbox(channel);
            let pending =
                discord::queue_persistence_context(&shared, &ProviderKind::Claude, channel);
            mailbox.v2_ensure_channel(&pending, channel).await.unwrap();
            assert_eq!(mailbox.has_active_turn().await, Ok(false));
            (shared, mailbox, hosts, server, api, alarms, posts, mock)
        });
        Self {
            shared,
            mailbox,
            runtime,
            hosts,
            server,
            alarms,
            posts,
            listener_started: std::sync::atomic::AtomicBool::new(false),
            mock,
            _api: api,
            _config: (configured, session_hosts_guard, live_guard),
            _routing: routing,
            _tmux: no_tmux,
            _boot: boot_guard,
        }
    }

    fn writer_state(&self) -> String {
        let readiness = host::process_readiness();
        let live: Vec<_> = self.hosts.iter().map(ManagedWriterHandle::live).collect();
        format!(
            "ready={}, hosted={}, live={live:?}, alarms={:?}",
            readiness.is_ready(CHANNEL),
            readiness.is_hosted(CHANNEL),
            self.alarms.0.lock().unwrap()
        )
    }

    async fn front(&self) -> OwnerFront {
        self.front_for(MESSAGE).await
    }

    async fn front_for(&self, message: u64) -> OwnerFront {
        let original: PendingQueueItem = serde_json::from_value(json!({
            "author_id":7, "message_id":message, "channel_id":CHANNEL,
            "source_message_ids":[message], "queued_generation":1, "text":INPUT
        }))
        .unwrap();
        assert!(matches!(
            admit(&self.mailbox, &original, AdmissionTicket::new()).await,
            OwnerAdmission::Accepted(_)
        ));
        self.mailbox
            .v2_request(|slot| {
                let actor = slot.as_mut().ok_or("no owner")?;
                let front = actor.front().ok_or("no front")?;
                actor.grant_front(&front)?;
                Ok(front)
            })
            .await
            .unwrap()
    }

    async fn install_holder(&self, fx: &Fixture, started: &Started) {
        assert!(host::channel_accepts(CHANNEL));
        assert_eq!(self.mailbox.has_active_turn().await, Ok(false));
        let token = Arc::new(CancelToken::new());
        self.mailbox
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(MESSAGE - 1))
            .await;
        let key = discord::adk_session::turn_session_key(
            &self.shared,
            ChannelId::new(CHANNEL),
            &ProviderKind::Claude,
        )
        .await
        .expect("the holder uses the actual canonical key");
        let mut row = inflight::InflightTurnState::new(
            ProviderKind::Claude,
            CHANNEL,
            Some("busy-entry-holder".into()),
            7,
            MESSAGE - 1,
            0,
            "the already running turn".into(),
            Some(started.session.clone()),
            Some(fx.logical().into()),
            Some(started.path.display().to_string()),
            None,
            0,
        );
        row.session_key = Some(key.clone());
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
        inflight::save_inflight_state(&row).unwrap();
        let saved = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
            .expect("the managed holder is durable");
        assert_eq!(saved.channel_id, CHANNEL);
        assert_eq!(saved.user_msg_id, MESSAGE - 1);
        assert_eq!(saved.session_key.as_deref(), Some(key.as_str()));
        assert_eq!(saved.turn_nonce.as_deref(), token.turn_nonce());
        assert_eq!(saved.runtime_kind, row.runtime_kind);
        assert_eq!(saved.session_id.as_deref(), Some(started.session.as_str()));
        assert_eq!(saved.tmux_session_name.as_deref(), Some(fx.logical()));
        assert_eq!(saved.output_path.as_deref(), started.path.to_str());
        assert_eq!(self.mailbox.has_active_turn().await, Ok(true));
    }
}

impl Drop for Intake {
    fn drop(&mut self) {
        let hosts = std::mem::take(&mut self.hosts);
        self.runtime.block_on(async {
            if let Some(actor) = self.mailbox.cancel_token().await.unwrap() {
                actor.mark_completion_cleanup();
                actor.cancelled.store(true, Ordering::SeqCst);
            }
            use crate::services::discord::queue_io::input_owner::held_watch;
            held_watch::arm(
                CHANNEL,
                Box::new(|| crate::services::claude_tui::busy_inject::Screen::Gone),
            );
            let (_, ended) = held_watch::watch_observed(source_retry_drive(self), MESSAGE);
            let ended = tokio::time::timeout(LIMIT, ended).await.unwrap().unwrap();
            assert_eq!(
                ended.verdict,
                held_watch::Verdict::End,
                "the fixture ends its global channel watch before dropping its runtime"
            );
            for handle in hosts {
                tokio::time::timeout(LIMIT, handle.stop_and_join())
                    .await
                    .unwrap()
                    .unwrap();
            }
        });
        self.server.abort();
    }
}

#[path = "provider_dispatch_herdr_busy_late_tests.rs"]
mod late_tests;

#[path = "provider_dispatch_herdr_busy_running_tests.rs"]
mod running_tests;

#[derive(Clone, Copy)]
enum ExpectedPin {
    Verified,
    Registered,
}

fn assert_registered_source_unverified(
    fx: &Fixture,
    started: &Started,
    shared: &Arc<SharedData>,
    hosted: &crate::services::turn_host::TurnHost,
) {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_prompt_dedupe::{self, binding_events};
    use std::os::unix::fs::MetadataExt;

    let crate::services::turn_host::TurnHost::Herdr(plan) = hosted else {
        panic!("the real fixture resolved its Herdr execution");
    };
    let HostedRecord::Known(record) = &plan.row.as_ref().unwrap().record else {
        panic!("the real fixture has a canonical execution");
    };
    assert_eq!(record.state, HostedState::Bound);
    assert_eq!(record.owner, fx.owner);
    assert_eq!(record.source_ref.execution_nonce, record.execution_nonce);
    assert_eq!(record.owner.discord_token_hash, shared.token_hash);
    assert_eq!(record.owner.owner_node, plan.endpoint.execution_node);
    assert_eq!(
        Path::new(&record.owner.runtime_root),
        crate::config::runtime_root().unwrap()
    );
    let target = herdr_endpoints()
        .target(record)
        .expect("the Bound target resolves");
    assert!(target.execution_alive());
    let capture = target
        .capture_ansi(-80)
        .expect("the physical source is readable");
    assert!(!crate::services::claude_tui::busy_inject::modal(&capture));
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(CHANNEL, Some(RuntimeHandoffKind::ClaudeTui)),
        Ok(true)
    );
    assert!(host::channel_accepts(CHANNEL));
    let binding = tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical())
        .expect("the real attach published its runtime projection");
    assert_eq!(binding.runtime_kind, RuntimeHandoffKind::ClaudeTui);
    assert_eq!(
        binding.session_id.as_deref(),
        Some(started.session.as_str())
    );
    assert_eq!(Path::new(&binding.output_path), started.path);
    let (pin, history) =
        binding_events::claude_history(CHANNEL, fx.logical(), Some(&record.execution_nonce))
            .expect("the actual registration history is readable");
    assert!(pin.is_none(), "registration is not a verified pin");
    assert!(history.complete);
    assert!(history.awaiting.is_none());
    let current = history
        .current
        .expect("this execution has a registered source");
    assert_eq!(current.session, started.session);
    assert!(current.pin.is_none());
    let registered =
        binding_events::unverified_current_source(CHANNEL, fx.logical(), &record.execution_nonce)
            .unwrap()
            .expect("the registration carries its actual SourceStat identity");
    let meta = std::fs::metadata(&started.path).unwrap();
    assert_eq!(registered.session_id, started.session);
    assert_eq!(registered.path, started.path);
    assert_eq!((registered.dev, registered.ino), (meta.dev(), meta.ino()));
    assert_eq!(
        crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&started.path),
        crate::services::tui_turn_state::TuiTurnState::Idle
    );
    assert!(
        crate::services::claude_tui::readiness::observe(fx.logical(), Some(&started.path))
            .is_some(),
        "the pinless source has the existing public Idle proof"
    );
}

fn source_retry_drive(
    intake: &Intake,
) -> Arc<crate::services::discord::queue_io::input_owner::drive::Drive> {
    use crate::services::discord::queue_io::input_owner::drive::Handoff;
    use crate::services::discord::router::message_handler::provider_dispatch as dispatch;

    let shared = intake.shared.clone();
    let idle: Handoff = Arc::new(move |front| {
        let shared = shared.clone();
        Box::pin(dispatch::start_idle_for_test(
            shared,
            ChannelId::new(CHANNEL),
            front,
        ))
    });
    dispatch::owner_drive_for_test(
        (intake.mailbox.clone(), intake.shared.pg_pool.clone()),
        (ProviderKind::Claude, CHANNEL),
        idle,
        Some(intake.shared.clone()),
    )
}

async fn source_input_settled(
    intake: &Intake,
    original: &PendingQueueItem,
    heads: &Arc<Mutex<Vec<Value>>>,
) -> Value {
    let finished = tokio::time::timeout(LIMIT, async {
        loop {
            let attempted = heads.lock().unwrap().iter().find_map(|head| {
                (head["original"]["message_id"] == original.message_id)
                    .then(|| head["attempt"]["nonce"].as_str().map(str::to_string))
                    .flatten()
            });
            let snapshot = intake
                .mailbox
                .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
                .await
                .unwrap();
            let settled = attempted.is_some_and(|attempt| {
                snapshot["admission_binds"].as_array().is_some_and(|binds| {
                    binds.iter().any(|bind| {
                        bind["at"]["kind"] == "settled" && bind["at"]["attempt"] == attempt
                    })
                })
            });
            if settled {
                assert_eq!(snapshot["items"], json!([]), "{snapshot}");
                assert!(snapshot["head_injection"].is_null(), "{snapshot}");
                assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
                return snapshot;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    match finished {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let (front, snapshot) = intake
                .mailbox
                .v2_request(|slot| {
                    let owner = slot.as_ref().ok_or("no owner")?;
                    let front = owner.front().map(|front| {
                        json!({"ticket":front.0,
                    "message":front.1.message_id,"generation":front.1.queued_generation})
                    });
                    Ok((front, owner.json()?))
                })
                .await
                .unwrap();
            let active = intake.mailbox.has_active_turn().await;
            let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                .map(|row| (row.user_msg_id, row.turn_nonce, row.session_key));
            panic!(
                "source-watch settlement {error:?}: front={front:?}, snapshot={snapshot}, active={active:?}, row={row:?}, probes={:?}, writer={}, heads={:?}, drive_results_all={:?}",
                super::super::OwnerTurn::probes(CHANNEL),
                intake.writer_state(),
                heads.lock().unwrap(),
                super::super::OwnerTurn::drive_results(CHANNEL)
            );
        }
    }
}

async fn wait_for_idle_turn_to_unwind(intake: &Intake) {
    let finished = tokio::time::timeout(LIMIT, async {
        while intake.mailbox.has_active_turn().await != Ok(false) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    if finished.is_err() {
        let token = intake
            .mailbox
            .cancel_token()
            .await
            .unwrap()
            .and_then(|token| token.turn_nonce().map(str::to_string));
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
            .map(|row| (row.user_msg_id, row.turn_nonce));
        panic!(
            "the submitted native terminal did not unwind its Idle turn: token={token:?}, row={row:?}"
        );
    }
}

#[path = "provider_dispatch_restart_unrestorable_tests.rs"]
mod unrestorable_tests;
