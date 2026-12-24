//! Real health reservation, webhook and CLI witnesses for non-TUI replay starts.
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::admin_host_guard::tests::{api_child, intake_replay_rt};
use crate::services::discord::health;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

fn child(name: &str) -> bool {
    api_child(
        name.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
            .unwrap_or(name),
    )
}

#[derive(Clone, Copy)]
enum Reader {
    Done,
    Broken,
}

type IdleReport = (Option<String>, bool);

pub(crate) struct Host {
    pub(crate) shared: Arc<SharedData>,
    pub(crate) registry: Arc<health::HealthRegistry>,
    pub(crate) pool: sqlx::PgPool,
    pub(crate) mock: discord_mock::DiscordMockState,
    terminal_ack: Arc<std::sync::Mutex<Option<IdleReport>>>,
    servers: Vec<tokio::task::JoinHandle<()>>,
    calls: std::path::PathBuf,
    channels: Vec<ChannelId>,
    _workspace: tempfile::TempDir,
    vars: Vec<crate::config::TestEnvVarGuard>,
    db: TestPostgresDb,
    _legacy: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    hosting: Option<crate::services::provider_hosting::ForcedHosting>,
    root: crate::config::TestRuntimeRootGuard,
}

impl Host {
    async fn new(channels: &[ChannelId]) -> Self {
        let mut host = Self::with_storage(channels, true).await;
        host.hosting =
            Some(crate::services::provider_hosting::ForcedHosting::non_terminal("claude"));
        host
    }

    async fn with_storage(channels: &[ChannelId], storage: bool) -> Self {
        Self::with_provider(channels, storage, ProviderKind::Claude).await
    }

    fn channel_name(provider: &ProviderKind, channel: ChannelId) -> String {
        let suffix = provider.registry_entry().unwrap().channel_suffix.unwrap();
        format!("headless-fixture-{channel}{suffix}")
    }

