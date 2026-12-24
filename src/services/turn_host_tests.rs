use crate::services::session_host;
use serde_json::Value;

use super::*;
use crate::config::session_hosts::force_for_test as force_hosts;
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};
use crate::services::herdr_admission::{Admission, force_for_test as force_admission};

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

fn recorded(state: HostedState) -> Option<Value> {
    let record = record(&owner(&CHANNEL.to_string()), "nonce-1", state);
    Some(serde_json::to_value(record).unwrap())
}

fn refusal(host: TurnHost) -> HerdrRefusal {
    match host {
        TurnHost::Refused(refusal) => refusal,
        other => panic!("{other:?}"),
    }
}

// A configured channel is refused for its provider or a remote endpoint before the row is read,
// and without a readable row before admission; none of it falls back to tmux.
#[tokio::test]
async fn configured_turn_refuses_provider_and_remote_endpoint_before_the_row_and_an_unread_row() {
    let _hosts = force_hosts(Some("mac-mini"), &[(CHANNEL, "mac-mini"), (7, "mac-book")]);
    let _open = force_admission(Admission::new(true, None));
    let judge = |provider: ProviderKind, channel| async move {
        refusal(for_turn(None, &provider, channel, Some(SESSION_KEY)).await)
    };
    assert_eq!(
        judge(ProviderKind::Codex, CHANNEL).await,
        HerdrRefusal::ProviderUnsupported {
            provider: "codex".into()
        }
    );
    assert_eq!(
        judge(ProviderKind::Claude, 7).await,
        HerdrRefusal::EndpointNotLocal {
            node: "mac-book".into()
        }
    );
    assert!(matches!(
        judge(ProviderKind::Claude, CHANNEL).await,
        HerdrRefusal::HostedRowUnreadable { .. }
    ));
    let _unnamed = force_hosts(None, &[(CHANNEL, "mac-mini")]);
    assert_eq!(
        judge(ProviderKind::Claude, CHANNEL).await,
        HerdrRefusal::EndpointNotLocal {
            node: "mac-mini".into()
        },
        "a node without cluster.instance_id runs no endpoint"
    );
    // An unconfigured channel without a readable row keeps its existing path.
    assert!(matches!(
        for_turn(None, &ProviderKind::Claude, 8, Some(SESSION_KEY)).await,
        TurnHost::Refused(HerdrRefusal::HostUnconfigured)
    ));
}

// Unconfigured: a Pending, Bound or unreadable Herdr row refuses, any other row keeps tmux.
// Configured: an unreadable record refuses, a readable row goes on to the admission switch.
#[tokio::test(flavor = "multi_thread")]
async fn unconfigured_channel_with_a_herdr_row_is_refused_and_a_configured_one_needs_a_readable_row_pg()
 {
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
        HerdrRefusal::HostUnconfigured,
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
            (TurnHost::Refused(HerdrRefusal::HostUnconfigured), None) => {}
            (TurnHost::Refused(HerdrRefusal::HostedHerdrUnconfigured { state }), Some(want)) => {
                assert_eq!(state, want, "{raw:?}")
            }
            (host, _) => panic!("{raw:?}: {host:?}"),
        }
    }

    let _hosts = force_hosts(Some("mac-mini"), &[(CHANNEL, "mac-mini")]);
    let _off = force_admission(Admission::new(false, None));
    assert!(matches!(
        refusal(judge().await),
        HerdrRefusal::HostedRowUnreadable { .. }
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
        HerdrRefusal::AdmissionStopped {
            cause: StopCause::Env
        }
    );
    pool.close().await;
    assert!(read_row(Some(&pool), Some(SESSION_KEY)).await.is_err());
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unconfigured_tui_refuses_without_refusing_nonterminal_channel_input_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _local = force_hosts(Some("test-node"), &[]);
    let judge = async |provider: &ProviderKind, mode| {
        for_key(
            Some(&pool),
            provider,
            CHANNEL,
            Some(SESSION_KEY),
            true,
            mode,
        )
        .await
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
                HerdrRefusal::HostUnconfigured
            );
        }
        for state in [HostedState::Pending, HostedState::Bound] {
            seed(&pool, recorded(state)).await;
            for mode in [ExecutionMode::Interactive, ExecutionMode::NonTerminal] {
                assert_eq!(
                    refusal(judge(&provider, mode).await),
                    HerdrRefusal::HostedHerdrUnconfigured { state: Some(state) },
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
        HerdrRefusal::HostedRowUnreadable { .. },
    ));
    db.drop().await;
}

