use std::ffi::OsString;
use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId, UserId};
use poise::serenity_prelude as serenity;

use super::{IntakeAdmission, IntakeOrigin, IntakeSubmission};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::provider::ProviderKind;
use crate::services::chat::input::TurnKind;
use crate::services::chat::{input::start::IntakeRequest, queue::transport::IntakeDeps};

#[cfg(unix)]
mod admission_policy_reentry_tests;
struct ScopedIntakeTestEnv {
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
    _root: tempfile::TempDir,
    previous_mode: Option<OsString>,
    previous_root: Option<OsString>,
}

impl ScopedIntakeTestEnv {
    fn enforce() -> Self {
        Self::with_mode("enforce")
    }

    fn with_mode(mode: &str) -> Self {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().expect("temporary AgentDesk root");
        let previous_mode = std::env::var_os("ADK_INTAKE_ROUTING_MODE");
        let previous_root = std::env::var_os("AGENTDESK_ROOT_DIR");
        // SAFETY: the crate-wide env lock serializes tests that mutate process
        // environment, and Drop restores both variables before releasing it.
        unsafe {
            std::env::set_var("ADK_INTAKE_ROUTING_MODE", mode);
            std::env::set_var("AGENTDESK_ROOT_DIR", root.path());
        }
        Self {
            _lock: lock,
            _root: root,
            previous_mode,
            previous_root,
        }
    }
}

impl Drop for ScopedIntakeTestEnv {
    fn drop(&mut self) {
        // SAFETY: this guard still owns the crate-wide env lock.
        unsafe {
            restore_env("ADK_INTAKE_ROUTING_MODE", self.previous_mode.take());
            restore_env("AGENTDESK_ROOT_DIR", self.previous_root.take());
        }
    }
}

unsafe fn restore_env(key: &str, value: Option<OsString>) {
    match value {
        Some(value) => unsafe { std::env::set_var(key, value) },
        None => unsafe { std::env::remove_var(key) },
    }
}

async fn seed_foreign_owner(pool: &sqlx::PgPool, channel_id: ChannelId, owner_instance_id: &str) {
    let channel = channel_id.get().to_string();
    let agent_id = format!("agent-{}", channel_id.get());
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id,
         preferred_intake_node_labels) VALUES ($1, 'Test', 'claude', $2, '[]'::jsonb)",
    )
    .bind(&agent_id)
    .bind(&channel)
    .execute(pool)
    .await
    .expect("seed agent");
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, role, effective_role,
         labels, capabilities, last_heartbeat_at, started_at, updated_at)
         VALUES ($1, 'online', 'worker', 'worker', '[]'::jsonb,
         -- A real foreign worker always advertises \"preserve_on_cancel_v1\" via
         -- capabilities_with_runtime_state() (intake_worker_capabilities.rs). Without
         -- it, node_supports_intake_request() treats the node as protocol-incompatible
         -- for preserve_on_cancel=true requests, and resolve_session_owner() classifies
         -- it as LiveForeignIncompatible instead of LiveForeign, blocking the forward
         -- entirely (#4550 multinode preserve tri-state).
         '{\"intake_worker\":{\"enabled\":true,\"providers\":[\"claude\"],\"features\":[\"preserve_on_cancel_v1\"]}}'::jsonb,
         NOW(), NOW(), NOW())",
    )
    .bind(owner_instance_id)
    .execute(pool)
    .await
    .expect("seed worker owner");
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, channel_id,
         instance_id, status, last_heartbeat)
         VALUES ($1, $2, 'claude', $3, $4, 'idle', NOW())",
    )
    .bind(format!("claude-{channel}"))
    .bind(agent_id)
    .bind(channel)
    .bind(owner_instance_id)
    .execute(pool)
    .await
    .expect("seed session owner");
}

fn request(channel_id: ChannelId, message_id: u64, text: &str) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: None,
        channel_id,
        user_msg_id: MessageId::new(message_id),
        source_message_ids: Vec::new(),
        request_owner: UserId::new(4350),
        request_owner_name: "owner-affinity-test".to_string(),
        user_text: text.to_string(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: false,
    }
}

#[cfg(not(unix))]
#[tokio::test]
async fn live_input_reaches_the_refusal_when_no_owner_can_run_it() {
    use crate::services::chat::queue::input_owner::ingress::{IntakeSource, intake};
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    for (provider, channel, text) in [
        (ProviderKind::Claude, 2, "hello"),
        (ProviderKind::Codex, 3, "/model"),
    ] {
        let _thread = force_relation_for_test(channel, Relation::Unresolved);
        let req = request(ChannelId::new(channel), channel + 10, text);
        let taken = intake(&shared, &provider, &req, vec![], IntakeSource::Live).await;
        assert!(taken.is_none(), "{provider:?}: {taken:?}");
    }
}

