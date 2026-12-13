use std::sync::{Arc, Mutex};

use rquickjs::{Function, Object};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::dispatched_sessions::hosted_execution::test_support::{
    TOKEN, future_schema, owner, pending, record, wire,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedState, install_pending_pg, load_hosted_execution_pg,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::session_host::HostLiveness;
use crate::services::stale_turn_reconciler::host_repair::{
    RepairRequest, observe_session_host_with, repair_stale_session_pg,
};

const AGENT: &str = "p4d-agent";
const STALE_REASON: &str = "Stale working session recovery — no active tmux session after 10min";

fn tmux_name(name: &str) -> String {
    format!("AgentDesk-claude-{name}")
}

fn key(name: &str) -> String {
    format!("claude/{TOKEN}/mac-mini:{}", tmux_name(name))
}

fn channel(index: usize) -> String {
    format!("14796713013870{index:05}")
}

async fn setup() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ($1, $1, 'claude', 'p4d-agent-channel')",
    )
    .bind(AGENT)
    .execute(&pool)
    .await
    .unwrap();
    (db, pool)
}

async fn seed_dispatch(pool: &PgPool, id: &str, status: &str) {
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id)
         VALUES ($1, $1, 'in_progress', $2)",
    )
    .bind(format!("card-{id}"))
    .bind(AGENT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO task_dispatches
            (id, kanban_card_id, to_agent_id, dispatch_type, status, title, context)
         VALUES ($1, $2, $3, 'implementation', $4, $1, '{}')",
    )
    .bind(id)
    .bind(format!("card-{id}"))
    .bind(AGENT)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

/// A `turn_active` row silent for 40 minutes, bound to its own `dispatch-<name>`.
async fn seed(pool: &PgPool, name: &str, index: usize, raw: Option<Value>, dispatch: &str) {
    let (key, channel) = (key(name), channel(index));
    let params = HookSessionUpsert {
        session_key: &key,
        instance_id: Some("test-node"),
        agent_id: Some(AGENT),
        provider: "claude",
        status: "idle",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        active_dispatch_id: None,
        thread_channel_id: None,
        channel_id: Some(&channel),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    };
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: TOKEN,
        channel_id: &channel,
    };
    upsert_hook_session_with_identity_pg(pool, params, Some(identity))
        .await
        .unwrap();
    let dispatch_id = format!("dispatch-{name}");
    seed_dispatch(pool, &dispatch_id, dispatch).await;
    sqlx::query(
        "UPDATE sessions SET status = 'turn_active', active_dispatch_id = $2, hosted_execution = $3,
                last_heartbeat = NOW() - INTERVAL '40 minutes'
         WHERE session_key = $1",
    )
    .bind(&key)
    .bind(&dispatch_id)
    .bind(raw)
    .execute(pool)
    .await
    .unwrap();
}

/// Session status, dispatch link (none/own/other id), session_info, dispatch status/reason
/// and event count.
async fn snapshot(pool: &PgPool, name: &str) -> Value {
    let row: (
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
        i64,
    ) = sqlx::query_as(
        "SELECT s.status,
                    CASE WHEN s.active_dispatch_id IS NULL THEN 'none'
                         WHEN s.active_dispatch_id = td.id THEN 'own'
                         ELSE s.active_dispatch_id END,
                    s.session_info, td.status,
                    td.result::jsonb->>'reason',
                    (SELECT COUNT(*) FROM dispatch_events e WHERE e.dispatch_id = td.id)
             FROM sessions s, task_dispatches td
             WHERE s.session_key = $1 AND td.id = $2",
    )
    .bind(key(name))
    .bind(format!("dispatch-{name}"))
    .fetch_one(pool)
    .await
    .unwrap();
    json!(row)
}

async fn session_id(pool: &PgPool, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM sessions WHERE session_key = $1")
        .bind(key(name))
        .fetch_optional(pool)
        .await
        .unwrap()
        .unwrap_or(-1)
}

fn observe(pool: &PgPool, key: &str, liveness: HostLiveness) -> (Value, Vec<String>) {
    let mut probed = Vec::new();
    let answer = observe_session_host_with(pool, key, |session, _| {
        probed.push(session.name.to_string());
        liveness
    });
    (answer.unwrap(), probed)
}

