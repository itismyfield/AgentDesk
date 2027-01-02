use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use adk_discord::connect::answer_host;

use super::*;
use crate::domain::{ids::ChannelId, provider::ProviderKind};
use crate::services::chat;
use crate::services::tui_o::{
    channel_policy::BootChannels, cutover, shadow::ShadowProvider, store::OStore, writer::host,
};

mod direct;

const PARENT: u64 = 4242;

async fn route_input(
    pool: &sqlx::PgPool,
    provider: &str,
    child: u64,
    parent: u64,
    message: &str,
    text: &str,
) -> (i64, crate::db::replay_disposition::write::CanonicalInput) {
    use crate::services::cluster::intake_router_hook::{
        self as router, IntakeRouterDecision, IntakeRoutingMode,
    };
    let channel = child.to_string();
    let policy = parent.to_string();
    let mut ctx = router::pg_tests::ctx_for_channel(IntakeRoutingMode::Enforce, &channel);
    ctx.leader_instance_id = "gateway";
    ctx.policy_channel_id = &policy;
    ctx.provider = provider;
    ctx.verified_human = true;
    ctx.user_msg_id = message;
    ctx.user_text = text;
    let decision = router::try_route_intake(pool, &ctx).await;
    let IntakeRouterDecision::Forwarded { outbox_id, .. } = decision else {
        panic!("{decision:?}");
    };

    let input = chat::input::replay_admission::discord_input(
        provider,
        child,
        message.parse().unwrap(),
        [],
        text,
    );
    (outbox_id, input)
}

