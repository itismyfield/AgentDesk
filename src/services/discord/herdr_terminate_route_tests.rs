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
        std::fs::write(node.marker(), "tmux").unwrap();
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
