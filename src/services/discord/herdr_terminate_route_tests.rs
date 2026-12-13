//! The operator route through the API router on the fake Herdr rig and a throwaway PG, and the
//! helpers the route's own tests share; a test changing the live config runs in a child process.

use crate::services::session_host;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::services::discord::herdr_terminate::route_tests::{
    JSON, LOOPBACK, body, capture, post, results_of, switch,
};
use crate::services::discord::herdr_terminate::{probe_after_close, probe_after_fence, test_queue};
use crate::services::discord::{ChannelId, SharedData};
#[path = "herdr_terminate/never_started_tests.rs"]
mod never_started_tests;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::server::routes::herdr_terminate_test_app as app;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;

const CHANNEL: u64 = 5_340_211;
/// The rig's pane, the only one a close may name.
const PANE: &str = "w1-1";

/// A row bound to the rig's pane on a throwaway PG, its runtime registered, the switch on.
struct Node {
    db: TestPostgresDb,
    pool: sqlx::PgPool,
    shared: Arc<SharedData>,
    registry: Arc<HealthRegistry>,
    key: String,
    _switches: herdr::LiveSwitches,
}

/// What a `Node` stores: an attached execution, or a Pending one no attach ever took.
#[derive(Clone, Copy)]
enum Stored {
    Bound,
    NeverAttached,
    WithoutEvidence,
    Legacy,
}

impl Node {
    async fn bind(rig: &herdr::P11TerminationRig, token_hash: Option<&str>) -> Self {
        Self::store(rig, token_hash, Stored::Bound).await
    }

    async fn store(
        rig: &herdr::P11TerminationRig,
        token_hash: Option<&str>,
        stored: Stored,
    ) -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (shared, registry) =
            crate::services::discord::host_teardown_fixture_test_host::runtime(&pool).await;
        let hash = token_hash.unwrap_or(&shared.token_hash).to_string();
        let key = format!("claude/{hash}/{}:AgentDesk-claude-act", herdr::NODE);
        let _switches = match stored {
            Stored::Bound => {
                rig.bind(&pool, &hash, &key, herdr::HostedState::Bound)
                    .await
            }
            Stored::NeverAttached => rig.bind_never_attached(&pool, &hash, &key).await,
            Stored::WithoutEvidence => rig.bind_without_evidence(&pool, &hash, &key).await,
            Stored::Legacy => rig.bind_legacy(&pool, &hash, &key).await,
        };
        Self {
            db,
            pool,
            shared,
            registry,
            key,
            _switches,
        }
    }

    fn app(&self) -> Router {
        app(None, Some(self.registry.clone()), Some(self.pool.clone()))
    }

    async fn terminate(&self, nonce: &str) -> (StatusCode, Value) {
        post(&self.app(), LOOPBACK, &[JSON], &body(&self.key, nonce)).await
    }

    async fn terminate_by_pane(&self) -> (StatusCode, Value) {
        let mut payload: Value = serde_json::from_str(&body(&self.key, herdr::EXECUTION)).unwrap();
        payload["verify_by_pane"] = true.into();
        post(&self.app(), LOOPBACK, &[JSON], &payload.to_string()).await
    }

    fn marker(&self) -> std::path::PathBuf {
        let logical = self.key.rsplit_once(':').unwrap().1;
        session_host::session_temp_path(logical, "host_kind").into()
    }

    async fn row(&self) -> Option<(herdr::HostedState, String)> {
        herdr::row(&self.pool, &self.key).await
    }

    fn bound(&self) -> Option<(herdr::HostedState, String)> {
        Some((herdr::HostedState::Bound, herdr::EXECUTION.to_string()))
    }

    async fn finish(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

/// The rig for test `name` in its child, with this thread and the runtime's on its registry.
fn rig_child(name: &str) -> Option<(herdr::P11TerminationRig, tokio::runtime::Runtime)> {
    let path = format!("{}::{name}", module_path!());
    if !herdr::in_child(&path, CHANNEL) {
        return None;
    }
    let rig = herdr::P11TerminationRig::boot(CHANNEL);
    rig.thread_installer()();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap();
    Some((rig, runtime))
}

fn closes(rig: &herdr::P11TerminationRig) -> usize {
    let writes = rig.writes_with_params();
    assert!(
        writes.iter().all(|(method, params)| {
            method == herdr::SINGLE_PANE_TERMINATION && *params == json!({"pane_id": PANE})
        }),
        "only closes of the rig's pane: {writes:?}"
    );
    writes.len()
}

// A lost `.host_kind` marker over a live provider refuses both the plain terminate and the CLI
// retire; the pane-verified terminate closes that pane, retires the row and releases its hold.
#[test]
fn act_route_marker_lost_provider_running_retires_by_pane_pg() {
    let name = "act_route_marker_lost_provider_running_retires_by_pane_pg";
    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind(&rig, None).await;
        std::fs::remove_file(node.marker()).unwrap();
        let (results, _logs) = capture();
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::CONFLICT, &json!("refused"))
        );
        let detail = reply["detail"].as_str().unwrap();
        assert!(detail.contains("MarkerUnverified"), "{detail}");
        let retire = crate::cli::herdr::retire(&node.pool, CHANNEL).await;
        assert_eq!(
            retire,
            Err(crate::services::herdr_launch::retire::RetireRefusal::ProviderRunning)
        );
        assert_eq!(closes(&rig), 0);
        assert_eq!(node.row().await, node.bound());
        assert!(herdr::held());

        let (status, reply) = node.terminate_by_pane().await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::OK, &json!("retired")),
            "{reply}"
        );
        assert_eq!(closes(&rig), 1);
        let records = results.take();
        let by_pane: Vec<_> = records
            .iter()
            .map(|r| r["verify_by_pane"].clone())
            .collect();
        assert_eq!(by_pane, ["false", "true"], "{records:?}");
        let logged = results_of(records, &node.key, herdr::EXECUTION);
        assert_eq!(logged, ["refused", "retired"]);
        let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
        assert_eq!(node.row().await, Some(retired));
        assert!(!herdr::held());
        node.finish().await;
    });
}