#[tokio::test]
async fn stopping_a_project_thread_keeps_queued_input_for_one_reply_pg() {
    use crate::db::intake_outbox as outbox;
    use crate::services::cluster::{
        intake_router_hook::owner_record::{cleanup, input_start, output},
        intake_worker::test_executor::request,
    };
    use crate::services::turn_cancel_queue_guard::record_cancelled_inputs;
    use adk_chat::services::chat::input::start::worker_replay_admission;

    for (provider, parent, receipt_first) in [
        ("claude", PARENT, false),
        ("codex", 4343, true),
        ("antigravity", 4444, false),
    ] {
        let (mut world, config) = remote_stage(provider, parent).await;
        let node = world.node;
        let _local = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            node.as_ref(),
        );
        let _agy = (provider == "antigravity")
            .then(crate::services::agy_acp::relay::steering_tests::enable);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let boot = || cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let first = boot();
        wake_worker(&world).await;
        let turn = world.try_turn().unwrap();
        let child = turn.channel;
        let channel = child.to_string();
        let pool = &world.site.pool.clone();
        super::ready_input_worker(pool, node, provider).await;
        let kind = ProviderKind::from_str(provider).unwrap();
        let mut shared =
            chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = kind.clone();
        let claim = || outbox::claim_pending_for_target(pool, node, provider, "consumer");
        let receive = async |id: i64, text: &str, queued: bool| {
            let row = claim().await.unwrap().unwrap();
            assert_eq!(row.id, id);
            assert_eq!(row.user_text, text);
            assert!(
                outbox::mark_accepted(pool, row.id, "consumer")
                    .await
                    .unwrap()
            );
            assert!(
                outbox::mark_spawned(pool, row.id, "consumer")
                    .await
                    .unwrap()
            );
            let req = request(&row);
            assert_eq!(worker_replay_admission(&shared, &req, queued).await, None);
            assert!(outbox::mark_done(pool, row.id, "consumer").await.unwrap());
            req
        };
        let text = "보류 중에 취소할 질문";
        let (id, input) = route_input(pool, provider, child, parent, "940000007438120", text).await;
        let cancel = receive(id, text, true).await;
        let mut waiting = vec![(id, input)];
        let messages = [
            ("940000007438121", "중단 뒤에도 답해 주세요"),
            ("940000007438122", "두 번째 질문"),
        ];
        let count = if provider == "claude" { 2 } else { 1 };
        for (message, text) in &messages[..count] {
            let (id, input) = route_input(pool, provider, child, parent, message, text).await;
            receive(id, text, true).await;
            waiting.push((id, input));
        }
        if receipt_first {
            world.leave(&turn).await;
            let text = "이미 답변을 시작한 글";
            let (id, _) = route_input(pool, provider, child, parent, "940000007438123", text).await;
            receive(id, text, false).await;
        }
        world
            .site
            .done(
                "POST",
                "/projects/remote/stop",
                json!({"mode":"immediate","reason":"점검"}),
            )
            .await;
        let leader = Engine {
            node: "here".into(),
            ..tick_engine(&world, Some(world.bots()))
        };
        leader.tick(&config).await.unwrap();
        let admit = async |index: usize, front: u64| {
            let relay = crate::services::session_host::surface_policy::uses_relay(&kind, child);
            input_start::admit_source(
                pool,
                &waiting[index].1,
                None,
                Some((json!(["queue", front, 123]), relay)),
                cutover::intake_route::input_writer,
            )
            .await
            .unwrap()
            .unwrap()
        };
        for index in 0..waiting.len() {
            let queued = admit(index, 1).await;
            assert_eq!(queued.routing_state, "held");
            assert!(queued.waiting && !queued.local);
        }
        let item = chat::input::input_payload::owned_original(&cancel, false, vec![], false);
        let missing =
            record_cancelled_inputs(Some(pool), cancel.channel_id, &[&item], "cancel_queued").await;
        assert!(missing.is_empty());
        assert_eq!(admit(0, 1).await.routing_state, "superseded");
        cleanup::advance_pending(pool, provider).await.unwrap();
        assert!(claim().await.unwrap().is_none());
        if !receipt_first {
            world
                .finish_turn(&turn, crate::db::turns::TerminalOutcome::Cancelled)
                .await;
        }
        wake_worker(&world).await;
        leader.tick(&config).await.unwrap();
        assert_eq!(
            world.site.get("/projects/remote").await["project"]["control"],
            "stopped"
        );
        cleanup::advance_pending(pool, provider).await.unwrap();
        assert!(claim().await.unwrap().is_none());
        wake_worker(&world).await;
        assert!(world.quiet());
        world
            .site
            .done(
                "POST",
                "/projects/remote/resume",
                json!({"reason":"입력 재개"}),
            )
            .await;
        drop(first);
        let _restart = boot();
        let io = chat::outbound::channel::turn_io(&world.discord.http);
        chat::session_runtime::read_thread_parent(&io, ChannelId::new(child))
            .await
            .unwrap();
        chat::recovery::boot::owner_execution::prepare(&kind, Some(pool)).await;
        let scope = output::Scope {
            pool: pool.clone(),
            provider: provider.into(),
            execution: chat::agy_delivery::projection::execution_of(child, provider),
        };
        assert!(
            scope
                .execution_origin(child)
                .unwrap()
                .start_prompt(pool)
                .await
                .is_err()
        );
        for (index, (id, input)) in waiting.iter().enumerate().skip(1) {
            cleanup::advance_pending(pool, provider).await.unwrap();
            let req = receive(*id, &input.original_text, true).await;
            assert!(admit(index, 1).await.local);
            let origin = output::source_origin(
                Some(pool),
                provider,
                &channel,
                &req.user_msg_id.get().to_string(),
                Some(*id),
            )
            .await
            .unwrap()
            .unwrap();
            origin.start_prompt(pool).await.unwrap();
            assert!(!admit(index, 2).await.local);
            assert!(
                worker_replay_admission(&shared, &req, false)
                    .await
                    .is_some()
            );
            deliver_final_reply(child, &scope, Some(&origin)).await;
        }
        cleanup::advance_pending(pool, provider).await.unwrap();
        assert!(claim().await.unwrap().is_none());
        assert!(world.quiet());
        world.site.close().await;
    }
}

