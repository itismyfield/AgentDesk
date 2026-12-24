//! The operator route through the API router on the fake Herdr rig and a throwaway PG, and the
//! helpers the route's own tests share; a test changing the live config runs in a child process.

use crate::services::session_host;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedCasOutcome, HostedRecord, bind_pg, retire_pg,
};
use crate::services::discord::herdr_terminate::route_tests::{
    JSON, LOOPBACK, body, capture, post, results_of, switch,
};
use crate::services::discord::herdr_terminate::{
    OperatorTerminate, TerminationResult, load, probe_after_close, probe_after_fence,
    terminate_explicit_herdr_for_test, test_queue,
};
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
    async fn store(rig: &herdr::P11TerminationRig, stored: Stored) -> Self {
        Self::store_for(rig, stored, "claude").await
    }

    async fn store_for(rig: &herdr::P11TerminationRig, stored: Stored, provider: &str) -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (shared, registry) =
            crate::services::discord::host_teardown_fixture_test_host::runtime(&pool).await;
        let hash = &shared.token_hash;
        let key = format!("{provider}/{hash}/{}:AgentDesk-{provider}-act", herdr::NODE);
        let _switches = match stored {
            Stored::Bound => rig.bind(&pool, hash, &key, herdr::HostedState::Bound).await,
            Stored::NeverAttached => rig.bind_never_attached(&pool, hash, &key).await,
            Stored::WithoutEvidence => rig.bind_without_evidence(&pool, hash, &key).await,
            Stored::Legacy => rig.bind_legacy(&pool, hash, &key).await,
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

    async fn assert_untouched(&self, rig: &herdr::P11TerminationRig) {
        assert_eq!(closes(rig), 0);
        assert_eq!(self.row().await, self.bound());
        assert!(herdr::held());
    }

    async fn finish(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

/// The rig for test `name` in its child, with this thread and the runtime's on its registry.
fn rig_child(name: &str) -> Option<(herdr::P11TerminationRig, tokio::runtime::Runtime)> {
    super::http_force_tests::test_rig(module_path!(), CHANNEL, name, false)
}

fn with_node(name: &str, stored: Stored, body: impl AsyncFnOnce(&herdr::P11TerminationRig, &Node)) {
    let Some((rig, runtime)) = rig_child(name) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::store(&rig, stored).await;
        body(&rig, &node).await;
        node.finish().await;
    });
}

fn closes(rig: &herdr::P11TerminationRig) -> usize {
    let writes = rig.writes();
    assert!(
        writes
            .iter()
            .all(|(method, pane)| method.ends_with(".close") && pane == PANE),
        "only closes of the rig's pane: {writes:?}"
    );
    writes.len()
}

// A lost `.host_kind` marker over a live provider refuses both the plain terminate and the CLI
// retire; the pane-verified terminate closes that pane, retires the row and releases its hold.
#[test]
fn act_route_marker_lost_provider_running_retires_by_pane_pg() {
    let name = "act_route_marker_lost_provider_running_retires_by_pane_pg";
    with_node(name, Stored::Bound, async |rig, node| {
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
        node.assert_untouched(rig).await;

        let (status, reply) = node.terminate_by_pane().await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::OK, &json!("retired")),
            "{reply}"
        );
        assert_eq!(closes(rig), 1);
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
    });
}

// The pane-verified terminate never overrides another host's marker, and with the marker absent
// it still needs the pane to run this execution: either refusal sends no close and keeps the row.
#[test]
fn act_route_by_pane_refuses_other_host_or_other_execution_pg() {
    let name = "act_route_by_pane_refuses_other_host_or_other_execution_pg";
    with_node(name, Stored::Bound, async |rig, node| {
        std::fs::write(node.marker(), "process").unwrap();
        let (status, reply) = node.terminate_by_pane().await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        let detail = reply["detail"].as_str().unwrap();
        assert!(detail.contains("MarkerOtherHost"), "{detail}");
        node.assert_untouched(rig).await;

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
        node.assert_untouched(rig).await;
    });
}