async fn repair(
    pool: &PgPool,
    name: &str,
    id: i64,
    observed: &str,
    fail: bool,
    clear: bool,
) -> Value {
    let request = RepairRequest {
        session_id: id,
        active_dispatch_id: Some(format!("dispatch-{name}")),
        active_turn_nonce: None,
        observed: observed.to_string(),
        fail_dispatch: fail,
        fail_reason: STALE_REASON.to_string(),
        clear_active_dispatch_id: clear,
    };
    repair_stale_session_pg(pool, &key(name), request)
        .await
        .unwrap()
}

// A Herdr record installed, the dispatch link moved or the row recreated after the
// observation: the repair writes nothing, and a dispatch it failed is rolled back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_after_the_row_changed_since_observation_writes_nothing_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = setup().await;
    for (index, name) in ["installed", "moved", "recreated"].into_iter().enumerate() {
        seed(&pool, name, 200 + index, None, "pending").await;
    }
    let observed_id = |name: &str| {
        let (observed, _) = observe(&pool, &key(name), HostLiveness::DeadOrAbsent);
        assert_eq!(observed["state"], "dead", "{name}: {observed}");
        observed["session_id"].as_i64().unwrap()
    };

    let id = observed_id("installed");
    let HostedLookup::Found(legacy) =
        load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(&key("installed"))).await
    else {
        panic!("installed row");
    };
    install_pending_pg(&pool, &legacy, pending(&owner(&channel(200)), "n1"))
        .await
        .unwrap();
    let before = snapshot(&pool, "installed").await;
    let result = repair(&pool, "installed", id, "dead", true, true).await;
    assert_eq!(result["deferred"], "herdr", "{result}");
    assert_eq!(snapshot(&pool, "installed").await, before);

    let id = observed_id("moved");
    seed_dispatch(&pool, "dispatch-moved-next", "pending").await;
    sqlx::query("UPDATE sessions SET active_dispatch_id = 'dispatch-moved-next' WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let before = snapshot(&pool, "moved").await;
    let result = repair(&pool, "moved", id, "dead", true, true).await;
    assert_eq!(result["deferred"], "row_changed", "{result}");
    assert_eq!(
        snapshot(&pool, "moved").await,
        before,
        "dispatch fail rolled back"
    );

    let id = observed_id("recreated");
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM task_dispatches WHERE id = 'dispatch-recreated'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM kanban_cards WHERE id = 'card-dispatch-recreated'")
        .execute(&pool)
        .await
        .unwrap();
    seed(&pool, "recreated", 203, None, "pending").await;
    let before = snapshot(&pool, "recreated").await;
    let result = repair(&pool, "recreated", id, "dead", true, true).await;
    assert_eq!(result["deferred"], "row_changed", "{result}");
    assert_eq!(snapshot(&pool, "recreated").await, before);
    pool.close().await;
    db.drop().await;
}

/// Starts a new turn on the row the way the turn-start hook does: same row, same dispatch.
async fn start_turn(pool: &PgPool, name: &str, index: usize, nonce: &str) {
    let (key, channel) = (key(name), channel(index));
    let params = HookSessionUpsert {
        session_key: &key,
        instance_id: Some("test-node"),
        agent_id: Some(AGENT),
        provider: "claude",
        status: "turn_active",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        active_dispatch_id: None,
        thread_channel_id: None,
        channel_id: Some(&channel),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: Some(nonce),
        dispatched_origin: false,
    };
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: TOKEN,
        channel_id: &channel,
    };
    upsert_hook_session_with_identity_pg(pool, params, Some(identity))
        .await
        .unwrap();
}

