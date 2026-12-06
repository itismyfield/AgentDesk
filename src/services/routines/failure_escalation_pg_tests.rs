//! Headless failure streaks against PostgreSQL: N notices, one N+1 command-bot incident and the
//! keys that keep re-logs, restarts and concurrent closes from adding or dropping one.
use std::sync::Arc;

use chrono::{Duration, Utc};
use serde_json::json;
use sqlx::PgPool;

use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::discord::health::routine_ports::build_routine_discord_logger;
use crate::services::routines::execution_mode::{ExecutionDefinition, RoutineExecutionMode};
use crate::services::routines::runtime::RoutineRunOutcome;
use crate::services::routines::store::{NewRoutine, RoutineStore};

fn store(pool: &PgPool) -> RoutineStore {
    RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    )
}

fn routine(name: &str) -> NewRoutine {
    NewRoutine {
        agent_id: Some("boot-agent".into()),
        fallback_agent_id: None,
        max_retries: Some(0),
        script_ref: format!("{name}.js"),
        name: name.into(),
        status: None,
        execution_strategy: "fresh".into(),
        schedule: None,
        next_due_at: Some(Utc::now() - Duration::minutes(1)),
        checkpoint: None,
        discord_thread_id: None,
        timeout_secs: None,
    }
}

async fn setup() -> (TestPostgresDb, PgPool, RoutineStore) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc)
         VALUES ('boot-agent', 'boot agent', 'claude', '6551001')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let store = store(&pool);
    (db, pool, store)
}

async fn headless(store: &RoutineStore, name: &str, limit: i32) -> String {
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Headless,
        runner: json!({"kind": "quickjs", "script_ref": format!("{name}.js")}),
    };
    store
        .attach_routine_with_execution(routine(name), Some(&definition), limit)
        .await
        .unwrap()
        .id
}

async fn claim(store: &RoutineStore) -> String {
    store
        .claim_due_runs(1)
        .await
        .unwrap()
        .pop()
        .expect("due run")
        .run_id
}

/// Fails the run and makes the routine due again.
async fn fail(store: &RoutineStore, run_id: &str) -> bool {
    store
        .fail_run(
            run_id,
            "boom",
            Some(json!({"status": "timeout"})),
            Some(Utc::now() - Duration::minutes(1)),
        )
        .await
        .unwrap()
}

async fn claim_and_fail(store: &RoutineStore) -> String {
    let run_id = claim(store).await;
    assert!(fail(store, &run_id).await);
    run_id
}

/// `(target, bot, reason, session_key)` of every routine-runtime outbox row, oldest first.
async fn rows(pool: &PgPool) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "SELECT target, bot, reason_code, session_key FROM message_outbox
         WHERE source = 'routine-runtime' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

fn row(reason: &str, key: String) -> (String, String, String, String) {
    (
        "agent:boot-agent".into(),
        "announce".into(),
        reason.into(),
        key,
    )
}

const NOTICE: &str = "routine_headless_failure";
const INCIDENT: &str = "routine_failure_incident";