// A nonce that is not the row's, or a row that does not exist, is refused with no close and no
// change; each still leaves one result record.
#[test]
fn act_route_wrong_nonce_zero_effect_pg() {
    let name = "act_route_wrong_nonce_zero_effect_pg";
    with_node(name, Stored::Bound, async |rig, node| {
        let (results, _logs) = capture();
        let missing = "claude/h/mac-mini:AgentDesk-claude-missing";
        for (key, nonce, detail) in [
            (
                node.key.as_str(),
                "other-nonce",
                "execution identity differs",
            ),
            (missing, "n", "missing row"),
        ] {
            let (status, reply) = post(&node.app(), LOOPBACK, &[JSON], &body(key, nonce)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{reply}");
            assert_eq!(reply["result"], "refused", "{reply}");
            assert_eq!(reply["detail"], detail, "{reply}");
            node.assert_untouched(rig).await;
            herdr::input_pin(&rig.record(&node.shared.token_hash, &node.key)).unwrap();
            assert_eq!(results_of(results.take(), key, nonce), ["refused"]);
        }
        let managed = rig.record_as(
            (&node.shared.token_hash, &node.key),
            herdr::HostedState::Bound,
            "claude",
        );
        let transcript = crate::config::runtime_root().unwrap().join("adopted.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let external = hosted_execution::test_support::externally_owned(&managed, &transcript, "s");
        sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
            .bind(&node.key)
            .bind(serde_json::to_value(&external).unwrap())
            .execute(&node.pool)
            .await
            .unwrap();
        for (status, reply) in [
            node.terminate(herdr::EXECUTION).await,
            node.terminate_by_pane().await,
        ] {
            assert_eq!(status, StatusCode::CONFLICT, "{reply}");
            assert_eq!(reply["detail"], session_host::EXTERNAL_OWNED, "{reply}");
        }
        assert!(
            crate::cli::herdr::retire(&node.pool, CHANNEL)
                .await
                .is_err()
        );
        let deleted = sqlx::query("DELETE FROM sessions WHERE session_key = $1")
            .bind(&node.key)
            .execute(&node.pool)
            .await;
        assert!(deleted.is_err());
        node.assert_untouched(rig).await;
    });
}

// Herdr's confirmation answer is a typed refusal that leaves the execution and its input open;
// the next request closes, retires, releases the hold and is the only 200.
#[test]
fn act_route_retired_is_the_only_success_pg() {
    let name = "act_route_retired_is_the_only_success_pg";
    with_node(name, Stored::Bound, async |rig, node| {
        let record = rig.record(&node.shared.token_hash, &node.key);
        let (results, _logs) = capture();
        rig.require_confirmation(true);
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(reply["result"], "confirmation_required");
        assert_eq!(closes(rig), 1, "one close, no escalation");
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
        assert_eq!(closes(rig), 2);
        let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
        assert_eq!(node.row().await, Some(retired));
        assert!(!herdr::held());
        let logged = results_of(results.take(), &node.key, herdr::EXECUTION);
        assert_eq!(logged, ["confirmation_required", "retired"]);
    });
}

// The endpoint vanishing once the close was sent is a 500, never a refusal that reads as an
// untouched pane; the row and hold stay for a rerun and no second close is sent.
#[test]
fn act_route_endpoint_lost_after_close_is_indeterminate_pg() {
    let name = "act_route_endpoint_lost_after_close_is_indeterminate_pg";
    with_node(name, Stored::Bound, async |rig, node| {
        probe_after_close(Box::new(|| {
            Box::pin(async { herdr::clear_endpoints_here() })
        }));
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::INTERNAL_SERVER_ERROR, &json!("indeterminate"))
        );
        assert_eq!(reply["detail"], "no local endpoint after the close");
        assert_eq!(closes(rig), 1);
        assert_eq!(node.row().await, node.bound());
        assert!(herdr::held());
    });
}