pub(super) async fn reassign_thread(world: &World, config: &Config) {
    let item = world.site.get("/projects/remote/items/design").await;
    let uid = item["item"]["uid"].as_str().unwrap().parse().unwrap();
    crate::db::projects::runs::change(
        &world.site.pool,
        &config.workspaces,
        uid,
        false,
        "planner",
        |open| {
            let run = open.case.runs.iter_mut().find(|run| run.open()).unwrap();
            run.node_id = Some("elsewhere".into());
            Ok(())
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn reassigned_project_thread_returns_claimed_input_to_the_queue_pg() {
    use crate::db::intake_outbox as outbox;
    use crate::services::cluster::intake_router_hook::owner_record::cleanup;

    let provider = "claude";
    let (mut world, config) = remote_stage(provider, PARENT).await;
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let _boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    wake_worker(&world).await;
    let child = world.try_turn().unwrap().channel;
    let pool = &world.site.pool;
    let node = world.node;
    super::ready_input_worker(pool, node, provider).await;
    let (delivery, _) = route_input(
        pool,
        provider,
        child,
        PARENT,
        "940000007438124",
        "단계가 옮겨져도 남을 질문",
    )
    .await;
    let old = outbox::claim_pending_for_target(pool, node, provider, "old")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.id, delivery);
    reassign_thread(&world, &config).await;
    assert!(!outbox::mark_accepted(pool, old.id, "old").await.unwrap());
    cleanup::advance_pending(pool, provider).await.unwrap();
    let fresh = outbox::claim_pending_for_target(pool, node, provider, "new")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.id, old.id);
    assert_eq!(fresh.user_text, old.user_text);
    assert_ne!(fresh.owner_generation, old.owner_generation);
    world.site.close().await;
}

#[tokio::test]
async fn unverified_project_thread_ends_once_with_a_reason_pg() {
    let (mut world, config) = remote_stage("claude", PARENT).await;
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let _boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    world.deleted.store(5000, Ordering::SeqCst);
    wake_worker(&world).await;
    wake_worker(&world).await;
    let item = world.site.get("/projects/remote/items/design").await;
    let runs = world.runs(&item["item"]).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["outcome"], "errored");
    assert_eq!(
        runs[0]["evidence"]["error"],
        "이 스레드가 배정된 부모 채널에 속하는지 확인하지 못했습니다."
    );
    assert!(world.quiet());
    world.site.close().await;
}

#[test]
fn resumed_project_thread_relay_started_without_a_terminal_pg() {
    if let Some(served) = crate::services::agy_acp::relay::launch::run_from_env(|_, _| {}) {
        served.unwrap();
        return;
    }
    run_thread(
        concat!(
            module_path!(),
            "::resumed_project_thread_relay_started_without_a_terminal_pg"
        ),
        None,
    );
}

#[test]
fn project_thread_starts_when_its_parent_chose_an_engine_from_another_computer_pg() {
    if let Some(served) = crate::services::agy_acp::relay::launch::run_from_env(|_, _| {}) {
        served.unwrap();
        return;
    }
    run_thread(
        concat!(
            module_path!(),
            "::project_thread_starts_when_its_parent_chose_an_engine_from_another_computer_pg"
        ),
        Some(StartFault::ParentEngine),
    );
}

#[test]
fn project_thread_keeps_a_locally_available_parent_engine_pg() {
    run_thread(
        concat!(
            module_path!(),
            "::project_thread_keeps_a_locally_available_parent_engine_pg"
        ),
        Some(StartFault::LocalParentEngine),
    );
}

#[test]
fn missing_adapter_stops_project_and_notifies_thread_once_pg() {
    run_thread(
        concat!(
            module_path!(),
            "::missing_adapter_stops_project_and_notifies_thread_once_pg"
        ),
        Some(StartFault::Adapter),
    );
}

#[test]
fn queued_project_login_failure_returns_to_planner_once_pg() {
    if let Some(served) = crate::services::agy_acp::relay::launch::run_from_env(|_, _| {}) {
        served.unwrap();
        return;
    }
    run_thread(
        concat!(
            module_path!(),
            "::queued_project_login_failure_returns_to_planner_once_pg"
        ),
        Some(StartFault::Login),
    );
}

#[test]
fn a_refused_project_setting_waits_once_until_the_parent_setting_changes_pg() {
    if let Some(served) = crate::services::agy_acp::relay::launch::run_from_env(|_, _| {}) {
        served.unwrap();
        return;
    }
    run_thread(
        concat!(
            module_path!(),
            "::a_refused_project_setting_waits_once_until_the_parent_setting_changes_pg"
        ),
        Some(StartFault::Setting { stop: false }),
    );
}

#[test]
fn stopping_a_project_that_waits_for_a_setting_ends_the_run_without_sending_pg() {
    if let Some(served) = crate::services::agy_acp::relay::launch::run_from_env(|_, _| {}) {
        served.unwrap();
        return;
    }
    run_thread(
        concat!(
            module_path!(),
            "::stopping_a_project_that_waits_for_a_setting_ends_the_run_without_sending_pg"
        ),
        Some(StartFault::Setting { stop: true }),
    );
}

enum StartFault {
    Setting { stop: bool },
    Activation,
    Adapter,
    Login,
    ParentEngine,
    LocalParentEngine,
}

