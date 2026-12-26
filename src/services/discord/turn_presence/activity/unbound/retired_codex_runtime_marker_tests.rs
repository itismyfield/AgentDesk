use super::super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedObservation, HostedOwner, HostedRecord, HostedState,
    test_support::record,
};
use crate::services::discord::herdr_terminate::root_replaced;
use crate::services::discord::recovery_engine::herdr_reader::{
    PASSES, reconnect_restarted_herdr_with_shared,
};
use crate::services::discord::turn_presence::activity::{activity_now, reading_now};
use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;
use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
use crate::services::turn_orchestrator::{Intervention, InterventionMode};
use poise::serenity_prelude::{MessageId, UserId};

struct RetiredCodex {
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    socket: HerdrRig,
    rig: Rig,
    key: String,
    execution: HostedExecution,
}

impl RetiredCodex {
    async fn new(id: u64) -> Self {
        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let mut rig = Rig::with_live_guard_on(
            crate::services::discord::make_shared_data_for_tests_with_storage,
            id,
            true,
            false,
            live,
        )
        .await
        .with_owner_wake_probe();
        let socket = HerdrRig::start();
        rig.config
            .session_hosts
            .herdr
            .endpoints
            .values_mut()
            .next()
            .unwrap()
            .socket_path = socket.socket().into();
        let agent = &mut rig.config.agents[0];
        agent.provider = "codex".into();
        let channel = agent.channels.get("claude").unwrap().clone();
        agent.channels = crate::config::AgentChannels::new().with("codex", channel);
        let hosts = crate::config::session_hosts::force_config_for_test(&rig.config);
        crate::config_live_reload::install(rig.config.clone());
        std::fs::write(
            crate::runtime_layout::config_file_path(rig.root.path()),
            serde_yaml::to_string(&rig.config).unwrap(),
        )
        .unwrap();
        rig.shared
            .restart
            .reconcile_done
            .store(true, Ordering::Release);
        let owner = HostedOwner {
            provider: "codex".into(),
            discord_token_hash: rig.shared.token_hash.clone(),
            channel_id: id.to_string(),
            logical_key: ProviderKind::Codex.build_tmux_session_name(&format!("s1e-{id}")),
            owner_node: "test-node".into(),
            runtime_root: rig.root.path().display().to_string(),
        };
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let mut execution = record(&owner, &nonce, HostedState::Retired);
        execution.expected.as_mut().unwrap().binding_provider = "codex".into();
        let endpoint = crate::config::session_hosts::herdr_endpoint(id).unwrap();
        execution.location = Some(HostedLocation {
            host: "herdr".into(),
            execution_node: endpoint.execution_node,
            endpoint_config_key: endpoint.key,
            socket_addr: endpoint.socket_path.display().to_string(),
            named_session: endpoint.herdr_session,
            pane_id: "retired-codex-pane".into(),
        });
        let key = adk_session::build_namespaced_session_key(
            &rig.shared.token_hash,
            &ProviderKind::Codex,
            &owner.logical_key,
        );
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                   discord_token_hash, channel_id, hosted_execution)
             VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3, $4)",
        )
        .bind(&key)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(serde_json::to_value(&execution).unwrap())
        .execute(rig.shared.pg_pool.as_ref().unwrap())
        .await
        .unwrap();
        for (extension, value) in [
            ("host_kind", "herdr"),
            ("spawn_nonce", nonce.as_str()),
            (tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT, "codex_tui"),
        ] {
            let path = marker_path(&owner.logical_key, extension);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, value).unwrap();
        }
        Self {
            _hosts: hosts,
            socket,
            rig,
            key,
            execution,
        }
    }

    async fn current(&self) -> HostedRecord {
        self.row().await.record
    }

    async fn row(&self) -> HostedObservation {
        match load_hosted_execution_pg(
            self.rig.shared.pg_pool.as_ref().unwrap(),
            HostedLookupKey::SessionKey(&self.key),
        )
        .await
        {
            HostedLookup::Found(row) => row,
            other => panic!("canonical retired row disappeared: {other:?}"),
        }
    }
}

