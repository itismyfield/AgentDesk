//! Real health reservation, webhook and CLI witnesses for non-TUI replay starts.
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::discord::admin_host_guard::tests::{api_child, intake_replay_rt};
use crate::services::discord::replay_policy::activation::test_activation;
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
    async fn new(channels: &[ChannelId]) -> Self {
        Self::with_storage(channels, true).await
    }

    async fn with_storage(channels: &[ChannelId], storage: bool) -> Self {
        Self::with_provider(channels, storage, ProviderKind::Claude).await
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
        let wrapper = workspace.path().join("process-wrapper");
        std::fs::write(&wrapper, r#"#!/usr/bin/env python3
import sys, pathlib, subprocess, json
args = sys.argv[1:]
assert args[0] == 'tmux-wrapper'
value = lambda key: args[args.index(key)+1]
command = args[args.index('--')+1:]
result = subprocess.run(command, input=pathlib.Path(value('--prompt-file')).read_bytes(), capture_output=True)
output = result.stdout
if result.returncode:
    output += (json.dumps({'type':'result','is_error':True,'result':result.stderr.decode()})+'\n').encode()
pathlib.Path(value('--output-file')).write_bytes(output)
sys.exit(result.returncode)
"#).unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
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
            set("ADK_TEST_PROCESS_WRAPPER_EXE", &wrapper),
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
            engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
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
        for channel in channels {
            mock.allow_channel(channel.get());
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
            crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "")
                .await;
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&channel).unwrap();
            session.channel_name = Some(format!("headless-fixture-{channel}"));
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
            Some(format!("headless-fixture-{channel}")),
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
            let name = ProviderKind::Claude
                .build_tmux_session_name(&format!("headless-fixture-{channel}"));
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

impl Host {
    fn stale_cli(&self, activity: Option<&str>) {
        let before = match activity {
            Some("text") => {
                "printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"partial headless answer\"}]}}'\n"
            }
            Some("tool") => {
                "printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{}}]}}'\n"
            }
            None => "",
            _ => panic!("unknown activity"),
        };
        let script = format!(
            "#!/bin/sh\nprintf 'start\\n' >> '{}'\ncat > '{}.prompt'\n{}if [ $(wc -l < '{}') -eq 1 ]; then\nprintf '%s' 'Error: No conversation found' >&2\nexit 1\nfi\nprintf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"fixture answer\",\"session_id\":\"73300000-0000-4000-8000-000000000004\"}}'\n",
            self.calls.display(),
            self.calls.display(),
            before,
            self.calls.display()
        );
        std::fs::write(self._workspace.path().join("claude"), script).unwrap();
    }

    async fn disposition(&self, expected: &str) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
        loop {
            crate::server::outbox_worker::drain_message_outbox_once(
                &Arc::new(self.pool.clone()),
                &self.registry,
                "p5-disposition-fixture-drain",
            )
            .await;
            let row: Option<(String, serde_json::Value)> = sqlx::query_as(
                "SELECT replay_disposition, replay_preserved FROM intake_outbox WHERE replay_disposition IS NOT NULL ORDER BY id LIMIT 1")
                .fetch_optional(&self.pool).await.unwrap();
            if let Some((disposition, preserved)) = row
                && disposition == expected
            {
                return preserved;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "never reached {expected}; native starts={}",
                self.starts()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[test]
fn p4_exact_headless_quiet_stale_keeps_reservation_and_metadata_pg() {
    let name = concat!(
        module_path!(),
        "::p4_exact_headless_quiet_stale_keeps_reservation_and_metadata_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_330_405);
        let host = Host::new(&[channel]).await;
        host.stale_cli(None);
        let _active = test_activation::activate(channel.get());
        let reservation = health::reserve_headless_agent_turn(channel);
        let turn_id = reservation.turn_id().to_owned();
        let metadata = serde_json::json!({
            "routine_id": "same-routine", "routine_run_id": "same-durable-run", "turn_id": turn_id,
            "execution_strategy": "fresh", "execution_mode": "process", "delivery_bot": "claude", "silent": false
        });
        let outcome = host.start(channel, "routine", Some(metadata.clone()), reservation).await;
        assert!(outcome.is_ok(), "protected headless start was refused: {outcome:?}");
        assert_eq!(outcome.unwrap().turn_id, turn_id);
        let preserved = host.disposition("classified_normal").await;
        host.settled(channel).await;
        assert_eq!(host.starts(), 2, "one exact retry, same headless path");
        let responses: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE source='headless_turn' AND content LIKE '%fixture answer%' AND status='sent'")
            .fetch_one(&host.pool).await.unwrap();
        assert_eq!(responses, 1, "quiet stale yields one actually delivered response");
        let receipts: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT replay_request_key, user_text, replay_retry_of_nonce FROM intake_outbox WHERE replay_disposition IS NOT NULL")
            .fetch_all(&host.pool).await.unwrap();
        assert_eq!(receipts.len(), 1, "retry cannot issue a new synthetic identity");
        assert!(receipts[0].0.contains(&turn_id));
        assert_eq!(receipts[0].1, "caller rendered original");
        assert!(receipts[0].2.is_some(), "second native start needs the exact permit");
        assert_eq!(preserved["projection"]["binding"]["metadata"], metadata);
        assert_eq!(preserved["projection"]["binding"]["source"], "routine");
        let prompt = std::fs::read_to_string(host.calls.with_extension("prompt")).unwrap();
        assert!(prompt.contains("caller rendered original"));
        assert_eq!(crate::services::discord::replay_policy::activation::reads(&format!("headless_retry_wait:{channel}")),1,"the actual gateway must use the owner wait");
        {
        let deadline=tokio::time::Instant::now()+Duration::from_secs(5);
        while crate::services::discord::inflight::load_inflight_state(&ProviderKind::Claude,channel.get()).is_some() {
            crate::server::outbox_worker::drain_message_outbox_once(&Arc::new(host.pool.clone()),&host.registry,"p5-wait-fixture-drain").await;
            assert!(tokio::time::Instant::now()<deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (receipt,message):(i64,String)=sqlx::query_as("SELECT id,user_msg_id FROM intake_outbox WHERE replay_disposition='classified_normal'").fetch_one(&host.pool).await.unwrap();
        let message=message.parse::<u64>().unwrap();
        let mut retiring=InflightTurnState::new(ProviderKind::Claude,channel.get(),None,7,message,7330599,"original".into(),None,None,None,None,0);
        retiring.replay_receipt_id=Some(receipt);
        crate::services::discord::inflight::save_inflight_state_create_new(&retiring).unwrap();
        let waiting=super::replay_start::wait_for_retry_owner(&host.shared,&ProviderKind::Claude,channel,receipt,message);
        tokio::pin!(waiting);
        assert!(tokio::time::timeout(Duration::from_millis(100),&mut waiting).await.is_err(),"an idle mailbox does not retire its own snapshot");
        let path=crate::services::discord::runtime_store::agentdesk_root().unwrap().join(format!("runtime/discord_inflight/claude/{channel}.json"));
        std::fs::rename(&path,host._workspace.path().join("retired-own-snapshot")).unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(2),waiting).await.unwrap());
        retiring.user_msg_id+=1;
        crate::services::discord::inflight::save_inflight_state_create_new(&retiring).unwrap();
        assert!(!tokio::time::timeout(Duration::from_secs(2),super::replay_start::wait_for_retry_owner(&host.shared,&ProviderKind::Claude,channel,receipt,message)).await.unwrap(),"a foreign snapshot is refused, never retired by retry");
        assert!(path.exists());
        std::fs::rename(&path,host._workspace.path().join("retained-foreign-snapshot")).unwrap();
        assert_eq!(host.starts(),2,"the wait does not grant another start");
        }
        host.close().await;
    });
}

#[test]
fn p4_headless_activity_stale_withheld_does_not_restart_pg() {
    let name = concat!(
        module_path!(),
        "::p4_headless_activity_stale_withheld_does_not_restart_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        for (id, activity) in [(7_330_406, "text"), (7_330_407, "tool")] {
            let channel = ChannelId::new(id);
            let host = Host::new(&[channel]).await;
            host.stale_cli(Some(activity));
            let _active = test_activation::activate(channel.get());
            let reservation = health::reserve_headless_agent_turn(channel);
            let outcome = host.start(channel, "api", Some(Host::direct_metadata(&reservation)), reservation.clone()).await;
            assert!(outcome.is_ok(), "protected headless start was refused: {outcome:?}");
            host.disposition("withheld").await;
            host.settled(channel).await;
            assert_eq!(host.starts(), 1, "{activity}: effectful stale cannot rerun");
            let repeated = host.start(channel, "api", Some(Host::direct_metadata(&reservation)), reservation).await;
            assert!(!repeated.is_ok_and(|result| result.status == HeadlessTurnStartStatus::Started), "held request cannot start on re-entry");
            assert_eq!(host.starts(), 1);
            let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE source = 'lifecycle_notifier' AND reason_code = 'stale_replay_withheld'")
                .fetch_one(&host.pool).await.unwrap();
            assert_eq!(notices, 1, "durable event, not the synthetic headless gateway");
            let row: (serde_json::Value, String) = sqlx::query_as("SELECT replay_preserved, replay_hold_reason FROM intake_outbox WHERE replay_disposition='withheld'")
                .fetch_one(&host.pool).await.unwrap();
            assert!(row.0["stale_replay_notice"]["hold_nonce"].is_string());
            assert_eq!(row.0["recovery_snapshot"]["user_text"], "caller rendered original");
            assert!(row.1.contains("activity"), "{activity}: actual reader activity, not a broken fixture");
            if activity == "text" {
                assert!(row.0["recovery_snapshot"]["full_response"].as_str().unwrap().contains("partial headless answer"));
            }
            host.settled(channel).await;
            let sent: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE reason_code='stale_replay_withheld' AND status='sent'")
                .fetch_one(&host.pool).await.unwrap();
            assert_eq!(sent, 1, "production outbox drain delivered the durable event");
            host.close().await;
        }
    });
}

#[test]
fn p4_headless_distinct_reservations_same_body_do_not_collapse_pg() {
    let name = concat!(
        module_path!(),
        "::p4_headless_distinct_reservations_same_body_do_not_collapse_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_330_408);
        let host = Host::new(&[channel]).await;
        let _active = test_activation::activate(channel.get());
        let mut ids = Vec::new();
        for index in 0..2 {
            let reservation = health::reserve_headless_agent_turn(channel);
            ids.push(reservation.turn_id().to_owned());
            let outcome = host.start(channel, "api", Some(Host::direct_metadata(&reservation)), reservation).await;
            assert!(outcome.is_ok(), "protected headless start was refused: {outcome:?}");
            assert_eq!(outcome.unwrap().status, HeadlessTurnStartStatus::Started);
            host.native_started(index + 1).await;
            host.settled(channel).await;
        }
        assert_ne!(ids[0], ids[1]);
        let count: i64 = sqlx::query_scalar("SELECT count(DISTINCT replay_request_key) FROM intake_outbox WHERE replay_disposition IS NOT NULL")
            .fetch_one(&host.pool).await.unwrap();
        assert_eq!(count, 2, "same body and source do not identify the same request");
        assert_eq!(host.starts(), 2);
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
        use crate::services::discord::router::intake_dispatch::replay_admission as admission;
        let channel = ChannelId::new(7_330_412);
        let host = Host::new(&[channel]).await;
        host.stale_cli(None);
        let release = host._workspace.path().join("stale-go");
        let cli = host._workspace.path().join("claude");
        let script = std::fs::read_to_string(&cli).unwrap().replace("if [ $(wc -l", &format!("while [ ! -f '{}' ]; do sleep 0.01; done\nif [ $(wc -l", release.display()));
        std::fs::write(cli, script).unwrap();
        let _active = test_activation::activate(channel.get());
        let reservation = health::reserve_headless_agent_turn(channel);
        host.start(channel, "api", Some(Host::direct_metadata(&reservation)), reservation).await.unwrap();
        host.native_started(1).await;
        host.shared.core.lock().await.sessions.get_mut(&channel).unwrap()
            .memento_context_loaded = true;
        admission::test_activation::lose_next_ack(channel.get());
        std::fs::write(release, "1").unwrap();
        let deadline = tokio::time::Instant::now()+Duration::from_secs(15);
        loop {
            let acknowledged_unknown: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE replay_retry_of_nonce IS NOT NULL AND replay_disposition IN ('started_unclassified','withheld'))")
                .fetch_one(&host.pool).await.unwrap();
            if acknowledged_unknown { break; }
            assert!(tokio::time::Instant::now()<deadline, "exact begin never reached the lost-ACK boundary");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        host.disposition("withheld").await;
        host.settled(channel).await;
        assert_eq!(host.starts(), 1, "a committed-but-unacknowledged begin cannot execute");
        assert!(host.shared.core.lock().await.sessions[&channel].memento_context_loaded, "local context reset runs only after ACK");
        host.close().await;
    });
}