    async fn with_provider(channels: &[ChannelId], storage: bool, provider: ProviderKind) -> Self {
        use crate::app_state::AppState;
        use crate::services::dispatched_sessions::{
            HookSessionBody, HookSessionQuery, hook_session_with_query,
        };
        use axum::extract::{Query, State};

        let root = crate::config::TestRuntimeRootGuard::new();
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_test_writer()
            .try_init();
        let legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let workspace = tempfile::tempdir().unwrap();
        let config_path = workspace.path().join("fixture.yaml");
        std::fs::write(&config_path, "server: {}\ndata: {dir: data}\nagents: []\n").unwrap();
        let cli = workspace.path().join("claude");
        let tmux = workspace.path().join("tmux");
        let calls = workspace.path().join("calls");
        std::fs::write(&tmux, "#!/nonexistent/p4-tmux-fixture-interpreter\n").unwrap();
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&cli, format!(
            "#!/bin/sh\nprintf 'start\\n' >> '{}'\ncat > '{}.prompt'\nprintf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"fixture answer\",\"session_id\":\"73300000-0000-4000-8000-000000000004\"}}'\n",
            calls.display(), calls.display()
        )).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let vars = vec![
            crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(
                workspace.path(),
            ),
            set("AGENTDESK_CONFIG", &config_path),
            set("AGENTDESK_CLAUDE_PATH", &cli),
            set("AGENTDESK_TMUX_PATH", &tmux),
            set("CLAUDE_CONFIG_DIR", workspace.path()),
        ];
        let config = crate::config::Config::default();
        crate::services::tui_o::channel_policy::install(&config).unwrap();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let version: String = sqlx::query_scalar("SELECT version()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(version.contains("PostgreSQL"));
        let broadcast_tx = crate::eventbus::new_broadcast();
        let app_state = AppState::<health::HealthRegistry> {
            pg_pool: Some(pool.clone()),
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: None,
        };
        let router = axum::Router::new();
        let router = if provider == ProviderKind::Antigravity {
            router.route(
                "/api/dispatched-sessions/claude-session-id",
                axum::routing::get(
                    crate::services::dispatched_sessions::get_claude_session_id::<
                        health::HealthRegistry,
                    >,
                ),
            )
        } else {
            router
        };
        let terminal_ack = Arc::new(std::sync::Mutex::new(None));
        let confirmed = terminal_ack.clone();
        let app = router
            .route(
                "/api/dispatched-sessions/webhook",
                axum::routing::post(
                    move |state: State<AppState<health::HealthRegistry>>,
                          query: Query<HookSessionQuery>,
                          body: axum::Json<HookSessionBody>| async move {
                        let terminal = body.status.as_deref() == Some("idle");
                        let channel = body.channel_id.clone();
                        let fenced = query.expected_turn_nonce.is_some();
                        let result = hook_session_with_query(state, query, body).await;
                        if terminal {
                            *confirmed.lock().unwrap() = Some((channel, fenced && result.is_ok()));
                        }
                        if terminal
                            && std::env::var("ADK_TEST_REPLAY_PEER_ROLE").ok().as_deref()
                                == Some("owner")
                        {
                            println!("P5_TERMINAL_SNAPSHOT_BARRIER");
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                        result
                    },
                ),
            )
            .fallback(|| async { axum::Json(serde_json::json!({"ok": true})) })
            .with_state(app_state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        crate::services::discord::internal_api::init(port, None);
        let mock = discord_mock::DiscordMockState::new();
        for &channel in channels {
            mock.allow_guild_channel(channel.get(), &Self::channel_name(&provider, channel));
        }
        let (proxy, gateway, discord) = discord_mock::start(mock.clone()).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        let registry = Arc::new(health::HealthRegistry::new());
        registry
            .register_http(provider.as_str().into(), ctx.http.clone())
            .await;
        registry
            .set_utility_bot_http_for_tests(
                crate::domain::bot_role::UtilityBotRole::Notify,
                ctx.http.clone(),
            )
            .await;
        let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(
            storage.then(|| pool.clone()),
        );
        {
            let inner = Arc::get_mut(&mut shared).unwrap();
            inner.provider = provider.clone();
            inner.settings.get_mut().provider = provider.clone();
            inner.api_port = port;
            inner.token_hash = crate::utils::discord::discord_token_hash("test-token");
            inner.health_registry = (&registry).into();
        }
        shared
            .http
            .cached_serenity_ctx
            .set(ctx)
            .unwrap_or_else(|_| panic!("context already set"));
        shared
            .http
            .cached_bot_token
            .set("test-token".into())
            .unwrap();
        for &channel in channels {
            let name = Self::channel_name(&provider, channel);
            crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, &name)
                .await;
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&channel).unwrap();
            session.current_path = Some(workspace.path().display().to_string());
        }
        registry
            .register(provider.as_str().into(), shared.clone())
            .await;
        Self {
            shared,
            registry,
            pool,
            mock,
            terminal_ack,
            servers: vec![server, discord],
            calls,
            channels: channels.to_vec(),
            _workspace: workspace,
            vars,
            db,
            _legacy: legacy,
            hosting: None,
            root,
        }
    }

    pub(crate) async fn with_thread(
        parent: ChannelId,
        thread: ChannelId,
        provider: ProviderKind,
    ) -> Self {
        let mut host = Self::with_provider(&[parent], true, provider.clone()).await;
        let name = provider.as_str();
        let binding = serde_json::json!({
            "server": {}, "data": {"dir":"data"},
            "agents": [{"id":"thread-start-agent","name":"Thread fixture","provider":name,
                "channels":{(name):{"id":parent.to_string(),"name":Self::channel_name(&provider,parent),
                    "workspace":host._workspace.path(),"thread_inherit":true}}}]
        });
        std::fs::write(
            host._workspace.path().join("fixture.yaml"),
            binding.to_string(),
        )
        .unwrap();
        assert!(settings::resolve_workspace(parent, None).is_some());
        host.mock
            .park_first_placeholder
            .store(false, std::sync::atomic::Ordering::SeqCst);
        std::fs::write(
            host._workspace.path().join("tmux"),
            "#!/bin/sh\necho \"can't find session: fixture\" >&2\nexit 1\n",
        )
        .unwrap();
        crate::services::platform::binary_resolver::runtime_command("tmux").unwrap();
        host.mock.add_thread(thread.get(), parent.get());
        host.channels.push(thread);
        host.shared.settings.write().await.allowed_channel_ids = vec![parent.get()];
        host.shared
            .bot_connected
            .store(true, std::sync::atomic::Ordering::SeqCst);
        host
    }

