//! The turn status endpoint keeps its single-session fields and lists every working session.

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::agents::turn::load_agent_turn_status_pg;

/// Refuses every row so the read stays on heartbeats and never probes or captures tmux.
fn refuse_host<'a>(
    _: &'a sqlx::PgPool,
    _: Option<&'a str>,
    _: Option<&'a str>,
    _: &'a str,
    _: &'a str,
) -> BoxFuture<'a, Option<String>> {
    Box::pin(async { Some("test host".to_string()) })
}

async fn seed_session(
    pool: &sqlx::PgPool,
    key: &str,
    status: &str,
    thread: Option<&str>,
    age_secs: i64,
) {
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, thread_channel_id,
                               last_heartbeat, created_at)
         VALUES ($1, 'turn-agent', 'claude', $2, $3,
                 NOW() - make_interval(secs => $4), NOW() - INTERVAL '1 hour')",
    )
    .bind(key)
    .bind(status)
    .bind(thread)
    .bind(age_secs as f64)
    .execute(pool)
    .await
    .unwrap();
}

async fn turn_status(seed: &[(&str, &str, Option<&str>, i64)]) -> Value {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "turn-agent", Some("7884891"), None)
        .await;
    for (key, status, thread, age) in seed {
        seed_session(&pool, key, status, *thread, *age).await;
    }
    let status = load_agent_turn_status_pg(&pool, "turn-agent", refuse_host)
        .await
        .unwrap_or_else(|_| panic!("turn status"));
    pool.close().await;
    pg_db.drop().await;
    status
}

const MAIN: &str = "remote-i8489:AgentDesk-claude-adk-cc";
const THREAD: &str = "remote-i8489:AgentDesk-claude-adk-cc-t1500628371829428350";

#[tokio::test(flavor = "current_thread")]
async fn concurrent_channel_and_thread_turns_both_listed_pg() {
    let status = turn_status(&[
        (MAIN, "turn_active", None, 5),
        (THREAD, "turn_active", Some("1500628371829428350"), 10),
        ("remote-i8489:AgentDesk-claude-adk-old", "idle", None, 20),
    ])
    .await;
    let listed: Vec<(&str, &str)> = status["active_sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("active_sessions missing: {status}"))
        .iter()
        .map(|session| {
            let field = |name: &str| session[name].as_str().unwrap_or("-");
            (field("session_key"), field("thread_channel_id"))
        })
        .collect();
    assert_eq!(
        listed,
        [(MAIN, "-"), (THREAD, "1500628371829428350")],
        "{status}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn turn_status_top_level_fields_unchanged_pg() {
    let idle = turn_status(&[]).await;
    let mut expected_idle = json!({"agent_id": "turn-agent", "status": "idle",
        "recent_output_source": "none", "tool_events": [], "tool_count": 0});
    for field in [
        "started_at",
        "updated_at",
        "recent_output",
        "session_key",
        "tmux_session",
        "provider",
        "thread_channel_id",
        "active_dispatch_id",
        "last_heartbeat",
        "current_tool_line",
        "prev_tool_status",
    ] {
        expected_idle[field] = Value::Null;
    }
    for (field, value) in expected_idle.as_object().unwrap() {
        assert_eq!(&idle[field], value, "{field}: {idle}");
    }

    let working = turn_status(&[
        (THREAD, "turn_active", Some("1500628371829428350"), 5),
        (MAIN, "idle", None, 10),
    ])
    .await;
    let expected = json!({
        "agent_id": "turn-agent",
        "status": "turn_active",
        "session_key": THREAD,
        "tmux_session": "AgentDesk-claude-adk-cc-t1500628371829428350",
        "provider": "claude",
        "thread_channel_id": "1500628371829428350",
        "active_dispatch_id": null,
        "recent_output": null,
        "recent_output_source": "none",
        "tool_events": [],
        "tool_count": 0,
        "host_unsupported": "test host",
    });
    for (field, value) in expected.as_object().unwrap() {
        assert_eq!(&working[field], value, "{field}: {working}");
    }
    for field in ["started_at", "last_heartbeat"] {
        assert!(working[field].is_string(), "{field}: {working}");
    }
}
