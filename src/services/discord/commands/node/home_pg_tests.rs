use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::SharedData;
use std::sync::Arc;

#[tokio::test]
async fn node_pg_commit_readback_reset_and_late_seed_without_owner_pg() {
    let runtime = RuntimeRoot::new();
    assert!(runtime.root.path().exists());
    let db = TestPostgresDb::create().await;
    let source_pool = db.connect_and_migrate().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(source_pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let id = OwnerIdentity::new("claude", "733601");
    let operation = Uuid::new_v4();
    let first = tokio::time::timeout(
        Duration::from_secs(2),
        homes::write(&pool, &id, 0, operation, Some("desk-A")),
    )
    .await
    .expect("one-slot writer must reuse its owner transaction")
    .unwrap();
    assert!(matches!(first, WriteOutcome::Applied(_)));
    let other_mac = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(source_pool.clone()),
    );
    assert_eq!(
        channel_node_override(
            other_mac.pg_pool.as_ref().unwrap(),
            &other_mac.provider,
            ChannelId::new(733601)
        )
        .await
        .unwrap(),
        Some("desk-A".into())
    );
    let reset = homes::write(&pool, &id, 1, Uuid::new_v4(), None)
        .await
        .unwrap();
    assert!(matches!(reset, WriteOutcome::Applied(_)));
    let uncertain = homes::write(&pool, &id, 0, operation, Some("desk-A"))
        .await
        .unwrap();
    assert!(matches!(uncertain, WriteOutcome::Conflict(_)));
    assert!(home_write_note(&uncertain).contains("확인하지 못했어요"));
    assert!(!home_write_note(&uncertain).contains("저장했어요"));
    assert!(matches!(
        homes::write(&pool, &id, 0, Uuid::new_v4(), Some("stale-local"))
            .await
            .unwrap(),
        WriteOutcome::Conflict(_)
    ));
    pool.close().await;
    let restarted = db.connect_and_migrate().await;
    let old_local = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(restarted.clone()),
    );
    assert_eq!(
        channel_node_override(
            old_local.pg_pool.as_ref().unwrap(),
            &old_local.provider,
            ChannelId::new(733601)
        )
        .await
        .unwrap(),
        None
    );
    let stored = homes::read(&restarted, &id).await.unwrap().unwrap();
    assert_eq!((stored.mode.as_str(), stored.revision), ("inherit", 2));
    let owners: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intake_session_owners WHERE raw_channel_id='733601'",
    )
    .fetch_one(&restarted)
    .await
    .unwrap();
    assert_eq!(owners, 0);
    restarted.close().await;
    source_pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn node_pg_borrowed_owner_transaction_rolls_back_and_read_failure_is_not_local_pg() {
    let runtime = RuntimeRoot::new();
    assert!(runtime.root.path().exists());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let id = OwnerIdentity::new("claude", "733602");
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(id.advisory_key())
        .execute(&mut *tx)
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        homes::write_on_tx(&mut tx, &id, 0, Uuid::new_v4(), Some("desk-B")),
    )
    .await
    .unwrap()
    .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(homes::read(&pool, &id).await.unwrap(), None);
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    pool.close().await;
    assert!(
        channel_node_override(
            shared.pg_pool.as_ref().unwrap(),
            &shared.provider,
            ChannelId::new(733602)
        )
        .await
        .is_err()
    );
    db.drop().await;
}

struct RuntimeRoot {
    #[cfg(unix)]
    _providers: [crate::config::TestEnvVarGuard; 3],
    _live: crate::config_live_reload::TestLiveGuard,
    root: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}
impl RuntimeRoot {
    fn new() -> Self {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let live = crate::config_live_reload::test_live_guard(lock);
        let root = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        // SAFETY: the process-wide test environment lock is held until Drop restores the root.
        unsafe {
            std::env::set_var("AGENTDESK_ROOT_DIR", root.path());
        }
        let mut config = crate::config::Config::default();
        config.data.dir = root.path().join("data");
        crate::config_live_reload::install(config);
        #[cfg(unix)]
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        Self {
            #[cfg(unix)]
            _providers: [
                "AGENTDESK_CLAUDE_PATH",
                "AGENTDESK_CODEX_PATH",
                "AGENTDESK_AGY_PATH",
            ]
            .map(|key| set(key, "/bin/true".as_ref())),
            _live: live,
            root,
            previous,
        }
    }
}
impl Drop for RuntimeRoot {
    fn drop(&mut self) {
        // SAFETY: the environment lock still belongs to this fixture.
        unsafe {
            match self.previous.take() {
                Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
            }
        }
    }
}

