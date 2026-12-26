use super::*;
use crate::config::{
    TestEnvVarGuard,
    session_hosts::{CoreConfig, force_config_for_test},
};
use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;
use crate::domain::host_observation::HostKind;
use crate::services::{
    agent_protocol::RuntimeHandoffKind,
    discord,
    session_host::{
        hosted_turn_launch::tests::{NODE, Rig},
        registry::session_core_rig_tests::{FakeCore, boot_config},
        surface_policy::VerifiedSurface,
    },
    tui_o::{
        channel_policy::BootChannels, cutover::test_override::force_boot, ownership::execution,
    },
    turn_orchestrator::native_settlement::boot::ActivationRoot,
};
use adk_discord::services::discord::native_owners::IdleClear;
use serde_json::json;

const B: &str = "desk-b";

fn local(node: &str) -> TestEnvVarGuard {
    TestEnvVarGuard::set_value_after_shared_test_env_lock("AGENTDESK_INSTANCE_ID", node.as_ref())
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

async fn exercise(
    kind: HostKind,
    provider: ProviderKind,
    parent: u64,
    child: Option<u64>,
    rollback: bool,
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
    let cores = if kind == HostKind::Rex {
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
            let guild=serde_json::from_value(json!({"id":child.to_string(),"name":"thread","type":11,"parent_id":parent.to_string()})).unwrap();
            let surface =
                VerifiedSurface::from_discord_for_test(&guild, RuntimeHandoffKind::ClaudeTui)
                    .unwrap();
            assert!(boot.resolve_child_for_test(child, surface, true));
        }
        (force_config_for_test(config), force_boot(boot))
    };
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    config.runtime.herdr_terminate_enabled = Some(true);
    crate::config_live_reload::install(config.clone());
    let _a = boot(&config);
    let http = Arc::new(
        serenity::HttpBuilder::new("fixture")
            .proxy("http://127.0.0.1:9".to_owned())
            .ratelimiter_disabled(true)
            .build(),
    );
    let mut shared = discord::make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = provider.clone();
    data.token_hash = TOKEN.into();
    let root = tempfile::tempdir().unwrap();
    let authority =
        adk_runtime::services::dcserver_singleton::acquire_for_tests(root.path()).unwrap();
    let namespace = format!("{}/{TOKEN}", provider.as_str());
    let activation =
        ActivationRoot::activate(&authority, root.path(), &namespace, || Ok(())).unwrap();
    let owners = discord::shared_state::ChannelOwners::new(activation)
        .unwrap()
        .with_clear_ports(super::super::control::native::clear_ports());
    assert!(data.restart.native_channel_owners.set(owners).is_ok());
    let mut pick = NodePickerPending {
        owner: 42.into(),
        target_channel_id: parent.into(),
        revision: 0,
        operation: Uuid::new_v4(),
        provider: provider.as_str().into(),
        updated_at: Instant::now(),
    };
    let mut cleared = false;
    if provider == ProviderKind::Codex {
        let mut agy = discord::make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
        Arc::get_mut(&mut agy).unwrap().provider = ProviderKind::Antigravity;
        let pick = NodePickerPending {
            provider: agy.provider.as_str().into(),
            ..pick.clone()
        };
        let shared = agy;
        assert!(
            movement::apply(IdleClear(&http, &shared), &pick, Some(B), &mut cleared)
                .await
                .is_err()
        );
        assert!(!cleared);
        assert!(
            homes::read(
                &rig.pool,
                &OwnerIdentity::new(&pick.provider, &parent.to_string())
            )
            .await
            .unwrap()
            .is_none()
        );
    }
    assert!(
        discord::mailbox_try_start_turn(
            &shared,
            channel.into(),
            Arc::new(discord::CancelToken::new()),
            pick.owner,
            88.into()
        )
        .await
    );
    assert!(
        movement::apply(IdleClear(&http, &shared), &pick, Some(B), &mut cleared)
            .await
            .is_err()
    );
    assert!(!cleared);
    assert!(
        homes::read(
            &rig.pool,
            &OwnerIdentity::new(&pick.provider, &parent.to_string())
        )
        .await
        .unwrap()
        .is_none()
    );
    shared
        .mailbox(channel.into())
        .finish_turn(shared.queue_persistence_context(&provider))
        .await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    let first = rig.record();
    let gate = shared.dispatch.admission_gate(channel);
    let marker = || {
        use crate::services::tui_prompt_dedupe::binding_context::{
            SpawnNonceMarker, observe_spawn_nonce_marker,
        };
        match observe_spawn_nonce_marker(&first.owner.logical_key) {
            SpawnNonceMarker::Absent => Ok(false),
            SpawnNonceMarker::Known(_) => Ok(true),
            SpawnNonceMarker::Unreadable => Err("local marker unreadable".into()),
        }
    };
    {
        let outbound = pick.clone();
        let moving = movement::apply(IdleClear(&http, &shared), &outbound, Some(B), &mut cleared);
        tokio::pin!(moving);
        assert!(futures::poll!(&mut moving).is_pending());
        let incoming = gate.read_owned();
        tokio::pin!(incoming);
        assert!(futures::poll!(&mut incoming).is_pending());
        assert!(matches!(moving.await.unwrap(), WriteOutcome::Applied(_)));
        let admitted = incoming.await;
        placement(&rig.pool, &pick, channel, B).await;
        config.cluster.instance_id = Some(B.into());
        let _b = boot(&config);
        let _id = local(B);
        execution::read_observation(&rig.pool, &pick.provider, channel, B, marker)
            .await
            .map_err(|e| e.reason)
            .unwrap()
            .unwrap();
        rig.on_local_node();
        rig.answers_on(&other);
        assert_eq!(rig.turn(), Ok(()));
        let second = rig.record();
        assert_eq!(second.owner.owner_node, B);
        assert_ne!(second.execution_nonce, first.execution_nonce);
        assert_eq!(other.world().sessions.len(), 1);
        assert_eq!(other.world().sessions[0].typed.len(), 1);
        assert!(!rig.core(kind).world().sessions[0].live);
        drop(admitted);
        pick.revision = 1;
        pick.operation = Uuid::new_v4();
        if rollback {
            sqlx::query("ALTER TABLE channel_home_preferences ADD CONSTRAINT reject_return CHECK(home_instance_id <> 'test-node')").execute(&rig.pool).await.unwrap();
        }
        let mut cleared = false;
        let result =
            movement::apply(IdleClear(&http, &shared), &pick, Some(NODE), &mut cleared).await;
        assert!(cleared);
        if rollback {
            assert!(result.is_err());
            placement(&rig.pool, &pick, channel, B).await;
            assert_eq!(rig.record().owner.owner_node, B);
            return;
        }
        assert!(matches!(result.unwrap(), WriteOutcome::Applied(_)));
    }
    placement(&rig.pool, &pick, channel, NODE).await;
    execution::read_observation(&rig.pool, &pick.provider, channel, NODE, marker)
        .await
        .map_err(|e| e.reason)
        .unwrap()
        .unwrap();
    rig.on_local_node();
    assert_eq!(rig.turn(), Ok(()));
    assert_eq!(rig.record().owner.owner_node, NODE);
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
async fn claude_opens_a_new_session_on_each_node_and_back_pg() {
    exercise(
        HostKind::HerdrCore,
        ProviderKind::Claude,
        7930701,
        None,
        false,
    )
    .await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_input_waits_for_selection_and_failed_return_keeps_custody_pg() {
    exercise(HostKind::Rex, ProviderKind::Codex, 7930702, None, true).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_child_blocks_parent_then_reopens_at_inherited_home_pg() {
    exercise(
        HostKind::HerdrCore,
        ProviderKind::Claude,
        7930703,
        Some(7930704),
        false,
    )
    .await;
}