// A Pending execution no attach took, once a later turn's probe recorded its evidence, is ended by
// an operator terminate as a bound one is: one close of its pane, then Retired.
#[test]
fn act_route_never_attached_pending_with_reprobed_evidence_retires_pg() {
    let name = "act_route_never_attached_pending_with_reprobed_evidence_retires_pg";
    with_node(name, Stored::NeverAttached, async |rig, node| {
        assert!(!herdr::held(), "no attach took its hold");
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(
            (status, &reply["result"]),
            (StatusCode::OK, &json!("retired")),
            "{reply}"
        );
        assert_eq!(closes(rig), 1);
        let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
        assert_eq!(node.row().await, Some(retired));
    });
}

// A Pending execution whose provider was never proven is refused for that with the switch on, and
// for the switch with it off; neither closes anything, changes its row or drops the channel's queue.
#[test]
fn act_route_pending_without_launch_evidence_is_refused_for_it_pg() {
    let name = "act_route_pending_without_launch_evidence_is_refused_for_it_pg";
    with_node(name, Stored::WithoutEvidence, async |rig, node| {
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
        assert_eq!(closes(rig), 0);
        assert_eq!(node.row().await, pending);
        let queued = test_queue::queued_texts(&node.shared, channel).await;
        assert_eq!(queued, [test_queue::ORIGINAL]);
    });
}

#[derive(Clone, Copy)]
enum ClearFenceRace {
    Bind,
    SiblingRetired,
    ChangedEvidence,
    ChangedAgain,
}

fn clear_fence_race(name: &str, race: ClearFenceRace) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    with_node(name, Stored::NeverAttached, async move |rig, node| {
        let _hidden = matches!(race, ClearFenceRace::SiblingRetired).then(|| rig.hide_panes());
        let (pool, key) = (node.pool.clone(), node.key.clone());
        probe_after_fence(Box::new(move || {
            Box::pin(async move {
                let row = load(&pool, &key).await.unwrap();
                let HostedRecord::Known(mut execution) = row.record.clone() else {
                    panic!("missing execution");
                };
                if matches!(race, ClearFenceRace::ChangedEvidence) {
                    execution
                        .expected
                        .as_mut()
                        .unwrap()
                        .root
                        .start
                        .push_str("-changed");
                    assert_eq!(
                        sqlx::query("UPDATE sessions SET hosted_execution = $1 WHERE id = $2")
                            .bind(serde_json::to_value(execution).unwrap())
                            .bind(row.session_id())
                            .execute(&pool)
                            .await
                            .unwrap()
                            .rows_affected(),
                        1
                    );
                    return;
                }
                let advanced = if matches!(race, ClearFenceRace::SiblingRetired) {
                    retire_pg(&pool, &row, &execution.owner, herdr::EXECUTION).await
                } else {
                    bind_pg(&pool, &row, &execution.owner, herdr::EXECUTION).await
                };
                assert_eq!(advanced.unwrap(), HostedCasOutcome::Written);
                if matches!(race, ClearFenceRace::ChangedAgain) {
                    probe_after_fence(Box::new(move || {
                        Box::pin(async move {
                            let row = load(&pool, &key).await.unwrap();
                            assert_eq!(
                                retire_pg(&pool, &row, &execution.owner, herdr::EXECUTION)
                                    .await
                                    .unwrap(),
                                HostedCasOutcome::Written
                            );
                        })
                    }));
                }
            })
        }));

        let postludes = Arc::new(AtomicUsize::new(0));
        let observed = postludes.clone();
        let request = OperatorTerminate {
            session_key: node.key.clone(),
            execution_nonce: herdr::EXECUTION.into(),
        }
        .after_retire(move |_| async move {
            observed.fetch_add(1, Ordering::Relaxed);
            TerminationResult::Retired
        })
        .for_clear();
        let result =
            terminate_explicit_herdr_for_test(request, node.shared.clone(), &node.pool).await;
        let (state, close_count, postlude_count) = match race {
            ClearFenceRace::Bind => {
                assert_eq!(result, TerminationResult::Retired);
                (herdr::HostedState::Retired, 1, 1)
            }
            ClearFenceRace::SiblingRetired => {
                assert_eq!(result, TerminationResult::Retired);
                (herdr::HostedState::Retired, 0, 1)
            }
            ClearFenceRace::ChangedEvidence | ClearFenceRace::ChangedAgain => {
                assert_eq!(result.outcome().0, "refused", "{result:?}");
                let state = match race {
                    ClearFenceRace::ChangedEvidence => herdr::HostedState::Pending,
                    _ => herdr::HostedState::Retired,
                };
                (state, 0, 0)
            }
        };
        assert_eq!(node.row().await, Some((state, herdr::EXECUTION.into())));
        assert_eq!(closes(rig), close_count);
        assert_eq!(postludes.load(Ordering::Relaxed), postlude_count);
    });
}