// The pane-verified terminate never overrides another host's marker, and with the marker absent
// it still needs the pane to run this execution: either refusal sends no close and keeps the row.
#[test]
fn act_route_by_pane_refuses_other_host_or_other_execution_pg() {
    let name = "act_route_by_pane_refuses_other_host_or_other_execution_pg";
    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind(&rig, None).await;
        std::fs::write(node.marker(), "tmux").unwrap();
        let (status, reply) = node.terminate_by_pane().await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        let detail = reply["detail"].as_str().unwrap();
        assert!(detail.contains("MarkerOtherHost"), "{detail}");

        std::fs::remove_file(node.marker()).unwrap();
        rig.run_other_execution();
        let (status, reply) = node.terminate_by_pane().await;
        assert_eq!(
            (status, &reply["result"], &reply["detail"]),
            (
                StatusCode::CONFLICT,
                &json!("gate_refused"),
                &json!("OtherNonce")
            )
        );
        assert_eq!(closes(&rig), 0);
        assert_eq!(node.row().await, node.bound());
        assert!(herdr::held());
        node.finish().await;
    });
}

// A nonce that is not the row's, or a row that does not exist, is refused with no close and no
// change; each still leaves one result record.
#[test]
fn act_route_wrong_nonce_zero_effect_pg() {
    let Some((rig, runtime)) = rig_child("act_route_wrong_nonce_zero_effect_pg") else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind(&rig, None).await;
        let (results, _logs) = capture();
        let (status, reply) = node.terminate("other-nonce").await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::CONFLICT, &json!("refused"))
        );
        assert_eq!(reply["detail"], "execution identity differs");
        assert_eq!(closes(&rig), 0);
        assert_eq!(node.row().await, node.bound());
        assert!(herdr::held());
        herdr::input_pin(&rig.record(&node.shared.token_hash, &node.key)).unwrap();
        let logged = results_of(results.take(), &node.key, "other-nonce");
        assert_eq!(logged, ["refused"]);

        let missing = "claude/h/mac-mini:AgentDesk-claude-missing";
        let (status, reply) = post(&node.app(), LOOPBACK, &[JSON], &body(missing, "n")).await;
        assert_eq!(
            (status, &reply["detail"]),
            (StatusCode::CONFLICT, &json!("missing row"))
        );
        assert_eq!(results_of(results.take(), missing, "n"), ["refused"]);
        node.finish().await;
    });
}