#[tokio::test]
async fn a_thread_shows_the_node_it_inherits_from_its_parent_pg() {
    use crate::services::channel_roles::config_projection::remember_thread_parent;

    let _runtime = RuntimeRoot::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Claude;
    let parent = ChannelId::new(1_489_000_000_010_926_380);
    let thread = ChannelId::new(1_489_000_000_010_926_381);
    remember_thread_parent(thread, parent);
    let id = OwnerIdentity::new("claude", &parent.get().to_string());
    homes::write(&pool, &id, 0, Uuid::new_v4(), Some("desk-A"))
        .await
        .unwrap();
    assert_eq!(
        channel_node_override(&pool, &provider, thread)
            .await
            .unwrap()
            .as_deref(),
        Some("desk-A")
    );

    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(serde_json::json!([{
        "id": "parent-agent", "name": "Parent", "provider": "claude",
        "channels": {"claude": {"id": parent.to_string(), "thread_inherit": false}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    assert_eq!(
        channel_node_override(&pool, &provider, thread)
            .await
            .unwrap(),
        None
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn switching_ai_places_and_starts_input_on_the_node_picked_for_the_channel_pg() {
    use crate::config::session_hosts::force_for_test;
    use crate::services::channel_roles::config_projection::remember_thread_parent;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy_for};
    use crate::services::tui_o::ownership::execution::read_observation;

    let _runtime = RuntimeRoot::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, thread) = (
        ChannelId::new(1_489_000_000_012_551_010),
        ChannelId::new(1_489_000_000_012_551_011),
    );
    let linux_channel = parent.get() + 9;
    let _hosts = force_for_test(
        Some("mac"),
        &[(parent.get(), "mac"), (linux_channel, "linux")],
    );
    remember_thread_parent(thread, parent);
    let _child = force_relation_for_test(
        thread.get(),
        Relation::Child {
            parent: parent.get(),
        },
    );
    for (picked_with, node) in [("claude", "linux"), ("codex", "mac")] {
        let id = OwnerIdentity::new(picked_with, &parent.to_string());
        let revision = homes::read(&pool, &id)
            .await
            .unwrap()
            .map_or(0, |home| home.revision);
        homes::write(&pool, &id, revision, Uuid::new_v4(), Some(node))
            .await
            .unwrap();
        let observed = read_observation(&pool, picked_with, parent.get(), "mac").await;
        assert!(observed.is_ok());
        for provider in [
            ProviderKind::Codex,
            ProviderKind::Claude,
            ProviderKind::Antigravity,
        ] {
            for channel in [parent, thread] {
                let placed = channel_node_override(&pool, &provider, channel)
                    .await
                    .unwrap()
                    .unwrap_or_else(|| "mac".into());
                let PolicyHost::Hosted { endpoint, .. } =
                    parent_policy_for(channel.get(), provider.as_str())
                else {
                    panic!("{provider:?} has no start node")
                };
                assert_eq!(
                    (placed.as_str(), endpoint.execution_node.as_str()),
                    (node, node),
                    "{provider:?} {channel}"
                );
            }
        }
    }
    assert_eq!(
        homes::merged_choices(&pool).await.unwrap(),
        (1, format!("{parent}=mac (claude=linux, codex=mac)"))
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[path = "home_pg_tests/movement_tests"]
mod movement_tests {
    use super::*;
    use crate::config::{
        TestEnvVarGuard,
        session_hosts::{CoreConfig, force_config_for_test},
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedState, external, record::HostedOwnership, test_support, test_support::TOKEN,
    };
    use crate::domain::host_observation::HostKind::{self, HerdrCore, Rex};
    use crate::services::chat::outbound::channel::turn_io;
    use crate::services::session_host::{HostKindMarker, read_host_kind_marker, session_temp_path};
    use crate::services::turn_orchestrator::native_settlement::IdleBlock;
    use crate::services::{
        agent_protocol::RuntimeHandoffKind,
        chat,
        session_host::{
            hosted_turn_launch::tests::{NODE, Rig},
            registry::session_core_rig_tests::{FakeCore, boot_config},
            surface_policy::VerifiedSurface,
        },
        tui_o::{
            channel_policy::BootChannels,
            cutover::{boot_snapshot, record_discord_channel_read, test_override::force_boot},
            ownership::execution,
            writer::host::test_io::ready_delivery_writer,
        },
        turn_orchestrator::native_settlement::boot::ActivationRoot,
    };
    use ProviderKind::{Claude, Codex};
    use adk_chat::services::chat::outbound::ports::IdleClear;
    use serde_json::json;

    use crate::db::intake_outbox as outbox;
    use crate::services::cluster::intake_router_hook::owner_record::{
        cleanup, custody, output, plan,
    };

    async fn spawn(pool: &sqlx::PgPool, node: &str, provider: &str) -> outbox::IntakeOutboxRow {
        let row = outbox::claim_pending_for_target(pool, node, provider, "worker")
            .await
            .unwrap()
            .unwrap();
        assert!(outbox::mark_accepted(pool, row.id, "worker").await.unwrap());
        assert!(outbox::mark_spawned(pool, row.id, "worker").await.unwrap());
        row
    }

    async fn answer(
        shared: &Arc<SharedData>,
        node: &str,
        delivery: i64,
        reply: impl FnOnce(),
    ) -> output::Scope {
        use chat::input::start::worker_replay_admission;
        let pool = shared.pg_pool.as_ref().unwrap();
        let row = spawn(pool, node, shared.provider.as_str()).await;
        assert_eq!(row.id, delivery);
        let _writer = ready_delivery_writer(pool, &row).await;
        let request = crate::services::cluster::intake_worker::test_executor::request(&row);
        assert_eq!(
            worker_replay_admission(shared, &request, false).await,
            None,
            "worker refused its own spawned delivery"
        );
        reply();
        assert!(
            worker_replay_admission(shared, &request, false)
                .await
                .is_some()
        );
        assert!(outbox::mark_done(pool, row.id, "worker").await.unwrap());
        let scope = output::Scope {
            pool: pool.clone(),
            provider: row.provider,
            execution: Some((node.into(), row.owner_generation.unwrap())),
        };
        let stamp = scope.stamp();
        let guard = scope.acquire_for_test(&row.channel_id, "answer", stamp.as_ref());
        drop(guard.await.unwrap());
        scope
    }

    const B: &str = "desk-b";

    fn local(node: &str) -> TestEnvVarGuard {
        TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            node.as_ref(),
        )
    }

    async fn acquire(pool: &sqlx::PgPool, channel: u64, node: &str) {
        use crate::services::cluster::intake_router_hook::owner_record::{
            AcquireOutcome, acquire_owner_in_tx,
        };
        let mut tx = pool.begin().await.unwrap();
        let id = OwnerIdentity::new("claude", &channel.to_string());
        assert!(matches!(
            acquire_owner_in_tx(&mut tx, &id, node).await.unwrap(),
            AcquireOutcome::AcquiredLocal { .. }
        ));
        tx.commit().await.unwrap();
    }

    fn register_thread(parent: u64, id: u64) {
        let other = crate::domain::channel::ChannelInfo::thread_for_test(id, parent);
        assert!(crate::services::tui_o::cutover::record_thread_child(&other));
    }

    async fn park_other_sessions(pool: &sqlx::PgPool, active: &str, channels: &[u64], node: &str) {
        for provider in ["claude", "codex", "antigravity"] {
            if provider == active {
                continue;
            }
            for channel in channels {
                sqlx::query("INSERT INTO sessions(session_key,provider,channel_id,instance_id,status,raw_provider_session_id)
                    VALUES ($1,$2,$3,$4,'idle',$1)")
                    .bind(format!("parked-{provider}-{channel}"))
                    .bind(provider).bind(channel.to_string()).bind(node).execute(pool).await.unwrap();
            }
        }
    }

    async fn assert_parked(pool: &sqlx::PgPool, node: &str, count: i64) {
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sessions WHERE session_key LIKE 'parked-%'
            AND raw_provider_session_id=session_key AND status='idle' AND instance_id=$1",
        )
        .bind(node)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(kept, count);
    }

    async fn assert_only_parent_cleared(pool: &sqlx::PgPool, parent: u64) {
        let cleared: Vec<String> = sqlx::query_scalar(
            "SELECT channel_id FROM channel_session_clear_boundaries WHERE clear_generation > 0",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(cleared, [parent.to_string()]);
    }

    async fn placement(pool: &sqlx::PgPool, pick: &NodePickerPending, channel: u64, node: &str) {
        let owner:String=sqlx::query_scalar("SELECT owner_instance_id FROM intake_session_owners WHERE raw_channel_id=$1 AND provider=$2 AND status='active'")
        .bind(channel.to_string()).bind(&pick.provider).fetch_one(pool).await.unwrap();
        assert_eq!(owner, node);
        let id = OwnerIdentity::new(&pick.provider, &pick.target_channel_id.to_string());
        assert_eq!(
            homes::read(pool, &id)
                .await
                .unwrap()
                .unwrap()
                .home_instance_id
                .as_deref(),
            Some(node)
        );
    }

    fn runtime(
        pool: &sqlx::PgPool,
        provider: &ProviderKind,
    ) -> (Arc<serenity::Http>, Arc<SharedData>, tempfile::TempDir) {
        let http = Arc::new(
            serenity::HttpBuilder::new("fixture")
                .proxy("http://127.0.0.1:9".to_owned())
                .ratelimiter_disabled(true)
                .build(),
        );
        let mut shared =
            chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let data = Arc::get_mut(&mut shared).unwrap();
        data.provider = provider.clone();
        data.token_hash = TOKEN.into();
        let root = tempfile::tempdir().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(root.path()).unwrap();
        let namespace = format!("{}/{TOKEN}", provider.as_str());
        let activation = ActivationRoot::activate(&authority, root.path(), &namespace).unwrap();
        let owners = chat::shared_state::ChannelOwners::new(activation)
            .unwrap()
            .enable_clear();
        assert!(data.restart.native_channel_owners.set(owners).is_ok());
        (http, shared, root)
    }

    async fn detached_rows(pool: &sqlx::PgPool, threads: [u64; 2]) -> Vec<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT to_jsonb(s) FROM sessions s WHERE channel_id=ANY($1)
             UNION ALL SELECT to_jsonb(o) FROM intake_session_owners o WHERE raw_channel_id=ANY($1)
             ORDER BY 1",
        )
        .bind(threads.map(|id| id.to_string()))
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn attach_legacy(pool: &sqlx::PgPool, provider: &str, parent: u64, thread: u64) {
        let mut owner = test_support::owner(&thread.to_string());
        owner.provider = provider.into();
        let mut record = test_support::record(&owner, "legacy", HostedState::Bound);
        record.expected.as_mut().unwrap().binding_provider = provider.into();
        let transcript = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(transcript.path(), "{}\n").unwrap();
        let mut record = test_support::externally_owned(&record, transcript.path(), "legacy");
        let HostedOwnership::ExternalOwned(adoption) = &mut record.ownership else {
            unreachable!()
        };
        adoption.parent_channel_id = parent.to_string();
        test_support::insert_session(pool, &record).await;
    }

    async fn retire_legacy(pool: &sqlx::PgPool, provider: &str, thread: u64) {
        sqlx::query(
            "WITH ended AS (UPDATE sessions SET status='disconnected',
               hosted_execution=jsonb_set(hosted_execution,'{state}','\"retired\"') WHERE channel_id=$2)
             INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
             VALUES($1,$2,$3,1,'released')",
        )
        .bind(provider)
        .bind(thread.to_string())
        .bind(NODE)
        .execute(pool)
        .await
        .unwrap();
    }

    enum OldThread {
        Archived,
        StalledChild,
        StalledParent,
        Engine,
        Broken,
    }

    async fn move_with_old_thread(parent: u64, case: OldThread) {
        use OldThread::*;
        let archived = matches!(case, Archived);
        let direct = !matches!(case, StalledChild);
        use crate::services::session_host::{
            terminal_choice::Mode,
            terminal_switch::{Switch, restore_mode},
        };
        use chat::runtime_store::channel_prefs::{change_surface, surfaces, terminal_moves};
        let child = parent + 1;
        let _root = RuntimeRoot::new();
        let _id = local(NODE);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let core = FakeCore::start(HerdrCore);
        let mut config = boot_config((NODE, &parent.to_string(), &Claude), HerdrCore, &[&core]);
        config.cluster.enabled = true;
        config.cluster.gateway_preferred_instance_id = Some(NODE.into());
        config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
        crate::config_live_reload::install(config.clone());
        let _hosts = force_config_for_test(&config).with_screen();
        let _boot = force_boot(BootChannels::validate(&config).unwrap());
        let mut thread = crate::domain::channel::ChannelInfo::thread_for_test(child, parent);
        thread.closed = archived;
        assert!(record_discord_channel_read(child, Ok(Some(thread))).unwrap());
        let (http, shared, _runtime) = runtime(&pool, &Claude);
        acquire(&pool, parent, NODE).await;
        if matches!(case, Archived | Engine | Broken) {
            for (id, mode) in [(parent, Mode::Stream), (child, Mode::Tui)] {
                change_surface(&pool, id, |s| s.mode = Some(mode))
                    .await
                    .unwrap();
            }
        } else {
            let id = if direct { parent } else { child };
            let at = (Some(&pool), &Claude, id);
            let open: crate::services::session_host::terminal_switch::Opener =
                Box::new(|| Box::pin(async { Err("interrupted".into()) }));
            let start = Switch::admit_mode(at, (Mode::Stream, false), None, open);
            let switch = start.await.unwrap_or_else(|why| panic!("{why}"));
            switch.begin(None).await.unwrap().settle(true).await;
            restore_mode(&pool, id).await.unwrap();
        }
        let pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: parent.into(),
            revision: 0,
            operation: Uuid::new_v4(),
            provider: Claude.as_str().into(),
            updated_at: Instant::now(),
        };
        let runtime = IdleClear(&turn_io(&http), &shared);
        if matches!(case, Engine) {
            use chat::runtime_store::channel_prefs::{TerminalMove, begin_terminal_move};
            let engine = TerminalMove {
                provider: String::new(),
                was_screen: false,
                host: HerdrCore.as_str().into(),
                resume: None,
                mode: None,
            };
            begin_terminal_move(&pool, child, &engine).await.unwrap();
        }
        if matches!(case, Broken) {
            crate::db::postgres::shared_config::Setting("channel_pref:tuimode", &child.to_string())
                .put(&pool, "{", false)
                .await
                .unwrap();
        }
        let mut cleared = false;
        let result = move_node::apply(runtime, &pick, Some(B), direct, &mut cleared).await;
        if matches!(case, Engine | Broken) {
            let expected = if matches!(case, Engine) {
                "transition"
            } else {
                "unread"
            };
            let block = result.unwrap_err().downcast::<IdleBlock>().unwrap();
            assert_eq!(
                (block.channel, block.reason.as_str(), cleared),
                (child, expected, false)
            );
        } else {
            assert!(matches!(result, Ok(WriteOutcome::Applied(_))), "{result:?}");
            placement(&pool, &pick, child, B).await;
        }
        if archived {
            let saved = surfaces(&pool).await.unwrap();
            assert_eq!(saved[&child].as_ref().unwrap().mode, Some(Mode::Tui));
            restore_mode(&pool, child).await.unwrap();
            let next = crate::services::session_host::surface_policy::mode(&Claude, child);
            assert_eq!(next, Ok(Mode::Stream));
        } else if matches!(case, StalledParent | StalledChild) {
            assert!(terminal_moves(&pool).await.unwrap().is_empty());
            if direct {
                let saved = surfaces(&pool).await.unwrap();
                assert_eq!(saved[&parent].as_ref().unwrap().mode, Some(Mode::Stream));
            }
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn archived_thread_keeps_its_screen_preference_when_parent_moves_pg() {
        move_with_old_thread(7_583_830, OldThread::Archived).await;
    }

    #[tokio::test]
    async fn node_move_resolves_a_thread_mode_switch_left_without_a_window_pg() {
        move_with_old_thread(7_583_840, OldThread::StalledChild).await;
    }

    #[tokio::test]
    async fn direct_move_finishes_pending_stream_before_departure_pg() {
        move_with_old_thread(7_583_860, OldThread::StalledParent).await;
    }

    #[tokio::test]
    async fn direct_move_checks_empty_thread_engine_before_clearing_pg() {
        move_with_old_thread(7_583_870, OldThread::Engine).await;
    }

    #[tokio::test]
    async fn direct_move_checks_empty_thread_preferences_before_clearing_pg() {
        move_with_old_thread(7_583_880, OldThread::Broken).await;
    }

    #[tokio::test]
    async fn direct_boot_and_home_reset_inherit_without_losing_thread_mode_pg() {
        use crate::services::session_host::{
            surface_policy::mode,
            thread_host::{Mode, observe_home},
        };
        use chat::runtime_store::channel_prefs::{
            change_surface, restore_direct_choices, surfaces,
        };
        let (parent, child) = (7_583_890, 7_583_891);
        let _root = RuntimeRoot::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let _hosts = crate::config::session_hosts::force_for_test(Some(B), &[]);
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[(
            parent,
            RuntimeHandoffKind::ClaudeTui,
        )]);
        register_thread(parent, child);
        for (id, chosen) in [(parent, Mode::Stream), (child, Mode::Tui)] {
            change_surface(&pool, id, |s| s.mode = Some(chosen))
                .await
                .unwrap();
        }
        restore_direct_choices(&pool).await.unwrap();
        let boot = mode(&Claude, child);
        observe_home(parent, 2, None);
        let reset = mode(&Claude, child);
        let saved = surfaces(&pool).await.unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!((boot, reset), (Ok(Mode::Stream), Ok(Mode::Stream)));
        assert_eq!(saved[&child].as_ref().unwrap().mode, Some(Mode::Tui));
    }

    #[test]
    fn windows_node_picker_requires_stream_before_leaving_a_screen_host() {
        use crate::services::session_host::thread_host::{Mode, begin_move, end_switch};
        let channel = 723409;
        let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(channel, NODE)])
            .with_screen();
        let node = node_choice_from_json(&json!({
            "instance_id": B, "status": "online", "session_api_routable": true,
            "capabilities": {"execution_readiness": {"os": "windows"},
                             "intake_worker": {"features": ["direct_relay_v1"]}}
        }))
        .unwrap();
        let rejection = || node_selection_rejection(&node, &Codex, channel);
        assert!(rejection().unwrap().contains("/tuimode"));
        begin_move(channel, HerdrCore, None, Some(Mode::Stream));
        end_switch(channel, true);
        assert_eq!(rejection(), None);
    }

    #[tokio::test]
    async fn windows_node_picker_moves_and_resets_an_idle_agy_family_pg() {
        agy_family(Handback::Local).await;
    }

    #[tokio::test]
    async fn boot_retired_turn_hands_back_the_waiting_input_to_the_original_node_pg() {
        agy_family(Handback::Retired).await;
    }

    #[tokio::test]
    async fn refused_handback_keeps_login_wait_through_timeout_and_restart_pg() {
        agy_family(Handback::Interrupted).await;
    }

    #[tokio::test]
    async fn forwarded_handback_releases_only_after_commit_pg() {
        agy_family(Handback::Forwarded).await;
    }

    #[tokio::test]
    async fn remote_thread_login_wait_returns_once_with_parent_pg() {
        agy_family(Handback::Thread).await;
    }

    #[tokio::test]
    async fn cancel_and_move_transfers_only_the_proven_login_wait_once_pg() {
        agy_family(Handback::Mixed).await;
    }

    #[tokio::test]
    async fn logged_out_destination_keeps_the_original_agy_family_pg() {
        agy_family(Handback::LoggedOut).await;
    }

    #[tokio::test]
    async fn slow_login_check_leaves_time_for_the_move_pg() {
        agy_family(Handback::SlowLogin).await;
    }

    enum Handback {
        Local,
        Retired,
        Interrupted,
        Forwarded,
        Thread,
        Mixed,
        LoggedOut,
        SlowLogin,
    }

    async fn agy_family(mode: Handback) {
        use crate::services::session_host::thread_host::DIRECT_FOR_TEST;
        let interrupt = matches!(mode, Handback::Interrupted);
        let _runtime = RuntimeRoot::new();
        let db = TestPostgresDb::create().await;
        let migrated = db.connect_and_migrate().await;
        let pool = if matches!(mode, Handback::Forwarded) {
            let options = (*migrated.connect_options())
                .clone()
                .options([("lock_timeout", "25ms")]);
            let pool = sqlx::PgPool::connect_with(options).await.unwrap();
            migrated.close().await;
            pool
        } else {
            migrated
        };
        let provider = ProviderKind::Antigravity;
        let (parent, child) = (723410_u64, 723411_u64);
        let in_thread = matches!(mode, Handback::Thread);
        let destination = if in_thread { child } else { parent };
        let core = FakeCore::start(HerdrCore);
        let mut config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "cluster":{"enabled":true,"instance_id":NODE,"gateway_preferred_instance_id":NODE},
            "agents":[{"id":"one","name":"One","channels":{"antigravity":parent.to_string()}}],
            "agy_acp":{"enabled":true},
            "session_hosts":{"herdr_core":{
                "default_endpoint":"core",
                "endpoints":{"core":{"execution_node":NODE,"socket_path":core.socket()}}
            }},
            "tui_o":{"writer":{"channels":[parent]}}
        }))
        .unwrap();
        config.data.dir = _runtime.root.path().join("data");
        let (http, shared, _root) = runtime(&pool, &provider);
        let mut owner = test_support::owner(&parent.to_string());
        owner.provider = provider.as_str().into();
        owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
        let root = std::path::Path::new(&owner.runtime_root);
        chat::agy_delivery::record_custody_scan(root, [parent, child]);
        let bound = |channel: u64, node: &str| {
            let mut owner = owner.clone();
            owner.channel_id = channel.to_string();
            owner.logical_key = format!("fixture-{channel}");
            owner.owner_node = node.into();
            use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
            use crate::services::agy_acp::{
                lifecycle_tests::fake_launch, plan::RecordedStdio, relay::launch::RelayLaunch,
            };
            let plan = RecordedStdio {
                logical_channel: channel,
                core: None,
                owner: owner.clone(),
                identity: SessionIdentityKind::DiscordChannel,
                execution_nonce: Uuid::new_v4(),
            };
            let mut record = test_support::record(&owner, &plan.nonce(), HostedState::Bound);
            record.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
            let launch = RelayLaunch::prepare(
                &root.join("ar"),
                plan,
                &fake_launch(_runtime.root.path(), "uuid"),
                "idle".into(),
                std::path::Path::new("/bin/false"),
            )
            .unwrap();
            record.source_ref.initial_source = launch.cancel_source();
            record
        };
        test_support::insert_session(&pool, &bound(parent, NODE)).await;
        if matches!(mode, Handback::Local) {
            park_other_sessions(&pool, provider.as_str(), &[parent, child], NODE).await;
        }
        let mut pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: parent.into(),
            revision: 0,
            operation: Uuid::new_v4(),
            provider: provider.as_str().into(),
            updated_at: Instant::now(),
        };
        let mut waiting = None;
        for (here, next) in [(NODE, Some(B)), (B, None)] {
            let remote = here == B && in_thread;
            let worker = remote.then(|| runtime(&pool, &provider));
            let gateway = &shared;
            let shared = worker.as_ref().map_or(gateway, |w| &w.1).clone();
            let mut worker_config = config.clone();
            if remote {
                worker_config
                    .session_hosts
                    .herdr_core
                    .endpoints
                    .get_mut("core")
                    .unwrap()
                    .execution_node = B.into();
                worker_config.cluster.instance_id = Some(B.into());
            }
            config.cluster.instance_id = Some(here.into());
            crate::config_live_reload::install(config.clone());
            let _id = local(here);
            let _hosts = force_config_for_test(if remote { &worker_config } else { &config });
            let boot = BootChannels::validate(&config).unwrap();
            let thread = crate::domain::channel::ChannelInfo::thread_for_test(child, parent);
            assert!(boot.record_agy_thread(&thread));
            if interrupt {
                let sibling =
                    crate::domain::channel::ChannelInfo::thread_for_test(parent + 20, parent);
                assert!(boot.record_agy_thread(&sibling));
            }
            let _boot = force_boot(boot);
            if here == B {
                use crate::services::agy_acp::relay::steering_tests::enable;
                use crate::services::chat::recovery::boot::owner_execution;
                let enabled = enable();
                owner_execution::prepare(&provider, Some(&pool)).await;
                drop(enabled);
                for channel in [parent, child] {
                    let installed = boot_snapshot().unwrap().execution(channel);
                    let read = execution::read_observation(&pool, provider.as_str(), channel, B);
                    let expected = read.await.ok().flatten().unwrap();
                    let permit = installed
                        .expect("assigned agy channel must have an execution view")
                        .permit
                        .unwrap();
                    assert_eq!(permit.executor, B);
                    assert_eq!(permit.generation, expected.generation);
                    assert!(permit.gate().current().epoch().is_some());
                }
                use crate::services::cluster::intake_router_hook::owner_record::input_start::admit_source;
                use crate::services::tui_o::cutover::intake_route::input_writer;
                use crate::services::turn_orchestrator::test_support::queue_item;
                sqlx::query(
                    "INSERT INTO agents(id,name,provider) VALUES('custody-agent','fixture',$1)",
                )
                .bind(provider.as_str())
                .execute(&pool)
                .await
                .unwrap();
                let admit = async |message: u64| {
                    let mut payload = output::tests::payload(
                        &destination.to_string(),
                        &message.to_string(),
                        NODE,
                    );
                    payload.provider = provider.as_str().into();
                    let delivery = custody::stage(
                        &pool,
                        custody::StageRequest {
                            payload: &payload,
                            home_revision: i64::from(!in_thread),
                            wait_generation: Some(0),
                            grace_seconds: 0,
                        },
                    )
                    .await
                    .unwrap();
                    assert!(
                        custody::promote(
                            &pool,
                            delivery,
                            B,
                            Some((B, 0)),
                            custody::SwitchReadiness::Wait
                        )
                        .await
                        .unwrap()
                    );
                    let row = spawn(&pool, B, &payload.provider).await;
                    assert_eq!(row.id, delivery);
                    row
                };
                let mailbox = shared.mailbox(destination.into());
                if in_thread {
                    mailbox
                        .v2_ensure_channel(
                            &shared.queue_persistence_context(&provider),
                            child.into(),
                        )
                        .await
                        .unwrap();
                } else if !interrupt {
                    let old = admit(819).await;
                    let item = queue_item(parent, 819, 100, 1, &old.user_text);
                    mailbox
                        .v2_admit_ticket(item, "original-819".into())
                        .await
                        .unwrap();
                    assert!(outbox::mark_done(&pool, old.id, "worker").await.unwrap());
                    let cancelled = chat::queue::mailbox_cancel_queued_primary_message(
                        &shared,
                        &provider,
                        parent.into(),
                        MessageId::new(819),
                    )
                    .await;
                    assert_eq!(cancelled.removed.unwrap().message_id.get(), 819);
                }
                if remote {
                    let mut session = bound(child, B);
                    test_support::insert_session(&pool, &session).await;
                    drop(core.take_over_stored(&pool, &mut session, &[]).await);
                }
                let row = admit(820).await;
                if matches!(mode, Handback::Retired) {
                    use crate::db::dispatched_sessions::{
                        hosted_execution::{HostedCasOutcome, HostedObservation, retire_pg},
                        recorded_turn::BootTurn,
                    };
                    let mut host = bound(parent, NODE);
                    host.owner.owner_node = B.into();
                    host.direct = true;
                    host.location = None;
                    let stamp = host.expected.as_mut().unwrap();
                    stamp.root.pid = 2_000_000_000;
                    stamp.provider_process = stamp.root.clone();
                    let raw = test_support::wire(&host);
                    let id = sqlx::query_scalar(
                        "UPDATE sessions SET hosted_execution=$1, instance_id=$2
                        WHERE channel_id=$3 AND hosted_execution IS NULL RETURNING id",
                    )
                    .bind(&raw)
                    .bind(B)
                    .bind(parent.to_string())
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                    let selector = Uuid::new_v4().to_string();
                    let nonce = Uuid::new_v4().to_string();
                    let bind = host.bind_selector_pg(&pool, &selector, None, Some(&nonce), None);
                    assert!(bind.await.unwrap());
                    let seen = HostedObservation::for_test(id, Some(raw));
                    let retire = retire_pg(&pool, &seen, &host.owner, &host.execution_nonce);
                    assert_eq!(retire.await.unwrap(), HostedCasOutcome::Written);
                    let mut turns = BootTurn::local_pg(&pool, B, &provider, TOKEN)
                        .await
                        .unwrap();
                    turns.pop().unwrap().settle_pg(&pool).await.unwrap();
                    DIRECT_FOR_TEST.lock().unwrap().insert(parent);
                }
                let delivery = row.id;
                let _writer = ready_delivery_writer(&pool, &row).await;
                let item = queue_item(destination, 820, 100, 1, &row.user_text);
                mailbox
                    .v2_admit_ticket(item, "original-820".into())
                    .await
                    .unwrap();
                let input = chat::input::replay_admission::discord_input(
                    provider.as_str(),
                    destination,
                    820,
                    [],
                    &row.user_text,
                );
                let admission = admit_source(
                    &pool,
                    &input,
                    None,
                    Some((json!([TOKEN, 1, 1]), true)),
                    input_writer,
                );
                assert!(admission.await.unwrap().unwrap().local);
                use crate::services::session_host::thread_host::{Mode, begin_move, end_switch};
                use crate::services::tui_o::store::agy_delivery::TurnKey;
                use chat::actions::control::native::AFTER_CLEAR_CAPTURE;
                use chat::agy_delivery::{Projection, TurnLease, projection::AgyProjection};
                let turn = TurnLease {
                    key: TurnKey {
                        destination: destination.try_into().unwrap(),
                        id: 820_u64.try_into().unwrap(),
                        nonce: Uuid::new_v4(),
                    },
                    revision: 1_u64.try_into().unwrap(),
                };
                let login = async |data: &Arc<SharedData>| {
                    AgyProjection(data.clone())
                        .wait_for_login(turn, 0)
                        .await
                        .unwrap()
                };
                assert_eq!(login(&shared).await, Some(false));
                if in_thread {
                    use chat::queue::input_owner::drive::grant_stalled_for_tests as wake;
                    assert!(wake(mailbox.clone(), child).await.is_none());
                    let again = [login(&shared).await, login(gateway).await];
                    assert_eq!(again, [None, None], "a second login notice");
                    let original = output::Scope {
                        pool: pool.clone(),
                        provider: provider.as_str().into(),
                        execution: Some((NODE.into(), row.owner_generation.unwrap())),
                    };
                    let stamp = original.stamp();
                    let answer =
                        original.acquire_for_test(&row.channel_id, "answer", stamp.as_ref());
                    assert!(
                        answer.await.is_err(),
                        "the original node answered input 820"
                    );
                }
                if matches!(mode, Handback::Mixed) {
                    let extra = queue_item(parent, 821, 100, 2, "unconfirmed");
                    mailbox
                        .v2_admit_ticket(extra, "extra".into())
                        .await
                        .unwrap();
                    let io = turn_io(&http);
                    let idle = IdleClear(&io, &shared);
                    let refusal = move_node::apply(idle, &pick, None, false, &mut false)
                        .await
                        .unwrap_err();
                    let offered = refusal.downcast::<IdleBlock>().unwrap().waiting.unwrap();
                    assert_eq!(
                        (offered.message, offered.position, offered.count),
                        (821, 2, 2)
                    );
                    pick.operation = Uuid::new_v4();
                    move_node::cancel(idle, &pick, &offered).await.unwrap();
                    let kept = chat::queue::waiting_inputs::list_waiting_inputs(&mailbox)
                        .await
                        .unwrap();
                    assert_eq!(
                        kept.into_iter()
                            .map(|row| row.message_id)
                            .collect::<Vec<_>>(),
                        [820]
                    );
                }
                if interrupt {
                    let io = turn_io(&http);
                    let idle = IdleClear(&io, &shared);
                    let switch =
                        async || move_node::apply(idle, &pick, None, false, &mut false).await;
                    begin_move(child, HerdrCore, None, Some(Mode::Stream));
                    for blocked in [parent, child] {
                        let lease = shared.delivery_lease(blocked.into());
                        let token = lease.acquire(Duration::from_secs(60)).unwrap();
                        let error = switch().await.unwrap_err();
                        lease.release(token);
                        let at = error.downcast_ref::<IdleBlock>().unwrap();
                        assert_eq!((at.channel, at.reason.as_str()), (blocked, "custody"));
                        assert!(
                            !cleanup::advance_pending(&pool, provider.as_str())
                                .await
                                .unwrap(),
                            "old worker can reclaim the waiting input"
                        );
                        assert!(mailbox.snapshot().await.holds_input());
                    }
                    end_switch(child, false);
                    let (arrived, capture) = tokio::sync::oneshot::channel();
                    let stall = async move {
                        arrived.send(()).unwrap();
                        std::future::pending().await
                    };
                    {
                        let moving = AFTER_CLEAR_CAPTURE
                            .scope(std::cell::Cell::new(Some(Box::pin(stall))), switch());
                        tokio::pin!(moving);
                        tokio::select! {
                            done = &mut moving => panic!("move ended before capture: {done:?}"),
                            ready = capture => ready.unwrap(),
                        }
                        assert!(tokio::time::timeout(Duration::ZERO, moving).await.is_err());
                    }
                    assert!(
                        !cleanup::advance_pending(&pool, provider.as_str())
                            .await
                            .unwrap()
                    );
                    let (_, restarted, _store) = runtime(&pool, &provider);
                    let restored = restarted.mailbox(parent.into());
                    let persistence = restarted.queue_persistence_context(&provider);
                    restored
                        .v2_ensure_channel(&persistence, parent.into())
                        .await
                        .unwrap();
                    assert!(restored.snapshot().await.holds_input());
                    use chat::queue::input_owner::drive::grant_stalled_for_tests as wake;
                    assert!(wake(restored.clone(), parent).await.is_none());
                    restored
                        .v2_admit_ticket(
                            queue_item(parent, 821, 100, 2, "next"),
                            "original-821".into(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(wake(restored, parent).await.unwrap().1.message_id, 820);
                    assert_eq!(
                        login(&restarted).await,
                        Some(true),
                        "must not post another login notice"
                    );
                    pool.close().await;
                    db.drop().await;
                    return;
                }
                if matches!(mode, Handback::Forwarded) {
                    let _rest = adk_chat::services::chat::state::test_rest::install(http.clone());
                    forwarded_handback(config.clone(), &shared, &pick, child, delivery).await;
                    pool.close().await;
                    db.drop().await;
                    return;
                }
                waiting = Some(delivery);
            }
            let mut cleared = false;
            if here == NODE {
                drop(
                    core.take_over_stored(&pool, &mut bound(parent, NODE), &[])
                        .await,
                );
                core.world().refuse_destroy = true;
                let io = turn_io(&http);
                let refused =
                    move_node::apply(IdleClear(&io, &shared), &pick, next, false, &mut cleared);
                assert!(refused.await.is_err());
                core.world().refuse_destroy = false;
                let report = chat::actions::control::clear_channel_session_state(
                    turn_io(&http),
                    &shared,
                    &provider,
                    parent.into(),
                    "/clear",
                );
                let report = report.await.unwrap();
                assert!(report.confirmed(), "{report:?}");
                drop(
                    core.take_over_stored(&pool, &mut bound(parent, NODE), &[])
                        .await,
                );
            }
            if matches!(mode, Handback::LoggedOut | Handback::SlowLogin) {
                use crate::services::session_forwarding::loopback_seam;
                use axum::{Json, Router};
                let idle = IdleClear(&turn_io(&http), &shared);
                let mut cleared = false;
                let slow = matches!(mode, Handback::SlowLogin);
                let attempt = async |reply: serde_json::Value, cleared: &mut bool| {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let address = listener.local_addr().unwrap();
                    let _allow = loopback_seam::allow_loopback_for_test(address);
                    let mut sender = config.clone();
                    peer(&mut sender, &pool, B, &format!("http://{address}")).await;
                    crate::config_live_reload::install(sender);
                    let respond = async move |Json(request): Json<serde_json::Value>| {
                        assert_eq!(request["provider"], "antigravity");
                        assert_eq!(request["idle_family"], json!([]));
                        if slow {
                            tokio::time::pause();
                            tokio::time::advance(Duration::from_secs(8)).await;
                            tokio::time::resume();
                        }
                        Json(reply)
                    };
                    let app = Router::new().fallback(respond);
                    tokio::select! {
                        done = move_node::apply(idle, &pick, next, false, cleared) => done,
                        error = axum::serve(listener, app) => panic!("{error:?}"),
                    }
                };
                let result = attempt(json!({"logged_in":false}), &mut cleared).await;
                if slow {
                    assert!(matches!(result, Ok(WriteOutcome::Applied(_))), "{result:?}");
                } else {
                    let at = result.unwrap_err().downcast::<IdleBlock>().unwrap();
                    assert_eq!(at.reason, "login_required");
                    assert!(!cleared && core.world().sessions.iter().any(|s| s.live));
                    let home = channel_node_override(&pool, &provider, child.into()).await;
                    assert!(home.unwrap().is_none());
                    let legacy = attempt(json!({}), &mut cleared).await;
                    assert!(matches!(legacy, Ok(WriteOutcome::Applied(_))), "{legacy:?}");
                }
                pool.close().await;
                db.drop().await;
                return;
            }
            let io = turn_io(&http);
            let idle = IdleClear(&io, gateway);
            let result = if remote {
                use crate::services::session_forwarding::loopback_seam;
                use axum::{Extension, Router, extract::ConnectInfo};
                let _rest = adk_chat::services::chat::state::test_rest::install(http.clone());
                let app = {
                    use axum::{
                        extract::Request,
                        middleware::{Next, from_fn},
                    };
                    assert!(!gateway.mailbox(child.into()).snapshot().await.holds_input());
                    let peer = "100.64.0.5:1234".parse::<std::net::SocketAddr>().unwrap();
                    let app = receiver(worker_config.clone(), &shared, parent).await;
                    let receive = move |request: Request, next: Next| {
                        let worker_config = worker_config.clone();
                        async move {
                            let _worker = force_config_for_test(&worker_config);
                            next.run(request).await
                        }
                    };
                    Router::new()
                        .nest("/api", app)
                        .layer(from_fn(receive))
                        .layer(Extension(ConnectInfo(peer)))
                };
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let _allow = loopback_seam::allow_loopback_for_test(address);
                let mut sender = config.clone();
                sender.cluster.instance_id = Some(NODE.into());
                peer(&mut sender, &pool, B, &format!("http://{address}")).await;
                let _node = local(NODE);
                let _sender = force_config_for_test(&sender);
                crate::config_live_reload::install(sender);
                tokio::select! {
                    done = move_node::apply(idle, &pick, next, false, &mut cleared) => done,
                    error = axum::serve(listener, app) => panic!("{error:?}"),
                }
            } else {
                move_node::apply(idle, &pick, next, false, &mut cleared).await
            };
            if here == B && matches!(mode, Handback::Retired) {
                DIRECT_FOR_TEST.lock().unwrap().remove(&parent);
            }
            assert!(
                matches!(result, Ok(WriteOutcome::Applied(_))),
                "{result:?}, cleared={cleared}"
            );
            assert!(core.world().sessions.iter().all(|session| !session.live));
            if matches!(mode, Handback::Local) {
                assert_parked(&pool, NODE, 4).await;
            }
            if remote {
                let gate = shared.dispatch.admission_gate(parent);
                let _released = tokio::time::timeout(Duration::from_secs(2), gate.read())
                    .await
                    .unwrap();
            }
            assert!(
                !shared
                    .mailbox(destination.into())
                    .snapshot()
                    .await
                    .holds_input()
            );
            assert_eq!(
                channel_node_override(&pool, &provider, child.into())
                    .await
                    .unwrap()
                    .as_deref(),
                next
            );
            for channel in [parent, child] {
                let id = OwnerIdentity::new(&pick.provider, &channel.to_string());
                let mut tx = pool.begin().await.unwrap();
                let owner = crate::services::cluster::intake_router_hook::owner_record::read_latest_owner_in_tx(&mut tx, &id).await.unwrap().unwrap();
                assert_eq!(owner.owner_instance_id, next.unwrap_or(NODE));
            }
            pick.revision += 1;
            pick.operation = Uuid::new_v4();
        }
        config.cluster.instance_id = Some(NODE.into());
        crate::config_live_reload::install(config.clone());
        let _local = local(NODE);
        let _hosts = force_config_for_test(&config);
        let boot = BootChannels::validate(&config).unwrap();
        if in_thread {
            assert!(
                boot.record_agy_thread(&crate::domain::channel::ChannelInfo::thread_for_test(
                    child, parent
                ))
            );
        }
        let _boot = force_boot(boot);
        let delivery = waiting.unwrap();
        let resume = || {
            custody::promote(
                &pool,
                delivery,
                NODE,
                Some((NODE, 1)),
                custody::SwitchReadiness::Wait,
            )
        };
        assert!(!resume().await.unwrap());
        let now = chrono::Utc::now().timestamp_millis();
        let name = provider.as_str();
        let caps = json!({
            "intake_worker":{"enabled":true,"providers":[name],"features":["execution_requirements_v1","preserve_on_cancel_v1"]},
            "intake_poller":{(name):now},"routing_owner":{"control":[name],"rest":[name]},
            "execution_readiness":{"schema":1,"boot_id":"fixture","observed_at_ms":now,"expires_at_ms":now+120000,
                "os":"macos","arch":"aarch64","runtime_profile":"worker","release":{},
                "providers":{(name):{"cli_usable":true,"credential_profiles":{"default":true},
                    "authentication_verified":false,"quota_verified":false}},
                "tools":{},"repositories":{},"backends":["process"],"disk_free_bytes":null}
        });
        use crate::services::cluster::node_registry::force_kill::Authority;
        Authority::register_for_test(&pool, NODE, false, caps).await;
        assert!(resume().await.unwrap());
        let scope = answer(&shared, NODE, delivery, || {}).await;
        let channel = destination.to_string();
        let origin = output::source_origin(Some(&pool), name, &channel, "820", None);
        let reply = origin.await.unwrap().unwrap().seal("answer");
        let send = scope.acquire_for_test(&channel, "answer", Some(&reply));
        drop(send.await.unwrap());
        assert!(!resume().await.unwrap());
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn windows_handback_preserves_parent_until_unsent_thread_retires_pg() {
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::services::agy_acp::{
            lifecycle_tests::fake_launch, plan::RecordedStdio, relay::launch::RelayLaunch,
        };
        use crate::services::turn_orchestrator::native_settlement::IdleFailure;
        use chat::actions::control::clear_idle_direct;
        let runtime_root = RuntimeRoot::new();
        let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[]);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (_http, shared, _root) = runtime(&pool, &ProviderKind::Antigravity);
        let (parent, child) = (723412_u64, 723413_u64);
        let provider = shared.provider.as_str();
        sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,raw_provider_session_id)
            VALUES ($1,$2,'disconnected','discord_channel',$3,$4,'parent-history')")
            .bind(format!("{provider}/{TOKEN}/{NODE}:parent")).bind(provider).bind(TOKEN).bind(parent.to_string())
            .execute(&pool).await.unwrap();
        let root = crate::config::runtime_root().unwrap();
        let mut owner = test_support::owner(&child.to_string());
        owner.provider = provider.into();
        owner.owner_node = NODE.into();
        owner.runtime_root = root.display().to_string();
        let plan = RecordedStdio {
            logical_channel: child,
            core: None,
            owner: owner.clone(),
            identity: SessionIdentityKind::DiscordChannel,
            execution_nonce: Uuid::new_v4(),
        };
        let mut pending = test_support::pending(&owner, &plan.nonce());
        let launch = RelayLaunch::prepare(
            &root.join("ar"),
            plan,
            &fake_launch(runtime_root.root.path(), "uuid"),
            "fixture".into(),
            std::path::Path::new("/bin/false"),
        )
        .unwrap();
        pending.launch = None;
        pending.direct = true;
        pending.source_ref.initial_source = launch.cancel_source();
        test_support::insert_session(&pool, &pending).await;
        let family = [parent, child];
        let handback = || clear_idle_direct(&shared, &family, "owner");
        let blocked = handback().await;
        let history = async || {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT raw_provider_session_id FROM sessions WHERE channel_id=$1",
            )
            .bind(parent.to_string())
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let preserved = history().await;
        crate::services::hosted_launch::retire_own_pending(
            &pool,
            &owner,
            &pending.execution_nonce,
            None,
        )
        .await
        .unwrap();
        let retried = handback().await;
        let cleared = history().await;
        pool.close().await;
        db.drop().await;
        assert_eq!(preserved.as_deref(), Some("parent-history"));
        assert!(matches!(blocked, Err(IdleFailure::Blocked(at)) if at.channel == child));
        assert!(retried.is_ok(), "an unsent thread blocked handback");
        assert_eq!(cleared, None);
    }

    use Scenario::*;

    enum Scenario {
        RoundTrip,
        Rollback,
        Retained,
        Waiting,
        Exited,
        TextClear,
    }

    async fn exercise(
        kind: HostKind,
        provider: ProviderKind,
        parent: u64,
        child: Option<u64>,
        scenario: Scenario,
    ) {
        let channel = child.unwrap_or(parent);
        let mut rig = Rig::open(kind, provider.clone(), channel, child.map(|_| parent)).await;
        let _id = local(NODE);
        let other = FakeCore::start(kind);
        other.world().pid = Some(std::process::id());
        let mut config = boot_config(
            (NODE, &parent.to_string(), &provider),
            kind,
            &[rig.core(kind)],
        );
        config.cluster.enabled = true;
        config.cluster.gateway_preferred_instance_id = Some(NODE.into());
        config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
        let hosts = &mut config.session_hosts;
        let cores = if kind == Rex {
            &mut hosts.rex
        } else {
            &mut hosts.herdr_core
        };
        cores.endpoints.insert(
            "other".into(),
            CoreConfig {
                execution_node: B.into(),
                socket_path: other.socket(),
            },
        );
        let boot = |config: &crate::config::Config| {
            let boot = BootChannels::validate(config).unwrap();
            if let Some(child) = child {
                let guild = crate::domain::channel::ChannelInfo::thread_for_test(child, parent);
                let handoff = if provider == Codex {
                    RuntimeHandoffKind::CodexTui
                } else {
                    RuntimeHandoffKind::ClaudeTui
                };
                let surface = VerifiedSurface::from_discord_for_test(&guild, handoff).unwrap();
                assert!(boot.resolve_child_for_test(child, surface));
            }
            (force_config_for_test(config), force_boot(boot))
        };
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        config.runtime.session_terminate_enabled = Some(true);
        crate::config_live_reload::install(config.clone());
        let _a = boot(&config);
        let (http, shared, _root) = runtime(&rig.pool, &provider);
        sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','fixture',$1)")
            .bind(provider.as_str())
            .execute(&rig.pool)
            .await
            .unwrap();
        let post = async |pool: &sqlx::PgPool, node: &str, message: &str| {
            let mut payload = output::tests::payload(&channel.to_string(), message, NODE);
            payload.provider = provider.as_str().into();
            let revision = if node == B { 1 } else { 2 };
            let generation = revision - 1;
            let delivery = custody::stage(
                pool,
                custody::StageRequest {
                    payload: &payload,
                    home_revision: if child.is_some() { 0 } else { revision },
                    wait_generation: Some(generation),
                    grace_seconds: 0,
                },
            )
            .await
            .unwrap();
            let owner = Some((node, generation));
            let ready = custody::SwitchReadiness::Wait;
            let promoted = custody::promote(pool, delivery, node, owner, ready).await;
            assert!(promoted.unwrap());
            delivery
        };
        let mut pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: parent.into(),
            revision: 0,
            operation: Uuid::new_v4(),
            provider: provider.as_str().into(),
            updated_at: Instant::now(),
        };
        let refused = async |shared: &Arc<SharedData>, pick: &NodePickerPending| {
            let sql = "SELECT channel_id, clear_generation FROM channel_session_clear_boundaries
                WHERE clear_generation > 0 ORDER BY 1,2";
            let boundaries = || sqlx::query_as::<_, (String, i64)>(sql).fetch_all(&rig.pool);
            let before = boundaries().await.unwrap();
            let mut cleared = false;
            let error = move_node::apply(
                IdleClear(&turn_io(&http), shared),
                pick,
                Some(B),
                false,
                &mut cleared,
            )
            .await
            .unwrap_err();
            assert!(!cleared);
            assert_eq!(boundaries().await.unwrap(), before);
            let id = OwnerIdentity::new(&pick.provider, &parent.to_string());
            assert!(homes::read(&rig.pool, &id).await.unwrap().is_none());
            error
                .downcast_ref::<IdleBlock>()
                .map(|at| (at.channel, move_node::message(&at.reason)))
        };
        if provider == Codex {
            let mut agy = chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                rig.pool.clone(),
            ));
            Arc::get_mut(&mut agy).unwrap().provider = ProviderKind::Antigravity;
            let pick = NodePickerPending {
                provider: agy.provider.as_str().into(),
                ..pick.clone()
            };
            refused(&agy, &pick).await;
        }
        let unknown = parent + 300;
        assert!(record_discord_channel_read(unknown, Err("unavailable".into())).is_err());
        let while_answering = async |channel: u64| {
            assert!(
                chat::mailbox_try_start_turn(
                    &shared,
                    channel.into(),
                    Arc::new(chat::CancelToken::new()),
                    pick.owner,
                    88.into()
                )
                .await
            );
            let blocked = refused(&shared, &pick).await;
            shared
                .mailbox(channel.into())
                .finish_turn(shared.queue_persistence_context(&provider))
                .await;
            blocked
        };
        let answering = "지금 답이 끝난 뒤에 다시 골라 주세요.";
        assert_eq!(while_answering(parent).await, Some((parent, answering)));
        while_answering(unknown).await;
        let opening = matches!(scenario, Waiting | Exited | TextClear);
        let prompt = rig.prompt;
        if opening {
            rig.prompt = "";
        }
        rig.answers();
        assert_eq!(rig.turn(), Ok(()));
        let first = rig.record();
        if matches!(scenario, TextClear) {
            use chat::actions::{ClearCommand, SESSION_CLEARED_RESPONSE};
            let clear = async || {
                ClearCommand::Text(1)
                    .run(
                        &turn_io(&http),
                        &shared,
                        &provider,
                        channel.into(),
                        pick.owner,
                    )
                    .await
                    .unwrap()
            };
            config.runtime.session_terminate_enabled = Some(false);
            crate::config_live_reload::install(config.clone());
            let refused = clear().await;
            assert!(!refused.reply().contains(SESSION_CLEARED_RESPONSE));
            assert!(rig.core(kind).world().sessions[0].live);
            config.runtime.session_terminate_enabled = Some(true);
            crate::config_live_reload::install(config.clone());
            let report = clear().await;
            assert!(report.reply().contains(SESSION_CLEARED_RESPONSE));
            assert!(report.confirmed(), "{}", report.reply());
            assert!(!rig.core(kind).world().sessions[0].live);
            rig.prompt = prompt;
            assert_eq!(rig.turn(), Ok(()));
            assert_ne!(first.execution_nonce, rig.record().execution_nonce);
            return;
        }
        if opening {
            use crate::services::hosted_launch::clear_epoch::Launching;
            let launching = Launching::for_launch(&first.owner).unwrap();
            let switching = "대화를 시작하거나 끝내는 중이에요. 잠시 뒤에 다시 골라 주세요.";
            assert_eq!(refused(&shared, &pick).await, Some((channel, switching)));
            drop(launching);
            assert_eq!(while_answering(parent).await, Some((parent, answering)));
        }
        if child.is_some() {
            let before = detached_rows(&rig.pool, [parent, channel]).await;
            assert_eq!(while_answering(parent).await, Some((parent, answering)));
            assert_eq!(detached_rows(&rig.pool, [parent, channel]).await, before);
            assert!(rig.core(kind).world().sessions[0].live);
        }
        if matches!(scenario, Retained) {
            use crate::services::turn_orchestrator::{
                queued_head::v2_types::StartFailureKind, test_support::queue_item,
            };
            use chat::queue::input_owner::notice::drain_synchronously_for_tests;
            let ctx = shared.queue_persistence_context(&provider);
            let mailbox = shared.mailbox(channel.into());
            mailbox
                .v2_ensure_channel(&ctx, channel.into())
                .await
                .unwrap();
            let item = queue_item(channel, 77001, 7, 1, "unsent");
            let incoming = mailbox.clone();
            let arrival = async move {
                incoming
                    .v2_admit_ticket(item, "unsent".to_owned())
                    .await
                    .unwrap();
            };
            let blocked = chat::actions::control::native::AFTER_CLEAR_CAPTURE
                .scope(
                    std::cell::Cell::new(Some(Box::pin(arrival))),
                    refused(&shared, &pick),
                )
                .await;
            let queued =
                "아직 답하지 않은 글이 있어요. 답이 끝나거나 글을 취소한 뒤에 다시 골라 주세요.";
            assert_eq!(blocked, Some((channel, queued)));
            mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.grant_front(&front)?;
                    owner
                        .claim_turn(front.1.message_id, &front)
                        .ok_or("no claim")?;
                    let kind = StartFailureKind::HostedUnconfigured;
                    owner.start_failed(
                        &front,
                        owner.claim_number(),
                        std::slice::from_ref(&front.1),
                        kind,
                        "hosted_session_unconfigured",
                    )
                })
                .await
                .unwrap();
            assert_eq!(refused(&shared, &pick).await, Some((channel, queued)));
            let notices =
                drain_synchronously_for_tests(&rig.pool, &mailbox, provider.as_str(), channel)
                    .await;
            assert_eq!(notices, Ok(1));
        }
        if opening || matches!(scenario, Retained) {
            if matches!(scenario, Exited) {
                rig.core(kind).world().sessions[0].end(None);
            }
            let mut cleared = false;
            let moved = move_node::apply(
                IdleClear(&turn_io(&http), &shared),
                &pick,
                Some(B),
                false,
                &mut cleared,
            )
            .await;
            assert!(matches!(moved.unwrap(), WriteOutcome::Applied(_)));
            assert!(!rig.core(kind).world().sessions[0].live);
            for id in [parent, channel] {
                placement(&rig.pool, &pick, id, B).await;
            }
            return;
        }
        let stale = crate::services::tui_o::store::Initialized {
            channel: parent + 100,
            policy_parent: Some(parent + 200),
            initial_binding_seq: None,
            sources: Vec::new(),
            initial_anchor: 0,
            build_digest: "fixture".into(),
            at: chrono::Utc::now(),
        };
        {
            let _conflict = boot(&config);
            register_thread(parent, stale.channel);
            boot_snapshot().unwrap().record_child_fixture(&stale);
            refused(&shared, &pick).await;
        }
        boot_snapshot().unwrap().record_child_fixture(&stale);
        let threads @ [legacy, bound] = [parent + 500, parent + 501];
        attach_legacy(&rig.pool, &pick.provider, parent, legacy).await;
        assert_eq!(refused(&shared, &pick).await.unwrap().0, legacy);
        retire_legacy(&rig.pool, &pick.provider, legacy).await;
        let mut owner = test_support::owner(&bound.to_string());
        owner.provider = pick.provider.clone();
        register_thread(parent, bound);
        let mut tx = rig.pool.begin().await.unwrap();
        external::register(&mut tx, &owner, "bound", "/", "native", async { Ok(()) })
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(refused(&shared, &pick).await.unwrap().0, bound);
        let id = bound.to_string();
        external::request_release(&rig.pool, &id).await.unwrap();
        let id = OwnerIdentity::new(&pick.provider, &id);
        assert!(
            plan::release_thread(&rig.pool, id, "detached")
                .await
                .unwrap()
        );
        let detached = detached_rows(&rig.pool, threads).await;
        assert_eq!(detached.len(), 4);
        let busy = parent + 20;
        if child.is_some() {
            register_thread(parent, busy);
            acquire(&rig.pool, busy, NODE).await;
            assert!(
                chat::mailbox_try_start_turn(
                    &shared,
                    busy.into(),
                    Arc::new(chat::CancelToken::new()),
                    pick.owner,
                    89.into()
                )
                .await
            );
        }
        let parked = parent + 600;
        if matches!(scenario, RoundTrip) {
            register_thread(parent, parked);
            park_other_sessions(&rig.pool, &pick.provider, &[parent, parked], "third").await;
        }
        let gate = shared.dispatch.admission_gate(channel);
        let scope;
        {
            let mut cleared = false;
            let outbound = pick.clone();
            let io = turn_io(&http);
            let moving = move_node::apply(
                IdleClear(&io, &shared),
                &outbound,
                Some(B),
                false,
                &mut cleared,
            );
            tokio::pin!(moving);
            assert!(futures::poll!(&mut moving).is_pending());
            let incoming = gate.read_owned();
            tokio::pin!(incoming);
            assert!(futures::poll!(&mut incoming).is_pending());
            assert!(matches!(moving.await.unwrap(), WriteOutcome::Applied(_)));
            let admitted = incoming.await;
            placement(&rig.pool, &pick, channel, B).await;
            if matches!(scenario, RoundTrip) {
                assert_parked(&rig.pool, "third", 4).await;
            }
            if child.is_some() {
                let owner: String = sqlx::query_scalar("SELECT owner_instance_id FROM intake_session_owners WHERE raw_channel_id=$1 AND status='active'")
                    .bind(busy.to_string()).fetch_one(&rig.pool).await.unwrap();
                assert_eq!(owner, NODE);
                assert!(shared.has_active_recorded_mailbox(busy).await.unwrap());
                shared
                    .mailbox(busy.into())
                    .finish_turn(shared.queue_persistence_context(&provider))
                    .await;
            }
            let owners = shared.restart.native_channel_owners.get().unwrap();
            let name = &first.owner.logical_key;
            assert_eq!(read_host_kind_marker(name), HostKindMarker::Absent);
            std::fs::write(session_temp_path(name, "host_kind"), kind.as_str()).unwrap();
            owners.restore_detached(&rig.pool).await;
            assert_eq!(read_host_kind_marker(name), HostKindMarker::Absent);
            let delivery = post(&rig.pool, B, "811").await;
            config.cluster.instance_id = Some(B.into());
            let _b = boot(&config);
            if matches!(scenario, RoundTrip) {
                register_thread(parent, parked);
            }
            let _id = local(B);
            execution::read_observation(&rig.pool, &pick.provider, channel, B)
                .await
                .map_err(|e| e.reason)
                .unwrap()
                .unwrap();
            rig.on_local_node();
            rig.answers_on(&other);
            scope = answer(&shared, B, delivery, || assert_eq!(rig.turn(), Ok(()))).await;
            let (_registry, worker) =
                chat::status::owner_runtime_for_tests::registered(provider.as_str()).await;
            worker.settings.write().await.allowed_channel_ids = vec![parent];
            let fresh = parent + 400;
            register_thread(parent, fresh);
            for destination in [channel, fresh] {
                chat::status::resolve_intake_worker_runtime(&worker, destination.into())
                    .await
                    .unwrap();
            }
            let second = rig.record();
            assert_eq!(second.owner.owner_node, B);
            assert_ne!(second.execution_nonce, first.execution_nonce);
            owners.restore_detached(&rig.pool).await;
            assert_eq!(read_host_kind_marker(name), HostKindMarker::Known(kind));
            assert_eq!(other.world().sessions.len(), 1);
            assert_eq!(other.world().sessions[0].typed.len(), 1);
            let refreshed = execution::read_observation(&rig.pool, &pick.provider, channel, B)
                .await
                .map_err(|e| e.reason)
                .expect("새 세션이 열린 뒤에도 실행 권한을 읽어야 한다")
                .expect("선택한 채널의 권한");
            assert!(
                matches!(&refreshed.session_ref, execution::SessionRef::Bound(record) if **record == second)
            );
            assert!(!rig.core(kind).world().sessions[0].live);
            drop(admitted);
            pick.revision = 1;
            pick.operation = Uuid::new_v4();
            if matches!(scenario, Rollback) {
                sqlx::query("ALTER TABLE channel_home_preferences ADD CONSTRAINT reject_return CHECK(home_instance_id <> 'test-node')").execute(&rig.pool).await.unwrap();
            }
            let mut cleared = false;
            let result = move_node::apply(
                IdleClear(&turn_io(&http), &shared),
                &pick,
                Some(NODE),
                false,
                &mut cleared,
            )
            .await;
            assert!(cleared);
            if matches!(scenario, Rollback) {
                assert!(result.is_err());
                placement(&rig.pool, &pick, channel, B).await;
                assert_eq!(rig.record().owner.owner_node, B);
                return;
            }
            assert!(matches!(result.unwrap(), WriteOutcome::Applied(_)));
        }
        placement(&rig.pool, &pick, channel, NODE).await;
        assert_parked(&rig.pool, "third", 4).await;
        let raw = channel.to_string();
        let stamp = scope.stamp();
        let stale = scope.acquire_for_test(&raw, "answer", stamp.as_ref());
        assert!(matches!(
            stale.await,
            Err(output::AcquireError::Withheld(_))
        ));
        execution::read_observation(&rig.pool, &pick.provider, channel, NODE)
            .await
            .map_err(|e| e.reason)
            .unwrap()
            .unwrap();
        rig.on_local_node();
        let delivery = post(&rig.pool, NODE, "812").await;
        answer(&shared, NODE, delivery, || assert_eq!(rig.turn(), Ok(()))).await;
        assert_eq!(rig.record().owner.owner_node, NODE);
        assert_eq!(detached_rows(&rig.pool, threads).await, detached);
        let world = rig.core(kind).world();
        assert_eq!(
            world
                .sessions
                .iter()
                .map(|s| (s.live, s.typed.len()))
                .collect::<Vec<_>>(),
            [(false, 1), (true, 1)]
        );
        assert!(!other.world().sessions[0].live);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_open_thread_waiting_for_its_first_message_can_move_or_clear_pg() {
        for (host, provider, parent, scenario) in [
            (HerdrCore, Codex, 7930890, Waiting),
            (Rex, Codex, 7930892, Exited),
            (HerdrCore, Codex, 7930894, TextClear),
            (Rex, Claude, 7930896, Waiting),
        ] {
            Box::pin(exercise(host, provider, parent, Some(parent + 1), scenario)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settled_start_failure_allows_parent_and_thread_to_move_pg() {
        exercise(HerdrCore, Codex, 7930870, Some(7930871), Retained).await;
        exercise(Rex, Codex, 7930880, Some(7930881), Retained).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn codex_input_waits_for_selection_and_failed_return_keeps_custody_pg() {
        exercise(Rex, Codex, 7930702, None, Rollback).await;
        exercise(Rex, Codex, 7930720, None, RoundTrip).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn busy_child_stays_while_idle_sibling_reopens_at_inherited_home_pg() {
        exercise(HerdrCore, Claude, 7930703, Some(7930704), RoundTrip).await;
    }

    #[tokio::test]
    async fn registered_external_thread_blocks_parent_movement_before_discovery_pg() {
        use crate::services::chat::runtime_store::channel_prefs::settle_move;
        use crate::services::session_host::surface_policy::{Relation, relation};
        use chat::{external_sessions, terminal::relay_e2e::discord_mock};
        let (parent, child, other, foreign) = (7930731_u64, 7930732_u64, 7930733_u64, 7930734_u64);
        let deleted = 7930735_u64;
        let _root = RuntimeRoot::new();
        let _id = local(NODE);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut config = boot_config((NODE, &parent.to_string(), &Claude), HerdrCore, &[]);
        config.agents.push(serde_json::from_value(json!({"id":"other", "name":"Other", "channels":{"claude":{"id":other.to_string(),"runtime":"tui"}}})).unwrap());
        config.tui_o =
            serde_json::from_value(json!({"writer":{"channels":[parent,other]}})).unwrap();
        let _hosts = force_config_for_test(&config);
        let _boot = force_boot(BootChannels::validate(&config).unwrap());
        acquire(&pool, parent, NODE).await;
        acquire(&pool, other, B).await;
        for (id, token, key) in [
            (child, TOKEN.to_string(), "bound"),
            (foreign, format!("{TOKEN}_other"), "foreign-bound"),
            (deleted, TOKEN.to_string(), "deleted-bound"),
        ] {
            let mut owner = test_support::owner(&id.to_string());
            owner.discord_token_hash = token;
            let mut tx = pool.begin().await.unwrap();
            external::register(&mut tx, &owner, key, "/", key, async { Ok(()) })
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
        }
        let payload = json!({"id":child.to_string(),"guild_id":"1","parent_id":parent.to_string(),"type":11,"name":"thread","position":0,"permission_overwrites":[]});
        let reply = payload.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let (status, body) = if uri.path().ends_with(&deleted.to_string()) {
                (404, json!({"code":10003,"message":"Unknown Channel"}))
            } else {
                (200, reply.clone())
            };
            let status = axum::http::StatusCode::from_u16(status).unwrap();
            async move { (status, axum::Json(body)) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Arc::new(
            serenity::HttpBuilder::new("fixture")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (unused_http, shared, _runtime) = runtime(&pool, &Claude);
        assert_eq!(relation(child), Relation::NotChild);
        let idle = IdleClear(&turn_io(&http), &shared);
        let error = move_node::verify_family(idle, &[parent], NODE)
            .await
            .err()
            .unwrap();
        assert_eq!(
            error
                .downcast_ref::<IdleBlock>()
                .map(|blocked| blocked.channel),
            Some(child)
        );
        assert!(move_node::verify_family(idle, &[other], B).await.is_ok());
        chat::session_runtime::remember_thread_parent_for_tests(deleted.into(), other.into());
        let error = move_node::verify_family(idle, &[other], B)
            .await
            .err()
            .unwrap();
        assert_eq!(
            error
                .downcast_ref::<IdleBlock>()
                .map(|blocked| blocked.channel),
            Some(deleted)
        );
        let pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: parent.into(),
            revision: 0,
            operation: Uuid::new_v4(),
            provider: Claude.as_str().into(),
            updated_at: Instant::now(),
        };
        let refused = async || {
            let mut cleared = false;
            let error = move_node::apply(idle, &pick, Some(B), false, &mut cleared)
                .await
                .unwrap_err();
            assert!(!cleared);
            let blocked = error.downcast_ref::<IdleBlock>().unwrap();
            assert_eq!(blocked.channel, child);
            move_node::message(&blocked.reason)
        };
        let registered = refused().await;
        assert!(registered.contains("agentdesk unbind"));
        settle_move(&pool, child, Some(HerdrCore.as_str()))
            .await
            .unwrap();
        assert_eq!(refused().await, registered);
        let read: serenity::Channel = serde_json::from_value(payload).unwrap();
        let read =
            crate::services::chat::outbound::channel::channel_read(&read).checked(child.into());
        assert!(record_discord_channel_read(child, read).unwrap());
        assert_eq!(relation(child), Relation::Child { parent });
        let error =
            move_node::verify_family(IdleClear(&turn_io(&unused_http), &shared), &[parent], NODE)
                .await
                .err()
                .unwrap();
        assert_eq!(
            error
                .downcast_ref::<IdleBlock>()
                .map(|blocked| blocked.channel),
            Some(child)
        );
        let api = discord_mock::DiscordMockState::new();
        let (proxy, gateway, socket) = discord_mock::start(api.clone()).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        assert!(
            shared
                .http
                .gateway
                .set(crate::services::chat::outbound::bot_http::connection(ctx))
                .is_ok()
        );
        let mailbox = shared.mailbox(child.into());
        let cancel = Arc::new(chat::CancelToken::new());
        assert!(mailbox.try_start_turn(cancel, pick.owner, 88.into()).await);
        for id in [foreign, deleted + 1, deleted, child, child] {
            let parent_id = if id == deleted { other } else { parent };
            api.delete_thread(
                &shared,
                id,
                parent_id,
                crate::services::chat::terminal::relay_e2e::gateway_receive,
            )
            .await;
        }
        socket.abort();
        external_sessions::settle_ended(&shared, &pool, &Claude, None).await;
        let list = external_sessions::list(&pool).await.unwrap();
        let bindings = list["bindings"].as_array().unwrap();
        assert_eq!(bindings.len(), 3);
        let bound = |id: u64| {
            bindings
                .iter()
                .find(|b| b["thread_id"] == id.to_string())
                .unwrap()
        };
        assert_eq!(bound(foreign)["release_requested"], false);
        assert_eq!(bound(child)["bind_state"], "managed");
        assert_eq!(bound(child)["release_requested"], true);
        assert_eq!(bound(deleted)["bind_state"], "released");
        let persistence = shared.queue_persistence_context(&Claude);
        mailbox.finish_turn(persistence).await;
        assert_eq!(refused().await, registered);
        external_sessions::settle_ended(&shared, &pool, &Claude, None).await;
        assert!(move_node::verify_family(idle, &[other], B).await.is_ok());
        let mut cleared = false;
        let moved = move_node::apply(idle, &pick, Some(B), false, &mut cleared).await;
        assert!(matches!(moved.unwrap(), WriteOutcome::Applied(_)));
        placement(&pool, &pick, parent, B).await;
        server.abort();
        drop(shared);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sender_moves_a_thread_known_only_from_its_completed_input_pg() {
        use crate::services::cluster::intake_router_hook::owner_record::snapshot::tests::Fixture;
        let (parent, child, empty) = (7930708_u64, 7930709_u64, 7930711_u64);
        let _root = RuntimeRoot::new();
        let _id = local("mac-a");
        let fixture = Fixture::new(&parent.to_string()).await;
        let pool = &fixture.pool;
        let completed = execution::tests::thread_admission(&fixture, child, "mac-a").await;
        assert_eq!(spawn(pool, "mac-a", "claude").await.id, completed);
        assert!(outbox::mark_done(pool, completed, "worker").await.unwrap());
        let independent = parent + 18;
        let delivery = execution::tests::thread_admission(&fixture, independent, "mac-b").await;
        assert_eq!(spawn(pool, "mac-b", "claude").await.id, delivery);

        let mut config = boot_config(("mac-a", &parent.to_string(), &Claude), HerdrCore, &[]);
        config.cluster.enabled = true;
        config.cluster.gateway_preferred_instance_id = config.cluster.instance_id.clone();
        config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
        let _hosts = force_config_for_test(&config);
        let _boot = force_boot(BootChannels::validate(&config).unwrap());
        assert_eq!(
            crate::services::tui_o::cutover::writer_policy_channel(child),
            child
        );
        let (http, shared, _runtime) = runtime(pool, &Claude);
        let pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: parent.into(),
            revision: 0,
            operation: Uuid::new_v4(),
            provider: Claude.as_str().into(),
            updated_at: Instant::now(),
        };
        let mut cleared = false;
        register_thread(parent, empty);
        acquire(pool, parent, "mac-a").await;
        let runtime = IdleClear(&turn_io(&http), &shared);
        {
            let _unresolved = force_boot(BootChannels::validate(&config).unwrap());
            assert!(record_discord_channel_read(child, Err("unavailable".into())).is_err());
            let error = move_node::apply(runtime, &pick, Some("mac-b"), false, &mut cleared)
                .await
                .unwrap_err();
            let blocked = error.downcast_ref::<IdleBlock>().unwrap();
            assert_eq!(blocked.channel, child);
            assert_eq!(blocked.reason, "unresolved");
            assert!(!cleared);
        }
        use crate::services::cluster::intake_router_hook::{
            IntakeRouterDecision::Forwarded, IntakeRoutingMode, o_input, pg_tests::ctx_for_channel,
        };
        let [foreign, ended, stale, ambiguous] = [30, 31, 32, 33].map(|n| parent + n);
        let key = format!("claude/{TOKEN}/{NODE}:foreign");
        test_support::seed_session_row_keyed(pool, &key, foreign, None).await;
        let blocked = async |channel| {
            let check = move_node::verify_family(runtime, &[channel], "mac-a").await;
            check.err().unwrap().downcast::<IdleBlock>().unwrap()
        };
        assert_eq!(blocked(foreign).await.reason, "busy");
        let owner = test_support::owner(&ended.to_string());
        let retired = test_support::record(&owner, "ended", HostedState::Retired);
        test_support::insert_session(pool, &retired).await;
        for thread in [foreign, ended, stale, ambiguous] {
            register_thread(parent, thread);
        }
        let sql = "INSERT INTO sessions(session_key,provider,channel_id,instance_id,status) VALUES
            ('stale','claude',$1,'other','disconnected'),
            ('first','claude',$2,'one','idle'), ('second','claude',$2,'two','idle')";
        let [stale_id, ambiguous_id] = [stale, ambiguous].map(|id| id.to_string());
        let seed = sqlx::query(sql).bind(stale_id).bind(ambiguous_id);
        seed.execute(pool).await.unwrap();
        let unowned = detached_rows(pool, [ambiguous, ended]).await;
        let before = detached_rows(pool, [foreign, ended]).await;
        assert_eq!(before.len(), 2);
        let worker = "INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities)
             SELECT $1,status,now(),capabilities FROM worker_nodes WHERE instance_id='mac-b'";
        let register = sqlx::query(worker).bind(NODE);
        register.execute(pool).await.unwrap();
        let mailbox = shared.mailbox(foreign.into());
        let cancel = Arc::new(chat::CancelToken::new());
        assert!(mailbox.try_start_turn(cancel, pick.owner, 89.into()).await);
        let at = blocked(parent).await;
        assert_eq!((at.channel, at.reason.as_str()), (foreign, "answering"));
        let persistence = shared.queue_persistence_context(&Claude);
        mailbox.finish_turn(persistence).await;
        let update = "UPDATE sessions SET status=$1 WHERE session_key=$2";
        let status = |value: &'static str| sqlx::query(update).bind(value).bind(&key).execute(pool);
        status("turn_active").await.unwrap();
        let active = move_node::apply(runtime, &pick, Some("mac-b"), false, &mut cleared).await;
        let at = active.unwrap_err().downcast::<IdleBlock>().unwrap();
        assert_eq!((at.channel, at.reason.as_str()), (foreign, "answering"));
        assert!(!cleared);
        status("idle").await.unwrap();
        assert_eq!(detached_rows(pool, [foreign, ended]).await, before);
        let owned = parent + 34;
        register_thread(parent, owned);
        acquire(pool, owned, "mac-a").await;
        let owned_key = format!("claude/{TOKEN}/{NODE}:owned");
        test_support::seed_session_row_keyed(pool, &owned_key, owned, None).await;
        park_other_sessions(pool, "claude", &[empty], "mac-a").await;
        let other_busy = parent + 35;
        let other_idle = parent + 36;
        sqlx::query("INSERT INTO sessions(session_key,provider,channel_id,instance_id,status) VALUES
            ('busy-codex','codex',$1,'mac-a','turn_active'), ('legacy-idle','codex',$2,NULL,'idle')")
            .bind(other_busy.to_string())
            .bind(other_idle.to_string())
            .execute(pool)
            .await
            .unwrap();
        {
            let _unresolved = force_boot(BootChannels::validate(&config).unwrap());
            assert!(record_discord_channel_read(other_busy, Err("unavailable".into())).is_err());
            let at = blocked(parent).await;
            assert_eq!((at.channel, at.reason.as_str()), (other_busy, "answering"));
        }
        register_thread(parent, other_busy);
        register_thread(parent, other_idle);
        acquire(pool, other_busy, "mac-a").await;
        let answering = detached_rows(pool, [other_busy, ended]).await;
        let result = move_node::apply(runtime, &pick, Some("mac-b"), false, &mut cleared)
            .await
            .unwrap();
        assert!(matches!(result, WriteOutcome::Applied(_)));
        assert_eq!(detached_rows(pool, [ambiguous, ended]).await, unowned);
        assert_eq!(detached_rows(pool, [other_busy, ended]).await, answering);
        placement(pool, &pick, other_idle, "mac-b").await;
        let raw = foreign.to_string();
        let mut after = detached_rows(pool, [foreign, ended]).await;
        assert_eq!(after.len(), before.len() + 1);
        after.retain(|r| r["raw_channel_id"] != raw || r["owner_instance_id"] != NODE);
        assert_eq!(after, before);
        for (raw, message) in [(raw, "9999"), (owned.to_string(), "9998")] {
            let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, &raw);
            ctx.user_msg_id = message;
            ctx.leader_instance_id = "mac-a";
            ctx.policy_channel_id = &fixture.channel;
            let routed = o_input::route(pool, &ctx).await;
            let Forwarded { outbox_id, .. } = routed else {
                panic!("{routed:?}")
            };
            assert_eq!(spawn(pool, NODE, "claude").await.id, outbox_id);
            assert!(outbox::mark_done(pool, outbox_id, "worker").await.unwrap());
            let extra = outbox::claim_pending_for_target(pool, NODE, "claude", "duplicate").await;
            assert!(extra.unwrap().is_none());
        }
        placement(pool, &pick, stale, "mac-b").await;
        placement(pool, &pick, parent, "mac-b").await;
        placement(pool, &pick, child, "mac-b").await;
        placement(pool, &pick, empty, "mac-b").await;
        placement(pool, &pick, independent, "mac-b").await;
        assert!(outbox::mark_done(pool, delivery, "worker").await.unwrap());
        assert_only_parent_cleared(pool, parent).await;
        let _id = local("mac-b");
        config.cluster.instance_id = Some("mac-b".into());
        let host_b = force_config_for_test(&config);
        let fresh = execution::tests::thread_admission(&fixture, parent + 19, "mac-b").await;
        answer(&shared, "mac-b", fresh, || {}).await;
        let waiting = execution::tests::thread_admission(&fixture, parent + 20, "mac-b").await;
        let late = spawn(pool, "mac-b", "claude").await;
        assert_eq!(late.id, waiting);
        let pending = execution::tests::thread_admission(&fixture, parent + 21, "mac-b").await;
        let pick = NodePickerPending {
            revision: 1,
            operation: Uuid::new_v4(),
            ..pick
        };
        let moved = move_node::apply(runtime, &pick, Some("mac-a"), false, &mut cleared).await;
        assert!(matches!(moved.unwrap(), WriteOutcome::Applied(_)));
        assert_parked(pool, "mac-a", 2).await;
        let request = crate::services::cluster::intake_worker::test_executor::request(&late);
        let replay = chat::input::start::worker_replay_admission(&shared, &request, true);
        assert!(replay.await.is_some());
        drop(host_b);
        drop(_id);
        cleanup::advance_pending(pool, "claude").await.unwrap();
        for id in [waiting, pending] {
            answer(&shared, "mac-a", id, || {}).await;
        }
        let stale = outbox::claim_pending_for_target(pool, "mac-b", "claude", "stale").await;
        assert!(stale.unwrap().is_none());
        fixture.finish().await;
    }

    async fn peer(
        config: &mut crate::config::Config,
        pool: &sqlx::PgPool,
        node: &str,
        origin: &str,
    ) {
        crate::services::cluster::node_registry::force_kill::Authority::register_for_test(
            pool,
            node,
            false,
            json!({"agentdesk_api":{"base_url":origin,"session_forwarding":true}}),
        )
        .await;
        config.cluster.nodes.insert(
            node.into(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some(origin.into()),
                allow_private_forwarding: true,
                allow_insecure_http_forwarding: true,
            },
        );
    }

    #[tokio::test]
    async fn idle_handback_accepts_a_legacy_peer_but_rejects_a_bad_delivery_header_pg() {
        use crate::services::{
            cluster::intake_router_hook::owner_record, session_forwarding::loopback_seam,
        };
        use axum::{
            Json, Router,
            body::to_bytes,
            extract::Request,
            middleware::{Next, from_fn},
            response::IntoResponse,
        };
        let _root = RuntimeRoot::new();
        let _id = local(NODE);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let parent = 7930729_u64;
        let mut config = boot_config((NODE, &parent.to_string(), &Claude), HerdrCore, &[]);
        config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = socket.local_addr().unwrap();
        let _allow = loopback_seam::allow_loopback_for_test(address);
        peer(&mut config, &pool, B, &format!("http://{address}")).await;
        let _hosts = force_config_for_test(&config);
        let _boot = force_boot(BootChannels::validate(&config).unwrap());
        crate::config_live_reload::install(config.clone());
        let (http, shared, _runtime) = runtime(&pool, &Claude);
        let runtime = IdleClear(&turn_io(&http), &shared);
        acquire(&pool, parent, B).await;
        let id = OwnerIdentity::new("claude", &parent.to_string());
        homes::write(&pool, &id, 0, Uuid::new_v4(), Some(B))
            .await
            .unwrap();
        let mut pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: parent.into(),
            revision: 1,
            operation: Uuid::new_v4(),
            provider: Claude.as_str().into(),
            updated_at: Instant::now(),
        };
        use chat::actions::control::clear_audit::{ClearCommand, failure_reply};
        let router = receiver(config, &shared, parent).await;
        let blocked = pick.operation;
        let malformed = Uuid::new_v4();
        let late = Uuid::new_v4();
        let handler = move |request: Request, next: Next| async move {
            let op = request.headers().get("x-agentdesk-node-operation").cloned();
            if op
                .as_ref()
                .is_none_or(|op| op == blocked.to_string().as_str())
            {
                let response = next.run(request).await;
                let status = response.status();
                let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
                let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(status.as_u16(), 409, "{reply}");
                assert_eq!(reply["error"], "unverified forwarded clear");
                return (status, Json(reply)).into_response();
            }
            let bytes = to_bytes(request.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["idle_family"], json!([parent]));
            let mut reply = Json(json!({"Ok":[null]})).into_response();
            let op = op.unwrap();
            if op == malformed.to_string().as_str() {
                reply
                    .headers_mut()
                    .insert("x-agentdesk-node-deliveries", "invalid".parse().unwrap());
            } else {
                let delay = if op == late.to_string().as_str() {
                    22
                } else {
                    11
                };
                tokio::time::pause();
                tokio::time::advance(std::time::Duration::from_secs(delay)).await;
                tokio::time::resume();
            }
            reply
        };
        let app = Router::new().nest("/api", router).layer(from_fn(handler));
        let mut cleared = false;
        let refused = move_node::apply(runtime, &pick, None, false, &mut cleared)
            .await
            .unwrap_err();
        let at = refused.downcast_ref::<IdleBlock>().unwrap();
        assert!(!at.partial && at.reason == "offline", "{at}");
        let listener = socket.listen(128).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap()
        });
        let refused = move_node::apply(runtime, &pick, None, false, &mut cleared)
            .await
            .unwrap_err();
        let at = refused.downcast_ref::<IdleBlock>().unwrap();
        let error = ClearCommand::Slash(2)
            .run(runtime.0, &shared, &Claude, parent.into(), 42)
            .await
            .err()
            .unwrap();
        let notice = failure_reply(&error);
        assert!(
            move_node::message(&at.reason).contains("unverified forwarded clear")
                && notice.contains("unverified forwarded clear"),
            "{at}, {notice}"
        );
        placement(&pool, &pick, parent, B).await;
        pick.operation = malformed;
        let refused = move_node::apply(runtime, &pick, None, false, &mut cleared)
            .await
            .unwrap_err();
        let at = refused.downcast_ref::<IdleBlock>().unwrap();
        assert!(at.partial && at.reason == "clear_failed", "{at}");
        placement(&pool, &pick, parent, B).await;
        pick.operation = late;
        let refused = move_node::apply(runtime, &pick, None, false, &mut cleared)
            .await
            .unwrap_err();
        let at = refused.downcast_ref::<IdleBlock>().unwrap();
        assert!(at.partial && at.reason == "unknown_result", "{at}");
        placement(&pool, &pick, parent, B).await;
        pick.operation = Uuid::new_v4();
        let result = move_node::apply(runtime, &pick, None, false, &mut cleared).await;
        server.abort();
        let _ = server.await;
        assert!(
            matches!(&result, Ok(WriteOutcome::Applied(home)) if home.home_instance_id.is_none()),
            "{result:?}"
        );
        let mut tx = pool.begin().await.unwrap();
        let owner = owner_record::read_latest_owner_in_tx(&mut tx, &id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(owner.owner_instance_id, NODE);
        tx.rollback().await.unwrap();
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn windows_control_fences_restarts_and_clears_each_command_once_pg() {
        use crate::services::cluster::readiness::boot_id;
        use crate::services::session_host::thread_host::{
            DIRECT_FOR_TEST, Mode, begin_move, end_switch,
        };
        use chat::actions::{
            ClearCommand, SESSION_CLEARED_RESPONSE, channel_control::receiver::consume,
        };
        use chat::pg_wakeup::{self, Topic};
        let parent = 7930730_u64;
        let channel = ChannelId::new(parent);
        let _root = RuntimeRoot::new();
        let _id = local(NODE);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut config = boot_config((NODE, &parent.to_string(), &Claude), HerdrCore, &[]);
        let mut binding = config.agents[0]
            .channels
            .get(Claude.as_str())
            .unwrap()
            .clone();
        binding.name = Some("windows-control-fences-fixture".into());
        config.agents[0].channels.insert(Claude.as_str(), binding);
        config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
        let _hosts = force_config_for_test(&config);
        let _boot = force_boot(BootChannels::validate(&config).unwrap());
        crate::config_live_reload::install(config);
        let (http, worker, _store) = runtime(&pool, &Claude);
        let _rest = adk_chat::services::chat::state::test_rest::install(http.clone());
        let mut sender =
            chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let data = Arc::get_mut(&mut sender).unwrap();
        data.provider = Claude;
        data.token_hash = TOKEN.into();
        worker
            .settings
            .write()
            .await
            .allowed_channel_ids
            .push(parent);
        let registry = chat::outbound::registry::new_registry();
        registry
            .register_worker("claude".into(), worker.clone())
            .await;
        acquire(&pool, parent, B).await;
        let id = OwnerIdentity::new("claude", &parent.to_string());
        homes::write(&pool, &id, 0, Uuid::new_v4(), Some(B))
            .await
            .unwrap();
        let io = turn_io(&http);
        let idle = IdleClear(&io, &sender);
        let pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: channel,
            revision: 1,
            operation: Uuid::new_v4(),
            provider: "claude".into(),
            updated_at: Instant::now(),
        };
        let move_back = async || {
            let attempt = NodePickerPending {
                operation: Uuid::new_v4(),
                ..pick.clone()
            };
            move_node::apply(idle, &attempt, None, false, &mut false).await
        };
        let rejection = |e: anyhow::Error| e.downcast::<IdleBlock>().unwrap().reason;
        assert_eq!(rejection(move_back().await.unwrap_err()), "offline");
        let register = async |node: &str, boot: String, features: serde_json::Value| {
            let capabilities = json!({"running_build":{"boot_id":boot},"routing_owner":{"rest":["claude"]},
                "intake_worker":{"features":features},"execution_readiness":{"os":"windows"}});
            sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities) VALUES($1,'online',now(),$2)
                ON CONFLICT(instance_id) DO UPDATE SET last_heartbeat_at=now(),capabilities=EXCLUDED.capabilities")
                .bind(node).bind(capabilities).execute(&pool).await.unwrap();
        };
        register(B, boot_id(), json!(["direct_relay_v1"])).await;
        assert_eq!(rejection(move_back().await.unwrap_err()), "upgrade");
        let ready = async |node: &str, boot: String| {
            register(node, boot, json!(["direct_relay_v1", "channel_control_v1"])).await
        };
        ready(NODE, boot_id()).await;
        ready(B, boot_id()).await;
        let _listener = pg_wakeup::listening_for_tests(&pool).await;
        {
            use std::os::unix::fs::PermissionsExt;
            let cli = _root.root.path().join("claude");
            let script = |op: &str| {
                format!(
                    "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.6.4 && exit 0\n[ \"$*\" = 'auth status' ] || exit 2\n[ \"$CLAUDE_CONFIG_DIR\" {op} \"$HOME/.adk/profiles/claude/acct-b\" ]\n"
                )
            };
            std::fs::write(&cli, script("=")).unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
            let _cli =
                TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &cli);
            assert_eq!(rejection(move_back().await.unwrap_err()), "login_required");
            let home = _root.root.path().canonicalize().unwrap();
            let _home = TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
            let profile = home.join(".adk/profiles/claude/acct-b");
            std::fs::create_dir_all(&profile).unwrap();
            let org = chat::runtime_store::org_schema_path_for_root(
                &crate::config::runtime_root().unwrap(),
            );
            std::fs::create_dir_all(org.parent().unwrap()).unwrap();
            let catalog = json!({
                "version":1, "agents":{"coder":{"display_name":"Coder","provider":"claude"}},
                "channels":{"by_id":{parent.to_string():{"agent":"coder","auth_profile":"acct-b"}}},
                "provider_auth_profiles":{"acct-b":{"provider":"claude","home":profile}}
            });
            std::fs::write(org, catalog.to_string()).unwrap();
            let mut stale = pick.clone();
            stale.revision = 0;
            let result = move_node::apply(idle, &stale, None, false, &mut false)
                .await
                .unwrap();
            assert!(matches!(result, WriteOutcome::Conflict(_)));
            std::fs::write(&cli, script("!=")).unwrap();
            let destination = "desk-c";
            ready(destination, boot_id()).await;
            let receive = async {
                let mut wake = pg_wakeup::subscribe(&pool, Topic::ChannelControl);
                tokio::time::timeout(Duration::from_secs(5), wake.changed())
                    .await
                    .unwrap();
                consume(&pool, &registry, destination, TOKEN, "claude")
                    .await
                    .unwrap();
            };
            let mut cleared = false;
            let select = move_node::apply(idle, &pick, Some(destination), true, &mut cleared);
            let ((), result) = tokio::join!(biased; receive, select);
            assert_eq!(rejection(result.unwrap_err()), "login_required");
            assert!(!cleared);
            placement(&pool, &pick, parent, B).await;
        }
        let serve = async |restart: Option<&str>| {
            let mut wake = pg_wakeup::subscribe(&pool, Topic::ChannelControl);
            tokio::time::timeout(Duration::from_secs(5), wake.changed())
                .await
                .unwrap();
            if let Some(node) = restart {
                ready(node, Uuid::new_v4().to_string()).await;
            }
            let _here = local(B);
            let _direct = crate::config::session_hosts::force_for_test(Some(B), &[]);
            consume(&pool, &registry, B, "other-bot", "claude")
                .await
                .unwrap();
            let (first, second) = tokio::join!(
                consume(&pool, &registry, B, TOKEN, "claude"),
                consume(&pool, &registry, B, TOKEN, "claude")
            );
            first.unwrap();
            second.unwrap();
        };
        for restart in [NODE, B] {
            let ((), refused) = tokio::join!(biased; serve(Some(restart)),move_back());
            assert_eq!(rejection(refused.unwrap_err()), "restarted");
            placement(&pool, &pick, parent, B).await;
            ready(restart, boot_id()).await;
        }
        DIRECT_FOR_TEST.lock().unwrap().insert(parent);
        begin_move(parent, HerdrCore, None, Some(Mode::Stream));
        end_switch(parent, true);
        chat::agy_delivery::record_custody_scan(&crate::config::runtime_root().unwrap(), [parent]);
        worker
            .mailbox(channel)
            .v2_ensure_channel(&worker.queue_persistence_context(&Claude), channel)
            .await
            .unwrap();
        assert!(
            chat::mailbox_try_start_turn(
                &worker,
                channel,
                Arc::new(chat::CancelToken::new()),
                pick.owner,
                89.into()
            )
            .await
        );
        let ((), busy) = tokio::join!(biased;serve(None),move_back());
        assert_eq!(
            move_node::message(&rejection(busy.unwrap_err())),
            "지금 답이 끝난 뒤에 다시 골라 주세요."
        );
        worker
            .mailbox(channel)
            .finish_turn(worker.queue_persistence_context(&Claude))
            .await;
        let item = crate::services::turn_orchestrator::test_support::queue_item(
            parent, 90, 100, 1, "unsent",
        );
        worker
            .mailbox(channel)
            .v2_admit_ticket(item, "not-routed".into())
            .await
            .unwrap();
        let ((), queued) = tokio::join!(biased;serve(None),move_back());
        let at = queued.unwrap_err().downcast::<IdleBlock>().unwrap();
        assert_eq!(at.reason, "unproven");
        let first = at.waiting.unwrap();
        let item =
            crate::services::turn_orchestrator::test_support::queue_item(parent, 91, 100, 2, "new");
        worker
            .mailbox(channel)
            .v2_admit_ticket(item, "new".into())
            .await
            .unwrap();
        let ((), stale) = tokio::join!(biased; serve(None), move_node::cancel(idle, &pick, &first));
        let refreshed = stale
            .unwrap_err()
            .downcast::<IdleBlock>()
            .unwrap()
            .waiting
            .unwrap();
        let remaining = async || {
            chat::queue::waiting_inputs::list_waiting_inputs(&worker.mailbox(channel))
                .await
                .unwrap()
                .into_iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>()
        };
        let mut both = remaining().await;
        both.sort_unstable();
        assert_eq!(both, [90, 91]);
        assert_eq!((refreshed.message, refreshed.count), (90, 2));
        let confirm = NodePickerPending {
            operation: Uuid::new_v4(),
            ..pick.clone()
        };
        let ((), cancelled) =
            tokio::join!(biased; serve(None), move_node::cancel(idle, &confirm, &refreshed));
        cancelled.unwrap();
        assert!(move_node::cancel(idle, &confirm, &refreshed).await.is_err());
        assert_eq!(remaining().await, [91]);
        placement(&pool, &pick, parent, B).await;
        let clear = async |cmd: ClearCommand| {
            cmd.run(&io, &sender, &Claude, channel, pick.owner)
                .await
                .unwrap()
        };
        let ((), slash) = tokio::join!(biased;serve(None),clear(ClearCommand::Slash(101)));
        assert!(slash.confirmed(), "{slash:?}");
        assert_eq!(
            slash.reply(),
            format!("{SESSION_CLEARED_RESPONSE}\n대기 중인 글 1개를 비웠어요.")
        );
        assert_eq!(worker.mailbox(channel).snapshot().await.queue_depth(), 0);
        assert_eq!(clear(ClearCommand::Slash(101)).await.reply(), slash.reply());
        let ((), text) = tokio::join!(biased;serve(None),clear(ClearCommand::Text(102)));
        assert!(text.confirmed(), "{text:?}");
        assert_eq!(text.reply(), SESSION_CLEARED_RESPONSE);
        assert_eq!(clear(ClearCommand::Text(102)).await.reply(), text.reply());
        placement(&pool, &pick, parent, B).await;
        let ((), moved) = tokio::join!(biased;serve(None),move_back());
        DIRECT_FOR_TEST.lock().unwrap().remove(&parent);
        assert!(
            matches!(&moved,Ok(WriteOutcome::Applied(home)) if home.home_instance_id.is_none()),
            "{moved:?}"
        );
        let owner:String=sqlx::query_scalar("SELECT owner_instance_id FROM intake_session_owners WHERE status='active' AND raw_channel_id=$1")
            .bind(parent.to_string()).fetch_one(&pool).await.unwrap();
        assert_eq!(owner, NODE);
        let resets: Vec<String> = sqlx::query_scalar(
            "SELECT detail->>'command' FROM audit_logs WHERE action='reset' ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(resets, ["!clear", "/clear", "/node"]);
        pool.close().await;
        db.drop().await;
    }

    async fn receiver(
        mut config: crate::config::Config,
        shared: &Arc<SharedData>,
        parent: u64,
    ) -> axum::Router {
        let pool = shared.pg_pool.as_ref().unwrap();
        peer(&mut config, pool, NODE, "http://100.64.0.5:8791").await;
        shared
            .settings
            .write()
            .await
            .allowed_channel_ids
            .push(parent);
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        registry
            .register_worker(shared.provider.as_str().into(), shared.clone())
            .await;
        crate::server::routes::cancel_route_test_app(config, Some(pool.clone()), Some(registry), B)
    }

    async fn forwarded_handback(
        config: crate::config::Config,
        shared: &Arc<SharedData>,
        pick: &NodePickerPending,
        child: u64,
        delivery: i64,
    ) {
        use crate::services::cluster::intake_router_hook::owner_record::transfer_owner_in_tx;
        use crate::services::turn_orchestrator::native_settlement::{IdleFailure, IdleResult};
        use axum::{
            body::{Body, to_bytes},
            extract::ConnectInfo,
            http::Request,
        };
        use tower::ServiceExt;
        let parent = pick.target_channel_id.get();
        let pool = shared.pg_pool.as_ref().unwrap();
        let id = OwnerIdentity::new(&pick.provider, &parent.to_string());
        let app = receiver(config, shared, parent).await;
        let send = async |operation: Option<Uuid>| {
            let mut req = Request::post(format!("/channels/{parent}/clear"))
                .header("content-type", "application/json")
                .header("x-agentdesk-forwarded-by", NODE)
                .header("x-agentdesk-session-owner", B)
                .extension(ConnectInfo(
                    "100.64.0.5:1234".parse::<std::net::SocketAddr>().unwrap(),
                ));
            if let Some(operation) = operation {
                req = req.header("x-agentdesk-node-operation", operation.to_string());
            }
            let body =
                json!({"provider":pick.provider,"reason":"/node","idle_family":[parent,child]});
            let response = app
                .clone()
                .oneshot(req.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            let (parts, body) = response.into_parts();
            let bytes = to_bytes(body, 1 << 20).await.unwrap();
            assert_eq!(parts.status.as_u16(), 200, "{bytes:?}");
            (
                parts.headers,
                serde_json::from_slice::<IdleResult>(&bytes).unwrap(),
            )
        };
        assert!(
            matches!(send(None).await.1, Err(IdleFailure::Blocked(at)) if at.reason == "unproven")
        );
        let mailbox = shared.mailbox(parent.into());
        let gate = shared.dispatch.admission_gate(parent);
        for commit in [false, true] {
            let mut tx = pool.begin().await.unwrap();
            custody::lock(&mut tx, &id).await.unwrap();
            let (headers, result) = send(Some(pick.operation)).await;
            assert_eq!(result.unwrap().len(), 2);
            let ids: std::collections::BTreeMap<u64, Vec<i64>> =
                serde_json::from_slice(headers["x-agentdesk-node-deliveries"].as_bytes()).unwrap();
            assert_eq!(ids[&parent], [delivery]);
            assert!(mailbox.snapshot().await.holds_input());
            if commit {
                transfer_owner_in_tx(&mut tx, &id, B, 0, NODE)
                    .await
                    .unwrap();
                homes::write_on_tx(&mut tx, &id, pick.revision, pick.operation, None)
                    .await
                    .unwrap();
                plan::move_unstarted_on_tx(
                    &mut tx,
                    &id,
                    id.raw_channel_id(),
                    NODE,
                    B,
                    Some(0),
                    &ids[&parent],
                )
                .await
                .unwrap();
                homes::write_on_tx(&mut tx, &id, pick.revision + 1, Uuid::new_v4(), Some(NODE))
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(200)).await;
                tx.commit().await.unwrap();
            } else {
                tx.rollback().await.unwrap();
            }
            let _read = tokio::time::timeout(Duration::from_secs(2), gate.read())
                .await
                .unwrap();
            assert_eq!(mailbox.snapshot().await.holds_input(), !commit);
        }
    }

    #[tokio::test]
    async fn cancel_and_move_only_drops_the_confirmed_idle_thread_input_pg() {
        use crate::services::turn_orchestrator::test_support::queue_item;
        let (parent, child) = (7930760_u64, 7930761_u64);
        let _root = RuntimeRoot::new();
        let _id = local(NODE);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut config = boot_config((NODE, &parent.to_string(), &Claude), HerdrCore, &[]);
        config.cluster.enabled = true;
        config.cluster.gateway_preferred_instance_id = Some(NODE.into());
        config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
        let _hosts = force_config_for_test(&config);
        let _boot = force_boot(BootChannels::validate(&config).unwrap());
        let _lookups = crate::services::tui_o::cutover::test_override::force_channel_lookups();
        register_thread(parent, child);
        acquire(&pool, parent, NODE).await;
        acquire(&pool, child, NODE).await;
        let (http, shared, _store) = runtime(&pool, &Claude);
        let io = turn_io(&http);
        let idle = IdleClear(&io, &shared);
        let pick = NodePickerPending {
            owner: 42.into(),
            target_channel_id: parent.into(),
            revision: 0,
            operation: Uuid::new_v4(),
            provider: "claude".into(),
            updated_at: Instant::now(),
        };
        let queue = shared.mailbox(child.into());
        queue
            .v2_ensure_channel(&shared.queue_persistence_context(&Claude), child.into())
            .await
            .unwrap();
        let admit = async |id| {
            queue
                .v2_admit_ticket(
                    queue_item(child, id, 42, id, "original"),
                    format!("input-{id}"),
                )
                .await
                .unwrap();
        };
        let select = async || move_node::apply(idle, &pick, Some(B), false, &mut false).await;
        let offer = async || {
            select()
                .await
                .unwrap_err()
                .downcast::<IdleBlock>()
                .unwrap()
                .waiting
                .unwrap()
        };
        admit(1).await;
        let first = offer().await;
        assert_eq!((first.channel, first.message), (child, 1));
        move_node::cancel(idle, &pick, &first).await.unwrap();
        admit(2).await;
        assert!(move_node::cancel(idle, &pick, &first).await.is_err());
        let current = offer().await;
        assert_eq!(current.message, 2);
        queue
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let front = owner.front().ok_or("no front")?;
                owner.grant_front(&front)?;
                owner
                    .claim_turn(front.1.message_id, &front)
                    .ok_or("no claim")?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(move_node::cancel(idle, &pick, &current).await.is_err());
        assert!(queue.snapshot().await.holds_input());
        assert!(
            homes::read(&pool, &OwnerIdentity::new("claude", &parent.to_string()))
                .await
                .unwrap()
                .is_none()
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn receiver_accepts_the_family_the_gateway_sends_pg() {
        use crate::services::{
            chat::session_termination::route_tests::{JSON, post_to},
            tui_o::cutover,
        };
        let (parent, child) = (7930705_u64, 7930706_u64);
        let _root = RuntimeRoot::new();
        let _id = local(B);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut config = boot_config((B, &parent.to_string(), &Claude), HerdrCore, &[]);
        config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
        let _boot = force_boot(BootChannels::validate(&config).unwrap());
        let _lookups = cutover::test_override::force_channel_lookups();
        let (http, shared, _runtime) = runtime(&pool, &Claude);
        let _rest = adk_chat::services::chat::state::test_rest::install(http);
        let mailbox = shared.mailbox(child.into());
        let persistence = shared.queue_persistence_context(&Claude);
        let app = receiver(config, &shared, parent).await;
        let path = format!("/channels/{parent}/clear");
        let headers = [
            JSON,
            ("x-agentdesk-forwarded-by", NODE),
            ("x-agentdesk-session-owner", B),
        ];
        let body =
            json!({"provider":"claude","reason":"/node","idle_family":[parent,child]}).to_string();
        let send = || post_to(&app, &path, "100.64.0.5:1234", &headers, &body);
        acquire(&pool, child, B).await;
        acquire(&pool, 7930710, NODE).await;
        register_thread(parent, 7930710);
        mailbox
            .v2_ensure_channel(&persistence, child.into())
            .await
            .unwrap();
        let message = MessageId::new(7930712);
        let input = serde_json::from_value(json!({
            "author_id": 42, "message_id": message.get(), "source_message_ids": [message.get()],
            "channel_id": child, "queued_generation": 1, "text": "waiting in the thread"
        }))
        .unwrap();
        mailbox
            .v2_admit_ticket(input, "thread-input".into())
            .await
            .unwrap();
        let (status, reply) = send().await;
        assert_eq!(status.as_u16(), 409);
        use crate::services::turn_orchestrator::native_settlement::IdleFailure;
        let IdleFailure::Blocked(at) = serde_json::from_value(reply).unwrap() else {
            panic!("missing refusal for a queued thread");
        };
        assert_eq!(at.channel, child);
        assert_eq!(
            move_node::message(&at.reason),
            "아직 답하지 않은 글이 있어요. 답이 끝나거나 글을 취소한 뒤에 다시 골라 주세요."
        );
        let waiting = at
            .waiting
            .expect("missing confirmation for the queued thread");
        assert_eq!(waiting.source, B);
        assert_eq!((waiting.channel, waiting.message), (child, message.get()));
        assert_eq!((waiting.position, waiting.count), (1, 1));
        let cancelled = mailbox
            .cancel_queued_primary_message(message, persistence)
            .await;
        assert_eq!(cancelled.removed.unwrap().message_id, message);
        let (status, reply) = send().await;
        assert_eq!(status.as_u16(), 200, "{reply}");
        assert_eq!(reply, json!({"Ok":[null,null]}));
        assert_only_parent_cleared(&pool, parent).await;
        assert_eq!(cutover::writer_policy_channel(child), child);
        acquire(&pool, 7930707, B).await;
        register_thread(parent, 7930707);
        assert_eq!(send().await.0.as_u16(), 409);
        pool.close().await;
        db.drop().await;
    }
}