#[test]
fn clear_rechecks_a_newly_bound_execution_once_pg() {
    clear_fence_race(
        "clear_rechecks_a_newly_bound_execution_once_pg",
        ClearFenceRace::Bind,
    );
}

#[test]
fn clear_does_not_retry_changed_process_evidence_pg() {
    clear_fence_race(
        "clear_does_not_retry_changed_process_evidence_pg",
        ClearFenceRace::ChangedEvidence,
    );
}

#[test]
fn clear_does_not_retry_a_second_fence_change_pg() {
    clear_fence_race(
        "clear_does_not_retry_a_second_fence_change_pg",
        ClearFenceRace::ChangedAgain,
    );
}

#[test]
fn clear_confirms_a_sibling_retirement_without_closing_again_pg() {
    clear_fence_race(
        "clear_confirms_a_sibling_retirement_without_closing_again_pg",
        ClearFenceRace::SiblingRetired,
    );
}

#[test]
fn clear_retires_a_live_turn_without_inflight_pg() {
    use crate::services::discord::herdr_terminate::test_turn;
    use crate::services::provider::ProviderKind;
    let name = "clear_retires_a_live_turn_without_inflight_pg";
    with_node(name, Stored::Bound, async |rig, node| {
        let channel = ChannelId::new(CHANNEL);
        test_turn::start_without_inflight(
            &node.shared,
            ProviderKind::Claude,
            channel,
            51,
            "clear-active",
        )
        .await;
        let request = OperatorTerminate {
            session_key: node.key.clone(),
            execution_nonce: herdr::EXECUTION.into(),
        }
        .after_retire(|_| async { TerminationResult::Retired })
        .for_clear();
        let result =
            terminate_explicit_herdr_for_test(request, node.shared.clone(), &node.pool).await;
        assert_eq!(result, TerminationResult::Retired);
        assert_eq!(closes(rig), 1);
        assert!(test_turn::active(&node.shared, channel).await.is_none());
        assert_eq!(test_turn::inflight(channel), None);
    });
}

#[test]
fn idle_cleanup_defers_same_refusal_but_rechecks_replacement_pg() {
    let (results, _logs) = capture();
    crate::server::routes::dispatched_sessions::scan_repeated_idle_refusal(concat!(
        module_path!(),
        "::idle_cleanup_defers_same_refusal_but_rechecks_replacement_pg"
    ));
    if herdr::is_child() {
        let records = results.take();
        let refusals: Vec<_> = records
            .iter()
            .map(|event| {
                assert_eq!(event["result"], "refused");
                (event["execution_nonce"].as_str(), event["detail"].as_str())
            })
            .collect();
        assert_eq!(
            refusals,
            [
                ("81280600000000000000000000000001", "idle_threshold_not_met"),
                ("81280600000000000000000000000002", "idle_threshold_not_met"),
                ("81280600000000000000000000000002", "binding_unavailable"),
            ]
        );
    }
}