// Herdr's confirmation answer is a typed refusal that leaves the execution and its input open;
// the next request closes, retires, releases the hold and is the only 200.
#[test]
fn act_route_retired_is_the_only_success_pg() {
    let Some((rig, runtime)) = rig_child("act_route_retired_is_the_only_success_pg") else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind(&rig, None).await;
        let record = rig.record(&node.shared.token_hash, &node.key);
        let (results, _logs) = capture();
        rig.require_confirmation(true);
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(reply["result"], "confirmation_required");
        assert_eq!(closes(&rig), 1, "one close, no escalation");
        assert_eq!(node.row().await, node.bound());
        assert!(herdr::held());
        herdr::input_pin(&record).unwrap();

        rig.require_confirmation(false);
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        let detail = "retired";
        assert_eq!(
            (status, reply),
            (
                StatusCode::OK,
                json!({"ok": true, "result": "retired", "detail": detail,
                    "session_key": node.key, "execution_nonce": herdr::EXECUTION})
            )
        );
        assert_eq!(closes(&rig), 2);
        let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
        assert_eq!(node.row().await, Some(retired));
        assert!(!herdr::held());
        let logged = results_of(results.take(), &node.key, herdr::EXECUTION);
        assert_eq!(logged, ["confirmation_required", "retired"]);
        node.finish().await;
    });
}