// A new turn started on the same row after the observation keeps its row id and dispatch
// link and changes only the nonce: the repair writes nothing and fails no dispatch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_after_a_new_turn_on_the_same_row_writes_nothing_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = setup().await;
    let cases = [
        ("turn-unlinked", "pending", false, true),
        ("turn-pending", "pending", true, true),
        ("turn-dispatched", "dispatched", true, true),
        ("turn-same", "pending", true, false),
    ];
    for (index, (name, dispatch, linked, new_turn)) in cases.into_iter().enumerate() {
        seed(&pool, name, 400 + index, None, dispatch).await;
        sqlx::query(
            "UPDATE sessions SET active_turn_nonce = 'turn-a',
                    active_dispatch_id = CASE WHEN $2 THEN active_dispatch_id END
             WHERE session_key = $1",
        )
        .bind(key(name))
        .bind(linked)
        .execute(&pool)
        .await
        .unwrap();
        let (observed, _) = observe(&pool, &key(name), HostLiveness::DeadOrAbsent);
        let id = observed["session_id"].as_i64().unwrap();
        if new_turn {
            start_turn(&pool, name, 400 + index, "turn-b").await;
            assert_eq!(session_id(&pool, name).await, id, "{name}: same row");
        }
        let before = snapshot(&pool, name).await;
        let request = RepairRequest {
            session_id: id,
            active_dispatch_id: linked.then(|| format!("dispatch-{name}")),
            active_turn_nonce: Some("turn-a".to_string()),
            observed: "dead".to_string(),
            fail_dispatch: linked,
            fail_reason: STALE_REASON.to_string(),
            clear_active_dispatch_id: true,
        };
        let result = repair_stale_session_pg(&pool, &key(name), request)
            .await
            .unwrap();
        if !new_turn {
            assert_eq!(result["repaired"], true, "{name}: {result}");
            continue;
        }
        assert_eq!(result["deferred"], "row_changed", "{name}: {result}");
        assert_eq!(result["detail"], "turn nonce changed", "{name}: {result}");
        assert_eq!(snapshot(&pool, name).await, before, "{name}: new turn kept");
    }
    assert_eq!(
        snapshot(&pool, "turn-same").await,
        json!(["idle", "none", "Dispatch failed", "failed", STALE_REASON, 1])
    );
    pool.close().await;
    db.drop().await;
}

/// Records the tmux side of `session.sendCommand`/`kill`; the kill audit takes `audit_delay`.
#[derive(Clone, Default)]
struct RecordingTmux {
    calls: Arc<Mutex<Vec<String>>>,
    audit_delay: std::time::Duration,
}

impl crate::engine::ops::exec_ops::SessionTmux for RecordingTmux {
    fn send_keys(
        &self,
        name: &str,
        keys: &[&str],
        timeout: Option<std::time::Duration>,
    ) -> Result<std::process::Output, String> {
        let call = format!("send-keys {name} {keys:?} {timeout:?}");
        self.calls.lock().unwrap().push(call);
        Err("fake tmux".to_string())
    }

    fn audit_kill(&self, name: &str) {
        self.calls.lock().unwrap().push(format!("audit {name}"));
        std::thread::sleep(self.audit_delay);
    }

    fn kill(
        &self,
        name: &str,
        reason: &str,
        timeout: Option<std::time::Duration>,
    ) -> Result<std::process::Output, String> {
        let call = format!("kill {name} {reason} {timeout:?}");
        self.calls.lock().unwrap().push(call);
        Err("fake tmux".to_string())
    }
}

/// Registers the session API over `tmux` and evaluates each JS expression to its JSON result.
fn call_session_api(pool: &PgPool, tmux: RecordingTmux, calls: &[String]) -> Vec<Value> {
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    context.with(|ctx| {
        ctx.globals()
            .set("agentdesk", Object::new(ctx.clone()).unwrap())
            .unwrap();
        crate::engine::ops::exec_ops::register_exec_ops(&ctx).unwrap();
        crate::engine::ops::exec_ops::register_session_command_ops_for_test(
            &ctx,
            Some(pool.clone()),
            tmux,
        )
        .unwrap();
        let eval =
            |call: &String| serde_json::from_str(&ctx.eval::<String, _>(call.as_str()).unwrap());
        calls.iter().map(|call| eval(call).unwrap()).collect()
    })
}