#[tokio::test]
async fn direct_relay_restores_thread_mode_and_keeps_live_and_worker_inputs_pg() {
    use crate::services::chat::queue::input_owner::ingress::{Intake, IntakeSource, intake};
    use crate::services::chat::runtime_store::channel_prefs::{
        change_surface, restore_direct_mode,
    };
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test, mode};
    use crate::services::session_host::terminal_choice::Mode;
    use crate::services::turn_orchestrator::read_channel_queue;

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _generation =
        crate::services::chat::runtime_store::allocate_and_publish_process_generation_for_tests(
            true,
        );
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let parent = 11_360_410;
    let channel = ChannelId::new(parent + 1);
    let _thread = force_relation_for_test(channel.get(), Relation::Child { parent });
    change_surface(&pool, parent, |saved| saved.mode = Some(Mode::Stream))
        .await
        .unwrap();
    let broken = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(Default::default());
    broken.close().await;
    assert!(restore_direct_mode(&broken, channel.get()).await.is_err());
    let unavailable = mode(&ProviderKind::Claude, channel.get());
    restore_direct_mode(&pool, channel.get()).await.unwrap();
    assert!(unavailable.is_err(), "{unavailable:?}");
    assert_eq!(mode(&ProviderKind::Claude, channel.get()), Ok(Mode::Stream));
    for provider in [
        ProviderKind::Antigravity,
        ProviderKind::Claude,
        ProviderKind::Codex,
    ] {
        let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let first = 100_000_011_360_410;
        let running = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            crate::services::chat::mailbox_try_start_turn(
                &shared,
                channel,
                running,
                UserId::new(4350),
                MessageId::new(first - 1)
            )
            .await
        );
        for (id, source) in [
            (first, IntakeSource::Live),
            (first + 1, IntakeSource::RoutedWorker),
        ] {
            let req = request(channel, id, "keep this input");
            assert_eq!(
                intake(&shared, &provider, &req, vec![], source).await,
                Some(Intake::Accepted)
            );
        }
        let queue = read_channel_queue(&provider, &shared.token_hash, channel)
            .unwrap()
            .unwrap();
        assert_eq!(queue.held_sources().owed, [first, first + 1]);
        #[cfg(windows)]
        {
            use crate::services::chat::input::start::provider_dispatch::owner_recover;
            use crate::services::chat::queue::waiting_inputs::list_waiting_inputs;
            drop(shared);
            let mut restarted =
                crate::services::chat::discord_fixture::make_shared_data_for_tests();
            Arc::get_mut(&mut restarted).unwrap().provider = provider;
            assert!(restore_direct_mode(&broken, channel.get()).await.is_err());
            owner_recover(&restarted, channel).await;
            restore_direct_mode(&pool, channel.get()).await.unwrap();
            let waiting = list_waiting_inputs(&restarted.mailbox(channel))
                .await
                .unwrap();
            let mut ids: Vec<_> = waiting.iter().map(|item| item.message_id).collect();
            ids.sort_unstable();
            assert_eq!(ids, [first, first + 1]);
        }
    }
    pool.close().await;
    db.drop().await;
}

fn submission_for_admission(channel_id: ChannelId, message_id: u64) -> IntakeSubmission {
    IntakeSubmission {
        provider: ProviderKind::Claude,
        request: request(channel_id, message_id, "admission policy"),
        origin: IntakeOrigin::LiveMessage,
        has_nonportable_uploads: false,
        attachments: Vec::new(),
        preloaded_uploads: Vec::new(),
        owner: None,
    }
}