fn queued_input() -> Intervention {
    let message_id = MessageId::new(8_069_201);
    Intervention {
        author_id: UserId::new(8_069_202),
        author_is_bot: false,
        message_id,
        queued_generation: 1,
        source_message_ids: vec![message_id],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "retired Codex 복구 뒤의 새 입력".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[test]
fn i8069_restart_reader_clears_retired_codex_presence_and_releases_queued_input_pg() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let fixture = runtime.block_on(RetiredCodex::new(69_186_901));
    let rig = &fixture.rig;
    let channel = rig.channel;
    let provider = ProviderKind::Codex;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel.get());
    let _switch = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    let socket = &fixture.socket;
    let endpoint = crate::config::session_hosts::herdr_endpoint(channel.get()).unwrap();
    let _registry = socket.registry_as_on_this_thread(
        &endpoint.execution_node,
        &endpoint.key,
        &endpoint.herdr_session,
    );
    let input = queued_input();
    runtime.block_on(async {
        let mailbox = rig.shared.mailbox(channel);
        let context =
            crate::services::discord::queue_persistence_context(&rig.shared, &provider, channel);
        admit_v2_fixture(&mailbox, channel, input.clone(), &context)
            .await
            .unwrap();
        let before = settled_owner_observation(
            "i8069 before restart presence",
            || reading_now(&rig.shared, &provider, channel),
            |reading| matches!(reading.observed.reason, "superseded" | "catching_up"),
        )
        .await;
        assert_eq!(before.observed.activity, Activity::Unknown);
        assert_eq!(before.observed.reason, "session_identity_unresolved");
        assert_eq!(
            before.notice_observation().hold_leaf,
            Some("hosted_active_or_unknown")
        );
        let supervisor = LiveSupervisor::new(rig.shared.clone(), provider.clone(), channel.get());
        supervisor.tick().await;
        assert_eq!(supervisor.woken_head(), None);
        assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
    });
    let passes = PASSES.with(std::cell::Cell::get);
    let row = runtime.block_on(fixture.row());
    let cleanups = || root_replaced::CLEANUPS.with(std::cell::Cell::get);
    let cleaned = cleanups();
    let reconciled = &rig.shared.restart.reconcile_done;
    for (done, attempted) in [(false, 0), (false, 0), (true, 1), (true, 1)] {
        reconciled.store(done, Ordering::Release);
        let _entered = runtime.enter();
        reconnect_restarted_herdr_with_shared(&rig.shared, &provider);
        assert_eq!(cleanups() - cleaned, attempted, "reconciled={done}");
        assert_eq!(
            root_replaced::result_for_test(&row),
            done.then_some(root_replaced::Recovery::Retired),
            "reconciled={done}"
        );
    }
    assert_eq!(
        PASSES.with(std::cell::Cell::get),
        passes + 4,
        "the public restart pass ran"
    );
    runtime.block_on(async {
        let after = settled_owner_observation(
            "i8069 after restart presence",
            || activity_now(&rig.shared, &provider, channel),
            |observed| matches!(observed.reason, "superseded" | "catching_up"),
        )
        .await;
        assert_eq!(
            after.activity,
            Activity::Idle,
            "retired marker held the channel: {after:?}"
        );
        assert_eq!(after.reason, "no_session");
        assert_eq!(
            fixture.current().await,
            HostedRecord::Known(Box::new(fixture.execution.clone()))
        );
        let supervisor = LiveSupervisor::new(rig.shared.clone(), provider.clone(), channel.get());
        supervisor.tick().await;
        assert_eq!(supervisor.woken_head(), Some(input.message_id.get()));
        let durable = crate::services::turn_orchestrator::read_channel_queue(
            &provider,
            &rig.shared.token_hash,
            channel,
        )
        .unwrap()
        .unwrap();
        assert_eq!(durable.items.len(), 1);
        let queued = &durable.items[0];
        assert_eq!(queued.message_id, input.message_id.get());
        assert_eq!(queued.text, input.text);
        assert_eq!(
            queued.source_message_ids,
            input
                .source_message_ids
                .iter()
                .map(|id| id.get())
                .collect::<Vec<_>>()
        );
    });
    let logical = &fixture.execution.owner.logical_key;
    assert!(!marker_path(logical, tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT).exists());
    assert_eq!(
        std::fs::read_to_string(marker_path(logical, "host_kind")).unwrap(),
        "herdr"
    );
    assert_eq!(
        std::fs::read_to_string(marker_path(logical, "spawn_nonce")).unwrap(),
        fixture.execution.execution_nonce
    );
    assert!(
        socket.requests().is_empty(),
        "retired cleanup must not touch the Herdr pane"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn migrated_codex_channel_on_hc_needs_previous_host_end_evidence_pg() {
    use crate::services::session_host::thread_host::{begin_switch, end_switch, reattach_route};
    use crate::services::session_host::{
        HostKind::HerdrCore, registry::session_core_rig_tests::FakeCore,
    };

    let id = 69_186_903;
    let fixture = RetiredCodex::new(id).await;
    let rig = &fixture.rig;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let _switch = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    let socket = &fixture.socket;
    let old = session_host::adopted::endpoint(&fixture.execution).unwrap();
    let _registry =
        socket.registry_as_on_this_thread(&old.execution_node, &old.key, &old.herdr_session);
    let core = FakeCore::start(HerdrCore);
    let mut config = rig.config.clone();
    config.session_hosts.herdr_core = serde_json::from_value(serde_json::json!({"endpoints": {
        "here": {"execution_node": "test-node", "socket_path": core.socket()}
    }}))
    .unwrap();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let pool = rig.pool();
    let age = sqlx::query(
        "UPDATE sessions SET last_heartbeat=NOW()-INTERVAL '43 days', active_turn_nonce='finished'
         WHERE session_key=$1",
    );
    age.bind(&fixture.key).execute(pool).await.unwrap();
    begin_switch(id, HerdrCore, None);
    end_switch(id, true);
    assert_eq!(reattach_route(id).unwrap().endpoint.host, HerdrCore);
    let presence = async || {
        let reading = reading_now(&rig.shared, &ProviderKind::Codex, rig.channel).await;
        (reading.observed, reading.notice_observation().hold_leaf)
    };
    let held = (
        observed(Activity::Unknown, "session_identity_unresolved"),
        Some("hosted_active_or_unknown"),
    );
    assert_eq!(presence().await, held);
    let migration = sqlx::raw_sql(include_str!(
        "../../../../../../migrations/postgres/20261227010000_disconnect_ended_idle_sessions.sql"
    ));
    migration.execute(pool).await.unwrap();
    let status = sqlx::query_scalar("SELECT status FROM sessions WHERE session_key=$1");
    let stored: String = status.bind(&fixture.key).fetch_one(pool).await.unwrap();
    assert_eq!(stored, "disconnected");
    assert_eq!(presence().await, held);
    let row = fixture.row().await;
    let recovery = root_replaced::recover_retired(&rig.shared, pool, &row, None).await;
    assert_eq!(recovery, root_replaced::Recovery::Retired);
    assert_eq!(presence().await, held);
    let expected = fixture.execution.expected.as_ref().unwrap();
    socket.show_panes(&[]);
    socket.exists(expected.provider_process.pid, false);
    assert_eq!(
        presence().await,
        (observed(Activity::Idle, "no_session"), None)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn bindingless_retired_codex_thread_dequeues_only_after_its_runtime_marker_is_gone_pg() {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

    let id = 69_186_902;
    let parent = id + 10_000;
    let mut fixture = RetiredCodex::new(id).await;
    let rig = &mut fixture.rig;
    let _hosts = crate::config::session_hosts::force_at_for_test(
        Some("test-node"),
        &[(parent, "test-node")],
        fixture.socket.socket(),
        None,
    );
    let _relation = force_relation_for_test(id, Relation::Child { parent });
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let _switch = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    remember_thread_parent_for_tests(rig.channel, ChannelId::new(parent));
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    let binding =
        serde_json::from_value(serde_json::json!({"id":parent.to_string(), "runtime":"tui"}))
            .unwrap();
    rig.config.agents[0].channels = crate::config::AgentChannels::new().with("codex", binding);
    rig.config.session_hosts =
        crate::config::session_hosts::with_boot(|boot| boot.unwrap().config().clone());
    crate::config_live_reload::install(rig.config.clone());
    std::fs::write(
        crate::runtime_layout::config_file_path(rig.root.path()),
        serde_yaml::to_string(&rig.config).unwrap(),
    )
    .unwrap();
    sqlx::query("UPDATE sessions SET status = 'disconnected' WHERE session_key = $1")
        .bind(&fixture.key)
        .execute(rig.shared.pg_pool.as_ref().unwrap())
        .await
        .unwrap();
    let provider = ProviderKind::Codex;
    let input = queued_input();
    let mailbox = rig.shared.mailbox(rig.channel);
    let context =
        crate::services::discord::queue_persistence_context(&rig.shared, &provider, rig.channel);
    admit_v2_fixture(&mailbox, rig.channel, input.clone(), &context)
        .await
        .unwrap();
    let supervisor = LiveSupervisor::new(rig.shared.clone(), provider.clone(), rig.channel.get());
    assert_eq!(
        activity_now(&rig.shared, &provider, rig.channel)
            .await
            .activity,
        Activity::Unknown
    );
    supervisor.tick().await;
    assert_eq!(supervisor.woken_head(), None);
    std::fs::remove_file(marker_path(
        &fixture.execution.owner.logical_key,
        tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT,
    ))
    .unwrap();
    let ready = reading_now(&rig.shared, &provider, rig.channel).await;
    assert_eq!(
        (ready.observed.activity, ready.observed.reason),
        (Activity::Idle, "no_session")
    );
    assert_eq!(ready.publish_if_current(|| ()).await, Some(()));
    supervisor.tick().await;
    assert_eq!(supervisor.woken_head(), Some(input.message_id.get()));
    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
}