// `agentdesk.session.sendCommand/kill` refuse Herdr, missing, unknown and conflicting keys
// before any tmux call or kill audit; a legacy key reaches tmux once with its exact target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_command_api_reaches_tmux_only_for_legacy_rows_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = setup().await;
    let bound = Some(wire(&record(
        &owner(&channel(501)),
        "n1",
        HostedState::Bound,
    )));
    seed(&pool, "api-legacy", 500, None, "pending").await;
    seed(&pool, "api-herdr", 501, bound, "pending").await;
    seed(
        &pool,
        "api-future",
        502,
        Some(future_schema(&owner(&channel(502)))),
        "pending",
    )
    .await;
    let foreign = Some(wire(&pending(&owner(&channel(599)), "n9")));
    seed(&pool, "api-foreign", 503, foreign, "pending").await;
    let api = |key: &str| {
        [
            format!("agentdesk.session.sendCommand({key:?}, '/compact')"),
            format!("agentdesk.session.kill({key:?})"),
        ]
    };

    let refused = [
        (key("api-herdr"), "herdr_unsupported"),
        (key("api-absent"), "session_missing"),
        (key("api-future"), "host_unknown"),
        (key("api-foreign"), "row_conflict"),
        (tmux_name("api-legacy"), "session_missing"),
    ];
    for (key, reason) in refused {
        let tmux = RecordingTmux::default();
        for result in call_session_api(&pool, tmux.clone(), &api(&key)) {
            assert_eq!(
                (&result["refused"], &result["reason"]),
                (&json!(true), &json!(reason))
            );
        }
        assert!(tmux.calls.lock().unwrap().is_empty(), "{key}: no tmux call");
    }

    let tmux = RecordingTmux::default();
    call_session_api(&pool, tmux.clone(), &api(&key("api-legacy")));
    let name = tmux_name("api-legacy");
    assert_eq!(
        *tmux.calls.lock().unwrap(),
        [
            format!(r#"send-keys {name} ["/compact", "Enter"] None"#),
            format!("audit {name}"),
            format!("kill {name} force-kill via agentdesk.session.kill() None"),
        ]
    );

    // The kill audit outlasts the bridge budget, so the tmux kill must not start.
    let budget = std::time::Duration::from_millis(1500);
    let _deadline = crate::utils::bridge_deadline::ScopedBridgeDeadline::new(budget);
    let tmux = RecordingTmux {
        audit_delay: budget * 2,
        ..RecordingTmux::default()
    };
    let kill = [format!("agentdesk.session.kill({:?})", key("api-legacy"))];
    let result = call_session_api(&pool, tmux.clone(), &kill);
    assert_eq!(*tmux.calls.lock().unwrap(), [format!("audit {name}")]);
    assert_eq!(result[0]["ok"], false, "{result:?}");
    pool.close().await;
    db.drop().await;
}

fn run_policy_tick(
    pool: &PgPool,
    liveness: fn(&str) -> HostLiveness,
    inflights: Option<Value>,
    watch_legacy: bool,
) -> (Vec<String>, i32) {
    let read = |path: &str| {
        std::fs::read_to_string(std::path::Path::new(crate::runtime_layout::REPO_ROOT).join(path))
            .unwrap()
    };
    let helpers = read("policies/lib/timeouts-helpers.js");
    let monitor = read("policies/timeouts/active-monitor.js");
    let entry = read("policies/timeouts.js");
    let probed = Arc::new(Mutex::new(Vec::new()));
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let legacy_calls = context.with(|ctx| {
        ctx.globals().set("agentdesk", Object::new(ctx.clone()).unwrap()).unwrap();
        crate::engine::ops::log_ops::register_log_ops(&ctx).unwrap();
        crate::engine::ops::kv_ops::tests::register_kv_ops(&ctx, Some(pool.clone())).unwrap();
        crate::engine::ops::exec_ops::register_exec_ops(&ctx).unwrap();
        super::super::register_timeouts_ops(&ctx, Some(pool.clone())).unwrap();
        let ad: Object = ctx.globals().get("agentdesk").unwrap();
        let timeouts: Object = ad.get("timeouts").unwrap();
        let (pool, probed) = (pool.clone(), probed.clone());
        timeouts.set("__observeSessionHostRaw", Function::new(ctx.clone(), move |key: String| {
            observe_session_host_with(&pool, &key, |session, _| {
                probed.lock().unwrap().push(session.name.to_string());
                liveness(session.name)
            }).unwrap().to_string()
        }).unwrap()).unwrap();
        if let Some(rows) = inflights {
            let inflight: Object = ad.get("inflight").unwrap();
            inflight.set("__listRaw", Function::new(ctx.clone(), move || rows.to_string()).unwrap()).unwrap();
        }
        let script = format!(
            "(function() {{
                var legacyCalls = 0;
                if ({watch_legacy}) {{
                    ['listStaleWorkingSessions', 'listDeadlockCandidates', 'repairStaleSession'].forEach(function(name) {{
                        agentdesk.timeouts[name] = function() {{ legacyCalls++; return []; }};
                    }});
                }}
                var helpers = {{ exports: {{}} }};
                (function(module, exports) {{ {helpers} }})(helpers, helpers.exports);
                var monitor = {{ exports: {{}} }};
                (function(module) {{ {monitor} }})(monitor);
                var root = {{ exports: {{}} }};
                var require = function(name) {{
                    if (name === './lib/timeouts-helpers') return helpers.exports;
                    if (name === './timeouts/active-monitor') return monitor.exports;
                    return function(t) {{ ['I0','J','K'].forEach(function(s) {{ t['_section_' + s] = function() {{}}; }}); }};
                }};
                (function(module, require) {{ {entry} }})(root, require);
                root.exports.policy.onTick30s({{}});
                return legacyCalls;
            }})()"
        );
        ctx.eval::<i32, _>(script).unwrap()
    });
    let probed = probed.lock().unwrap().clone();
    (probed, legacy_calls)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_owner_preserves_the_four_automatic_counterexamples_pg() {
    for native in [false, true] {
        policy_counterexamples(native).await;
    }
}

