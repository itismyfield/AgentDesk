use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::tui_o::{channel_policy::BootChannels, ownership::GatewayOwnership};
use crate::test_support::wait::{WAIT_CAP, await_within};

#[tokio::test]
async fn owner_refresh_preserves_admission_when_runtime_pool_is_full_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_refresh_preserves_admission_when_runtime_pool_is_full_pg"
    )) {
        return;
    }
    let db = await_within(TestPostgresDb::create(), WAIT_CAP).await;
    let pool = await_within(db.connect_and_migrate(), WAIT_CAP).await;
    let channel = 73_368_102;
    await_within(
        execution::tests::admission(&pool, "claude", channel, "mac-a"),
        WAIT_CAP,
    )
    .await;
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": "mac-a", "gateway_preferred_instance_id": "mac-b"},
        "agents": [{"id": "custody-agent", "name": "owner", "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [channel]}}
    }))
    .unwrap();
    let channels = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    let provider = ProviderKind::Claude;
    let permit = || {
        cutover::boot_snapshot()
            .unwrap()
            .execution(channel)
            .unwrap()
            .permit
    };
    await_within(prepare(&provider, Some(&pool)), WAIT_CAP).await;
    assert!(permit().is_ok(), "prepare should admit the local owner");

    let mut checked_out = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        checked_out.push(await_within(pool.acquire(), WAIT_CAP).await.unwrap());
    }
    await_within(refresh(&provider, Some(&pool)), WAIT_CAP).await;
    let refreshed = permit();
    let health =
        pg_census::health_json(Some(&pool), crate::db::postgres::pressure_snapshot, || {
            adk_runtime::services::process_boot::initialize()
                .id
                .as_str()
        });

    drop(checked_out);
    drop(channels);
    await_within(pool.close(), WAIT_CAP).await;
    await_within(db.drop(), WAIT_CAP).await;
    assert_eq!(
        refreshed
            .expect("admission while the pool is full")
            .executor,
        "mac-a"
    );
    assert_eq!(health["owner_refresh"]["attempts"], 1);
    assert_eq!(health["owner_refresh"]["executions"], 1);
    assert_eq!(
        health["paths"]["owner_cleanup.execution_refresh"]["outcomes"]["success"],
        1
    );
}

#[tokio::test]
async fn owner_bootstrap_pg_exposes_execution_permit_until_pool_closes() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_bootstrap_pg_exposes_execution_permit_until_pool_closes"
    )) {
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 73368101;
    execution::tests::admission(&pool, "claude", channel, "mac-a").await;
    let config:crate::config::Config=serde_json::from_value(serde_json::json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-b"},
        "agents":[{"id":"custody-agent","name":"owner","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[channel]}}})).unwrap();
    let _channels = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, custody};
    let mut competing = pool.begin().await.unwrap();
    custody::lock(
        &mut competing,
        &OwnerIdentity::new("claude", &channel.to_string()),
    )
    .await
    .unwrap();
    prepare(&ProviderKind::Claude, Some(&pool)).await;
    let view = cutover::boot_snapshot()
        .unwrap()
        .execution(channel)
        .unwrap();
    let permit = view.permit.unwrap();
    assert_eq!(
        permit.gate().current(),
        GatewayOwnership::ExecutionOwned {
            epoch: 1,
            generation: 0
        }
    );
    assert!(
        cutover::boot_ownership_for(channel).is_some_and(|(_, _, candidate)| candidate.is_some()),
        "restore must see the PG execution owner"
    );
    competing.rollback().await.unwrap();
    pool.close().await;
    prepare(&ProviderKind::Claude, Some(&pool)).await;
    assert!(
        cutover::boot_snapshot()
            .unwrap()
            .execution(channel)
            .unwrap()
            .permit
            .is_err()
    );
    assert!(
        cutover::boot_ownership()
            .iter()
            .all(|(_, _, candidate)| candidate.is_none()),
        "PG read failure must close restoration"
    );
}

#[tokio::test]
async fn i8468_idle_owner_refresh_reads_once_per_tick_and_sees_new_admission_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::i8468_idle_owner_refresh_reads_once_per_tick_and_sees_new_admission_pg"
    )) {
        return;
    }
    let db = await_within(TestPostgresDb::create(), WAIT_CAP).await;
    let pool = await_within(db.connect_and_migrate(), WAIT_CAP).await;
    let (local, remote, fresh) = (73_368_201u64, 73_368_202u64, 73_368_203u64);
    await_within(
        execution::tests::admission(&pool, "claude", local, "mac-a"),
        WAIT_CAP,
    )
    .await;
    await_within(
        execution::tests::admission(&pool, "claude", remote, "mac-b"),
        WAIT_CAP,
    )
    .await;
    let agent = |id: &str, channel: u64| serde_json::json!({"id": id, "name": id, "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}});
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": "mac-a", "gateway_preferred_instance_id": "mac-b"},
        "agents": [agent("owner-a", local), agent("owner-b", remote), agent("owner-c", fresh)],
        "tui_o": {"writer": {"channels": [local, remote, fresh]}}
    }))
    .unwrap();
    let channels = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    let provider = ProviderKind::Claude;
    let view = |channel| cutover::boot_snapshot().unwrap().execution(channel);
    let reads = || {
        pg_census::health_json(Some(&pool), crate::db::postgres::pressure_snapshot, || {
            adk_runtime::services::process_boot::initialize()
                .id
                .as_str()
        })["owner_refresh"]["attempts"]
            .as_u64()
    };
    let tick = || refresh(&provider, Some(&pool));
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(log.reopen().unwrap())
        .finish();
    let capture = tracing::subscriber::set_default(subscriber);
    await_within(tick(), WAIT_CAP).await;
    assert!(view(local).unwrap().permit.is_ok(), "local owner admitted");

    let before = reads().expect("owner refresh census");
    assert!(
        before >= 2,
        "the first tick reads the local and peer-owned channels"
    );
    for _ in 0..10 {
        await_within(tick(), WAIT_CAP).await;
    }
    let idle = reads().unwrap() - before;
    assert_eq!(
        idle, 0,
        "10 idle ticks over 3 channels opened per-channel reads"
    );
    assert!(view(local).unwrap().permit.is_ok());
    assert_eq!(
        view(remote).unwrap().permit.err().as_deref(),
        Some("channel execution owner is mac-b")
    );
    assert!(view(fresh).is_none(), "unmanaged channel stays unrouted");

    await_within(
        execution::tests::admission(&pool, "claude", fresh, "mac-a"),
        WAIT_CAP,
    )
    .await;
    await_within(tick(), WAIT_CAP).await;
    let admitted = view(fresh).map(|view| view.permit);
    await_within(refresh(&provider, None), WAIT_CAP).await;
    drop(capture);

    drop(channels);
    await_within(pool.close(), WAIT_CAP).await;
    await_within(db.drop(), WAIT_CAP).await;
    let warnings = std::fs::read_to_string(log.path()).unwrap();
    assert!(warnings.contains("execution owner PG pool unavailable"));
    assert!(!warnings.contains("channel execution owner is mac-b"));
    assert_eq!(
        admitted
            .expect("next tick observes the new admission")
            .expect("new admission is local")
            .executor,
        "mac-a"
    );
}

