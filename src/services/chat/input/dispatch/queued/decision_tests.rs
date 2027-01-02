use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::turn_orchestrator::{InterventionMode, SourceMessageQueuedGeneration};
use poise::serenity_prelude as serenity;

const ACTOR: u64 = 7;

fn entry(message: u64, origin: Option<String>, (actor, text): (u64, &str)) -> Intervention {
    let message = MessageId::new(message);
    let mut source = SourceMessageQueuedGeneration::user_instruction(message, 1);
    source.origin_id = origin;
    Intervention {
        author_id: UserId::new(actor),
        author_is_bot: false,
        message_id: message,
        queued_generation: 1,
        source_message_ids: vec![message],
        source_message_queued_generations: vec![source],
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test]
async fn held_input_wakes_when_its_blocked_route_changes_pg() {
    use crate::services::chat::input::start::provider_dispatch::OwnerTurn;
    use crate::services::chat::pg_wakeup;
    let _root = crate::services::chat::status::test_support::isolated_runtime_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    static WOKEN: tokio::sync::Notify = tokio::sync::Notify::const_new();
    std::sync::Arc::get_mut(&mut shared).unwrap().owner_wake = |_, at| {
        if at.get() == 1_500_000_000_008_997 {
            WOKEN.notify_one();
        }
    };
    let http = std::sync::Arc::new(serenity::Http::new("Bot blocked-route-test"));
    let deps = crate::services::chat::queue::transport::IntakeDeps {
        io: crate::services::chat::outbound::channel::turn_io(&http),
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &shared,
        token: "blocked-route-test",
    };
    let channel = ChannelId::new(1_500_000_000_008_997);
    let input = 1_500_000_000_008_998;
    sqlx::query(
        "INSERT INTO remote_agent_requests (request_id, discord_message_id, origin_guild_id,
            origin_channel_id, reply_bot_identity, service, home_node, mailbox, request_text,
            input_digest, accepted_at, deadline_at)
         VALUES (gen_random_uuid(), $1, '1', $2, '1', 's', 'n', 'm', 'x', 'd', NOW(),
            NOW() + INTERVAL '1 hour')",
    )
    .bind(input.to_string())
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let hub = pg_wakeup::listening_for_tests(&pool).await;
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(
            &shared.queue_persistence_context(&ProviderKind::Claude),
            channel,
        )
        .await
        .unwrap();
    let queued = entry(input, None, (ACTOR, "blocked"));
    let original = crate::services::chat::queue::input_owner::ingress::original(
        &ProviderKind::Claude,
        channel,
        None,
        &queued,
    )
    .unwrap();
    assert!(matches!(
        original.admit(&mailbox).await,
        crate::services::chat::queue::input_owner::admission::Admission::Accepted(_)
    ));
    let (owner, _settled) = OwnerTurn::claimed_for_test(&shared, channel).await;
    let result = start_owner_front(
        &deps,
        (ProviderKind::Claude, channel),
        &queued,
        "owner".into(),
        owner,
    )
    .await;
    assert!(result.unwrap_err().proof().no_key());
    assert!(shared.restart.queue_release_waits.contains_key(&channel));
    assert_eq!(
        mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
            .await
            .unwrap(),
        1
    );
    sqlx::query(
        "INSERT INTO sessions (session_key, channel_id, provider, status)
         VALUES ('blocked-route', $1, 'claude', 'idle')",
    )
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), WOKEN.notified())
        .await
        .expect("a blocked writer's release wakes the queue");
    drop(hub);
    pool.close().await;
    db.drop().await;
}

fn switch_worker_resolve<'a>(
    claimant: &'a crate::services::chat::SharedData,
    channel_id: ChannelId,
) -> crate::services::cluster::intake_worker::ResolveRuntimeFuture<
    'a,
    crate::services::chat::SharedData,
> {
    Box::pin(crate::services::chat::status::resolve_intake_worker_runtime(claimant, channel_id))
}