#[test]
fn p5_env_on_exact_retry_replies_to_original_source_pg() {
    let name = concat!(
        module_path!(),
        "::p5_env_on_exact_retry_replies_to_original_source_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_330_501);
        let mut host = Host::new(&[channel]).await;
        host.stale_cli(None);
        host.vars.push(crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_STALE_REPLAY_V1", std::path::Path::new("1")));
        host.vars.push(crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_STALE_REPLAY_CHANNELS", std::path::Path::new(&channel.to_string())));
        assert!(crate::services::discord::replay_policy::activation::production_requested(&channel.to_string()));
        let reservation = health::reserve_headless_agent_turn(channel);
        let turn_id = reservation.turn_id().to_owned();
        let metadata = serde_json::json!({
            "routine_id": "same-routine", "routine_run_id": "same-durable-run", "turn_id": turn_id,
            "execution_strategy": "fresh", "execution_mode": "process", "delivery_bot": "claude", "silent": false
        });
        let outcome = host.start(channel, "routine", Some(metadata.clone()), reservation).await;
        assert!(outcome.is_ok(), "protected headless start was refused: {outcome:?}");
        assert_eq!(outcome.unwrap().turn_id, turn_id);
        host.native_started(1).await;
        let registered: i64 = sqlx::query_scalar("SELECT count(*) FROM intake_outbox WHERE replay_disposition IS NOT NULL").fetch_one(&host.pool).await.unwrap();
        assert_eq!(registered, 1, "real env supplier must register before the first effect");
        let preserved = host.disposition("classified_normal").await;
        host.settled(channel).await;
        assert_eq!(host.starts(), 2, "one exact retry, same headless path");
        let responses: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE source='headless_turn' AND content LIKE '%fixture answer%' AND status='sent' AND target=$1")
            .bind(format!("channel:{channel}")).fetch_one(&host.pool).await.unwrap();
        assert_eq!(responses, 1, "quiet stale yields one actually delivered response");
        let receipts: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT replay_request_key, user_text, replay_retry_of_nonce FROM intake_outbox WHERE replay_disposition IS NOT NULL")
            .fetch_all(&host.pool).await.unwrap();
        assert_eq!(receipts.len(), 1, "retry cannot issue a new synthetic identity");
        assert!(receipts[0].0.contains(&turn_id));
        assert_eq!(receipts[0].1, "caller rendered original");
        assert!(receipts[0].2.is_some(), "second native start needs the exact permit");
        assert_eq!(preserved["projection"]["binding"]["metadata"], metadata);
        assert_eq!(preserved["projection"]["binding"]["source"], "routine");
        let prompt = std::fs::read_to_string(host.calls.with_extension("prompt")).unwrap();
        assert!(prompt.contains("caller rendered original"));
        host.close().await;
    });
}

/// The real headless start of a scheduled snapshot turn marks its durable row with the
/// launch turn id as isolated, the mark every completer settles that delivery by. It leaves
/// the channel alone: no durable clear boundary and the channel's provider session kept.
#[test]
fn a_scheduled_snapshot_headless_start_marks_its_row_isolated_pg() {
    use crate::services::scheduled_messages::turn_completion::tests::launch_agent_delivery;
    let name = concat!(
        module_path!(),
        "::a_scheduled_snapshot_headless_start_marks_its_row_isolated_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_420_501);
        let host = Host::new(&[channel]).await;
        host.shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .session_id = Some("kept-channel-session".into());
        let reservation = health::reserve_headless_agent_turn(channel);
        let turn_id = reservation.turn_id().to_owned();
        let launched =
            launch_agent_delivery(&host.pool, "i7420-headless", &turn_id, true, "fail").await;
        // Same metadata and snapshot label the scheduler passes on a snapshot launch.
        let label = format!("scheduled:{}", launched.message_id);
        let metadata = serde_json::json!({
            "agent_id": "i7420-headless", "scheduled_message_id": launched.message_id,
            "turn_id": turn_id, "parent_channel_id": channel.get().to_string(),
            "scheduled_snapshot_session_label": label,
        });
        let outcome = health::start_reserved_headless_agent_turn_with_owner_channel(
            &host.registry,
            channel,
            channel,
            ProviderKind::Claude,
            "scheduled prompt".into(),
            Some("scheduled_message".into()),
            Some(metadata),
            Some(format!("headless-fixture-{channel}")),
            Some(label),
            reservation,
        )
        .await
        .expect("scheduled headless start");
        assert_eq!(outcome.turn_id, turn_id);
        let row = crate::services::discord::inflight::load_inflight_state(
            &ProviderKind::Claude,
            channel.get(),
        )
        .expect("the started row");
        assert_eq!(
            row.scheduled,
            crate::services::discord::scheduled_turn::ScheduledTurnMark::Scheduled {
                turn_id,
                isolated: true,
                outcome: None,
            }
        );
        let boundaries: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM channel_session_clear_boundaries WHERE channel_id = $1",
        )
        .bind(channel.get().to_string())
        .fetch_one(&host.pool)
        .await
        .unwrap();
        assert_eq!(boundaries, 0, "a snapshot start records no channel clear");
        let channel_session = host.shared.core.lock().await.sessions[&channel]
            .session_id
            .clone();
        assert_eq!(
            channel_session.as_deref(),
            Some("kept-channel-session"),
            "a snapshot start cold-starts locally, not by clearing the channel session"
        );
        host.close().await;
    });
}