#[derive(Default)]
struct Worker(crate::services::cluster::intake_worker::IntakeWorkerLifecycle);

impl crate::services::cluster::intake_worker::IntakeHost for Worker {
    fn intake_lifecycle(&self) -> &crate::services::cluster::intake_worker::IntakeWorkerLifecycle {
        &self.0
    }

    fn shutdown_probe(&self) -> crate::services::cluster::intake_worker::ShutdownProbe {
        Box::new(|| false)
    }
}

const SWITCHABLE: [ProviderKind; 3] = [
    ProviderKind::Claude,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];

async fn remote_tick(pool: &sqlx::PgPool) {
    use crate::services::cluster::{
        intake_turn::IntakeExecution,
        intake_worker::{IntakeTurnPort, IntakeWorkerRuntime, run_intake_worker_tick},
    };
    let port = || IntakeTurnPort::<Worker> {
        execute: |_, _, _, _| Box::pin(async { Ok(IntakeExecution::Executed) }),
        resolve_runtime: |_, _| {
            Box::pin(async {
                Ok(IntakeWorkerRuntime {
                    shared: Arc::default(),
                    token: String::new(),
                })
            })
        },
    };
    for provider in &SWITCHABLE {
        refresh(provider, Some(pool)).await;
        run_intake_worker_tick(
            pool,
            &Arc::default(),
            "mac-b",
            provider.as_str(),
            "remote",
            &|| false,
            port(),
        )
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn switched_thread_starts_on_the_second_remote_tick_in_every_direction_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::switched_thread_starts_on_the_second_remote_tick_in_every_direction_pg"
    )) {
        return;
    }
    use crate::domain::channel::ChannelInfo;
    use crate::services::chat::runtime_store::channel_prefs::change_surface;
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode,
        owner_record::{OwnerIdentity, snapshot::tests::Fixture},
        pg_tests::ctx_for_channel,
        try_route_intake,
    };
    use crate::services::session_host::terminal_choice::Mode;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let parent_of = |index: usize| 11_360_001 + index as u64;
    let f = Fixture::new("11360009").await;
    let pool = f.pool.clone();
    for (path, source) in [
        ("{intake_worker,providers,-1}", "'\"antigravity\"'"),
        ("{routing_owner,control,-1}", "'\"antigravity\"'"),
        ("{routing_owner,rest,-1}", "'\"antigravity\"'"),
        (
            "{intake_poller,antigravity}",
            "capabilities#>'{intake_poller,claude}'",
        ),
        (
            "{execution_readiness,providers,antigravity}",
            "capabilities#>'{execution_readiness,providers,claude}'",
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE worker_nodes SET capabilities=jsonb_insert(capabilities,'{path}',{source},true)"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let ready: serde_json::Value =
        sqlx::query_scalar("SELECT capabilities FROM worker_nodes WHERE instance_id='mac-b'")
            .fetch_one(&pool)
            .await
            .unwrap();
    for (index, provider) in SWITCHABLE.iter().enumerate() {
        let parent = parent_of(index).to_string();
        sqlx::query("INSERT INTO agents(id,name,provider,provider_channels,default_execution_node_id) VALUES($1,$1,$1,jsonb_build_object($1,$2),'mac-a')")
            .bind(provider.as_str()).bind(&parent).execute(&pool).await.unwrap();
        f.home(
            &OwnerIdentity::new(provider.as_str(), &parent),
            Some("mac-b"),
        )
        .await;
        cutover::install_channel_lookup(
            provider.as_str(),
            Arc::new(|thread| {
                let parent = thread / 1_000;
                Box::pin(async move { Ok(Some(ChannelInfo::thread_for_test(thread, parent))) })
            }),
        );
    }
    let config = |local: &str| -> crate::config::Config {
        serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": local, "gateway_preferred_instance_id": "mac-a"},
            "agents": SWITCHABLE.iter().enumerate().map(|(index, provider)| serde_json::json!({
                "id": provider.as_str(), "name": provider.as_str(),
                "channels": {provider.as_str(): {"id": parent_of(index).to_string(), "runtime": "tui"}}
            })).collect::<Vec<_>>(),
            "agy_acp": {"enabled": true},
            "tui_o": {"writer": {"channels": [parent_of(0), parent_of(1), parent_of(2)], "all_tui": false}}
        }))
        .unwrap()
    };
    crate::services::agy_acp::install(&config("mac-b"));
    let send = async |thread: u64, parent: u64, provider: &ProviderKind, message: &str| {
        let _gateway =
            cutover::test_override::force_boot(BootChannels::validate(&config("mac-a")).unwrap());
        sqlx::query("UPDATE worker_nodes SET capabilities=$1, last_heartbeat_at=NOW()")
            .bind(&ready)
            .execute(&pool)
            .await
            .unwrap();
        crate::db::agents::update_channel(&pool, thread, |state| {
            state["provider"] = provider.as_str().into();
            state["parent"] = parent.into();
        })
        .await
        .unwrap();
        change_surface(&pool, thread, |surface| surface.mode = Some(Mode::Stream))
            .await
            .unwrap();
        cutover::record_thread_child(&ChannelInfo::thread_for_test(thread, parent));
        read_mode(&pool, &ProviderKind::Claude, thread)
            .await
            .map_err(|error| error.reason)
            .unwrap();
        let (channel, policy) = (thread.to_string(), parent.to_string());
        let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, &channel);
        ctx.leader_instance_id = "mac-a";
        ctx.policy_channel_id = &policy;
        ctx.provider = provider.as_str();
        ctx.user_msg_id = message;
        let decision = try_route_intake(&pool, &ctx).await;
        assert!(
            matches!(&decision, IntakeRouterDecision::Forwarded { target_instance_id, .. } if target_instance_id == "mac-b"),
            "{provider:?} on {thread}: {decision:?}"
        );
    };
    let starts = async |thread: u64, message: &str| -> Vec<(String, String)> {
        sqlx::query_as("SELECT provider, status::text FROM intake_outbox WHERE channel_id=$1 AND user_msg_id=$2 AND routing_receipt_id IS NOT NULL")
            .bind(thread.to_string()).bind(message).fetch_all(&pool).await.unwrap()
    };
    let mut failures = Vec::new();
    for (from, configured) in SWITCHABLE.iter().enumerate() {
        for (to, current) in SWITCHABLE.iter().enumerate() {
            let parent = parent_of(from);
            let thread = parent * 1_000 + to as u64;
            send(thread, parent, current, "90201").await;
            let _worker = cutover::test_override::force_boot(
                BootChannels::validate(&config("mac-b")).unwrap(),
            );
            let mut check = async |message: &str, provider: &ProviderKind, ticks: usize| {
                let done = (provider.as_str().to_owned(), "done".to_owned());
                let mut seen = Vec::new();
                for _ in 0..ticks {
                    remote_tick(&pool).await;
                    seen.push(starts(thread, message).await);
                }
                if seen.last() != Some(&vec![done]) {
                    failures.push(format!("{configured:?} -> {current:?} {message}: {seen:?}"));
                }
            };
            check("90201", current, 2).await;
            if from != to {
                send(thread, parent, configured, "90202").await;
                check("90202", configured, 2).await;
                let prior = starts(thread, "90201").await;
                assert_eq!(prior.len(), 1, "{prior:?}");
                assert!(
                    cutover::boot_snapshot()
                        .unwrap()
                        .execution_for(thread, current.as_str())
                        .is_some_and(|view| view.permit.is_ok())
                );
            }
            sqlx::query(
                "UPDATE intake_outbox SET status='failed_pre_accept' WHERE status='pending'",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
    }
    f.finish().await;
    drop(root);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