    pub(crate) fn hold_managed_row(&self, channel: ChannelId) {
        let row = InflightTurnState::new(
            self.shared.provider.clone(),
            channel.get(),
            None,
            7,
            9747999,
            0,
            "previous input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        crate::services::discord::inflight::save_inflight_state_create_new(&row).unwrap();
    }

    pub(crate) async fn assert_managed_row_preserved(&self, channel: ChannelId) {
        let row = crate::services::discord::inflight::load_inflight_state_read_only(
            &self.shared.provider,
            channel.get(),
        )
        .unwrap();
        assert_eq!(row.user_msg_id, 9747999);
        assert!(
            self.shared
                .mailbox(channel)
                .snapshot()
                .await
                .cancel_token
                .is_none()
        );
    }

    pub(crate) fn count_dispatches(channel: ChannelId) {
        *super::super::provider_dispatch::COUNTED_DISPATCHES
            .lock()
            .unwrap() = Some((channel.get(), 0));
    }

    pub(crate) fn dispatches(channel: ChannelId) -> usize {
        let (target, count) = super::super::provider_dispatch::COUNTED_DISPATCHES
            .lock()
            .unwrap()
            .take()
            .unwrap();
        assert_eq!(target, channel.get());
        count
    }

    pub(crate) async fn session(&self, channel: ChannelId) -> Option<String> {
        self.shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel)
            .and_then(|session| session.session_id.clone())
    }

    pub(crate) fn capture_turn(
        &self,
        channel: ChannelId,
        phase: &str,
    ) -> impl Future<Output = (String, Option<String>)> {
        self.capture_with_reader(channel, phase, None)
    }

    fn capture_with_reader(
        &self,
        channel: ChannelId,
        phase: &str,
        reader: Option<Reader>,
    ) -> impl Future<Output = (String, Option<String>)> {
        use super::super::provider_dispatch::{INPUT_PROMPT_PROBE, input_result};
        use crate::services::discord::replay_policy::live::{Seen, TerminalKind};
        use crate::services::discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE;
        use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
        let response = format!("fixture answer {channel} {phase}");
        let answer = input_result::set_result(channel.get(), response.clone());
        let (capture, submitted) = tokio::sync::oneshot::channel();
        *INPUT_PROMPT_PROBE.lock().unwrap() = Some((channel.get(), capture));
        let (entered, release) = super::super::hold_input_effect_for_tests(channel.get());
        let (completed, bridge_completed) = tokio::sync::oneshot::channel();
        *BRIDGE_COMPLETION_PROBE.lock().unwrap() = Some((channel, completed));
        async move {
            let _answer = answer;
            let wait = Duration::from_secs(20);
            tokio::time::timeout(wait, entered)
                .await
                .expect("provider dispatch")
                .unwrap();
            let input = submitted.await.unwrap();
            let writer_reports_end = self.shared.provider == ProviderKind::Claude
                && matches!(parent_policy(channel.get()), PolicyHost::Herdr { .. });
            if let Some(reader) = reader {
                let token = self
                    .shared
                    .mailbox(channel)
                    .snapshot()
                    .await
                    .cancel_token
                    .unwrap();
                let live = token.replay_attempt().unwrap();
                match reader {
                    Reader::Done => {
                        live.record(Seen::Terminal(TerminalKind::Done));
                        live.record(Seen::StdoutEof);
                        live.record(Seen::Exited { waited: true });
                        live.record(Seen::StderrDrained);
                    }
                    Reader::Broken => live.record(Seen::Broken),
                }
            }
            release.send(()).unwrap();
            tokio::time::timeout(wait, bridge_completed)
                .await
                .expect("bridge completion")
                .unwrap();
            let messages = self.mock.delivered_texts();
            let mut matching = messages.iter().filter(|text| {
                crate::services::discord::session_banner::relays_body(text, &response)
            });
            let Some(wire) = matching.next() else {
                panic!("missing {response} in {messages:?}");
            };
            assert!(
                matching.next().is_none(),
                "duplicate {response} in {messages:?}"
            );
            assert_eq!(self.mock.visible_in(channel.get(), wire), 1, "{response}");
            assert_eq!(self.mock.visible_delivery_count(wire), 1, "{response}");
            assert_eq!(
                self.terminal_ack.lock().unwrap().take(),
                (!matches!(reader, Some(Reader::Broken)) && !writer_reports_end)
                    .then(|| (Some(channel.to_string()), true)),
                "unconfirmed terminal session update for {response}"
            );
            (input.prompt, input.session_id)
        }
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .count()
    }