fn switch_worker_execute<'a>(
    shared: &'a std::sync::Arc<crate::services::chat::SharedData>,
    token: &'a str,
    request: crate::services::cluster::intake_turn::IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> crate::services::cluster::intake_worker::IntakeTurnFuture<'a> {
    Box::pin(async move {
        let http = crate::services::chat::outbound::bot_http::bot(&shared.http).unwrap();
        crate::services::chat::input::start::execute_intake_turn_core(
            crate::services::chat::outbound::channel::turn_io(&http),
            shared,
            token,
            request,
            uploads,
        )
        .await
    })
}

const SWITCH_WORKER_PORT: crate::services::cluster::intake_worker::IntakeTurnPort<
    crate::services::chat::SharedData,
> = crate::services::cluster::intake_worker::IntakeTurnPort {
    execute: switch_worker_execute,
    resolve_runtime: switch_worker_resolve,
};

async fn mock_channel_http(
    channel: u64,
) -> (std::sync::Arc<serenity::Http>, tokio::task::JoinHandle<()>) {
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| async move {
        let id = uri
            .path()
            .rsplit('/')
            .next()
            .and_then(|segment| segment.parse::<u64>().ok())
            .unwrap_or(channel);
        axum::Json(serde_json::json!({
            "id": id.to_string(),
            "type": 0,
            "name": "switch-channel",
            "guild_id": "8000000",
            "position": 0,
            "permission_overwrites": [],
            "nsfw": false
        }))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let http = std::sync::Arc::new(
        serenity::HttpBuilder::new("switch-test-token")
            .proxy(format!("http://127.0.0.1:{port}"))
            .ratelimiter_disabled(true)
            .build(),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (http, task)
}

fn single_channel_switch_config(root: &std::path::Path, channel: u64) -> crate::config::Config {
    let mut config = crate::config::Config::default();
    config.data.dir = root.join("data");
    config.agents = serde_yaml::from_str(&format!(
        "- {{id: switch-agent, name: Switch, provider: claude, channels: {{claude: {{id: '{channel}'}}}}}}"
    ))
    .unwrap();
    config.discord.channel_ai_switch = vec!["switch-agent".into()];
    config
}

async fn outbox_status(pool: &sqlx::PgPool, id: i64) -> String {
    sqlx::query_scalar("SELECT status::TEXT FROM intake_outbox WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn queued_ids(shared: &crate::services::chat::SharedData, channel: ChannelId) -> Vec<u64> {
    queued_items(shared, channel)
        .await
        .into_iter()
        .map(|item| item.message_id.get())
        .collect()
}

async fn register_switch_bot_with_wake(
    pool: sqlx::PgPool,
    registry: &std::sync::Arc<crate::services::chat::status::HealthRegistry>,
    (provider, tag): (ProviderKind, &str),
    channel: ChannelId,
    workspace: &std::path::Path,
    wake: fn(&std::sync::Arc<crate::services::chat::SharedData>, ChannelId),
) -> std::sync::Arc<crate::services::chat::SharedData> {
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool));
    let data = std::sync::Arc::get_mut(&mut shared).unwrap();
    data.provider = provider.clone();
    data.token_hash = tag.into();
    data.health_registry = std::sync::Arc::downgrade(registry);
    data.owner_wake = wake;
    {
        let mut settings = shared.settings.write().await;
        settings.provider = provider.clone();
        settings.owner_user_id = Some(ACTOR);
        settings.allowed_channel_ids = vec![channel.get()];
    }
    shared
        .http
        .cached_bot_token
        .set(format!("token-{tag}"))
        .unwrap();
    shared.core.lock().await.sessions.insert(
        channel,
        crate::services::chat::DiscordSession {
            session_id: Some(format!("sess-{tag}")),
            memento_context_loaded: false,
            selector_generation: 0,
            memento_reflected: false,
            current_path: Some(workspace.display().to_string()),
            history: Vec::new(),
            pending_uploads: Vec::new(),
            cleared: false,
            channel_id: Some(channel.get()),
            channel_name: None,
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: 0,
        },
    );
    registry
        .register(provider.as_str().into(), shared.clone())
        .await;
    shared
}

async fn register_switch_bot(
    pool: sqlx::PgPool,
    registry: &std::sync::Arc<crate::services::chat::status::HealthRegistry>,
    provider: ProviderKind,
    channel: ChannelId,
    tag: &str,
    workspace: &std::path::Path,
) -> std::sync::Arc<crate::services::chat::SharedData> {
    register_switch_bot_with_wake(
        pool,
        registry,
        (provider, tag),
        channel,
        workspace,
        |_, _| {},
    )
    .await
}

fn forwarded_payload(
    (forwarded_by, target): (&str, &str),
    provider: &str,
    channel: u64,
    message: u64,
) -> crate::db::intake_outbox::InsertPendingPayload {
    crate::db::intake_outbox::InsertPendingPayload {
        target_instance_id: target.into(),
        forwarded_by_instance_id: forwarded_by.into(),
        required_labels: serde_json::json!([]),
        execution_requirements: serde_json::json!({}),
        attachment_refs: serde_json::json!([]),
        channel_id: channel.to_string(),
        user_msg_id: message.to_string(),
        replay_source_message_ids: None,
        verified_human: Some(true),
        request_owner_id: ACTOR.to_string(),
        request_owner_name: Some("Tester".into()),
        user_text: format!("msg {message}"),
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: "foreground".into(),
        merge_consecutive: false,
        reply_to_user_message: true,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        agent_id: "switch-agent".into(),
        provider: provider.into(),
    }
}

async fn queued_items(
    shared: &crate::services::chat::SharedData,
    channel: ChannelId,
) -> Vec<Intervention> {
    let Some(mailbox) = shared.mailbox_peek(channel) else {
        return Vec::new();
    };
    let now = (SystemTime::now(), Instant::now());
    mailbox
        .v2_request(move |slot| {
            Ok(slot.as_ref().map_or_else(Vec::new, |owner| {
                owner
                    .snapshot
                    .items
                    .iter()
                    .cloned()
                    .map(|item| pending_queue_item_to_intervention(item, now.0, now.1))
                    .collect()
            }))
        })
        .await
        .unwrap()
}

async fn start_front_once(
    shared: &std::sync::Arc<crate::services::chat::SharedData>,
    http: &std::sync::Arc<serenity::Http>,
    channel: ChannelId,
) -> Result<crate::services::cluster::intake_turn::IntakeExecution, Failure> {
    use crate::services::chat::input::start::provider_dispatch::OwnerTurn;
    let items = queued_items(shared, channel).await;
    assert_eq!(items.len(), 1);
    let (owner, settled) = OwnerTurn::claimed_for_test(shared, channel).await;
    let deps = crate::services::chat::queue::transport::IntakeDeps {
        io: crate::services::chat::outbound::channel::turn_io(http),
        cache: None,
        ctx_for_chained_dispatch: None,
        shared,
        token: "switch-test-token",
    };
    let outcome = start_owner_front(
        &deps,
        (shared.provider.clone(), channel),
        &items[0],
        "Tester".into(),
        owner,
    )
    .await?;
    settled.await.expect("the accepted front must settle")?;
    assert!(queued_ids(shared, channel).await.is_empty());
    Ok(outcome)
}

async fn assert_destination_start(
    shared: &std::sync::Arc<crate::services::chat::SharedData>,
    http: &std::sync::Arc<serenity::Http>,
    channel: ChannelId,
    message: u64,
    starts: &mut tokio::sync::mpsc::UnboundedReceiver<(u64, u64, bool)>,
) {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::chat::status::HostedReadyChannel;
    use crate::services::tui_o::{cutover::test_override, ownership};

    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    assert!(starts.try_recv().is_err());
    let outcome = match shared.provider {
        ProviderKind::Codex => {
            let _host = HostedReadyChannel::codex_on(channel.get(), &local);
            start_front_once(shared, http, channel).await
        }
        ProviderKind::Antigravity => {
            let _enabled = crate::services::agy_acp::relay::steering_tests::enable();
            let _host = crate::config::session_hosts::force_for_test(
                Some(&local),
                &[(channel.get(), &local)],
            );
            let _boot =
                test_override::force_channels(&[(channel.get(), RuntimeHandoffKind::ClaudeTui)]);
            let gate = ownership::gate(shared.provider.as_str());
            gate.acquired();
            crate::services::chat::agy_delivery::boot_recovery::scan_journal_custody(
                &shared.provider,
            )
            .unwrap();
            let result = start_front_once(shared, http, channel).await;
            gate.lost();
            result
        }
        _ => panic!("unexpected destination AI"),
    };
    assert_eq!(
        outcome,
        Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed)
    );
    assert_eq!(starts.try_recv().ok(), Some((channel.get(), message, true)));
    assert!(starts.try_recv().is_err());
}

