//! Real health reservation, webhook and CLI witnesses for non-TUI replay starts.
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::admin_host_guard::tests::{api_child, intake_replay_rt};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{health, mailbox_snapshot};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

fn child(name: &str) -> bool {
    api_child(
        name.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
            .unwrap_or(name),
    )
}

struct Host {
    shared: Arc<SharedData>,
    registry: Arc<health::HealthRegistry>,
    pool: sqlx::PgPool,
    servers: Vec<tokio::task::JoinHandle<()>>,
    calls: std::path::PathBuf,
    channels: Vec<ChannelId>,
    _workspace: tempfile::TempDir,
    vars: Vec<crate::config::TestEnvVarGuard>,
    db: TestPostgresDb,
    _legacy: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    root: crate::config::TestRuntimeRootGuard,
}

impl Host {
    fn set_env_path(
        &self,
        key: &'static str,
        path: &std::path::Path,
    ) -> crate::config::TestEnvVarGuard {
        let _ = &self.root;
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(key, path)
    }

    async fn new(channels: &[ChannelId]) -> Self {
        Self::with_storage(channels, true).await
    }

    async fn with_storage(channels: &[ChannelId], storage: bool) -> Self {
        Self::with_provider(channels, storage, ProviderKind::Claude).await
    }

    fn channel_name(provider: &ProviderKind, channel: ChannelId) -> String {
        let suffix = provider.registry_entry().unwrap().channel_suffix.unwrap();
        format!("headless-fixture-{channel}{suffix}")
    }

