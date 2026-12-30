use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::chat::admin_host_guard::tests::{api_child, intake_replay_rt};
use crate::services::chat::status;
use crate::services::chat::terminal::relay_e2e::discord_mock;
use std::os::unix::fs::PermissionsExt;

fn child(name: &str) -> bool {
    api_child(
        name.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
            .unwrap_or(name),
    )
}

pub(crate) struct Host {
    pub(crate) shared: Arc<SharedData>,
    pub(crate) registry: Arc<status::HealthRegistry>,
    pub(crate) pool: sqlx::PgPool,
    pub(crate) mock: discord_mock::DiscordMockState,
    servers: Vec<tokio::task::JoinHandle<()>>,
    calls: std::path::PathBuf,
    channels: Vec<ChannelId>,
    _workspace: tempfile::TempDir,
    _rest: Option<crate::services::chat::outbound::test_rest::Guard>,
    vars: Vec<crate::config::TestEnvVarGuard>,
    db: TestPostgresDb,
    _legacy: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    root: crate::config::TestRuntimeRootGuard,
}

impl Host {
    fn channel_name(_provider: &ProviderKind, channel: ChannelId) -> String {
        format!("headless-fixture-{channel}")
    }

    pub(crate) async fn with_provider(channels: &[ChannelId], provider: ProviderKind) -> Self {
        Self::with_transport(channels, provider, true).await
    }