fn run_thread(name: &'static str, fault: Option<StartFault>) {
    if cutover::test_override::isolated_binding_case(name) {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(Box::pin(resume_thread(fault)));
            })
            .unwrap()
            .join()
            .unwrap()
    }
}

#[test]
fn repeated_project_thread_activation_failure_stops_with_a_reason_pg() {
    run_thread(
        concat!(
            module_path!(),
            "::repeated_project_thread_activation_failure_stops_with_a_reason_pg"
        ),
        Some(StartFault::Activation),
    );
}

fn claude_fixture(root: &Path, fault: Option<&StartFault>) -> crate::config::TestEnvVarGuard {
    use crate::services::claude_command::ClaudeBinary;
    let program = |name: &str, body: &str| {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let reply = if matches!(fault, Some(StartFault::Login)) {
        r#"printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"@agentclientprotocol/claude-agent-acp"},"agentCapabilities":{}}}'
while IFS= read -r request; do
    case "$request" in
        *'"method":"session/new"'*)
            printf '%s\n' "$request" >> "$0.rejected"
            printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"authentication required"}}' ;;
    esac
done"#
    } else if matches!(fault, Some(StartFault::Setting { .. })) {
        r#"printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"@agentclientprotocol/claude-agent-acp"},"agentCapabilities":{}}}'
while IFS= read -r request; do
    id=$(printf '%s' "$request" | sed 's/.*"id":\([0-9]*\).*/\1/')
    case "$request" in
        *'"method":"session/new"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","configOptions":[{"id":"mode","type":"select","currentValue":"bypassPermissions","options":[{"value":"bypassPermissions"}]},{"id":"model","type":"select","currentValue":"default","options":[{"value":"default"},{"value":"unavailable"}]}]}}\n' "$id" ;;
        *'"method":"session/set_config_option"'*)
            printf '%s\n' "$request" >> "$0.refused"
            printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"Invalid params"}}\n' "$id" ;;
        *'"method":"session/prompt"'*)
            printf '%s\n' "$request" >> "$0.prompted" ;;
        *'"id"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
    esac
done"#
    } else {
        ""
    };
    let cli = program(
        "claude",
        &format!(
            r#"if [ "$1" = "--version" ]; then echo 9.9.9; exit; fi
IFS= read -r request && printf '%s\n' "$request" >> "$0.started"
{reply}"#
        ),
    );
    if !matches!(fault, Some(StartFault::Adapter)) {
        program(
            "acp-agents/node_modules/.bin/claude-agent-acp",
            r#"printf 'start\n' >> "$CLAUDE_CODE_EXECUTABLE.invoked"
exec "$CLAUDE_CODE_EXECUTABLE""#,
        );
    }
    crate::services::agy_acp::CLAUDE_CLI
        .get_or_init(|| || ClaudeBinary::resolve().map(|(_, cli)| cli));
    crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CLAUDE_PATH",
        &cli,
    )
}