    pub(crate) async fn close(mut self) {
        for &channel in &self.channels {
            let provider = &self.shared.provider;
            let name = provider.build_tmux_session_name(&Self::channel_name(provider, channel));
            if let Some(handle) = crate::services::session_backend::remove_process_session(&name) {
                crate::services::session_backend::terminate_process_handle(handle);
            }
            self.shared.mailboxes.remove_fixture_for_test(channel);
        }
        for server in self.servers.drain(..) {
            server.abort();
        }
        self.pool.close().await;
        let Self { db, vars, root, .. } = self;
        drop(db);
        drop(vars);
        drop(root);
    }
}

#[tokio::test(start_paused = true)]
async fn exact_retry_waits_for_foreign_turn_arriving_during_retirement() {
    use crate::services::discord::{inflight, make_shared_data_for_tests};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(9_747_991);
    let put = |message, receipt, token: Option<&CancelToken>| {
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            7,
            message,
            0,
            "reserved input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.replay_receipt_id = receipt;
        row.turn_nonce = token.and_then(CancelToken::turn_nonce).map(str::to_owned);
        inflight::save_inflight_state_create_new(&row).unwrap();
    };
    let wait = || {
        replay_start::wait_for_retry_owner(
            &shared,
            &provider,
            channel,
            (31, 101, &[103]),
            tokio::time::Instant::now() + Duration::from_secs(30),
            None,
        )
    };
    put(101, Some(31), None);
    let mut ready = Box::pin(wait());
    assert!(
        tokio::time::timeout(Duration::from_millis(60), ready.as_mut())
            .await
            .is_err()
    );
    assert!(inflight::clear_inflight_state(&provider, channel.get()));
    let other = Arc::new(CancelToken::new());
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &shared,
            channel,
            other.clone(),
            UserId::new(7),
            MessageId::new(102),
        )
        .await
    );
    put(102, Some(32), Some(&other));
    assert!(
        tokio::time::timeout(Duration::from_secs(31), ready.as_mut())
            .await
            .is_err()
    );
    let foreign = inflight::load_inflight_state_read_only(&provider, channel.get()).unwrap();
    assert_eq!(
        (foreign.user_msg_id, foreign.replay_receipt_id),
        (102, Some(32))
    );
    assert!(inflight::clear_inflight_state(&provider, channel.get()));
    let finished = crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches(
        &shared,
        &provider,
        channel,
        MessageId::new(102),
    )
    .await;
    assert!(
        finished
            .removed_token
            .is_some_and(|token| Arc::ptr_eq(&token, &other))
    );
    assert!(ready.await);
    put(102, Some(32), None);
    assert!(!wait().await);
    assert!(inflight::clear_inflight_state(&provider, channel.get()));
    put(103, Some(33), None);
    assert!(!wait().await);
    assert!(inflight::clear_inflight_state(&provider, channel.get()));
    put(101, Some(32), None);
    assert!(!wait().await);
    assert!(inflight::clear_inflight_state(&provider, channel.get()));
    let token = Arc::new(CancelToken::new());
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            UserId::new(7),
            MessageId::new(101),
        )
        .await
    );
    let held = || {
        replay_start::wait_for_retry_owner(
            &shared,
            &provider,
            channel,
            (31, 101, &[103]),
            tokio::time::Instant::now() + Duration::from_secs(30),
            Some(&token),
        )
    };
    put(102, Some(32), None);
    let mut claimed = Box::pin(held());
    assert!(
        tokio::time::timeout(Duration::from_millis(60), claimed.as_mut())
            .await
            .is_err()
    );
    assert!(inflight::clear_inflight_state(&provider, channel.get()));
    assert!(claimed.await);
    put(101, Some(31), Some(&token));
    assert!(
        !tokio::time::timeout(Duration::from_millis(60), held())
            .await
            .unwrap()
    );
    assert!(inflight::clear_inflight_state(&provider, channel.get()));
    token
        .cancelled
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(!held().await);
    assert_eq!(shared.mailbox(channel).snapshot().await.queue_depth(), 0);
}

