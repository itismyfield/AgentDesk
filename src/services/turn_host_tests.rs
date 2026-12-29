use crate::services::session_host;
use serde_json::Value;

use super::*;
use crate::config::session_hosts::force_for_test as force_hosts;
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};
use crate::services::hosted_admission::{Admission, force_for_test as force_admission};

const CHANNEL: u64 = 42_401;
const SESSION_KEY: &str = "claude/discord_0123456789abcdef/test-node:AgentDesk-claude-hosted";

async fn seed(pool: &PgPool, raw: Option<Value>) {
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind,
                               discord_token_hash, channel_id, hosted_execution)
         VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)
         ON CONFLICT (session_key) DO UPDATE SET hosted_execution = EXCLUDED.hosted_execution",
    )
    .bind(SESSION_KEY)
    .bind(&owner(&CHANNEL.to_string()).discord_token_hash)
    .bind(CHANNEL.to_string())
    .bind(raw)
    .execute(pool)
    .await
    .unwrap();
}

fn choose_screen(channel: u64) {
    use crate::domain::host_observation::HostKind;
    use crate::services::session_host::thread_host::{Mode, begin_move, end_switch};
    begin_move(channel, HostKind::HerdrCore, None, Some(Mode::Tui));
    end_switch(channel, true);
}

fn recorded(state: HostedState) -> Option<Value> {
    let record = record(&owner(&CHANNEL.to_string()), "nonce-1", state);
    Some(serde_json::to_value(record).unwrap())
}