async fn policy_counterexamples(native: bool) {
    let root = crate::config::TestRuntimeRootGuard::new();
    let (db, original) = setup().await;
    let pool =
        crate::services::stale_turn_reconciler::owner_boundary_tests::frozen_clock_pool(&original)
            .await;
    for (index, (name, age)) in [
        ("six-missing", 360),
        ("eleven-dispatch", 660),
        ("thirty-one-ambiguous", 1860),
        ("eleven-ready-inflight", 660),
        ("unknown", 1860),
    ]
    .into_iter()
    .enumerate()
    {
        seed(&pool, name, 400 + index, None, "pending").await;
        sqlx::query("UPDATE sessions SET last_heartbeat = NOW() - ($2::bigint * INTERVAL '1 second'), active_dispatch_id = CASE WHEN $3 THEN active_dispatch_id ELSE NULL END WHERE session_key = $1")
            .bind(key(name)).bind(age as i64).bind(name == "eleven-dispatch").execute(&pool).await.unwrap();
    }
    let rows = json!([{"session_key": key("eleven-ready-inflight"), "tmux_session_name": tmux_name("eleven-ready-inflight"), "updated_at": "2026-10-31 23:49:00"}]);
    let liveness = |name: &str| {
        if name.ends_with("unknown") {
            HostLiveness::ProbeError
        } else if name.ends_with("ambiguous") || name.ends_with("inflight") {
            HostLiveness::Live
        } else {
            HostLiveness::DeadOrAbsent
        }
    };
    if native {
        let dir = root.path().join("runtime/discord_inflight/claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("403.json"), rows[0].to_string()).unwrap();
        crate::services::stale_turn_reconciler::policy_io::maintain_policy_sessions_with(
            &pool,
            |key| observe_session_host_with(&pool, key, |session, _| liveness(session.name)),
        )
        .unwrap();
    } else {
        run_policy_tick(&pool, liveness, Some(rows), false);
    }
    for (name, expected) in [
        ("six-missing", "turn_active"),
        ("eleven-dispatch", "idle"),
        ("thirty-one-ambiguous", "idle"),
        ("eleven-ready-inflight", "turn_active"),
        ("unknown", "turn_active"),
    ] {
        assert_eq!(snapshot(&pool, name).await[0], expected, "{name}");
    }
    assert_eq!(
        snapshot(&pool, "eleven-dispatch").await,
        json!(["idle", "none", "Dispatch failed", "failed", STALE_REASON, 1])
    );
    pool.close().await;
    original.close().await;
    db.drop().await;
}
