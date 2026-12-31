use super::*;
use crate::services::chat::session_transition::SessionTransitionLease;
use crate::services::cluster::node_registry::force_kill::{Authority, CLI_MEDIA, FORWARD_MEDIA};
use crate::services::dispatched_sessions::hosted_probe_tests::{
    SettlementWindowProbe, probe_before_released, probe_before_selection,
};

const AGENT: &str = "e08-agent";
const SELECTOR: &str = "claude-e08";

#[derive(Debug, Clone, PartialEq)]
struct Killed {
    session: (String, Option<String>, Option<String>),
    queued: Vec<String>,
    row: Option<(hosted::HostedState, String)>,
    held: bool,
    writes: Vec<(String, String)>,
}

impl Killed {
    fn closes(&self) -> usize {
        let close = |(method, pane): &(String, String)| method == "terminal.kill" && pane == "t0";
        assert!(self.writes.iter().all(close), "{:?}", self.writes);
        self.writes.len()
    }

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
        .body(Body::from(r#"{"reason":"e08 test"}"#))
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
    async fn bind_e08(
        rig: &hosted::P11TerminationRig,
        state: impl Into<Option<hosted::HostedState>>,
    ) -> Self {
        let node = Self::bind_execution(rig, state.into(), None).await;
        let channel = CHANNEL.to_string();
        sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ($1, 'E08', 'claude', $2)")
            .bind(AGENT).bind(&channel).execute(&node.pool).await.unwrap();
        node.sql("UPDATE sessions SET agent_id = 'e08-agent', claude_session_id = $2 WHERE session_key = $1", Some(SELECTOR)).await;
        node
    }

    async fn kill(&self) -> (StatusCode, Value) {
        self.post(&path(&self.key), json!({"reason": "e08 test"}))
            .await
    }

    fn spawn_kill(&self) -> tokio::task::JoinHandle<(StatusCode, Value)> {
        let (app, uri) = (self.app(), path(&self.key));
        tokio::spawn(async move {
            let bearer = format!("Bearer {AUTH}");
            let headers = [("authorization", bearer.as_str()), JSON];
            let body = json!({"reason": "e08 test"}).to_string();
            crate::server::routes::cancel_route_test_post(&app, &uri, &headers, &body).await
        })
    }

    async fn killed(&self, rig: &hosted::P11TerminationRig) -> Killed {
        let session = sqlx::query_as(
            "SELECT status, active_dispatch_id, claude_session_id FROM sessions WHERE session_key = $1",
        )
        .bind(&self.key);
        let queued = match self.shared.mailbox_peek(channel()) {
            Some(_) => test_queue::queued_texts(&self.shared, channel()).await,
            None => Vec::new(),
        };
        Killed {
            session: session.fetch_one(&self.pool).await.unwrap(),
            queued,
            row: hosted::row(&self.pool, &self.key).await,
            held: hosted::held(),
            writes: rig.writes(),
        }
    }

    async fn force_kill_audits(&self) -> i64 {
        crate::db::discord_audit::publish_pending(crate::config::runtime_root, &self.pool, None)
            .await
            .unwrap();
        sqlx::query_scalar(
            "SELECT count(*) FROM audit_logs WHERE action = 'force_kill' AND entity_id = $1",
        )
        .bind(&self.key)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    fn app_on(&self, holder: &str) -> axum::Router {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(AUTH.into());
        let (pool, registry) = (Some(self.pool.clone()), Some(self.registry.clone()));
        crate::server::routes::cancel_route_test_app(config, pool, registry, holder)
    }

    async fn again_e08(previous: Self, rig: &hosted::P11TerminationRig) -> Self {
        previous.finish().await;
        Self::bind_e08(rig, hosted::HostedState::Bound).await
    }
}

#[test]
fn e08_force_kill_retires_then_applies_effects_once_pg() {
    let name = "e08_force_kill_retires_then_applies_effects_once_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind_e08(&rig, hosted::HostedState::Bound).await;
        node.sql("UPDATE sessions SET status = 'idle', last_heartbeat = NULL WHERE session_key = $1 AND $2::TEXT IS NULL", None).await;
        let marker = json!({"session_key": node.key, "status": "turn_active", "provider": "claude",
            "channel_id": CHANNEL.to_string(), "agent_id": AGENT,
            "turn_start_nonce": "turn-a", "dispatched_origin": true});
        let (status, reply) = node.post("/dispatched-sessions/webhook", marker).await;
        assert!(status.is_success(), "{status}: {reply}");
        assert_eq!(node.killed(&rig).await.session, kept("turn_active", None));
        node.start_with_waiting_input().await;
        let untouched = node.killed(&rig).await;
        let boot = Authority::register_for_test(&node.pool, hosted::NODE, true, json!({})).await;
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

        let (status, reply) = node.kill().await;
        assert!(held_flag.load(Ordering::SeqCst) && free_flag.load(Ordering::SeqCst));
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(
            reply,
            json!({"ok": true, "tmux_killed": false, "inflight_cleared": true,
                "lifecycle_path": "hosted-terminate", "queued_remaining": 1, "queue_preserved": true,
                "termination": result("retired", "retired")})
        );
        let after = node.killed(&rig).await;
        assert_eq!(after.closes(), 1);
        assert_eq!(after.session, kept("disconnected", None));
        assert_eq!(after.queued, [test_queue::ORIGINAL], "the queue is kept");
        assert_eq!((after.row, after.held), (retired(), false));
        assert_eq!(cancelled_events(), before + 1, "one cancel observation");
        node.finish().await;
    });
}

#[test]
fn e08_force_kill_failure_matrix_pg() {
    let name = "e08_force_kill_failure_matrix_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    runtime.block_on(async {
        let refused_case = async |node: &Node, expected: (StatusCode, Value), closes: usize| {
            let untouched = node.killed(&rig).await;
            let (status, reply) = node.kill().await;
            assert_eq!((status, reply["termination"].clone()), expected, "{reply}");
            let after = node.killed(&rig).await;
            assert_eq!(after.closes(), untouched.closes() + closes);
            assert_eq!(after.but_writes(&untouched), untouched);
        };
        let conflict = |name: &str, detail: &str| (StatusCode::CONFLICT, result(name, detail));
        let failed = |detail: &str| (StatusCode::INTERNAL_SERVER_ERROR, result("indeterminate", detail));

        let node = Node::bind_e08(&rig, hosted::HostedState::Retired).await;
        test_queue::queue_original(&node.shared, channel()).await;
        refused_case(&node, conflict("refused", "execution identity differs"), 0).await;

        let node = Node::again_e08(node, &rig).await;
        node.start_with_waiting_input().await;
        let held = node.shared.session_transition_locks.lock(channel()).lock_owned().await;
        refused_case(&node, conflict("refused", "transition busy"), 0).await;
        drop(held);



        rig.disconnect_after_close();
        refused_case(&node, failed("session host did not answer"), 1).await;
        rig.core.world().down = false;

        let closed = node.killed(&rig).await.closes();
        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a").await;
        let (flag, pool, key) = (ran(), node.pool.clone(), node.key.clone());
        let probe_flag = flag.clone();
        probe_after_close(Box::new(move || {
            Box::pin(async move {
                sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(hosted_execution, '{execution_nonce}', '\"fedcba9876543210fedcba9876543210\"'), '{source_ref,execution_nonce}', '\"fedcba9876543210fedcba9876543210\"') WHERE session_key = $1")
                    .bind(&key).execute(&pool).await.unwrap();
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        let (status, reply) = node.kill().await;
        assert!(flag.load(Ordering::SeqCst));
        assert_eq!((status, reply["termination"].clone()), failed("retire CAS stale"));
        let after = node.killed(&rig).await;
        assert_eq!((after.closes(), after.session.clone()), (closed, kept("turn_active", None)));

        let node = Node::again_e08(node, &rig).await;
        node.close_mailbox_during_settlement(false).await;
        let (status, reply) = node.kill().await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        let detail = reply["termination"]["detail"].as_str().unwrap();
        assert!(detail.starts_with("retired, hold released; "), "{detail}");
        let after = node.killed(&rig).await;
        assert_eq!((after.row.clone(), after.session.clone()), (retired(), kept("turn_active", None)));
        assert_eq!(node.force_kill_audits().await, 1, "a retired run is audited even when settlement fails");
        assert!(!test_turn::answers(&node.shared, channel()).await);

        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a").await;
        let flag = ran();
        let probe_flag = flag.clone();
        probe_before_selection(Box::new(move || {
            Box::pin(async move {
                let mut config = (*crate::config_live_reload::current().unwrap()).clone();
                config.runtime.session_terminate_enabled = Some(false);
                crate::config_live_reload::install(config);
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        refused_case(&node, conflict("disabled", "terminate disabled"), 0).await;
        assert!(flag.load(Ordering::SeqCst));
        node._switches.set_terminate(Some(true));

        let node = Node::again_e08(node, &rig).await;
        node.start(51, "turn-a").await;
        let (flag, pool, key) = (ran(), node.pool.clone(), node.key.clone());
        let probe_flag = flag.clone();
        probe_before_postlude(Box::new(move || {
            Box::pin(async move {
                sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(jsonb_set(hosted_execution, '{state}', '\"bound\"'), '{execution_nonce}', '\"fedcba9876543210fedcba9876543210\"'), '{source_ref,execution_nonce}', '\"fedcba9876543210fedcba9876543210\"') WHERE session_key = $1")
                    .bind(&key).execute(&pool).await.unwrap();
                probe_flag.store(true, Ordering::SeqCst);
            })
        }));
        let (status, reply) = node.kill().await;
        assert!(flag.load(Ordering::SeqCst));
        assert_eq!((status, reply["termination"].clone()), (StatusCode::INTERNAL_SERVER_ERROR, result("retired", "retired")));
        assert!(reply["error"].as_str().unwrap().contains("session row moved on"), "{reply}");
        let after = node.killed(&rig).await;
        assert_eq!(after.session, kept("turn_active", None), "never disconnected");
        node.finish().await;
    });
}

#[test]
fn e08_force_kill_duplicate_abort_restart_pg() {
    let name = "e08_force_kill_duplicate_abort_restart_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    runtime.block_on(async {
        let node = Node::bind_e08(&rig, hosted::HostedState::Bound).await;
        node.start(51, "turn-a").await;
        let mut hold = rig.hold_next_write();
        let request = node.spawn_kill();
        tokio::time::timeout(Duration::from_secs(10), &mut hold.reached)
            .await
            .expect("the close reached Hosted")
            .unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        hold.release.send(()).unwrap();
        wait_for("the dropped run's effects", async || {
            node.killed(&rig).await.session == kept("disconnected", None)
        })
        .await;
        let after = node.killed(&rig).await;
        assert_eq!((after.session.clone(), after.row.clone()), (kept("disconnected", None), retired()));

        node.sql("UPDATE sessions SET status = 'turn_active', active_dispatch_id = $2 WHERE session_key = $1", Some(SUCCESSOR)).await;
        let before = node.killed(&rig).await;
        let (status, reply) = node.kill().await;
        let refused = result("refused", "execution identity differs");
        assert_eq!((status, reply["termination"].clone()), (StatusCode::CONFLICT, refused));
        assert_eq!(node.killed(&rig).await, before);
        drop(hold);
        wait_for("one audit for the dropped run and none for the refused repeat", async || {
            node.force_kill_audits().await == 1
        })
        .await;

        let node = Node::again_e08(node, &rig).await;
        let mut execution = rig.record(&node.shared.token_hash, &node.key);
        let _hosts = rig.core.take_over_stored(&node.pool, &mut execution, &[]).await;
        node.start_with_waiting_input().await;
        let before = node.killed(&rig).await;
        assert_eq!(before.queued, [test_queue::ORIGINAL]);
        probe_after_capture(Box::new(|| Box::pin(async {
            let (captured, duplicate) = tokio::sync::oneshot::channel();
            probe_after_capture(Box::new(move || Box::pin(async move {
                captured.send(()).unwrap();
            })));
            tokio::time::timeout(Duration::from_secs(10), duplicate)
                .await
                .expect("both requests captured the active turn")
                .unwrap();
        })));
        let (first, second) = tokio::join!(node.kill(), node.kill());
        let mut statuses = [first.0, second.0];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT], "{first:?} {second:?}");
        let (success, conflict) = if first.0 == StatusCode::OK {
            (first.1, second.1)
        } else {
            (second.1, first.1)
        };
        assert_eq!(success["inflight_cleared"], true, "{success}");
        assert_eq!(conflict["termination"]["result"], "refused", "{conflict}");
        let after = node.killed(&rig).await;
        assert_eq!(after.closes(), before.closes() + 1);
        assert_eq!(after.session, kept("disconnected", None));
        assert_eq!(after.queued, before.queued);
        assert_eq!((after.row, after.held), (retired(), false));
        node.finish().await;
    });
}

pub(super) fn successor_takes_over(node: &Node, flag: Arc<AtomicBool>) -> SettlementWindowProbe {
    let (shared, pool, key) = (node.shared.clone(), node.pool.clone(), node.key.clone());
    Box::new(move || {
        Box::pin(async move {
            let a = test_turn::active(&shared, channel()).await.unwrap();
            test_turn::finish_naturally(&shared, channel(), 51, "turn-a", &a).await;
            test_turn::start(&shared, channel(), 61, "turn-b").await;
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