// A live entry put in by a test helper, with no writer host started, is judged by the turn host as
// the writer itself judges it.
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

// A channel no policy routes to Herdr passes without a read, and an unresolved thread is
// judged instead of passing as tmux.
#[tokio::test]
async fn the_first_judgement_distinguishes_nonherdr_parent_from_unknown_relation() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (parent, child, tmux_child, held) = (8_118_300, 8_118_301, 8_118_302, 8_118_303);
    let _hosts = force_hosts(Some("mac-mini"), &[(parent, "mac-mini")]);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    let _tmux = force_relation_for_test(tmux_child, Relation::Child { parent: 8_118_399 });
    let _held = force_relation_for_test(held, Relation::Unresolved);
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
            true,
            ExecutionMode::Interactive,
        )
        .await;
        (refusal, keys.load(Ordering::Relaxed) - before)
    };
    assert!(matches!(
        judged(tmux_child).await,
        (Some(HerdrRefusal::HostUnconfigured), 1)
    ));
    assert_eq!(
        judged(8_118_304).await,
        (Some(HerdrRefusal::HostUnconfigured), 1)
    );
    assert!(judged(held).await.0.is_some());
    assert_eq!(judged(child).await.1, 1);
    assert_eq!(judged(parent).await.1, 1);
}

// The final judgement of a thread under a Herdr parent is what its synchronous readers read.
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
    // A refused judgement forgets the execution; it is not left reading tmux.
    seed(&pool, recorded(HostedState::Pending)).await;
    assert!(matches!(judge().await, TurnHost::Refused(_)));
    assert_eq!(current_execution_cached(child), Execution::Unknown);
    pool.close().await;
    db.drop().await;
}

/// A Bound row of `CHANNEL`'s owner on `node`'s forced endpoint, as the turn host verifies it.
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
    location.named_session = "agentdesk".into();
    Some(serde_json::to_value(record).unwrap())
}

/// Seeds `channel`'s own row under the shared test key.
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

// A thread's recorded execution follows the row the judgement verified: a refusal of this turn
// alone keeps its live Bound pane, a refusal on the row forgets it.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_refused_over_a_verified_bound_thread_keeps_its_recorded_pane_pg() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{Execution, current_execution_cached};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (8_118_320, 8_118_321);
    #[cfg(unix)]
    let rig = session_host::herdr_socket_rig_tests::HerdrRig::start();
    #[cfg(unix)]
    let socket = rig.socket();
    #[cfg(not(unix))]
    let socket = std::path::Path::new("/adk/herdr/agentdesk.sock");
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
    #[cfg(unix)]
    let _registry = {
        let at = crate::config::session_hosts::herdr_endpoint(parent).unwrap();
        rig.show_panes(&["pane-1"]);
        rig.registry_as_on_this_thread(&at.execution_node, &at.key, &at.herdr_session)
    };
    let _open = force_admission(Admission::new(true, None));
    let first = judge().await;
    assert!(
        matches!(
            first,
            TurnHost::Hosted(_)
                | TurnHost::Refused(
                    HerdrRefusal::OWriterNotReady | HerdrRefusal::AdmissionStopped { .. }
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
        HerdrRefusal::AdmissionStopped { .. }
    ));
    assert!(
        matches!(current_execution_cached(child), Execution::Hosted(_)),
        "an admission refusal does not end the pane"
    );
    seed_channel(&pool, child, Some(serde_json::json!({"schema": 99}))).await;
    assert!(matches!(
        refusal(judge().await),
        HerdrRefusal::HostedRowUnreadable { .. } | HerdrRefusal::HostedHerdrUnconfigured { .. }
    ));
    assert_eq!(current_execution_cached(child), Execution::Unknown);
    pool.close().await;
    db.drop().await;
}

// A refused turn of a thread no judgement verified on a Bound row records no current Herdr pane.
#[tokio::test]
async fn a_refused_turn_without_a_verified_bound_row_records_no_current_pane() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{Execution, current_execution_cached};
    let (parent, child) = (8_118_330, 8_118_331);
    let _child = force_relation_for_test(child, Relation::Child { parent });
    {
        // The thread's own boot entry sends it to a configured turn no row of it verified.
        let _own = force_hosts(Some("mac-mini"), &[(child, "mac-book")]);
        let host = for_turn(None, &ProviderKind::Claude, child, Some(SESSION_KEY)).await;
        assert!(matches!(
            refusal(host),
            HerdrRefusal::EndpointNotLocal { .. }
        ));
    }
    let _parent = force_hosts(Some("mac-mini"), &[(parent, "mac-mini")]);
    assert_eq!(current_execution_cached(child), Execution::Unknown);
}