    async fn with_provider(channels: &[ChannelId], storage: bool, provider: ProviderKind) -> Self {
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
        crate::services::platform::tmux::invalidate_availability_cache();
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
        let app_state = crate::app_state::AppState::<health::HealthRegistry> {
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
        let app =
            router
                .route(
                    "/api/dispatched-sessions/webhook",
                    axum::routing::post(
                        |state: axum::extract::State<
                            crate::app_state::AppState<health::HealthRegistry>,
                        >,
                         query: axum::extract::Query<
                            crate::services::dispatched_sessions::HookSessionQuery,
                        >,
                         body: axum::Json<
                            crate::services::dispatched_sessions::HookSessionBody,
                        >| async move {
                            let terminal = body.status.as_deref() == Some("idle");
                            let result =
                                crate::services::dispatched_sessions::hook_session_with_query(
                                    state, query, body,
                                )
                                .await;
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
        let (proxy, gateway, discord) = discord_mock::start(mock).await;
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
            servers: vec![server, discord],
            calls,
            channels: channels.to_vec(),
            _workspace: workspace,
            vars,
            db,
            _legacy: legacy,
            root,
        }
    }

    async fn start(
        &self,
        channel: ChannelId,
        source: &str,
        metadata: Option<serde_json::Value>,
        reservation: health::HeadlessAgentTurnReservation,
    ) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
        health::start_reserved_headless_agent_turn_with_owner_channel(
            &self.registry,
            channel,
            channel,
            self.shared.provider.clone(),
            "caller rendered original".into(),
            Some(source.into()),
            metadata,
            Some(Self::channel_name(&self.shared.provider, channel)),
            None,
            reservation,
        )
        .await
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .count()
    }

    async fn settled(&self, channel: ChannelId) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            crate::server::outbox_worker::drain_message_outbox_once(
                &Arc::new(self.pool.clone()),
                &self.registry,
                "p4-owned-fixture",
            )
            .await;
            let (protected_pending, delivery_pending):(bool,bool)=sqlx::query_as(
                "SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE channel_id=$1 AND replay_disposition IN ('started_unclassified','startup_failed_no_effect')),
                        EXISTS(SELECT 1 FROM message_outbox WHERE target=$2 AND source='headless_turn' AND status IN ('pending','sending'))")
                .bind(channel.to_string()).bind(format!("channel:{channel}")).fetch_one(&self.pool).await.unwrap();
            if self.starts() > 0
                && !protected_pending
                && !delivery_pending
                && mailbox_snapshot(&self.shared, channel)
                    .await
                    .cancel_token
                    .is_none()
                // The bridge can release the mailbox before writing the terminal outbox row.
                && self.shared.restart.finalizing_turns.load(std::sync::atomic::Ordering::Relaxed) == 0
                && !crate::services::discord::live_bridge::is_live(
                    &self.shared.provider,
                    channel.get(),
                )
            {
                crate::server::outbox_worker::drain_message_outbox_once(
                    &Arc::new(self.pool.clone()),
                    &self.registry,
                    "p4-final-fixture-drain",
                )
                .await;
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "headless turn did not settle; native starts={}; token={}; finalizing={}; live={}; diagnostic={}",
                self.starts(),
                mailbox_snapshot(&self.shared, channel)
                    .await
                    .cancel_token
                    .is_some(),
                self.shared
                    .restart
                    .finalizing_turns
                    .load(std::sync::atomic::Ordering::Relaxed),
                crate::services::discord::live_bridge::is_live(
                    &self.shared.provider,
                    channel.get()
                ),
                std::fs::read_to_string(
                    crate::services::discord::runtime_store::agentdesk_root()
                        .unwrap()
                        .join(format!("debug/{}.log", self.shared.provider.as_str()))
                )
                .unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn native_started(&self, expected: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.starts() < expected {
            assert!(
                tokio::time::Instant::now() < deadline,
                "native positive control {expected}: {}",
                self.starts()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(self.starts(), expected);
    }

    fn direct_metadata(reservation: &health::HeadlessAgentTurnReservation) -> serde_json::Value {
        serde_json::json!({"routine_id":"p4-direct-request", "turn_id":reservation.turn_id(),
            "execution_strategy":"fresh", "execution_mode":"process"})
    }

    async fn close(mut self) {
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

#[test]
fn registered_agy_routes_persistent_but_not_independent_routine_input_pg() {
    if !child(concat!(
        module_path!(),
        "::registered_agy_routes_persistent_but_not_independent_routine_input_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        use crate::services::tui_o::{
            channel_policy::BootChannels, cutover, ownership, writer::agy_delivery,
        };
        use crate::services::turn_host::{TurnHost, for_key};
        use ProviderKind::{Antigravity, Claude};
        use admission::Standing;

        let channel = ChannelId::new(8_339_222);
        let host = Host::with_provider(&[channel], true, Antigravity).await;
        let hosts = crate::config::session_hosts::force_for_test(
            Some("agy-fixture"),
            &[(channel.get(), "agy-fixture")],
        )
        .with_mode(crate::config::session_hosts::EndpointMode::UserDefault);
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "agents": [{"id":"fixture","name":"Fixture","channels":{
                "antigravity":{"id":channel.to_string(),"runtime":"tui"}
            }}],
            "tui_o":{"writer":{"channels":[channel.get()],"all_tui":false}}
        }))
        .unwrap();
        let selection =
            cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let enabled = crate::services::agy_acp::relay::steering_tests::enable();
        host.shared
            .restart
            .reconcile_done
            .store(true, std::sync::atomic::Ordering::Release);
        agy_delivery::record_custody_scan(host.root.path(), [channel.get()]);
        let gate = ownership::gate(Antigravity.as_str());
        gate.acquired();
        for (provider, strategy, mode, text, expected) in [
            (Antigravity, "persistent", None, "routine body", true),
            (Antigravity, "fresh", None, "routine body", false),
            (
                Antigravity,
                "fresh",
                Some("headless"),
                "routine body",
                false,
            ),
            (Antigravity, "fresh", Some("process"), "routine body", false),
            (Antigravity, "", None, "DISPATCH: job", false),
            (Claude, "persistent", None, "routine body", false),
        ] {
            let metadata = serde_json::json!({
                "routine_id": "fixture", "execution_strategy": strategy, "execution_mode": mode
            });
            let request = replay_start::Request {
                ctx: host.shared.http.cached_serenity_ctx.get().unwrap(),
                shared: &host.shared,
                provider: &provider,
                agent: None,
                channel,
                text,
                owner: UserId::new(7),
                owner_name: "caller",
                token: "test-token",
                source: (!strategy.is_empty()).then_some("routine"),
                metadata: (!strategy.is_empty()).then_some(&metadata),
                channel_hint: None,
                tmux_label: None,
                dm_hint: None,
                reservation: crate::services::discord::router::reserve_headless_turn(),
            };
            let key = request.start_key(None).await;
            let standing = Standing::of(request.metadata, key.label(request.tmux_label), false);
            let (channel_key, channel_input, refusal_standing) = request.input_scope(standing);
            let recorded = request.recorded_candidate(channel_input).unwrap();
            assert_eq!(
                recorded.is_some(),
                expected,
                "{provider:?} {strategy} {mode:?} {text}"
            );
            let refusal = key
                .refusal(&request, refusal_standing)
                .await
                .filter(|reason| admission::blocks(recorded.is_some(), reason));
            if provider == Claude {
                assert_eq!(refusal_standing, Standing::Apart);
                assert!(refusal.is_some());
            } else if expected {
                assert!(channel_key && channel_input);
                assert_eq!(refusal_standing, Standing::Channel);
                assert!(refusal.is_none());
            } else {
                assert!(!channel_input);
                assert_eq!(channel_key, strategy.is_empty());
                assert_eq!(refusal_standing, Standing::Apart);
                assert!(refusal.is_none());
                assert!(matches!(
                    for_key(
                        Some(&host.pool),
                        &provider,
                        channel.get(),
                        None,
                        channel_input
                    )
                    .await,
                    TurnHost::Tmux
                ));
            }
        }
        gate.close();
        drop((selection, hosts, enabled));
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
        use crate::db::replay_disposition::write::{self, BeginFrom, EffectProjection};
        use crate::services::discord::replay_policy::{self, ExactHandoff, ReplayDecision};
        use crate::services::discord::replay_policy::live::{RawObservation, Seen};
        use crate::services::discord::replay_policy::permit::EffectTarget;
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
            tmux_label: None,
            dm_hint: None,
            reservation,
        };
        let mut input = admission::discord_input("claude", channel.get(), message, [], text);
        input.request_key = format!("headless:claude:{channel}:{}", reservation.turn_id(channel));
        input.owner_id = owner.get().to_string();
        let registered = write::register_or_reuse(&host.pool, &input, "p4-old-node").await.unwrap();
        let previous = registered.episode_nonce.as_deref().unwrap();
        let target = EffectTarget::ProviderStart { provider: "claude".into(), channel: channel.to_string() }.key();
        let old = write::begin(
            &host.pool, registered.id, BeginFrom::Registered { nonce: previous },
            &EffectProjection {
                effect_target: &target,
                input_hash: "previous-start-input",
                binding: &serde_json::json!({"driver_scope":"legacy-prompt","runtime_scope":"owned_direct"}),
            },
            replay_policy::incarnation(),
        ).await.unwrap().into_parts().0;
        sqlx::query("INSERT INTO sessions(session_key,channel_id,provider,status,current_replay_receipt_id,replay_episode_nonce,claude_session_id) VALUES($1,$2,'claude','turn_active',$3,$4,'stale')")
            .bind(key).bind(channel.to_string()).bind(registered.id).bind(previous)
            .execute(&host.pool).await.unwrap();
        let mut observation = RawObservation::for_attempt(&old);
        for seen in [Seen::StdoutEof, Seen::Exited { waited: true }, Seen::StderrDrained] {
            observation.record(seen);
        }
        let ReplayDecision::AllowStartupRetry(retry) =
            replay_policy::decide_stale(&host.pool, Some(old), &observation, None).await
        else {
            panic!("the persisted attempt must yield an exact continuation");
        };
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
        ).bind(registered.id).fetch_one(&host.pool).await.unwrap();
        assert_eq!(row, ("started_unclassified".into(), next, Some(previous.into())));
        assert_eq!(local_session.as_deref(), Some("stale"));
        assert_eq!(host.starts(), 0, "a committed-but-unacknowledged begin cannot execute");
        assert!(host.shared.core.lock().await.sessions[&channel].memento_context_loaded, "local context reset runs only after ACK");
        tokio::time::timeout(Duration::from_secs(15), hold.abandon("exact begin acknowledgement was lost")).await.unwrap();
        let disposition: String = sqlx::query_scalar(
            "SELECT replay_disposition FROM intake_outbox WHERE id=$1",
        ).bind(registered.id).fetch_one(&host.pool).await.unwrap();
        assert_eq!(disposition, "withheld");
        assert!(matches!(
            request.admit(&mut state, prepared()).await,
            Err(admission::StartStop::Consumed)
        ));
        host.close().await;
    });
}

#[path = "replay_start_origin_tests.rs"]
mod origin_tests;

mod routine_provider_model_tests;