#[tokio::test]
async fn a_row_taken_after_the_switch_starts_once_on_the_new_ai_pg() {
    use crate::db::agents::{channel_ai, finish_switch};
    use crate::db::intake_outbox::insert_pending;
    use crate::domain::provider::ProviderKind::{Antigravity, Claude, Codex};
    use crate::services::chat::input::dispatch::boot_probe::observe_turn_starts;
    use crate::services::cluster::intake_worker::{TickOutcome, run_intake_worker_tick};
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(lock);
    let _generation =
        crate::services::chat::runtime_store::allocate_and_publish_process_generation_for_tests(
            true,
        );
    let mut starts = observe_turn_starts();
    for (target, channel_id, msg_id) in [
        (Codex, 1_512_551_101_u64, 1_512_551_102_u64),
        (Antigravity, 1_512_551_201_u64, 1_512_551_202_u64),
    ] {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &root.path().join("missing-config"),
        );
        let _routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            "disabled".as_ref(),
        );
        let _instance = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            "node-b".as_ref(),
        );
        let config = single_channel_switch_config(root.path(), channel_id);
        crate::config_live_reload::install(config.clone());
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
            .await
            .unwrap();
        channel_ai(&pool, channel_id, channel_id, &Claude, None)
            .await
            .unwrap();
        let row_id = insert_pending(
            &pool,
            &forwarded_payload(("node-a", "node-b"), "claude", channel_id, msg_id),
            1,
            None,
        )
        .await
        .unwrap();
        channel_ai(&pool, channel_id, channel_id, &Claude, Some(&target))
            .await
            .unwrap();
        finish_switch(&pool, channel_id, &Claude, &target)
            .await
            .unwrap();

        let (http, server) = mock_channel_http(channel_id).await;
        let _rest = crate::services::chat::state::test_rest::install(http.clone());
        let registry =
            std::sync::Arc::new(crate::services::chat::outbound::registry::new_registry());
        let channel = ChannelId::new(channel_id);
        let shared_a = register_switch_bot(
            pool.clone(),
            &registry,
            Claude,
            channel,
            &format!("a-{channel_id}"),
            root.path(),
        )
        .await;
        let shared_b = register_switch_bot(
            pool.clone(),
            &registry,
            target.clone(),
            channel,
            &format!("b-{channel_id}"),
            root.path(),
        )
        .await;
        let not_cancelled = || false;
        let tick = run_intake_worker_tick(
            &pool,
            &shared_a,
            "node-b",
            "claude",
            "node-b:claude",
            &not_cancelled,
            SWITCH_WORKER_PORT,
        )
        .await
        .unwrap();
        assert_eq!(tick, TickOutcome::Processed);
        assert_eq!(outbox_status(&pool, row_id).await, "done");
        assert!(queued_ids(&shared_a, channel).await.is_empty());
        assert_eq!(queued_ids(&shared_b, channel).await, [msg_id]);
        assert_destination_start(&shared_b, &http, channel, msg_id, &mut starts).await;

        let forbidden_channel = channel_id + 50;
        let forbidden_row = insert_pending(
            &pool,
            &forwarded_payload(
                ("node-a", "node-b"),
                "claude",
                forbidden_channel,
                msg_id + 50,
            ),
            1,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            run_intake_worker_tick(
                &pool,
                &shared_a,
                "node-b",
                "claude",
                "node-b:claude",
                &not_cancelled,
                SWITCH_WORKER_PORT,
            )
            .await
            .unwrap(),
            TickOutcome::Processed
        );
        assert_eq!(
            outbox_status(&pool, forbidden_row).await,
            "failed_pre_accept"
        );
        assert!(
            queued_ids(&shared_a, ChannelId::new(forbidden_channel))
                .await
                .is_empty()
        );
        assert!(
            queued_ids(&shared_b, ChannelId::new(forbidden_channel))
                .await
                .is_empty()
        );
        assert!(starts.try_recv().is_err());

        shared_a.mailboxes.remove_fixture_for_test(channel);
        shared_b.mailboxes.remove_fixture_for_test(channel);
        server.abort();
        pool.close().await;
        db.drop().await;
    }
}