#[test]
fn act_child_clear_closes_only_the_captured_pane_pg() {
    use crate::config::TestEnvVarGuard;
    use crate::ke_assembly_test_host::{
        archive_fixture::ArchiveFixture,
        slot_reset_host_pg_tests::host::{slot, slot_map},
    };
    use crate::services::auto_queue::runtime::reset_slot_thread_bindings_excluding_pg;
    use crate::services::discord::health::slot_row_host_refusal;
    use crate::services::discord::herdr_terminate::{
        OperatorTerminate, TerminationResult, load, probe_settlement_window,
        terminate_explicit_herdr,
    };
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

    fn replace_nonce_after_guard<'a>(
        pool: &'a sqlx::PgPool,
        provider: Option<&'a str>,
        channel: Option<&'a str>,
        key: &'a str,
        name: &'a str,
        caller: &'a str,
    ) -> futures::future::BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let verdict = slot_row_host_refusal(pool, provider, channel, key, name, caller).await;
            assert_eq!(verdict, None);
            sqlx::query(
                "UPDATE sessions
                 SET hosted_execution = jsonb_set(hosted_execution, '{execution_nonce}', to_jsonb('next-nonce'::text))
                 WHERE session_key = $1",
            )
            .bind(key)
            .execute(pool)
            .await
            .unwrap();
            verdict
        })
    }

    let name = "act_child_clear_closes_only_the_captured_pane_pg";
    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        crate::services::discord::install_engine_probes();
        let node = Node::bind(&rig, None).await;
        let archive = ArchiveFixture::install(root.path()).await;
        let base = format!("http://{}", archive.address());
        let _rest = TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_DISCORD_API_BASE_URL",
            std::ffi::OsStr::new(&base),
        );
        let child = CHANNEL + 1;
        let _parent = force_relation_for_test(child, Relation::Child { parent: CHANNEL });
        let stale = load(&node.pool, &node.key).await.unwrap();
        let mut execution = rig.record_as(
            (&node.shared.token_hash, &node.key),
            herdr::HostedState::Bound,
            "claude",
        );
        execution.owner.channel_id = child.to_string();
        execution.source_ref.channel = child.to_string();
        sqlx::query(
            "UPDATE sessions
             SET channel_id=$2, hosted_execution=$3, claude_session_id='child-selector',
                 raw_provider_session_id='child-raw-selector'
             WHERE session_key=$1",
        )
            .bind(&node.key)
            .bind(child.to_string())
            .bind(serde_json::to_value(&execution).unwrap())
            .execute(&node.pool)
            .await
            .unwrap();
        let mut untouched = Vec::new();
        for (channel, logical, pane) in [
            (CHANNEL, "AgentDesk-claude-s2-parent", "w1-2"),
            (CHANNEL + 2, "AgentDesk-claude-s2-sibling", "w1-3"),
        ] {
            let key = format!("claude/{}/{}:{logical}", node.shared.token_hash, herdr::NODE);
            let mut other = execution.clone();
            let nonce = format!("s2-nonce-{channel}");
            other.owner.channel_id = channel.to_string();
            other.owner.logical_key = logical.into();
            other.source_ref.channel = channel.to_string();
            other.source_ref.logical_key = logical.into();
            other.source_ref.execution_nonce = nonce.clone();
            other.expected.as_mut().unwrap().binding_nonce = nonce.clone();
            other.execution_nonce = nonce;
            other.location.as_mut().unwrap().pane_id = pane.into();
            let document = serde_json::to_value(&other).unwrap();
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash,
                                       channel_id, hosted_execution, claude_session_id)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4, 'keep-selector')",
            )
            .bind(&key)
            .bind(&node.shared.token_hash)
            .bind(channel.to_string())
            .bind(&document)
            .execute(&node.pool)
            .await
            .unwrap();
            untouched.push((key, document));
        }
        let agent = "herdr-child-reset";
        slot(&node.pool, agent, &[child]).await;
        let map = slot_map(&node.pool, agent).await;
        let rotate = || {
            reset_slot_thread_bindings_excluding_pg(
                slot_row_host_refusal, &node.pool, agent, 0, None, None,
            )
        };
        assert_eq!(rotate().await.unwrap(), (0, 0, 0));
        assert_eq!(slot_map(&node.pool, agent).await, map);
        let pool = node.pool.clone();
        let key = node.key.clone();
        let before = map.clone();
        probe_settlement_window(Box::new(move || {
            Box::pin(async move {
                assert_eq!(
                    herdr::row(&pool, &key).await,
                    Some((herdr::HostedState::Retired, herdr::EXECUTION.to_string()))
                );
                assert_eq!(
                    reset_slot_thread_bindings_excluding_pg(
                        slot_row_host_refusal, &pool, agent, 0, None, None,
                    ).await.unwrap(),
                    (0, 0, 0),
                );
                assert_eq!(slot_map(&pool, agent).await, before);
            })
        }));
        let clear = |row| {
            OperatorTerminate {
                session_key: node.key.clone(),
                execution_nonce: herdr::EXECUTION.to_string(),
            }
            .after_retire(|_| async { TerminationResult::Retired })
            .for_clear(row)
        };
        assert!(matches!(
            terminate_explicit_herdr(clear(stale), node.shared.clone(), &node.pool).await,
            TerminationResult::Refused(_)
        ));
        assert_eq!(closes(&rig), 0);
        let captured = load(&node.pool, &node.key).await.unwrap();
        assert_eq!(
            terminate_explicit_herdr(clear(captured), node.shared.clone(), &node.pool).await,
            TerminationResult::Retired
        );
        assert_eq!(closes(&rig), 1);
        assert_eq!(
            node.row().await,
            Some((herdr::HostedState::Retired, herdr::EXECUTION.to_string()))
        );
        assert!(archive.take_patches().is_empty());
        let retired: Value =
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key=$1")
                .bind(&node.key)
                .fetch_one(&node.pool)
                .await
                .unwrap();
        assert_eq!(
            reset_slot_thread_bindings_excluding_pg(replace_nonce_after_guard, &node.pool, agent, 0, None, None)
                .await.unwrap(),
            (0, 0, 0),
        );
        assert_eq!(slot_map(&node.pool, agent).await, map);
        assert!(archive.take_patches().is_empty());
        let protected: (Value, Option<String>) = sqlx::query_as(
            "SELECT hosted_execution, claude_session_id FROM sessions WHERE session_key=$1",
        )
        .bind(&node.key)
        .fetch_one(&node.pool)
        .await
        .unwrap();
        assert_eq!(protected.0["execution_nonce"], "next-nonce");
        assert_eq!(protected.1.as_deref(), Some("child-selector"));
        sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
            .bind(&node.key)
            .bind(&retired)
            .execute(&node.pool)
            .await
            .unwrap();
        let (first, second) = tokio::join!(rotate(), rotate());
        let mut results = [first.unwrap(), second.unwrap()];
        results.sort_unstable();
        assert_eq!(results, [(0, 0, 0), (1, 1, 1)]);
        assert_eq!(archive.take_patches(), [child]);
        assert_eq!(slot_map(&node.pool, agent).await, ["{}"]);
        let selector: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key=$1",
        )
        .bind(&node.key)
        .fetch_one(&node.pool)
        .await
        .unwrap();
        assert_eq!(selector, (None, None));
        assert_eq!(rotate().await.unwrap(), (0, 0, 0));
        assert!(archive.take_patches().is_empty());
        for (key, document) in untouched {
            let preserved: (Value, String) = sqlx::query_as(
                "SELECT hosted_execution, claude_session_id FROM sessions WHERE session_key=$1",
            )
            .bind(key)
            .fetch_one(&node.pool)
            .await
            .unwrap();
            assert_eq!(preserved, (document, "keep-selector".into()));
        }
        assert_eq!(closes(&rig), 1);
        assert!(!herdr::held());
        node.finish().await;
    });
}