// The record table: verified evidence sets it, the row's own refusal or a return forgets it.
#[test]
fn the_recorded_execution_is_the_verified_evidence_not_the_turns_permission() {
    let _hosts = force_hosts(Some("test-node"), &[(CHANNEL, "test-node")]);
    let endpoint = launch_endpoint(crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap());
    let planned = TurnHost::Hosted(Box::new(HerdrTurnPlan {
        host: session_host::HostKind::Herdr,
        endpoint,
        row: None,
        bootstrap: false,
    }));
    assert_eq!(recorded_execution(&planned, false), None);
    let refused = |refusal| recorded_execution(&TurnHost::Refused(refusal), true);
    assert_eq!(recorded_execution(&TurnHost::NonTerminal, true), None);
    for gate in [
        HerdrRefusal::ProviderUnsupported {
            provider: "codex".into(),
        },
        HerdrRefusal::EndpointNotLocal { node: "n".into() },
        HerdrRefusal::AdmissionStopped {
            cause: StopCause::Env,
        },
        HerdrRefusal::OWriterNotReady,
        HerdrRefusal::ExecutorNotWired,
    ] {
        assert_eq!(refused(gate.clone()), Some(true), "{gate:?}");
    }
    for row in [
        HerdrRefusal::HostedHerdrUnconfigured { state: None },
        HerdrRefusal::HostedRowUnreadable { detail: "x".into() },
    ] {
        assert_eq!(refused(row.clone()), None, "{row:?}");
    }
}