#[tokio::test]
async fn a_message_taken_before_the_switch_reaches_the_new_ais_third_computer_pg() {
    use crate::db::agents::{answering, channel_ai, channel_selection, finish_switch};
    use crate::db::intake_outbox::{
        claim_pending_for_target, insert_pending, mark_accepted, mark_done, mark_spawned,
    };
    use crate::domain::provider::ProviderKind::{Claude, Codex};
    use crate::services::chat::input::dispatch::boot_probe::observe_turn_starts;
    use crate::services::cluster::intake_worker::{TickOutcome, run_intake_worker_tick};
    const CHANNEL_ID: u64 = 1_512_551_301;
    const MSG_ID: u64 = 1_512_551_302;
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(lock);
    let _generation =
        crate::services::chat::runtime_store::allocate_and_publish_process_generation_for_tests(
            true,
        );
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &root.path().join("missing-config"),
    );
    let _routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        "enforce".as_ref(),
    );
    let node_b_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        "node-b".as_ref(),
    );
    let config = single_channel_switch_config(root.path(), CHANNEL_ID);
    crate::config_live_reload::install(config.clone());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, role, effective_role, labels, capabilities, last_heartbeat_at, started_at, updated_at)
         VALUES ('node-c', 'online', 'worker', 'worker', '[]'::JSONB, $1, NOW(), NOW(), NOW())",
    )
    .bind(serde_json::json!({
        "intake_worker": {
            "enabled": true,
            "providers": ["codex"],
            "features": ["preserve_on_cancel_v1"]
        }
    }))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat)
         VALUES ('node-c-codex-sess', 'codex', $1, 'node-c', 'idle', NOW())",
    )
    .bind(CHANNEL_ID.to_string())
    .execute(&pool)
    .await
    .unwrap();
    channel_ai(&pool, CHANNEL_ID, CHANNEL_ID, &Claude, None)
        .await
        .unwrap();

    let (http, server) = mock_channel_http(CHANNEL_ID).await;
    let _rest = crate::services::chat::state::test_rest::install(http.clone());
    let mut starts = observe_turn_starts();
    let channel = ChannelId::new(CHANNEL_ID);

    let row1_id = insert_pending(
        &pool,
        &forwarded_payload(("node-a", "node-b"), "claude", CHANNEL_ID, MSG_ID),
        1,
        None,
    )
    .await
    .unwrap();
    let registry_b = std::sync::Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared_a = register_switch_bot(
        pool.clone(),
        &registry_b,
        Claude,
        channel,
        "node-b-claude",
        root.path(),
    )
    .await;
    static HANDOVER_WOKEN: tokio::sync::Notify = tokio::sync::Notify::const_new();
    static HANDOVER_WATCHING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    let shared_b = register_switch_bot_with_wake(
        pool.clone(),
        &registry_b,
        (Codex, "node-b-codex"),
        channel,
        root.path(),
        |_, at| {
            if at.get() == CHANNEL_ID && HANDOVER_WATCHING.load(std::sync::atomic::Ordering::SeqCst)
            {
                HANDOVER_WOKEN.notify_one();
            }
        },
    )
    .await;

    let row1 = claim_pending_for_target(&pool, "node-b", "claude", "node-b:claude")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row1.id, row1_id);
    assert!(
        mark_accepted(&pool, row1.id, "node-b:claude")
            .await
            .unwrap()
    );
    assert!(mark_spawned(&pool, row1.id, "node-b:claude").await.unwrap());
    let runtime = crate::services::chat::status::resolve_intake_worker_runtime(&shared_a, channel)
        .await
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(&runtime.shared, &shared_a));
    let req = crate::services::cluster::intake_worker::test_executor::request(&row1);
    assert_eq!(
        crate::services::chat::input::start::execute_intake_turn_core(
            crate::services::chat::outbound::channel::turn_io(&http),
            &runtime.shared,
            &runtime.token,
            req,
            Vec::new(),
        )
        .await
        .unwrap(),
        crate::services::cluster::intake_turn::IntakeExecution::Executed
    );

    channel_ai(&pool, CHANNEL_ID, CHANNEL_ID, &Claude, Some(&Codex))
        .await
        .unwrap();
    assert!(!answering(&pool, CHANNEL_ID, "claude").await.unwrap());
    shared_a.transfer_waiting(channel).await.unwrap();
    finish_switch(&pool, CHANNEL_ID, &Claude, &Codex)
        .await
        .unwrap();
    assert_eq!(
        channel_selection(&pool, CHANNEL_ID).await.unwrap(),
        Some((Codex, None))
    );
    assert!(queued_ids(&shared_a, channel).await.is_empty());
    assert_eq!(queued_ids(&shared_b, channel).await, [MSG_ID]);

    let hub = crate::services::chat::pg_wakeup::listening_for_tests(&pool).await;
    let held_outcome = start_front_once(&shared_b, &http, channel).await;
    assert!(held_outcome.unwrap_err().proof().no_key());
    assert!(starts.try_recv().is_err());
    assert_eq!(queued_ids(&shared_b, channel).await, [MSG_ID]);

    HANDOVER_WATCHING.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(mark_done(&pool, row1.id, "node-b:claude").await.unwrap());
    crate::test_support::wait::await_within(
        HANDOVER_WOKEN.notified(),
        crate::test_support::wait::WAIT_CAP,
    )
    .await;
    HANDOVER_WATCHING.store(false, std::sync::atomic::Ordering::SeqCst);

    assert_eq!(
        start_front_once(&shared_b, &http, channel).await,
        Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed)
    );
    assert!(starts.try_recv().is_err());

    let (row2_provider, row2_target, row2_attempt, row2_status): (String, String, i32, String) =
        sqlx::query_as(
            "SELECT provider, target_instance_id, attempt_no, status::TEXT
               FROM intake_outbox
              WHERE channel_id = $1 AND user_msg_id = $2 AND attempt_no = 2",
        )
        .bind(CHANNEL_ID.to_string())
        .bind(MSG_ID.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        (
            row2_provider.as_str(),
            row2_target.as_str(),
            row2_attempt,
            row2_status.as_str()
        ),
        ("codex", "node-c", 2, "pending")
    );

    drop(node_b_env);
    let _node_c_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        "node-c".as_ref(),
    );
    let registry_c = std::sync::Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared_c = register_switch_bot(
        pool.clone(),
        &registry_c,
        Codex,
        channel,
        "node-c-codex",
        root.path(),
    )
    .await;
    let not_cancelled = || false;
    assert_eq!(
        run_intake_worker_tick(
            &pool,
            &shared_c,
            "node-c",
            "codex",
            "node-c:codex",
            &not_cancelled,
            SWITCH_WORKER_PORT,
        )
        .await
        .unwrap(),
        TickOutcome::Processed
    );
    assert_destination_start(&shared_c, &http, channel, MSG_ID, &mut starts).await;

    shared_a.mailboxes.remove_fixture_for_test(channel);
    shared_b.mailboxes.remove_fixture_for_test(channel);
    shared_c.mailboxes.remove_fixture_for_test(channel);
    drop(hub);
    server.abort();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_retry_after_the_switch_starts_once_on_the_new_ai_pg() {
    use crate::db::agents::{channel_ai, finish_switch};
    use crate::db::intake_outbox::{
        FailedPreAcceptSweepOutcome, insert_pending, sweep_failed_pre_accept_once,
    };
    use crate::domain::provider::ProviderKind::{Claude, Codex};
    use crate::services::chat::input::dispatch::boot_probe::observe_turn_starts;
    use crate::services::cluster::intake_worker::{TickOutcome, run_intake_worker_tick};
    const CHANNEL_ID: u64 = 1_512_551_401;
    const MSG_ID: u64 = 1_512_551_402;
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(lock);
    let _generation =
        crate::services::chat::runtime_store::allocate_and_publish_process_generation_for_tests(
            true,
        );
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &root.path().join("missing-config"),
    );
    let _routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        "disabled".as_ref(),
    );
    let node_b_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        "node-b".as_ref(),
    );
    let config = single_channel_switch_config(root.path(), CHANNEL_ID);
    crate::config_live_reload::install(config.clone());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, role, effective_role, labels, capabilities, last_heartbeat_at, started_at, updated_at)
         VALUES ('node-c', 'online', 'worker', 'worker', '[]'::JSONB, $1, NOW(), NOW(), NOW())",
    )
    .bind(serde_json::json!({
        "intake_worker": {
            "enabled": true,
            "providers": ["claude", "codex"]
        }
    }))
    .execute(&pool)
    .await
    .unwrap();
    channel_ai(&pool, CHANNEL_ID, CHANNEL_ID, &Claude, None)
        .await
        .unwrap();
    let row1_id = insert_pending(
        &pool,
        &forwarded_payload(("node-a", "node-b"), "claude", CHANNEL_ID, MSG_ID),
        1,
        None,
    )
    .await
    .unwrap();

    let (http, server) = mock_channel_http(CHANNEL_ID).await;
    let _rest = crate::services::chat::state::test_rest::install(http.clone());
    let mut starts = observe_turn_starts();
    let channel = ChannelId::new(CHANNEL_ID);
    let registry = std::sync::Arc::new(crate::services::chat::outbound::registry::new_registry());
    let mut cold_a =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    {
        let data = std::sync::Arc::get_mut(&mut cold_a).unwrap();
        data.provider = Claude;
        data.health_registry = std::sync::Arc::downgrade(&registry);
    }
    let not_cancelled = || false;
    assert_eq!(
        run_intake_worker_tick(
            &pool,
            &cold_a,
            "node-b",
            "claude",
            "node-b:claude",
            &not_cancelled,
            SWITCH_WORKER_PORT,
        )
        .await
        .unwrap(),
        TickOutcome::Processed
    );
    assert_eq!(outbox_status(&pool, row1_id).await, "failed_pre_accept");

    channel_ai(&pool, CHANNEL_ID, CHANNEL_ID, &Claude, Some(&Codex))
        .await
        .unwrap();
    finish_switch(&pool, CHANNEL_ID, &Claude, &Codex)
        .await
        .unwrap();
    let retry = sweep_failed_pre_accept_once(&pool, 5, 300, None)
        .await
        .unwrap();
    let FailedPreAcceptSweepOutcome::Retried {
        source_id,
        new_id: row2_id,
        attempt_no: 2,
    } = retry
    else {
        panic!("expected the second delivery after pre-accept failure, got {retry:?}");
    };
    assert_eq!(source_id, row1_id);
    let retry_route: (String, i64) =
        sqlx::query_as("SELECT provider, parent_outbox_id FROM intake_outbox WHERE id = $1")
            .bind(row2_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retry_route, ("claude".into(), row1_id));

    drop(node_b_env);
    let _node_c_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        "node-c".as_ref(),
    );
    let shared_a = register_switch_bot(
        pool.clone(),
        &registry,
        Claude,
        channel,
        "retry-a",
        root.path(),
    )
    .await;
    let shared_b = register_switch_bot(
        pool.clone(),
        &registry,
        Codex,
        channel,
        "retry-b",
        root.path(),
    )
    .await;
    assert_eq!(
        run_intake_worker_tick(
            &pool,
            &shared_a,
            "node-c",
            "claude",
            "node-c:claude",
            &not_cancelled,
            SWITCH_WORKER_PORT,
        )
        .await
        .unwrap(),
        TickOutcome::Processed
    );
    assert_eq!(outbox_status(&pool, row2_id).await, "done");
    assert!(queued_ids(&shared_a, channel).await.is_empty());
    assert_eq!(queued_ids(&shared_b, channel).await, [MSG_ID]);
    assert_destination_start(&shared_b, &http, channel, MSG_ID, &mut starts).await;

    shared_a.mailboxes.remove_fixture_for_test(channel);
    shared_b.mailboxes.remove_fixture_for_test(channel);
    server.abort();
    pool.close().await;
    db.drop().await;
}