async fn resume_thread(fault: Option<StartFault>) {
    let setting = matches!(fault, Some(StartFault::Setting { .. }));
    let (mut world, mut config) = if setting {
        let world = World::worker_sessions("worker").await;
        assigned_stage(world, "claude", PARENT, "worker").await
    } else {
        remote_stage("claude", PARENT).await
    };
    let _instance = setting.then(|| {
        let set = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock;
        set("AGENTDESK_INSTANCE_ID", world.node.as_ref())
    });
    chat::local_api::init(world.port, Some(world.site.pool.clone()));
    if matches!(fault, Some(StartFault::ParentEngine)) {
        config.session_hosts =
            serde_json::from_value(json!({"herdr_core": {"endpoints": {"local": {
                "socket_path": world.tools.path().join("hc.sock"), "execution_node": world.node
            }}}}))
            .unwrap();
    }
    if matches!(fault, Some(StartFault::LocalParentEngine)) {
        config.session_hosts = serde_json::from_value(json!({
            "herdr_core": {"endpoints": {"local": {
                "socket_path": world.tools.path().join("hc.sock"), "execution_node": world.node
            }}},
            "rex": {"endpoints": {"local_rex": {
                "socket_path": world.tools.path().join("rex.sock"), "execution_node": world.node
            }}}
        }))
        .unwrap();
    }
    crate::config::session_hosts::install(&config).unwrap();
    if matches!(
        fault,
        Some(StartFault::ParentEngine | StartFault::LocalParentEngine)
    ) {
        use crate::domain::host_observation::HostKind;
        use crate::services::session_host::terminal_switch::restore_choices;
        let pool = &world.site.pool;
        chat::runtime_store::channel_prefs::end_terminal_move(
            pool,
            PARENT,
            Some(HostKind::Rex.as_str()),
        )
        .await
        .unwrap();
        restore_choices(pool).await.unwrap();
    }
    let first = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    world.busy.store(true, Ordering::SeqCst);
    wake_worker(&world).await;
    let path = "/projects/remote";
    let item = world.site.get("/projects/remote/items/design").await["item"].take();
    let run = &world.runs(&item).await[0];
    assert_eq!(run["state"], "consumed");
    let thread = run["evidence"]["thread_id"].as_str().unwrap();
    let child = thread.parse::<u64>().unwrap();
    let leader = Engine {
        node: "here".into(),
        ..tick_engine(&world, Some(world.bots()))
    };
    world
        .site
        .done(
            "POST",
            "/projects/remote/stop",
            json!({"mode":"immediate","reason":"점검"}),
        )
        .await;
    poll_within(
        async || {
            leader.tick(&config).await.unwrap();
            wake_worker(&world).await;
            let project = world.site.get(path).await;
            (project["project"]["control"] == "stopped")
                .then_some(())
                .ok_or_else(|| project.to_string())
        },
        WAIT_CAP,
        "stop before the first turn",
    )
    .await
    .unwrap();
    assert_eq!(world.runs(&item).await[0]["outcome"], "cancelled");
    drop(first);
    crate::services::tui_o::channel_policy::install(&config).unwrap();
    let root = crate::config::runtime_root().unwrap();
    let _cli = claude_fixture(&root, fault.as_ref());
    let _rest = chat::test_fixtures::rest_for_test(world.discord.http.clone());
    let registry = Arc::new(chat::outbound::registry::new_registry());
    let mut shared = chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
        world.site.pool.clone(),
    ));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.health_registry = Arc::downgrade(&registry);
    data.api_port = world.port;
    data.settings.get_mut().allowed_channel_ids = vec![PARENT];
    data.http.cached_bot_token.set("test-token".into()).unwrap();
    if setting {
        let models = &data.overrides.model_overrides;
        models.insert(ChannelId::new(PARENT), "old-local-value".into());
    }
    let owner = ParentOwner::default();
    let _peer = match setting {
        true => Some(owner.serve(&world, &mut config).await),
        false => None,
    };
    chat::finish::native_prepare::fixtures::activate(&shared, &root);
    chat::host_defer_gate::tests::map_channel(&shared, ChannelId::new(PARENT), "일감").await;
    chat::agy_delivery::boot_recovery::scan_journal_custody(&ProviderKind::Claude).unwrap();
    registry
        .register_worker("claude".into(), shared.clone())
        .await;
    world
        .site
        .done("POST", "/projects/remote/resume", json!({"reason":"재개"}))
        .await;
    leader.tick(&config).await.unwrap();
    leader.tick(&config).await.unwrap();
    let start_writer = || {
        host::start_managed(
            ShadowProvider::Claude,
            false,
            answer_host::execution_candidates(),
            || {
                answer_host::parts_with_rest(
                    &shared,
                    &ProviderKind::Claude,
                    config.tui_o.as_ref(),
                    Some(world.discord.http.clone()),
                )
            },
        )
        .pop()
    };
    if matches!(fault, Some(StartFault::Activation)) {
        use crate::services::tui_o::writer::activation::test_hook::{self, Step};
        world.busy.store(true, Ordering::SeqCst);
        wake_worker(&world).await;
        for _ in 0..3 {
            test_hook::set(child, Step::BeforeWrite, || Err("write unavailable".into()));
            let writer = start_writer().unwrap();
            tokio::time::timeout(WAIT_CAP, writer.into_detached())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(start_writer().is_none());
        wake_worker(&world).await;
        wake_worker(&world).await;
        let runs = world.runs(&item).await;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1]["evidence"]["thread_id"], thread);
        assert_eq!(runs[1]["outcome"], "errored");
        assert!(runs[1]["evidence"]["turn_id"].is_null());
        assert_eq!(
            runs[1]["evidence"]["error"],
            "스레드의 답변 게시 기록을 초기화하지 못해 세 번 시도한 뒤 멈췄습니다."
        );
        assert!(world.quiet());
        world.site.close().await;
        return;
    }
    crate::services::cluster::node_registry::bootstrap(&config, Some(world.site.pool.clone()))
        .await;
    let engine = tick_engine(&world, Some(registry.clone()));
    let worker = Box::pin(run_worker_until(&world, engine, async {
        if !matches!(fault, Some(StartFault::Adapter)) {
            let local = matches!(fault, Some(StartFault::LocalParentEngine));
            expect_relay_start(&world, &item, child, &root, local).await;
        }
    }));
    let writer = poll_within(
        async || start_writer().ok_or_else(|| "no thread writer".to_string()),
        WAIT_CAP,
        "start the runner writer",
    );
    let ((), writer) = tokio::join!(worker, writer);
    let runs = world.runs(&item).await;
    let adapter_missing = matches!(fault, Some(StartFault::Adapter));
    assert_eq!(runs.len(), if adapter_missing { 3 } else { 2 });
    assert_eq!(runs[1]["evidence"]["thread_id"], thread);
    let writer = writer.unwrap();
    if matches!(fault, Some(StartFault::LocalParentEngine)) {
        writer.stop_and_join().await.unwrap();
        world.site.close().await;
        return;
    }
    if adapter_missing {
        let why = crate::services::agy_acp::MISSING_ADAPTER;
        assert_eq!(runs[1]["outcome"], "errored");
        assert_eq!(runs[1]["evidence"]["error"], why);
        assert!(runs[1]["evidence"]["turn_id"].is_null());
        leader.tick(&config).await.unwrap();
        wake_worker(&world).await;
        let runs = world.runs(&item).await;
        assert_eq!(runs.len(), 3, "{runs:?}");
        assert_eq!(runs[2]["kind"], "triage");
        assert_eq!(runs[2]["executor"]["type"], "decision");
        assert_eq!(runs[2]["target_run_id"], runs[1]["id"]);
        assert!(!root.join("claude.invoked").try_exists().unwrap());
        assert!(!root.join("claude.started").try_exists().unwrap());
        let mailbox = shared.mailbox(child.into());
        assert!(
            chat::queue::waiting_inputs::list_waiting_inputs(&mailbox)
                .await
                .unwrap()
                .is_empty()
        );
        let posts = world.discord.successful_requests_for(child);
        assert_eq!(posts.iter().filter(|body| body.contains(why)).count(), 1);
        writer.stop_and_join().await.unwrap();
        world.site.close().await;
        return;
    }
    if matches!(fault, Some(StartFault::Login)) {
        poll_within(
            async || {
                leader.tick(&config).await.unwrap();
                let card = world.site.get("/projects/remote/items/design").await;
                (card["item"]["pending"]["reason"] == "provider_login")
                    .then_some(())
                    .ok_or_else(|| card.to_string())
            },
            WAIT_CAP,
            "project login wait",
        )
        .await
        .unwrap();
        leader.tick(&config).await.unwrap();
        wake_worker(&world).await;
        let runs = world.runs(&item).await;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1]["outcome"], "not_started");
        assert!(runs[1]["started_at"].is_null());
        let rejected = std::fs::read_to_string(root.join("claude.rejected")).unwrap();
        assert_eq!(rejected.lines().count(), 1);
        let notices = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM message_outbox
             WHERE target = $1 AND reason_code = 'project_login'",
        )
        .bind(format!("channel:{PARENT}"))
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
        assert_eq!(notices, 1);
        assert!(
            chat::queue::waiting_inputs::list_waiting_inputs(&shared.mailbox(child.into()))
                .await
                .unwrap()
                .is_empty()
        );
        ended_inputs_leave_the_queue(&world, &shared, &registry, &runs, child).await;
    }
    if let Some(StartFault::Setting { stop }) = fault {
        refused_setting(
            &world,
            &config,
            &leader,
            (&shared, &registry),
            (&item, child),
            &owner,
            stop,
        )
        .await;
        writer.stop_and_join().await.unwrap();
        world.site.close().await;
        return;
    }
    let invoked = std::fs::read_to_string(root.join("claude.invoked")).unwrap();
    assert_eq!(invoked.lines().count(), 1);
    writer.stop_and_join().await.unwrap();
    world.site.close().await;
}