async fn stored_retry(
    host: &Host,
    request: &replay_start::Request<'_>,
    key: &str,
    session: Option<&str>,
) -> (
    i64,
    String,
    crate::services::discord::replay_policy::RetryPermit,
) {
    use crate::db::replay_disposition::write::{self, BeginFrom, EffectProjection};
    use crate::services::discord::replay_policy::live::{RawObservation, Seen};
    use crate::services::discord::replay_policy::permit::EffectTarget;
    use crate::services::discord::replay_policy::{self, ReplayDecision};
    use crate::services::discord::router::intake_dispatch::replay_admission as admission;
    let channel = request.channel;
    let mut input = admission::discord_input(
        "claude",
        channel.get(),
        request.reservation.user_msg_id().get(),
        [],
        request.text,
    );
    input.request_key = format!(
        "headless:claude:{channel}:{}",
        request.reservation.turn_id(channel)
    );
    input.owner_id = request.owner.get().to_string();
    let registered = write::register_or_reuse(&host.pool, &input, "p4-old-node")
        .await
        .unwrap();
    let previous = registered.episode_nonce.unwrap();
    let target = EffectTarget::ProviderStart {
        provider: "claude".into(),
        channel: channel.to_string(),
    }
    .key();
    let old = write::begin(
        &host.pool, registered.id, BeginFrom::Registered { nonce: &previous },
        &EffectProjection {
            effect_target: &target,
            input_hash: "previous-start-input",
            binding: &serde_json::json!({"driver_scope":"legacy-prompt","runtime_scope":"owned_direct"}),
        },
        replay_policy::incarnation(),
    ).await.unwrap().into_parts().0;
    sqlx::query("INSERT INTO sessions(session_key,channel_id,provider,status,current_replay_receipt_id,replay_episode_nonce,claude_session_id,identity_kind,discord_token_hash) VALUES($1,$2,'claude','turn_active',$3,$4,$5,'discord_channel',$6)")
        .bind(key).bind(channel.to_string()).bind(registered.id).bind(&previous).bind(session).bind(&host.shared.token_hash)
        .execute(&host.pool).await.unwrap();
    let mut observation = RawObservation::for_attempt(&old);
    for seen in [
        Seen::StdoutEof,
        Seen::Exited { waited: true },
        Seen::StderrDrained,
    ] {
        observation.record(seen);
    }
    let ReplayDecision::AllowStartupRetry(retry) =
        replay_policy::decide_stale(&host.pool, Some(old), &observation, None).await
    else {
        panic!("the persisted attempt must yield an exact continuation");
    };
    (registered.id, previous, retry)
}

#[test]
fn protected_http_reentry_after_independent_release_executes_its_successor_once_pg() {
    let name = concat!(
        module_path!(),
        "::protected_http_reentry_after_independent_release_executes_its_successor_once_pg"
    );
    if !child(name) {
        return;
    }
    protected_reentry(Reader::Done);
}

#[test]
fn protected_http_reentry_with_broken_reader_withholds_idle_pg() {
    if child(concat!(
        module_path!(),
        "::protected_http_reentry_with_broken_reader_withholds_idle_pg"
    )) {
        protected_reentry(Reader::Broken);
    }
}