    pub(crate) async fn with_transport(
        channels: &[ChannelId],
        provider: ProviderKind,
        gateway: bool,
    ) -> Self {
        use crate::app_state::AppState;
        use crate::services::dispatched_sessions::hook_session_with_query;

        let root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_test_writer()
            .try_init();
        let legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let workspace = tempfile::tempdir().unwrap();
        let config_path = workspace.path().join("fixture.yaml");
        let agents=channels.iter().map(|id|serde_json::json!({"id":format!("fixture-{id}"), "name": Self::channel_name(&provider,*id), "provider":provider.as_str(), "channel":id.get().to_string()})).collect::<Vec<_>>();
        std::fs::write(
            &config_path,
            serde_json::json!({"server":{},"data":{"dir":"data"},"agents":agents}).to_string(),
        )
        .unwrap();
        let cli = workspace.path().join("claude");
        let calls = workspace.path().join("calls");
        std::fs::write(&cli, format!(
            "#!/bin/sh\nprintf 'start\\n' >> '{}'\ncat > '{}.prompt'\nprintf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"fixture answer\",\"session_id\":\"73300000-0000-4000-8000-000000000004\"}}'\n",
            calls.display(), calls.display()
        )).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let vars = vec![
            set("AGENTDESK_CONFIG", &config_path),
            set("AGENTDESK_CLAUDE_PATH", &cli),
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
        let broadcast_tx = adk_runtime::eventbus::new_broadcast();
        let app_state = AppState::<status::HealthRegistry> {
            pg_pool: Some(pool.clone()),
            config: Arc::new(config),
            batch_buffer: adk_runtime::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: None,
        };
        let router = axum::Router::new();
        let router = if matches!(provider, ProviderKind::Antigravity | ProviderKind::Claude) {
            router.route(
                "/api/dispatched-sessions/claude-session-id",
                axum::routing::get(
                    crate::services::dispatched_sessions::get_claude_session_id::<
                        status::HealthRegistry,
                    >,
                ),
            )
        } else {
            router
        };
        let app = router
            .route(
                "/api/dispatched-sessions/webhook",
                axum::routing::post(hook_session_with_query::<status::HealthRegistry>),
            )
            .fallback(|| async { axum::Json(serde_json::json!({"ok": true})) })
            .with_state(app_state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        crate::services::chat::local_api::init(port, None);
        let mock = discord_mock::DiscordMockState::new();
        for &channel in channels {
            mock.allow_guild_channel(channel.get(), &Self::channel_name(&provider, channel));
        }
        let (proxy, mock_gateway, discord) = discord_mock::start(mock.clone()).await;
        let ctx = discord_mock::serenity_context(proxy, mock_gateway).await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        crate::services::chat::outbound::bot_http::clients(&registry)
            .register_http(provider.as_str().into(), ctx.http.clone())
            .await;
        crate::services::chat::outbound::bot_http::clients(&registry)
            .set_utility_bot_http_for_tests(
                crate::domain::bot_role::UtilityBotRole::Notify,
                ctx.http.clone(),
            )
            .await;
        let mut shared =
            crate::services::chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        {
            let inner = Arc::get_mut(&mut shared).unwrap();
            inner.provider = provider.clone();
            inner.settings.get_mut().provider = provider.clone();
            inner.api_port = port;
            inner.health_registry = std::sync::Arc::downgrade(&registry);
        }
        let rest = if gateway {
            shared
                .http
                .gateway
                .set(crate::services::chat::outbound::bot_http::connection(ctx))
                .unwrap();
            None
        } else {
            Some(crate::services::chat::outbound::test_rest::install(
                ctx.http.clone(),
            ))
        };
        shared
            .http
            .cached_bot_token
            .set("test-token".into())
            .unwrap();
        for &channel in channels {
            let name = Self::channel_name(&provider, channel);
            crate::services::chat::host_defer_gate::tests::map_channel(&shared, channel, &name)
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
            servers: vec![server, discord],
            calls,
            channels: channels.to_vec(),
            _workspace: workspace,
            _rest: rest,
            vars,
            db,
            _legacy: legacy,
            root,
        }
    }

    pub(crate) async fn with_thread(
        parent: ChannelId,
        thread: ChannelId,
        provider: ProviderKind,
    ) -> Self {
        let mut host = Self::with_provider(&[parent], provider.clone()).await;
        let name = provider.as_str();
        let binding = serde_json::json!({
            "server": {}, "data": {"dir":"data"},
            "agents": [{"id":"thread-start-agent","name":"Thread fixture","provider":name,
                "channel":{"id":parent.to_string(),"name":Self::channel_name(&provider,parent),
                    "workspace":host._workspace.path(),"thread_inherit":true}}]
        });
        std::fs::write(
            host._workspace.path().join("fixture.yaml"),
            binding.to_string(),
        )
        .unwrap();
        assert!(settings::resolve_workspace(parent, None).is_some());
        host.mock.add_thread(thread.get(), parent.get());
        host.channels.push(thread);
        host.shared.settings.write().await.allowed_channel_ids = vec![parent.get()];
        host.shared
            .bot_connected
            .store(true, std::sync::atomic::Ordering::SeqCst);
        host
    }

    pub(crate) fn hold_owner_wakes(&self) {
        use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
        for &channel in &self.channels {
            set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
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
        let host = Host::with_provider(&[channel], provider.clone()).await;
        let boot = crate::services::chat::catch_up::classification_order_tests::agy_boot(
            channel.get(),
            "mini",
        );
        let result = Box::pin(start_reserved_headless_turn_admitted(
            &host.shared.gateway_io().unwrap(),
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
            crate::services::chat::input::reserve_headless_turn().http_start(),
            &mut None,
            false,
        )).await;
        let mailbox = crate::services::chat::mailbox_snapshot(&host.shared,channel).await;
        assert_eq!((matches!(&result, Err(HeadlessTurnStartError::Internal(reason)) if reason.contains("book")), mailbox.v2_queue.map_or(0, |(count, _)| count)),(true,0),"{result:?}");
        assert_eq!(host.starts(),0);
        drop(boot);
        host.close().await;
    });
}

#[test]
fn agy_compact_without_a_conversation_keeps_waiting_files_and_the_clear_mark_pg() {
    if !child(concat!(
        module_path!(),
        "::agy_compact_without_a_conversation_keeps_waiting_files_and_the_clear_mark_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        use crate::services::{chat::agy_delivery::record_custody_scan, tui_o::ownership};
        let channel = ChannelId::new(1_090_702);
        let provider = ProviderKind::Antigravity;
        let host = Host::with_provider(&[channel], provider.clone()).await;
        let boot = crate::services::chat::catch_up::classification_order_tests::agy_boot(
            channel.get(),
            "book",
        );
        let hosts =
            crate::config::session_hosts::force_for_test(Some("book"), &[(channel.get(), "book")]);
        ownership::gate(provider.as_str()).acquired();
        record_custody_scan(host.root.path(), [channel.get()]);
        host.shared
            .restart
            .reconcile_done
            .store(true, std::sync::atomic::Ordering::Release);
        let waiting = vec!["waiting-file".into()];
        {
            let mut core = host.shared.core.lock().await;
            let session = core.sessions.get_mut(&channel).unwrap();
            session.pending_uploads = waiting.clone();
            session.cleared = true;
        }
        let compact = HeadlessTurnReservation::agy_compact(&host.shared, channel)
            .await
            .unwrap();
        let result = start_reserved_headless_turn_with_owner(
            &host.shared.gateway_io().unwrap(),
            channel,
            "/compact",
            "caller",
            UserId::new(7),
            &host.shared,
            "test-token",
            None,
            None,
            None,
            None,
            compact,
        )
        .await;
        {
            let core = host.shared.core.lock().await;
            let session = &core.sessions[&channel];
            assert_eq!(
                (&session.pending_uploads, session.cleared),
                (&waiting, true),
                "{result:?}"
            );
        }
        assert!(
            matches!(&result, Err(HeadlessTurnStartError::InvalidTarget(reason))
                if reason.contains("no conversation")),
            "{result:?}"
        );
        let mailbox = crate::services::chat::mailbox_snapshot(&host.shared, channel).await;
        assert!(mailbox.cancel_token.is_none());
        drop((hosts, boot));
        host.close().await;
    });
}

#[test]
fn agy_start_failure_before_launch_frees_the_channel_pg() {
    if !child(concat!(
        module_path!(),
        "::agy_start_failure_before_launch_frees_the_channel_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        use crate::services::cluster::attachment_transfer::uploads::{
            AttachmentMessageIdentity, BundleRef, Upload,
        };
        use crate::services::{chat::agy_delivery::record_custody_scan, tui_o::ownership};
        let channel = ChannelId::new(9_307_501);
        let provider = ProviderKind::Antigravity;
        let host = Host::with_provider(&[channel], provider.clone()).await;
        let boot = crate::services::chat::catch_up::classification_order_tests::agy_boot(
            channel.get(),
            "book",
        );
        let hosts =
            crate::config::session_hosts::force_for_test(Some("book"), &[(channel.get(), "book")]);
        ownership::gate(provider.as_str()).acquired();
        record_custody_scan(host.root.path(), [channel.get()]);
        host.shared
            .restart
            .reconcile_done
            .store(true, std::sync::atomic::Ordering::Release);
        let missing = Upload::Bundle(BundleRef {
            bundle_id: uuid::Uuid::new_v4(),
            identity: AttachmentMessageIdentity {
                provider: provider.as_str().into(),
                channel_id: channel.to_string(),
                user_msg_id: "9307502".into(),
            },
            source_count: 1,
        });
        let workspace = Some(host._workspace.path().display().to_string());
        host.hold_owner_wakes();
        let mailbox = host.shared.mailbox(channel);
        let queue = host.shared.queue_persistence_context(&provider);
        mailbox.v2_ensure_channel(&queue, channel).await.unwrap();
        {
            let mut core = host.shared.core.lock().await;
            core.sessions.get_mut(&channel).unwrap().cleared = true;
        }
        for (message, stage, path, uploads) in [
            (9_307_511, "workspace", None, Vec::new()),
            (9_307_512, "uploads", workspace.clone(), vec![missing]),
            (9_307_513, "agy setup", workspace, Vec::new()),
        ] {
            {
                let mut core = host.shared.core.lock().await;
                let session = core.sessions.get_mut(&channel).unwrap();
                session.current_path = path;
                session.pending_uploads.extend(uploads);
            }
            let input: crate::services::turn_orchestrator::PendingQueueItem =
                serde_json::from_value(serde_json::json!({
                    "author_id": 7, "message_id": message, "channel_id": channel.get(),
                    "queued_generation": 1, "text": "headless"
                }))
                .unwrap();
            let ticket = format!("replay-{message}");
            mailbox.v2_admit_ticket(input, ticket).await.unwrap();
            let (owner, _settled) = OwnerTurn::claimed_for_test(&host.shared, channel).await;
            let context = serde_json::json!({
                "source": "api", "request_owner": 7, "request_owner_name": "caller"
            });
            let io = host.shared.gateway_io().unwrap();
            let at = (&io, &host.shared, "test-token");
            let result =
                start_owner_headless(at, channel, ("headless", &context), &mut Some(owner)).await;
            assert_eq!(
                matches!(&result, Err(HeadlessTurnStartError::SetupFailed(reason))
                    if reason.contains("첨부") && reason.contains("다시 보내")),
                stage == "uploads",
                "{stage}: {result:?}"
            );
            assert!(
                matches!(
                    &result,
                    Err(HeadlessTurnStartError::Internal(_)
                        | HeadlessTurnStartError::SetupFailed(_)
                        | HeadlessTurnStartError::Conflict(_))
                ),
                "{stage}: {result:?}"
            );
            {
                let core = host.shared.core.lock().await;
                let session = &core.sessions[&channel];
                assert!(session.pending_uploads.is_empty(), "{stage}: {result:?}");
                assert!(session.cleared, "{stage}");
            }
            let after = crate::services::chat::mailbox_snapshot(&host.shared, channel).await;
            assert!(after.cancel_token.is_none(), "{stage}: {result:?}");
            let active = &host.shared.restart.global_active;
            assert_eq!(
                active.load(std::sync::atomic::Ordering::Acquire),
                0,
                "{stage}: {result:?}"
            );
            let cleared = mailbox.clear_or_refused(queue.clone()).await.unwrap();
            assert_eq!(
                cleared.discarded_message_ids,
                [MessageId::new(message)],
                "{stage}: the input waits for its next start"
            );
        }
        drop((hosts, boot));
        host.close().await;
    });
}

#[tokio::test]
async fn i10742_turn_start_names_a_cached_channel_or_thread_while_discord_blocks() {
    use crate::services::chat::test_fixtures::{self, discord_http::MockDiscord};
    let blocked = |_: &axum::http::Method, path: &str| {
        if path.ends_with("/1074204") {
            return Some((
                200,
                serde_json::json!({"id":"1074204","type":1,
                "recipients":[{"id":"42010","username":"queue-test","discriminator":"0","avatar":null}]}),
            ));
        }
        Some((429, serde_json::json!({})))
    };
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
    let shared = crate::services::chat::make_shared_data_for_tests();
    test_fixtures::ready_gateway_for_test(&shared, ctx);
    let start = |channel| {
        super::owner_start_pane(&shared, ChannelId::new(channel), &serde_json::Value::Null)
    };
    for cached in [1074201, 1074202] {
        assert!(start(cached).await.is_ok(), "{cached}");
    }
    assert!(start(1074204).await.unwrap().is_none());
    assert!(start(1074203).await.is_err());
    server.abort();
}

#[test]
fn opening_same_title_threads_registers_distinct_sessions_pg() {
    if !child(concat!(
        module_path!(),
        "::opening_same_title_threads_registers_distinct_sessions_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        use crate::db::dispatched_sessions::load_provider_session_ids_pg;
        use crate::domain::host_observation::HostKind;
        use crate::services::chat::{
            agy_delivery::record_custody_scan, local_api, session_locator,
        };
        use crate::services::session_host::thread_host::{Mode, begin_move};
        use crate::services::tui_o::{cutover::test_override, ownership};

        let [parent, first, second, legacy] = [883400, 883401, 883402, 883403].map(ChannelId::new);
        let provider = ProviderKind::Claude;
        let mut host = Host::with_thread(parent, first, provider.clone()).await;
        for channel in [second, legacy] {
            host.mock.add_thread(channel.get(), parent.get());
            host.channels.push(channel);
        }
        let kind = crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        let _boot = test_override::force_channels(&[(parent.get(), kind)]);
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(parent.get(), "test-node")],
        );
        let shared = &host.shared;
        let hash = &shared.token_hash;
        let title = provider.build_tmux_session_name("busy-thread");
        let previous = build_namespaced_session_key(hash, &provider, &title);
        let saved = uuid::Uuid::new_v4().to_string();
        local_api::hook_session(
            serde_json::from_value(serde_json::json!({
                "session_key":previous, "provider":"claude", "channel_id":legacy.to_string(),
                "identity_kind":"discord_channel", "discord_token_hash":hash,
                "status":"idle", "claude_session_id":saved
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        ownership::gate(provider.as_str()).acquired();
        record_custody_scan(host.root.path(), []);
        shared
            .restart
            .reconcile_done
            .store(true, std::sync::atomic::Ordering::Release);
        let open = async |channel: ChannelId| {
            begin_move(channel.get(), HostKind::HerdrCore, None, Some(Mode::Stream));
            let result = start_reserved_headless_turn_with_owner(
                &shared.gateway_io().unwrap(),
                channel,
                "",
                "caller",
                UserId::new(7),
                shared,
                "test-token",
                None,
                None,
                None,
                None,
                HeadlessTurnReservation::opening(),
            )
            .await;
            let row = session_locator::current_row(&host.pool, hash, &provider, channel.get())
                .await
                .unwrap();
            let (_, key) =
                row.unwrap_or_else(|| panic!("thread {channel} not registered: {result:?}"));
            let ids = load_provider_session_ids_pg(&host.pool, &key, Some("claude"))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                ids.cwd.as_deref().map(std::path::Path::new),
                Some(host._workspace.path().canonicalize().unwrap().as_path()),
                "{result:?}"
            );
            ids
        };
        let a = open(first).await;
        let b = open(second).await;
        assert_ne!(a.resolved_session_key, b.resolved_session_key);
        assert_eq!(open(legacy).await.claude_session_id, Some(saved));
        host.close().await;
    });
}

#[test]
fn moved_terminal_resumes_one_session_and_fences_the_previous_turn_pg() {
    if !child(concat!(
        module_path!(),
        "::moved_terminal_resumes_one_session_and_fences_the_previous_turn_pg"
    )) {
        return;
    }
    intake_replay_rt().block_on(async {
        use crate::db::dispatched_sessions::load_provider_session_ids_pg;
        use crate::services::chat::{adk_session, local_api};
        let channel = ChannelId::new(9_307_005);
        let provider = ProviderKind::Claude;
        let host = Host::with_provider(&[channel], provider.clone()).await;
        let shared = &host.shared;
        let hash = &shared.token_hash;
        let name = Host::channel_name(&provider, channel);
        let logical = provider.build_tmux_session_name(&name);
        let old = format!("claude/{hash}/previous:{logical}");
        let new = build_namespaced_session_key(hash, &provider, &logical);
        let saved = uuid::Uuid::new_v4().to_string();
        let hook = |key: &str, status: &str| {
            serde_json::from_value::<crate::services::dispatched_sessions::HookSessionBody>(
                serde_json::json!({
                    "session_key": key, "provider": "claude", "channel_id": channel.to_string(),
                    "identity_kind": "discord_channel", "discord_token_hash": hash,
                    "status": status, "claude_session_id": saved
                }),
            )
            .unwrap()
        };
        let mut incomplete = hook(&old, "turn_active");
        incomplete.identity_kind = None;
        incomplete.discord_token_hash = None;
        assert!(local_api::hook_session(incomplete).await.is_err());
        adk_session::record_turn_start_origin(
            shared,
            Some(&old),
            &provider,
            channel,
            Some("previous"),
        )
        .await;
        let selector = async |key: &str| {
            load_provider_session_ids_pg(&host.pool, key, Some("claude"))
                .await
                .unwrap()
                .unwrap()
        };
        let before = selector(&old).await;
        assert_eq!(before.discord_token_hash.as_ref(), Some(hash));
        local_api::hook_session(hook(&old, "disconnected"))
            .await
            .unwrap();
        let http = crate::services::chat::outbound::bot_http::context(&shared.http)
            .unwrap()
            .http
            .clone();
        let mut session = Selection::settle(
            (
                &crate::services::chat::outbound::channel::turn_io(&http),
                shared,
                &provider,
            ),
            (channel, None),
            Default::default(),
            (None, false, host._workspace.path().display().to_string()),
            "restart",
            None,
        )
        .await;
        let guard = shared
            .session_transition_locks
            .acquire(channel)
            .await
            .unwrap();
        session
            .resume((shared, &provider, channel), &guard, None)
            .await
            .unwrap();
        drop(guard);
        assert_eq!(session.key.as_deref(), Some(new.as_str()));
        assert_eq!(session.session_id.as_deref(), Some(saved.as_str()));
        adk_session::TurnStatus {
            token_hash: &shared.token_hash,
            channel_id: channel,
            session_key: session.key.as_deref(),
            name: Some(&name),
            model: None,
            provider: &provider,
            session_info: Some("resume"),
            tokens: None,
            cwd: Some(&session.path),
            status: "working",
            thread_channel_id: None,
            agent_id: None,
            marker: adk_session::TurnMarker::Status,
        }
        .post()
        .await;
        adk_session::record_turn_start_origin(
            shared,
            session.key.as_deref(),
            &provider,
            channel,
            Some("current"),
        )
        .await;
        let resumed = selector(&new).await;
        assert_eq!(resumed.id, before.id);
        assert_eq!(resumed.claude_session_id.as_deref(), Some(saved.as_str()));
        assert!(
            local_api::hook_session_terminal(hook(&old, "idle"), "previous")
                .await
                .is_err()
        );
        let unknown = format!("claude/{hash}/unregistered:{logical}");
        assert!(
            local_api::hook_session_terminal(hook(&unknown, "idle"), "current")
                .await
                .is_err()
        );
        let rows = async || {
            let sql =
                "SELECT session_key, status, active_turn_nonce FROM sessions WHERE channel_id = $1";
            sqlx::query_as::<_, (String, String, String)>(sql)
                .bind(channel.to_string())
                .fetch_all(&host.pool)
                .await
                .unwrap()
        };
        assert_eq!(
            rows().await,
            [(new.clone(), "turn_active".into(), "current".into())]
        );
        use crate::services::chat::finish::terminal_handler::native_supply::native_completion;
        let mut turn = ExecutionContext::new(provider, channel.get(), 7, 8, "resume".into());
        turn.session_key = session.key;
        turn.turn_nonce = Some("current".into());
        native_completion::post_terminal_idle(shared, &turn, Default::default()).await;
        assert_eq!(
            rows().await,
            [(new.clone(), "idle".into(), "current".into())]
        );
        host.close().await;
    });
}