struct ParentOwner(Arc<std::sync::Mutex<Option<&'static str>>>);

impl Default for ParentOwner {
    fn default() -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some("unavailable"))))
    }
}

impl ParentOwner {
    async fn serve(&self, world: &World, config: &mut Config) -> impl Sized + use<> {
        use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let node = crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(origin.clone()),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
        };
        config.cluster.nodes.insert("gateway".into(), node);
        install(config.clone());
        sqlx::query(
            "INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at)
             VALUES ('gateway', 'online', $1, NOW() + INTERVAL '5 minutes')
             ON CONFLICT (instance_id) DO UPDATE SET status = 'online',
                 capabilities = EXCLUDED.capabilities,
                 last_heartbeat_at = EXCLUDED.last_heartbeat_at",
        )
        .bind(json!({"agentdesk_api":{"base_url":origin,"session_forwarding":true}}))
        .execute(&world.site.pool)
        .await
        .unwrap();
        let model = self.0.clone();
        let view = move || {
            let model = *model.lock().unwrap();
            std::future::ready(axum::Json(
                json!({"channel_id":PARENT.to_string(),"provider":"claude","model":model,
                    "effort":null,"available_models":[]}),
            ))
        };
        let path = format!("/api/channels/{PARENT}/settings");
        let app = axum::Router::new().route(&path, axum::routing::get(view));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        allow_loopback_for_test(address)
    }

    async fn change(&self, world: &World, model: Option<&'static str>) {
        *self.0.lock().unwrap() = model;
        crate::db::agents::wake_switch_receiver(&world.site.pool, PARENT)
            .await
            .unwrap();
    }
}