fn protected_reentry(reader: Reader) {
    intake_replay_rt().block_on(async {
        use crate::services::discord::replay_policy::{ExactHandoff, ExactRetry};
        use crate::services::discord::{inflight, mailbox_try_start_turn};
        let channel = ChannelId::new(9_747_992);
        let provider = ProviderKind::Claude;
        let host = Host::new(&[channel]).await;
        let owner = UserId::new(7);
        let text = "preserve the exact http input";
        let reservation = crate::services::discord::router::reserve_headless_turn().http_start();
        let message = reservation.user_msg_id();
        let request = replay_start::Request {
            ctx: host.shared.http.cached_serenity_ctx.get().unwrap(),
            shared: &host.shared,
            provider: &provider,
            agent: None,
            channel,
            text,
            owner,
            owner_name: "caller",
            token: "test-token",
            source: Some("api"),
            metadata: None,
            channel_hint: None,
            dm_hint: None,
            reservation,
        };
        let key = headless_session_key(&host.shared, channel, &provider)
            .await
            .unwrap();
        let (receipt, previous, permit) = stored_retry(&host, &request, &key, None).await;
        let next = permit.next_nonce().to_owned();
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            owner.get(),
            message.get(),
            0,
            text.into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.session_key = Some(key);
        row.replay_receipt_id = Some(receipt);
        let gateway = request.gateway(
            &mut row,
            &Vec::new(),
            host._workspace.path().to_str().unwrap(),
            &crate::services::turn_host::TurnHost::NonTerminal,
        );
        let foreign = MessageId::new(9_747_993);
        let other = Arc::new(CancelToken::new());
        assert!(mailbox_try_start_turn(&host.shared, channel, other.clone(), owner, foreign).await);
        let mut occupied = row.clone();
        occupied.user_msg_id = foreign.get();
        occupied.turn_nonce = other.turn_nonce().map(str::to_owned);
        occupied.replay_receipt_id = None;
        inflight::save_inflight_state_create_new(&occupied).unwrap();
        Host::count_dispatches(channel);
        let outbox = tokio::spawn(crate::server::outbox_worker::message_outbox_loop(
            Arc::new(host.pool.clone()),
            Some(host.registry.clone()),
        ));
        let capture = host.capture_with_reader(channel, "successor", Some(reader));
        let mut reentry = gateway.schedule_exact_retry_with_history(
            channel,
            ExactRetry {
                user_message_id: message,
                sources: vec![],
                request_owner: owner,
                text: text.into(),
                reply_context: None,
                permit,
            },
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), reentry.as_mut())
                .await
                .is_err()
        );
        let occupied = inflight::load_inflight_state_read_only(&provider, channel.get()).unwrap();
        assert!(matches!(
            inflight::clear_inflight_state_for_snapshot(&provider, &occupied),
            inflight::GuardedClearOutcome::Cleared
        ));
        crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches(
            &host.shared,
            &provider,
            channel,
            foreign,
        )
        .await;
        let limit = Duration::from_secs(20);
        assert_eq!(
            tokio::time::timeout(limit, reentry).await.unwrap(),
            ExactHandoff::Started
        );
        let successor = inflight::load_inflight_state_read_only(&provider, channel.get()).unwrap();
        assert_eq!(
            (successor.user_msg_id, successor.replay_receipt_id),
            (message.get(), Some(receipt))
        );
        let lineage: (String, String) = sqlx::query_as(
            "SELECT replay_retry_of_nonce, replay_episode_nonce FROM intake_outbox WHERE id=$1",
        )
        .bind(receipt)
        .fetch_one(&host.pool)
        .await
        .unwrap();
        assert_eq!(lineage, (previous, next));
        let (prompt, session) = capture.await;
        assert!(prompt.contains(text));
        assert!(session.is_none());
        assert_eq!(Host::dispatches(channel), 1);
        let disposition: String =
            sqlx::query_scalar("SELECT replay_disposition FROM intake_outbox WHERE id=$1")
                .bind(receipt)
                .fetch_one(&host.pool)
                .await
                .unwrap();
        assert_eq!(
            disposition,
            match reader {
                Reader::Done => "classified_normal",
                Reader::Broken => "withheld",
            }
        );
        outbox.abort();
        host.close().await;
    });
}