#[test]
fn six_hour_idle_cleanup_settles_a_rowless_turn_on_a_confirmed_end_pg() {
    use crate::services::discord::herdr_terminate::test_turn;
    use crate::services::provider::ProviderKind;
    use session_host::herdr_host::{HostedIdlePolicy, confirm_idle_cleanup_key_pg};
    let name = "six_hour_idle_cleanup_settles_a_rowless_turn_on_a_confirmed_end_pg";
    with_node(name, Stored::Bound, async |rig, node| {
        let channel = ChannelId::new(CHANNEL);
        test_turn::start_without_inflight(
            &node.shared,
            ProviderKind::Claude,
            channel,
            51,
            "idle-active",
        )
        .await;
        node.shared
            .mailbox(channel)
            .age_active_turn_for_test(std::time::Duration::from_secs(6 * 3600))
            .await;
        sqlx::query("UPDATE sessions SET last_heartbeat = NOW() - interval '7 hours' WHERE session_key = $1")
            .bind(&node.key).execute(&node.pool).await.unwrap();
        let policy = HostedIdlePolicy {
            local_owner_enabled: |owner| owner == herdr::NODE,
            minimum_idle_minutes: || 360,
        };
        let guard = confirm_idle_cleanup_key_pg(&node.pool, &node.key, Some(360), policy)
            .await
            .unwrap()
            .unwrap();
        rig.restore_shell();
        let request = OperatorTerminate {
            session_key: node.key.clone(),
            execution_nonce: herdr::EXECUTION.into(),
        }
        .for_idle_cleanup(guard, node.pool.clone());
        let result =
            terminate_explicit_herdr_for_test(request, node.shared.clone(), &node.pool).await;
        assert_eq!(result, TerminationResult::Retired);
        assert_eq!(closes(rig), 0);
        assert!(test_turn::active(&node.shared, channel).await.is_none());
        let status: String =
            sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
                .bind(&node.key)
                .fetch_one(&node.pool)
                .await
                .unwrap();
        assert_eq!(status, "disconnected");
    });
}

mod session_core_tests {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
    use crate::services::discord::herdr_terminate::{
        root_replaced::close_expired_bound, test_turn,
    };
    use crate::services::provider::ProviderKind;
    use session_host::herdr_host::{HostedIdlePolicy, confirm_idle_cleanup_key_pg};
    use session_host::registry::CoreExecution;
    use session_host::registry::session_core_rig_tests::FakeCore;
    use session_host::{HostKey, HostKind, HostMutation};

    fn on_each_core(name: &str, body: impl AsyncFn(&Node, &FakeCore, &HostedExecution)) {
        let Some((rig, runtime)) = rig_child(&format!("session_core_tests::{name}")) else {
            return;
        };
        for kind in [HostKind::HerdrCore, HostKind::Rex] {
            let _root = crate::config::TestRuntimeRootGuard::new();
            runtime.block_on(async {
                let node = Node::store(&rig, Stored::Bound).await;
                let core = FakeCore::start(kind);
                let mut record = rig.record_as(
                    (&node.shared.token_hash, &node.key),
                    herdr::HostedState::Bound,
                    "claude",
                );
                let _hosts = core.take_over_stored(&node.pool, &mut record, &[]).await;
                body(&node, &core, &record).await;
                assert_eq!(closes(&rig), 0, "{kind:?}");
                node.finish().await;
            });
        }
    }

    fn live(core: &FakeCore) -> bool {
        core.world().sessions[0].live
    }

    fn takes_input(record: &HostedExecution) -> bool {
        let pressed = CoreExecution::of(record).unwrap().press(&[HostKey::Escape]);
        matches!(pressed, Ok(HostMutation::Confirmed))
    }

    async fn assert_retired(node: &Node, core: &FakeCore) {
        let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
        assert_eq!(node.row().await, Some(retired), "{:?}", core.kind());
        assert!(!live(core), "{:?}", core.kind());
    }