fn refusal(host: TurnHost) -> HostedRefusal {
    match host {
        TurnHost::Refused(refusal) => refusal,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn configured_turn_refuses_provider_and_remote_endpoint_before_the_row_and_an_unread_row() {
    let _hosts = force_hosts(Some("mac-mini"), &[(CHANNEL, "mac-mini"), (7, "mac-book")]);
    let _open = force_admission(Admission::new(true, None));
    let judge = |provider: ProviderKind, channel| async move {
        refusal(for_turn(None, &provider, channel, Some(SESSION_KEY)).await)
    };
    assert_eq!(
        judge(ProviderKind::Unsupported("other".into()), CHANNEL).await,
        HostedRefusal::ProviderUnsupported {
            provider: "other".into()
        }
    );
    assert_eq!(
        judge(ProviderKind::Claude, 7).await,
        HostedRefusal::EndpointNotLocal {
            node: "mac-book".into()
        }
    );
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        assert!(matches!(
            judge(provider, CHANNEL).await,
            HostedRefusal::HostedRowUnreadable { .. }
        ));
    }
    let _unnamed = force_hosts(None, &[(CHANNEL, "mac-mini")]);
    assert_eq!(
        judge(ProviderKind::Claude, CHANNEL).await,
        HostedRefusal::EndpointNotLocal {
            node: "mac-mini".into()
        },
        "a node without cluster.instance_id runs no endpoint"
    );
    choose_screen(8);
    assert!(matches!(
        for_turn(None, &ProviderKind::Claude, 8, Some(SESSION_KEY)).await,
        TurnHost::Refused(HostedRefusal::HostUnconfigured)
    ));
}

#[tokio::test]
async fn a_direct_stream_turn_is_not_refused_for_a_missing_terminal_host() {
    use crate::domain::host_observation::HostKind;
    use crate::services::session_host::thread_host::{
        DIRECT_FOR_TEST, Mode, begin_move, end_switch,
    };
    let _hosts = force_hosts(Some("win"), &[]);
    for (channel, provider) in [
        (8_118_410, ProviderKind::Claude),
        (8_118_411, ProviderKind::Codex),
    ] {
        DIRECT_FOR_TEST.lock().unwrap().insert(channel);
        begin_move(channel, HostKind::HerdrCore, None, Some(Mode::Stream));
        end_switch(channel, true);
        let key = || async { Some(SESSION_KEY.to_owned()) };
        let refusal = intake_refusal_before_turn(None, &provider, channel, key).await;
        DIRECT_FOR_TEST.lock().unwrap().remove(&channel);
        assert!(
            matches!(
                refusal,
                None | Some(HostedRefusal::ProviderUnsupported { .. })
            ),
            "{refusal:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unconfigured_channel_with_a_hosted_row_is_refused_and_a_configured_one_needs_a_readable_row_pg()
 {
    choose_screen(CHANNEL);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let judge = || {
        for_turn(
            Some(&pool),
            &ProviderKind::Claude,
            CHANNEL,
            Some(SESSION_KEY),
        )
    };
    assert!(matches!(read_row(Some(&pool), None).await, Ok(None)));
    assert!(read_row(None, None).await.is_err());
    assert_eq!(
        refusal(judge().await),
        HostedRefusal::HostUnconfigured,
        "no sessions row"
    );
    for (raw, expected) in [
        (None, None),
        (recorded(HostedState::Retired), None),
        (
            recorded(HostedState::Pending),
            Some(Some(HostedState::Pending)),
        ),
        (recorded(HostedState::Bound), Some(Some(HostedState::Bound))),
        (Some(serde_json::json!({"schema": 99})), Some(None)),
    ] {
        seed(&pool, raw.clone()).await;
        match (judge().await, expected) {
            (TurnHost::Refused(HostedRefusal::HostUnconfigured), None) => {}
            (TurnHost::Refused(HostedRefusal::HostedUnconfigured { state }), Some(want)) => {
                assert_eq!(state, want, "{raw:?}")
            }
            (host, _) => panic!("{raw:?}: {host:?}"),
        }
    }

    let _hosts = session_hosts::force_at_for_test(
        Some("test-node"),
        &[(CHANNEL, "test-node")],
        "/adk/hosted.sock",
        Some("hosted.default"),
    );
    let _off = force_admission(Admission::new(false, None));
    assert!(matches!(
        refusal(judge().await),
        HostedRefusal::HostedRowUnreadable { .. }
    ));
    seed(&pool, recorded(HostedState::Bound)).await;
    let channel_id: String =
        sqlx::query_scalar("SELECT channel_id FROM sessions WHERE session_key = $1")
            .bind(SESSION_KEY)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        channel_id == "42401",
        "the Bound session must use channel 42401"
    );
    assert_eq!(
        refusal(judge().await),
        HostedRefusal::AdmissionStopped {
            cause: StopCause::Env
        }
    );
    pool.close().await;
    assert!(read_row(Some(&pool), Some(SESSION_KEY)).await.is_err());
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unconfigured_tui_refuses_without_refusing_nonterminal_channel_input_pg() {
    choose_screen(CHANNEL);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _local = force_hosts(Some("test-node"), &[]);
    let judge = async |provider: &ProviderKind, mode| {
        for_key(Some(&pool), provider, CHANNEL, Some(SESSION_KEY), mode).await
    };
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        for state in [None, Some(HostedState::Retired)] {
            seed(&pool, state.and_then(recorded)).await;
            assert!(matches!(
                judge(&provider, ExecutionMode::NonTerminal).await,
                TurnHost::NonTerminal
            ));
            assert_eq!(
                refusal(judge(&provider, ExecutionMode::Interactive).await),
                HostedRefusal::HostUnconfigured
            );
        }
        for state in [HostedState::Pending, HostedState::Bound] {
            seed(&pool, recorded(state)).await;
            for mode in [ExecutionMode::Interactive, ExecutionMode::NonTerminal] {
                assert_eq!(
                    refusal(judge(&provider, mode).await),
                    HostedRefusal::HostedUnconfigured { state: Some(state) },
                );
            }
        }
    }
    seed(&pool, None).await;
    {
        let _mapped = force_hosts(Some("test-node"), &[(CHANNEL, "test-node")]);
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            assert!(matches!(
                judge(&provider, ExecutionMode::NonTerminal).await,
                TurnHost::NonTerminal
            ));
        }
    }
    pool.close().await;
    assert!(matches!(
        refusal(judge(&ProviderKind::Claude, ExecutionMode::NonTerminal).await),
        HostedRefusal::HostedRowUnreadable { .. },
    ));
    db.drop().await;
}

#[test]
fn turn_host_writer_judgement_matches_the_writer_for_any_live_entry() {
    use crate::services::tui_o::writer::actor::Owing;
    use crate::services::tui_o::writer::host::{
        OwedView, initial_fresh_refusal, process_readiness,
    };
    let channel = 8_181_115_001;
    let owing = Owing::default();
    let owed = OwedView {
        published: owing.published.subscribe(),
        demand: owing.demand.clone(),
    };
    process_readiness().track_owed_for_test(channel, owed);
    let writer = initial_fresh_refusal(channel);
    assert_ne!(writer, Some("host_missing"), "the entry is live");
    assert_eq!(writer_refusal(channel), writer);
    assert_eq!(writer_refusal(channel + 1), Some("host_missing"));
}

#[tokio::test]
async fn the_first_judgement_distinguishes_nonhosted_parent_from_unknown_relation() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (parent, child, tmux_child, held) = (8_118_300, 8_118_301, 8_118_302, 8_118_303);
    let _hosts = force_hosts(Some("mac-mini"), &[(parent, "mac-mini")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let _tmux = force_relation_for_test(tmux_child, Relation::Child { parent: 8_118_399 });
    let _held = force_relation_for_test(held, Relation::Unresolved);
    choose_screen(tmux_child);
    choose_screen(8_118_304);
    let keys = AtomicUsize::new(0);
    let judged = async |channel: u64| {
        let before = keys.load(Ordering::Relaxed);
        let key = || async {
            keys.fetch_add(1, Ordering::Relaxed);
            Some(SESSION_KEY.to_owned())
        };
        let refusal = refusal_before_turn(
            None,
            &ProviderKind::Claude,
            channel,
            key,
            ExecutionMode::Interactive,
        )
        .await;
        (refusal, keys.load(Ordering::Relaxed) - before)
    };
    assert!(matches!(
        judged(tmux_child).await,
        (Some(HostedRefusal::HostUnconfigured), 1)
    ));
    assert_eq!(
        judged(8_118_304).await,
        (Some(HostedRefusal::HostUnconfigured), 1)
    );
    assert!(judged(held).await.0.is_some());
    assert_eq!(judged(child).await.1, 1);
    assert_eq!(judged(parent).await.1, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_threads_final_judgement_is_recorded_for_its_synchronous_readers_pg() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{Execution, current_execution_cached};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (8_118_310, 8_118_311);
    let _hosts = force_hosts(Some("mac-mini"), &[(parent, "mac-mini")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    assert_eq!(current_execution_cached(child), Execution::Unknown);
    let judge = || for_turn(Some(&pool), &ProviderKind::Claude, child, Some(SESSION_KEY));
    assert!(matches!(
        judge().await,
        TurnHost::Refused(_) | TurnHost::Hosted(_)
    ));
    assert_eq!(current_execution_cached(child), Execution::Unknown);
    seed(&pool, recorded(HostedState::Pending)).await;
    assert!(matches!(judge().await, TurnHost::Refused(_)));
    assert_eq!(current_execution_cached(child), Execution::Unknown);
    pool.close().await;
    db.drop().await;
}

pub(crate) fn bound_on_forced_endpoint(
    channel: u64,
    node: &str,
    socket: &std::path::Path,
) -> Option<Value> {
    let mut owner = owner(&channel.to_string());
    owner.owner_node = node.into();
    owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    bound_for_owner(&owner, socket)
}

fn bound_for_owner(owner: &HostedOwner, socket: &std::path::Path) -> Option<Value> {
    let mut record = record(owner, "nonce-bound", HostedState::Bound);
    record.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
    let location = record.location.as_mut().unwrap();
    location.execution_node = owner.owner_node.clone();
    location.endpoint_config_key = format!("{}-endpoint", owner.owner_node);
    location.socket_addr = socket.display().to_string();
    location.host = session_host::HostKind::HerdrCore.as_str().into();
    location.pane_id = "t0".into();
    location.named_session = crate::domain::provider::naming::build_hosted_session_name(
        owner.channel_id.parse().unwrap(),
    );
    Some(serde_json::to_value(record).unwrap())
}

pub(crate) async fn seed_channel(pool: &PgPool, channel: u64, raw: Option<Value>) {
    seed_owned(pool, SESSION_KEY, &owner(&channel.to_string()), raw).await;
}

async fn seed_owned(pool: &PgPool, key: &str, owner: &HostedOwner, raw: Option<Value>) {
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind,
                               discord_token_hash, channel_id, hosted_execution)
         VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5)
         ON CONFLICT (session_key) DO UPDATE SET hosted_execution = EXCLUDED.hosted_execution,
                                                 channel_id = EXCLUDED.channel_id",
    )
    .bind(key)
    .bind(&owner.provider)
    .bind(&owner.discord_token_hash)
    .bind(&owner.channel_id)
    .bind(raw)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_refused_over_a_verified_bound_thread_keeps_its_recorded_pane_pg() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{Execution, current_execution_cached};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (8_118_320, 8_118_321);
    #[cfg(unix)]
    let rig = session_host::session_fixture_tests::SessionFixture::start();
    #[cfg(unix)]
    let socket = rig.socket();
    #[cfg(not(unix))]
    let socket = std::path::Path::new("/adk/hosted/agentdesk.sock");
    let _hosts = crate::config::session_hosts::force_at_for_test(
        Some("test-node"),
        &[(parent, "test-node")],
        socket,
        None,
    );
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let judge = || for_turn(Some(&pool), &ProviderKind::Claude, child, Some(SESSION_KEY));
    seed_channel(
        &pool,
        child,
        bound_on_forced_endpoint(child, "test-node", socket),
    )
    .await;
    let _open = force_admission(Admission::new(true, None));
    let first = judge().await;
    assert!(
        matches!(
            first,
            TurnHost::Hosted(_)
                | TurnHost::Refused(
                    HostedRefusal::OWriterNotReady | HostedRefusal::AdmissionStopped { .. }
                )
        ),
        "{first:?}"
    );
    assert!(matches!(
        current_execution_cached(child),
        Execution::Hosted(_)
    ));
    let _stopped = force_admission(Admission::new(false, None));
    assert!(matches!(
        refusal(judge().await),
        HostedRefusal::AdmissionStopped { .. }
    ));
    assert!(
        matches!(current_execution_cached(child), Execution::Hosted(_)),
        "an admission refusal does not end the pane"
    );
    seed_channel(&pool, child, Some(serde_json::json!({"schema": 99}))).await;
    assert!(matches!(
        refusal(judge().await),
        HostedRefusal::HostedRowUnreadable { .. } | HostedRefusal::HostedUnconfigured { .. }
    ));
    assert_eq!(current_execution_cached(child), Execution::Unknown);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_refused_turn_without_a_verified_bound_row_records_no_current_pane() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{Execution, current_execution_cached};
    let (parent, child) = (8_118_330, 8_118_331);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    {
        let _own = force_hosts(Some("mac-mini"), &[(child, "mac-book")]);
        let host = for_turn(None, &ProviderKind::Claude, child, Some(SESSION_KEY)).await;
        assert!(matches!(
            refusal(host),
            HostedRefusal::EndpointNotLocal { .. }
        ));
    }
    let _parent = force_hosts(Some("mac-mini"), &[(parent, "mac-mini")]);
    assert_eq!(current_execution_cached(child), Execution::Unknown);
}

#[test]
fn the_recorded_execution_is_the_verified_evidence_not_the_turns_permission() {
    let _hosts = force_hosts(Some("test-node"), &[(CHANNEL, "test-node")]);
    let endpoint = launch_endpoint(crate::config::session_hosts::core_endpoint(CHANNEL).unwrap());
    let planned = TurnHost::Hosted(Box::new(HostedTurnPlan {
        host: session_host::HostKind::HerdrCore,
        endpoint,
        row: None,
        bootstrap: false,
    }));
    assert_eq!(recorded_execution(&planned, false), None);
    let refused = |refusal| recorded_execution(&TurnHost::Refused(refusal), true);
    assert_eq!(recorded_execution(&TurnHost::NonTerminal, true), None);
    for gate in [
        HostedRefusal::ProviderUnsupported {
            provider: "codex".into(),
        },
        HostedRefusal::EndpointNotLocal { node: "n".into() },
        HostedRefusal::AdmissionStopped {
            cause: StopCause::Env,
        },
        HostedRefusal::OWriterNotReady,
        HostedRefusal::ExecutorNotWired,
    ] {
        assert_eq!(refused(gate.clone()), Some(true), "{gate:?}");
    }
    for row in [
        HostedRefusal::HostedUnconfigured { state: None },
        HostedRefusal::HostedRowUnreadable { detail: "x".into() },
    ] {
        assert_eq!(refused(row.clone()), None, "{row:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_off_plan_keeps_the_turn_host_judgement_and_a_relay_plan_is_never_tmux() {
    use crate::services::agy_acp::plan::{ExecutionPlan, RecordedStdio};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = force_hosts(Some("mac-mini"), &[(CHANNEL, "mac-mini")]);
    let _open = force_admission(Admission::new(true, None));
    let endpoint = recorded_endpoint_for_test(CHANNEL, CHANNEL).unwrap();
    let relay = |endpoint| RecordedStdio {
        logical_channel: CHANNEL,
        core: Some(crate::services::agy_acp::plan::RelayCore {
            endpoint,
            witness: Some(session_host::ServerWitness::for_test(1)),
        }),
        owner: HostedOwner {
            provider: ProviderKind::Antigravity.as_str().into(),
            ..owner(&CHANNEL.to_string())
        },
        identity:
            crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
    };
    let agy = ProviderKind::Antigravity;
    let judge = |plan: ExecutionPlan, channel| async move {
        let agy = ProviderKind::Antigravity;
        for_planned_turn(None, &plan, &agy, channel, Some(SESSION_KEY)).await
    };
    let off = ExecutionPlan::select(false, true, Some(relay(endpoint.clone())));
    assert!(matches!(
        judge(off, CHANNEL).await,
        TurnHost::Refused(HostedRefusal::ProviderUnsupported { .. })
    ));
    for channel in [CHANNEL, 8] {
        assert!(matches!(
            for_turn(None, &agy, channel, None).await,
            TurnHost::Refused(HostedRefusal::ProviderUnsupported { .. })
        ));
        assert!(matches!(
            for_observation(None, &agy, channel, None).await,
            TurnHost::NonTerminal
        ));
    }

    let on = |endpoint| ExecutionPlan::select(true, true, Some(relay(endpoint)));
    let mut elsewhere = endpoint.clone();
    elsewhere.socket_addr = "/adk/other.sock".into();
    let held = HostedRefusal::RecordedPlanHeld { detail: "endpoint" };
    assert_eq!(refusal(judge(on(elsewhere), CHANNEL).await), held);
    assert_eq!(
        refusal(judge(on(recorded_endpoint_for_test(8, CHANNEL).unwrap()), 8).await),
        HostedRefusal::RecordedPlanHeld { detail: "owner" }
    );
    assert!(matches!(
        refusal(judge(on(endpoint), CHANNEL).await),
        HostedRefusal::HostedRowUnreadable { .. }
    ));
    assert_eq!(recorded_execution(&TurnHost::Refused(held), true), None);
}

#[cfg(unix)]
#[tokio::test]
async fn a_recorded_turn_checks_its_channel_and_provider_before_accepting_a_missing_or_legacy_row_pg()
 {
    use crate::services::agy_acp::plan::ExecutionPlan;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::current_execution_cached;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let other = CHANNEL + 1;
    let rig = session_host::session_fixture_tests::SessionFixture::start();
    let _hosts = session_hosts::force_at_for_test(
        Some("mac-mini"),
        &[(CHANNEL, "mac-mini"), (other, "mac-mini")],
        rig.socket(),
        None,
    );
    let _open = force_admission(Admission::new(
        true,
        Some(root.path().join("admission-off")),
    ));
    let agy = ProviderKind::Antigravity;
    let relay = RecordedStdio {
        logical_channel: CHANNEL,
        core: Some(crate::services::agy_acp::plan::RelayCore {
            endpoint: recorded_endpoint_for_test(CHANNEL, CHANNEL).unwrap(),
            witness: Some(session_host::ServerWitness::for_test(1)),
        }),
        owner: HostedOwner {
            provider: agy.as_str().into(),
            ..owner(&CHANNEL.to_string())
        },
        identity:
            crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
    };
    let enabled = crate::services::agy_acp::relay::steering_tests::enable();
    let bot = crate::services::agy_acp::plan::allows_input(true, &agy);
    let plan = ExecutionPlan::select(true, bot, Some(relay));
    assert_eq!(plan.driver, crate::services::agy_acp::plan::Driver::Acp);
    assert!(plan.recorded.is_some());
    assert!(matches!(
        for_turn(Some(&pool), &agy, CHANNEL, Some(SESSION_KEY)).await,
        TurnHost::Refused(HostedRefusal::ProviderUnsupported { .. })
    ));
    for channel in [CHANNEL, CHANNEL + 3] {
        let mode = ExecutionMode::NonTerminal;
        assert!(matches!(
            for_key(Some(&pool), &agy, channel, Some(SESSION_KEY), mode).await,
            TurnHost::Refused(HostedRefusal::ProviderUnsupported { .. })
        ));
    }
    for legacy in [false, true] {
        if legacy {
            seed(&pool, None).await;
        }
        for (channel, provider) in [(other, &agy), (CHANNEL, &ProviderKind::Claude)] {
            let prior = current_execution_cached(channel);
            let host =
                for_planned_turn(Some(&pool), &plan, provider, channel, Some(SESSION_KEY)).await;
            assert!(
                matches!(
                    host,
                    TurnHost::Refused(HostedRefusal::RecordedPlanHeld { .. })
                ),
                "{host:?}"
            );
            assert_eq!(current_execution_cached(channel), prior);
        }
        let host = for_planned_turn(Some(&pool), &plan, &agy, CHANNEL, Some(SESSION_KEY)).await;
        assert!(matches!(host, TurnHost::Hosted(hosted) if hosted.row.is_some() == legacy));
    }
    drop(enabled);
    let child = CHANNEL + 2;
    let _child = force_relation_for_test(child, Relation::Child { parent: CHANNEL });
    let key = "antigravity/discord_0123456789abcdef/mac-mini:AgentDesk-agy-hosted";
    assert!(matches!(
        for_turn(Some(&pool), &agy, child, Some(key)).await,
        TurnHost::Refused(HostedRefusal::RecordedPlanHeld { .. })
    ));
    assert!(matches!(
        for_turn(None, &agy, child, Some(key)).await,
        TurnHost::Refused(_)
    ));
    let owner = expected_owner(&agy, child, Some(key)).unwrap();
    seed_owned(&pool, key, &owner, bound_for_owner(&owner, rig.socket())).await;
    let judge = || for_turn(Some(&pool), &agy, child, Some(key));
    for host in [
        judge().await,
        for_observation(Some(&pool), &agy, child, Some(key)).await,
    ] {
        assert!(
            matches!(
                host,
                TurnHost::Refused(HostedRefusal::RecordedPlanHeld { .. })
            ),
            "{host:?}"
        );
    }
    assert!(
        session_start_is_cold(
            &pool,
            &agy,
            CHANNEL,
            Some(SESSION_KEY),
            ExecutionMode::NonTerminal
        )
        .await
    );
    let _mismatch = force_hosts(Some("mac-mini"), &[(CHANNEL, "mac-book")]);
    assert_eq!(
        refusal(judge().await),
        HostedRefusal::HostedUnconfigured {
            state: Some(HostedState::Bound)
        }
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cold_dispatch_rechecks_the_selected_row_before_start_pg() {
    choose_screen(CHANNEL);
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _local = force_hosts(Some("test-node"), &[]);
    let provider = ProviderKind::Claude;
    let key = Some(SESSION_KEY);
    seed(&pool, None).await;
    let host = for_key(
        Some(&pool),
        &provider,
        CHANNEL,
        key,
        ExecutionMode::NonTerminal,
    )
    .await;
    assert!(matches!(host, TurnHost::NonTerminal));
    assert!(recheck_cold_dispatch(&host, Some(&pool), &provider, CHANNEL, key).await);
    seed(&pool, recorded(HostedState::Bound)).await;
    assert!(!recheck_cold_dispatch(&host, Some(&pool), &provider, CHANNEL, key).await);
    let _moved = force_hosts(Some("test-node"), &[(CHANNEL, "test-node")]);
    let owner = expected_owner(&provider, CHANNEL, key).unwrap();
    let mut ended = record(&owner, "nonce-2", HostedState::Retired);
    ended.location.as_mut().unwrap().host = "rex".into();
    seed(&pool, Some(serde_json::to_value(ended).unwrap())).await;
    let host = for_observation(Some(&pool), &provider, CHANNEL, key).await;
    assert!(recheck_cold_dispatch(&host, Some(&pool), &provider, CHANNEL, key).await);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn unnamed_hosted_requests_respect_admission_before_and_after_binding_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _hosts = force_hosts(Some("test-node"), &[(CHANNEL, "test-node")]);
    let _stopped = force_admission(Admission::new(false, None));
    let provider = ProviderKind::Claude;
    let judge = || {
        let mode = ExecutionMode::for_request(&provider, CHANNEL, None);
        for_key(Some(&pool), &provider, CHANNEL, Some(SESSION_KEY), mode)
    };
    let cold = judge().await;
    let socket = std::path::Path::new("/adk/hosted/agentdesk.sock");
    seed(
        &pool,
        bound_on_forced_endpoint(CHANNEL, "test-node", socket),
    )
    .await;
    let bound = judge().await;
    pool.close().await;
    db.drop().await;
    for host in [cold, bound] {
        assert_eq!(
            refusal(host),
            HostedRefusal::AdmissionStopped {
                cause: StopCause::Env
            }
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn a_windows_channel_without_a_chosen_mode_answers_in_the_official_way() {
    use crate::services::session_host::surface_policy::Relation;
    use crate::services::session_host::terminal_choice::Mode;
    let _hosts = force_hosts(Some("win"), &[]);
    for (channel, provider) in [
        (8_118_420, ProviderKind::Claude),
        (8_118_421, ProviderKind::Codex),
    ] {
        assert_eq!(mode(&provider, channel), Ok(Mode::Stream));
        let key = || async { Some(SESSION_KEY.to_owned()) };
        let refusal = intake_refusal_before_turn(None, &provider, channel, key).await;
        assert!(
            matches!(
                refusal,
                None | Some(HostedRefusal::ProviderUnsupported { .. })
            ),
            "{refusal:?}"
        );
    }
    let (parent, child) = (8_118_422, 8_118_423);
    let _child = surface_policy::force_relation_for_test(child, Relation::Child { parent });
    assert_eq!(mode(&ProviderKind::Claude, child), Ok(Mode::Stream));
    for (channel, assigned) in [(parent, parent), (child, parent), (child, child)] {
        let _elsewhere = force_hosts(Some("win"), &[(assigned, "mac")]);
        assert_eq!(mode(&ProviderKind::Claude, channel), Ok(Mode::Tui));
    }
}
