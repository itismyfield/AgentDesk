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
use crate::services::routines::store::{NewRoutine, RoutinePatch, RoutineStore};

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
async fn success_resets_interrupted_is_neutral_and_n_stays_pinned_for_the_streak_pg() {
    let (db, pool, store) = setup().await;
    let id = headless(&store, "pinned", 1).await;
    let first = claim_and_fail(&store).await;
    // N edited mid-streak applies to the next streak only.
    let limit_three = RoutinePatch {
        headless_failure_notice_limit: Some(3),
        ..RoutinePatch::default()
    };
    store.patch_routine(&id, limit_three).await.unwrap();
    // A run lost to a restart neither extends nor resets the streak.
    let lost = claim(&store).await;
    sqlx::query(
        "UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 second' WHERE id = $1",
    )
    .bind(&lost)
    .execute(&pool)
    .await
    .unwrap();
    store.recover_stale_running_runs().await.unwrap();
    sqlx::query("UPDATE routines SET next_due_at = NOW() - INTERVAL '1 minute' WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    // Second failure of a streak pinned to N = 1: the incident.
    claim_and_fail(&store).await;
    // A success resets; the next streak uses the new N = 3.
    let ok = claim(&store).await;
    let due_again = Some(Utc::now() - Duration::minutes(1));
    assert!(
        store
            .finish_run(&ok, None, None, None, due_again)
            .await
            .unwrap()
    );
    let next_first = claim_and_fail(&store).await;
    let next_second = claim_and_fail(&store).await;

    let key = |kind: &str, run: &str| format!("routine:{id}:{kind}:{run}");
    assert_eq!(
        rows(&pool).await,
        [
            row(NOTICE, key("headless_failure", &first)),
            row(INCIDENT, key("failure_incident", &first)),
            row(NOTICE, key("headless_failure", &next_first)),
            row(NOTICE, key("headless_failure", &next_second)),
        ]
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn thread_mode_runs_reserve_no_headless_events_and_headless_stalls_go_primary_pg() {
    let (db, pool, store) = setup().await;
    // Today's routines are null-mode thread runs: no headless event, whatever the streak.
    store.attach_routine(routine("legacy")).await.unwrap();
    for _ in 0..5 {
        claim_and_fail(&store).await;
    }
    assert_eq!(rows(&pool).await, []);

    // A paused headless routine's stall is announced on the agent's primary channel.
    let id = headless(&store, "stalled", 3).await;
    sqlx::query("UPDATE routines SET status = 'paused', next_due_at = NULL WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let paused = store.get_routine(&id).await.unwrap().expect("routine");
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    let status = logger.log_stale_paused(&store, &paused, 7200, 86_400).await;
    assert_eq!(status.status, "ok", "{status:?}");
    assert_eq!(
        rows(&pool).await,
        [row(
            "routine_paused_stale",
            format!("routine:{id}:paused_stale")
        )]
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_headless_routine_logs_no_lifecycle_event_and_no_census_verdict_pg() {
    use crate::services::routines::RoutineLifecycleEvent;
    let (db, pool, store) = setup().await;
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    let census = crate::services::routines::legacy_body_census::SCRIPT_REF;
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Headless,
        runner: json!({"kind": "quickjs", "script_ref": census}),
    };
    let mut seen = Vec::new();
    // The same census routine: headless, then null-mode with and without an agent as controls.
    // The agentless control resolves no target, so its verdict is recorded but never sent.
    for (name, definition, agent) in [
        ("quiet", Some(&definition), true),
        ("threaded", None, true),
        ("agentless", None, false),
    ] {
        let mut row = routine(name);
        row.script_ref = census.to_string();
        row.agent_id = agent.then(|| "boot-agent".to_string());
        let attached = store.attach_routine_with_execution(row, definition, 3);
        let attached = attached.await.unwrap();
        let lifecycle = logger
            .log_routine_event_with_store(&store, &attached, RoutineLifecycleEvent::Attached)
            .await;
        let run_id = claim(&store).await;
        store.pause_routine(&attached.id).await.unwrap();
        if name != "threaded" {
            let outcome = RoutineRunOutcome {
                run_id: run_id.clone(),
                routine_id: attached.id.clone(),
                script_ref: census.to_string(),
                action: "complete".into(),
                status: "succeeded".into(),
                result_json: None,
                error: None,
                fresh_context_guaranteed: false,
            };
            logger.log_run_outcome(&store, &outcome).await;
        }
        let posts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_outbox WHERE session_key LIKE 'routine:' || $1 || ':%'",
        )
        .bind(&attached.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let sections: String =
            sqlx::query_scalar("SELECT discord_log_sections::text FROM routine_runs WHERE id = $1")
                .bind(&run_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        seen.push((lifecycle.status, posts, sections.contains("public_result")));
    }
    assert_eq!(seen[0], ("skipped".to_string(), 0, false), "headless");
    assert_eq!(
        (seen[1].0.as_str(), seen[1].1),
        ("ok", 1),
        "null-mode lifecycle"
    );
    assert!(seen[2].2, "a null-mode census run records its verdict");

    // A census run whose mode cannot be read is not assumed to have a thread: nothing is
    // recorded or resolved for it.
    let mut row = routine("unread");
    (row.script_ref, row.agent_id) = (census.to_string(), None);
    let attached = store
        .attach_routine_with_execution(row, None, 3)
        .await
        .unwrap();
    let run_id = claim(&store).await;
    let outcome = RoutineRunOutcome {
        run_id: run_id.clone(),
        routine_id: attached.id.clone(),
        script_ref: census.to_string(),
        action: "complete".into(),
        status: "succeeded".into(),
        result_json: None,
        error: None,
        fresh_context_guaranteed: false,
    };
    sqlx::query("ALTER TABLE routine_runs RENAME COLUMN run_spec TO run_spec_unread")
        .execute(&pool)
        .await
        .unwrap();
    let unread = logger.log_run_outcome(&store, &outcome).await;
    let sections: String =
        sqlx::query_scalar("SELECT discord_log_sections::text FROM routine_runs WHERE id = $1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (unread.status.as_str(), sections.contains("public_result")),
        ("failed", false)
    );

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

#[tokio::test(flavor = "current_thread")]
async fn every_notice_of_a_run_its_thread_failed_goes_to_the_primary_channel_pg() {
    crate::services::discord::outbound::install_engine_ports();
    const SAVED: &str = "1479671302387081999";
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    // The census verdict is sent straight to Discord: this stand-in records where.
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = sent.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        seen.lock().unwrap().push(uri.path().to_string());
        async { axum::Json(json!({"id": "8117001"})) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let _api = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_DISCORD_API_BASE_URL",
        std::ffi::OsStr::new(&base),
    );
    let token = crate::runtime_layout::credential_token_path(root.path(), "notify");
    std::fs::create_dir_all(token.parent().unwrap()).unwrap();
    std::fs::write(token, "fixture-token").unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (db, pool, store) = setup().await;
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    let census = crate::services::routines::legacy_body_census::SCRIPT_REF;

    // The routine kept a thread. Its run ends for each way a thread can fail, or (control) for
    // another reason; an ordinary routine and the census routine are both logged.
    let ways = [
        Some("create_unconfirmed"),
        Some("refused"),
        Some("unreachable"),
        None,
    ];
    for (way, script) in ways
        .into_iter()
        .flat_map(|way| [(way, "plain.js"), (way, census)])
    {
        let mut row = routine(&format!("{}-{}", way.unwrap_or("other"), script.len()));
        (row.script_ref, row.discord_thread_id) = (script.to_string(), Some(SAVED.to_string()));
        let attached = store.attach_routine_with_execution(row, None, 3);
        let attached = attached.await.unwrap();
        let run_id = claim(&store).await;
        let mut result = json!({"status": "thread_unavailable"});
        if let Some(way) = way {
            result["thread_failure"] = json!(way);
        }
        assert!(
            store
                .fail_agent_run(&run_id, "no thread", Some(result.clone()), None)
                .await
                .unwrap()
        );
        store.pause_routine(&attached.id).await.unwrap();
        let outcome = RoutineRunOutcome {
            run_id: run_id.clone(),
            routine_id: attached.id.clone(),
            script_ref: script.to_string(),
            action: "agent".into(),
            status: "failed".into(),
            result_json: Some(result),
            error: Some("no thread".into()),
            fresh_context_guaranteed: false,
        };
        sent.lock().unwrap().clear();
        logger.log_run_outcome(&store, &outcome).await;
        let alerted = logger.alert_consecutive_failures(&store, &outcome, 1);
        assert_eq!(alerted.await.status, "ok", "{way:?} {script}");
        // Queued notices, then the channels the census verdict was posted to.
        let queued: Vec<String> = sqlx::query_scalar(
            "SELECT target FROM message_outbox
             WHERE session_key LIKE 'routine:' || $1 || ':%' ORDER BY id",
        )
        .bind(&attached.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        let posted = sent.lock().unwrap().clone();
        let channel = if way.is_some() { "6551001" } else { SAVED };
        let to = format!("channel:{channel}");
        if script == census {
            assert_eq!(queued, [to], "{way:?} census alert");
            let verdict = [format!("/channels/{channel}/messages")];
            assert_eq!(posted, verdict, "{way:?} census verdict");
        } else {
            assert_eq!(queued, [to.clone(), to], "{way:?} notice and alert");
            assert!(posted.is_empty(), "{way:?} {posted:?}");
        }
    }

    server.abort();
    pool.close().await;
    db.drop().await;
}