    #[test]
    fn an_operator_ends_a_core_session_only_once_its_core_answers_pg() {
        let name = "an_operator_ends_a_core_session_only_once_its_core_answers_pg";
        on_each_core(name, async |node, core, record| {
            core.reachable(false);
            let (status, reply) = node.terminate(herdr::EXECUTION).await;
            assert_eq!(status, StatusCode::CONFLICT, "{reply}");
            assert_eq!(reply["detail"], "session host did not answer", "{reply}");
            core.reachable(true);
            assert_eq!((node.row().await, live(core)), (node.bound(), true));
            assert!(herdr::held() && takes_input(record), "{:?}", core.kind());

            let (status, reply) = node.terminate(herdr::EXECUTION).await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_retired(node, core).await;
            assert!(!herdr::held() && !takes_input(record), "{:?}", core.kind());
        });
    }

    #[test]
    fn a_clear_ends_a_core_session_and_settles_its_turn_pg() {
        let name = "a_clear_ends_a_core_session_and_settles_its_turn_pg";
        on_each_core(name, async |node, core, _| {
            let (channel, claude) = (ChannelId::new(CHANNEL), ProviderKind::Claude);
            test_turn::start_without_inflight(&node.shared, claude, channel, 51, "core-clear")
                .await;
            let request = OperatorTerminate {
                session_key: node.key.clone(),
                execution_nonce: herdr::EXECUTION.into(),
            };
            let request = request
                .after_retire(|_| async { TerminationResult::Retired })
                .for_clear();
            let cleared =
                terminate_explicit_herdr_for_test(request, node.shared.clone(), &node.pool);
            assert_eq!(cleared.await, TerminationResult::Retired);
            assert_retired(node, core).await;
            assert!(test_turn::active(&node.shared, channel).await.is_none());
        });
    }

    #[test]
    fn an_idle_cleanup_leaves_a_core_session_running_pg() {
        let name = "an_idle_cleanup_leaves_a_core_session_running_pg";
        on_each_core(name, async |node, core, _| {
            let aged = "UPDATE sessions SET last_heartbeat = NOW() - interval '7 hours'";
            sqlx::query(aged).execute(&node.pool).await.unwrap();
            let policy = HostedIdlePolicy {
                local_owner_enabled: |owner| owner == herdr::NODE,
                minimum_idle_minutes: || 360,
            };
            let confirmed = confirm_idle_cleanup_key_pg(&node.pool, &node.key, Some(360), policy);
            assert!(confirmed.await.is_err(), "{:?}", core.kind());
            assert_eq!((node.row().await, live(core)), (node.bound(), true));
        });
    }

    #[test]
    fn an_expired_core_session_closes_unless_terminations_are_turned_off_pg() {
        use crate::services::discord::recovery_engine::herdr_server_replaced::recover_expiry;
        use session_host::autostart::spawn::ensured_on_this_thread as herdr_starts;
        let name = "an_expired_core_session_closes_unless_terminations_are_turned_off_pg";
        on_each_core(name, async |node, core, record| {
            let channel = ChannelId::new(CHANNEL);
            let row = load(&node.pool, &node.key).await.unwrap();
            let locks = &node.shared.session_transition_locks;
            let transition = locks.acquire(channel).await.unwrap();
            let close = async |holds| {
                let holds = async move { holds };
                close_expired_bound(&node.shared, channel, &row, &transition, holds).await
            };
            let before = herdr_starts();
            let recovered = recover_expiry(&node.shared, &row, Some(&transition), false).await;
            assert_eq!((recovered, herdr_starts()), (None, before));
            node._switches.set_terminate(Some(false));
            assert_eq!(close(true).await, Err("expired_herdr_termination_disabled"));
            node._switches.set_terminate(None);
            assert_eq!(close(false).await, Err("expired_herdr_not_closed"));
            assert_eq!((node.row().await, live(core)), (node.bound(), true));
            assert!(takes_input(record), "{:?}", core.kind());
            assert_eq!(close(true).await, Ok(()), "{:?}", core.kind());
            assert_retired(node, core).await;
        });
    }
}