#[test]
fn p4_exact_begin_ack_loss_never_clears_or_starts_again_pg() {
    let name = concat!(
        module_path!(),
        "::p4_exact_begin_ack_loss_never_clears_or_starts_again_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        use crate::services::discord::replay_policy::{self, ExactHandoff};
        use crate::services::discord::router::intake_dispatch::replay_admission as admission;
        use replay_start::{Prepared, Request};
        let channel = ChannelId::new(7_330_412);
        let host = Host::new(&[channel]).await;
        let reservation = crate::services::discord::router::reserve_headless_turn();
        let message = reservation.user_msg_id().get();
        let owner = UserId::new(7);
        let text = "caller rendered original";
        let key = "p4-existing-receipt";
        let ctx = host.shared.http.cached_serenity_ctx.get().unwrap();
        let request = Request {
            ctx,
            shared: &host.shared,
            provider: &ProviderKind::Claude,
            agent: None,
            channel,
            text,
            owner,
            owner_name: "caller",
            token: "test-token",
            source: Some("api"),
            metadata: None,
            channel_hint: None,
            dm_hint: None,
            reservation,
        };
        let (receipt, previous, retry) = stored_retry(&host, &request, key, Some("stale")).await;
        let next = retry.next_nonce().to_owned();
        let hold = retry.abandonment();
        host.shared.core.lock().await.sessions.get_mut(&channel).unwrap().memento_context_loaded = true;
        let mut local_session = Some("stale".to_owned());
        let mut state = InflightTurnState::new(
            ProviderKind::Claude, channel.get(), None, owner.get(), message, 0,
            text.into(), local_session.clone(), None, None, None, 0,
        );
        let uploads = Vec::new();
        let cwd = host._workspace.path().to_str().unwrap();
        let prepared = || Prepared {
            prompt: text, cwd, reply: None, uploads: &uploads, session_key: Some(key), tmux: None,
        };
        let token = Arc::new(CancelToken::new());
        admission::lost_ack_test_support::lose_next_ack(channel.get());
        let (result, handoff) = replay_policy::hand_over(
            retry, request.checked_start(&mut state, prepared(), &mut local_session, &token),
        ).await;
        assert!(matches!(result, Err(HeadlessTurnStartError::Conflict(_))));
        assert_eq!(handoff, ExactHandoff::Refused);
        let row: (String, String, Option<String>) = sqlx::query_as(
            "SELECT replay_disposition,replay_episode_nonce,replay_retry_of_nonce FROM intake_outbox WHERE id=$1",
        ).bind(receipt).fetch_one(&host.pool).await.unwrap();
        assert_eq!(row, ("started_unclassified".into(), next, Some(previous)));
        assert_eq!(local_session.as_deref(), Some("stale"));
        assert_eq!(host.starts(), 0, "a committed-but-unacknowledged begin cannot execute");
        assert!(host.shared.core.lock().await.sessions[&channel].memento_context_loaded, "local context reset runs only after ACK");
        tokio::time::timeout(Duration::from_secs(15), hold.abandon("exact begin acknowledgement was lost")).await.unwrap();
        let disposition: String = sqlx::query_scalar(
            "SELECT replay_disposition FROM intake_outbox WHERE id=$1",
        ).bind(receipt).fetch_one(&host.pool).await.unwrap();
        assert_eq!(disposition, "withheld");
        assert!(matches!(
            request.admit(&mut state, prepared(), &token).await,
            Err(admission::StartStop::Consumed)
        ));
        host.close().await;
    });
}