#[tokio::test(flavor = "current_thread")]
async fn headless_streak_notifies_n_times_then_one_incident_then_merged_notices_pg() {
    let (db, pool, store) = setup().await;
    let id = headless(&store, "quiet", 3).await;
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);

    // Two pollers closing the same run store one failure and one event.
    let first = claim(&store).await;
    let (a, b) = tokio::join!(fail(&store, &first), fail(&store, &first));
    assert_eq!(u8::from(a) + u8::from(b), 1);
    let mut runs = vec![first.clone()];
    for _ in 0..5 {
        runs.push(claim_and_fail(&store).await);
    }
    // Re-logging the N+1 outcome and re-closing it add nothing.
    let outcome = RoutineRunOutcome {
        run_id: runs[3].clone(),
        routine_id: id.clone(),
        script_ref: "quiet.js".into(),
        action: "agent".into(),
        status: "failed".into(),
        result_json: None,
        error: Some("boom".into()),
        fresh_context_guaranteed: false,
    };
    logger.log_run_outcome(&store, &outcome).await;
    logger.alert_consecutive_failures(&store, &outcome, 3).await;
    assert!(!fail(&store, &runs[3]).await);

    let key = |kind: &str, run: &str| format!("routine:{id}:{kind}:{run}");
    assert_eq!(
        rows(&pool).await,
        [
            row(NOTICE, key("headless_failure", &runs[0])),
            row(NOTICE, key("headless_failure", &runs[1])),
            row(NOTICE, key("headless_failure", &runs[2])),
            row(INCIDENT, key("failure_incident", &first)),
            row(NOTICE, key("after_incident", &first)),
        ]
    );
    let thread: Option<String> =
        sqlx::query_scalar("SELECT discord_thread_id FROM routines WHERE id = $1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(thread, None, "headless never creates a routine thread");

    let mut attached = routine("attention");
    attached.agent_id = None;
    attached.discord_thread_id = Some("6551999".into());
    let attached = store.attach_routine(attached).await.unwrap();
    let claimed = store.claim_run_now(&attached.id).await.unwrap().unwrap();
    assert!(fail(&store, &claimed.run_id).await);
    let attention = RoutineRunOutcome {
        run_id: claimed.run_id,
        routine_id: attached.id,
        script_ref: attached.script_ref,
        ..outcome
    };
    assert_eq!(
        logger.log_run_outcome(&store, &attention).await.status,
        "ok"
    );

    let messages: Vec<(String, String)> = sqlx::query_as(
        "SELECT reason_code, content FROM message_outbox WHERE source = 'routine-runtime'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(messages.len(), 6);
    assert!(
        messages
            .iter()
            .any(|(reason, _)| reason == "routine_run_attention")
    );
    for (reason, content) in messages {
        assert!(
            content.contains(
                "대시보드의 ‘루틴’ 화면에서 해당 루틴의 실행 이력과 오류를 확인해 주세요."
            ),
            "{content:?}"
        );
        assert!(!content.contains("](/routines)"), "{content:?}");
        if reason == INCIDENT {
            assert!(content.contains("실패한 루틴을 다시 실행하지는 마세요."));
        }
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_headless_run_recovered_after_a_restart_posts_nothing_in_a_saved_thread_pg() {
    let (db, pool, store) = setup().await;
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Headless,
        runner: json!({"kind": "quickjs", "script_ref": "nightly.js"}),
    };
    let mut seen = Vec::new();
    // Both routines kept a thread from before; the null-mode one is the control.
    for (name, definition) in [("quiet", Some(&definition)), ("threaded", None)] {
        let mut row = routine(name);
        row.discord_thread_id = Some("1479671302387081999".to_string());
        let attached = store.attach_routine_with_execution(row, definition, 3);
        let attached = attached.await.unwrap();
        let run_id = claim(&store).await;
        // The process restarts mid-run: the lease runs out and recovery closes the run.
        sqlx::query("UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 minute'")
            .execute(&pool)
            .await
            .unwrap();
        let recovered = store.recover_stale_running_runs().await.unwrap();
        assert_eq!(recovered.len(), 1, "{name}");
        let closed = (&recovered[0].run_id, &recovered[0].routine_id);
        assert_eq!(closed, (&run_id, &attached.id), "{name}");
        let logged = logger.log_recovery(&store, &recovered[0]).await;
        store.pause_routine(&attached.id).await.unwrap();
        let posts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_outbox WHERE session_key LIKE 'routine:' || $1 || ':%'",
        )
        .bind(&attached.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        seen.push((logged.status, posts));
    }
    assert_eq!(seen[0], ("skipped".to_string(), 0), "headless");
    assert_eq!(seen[1], ("ok".to_string(), 1), "null-mode");

    pool.close().await;
    db.drop().await;
}
