//! The session force-kill through the production router on the fake Herdr rig and a throwaway PG:
//! its disconnect and dispatch failure or retry happen only once the scoped run retired and settled.

use super::*;
use crate::services::cluster::node_registry::force_kill::{Authority, CLI_MEDIA, FORWARD_MEDIA};
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::dispatched_sessions::herdr_probe_tests::{
    SettlementWindowProbe, probe_before_released, probe_before_selection,
};

const AGENT: &str = "e08-agent";
const RUN: &str = "e08-run";
const SELECTOR: &str = "claude-e08";

/// The rig for test `name` in its own child, on a current-thread runtime so every probe runs.
fn rig_e08(
    name: &str,
    provider_alive: bool,
) -> Option<(herdr::P11TerminationRig, tokio::runtime::Runtime)> {
    if !herdr::in_child(&format!("{}::{name}", module_path!()), CHANNEL) {
        return None;
    }
    let rig = herdr::P11TerminationRig::boot_with(CHANNEL, provider_alive);
    rig.thread_installer()();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap();
    Some((rig, runtime))
}

/// What a force-kill may change: session row and provider session id, both dispatches, their
/// retries, the auto-queue run, the queue, the hosted row, the input hold and Herdr's writes.
#[derive(Debug, Clone, PartialEq)]
struct Killed {
    session: (String, Option<String>, Option<String>),
    dispatches: Vec<(String, String)>,
    retries: Vec<(String, i64)>,
    run: String,
    queued: Vec<String>,
    row: Option<(herdr::HostedState, String)>,
    held: bool,
    writes: Vec<(String, String)>,
}

impl Killed {
    /// Herdr received closes of the rig's pane only: never a provider input.
    fn closes(&self) -> usize {
        let close =
            |(method, pane): &(String, String)| method.ends_with(".close") && pane == "w1-1";
        assert!(self.writes.iter().all(close), "{:?}", self.writes);
        self.writes.len()
    }

    /// `self` with only Herdr's writes taken from `other`.
    fn but_writes(&self, other: &Self) -> Self {
        Self {
            writes: other.writes.clone(),
            ..self.clone()
        }
    }
}

fn kept(status: &str, dispatch: Option<&str>) -> (String, Option<String>, Option<String>) {
    (
        status.into(),
        dispatch.map(str::to_string),
        Some(SELECTOR.into()),
    )
}

fn path(key: &str) -> String {
    let key = key.replace('/', "%2F").replace(':', "%3A");
    format!("/sessions/{key}/force-kill")
}