#[test]
fn unplaced_retired_child_clear_and_slot_require_absent_input_hold_pg() {
    use crate::config::TestEnvVarGuard;
    use crate::db::dispatched_sessions::hosted_execution::{HostedCasOutcome, install_pending_pg};
    use crate::ke_assembly_test_host::{
        archive_fixture::ArchiveFixture,
        slot_reset_host_pg_tests::host::{slot, slot_map},
    };
    use crate::services::auto_queue::runtime::reset_slot_thread_bindings_excluding_pg;
    use crate::services::claude::herdr_turn::{self, HoldRelease};
    use crate::services::discord::commands::control::clear_channel_session_state_with_session_key;
    use crate::services::discord::health::slot_row_host_refusal;
    use crate::services::discord::herdr_terminate::{load, root_replaced};
    use crate::services::herdr_launch::retire_own_pending;
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

    let name = "unplaced_retired_child_clear_and_slot_require_absent_input_hold_pg";
    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        crate::services::discord::install_engine_probes();
        let node = Node::store(&rig, None, Stored::Legacy).await;
        let archive = ArchiveFixture::install(root.path()).await;
        let base = format!("http://{}", archive.address());
        let rest = TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_DISCORD_API_BASE_URL",
            std::ffi::OsStr::new(&base),
        );
        let http = Arc::new(poise::serenity_prelude::HttpBuilder::new("test-token")
            .proxy(base)
            .ratelimiter_disabled(true)
            .build());
        let child = CHANNEL + 1;
        let relation = force_relation_for_test(child, Relation::Child { parent: CHANNEL });
        let selector = "81180000-0000-4000-8000-000000000003";
        sqlx::query(
            "UPDATE sessions SET channel_id=$2, claude_session_id=$3, raw_provider_session_id=$3 WHERE session_key=$1",
        )
        .bind(&node.key).bind(child.to_string()).bind(selector).execute(&node.pool).await.unwrap();
        let selectors = || {
            sqlx::query_as::<_, (Option<String>, Option<String>)>(
                "SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key=$1",
            )
            .bind(&node.key).fetch_one(&node.pool)
        };
        let mut pending = rig.record_as(
            (&node.shared.token_hash, &node.key), herdr::HostedState::Pending, "claude",
        );
        pending.owner.channel_id = child.to_string();
        pending.source_ref.channel = child.to_string();
        pending.location = None;
        pending.expected = None;
        let row = load(&node.pool, &node.key).await.unwrap();
        assert_eq!(install_pending_pg(&node.pool, &row, pending.clone()).await.unwrap(), HostedCasOutcome::Written);
        let agent = "herdr-unplaced-child";
        slot(&node.pool, agent, &[child]).await;
        let map = slot_map(&node.pool, agent).await;
        let rotate = || reset_slot_thread_bindings_excluding_pg(
            slot_row_host_refusal, &node.pool, agent, 0, None, None,
        );
        assert_eq!(rotate().await.unwrap(), (0, 0, 0));
        assert_eq!(retire_own_pending(&node.pool, &pending.owner, &pending.execution_nonce, None).await.unwrap(),
            HostedCasOutcome::Written);
        let retired = load(&node.pool, &node.key).await.unwrap();
        let provider = ProviderKind::Claude;
        let clear = || clear_channel_session_state_with_session_key(
            &http, &node.shared, &provider, ChannelId::new(child), "/clear", Some(&node.key),
        );
        herdr_turn::hold(&pending.execution_nonce).unwrap();
        assert_eq!(rotate().await.unwrap(), (0, 0, 0));
        assert_eq!(slot_map(&node.pool, agent).await, map);
        assert!(!clear().await.unwrap().confirmed());
        assert_eq!(selectors().await.unwrap(), (Some(selector.into()), Some(selector.into())));
        assert!(archive.take_patches().is_empty());
        assert_eq!(herdr_turn::release_hold(&pending.execution_nonce), HoldRelease::Released);

        let report = clear().await.unwrap();
        assert!(report.confirmed(), "{report:?}");
        assert_eq!(selectors().await.unwrap(), (None, None));
        assert_eq!(rotate().await.unwrap(), (1, 1, 1));
        assert_eq!(rotate().await.unwrap(), (0, 0, 0));
        assert_eq!(archive.take_patches(), [child]);
        assert_eq!(closes(&rig), 0);
        assert!(!node.marker().exists());
        assert_eq!(root_replaced::result_for_test(&retired), None);
        drop(relation);
        drop(rest);
        node.finish().await;
    });
}