// With the ACP switch off a plan carries no relay and is judged as `for_turn` judges it; a relay
// plan is judged on its relay and is never handed to tmux.
#[cfg(unix)]
#[tokio::test]
async fn an_off_plan_keeps_the_turn_host_judgement_and_a_relay_plan_is_never_tmux() {
    use crate::services::agy_acp::plan::{ExecutionPlan, RecordedStdio};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = force_hosts(Some("mac-mini"), &[(CHANNEL, "mac-mini")]);
    let _open = force_admission(Admission::new(true, None));
    let endpoint = HerdrLaunchEndpoint {
        execution_node: "mac-mini".into(),
        config_key: "mac-mini-endpoint".into(),
        socket_addr: "/adk/herdr/agentdesk.sock".into(),
        herdr_session: "agentdesk".into(),
    };
    let relay = |endpoint| RecordedStdio {
        logical_channel: CHANNEL,
        endpoint,
        owner: HostedOwner {
            provider: ProviderKind::Antigravity.as_str().into(),
            ..owner(&CHANNEL.to_string())
        },
        identity:
            crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
        witness: session_host::ServerWitness::for_test(1),
    };
    let agy = ProviderKind::Antigravity;
    let judge = |plan: ExecutionPlan, channel| async move {
        let agy = ProviderKind::Antigravity;
        for_planned_turn(None, &plan, &agy, channel, Some(SESSION_KEY)).await
    };
    let off = ExecutionPlan::select(false, true, Some(relay(endpoint.clone())));
    assert!(matches!(
        judge(off, CHANNEL).await,
        TurnHost::Refused(HerdrRefusal::ProviderUnsupported { .. })
    ));
    for channel in [CHANNEL, 8] {
        assert!(matches!(
            for_turn(None, &agy, channel, None).await,
            TurnHost::Refused(HerdrRefusal::ProviderUnsupported { .. })
        ));
        assert!(matches!(
            for_observation(None, &agy, channel, None).await,
            TurnHost::NonTerminal
        ));
    }

    let on = |endpoint| ExecutionPlan::select(true, true, Some(relay(endpoint)));
    let mut elsewhere = endpoint.clone();
    elsewhere.socket_addr = "/adk/other.sock".into();
    let held = HerdrRefusal::RecordedPlanHeld { detail: "endpoint" };
    assert_eq!(refusal(judge(on(elsewhere), CHANNEL).await), held);
    assert_eq!(
        refusal(judge(on(endpoint.clone()), 8).await),
        HerdrRefusal::RecordedPlanHeld { detail: "owner" }
    );
    // Past its plan the relay turn reads the row; it is neither tmux nor provider-refused.
    assert!(matches!(
        refusal(judge(on(endpoint), CHANNEL).await),
        HerdrRefusal::HostedRowUnreadable { .. }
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

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let other = CHANNEL + 1;
    let rig = session_host::herdr_socket_rig_tests::HerdrRig::start();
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
        endpoint: launch_endpoint(session_hosts::herdr_endpoint(CHANNEL).unwrap()),
        owner: HostedOwner {
            provider: agy.as_str().into(),
            ..owner(&CHANNEL.to_string())
        },
        identity:
            crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
        witness: session_host::ServerWitness::for_test(1),
    };
    let enabled = crate::services::agy_acp::relay::steering_tests::enable();
    let bot = crate::services::agy_acp::plan::allows_input(true, &agy, false);
    let plan = ExecutionPlan::select(true, bot, Some(relay));
    assert_eq!(plan.driver, crate::services::agy_acp::plan::Driver::Acp);
    assert!(plan.recorded.is_some());
    assert!(matches!(
        for_turn(Some(&pool), &agy, CHANNEL, Some(SESSION_KEY)).await,
        TurnHost::Refused(HerdrRefusal::ProviderUnsupported { .. })
    ));
    for (channel, independent) in [(CHANNEL, true), (CHANNEL + 3, false)] {
        let host = for_key(
            Some(&pool),
            &agy,
            channel,
            Some(SESSION_KEY),
            !independent,
            ExecutionMode::NonTerminal,
        )
        .await;
        assert!(matches!(
            (independent, host),
            (true, TurnHost::StreamJson)
                | (
                    false,
                    TurnHost::Refused(HerdrRefusal::ProviderUnsupported { .. })
                )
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
                    TurnHost::Refused(HerdrRefusal::RecordedPlanHeld { .. })
                ),
                "{host:?}"
            );
            assert_eq!(current_execution_cached(channel), prior);
        }
        let host = for_planned_turn(Some(&pool), &plan, &agy, CHANNEL, Some(SESSION_KEY)).await;
        assert!(matches!(host, TurnHost::Hosted(herdr) if herdr.row.is_some() == legacy));
    }
    drop(enabled);
    let child = CHANNEL + 2;
    let _child = force_relation_for_test(child, Relation::Child { parent: CHANNEL });
    let key = "antigravity/discord_0123456789abcdef/mac-mini:AgentDesk-agy-hosted";
    assert!(matches!(
        for_turn(Some(&pool), &agy, child, Some(key)).await,
        TurnHost::Refused(HerdrRefusal::RecordedPlanHeld { .. })
    ));
    assert!(matches!(
        for_turn(None, &agy, child, Some(key)).await,
        TurnHost::Refused(_)
    ));
    let owner = expected_owner(&agy, child, Some(key)).unwrap();
    seed_owned(&pool, key, &owner, bound_for_owner(&owner, rig.socket())).await;
    rig.show_panes(&["pane-1"]);
    let at = session_hosts::herdr_endpoint(CHANNEL).unwrap();
    let _registry = rig.registry_as_on_this_thread(&at.execution_node, &at.key, &at.herdr_session);
    let judge = || for_turn(Some(&pool), &agy, child, Some(key));
    for host in [
        judge().await,
        for_observation(Some(&pool), &agy, child, Some(key)).await,
    ] {
        assert!(
            matches!(
                host,
                TurnHost::Refused(HerdrRefusal::RecordedPlanHeld { .. })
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
        HerdrRefusal::HostedHerdrUnconfigured {
            state: Some(HostedState::Bound)
        }
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cold_dispatch_rechecks_the_selected_row_before_start_pg() {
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
        true,
        ExecutionMode::NonTerminal,
    )
    .await;
    assert!(matches!(host, TurnHost::NonTerminal));
    assert!(recheck_cold_dispatch(&host, Some(&pool), &provider, CHANNEL, key).await);
    seed(&pool, recorded(HostedState::Bound)).await;
    assert!(!recheck_cold_dispatch(&host, Some(&pool), &provider, CHANNEL, key).await);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn unnamed_herdr_requests_respect_admission_before_and_after_binding_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _hosts = force_hosts(Some("test-node"), &[(CHANNEL, "test-node")]);
    let _stopped = force_admission(Admission::new(false, None));
    let provider = ProviderKind::Claude;
    let judge = || {
        let mode = ExecutionMode::for_request(&provider, CHANNEL, None);
        for_key(
            Some(&pool),
            &provider,
            CHANNEL,
            Some(SESSION_KEY),
            true,
            mode,
        )
    };
    let cold = judge().await;
    let socket = std::path::Path::new("/adk/herdr/agentdesk.sock");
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
            HerdrRefusal::AdmissionStopped {
                cause: StopCause::Env
            }
        );
    }
}