#[test]
fn headless_turn_start_delivers_3200_korean_chars_without_truncation_pg() {
    let name = concat!(
        module_path!(),
        "::headless_turn_start_delivers_3200_korean_chars_without_truncation_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_976_501);
        let host = Host::new(&[channel]).await;
        let prompt = format!("{}__ROUTINE_END__", "루틴".repeat(1600));
        assert!(prompt.len() > 9600);
        use super::super::provider_dispatch::{INPUT_PROMPT_PROBE, input_result};
        let _answer = input_result::set_result(channel.get(), "fixture answer".into());
        let (capture, submitted) = tokio::sync::oneshot::channel();
        *INPUT_PROMPT_PROBE.lock().unwrap() = Some((channel.get(), capture));
        let (entered, release) = super::super::hold_input_effect_for_tests(channel.get());
        let started = health::start_headless_agent_turn(
            &host.registry,
            channel,
            ProviderKind::Claude,
            prompt.clone(),
            Some("api".into()),
            None,
            Some(Host::channel_name(&ProviderKind::Claude, channel)),
        )
        .await;
        assert!(started.is_ok(), "{started:?}");
        let wait = Duration::from_secs(20);
        tokio::time::timeout(wait, entered).await.unwrap().unwrap();
        let delivered = tokio::time::timeout(wait, submitted)
            .await
            .unwrap()
            .unwrap()
            .prompt;
        release.send(()).unwrap();
        assert!(
            delivered.contains(&prompt),
            "{} bytes reached the provider",
            delivered.len()
        );
        assert!(delivered.contains("__ROUTINE_END__"));
        assert!(!delivered.contains("... [truncated]"));
        let deadline = tokio::time::Instant::now() + wait;
        while crate::services::discord::mailbox_snapshot(&host.shared, channel)
            .await
            .cancel_token
            .is_some()
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the started turn released its mailbox"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        host.close().await;
    });
}

#[path = "replay_start_origin_tests.rs"]
mod origin_tests;

#[test]
fn agy_standby_http_start_refuses_without_queueing_pg() {
    if !child(concat!(
        module_path!(),
        "::agy_standby_http_start_refuses_without_queueing_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(10_203_004);
        let provider = ProviderKind::Antigravity;
        let host = Host::with_provider(&[channel], true, provider.clone()).await;
        let boot = crate::services::discord::catch_up::classification_order_tests::agy_boot(
            channel.get(),
            "mini",
        );
        let result = Box::pin(start_reserved_headless_turn_admitted(
            host.shared.http.cached_serenity_ctx.get().unwrap(),
            channel,
            "headless",
            "caller",
            UserId::new(7),
            &host.shared,
            "test-token",
            Some("api"),
            None,
            Some(Host::channel_name(&provider, channel)),
            Some(false),
            crate::services::discord::router::reserve_headless_turn().http_start(),
            None,
            false,
        )).await;
        let mailbox = crate::services::discord::mailbox_snapshot(&host.shared,channel).await;
        assert_eq!((matches!(&result, Err(HeadlessTurnStartError::Internal(reason)) if reason.contains("book")), mailbox.intervention_queue.len()),(true,0),"{result:?}");
        assert_eq!(host.starts(),0);
        drop(boot);
        host.close().await;
    });
}

#[tokio::test]
async fn i10742_turn_start_names_a_cached_channel_or_thread_while_discord_blocks() {
    use crate::services::discord::test_fixtures::{self, discord_http::MockDiscord};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let blocked = |_: &axum::http::Method, _: &str| Some((429, serde_json::json!({})));
    let discord = MockDiscord::start_with(Arc::new(blocked)).await;
    let (_, gateway, server) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx = test_fixtures::gateway_context_for_test(discord.http.clone(), gateway).await;
    let mut guild = serde_json::to_value(serenity::model::guild::Guild::default()).unwrap();
    guild["id"] = serde_json::json!("1074200");
    guild["channels"] = serde_json::json!([{"id": "1074201", "guild_id": "1074200", "type": 0,
        "name": "blocked-cc", "position": 0, "permission_overwrites": []}]);
    guild["threads"] = serde_json::json!([{"id": "1074202", "guild_id": "1074200", "type": 11,
        "name": "blocked-thread-cc", "parent_id": "1074201", "position": 0,
        "permission_overwrites": []}]);
    let mut created: serenity::model::event::GuildCreateEvent =
        serde_json::from_value(guild).unwrap();
    ctx.cache.update(&mut created);
    let shared = crate::services::discord::make_shared_data_for_tests();
    test_fixtures::ready_gateway_for_test(&shared, ctx);
    let start = |channel| {
        super::owner_start_pane(&shared, ChannelId::new(channel), &serde_json::Value::Null)
    };
    for cached in [1074201, 1074202] {
        assert!(start(cached).await.is_ok(), "{cached}");
    }
    assert!(start(1074203).await.is_err());
    server.abort();
}