// The endpoint vanishing once the close was sent is a 500, never a refusal that reads as an
// untouched pane; the row and hold stay for a rerun and no second close is sent.
#[test]
fn act_route_endpoint_lost_after_close_is_indeterminate_pg() {
    let Some((rig, runtime)) = rig_child("act_route_endpoint_lost_after_close_is_indeterminate_pg")
    else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind(&rig, None).await;
        probe_after_close(Box::new(|| {
            Box::pin(async { herdr::clear_endpoints_here() })
        }));
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::INTERNAL_SERVER_ERROR, &json!("indeterminate"))
        );
        assert_eq!(reply["detail"], "no local endpoint after the close");
        assert_eq!(closes(&rig), 1);
        assert_eq!(node.row().await, node.bound());
        assert!(herdr::held());
        node.finish().await;
    });
}

// A Pending execution no attach took, once a later turn's probe recorded its evidence, is ended by
// an operator terminate as a bound one is: one close of its pane, then Retired.
#[test]
fn act_route_never_attached_pending_with_reprobed_evidence_retires_pg() {
    let name = "act_route_never_attached_pending_with_reprobed_evidence_retires_pg";
    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::store(&rig, None, Stored::NeverAttached).await;
        assert!(!herdr::held(), "no attach took its hold");
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::OK, &json!("retired")),
            "{reply}"
        );
        assert_eq!(closes(&rig), 1);
        let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
        assert_eq!(node.row().await, Some(retired));
        node.finish().await;
    });
}

// A Pending execution whose provider was never proven is refused for that with the switch on, and
// for the switch with it off; neither closes anything, changes its row or drops the channel's queue.
#[test]
fn act_route_pending_without_launch_evidence_is_refused_for_it_pg() {
    let name = "act_route_pending_without_launch_evidence_is_refused_for_it_pg";
    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::store(&rig, None, Stored::WithoutEvidence).await;
        let channel = ChannelId::new(CHANNEL);
        test_queue::queue_original(&node.shared, channel).await;
        let pending = Some((herdr::HostedState::Pending, herdr::EXECUTION.to_string()));
        switch(false);
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::CONFLICT, &json!("disabled"))
        );
        switch(true);
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        let refused = (
            StatusCode::CONFLICT,
            &json!("refused"),
            &json!("missing launch evidence"),
        );
        assert_eq!((status, &reply["result"], &reply["detail"]), refused);
        assert_eq!(closes(&rig), 0);
        assert_eq!(node.row().await, pending);
        let queued = test_queue::queued_texts(&node.shared, channel).await;
        assert_eq!(queued, [test_queue::ORIGINAL]);
        node.finish().await;
    });
}