async fn refused_setting(
    world: &World,
    config: &Config,
    leader: &Engine,
    (shared, registry): (&Arc<chat::SharedData>, &Arc<chat::status::HealthRegistry>),
    (item, child): (&Value, u64),
    owner: &ParentOwner,
    stop: bool,
) {
    let root = crate::config::runtime_root().unwrap();
    chat::queue::spawn_turn_completion_idle_queue_listener(shared.clone(), shared.provider.clone());
    let lines = |name: &str| {
        std::fs::read_to_string(root.join(name)).map_or(0, |text| text.lines().count())
    };
    let told = || {
        let posts = world.discord.successful_requests_for(child);
        let told = posts.iter().filter(|body| body.contains("설정을 바꾸면"));
        told.count()
    };
    let notice = async || {
        (told() > 0)
            .then_some(())
            .ok_or_else(|| "no refusal notice".to_string())
    };
    poll_within(notice, WAIT_CAP, "refused setting notice")
        .await
        .unwrap();
    for _ in 0..8 {
        leader.tick(config).await.unwrap();
        wake_worker(world).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!((lines("claude.refused"), told()), (1, 1));
    let refused = std::fs::read_to_string(root.join("claude.refused")).unwrap();
    assert!(refused.contains("\"unavailable\""), "{refused}");
    let runs = world.runs(item).await;
    assert_eq!(runs.len(), 2);
    assert!(runs[1]["outcome"].is_null(), "{}", runs[1]);
    if stop {
        let body = json!({"mode":"immediate","reason":"점검"});
        world.site.done("POST", "/projects/remote/stop", body).await;
        poll_within(
            async || {
                leader.tick(config).await.unwrap();
                let engine = tick_engine(world, Some(registry.clone()));
                run_worker_until(world, engine, std::future::ready(())).await;
                let run = world.runs(item).await.pop().unwrap();
                (run["outcome"] == "cancelled")
                    .then_some(())
                    .ok_or_else(|| run.to_string())
            },
            WAIT_CAP,
            "cancelled setting wait",
        )
        .await
        .unwrap();
        let mailbox = shared.mailbox(child.into());
        let waiting = chat::queue::waiting_inputs::list_waiting_inputs(&mailbox).await;
        assert!(waiting.unwrap().is_empty());
    }
    for model in [Some("default"), None] {
        owner.change(world, model).await;
    }
    if !stop {
        let sent = async || {
            (lines("claude.prompted") > 0)
                .then_some(())
                .ok_or_else(|| "not sent".to_string())
        };
        poll_within(sent, WAIT_CAP, "input after the setting change")
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(lines("claude.prompted"), usize::from(!stop));
    assert_eq!(told(), 1);
}

async fn ended_inputs_leave_the_queue(
    world: &World,
    shared: &Arc<chat::SharedData>,
    registry: &Arc<chat::status::HealthRegistry>,
    runs: &[Value],
    channel: u64,
) {
    use crate::services::turn_orchestrator::{
        QueuePersistenceContext, queued_head::v2::origin::live_origins, test_support::queue_item,
    };
    let mailbox = shared.mailbox(channel.into());
    let context = QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
    mailbox
        .v2_ensure_channel(&context, channel.into())
        .await
        .unwrap();
    let ended = |run: &Value| format!("project-run:{}", run["id"].as_str().unwrap());
    let other = format!("project-run:{}", uuid::Uuid::new_v4());
    let inputs = [
        (910_000_000_001, None),
        (910_000_000_002, Some(ended(&runs[0]))),
        (910_000_000_003, Some(other.clone())),
        (910_000_000_004, Some(format!("{}:2", ended(&runs[1])))),
    ];
    for (id, origin) in &inputs {
        let metadata = origin
            .as_ref()
            .map(|origin| json!({"human_input": {"origin_id": origin}}));
        let context = json!({"origin": "headless", "metadata": metadata});
        let input = queue_item(channel, *id, 1, 5, format!("글 {id}"));
        mailbox
            .v2_admit_ticket_with_context(input, format!("ticket-{id}"), context)
            .await
            .unwrap();
    }
    assert_eq!(live_origins("claude", channel).unwrap().len(), 3);
    for _ in 0..2 {
        let engine = tick_engine(world, Some(registry.clone()));
        run_worker_until(world, engine, std::future::ready(())).await;
        let waiting = chat::queue::waiting_inputs::list_waiting_inputs(&mailbox)
            .await
            .unwrap();
        let ids: Vec<_> = waiting.iter().map(|input| input.message_id).collect();
        assert_eq!(ids, [inputs[2].0, inputs[0].0]);
        let origins = live_origins("claude", channel).unwrap();
        assert_eq!(origins, [(inputs[2].0, other.clone(), false)]);
    }
}

async fn expect_relay_start(
    world: &World,
    item: &Value,
    child: u64,
    root: &Path,
    parent_engine_is_local: bool,
) {
    let delivered = &world.runs(item).await[1];
    poll_within(
        async || {
            host::channel_accepts(child)
                .then_some(())
                .ok_or_else(|| format!("{:?}", host::channel_startup_failure(child)))
        },
        WAIT_CAP,
        "runner writer readiness",
    )
    .await
    .unwrap();
    let store = OStore::existing(root).unwrap();
    assert_eq!(
        store.read_init(child).unwrap().unwrap().policy_parent,
        Some(PARENT)
    );
    use crate::services::session_host::thread_host::{RecordedSeat, recorded_seat};
    let (parent, seat) = tokio::task::spawn_blocking(move || {
        let view = cutover::with_boot_channels(|boot| boot?.execution(child)).unwrap();
        assert!(view.permit.unwrap().project_run.is_some());
        let parent = cutover::writer_policy_channel(child);
        (parent, recorded_seat(child, parent, "claude"))
    })
    .await
    .unwrap();
    if parent_engine_is_local {
        use crate::domain::host_observation::HostKind;
        let engine = seat.as_ref().and_then(|seat| Some(seat.core()?.host));
        assert_eq!((parent, engine), (PARENT, Some(HostKind::Rex)));
        return;
    }
    let direct = matches!(seat, Some(RecordedSeat::Direct));
    let received = poll_within(
        async || {
            let line =
                std::fs::read_to_string(root.join("claude.started")).map_err(|e| e.to_string())?;
            serde_json::from_str::<Value>(&line).map_err(|e| e.to_string())
        },
        WAIT_CAP,
        "Claude process start",
    )
    .await;
    let run = &world.runs(item).await[1];
    let received = match received {
        Ok(request) => request,
        Err(error) => {
            use adk_chat::services::chat::input::start::test_support::owner_input::OwnerTurn;
            let invoked = root.join("claude.invoked").try_exists().unwrap();
            let delivery = OwnerTurn::drive_results(child);
            panic!(
                "{error}, Claude adapter invoked={invoked}, delivery={delivery:?}, state={}, outcome={}, reason={}",
                run["state"], run["outcome"], run["evidence"]["error"]
            )
        }
    };
    assert_eq!((parent, direct), (PARENT, true));
    assert_eq!(run["id"], delivered["id"]);
    assert_eq!(received["method"], "initialize");
}