/// A fresh headless start whose durable context boundary does not land fails before it clears
/// the provider session or starts anything native, so the channel keeps its session.
#[test]
fn fresh_headless_start_keeps_the_session_when_its_boundary_does_not_land_pg() {
    let name = concat!(
        module_path!(),
        "::fresh_headless_start_keeps_the_session_when_its_boundary_does_not_land_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_330_491);
        let host = Host::new(&[channel]).await;
        let provider_session = || async {
            let core = host.shared.core.lock().await;
            core.sessions[&channel].session_id.clone()
        };
        let boundaries = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM channel_session_clear_boundaries WHERE channel_id = $1",
            )
            .bind(channel.get().to_string())
            .fetch_one(&host.pool)
            .await
            .unwrap()
        };
        host.shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .session_id = Some("kept-provider-session".into());
        for statement in [
            "CREATE FUNCTION reject_fresh_boundary() RETURNS trigger AS $$
             BEGIN RAISE EXCEPTION 'injected fresh boundary failure'; END; $$ LANGUAGE plpgsql",
            "CREATE TRIGGER reject_fresh_boundary BEFORE INSERT OR UPDATE
             ON channel_session_clear_boundaries
             FOR EACH ROW EXECUTE FUNCTION reject_fresh_boundary()",
        ] {
            sqlx::query(statement).execute(&host.pool).await.unwrap();
        }
        let reservation = health::reserve_headless_agent_turn(channel);
        let metadata = Host::direct_metadata(&reservation);
        match host
            .start(channel, "api", Some(metadata), reservation)
            .await
        {
            Err(HeadlessTurnStartError::Internal(message)) => assert!(
                message.contains("fresh-session context boundary"),
                "{message}"
            ),
            other => panic!("a fresh start without its boundary must fail: {other:?}"),
        }
        assert_eq!(host.starts(), 0, "no native start without the boundary");
        assert_eq!(
            provider_session().await.as_deref(),
            Some("kept-provider-session"),
            "the provider session is not cleared before its boundary lands"
        );
        assert_eq!(boundaries().await, 0);

        // Positive control: once the store takes the boundary, the same start clears and runs.
        sqlx::query("DROP TRIGGER reject_fresh_boundary ON channel_session_clear_boundaries")
            .execute(&host.pool)
            .await
            .unwrap();
        let reservation = health::reserve_headless_agent_turn(channel);
        let metadata = Host::direct_metadata(&reservation);
        let started = host
            .start(channel, "api", Some(metadata), reservation)
            .await;
        assert!(started.is_ok(), "{started:?}");
        assert_eq!(boundaries().await, 1);
        assert_ne!(
            provider_session().await.as_deref(),
            Some("kept-provider-session"),
            "the landed boundary let the fresh start clear the old session"
        );
        host.native_started(1).await;
        host.settled(channel).await;
        host.close().await;
    });
}

#[path = "replay_start_origin_tests.rs"]
mod origin_tests;

mod routine_policy_tests;

mod routine_provider_model_tests;