#[tokio::test]
async fn agy_home_removal_admits_the_return_before_local_execution_pg() {
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode, owner_record::snapshot::tests::Fixture,
        pg_tests::ctx_for_channel, try_route_intake,
    };
    use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership::execution};
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::agy_home_removal_admits_the_return_before_local_execution_pg"
    )) {
        return;
    }
    let _env = ScopedIntakeTestEnv::enforce();
    let _instance = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        "mac-a".as_ref(),
    );
    let channel = ChannelId::new(8486019);
    let f = Fixture::new(&channel.to_string()).await;
    sqlx::query("UPDATE worker_nodes SET capabilities=replace(capabilities::text,'claude','antigravity')::jsonb")
        .execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE agents SET provider='antigravity', default_execution_node_id=NULL WHERE id='custody-agent'")
        .execute(&f.pool).await.unwrap();
    let boot = |home: Option<&str>| {
        let config = serde_json::from_value(serde_json::json!({
            "server": {}, "agy_acp":{"enabled":true},
            "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
            "agents":[{"id":"custody-agent","name":"fixture","o_home":home,
                "channels":{"antigravity":{"id":f.channel,"runtime":"tui"}}}],
            "tui_o":{"writer":{"channels":[8486019],"all_tui":false}}
        })).unwrap();
        crate::services::agy_acp::install(&config);
        cutover::test_override::force_boot(BootChannels::validate(&config).unwrap())
    };
    let first = boot(Some("mac-b"));
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, &f.channel);
    ctx.leader_instance_id = "mac-a";
    ctx.provider = "antigravity";
    let IntakeRouterDecision::Forwarded { outbox_id, .. } = try_route_intake(&f.pool, &ctx).await
    else {
        panic!("first input was not routed")
    };
    let row = crate::db::intake_outbox::claim_pending_for_target(
        &f.pool,
        "mac-b",
        ctx.provider,
        "worker",
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.id, outbox_id);
    assert!(
        crate::db::intake_outbox::mark_accepted(&f.pool, row.id, "worker")
            .await
            .unwrap()
    );
    assert!(
        crate::db::intake_outbox::mark_spawned(&f.pool, row.id, "worker")
            .await
            .unwrap()
    );
    assert!(
        crate::db::intake_outbox::mark_done(&f.pool, row.id, "worker")
            .await
            .unwrap()
    );
    drop(first);
    let _home = boot(None);
    crate::services::tui_o::ownership::gate(ctx.provider).acquired();
    let observed = execution::read_observation(&f.pool, ctx.provider, channel.get(), "mac-a").await;
    assert!(observed.is_err());
    cutover::boot_snapshot()
        .unwrap()
        .install_execution_observation(channel.get(), observed);
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            f.pool.clone(),
        ));
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
    let http = Arc::new(serenity::Http::new("test"));
    let mut submission = submission_for_admission(channel, 10009);
    submission.provider = ProviderKind::Antigravity;
    match super::admit_text_intake(&deps(&http, &shared), &submission).await {
        IntakeAdmission::Forwarded {
            target_instance_id, ..
        } => assert_eq!(target_instance_id, "mac-a"),
        IntakeAdmission::WriterBlocked { cause, .. } => {
            panic!("writer refused the return: {cause}")
        }
        _ => panic!("return was not routed"),
    }
    drop(shared);
    f.finish().await;
}

#[tokio::test]
async fn mailbox_history_storage_failure_defers_instead_of_rejecting_local_input() {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(Default::default());
    pool.close().await;
    let shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool));
    let http = Arc::new(serenity::Http::new("test"));
    let submission = submission_for_admission(ChannelId::new(4_350_961), 4_350_962);
    assert!(
        matches!(super::admit_text_intake(&deps(&http, &shared), &submission).await,
        IntakeAdmission::Transient(super::TransientIntake::Postgres(_), uploads) if uploads.is_empty())
    );
}

fn deps<'a>(
    http: &'a Arc<serenity::Http>,
    shared: &'a Arc<crate::services::chat::SharedData>,
) -> IntakeDeps<'a> {
    IntakeDeps {
        io: crate::services::chat::outbound::channel::turn_io(http),
        cache: None,
        ctx_for_chained_dispatch: None,
        shared,
        token: "Bot intake-dispatch-test",
    }
}

#[tokio::test(flavor = "current_thread")]
async fn raw_attachment_foreign_owner_blocks_before_outbox_or_local_state_pg() {
    let _env = ScopedIntakeTestEnv::enforce();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let channel_id = ChannelId::new(4_350_151);
    seed_foreign_owner(&pool, channel_id, "worker-owner-4350-raw-attachment").await;

    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    let http = Arc::new(serenity::Http::new("Bot intake-dispatch-test"));
    let deps = deps(&http, &shared);
    let submission = IntakeSubmission {
        provider: ProviderKind::Claude,
        request: request(channel_id, 4_350_161, "inspect the attachment"),
        origin: IntakeOrigin::LiveMessage,
        has_nonportable_uploads: false,
        attachments: vec![super::super::start::attachments::AttachmentDescriptor {
            filename: "report.txt".to_string(),
            url: "https://example.invalid/report.txt".to_string(),
        }],
        preloaded_uploads: Vec::new(),
        owner: None,
    };

    assert!(matches!(
        super::admit_text_intake(&deps, &submission).await,
        super::IntakeAdmission::Blocked {
            reason: crate::services::cluster::intake_router_hook::IntakeBlockedReason::AttachmentUnavailable { .. }
        }
    ));
    let outbox_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM intake_outbox WHERE channel_id = $1")
            .bind(channel_id.get().to_string())
            .fetch_one(&pool)
            .await
            .expect("count raw attachment routes");
    assert_eq!(
        outbox_count, 0,
        "raw attachments never enter a foreign outbox"
    );
    assert!(
        shared.core.lock().await.sessions.is_empty(),
        "blocked raw attachment admission must not create local session state"
    );

    pool.close().await;
    pg_db.drop().await;
}