async fn cli_kill(app: axum::Router, key: &str, peer: &str) -> (StatusCode, Value) {
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;

    let peer = peer.parse::<std::net::SocketAddr>().unwrap();
    let request = axum::http::Request::post(path(key))
        .extension(axum::extract::ConnectInfo(peer))
        .header("authorization", format!("Bearer {AUTH}"))
        .header("content-type", CLI_MEDIA)
        .body(Body::from(r#"{"retry":true,"reason":"e08 test"}"#))
        .unwrap();
    let reply = app.oneshot(request).await.unwrap();
    let status = reply.status();
    let bytes = to_bytes(reply.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

impl Node {
    /// The bound execution as the agent's session on its dispatched card, and an active auto-queue
    /// run of the agent whose only entry already failed, so an activation completes the run.
    async fn bind_e08(
        rig: &herdr::P11TerminationRig,
        state: impl Into<Option<herdr::HostedState>>,
    ) -> Self {
        let node = Self::bind_execution(rig, state.into(), Some(DISPATCH)).await;
        let channel = CHANNEL.to_string();
        sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ($1, 'E08', 'claude', $2)")
            .bind(AGENT).bind(&channel).execute(&node.pool).await.unwrap();
        for statement in [
            "INSERT INTO kanban_cards (id, title, status, assigned_agent_id) VALUES ('e08-card', 'e08', 'in_progress', 'e08-agent'), ('e08-aq-card', 'aq', 'in_progress', 'e08-agent')",
            "UPDATE task_dispatches SET kanban_card_id = 'e08-card', to_agent_id = 'e08-agent', dispatch_type = 'implementation', title = id, context = '{}', retry_count = 0",
            "INSERT INTO auto_queue_runs (id, repo, agent_id, status) VALUES ('e08-run', 'repo', 'e08-agent', 'active')",
            "INSERT INTO auto_queue_slots (agent_id, slot_index, assigned_run_id, assigned_thread_group, thread_id_map) VALUES ('e08-agent', 0, 'e08-run', 0, CAST('{}' AS jsonb))",
            "INSERT INTO auto_queue_entries (id, run_id, kanban_card_id, agent_id, status) VALUES ('e08-entry', 'e08-run', 'e08-aq-card', 'e08-agent', 'failed')",
        ] {
            sqlx::query(statement).execute(&node.pool).await.unwrap();
        }
        node.sql("UPDATE sessions SET agent_id = 'e08-agent', claude_session_id = $2 WHERE session_key = $1", Some(SELECTOR)).await;
        node
    }

    async fn kill(&self, retry: bool) -> (StatusCode, Value) {
        self.post(
            &path(&self.key),
            json!({"retry": retry, "reason": "e08 test"}),
        )
        .await
    }

    /// The force-kill as its own task, so the test can drop or outlive its request.
    fn spawn_kill(&self, retry: bool) -> tokio::task::JoinHandle<(StatusCode, Value)> {
        let (app, uri) = (self.app(), path(&self.key));
        tokio::spawn(async move {
            let bearer = format!("Bearer {AUTH}");
            let headers = [("authorization", bearer.as_str()), JSON];
            let body = json!({"retry": retry, "reason": "e08 test"}).to_string();
            crate::server::routes::cancel_route_test_post(&app, &uri, &headers, &body).await
        })
    }

    async fn killed(&self, rig: &herdr::P11TerminationRig) -> Killed {
        let session = sqlx::query_as(
            "SELECT status, active_dispatch_id, claude_session_id FROM sessions WHERE session_key = $1",
        )
        .bind(&self.key);
        let dispatches =
            sqlx::query_as("SELECT id, status FROM task_dispatches WHERE id = ANY($1) ORDER BY id")
                .bind(vec![DISPATCH, SUCCESSOR]);
        let retries = sqlx::query_as(
            "SELECT status, retry_count::BIGINT FROM task_dispatches WHERE id <> ALL($1) ORDER BY created_at",
        )
        .bind(vec![DISPATCH, SUCCESSOR]);
        let queued = match self.shared.mailbox_peek(channel()) {
            Some(_) => test_queue::queued_texts(&self.shared, channel()).await,
            None => Vec::new(),
        };
        Killed {
            session: session.fetch_one(&self.pool).await.unwrap(),
            dispatches: dispatches.fetch_all(&self.pool).await.unwrap(),
            retries: retries.fetch_all(&self.pool).await.unwrap(),
            run: self.run_status().await,
            queued,
            row: herdr::row(&self.pool, &self.key).await,
            held: herdr::held(),
            writes: rig.writes(),
        }
    }

    async fn run_status(&self) -> String {
        sqlx::query_scalar("SELECT status FROM auto_queue_runs WHERE id = $1")
            .bind(RUN)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// The production router as the node `holder` serves it.
    fn app_on(&self, holder: &str) -> axum::Router {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(AUTH.into());
        let (pool, registry) = (Some(self.pool.clone()), Some(self.registry.clone()));
        crate::server::routes::cancel_route_test_app(config, pool, registry, holder)
    }

    /// A fresh database and runtime for the next case, the previous one dropped.
    async fn again_e08(previous: Self, rig: &herdr::P11TerminationRig) -> Self {
        previous.finish().await;
        Self::bind_e08(rig, herdr::HostedState::Bound).await
    }
}

/// The run's status, read after waiting long enough for a spawned activation to have run.
async fn run_after_activation(node: &Node) -> String {
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    node.run_status().await
}

// Positive control, retry off then on: on a writer-marked active row the force-kill retires, then
// under the exclusion disconnects and fails or retries once; drain and wake follow its release.
#[test]
fn e08_force_kill_retires_then_applies_effects_once_pg() {
    let Some((rig, runtime)) =
        rig_e08("e08_force_kill_retires_then_applies_effects_once_pg", false)
    else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind_e08(&rig, herdr::HostedState::Bound).await;
        node.sql("UPDATE sessions SET status = 'idle', active_dispatch_id = NULL, last_heartbeat = NULL WHERE session_key = $1 AND $2::TEXT IS NULL", None).await;
        let marker = json!({"session_key": node.key, "status": "turn_active", "provider": "claude",
            "channel_id": CHANNEL.to_string(), "dispatch_id": DISPATCH, "agent_id": AGENT,
            "turn_start_nonce": "turn-a", "dispatched_origin": true});
        let (status, reply) = node.post("/dispatched-sessions/webhook", marker).await;
        assert!(status.is_success(), "{status}: {reply}");
        assert_eq!(node.killed(&rig).await.session, kept("turn_active", Some(DISPATCH)));
        node.start(51, "turn-a", Some(DISPATCH)).await;
        test_queue::queue_original(&node.shared, channel()).await;
        let untouched = node.killed(&rig).await;
        let boot = Authority::register_for_test(&node.pool, herdr::NODE, true, json!({})).await;
        let app = node.app().layer(axum::Extension(boot));
        let (status, reply) = cli_kill(app.clone(), &node.key, "192.0.2.1:1234").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
        assert_eq!(node.killed(&rig).await, untouched);
        let (status, reply) = cli_kill(app, &node.key, "127.0.0.1:1234").await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(node.killed(&rig).await, untouched);
        let before = cancelled_events();
        let (held_flag, free_flag) = (ran(), ran());
        let (shared, probe_flag) = (node.shared.clone(), held_flag.clone());
        probe_before_postlude(Box::new(move || {
            Box::pin(async move {
                let lease = SessionTransitionLease::try_acquire(shared.as_ref(), channel());
                assert!(lease.is_err(), "the effects run under the transition");
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        let (shared, pool, key, probe_flag) = (node.shared.clone(), node.pool.clone(), node.key.clone(), free_flag.clone());
        probe_before_released(Box::new(move || {
            Box::pin(async move {
                let lease = SessionTransitionLease::try_acquire(shared.as_ref(), channel());
                assert!(lease.is_ok(), "the drain and the wake run once the transition is free");
                let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
                    .bind(&key).fetch_one(&pool).await.unwrap();
                assert_eq!(status, "disconnected", "the exclusion's effects came first");
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));

        let (status, reply) = node.kill(false).await;
        assert!(held_flag.load(Ordering::SeqCst) && free_flag.load(Ordering::SeqCst));
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(
            reply,
            json!({"ok": true, "tmux_killed": false, "inflight_cleared": true,
                "lifecycle_path": "herdr-terminate", "queued_remaining": 1, "queue_preserved": true,
                "dispatch_failed": DISPATCH, "retry_dispatch_id": null, "retry_limit": 5,
                "retry_skipped_reason": null, "queue_activation_requested": true,
                "termination": result("retired", "retired")})
        );
        let after = node.killed(&rig).await;
        assert_eq!(after.closes(), 1);
        assert_eq!(after.session, kept("disconnected", None));
        assert_eq!(after.dispatches, dispatches("failed", "dispatched"));
        assert!(after.retries.is_empty());
        assert_eq!(after.queued, [test_queue::ORIGINAL], "the queue is kept");
        assert_eq!((after.row, after.held), (retired(), false));
        assert_eq!(cancelled_events(), before + 1, "one cancel observation");
        wait_for("the agent's auto-queue to complete", async || {
            node.run_status().await == "completed"
        }).await;
        assert_eq!(node.run_status().await, "completed", "the agent's auto-queue woke");

        // With retry on, one retry dispatch is made through the origin's single writer, no wake.
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        let (status, reply) = node.kill(true).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert!(reply["retry_dispatch_id"].is_string(), "{reply}");
        assert_eq!(reply["queue_activation_requested"], false);
        let after = node.killed(&rig).await;
        assert_eq!((after.closes(), after.session.clone()), (1, kept("disconnected", None)));
        assert_eq!(after.dispatches, dispatches("failed", "dispatched"));
        assert_eq!(after.retries, [("pending".to_string(), 1)]);
        assert_eq!(run_after_activation(&node).await, "active", "a retry wakes nothing");
        node.finish().await;
    });
}

// Every refusal or failure leaves session, dispatches, retries, run and queue as they were, a 500
// past the close; only a retired, settled run reaches the effects.
#[test]
fn e08_force_kill_failure_matrix_pg() {
    let Some((rig, runtime)) = rig_e08("e08_force_kill_failure_matrix_pg", false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let refused_case = async |node: &Node, expected: (StatusCode, Value), closes: usize| {
            let untouched = node.killed(&rig).await;
            let (status, reply) = node.kill(true).await;
            assert_eq!((status, reply["termination"].clone()), expected, "{reply}");
            let after = node.killed(&rig).await;
            assert_eq!(after.closes(), untouched.closes() + closes);
            assert_eq!(after.but_writes(&untouched), untouched);
        };
        let conflict = |name: &str, detail: &str| (StatusCode::CONFLICT, result(name, detail));
        let failed = |detail: &str| (StatusCode::INTERNAL_SERVER_ERROR, result("indeterminate", detail));

        // A stored Retired record is refused: no close and no replay of any effect.
        let node = Node::bind_e08(&rig, herdr::HostedState::Retired).await;
        test_queue::queue_original(&node.shared, channel()).await;
        refused_case(&node, conflict("refused", "execution identity differs"), 0).await;

        // A transition held by someone else past the wait is a refusal.
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        test_queue::queue_original(&node.shared, channel()).await;
        let held = node.shared.session_transition_locks.lock(channel()).lock_owned().await;
        refused_case(&node, conflict("refused", "transition busy"), 0).await;
        drop(held);

        // Herdr asking for a confirmation is a typed refusal after one close; nothing is resent.
        rig.require_confirmation(true);
        let detail = "herdr asks for a confirmation the service never gives";
        refused_case(&node, conflict("confirmation_required", detail), 1).await;
        rig.require_confirmation(false);

        // A close whose endpoint then vanished is a 500 that applies nothing.
        let flag = ran();
        let probe_flag = flag.clone();
        probe_after_close(Box::new(move || {
            Box::pin(async move {
                herdr::clear_endpoints_here();
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        refused_case(&node, failed("no local endpoint after the close"), 1).await;
        assert!(flag.load(Ordering::SeqCst));
        rig.thread_installer()();

        // A successor execution taking the row before the retire leaves it the successor's.
        let closed = node.killed(&rig).await.closes();
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        let (flag, pool, key) = (ran(), node.pool.clone(), node.key.clone());
        let probe_flag = flag.clone();
        probe_after_close(Box::new(move || {
            Box::pin(async move {
                sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(hosted_execution, '{execution_nonce}', '\"fedcba9876543210fedcba9876543210\"'), '{source_ref,execution_nonce}', '\"fedcba9876543210fedcba9876543210\"') WHERE session_key = $1")
                    .bind(&key).execute(&pool).await.unwrap();
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        let (status, reply) = node.kill(true).await;
        assert!(flag.load(Ordering::SeqCst));
        assert_eq!((status, reply["termination"].clone()), failed("retire CAS stale"));
        let after = node.killed(&rig).await;
        assert_eq!((after.closes(), after.session.clone()), (closed, kept("turn_active", Some(DISPATCH))));
        assert_eq!((after.dispatches, after.retries), (dispatches("dispatched", "dispatched"), vec![]));

        // The retire landed but the turn's settlement failed: past the retire, still no effect.
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        test_turn::arm_settlement_panic();
        let (status, reply) = node.kill(true).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        let detail = reply["termination"]["detail"].as_str().unwrap();
        assert!(detail.starts_with("retired, hold released; "), "{detail}");
        let after = node.killed(&rig).await;
        assert_eq!((after.row.clone(), after.session.clone()), (retired(), kept("turn_active", Some(DISPATCH))));
        assert_eq!((after.dispatches, after.retries), (dispatches("dispatched", "dispatched"), vec![]));

        // The switch turned off between the pick and the adapter: Disabled, nothing run or wired back.
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        let flag = ran();
        let probe_flag = flag.clone();
        probe_before_selection(Box::new(move || {
            Box::pin(async move {
                let mut config = (*crate::config_live_reload::current().unwrap()).clone();
                config.runtime.herdr_terminate_enabled = None;
                crate::config_live_reload::install(config);
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        refused_case(&node, conflict("disabled", "terminate disabled"), 0).await;
        assert!(flag.load(Ordering::SeqCst));
        node._switches.set_terminate(Some(true));

        // A successor execution took the row before the effects: its row is never disconnected
        // and no dispatch outcome follows.
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        let (flag, pool, key) = (ran(), node.pool.clone(), node.key.clone());
        let probe_flag = flag.clone();
        probe_before_postlude(Box::new(move || {
            Box::pin(async move {
                sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(jsonb_set(hosted_execution, '{state}', '\"bound\"'), '{execution_nonce}', '\"fedcba9876543210fedcba9876543210\"'), '{source_ref,execution_nonce}', '\"fedcba9876543210fedcba9876543210\"') WHERE session_key = $1")
                    .bind(&key).execute(&pool).await.unwrap();
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        let (status, reply) = node.kill(true).await;
        assert!(flag.load(Ordering::SeqCst));
        assert_eq!((status, reply["termination"].clone()), (StatusCode::INTERNAL_SERVER_ERROR, result("retired", "retired")));
        assert!(reply["error"].as_str().unwrap().contains("session row moved on"), "{reply}");
        let after = node.killed(&rig).await;
        assert_eq!(after.session, kept("turn_active", Some(DISPATCH)), "never disconnected");
        assert_eq!((after.dispatches, after.retries), (dispatches("dispatched", "dispatched"), vec![]));
        assert_eq!(run_after_activation(&node).await, "active", "nothing woke");

        // The effects meet a dispatch another writer already finished: the terminal status stays.
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        sqlx::query("UPDATE task_dispatches SET status = 'completed' WHERE id = $1").bind(DISPATCH).execute(&node.pool).await.unwrap();
        let (status, reply) = node.kill(true).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["retry_dispatch_id"], Value::Null);
        let after = node.killed(&rig).await;
        assert_eq!(after.dispatches, dispatches("completed", "dispatched"), "never rewritten to failed");
        assert!(after.retries.is_empty());
        node.finish().await;
    });
}

// A dropped request's run still retires and applies its effects, one retry. A request repeated
// after the retire replays nothing, and two at once retire once with one retry.
#[test]
fn e08_force_kill_duplicate_abort_restart_pg() {
    let Some((rig, runtime)) = rig_e08("e08_force_kill_duplicate_abort_restart_pg", false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind_e08(&rig, herdr::HostedState::Bound).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        let mut hold = rig.hold_next_write();
        let request = node.spawn_kill(true);
        tokio::time::timeout(Duration::from_secs(10), &mut hold.reached)
            .await
            .expect("the close reached Herdr")
            .unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        hold.release.send(()).unwrap();
        wait_for("the dropped run's effects", async || {
            node.killed(&rig).await.retries.len() == 1
        })
        .await;
        let after = node.killed(&rig).await;
        assert_eq!((after.session.clone(), after.row.clone()), (kept("disconnected", None), retired()));
        assert_eq!(after.dispatches, dispatches("failed", "dispatched"));

        // The row reads active again on the successor: a repeat neither closes nor retries.
        node.sql("UPDATE sessions SET status = 'turn_active', active_dispatch_id = $2 WHERE session_key = $1", Some(SUCCESSOR)).await;
        let before = node.killed(&rig).await;
        let (status, reply) = node.kill(true).await;
        let refused = result("refused", "execution identity differs");
        assert_eq!((status, reply["termination"].clone()), (StatusCode::CONFLICT, refused));
        assert_eq!(node.killed(&rig).await, before);
        drop(hold);

        // Two requests at once on a live row whose pane already ended: one retire, one retry.
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a", Some(DISPATCH)).await;
        let (first, second) = tokio::join!(node.kill(true), node.kill(true));
        let mut statuses = [first.0, second.0];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT], "{first:?} {second:?}");
        let after = node.killed(&rig).await;
        assert_eq!(after.retries, [("pending".to_string(), 1)], "one retry");
        assert_eq!(after.dispatches, dispatches("failed", "dispatched"));
        node.finish().await;
    });
}

/// A probe in which turn A ends naturally and turn B starts for the successor dispatch, which
/// the row then names as its active one.
pub(super) fn successor_takes_over(node: &Node, flag: Arc<AtomicBool>) -> SettlementWindowProbe {
    let (shared, pool, key) = (node.shared.clone(), node.pool.clone(), node.key.clone());
    Box::new(move || {
        Box::pin(async move {
            let a = test_turn::active(&shared, channel()).await.unwrap();
            test_turn::finish_naturally(&shared, channel(), 51, "turn-a", &a).await;
            test_turn::start(&shared, channel(), 61, "turn-b").await;
            let mut row = inflight::load_inflight_state(&ProviderKind::Claude, CHANNEL).unwrap();
            row.dispatch_id = Some(SUCCESSOR.into());
            inflight::save_inflight_state(&row).unwrap();
            sqlx::query("UPDATE sessions SET active_dispatch_id = $2 WHERE session_key = $1")
                .bind(&key)
                .bind(SUCCESSOR)
                .execute(&pool)
                .await
                .unwrap();
            flag.store(true, Ordering::SeqCst);
        })
    })
}

#[path = "http_force_identity_tests.rs"]
pub(super) mod identity;

#[path = "http_force_purge_tests.rs"]
mod purge;

#[path = "http_force_terminal_tests.rs"]
mod terminal;
