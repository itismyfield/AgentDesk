//! Boot-time routine reliability against PostgreSQL: start deferral, the startup grace, and
//! the consecutive-failure alert.
use std::sync::Arc;

use chrono::{Duration, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::health::routine_ports::build_routine_discord_logger;
use crate::services::discord::test_fixtures::discord_http::MockDiscord;
use crate::services::routines::RoutineDiscordLogger;
use crate::services::routines::discord_log::routine_thread_delivery_bot;
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget,
};
use crate::services::routines::store::{NewRoutine, RoutineStore};
use crate::services::routines::{
    RoutineScriptLoader, after_startup_grace, run_due_tick, runtime::RoutineRunOutcome,
};
use axum::http::Method;
use futures::future::BoxFuture;
use serde_json::json;

fn store(pool: &PgPool) -> RoutineStore {
    RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    )
}

fn new_routine(name: &str, agent_id: Option<&str>, thread: Option<&str>) -> NewRoutine {
    NewRoutine {
        agent_id: agent_id.map(str::to_string),
        fallback_agent_id: None,
        max_retries: Some(0),
        script_ref: Some(format!("{name}.js")),
        name: name.to_string(),
        status: None,
        execution_strategy: "persistent".to_string(),
        schedule: Some("0 3 * * *".to_string()),
        next_due_at: Some(Utc::now() - Duration::minutes(5)),
        checkpoint: None,
        discord_thread_id: thread.map(str::to_string),
        timeout_secs: None,
    }
}

async fn run_row(pool: &PgPool, run_id: &str) -> (String, i32, Option<Value>) {
    sqlx::query_as("SELECT status, retry_count, result_json FROM routine_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("routine run row")
}

#[tokio::test(flavor = "current_thread")]
async fn computed_tick_context_access_preserves_active_inventory_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("computed.js");
    std::fs::write(
        &path,
        r#"agentdesk.routines.register({
            name: "Computed",
            tick(ctx) {
                const input = ctx;
                const items = input["automation" + "Inventory"] || [];
                return { action: "complete", result: {
                    active: items.some(item => item.pattern_id === "computed.js:*")
                }};
            }
        });"#,
    )
    .unwrap();
    let store = store(&pool);
    let loader = RoutineScriptLoader::new().unwrap();
    let mut routine = new_routine("computed", None, None);
    routine.script_ref = Some(loader.load_script(temp.path(), &path).unwrap());
    store.attach_routine(routine).await.unwrap();
    let (_, outcomes) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    let (status, _, result) = run_row(&pool, &outcomes[0].run_id).await;
    assert_eq!(status, "succeeded");
    assert_eq!(result.unwrap()["active"], true);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn scheduled_claim_during_leader_handoff_creates_one_run_pg() {
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use std::time::Duration;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let other = PgPool::connect(&db.database_url).await.unwrap();
    let old = store(&pool);
    let new = store(&other);
    let routine = old
        .attach_routine(new_routine("scheduled", None, None))
        .await
        .unwrap();
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE routine_runs IN SHARE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let overlap = async {
        poll_within(
            async || {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM pg_locks
                     WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database())
                       AND relation = 'routine_runs'::regclass AND NOT granted
                       AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
                )
                .fetch_one(&mut *gate)
                .await
                .unwrap();
                blocked.then_some(()).ok_or_else(|| "old leader has not reached insert".to_string())
            },
            WAIT_CAP,
            "old leader holds the due routine",
        )
        .await
        .unwrap();
        let skipped = tokio::time::timeout(Duration::from_secs(3), new.claim_due_runs(1)).await;
        gate.rollback().await.unwrap();
        skipped
            .expect("new leader must skip the locked routine")
            .unwrap()
    };
    let (claimed, skipped) = await_within(
        async { tokio::join!(old.claim_due_runs(1), overlap) },
        WAIT_CAP,
    )
    .await;
    let claimed = claimed.unwrap();
    assert_eq!(claimed.len(), 1);
    assert!(skipped.is_empty());
    assert!(new.claim_due_runs(1).await.unwrap().is_empty());
    let runs = new.list_runs(&routine.id, 2).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, claimed[0].run_id);
    other.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn slot_missed_during_startup_grace_runs_exactly_once_after_it_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let temp = tempfile::tempdir().unwrap();
    let script_path = temp.path().join("grace-slot.js");
    std::fs::write(
        &script_path,
        r#"agentdesk.routines.register({
          name: "Grace slot",
          tick(ctx) { return { action: "complete", result: { ok: true } }; }
        });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script_ref = loader.load_script(temp.path(), &script_path).unwrap();
    let store = store(&pool);
    let mut routine = new_routine("grace-slot", None, None);
    routine.script_ref = Some(script_ref);
    let routine = store.attach_routine(routine).await.unwrap();

    let tick = |secs: u64| {
        let due_tick = run_due_tick(&store, &loader, None, None, 10, false);
        after_startup_grace(std::time::Duration::from_secs(secs), 120, due_tick)
    };

    assert!(tick(30).await.unwrap().is_none(), "grace must hold claims");
    let (_, first) = tick(120).await.unwrap().expect("grace over");
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].status, "succeeded");
    assert!(tick(150).await.unwrap().expect("grace over").1.is_empty());
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs WHERE routine_id = $1")
        .bind(&routine.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 1);

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn logged_unicode_object_completion_and_next_due_run_persist_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let temp = tempfile::tempdir().unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let store = store(&pool);
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);

    for name in ["unicode-result", "next-result"] {
        let script_path = temp.path().join(format!("{name}.js"));
        std::fs::write(
            &script_path,
            r#"agentdesk.routines.register({
              name: "Object result",
              tick(ctx) { return { action: "complete", result: {
                summary: {text: "한".repeat(30)}, status: {text: "🙂".repeat(30)}
              }}; }
            });"#,
        )
        .unwrap();
        let mut routine = new_routine(name, None, None);
        routine.script_ref = Some(loader.load_script(temp.path(), &script_path).unwrap());
        let routine = store.attach_routine(routine).await.unwrap();
        let (_, outcomes) = run_due_tick(&store, &loader, None, Some(&logger), 1, false)
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].routine_id, routine.id);
        assert_eq!(outcomes[0].status, "succeeded");
        let (status, _, result) = run_row(&pool, &outcomes[0].run_id).await;
        assert_eq!(status, "succeeded");
        let result = result.unwrap();
        assert_eq!(result["summary"]["text"], "한".repeat(30));
        assert_eq!(result["status"]["text"], "🙂".repeat(30));
        let finished: bool =
            sqlx::query_scalar("SELECT finished_at IS NOT NULL FROM routine_runs WHERE id = $1")
                .bind(&outcomes[0].run_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(finished);
    }
    pool.close().await;
    db.drop().await;
}

struct BotHttp(Vec<(&'static str, Arc<poise::serenity_prelude::Http>)>);

impl RoutineBotHttpPort for BotHttp {
    fn input_target<'a>(
        &'a self,
        _: &'a str,
        _: u64,
        _: bool,
    ) -> BoxFuture<'a, anyhow::Result<RoutineInputTarget>> {
        Box::pin(async {
            Ok(RoutineInputTarget {
                mention: None,
                thread_http: None,
            })
        })
    }

    fn resolve<'a>(&'a self, bot: &'a str) -> BoxFuture<'a, RoutineBotHttpResult> {
        let found = self.0.iter().find(|(name, _)| *name == bot);
        let found = found.map(|(_, http)| http.clone());
        Box::pin(async move { found.ok_or(("404 Not Found", format!("no bot {bot}"))) })
    }
}

async fn failed_agy_cc_run(pool: &PgPool, store: &RoutineStore) -> RoutineRunOutcome {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id, discord_channel_cc)
         VALUES ('agy-agent', 'agy agent', 'antigravity', '6552001', '6552002')",
    )
    .execute(pool)
    .await
    .unwrap();
    let thread = Some("1696981466667000000");
    let routine = new_routine("agy-cc-routine", Some("agy-agent"), thread);
    store.attach_routine(routine).await.unwrap();
    let claimed = store
        .claim_due_runs(1)
        .await
        .unwrap()
        .pop()
        .expect("due run");
    let failed = store.fail_run(&claimed.run_id, "provider down", None, None);
    failed.await.unwrap();
    RoutineRunOutcome {
        run_id: claimed.run_id,
        routine_id: claimed.routine_id,
        script_ref: claimed.script_ref,
        action: "agent".to_string(),
        status: "failed".to_string(),
        result_json: None,
        error: Some("provider down".to_string()),
    }
}

async fn queued_attention(pool: &PgPool) -> Option<(String, String)> {
    sqlx::query_as(
        "SELECT target, bot FROM message_outbox WHERE reason_code = 'routine_run_attention'",
    )
    .fetch_optional(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn thread_attention_goes_out_as_the_parent_channel_bot_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let outcome = failed_agy_cc_run(&pool, &store).await;
    let refusing = MockDiscord::start_with(Arc::new(|_, _| {
        Some((403, json!({"code": 50001, "message": "Missing Access"})))
    }))
    .await;
    let reading = MockDiscord::start_with(Arc::new(|method, path| {
        (*method == Method::GET && path == "/api/v10/channels/1696981466667000000").then(|| {
            (
                200,
                json!({"id": "1696981466667000000", "type": 11, "guild_id": "1",
                "parent_id": "6552002", "name": "routine", "thread_metadata": {"archived": false,
                "auto_archive_duration": 1440, "archive_timestamp": "2026-12-08T00:00:00Z",
                "locked": false}}),
            )
        })
    }))
    .await;
    let bots = BotHttp(vec![
        ("antigravity", refusing.http.clone()),
        ("claude", reading.http.clone()),
    ]);
    let logger = RoutineDiscordLogger::new(Arc::new(pool.clone()), None);
    let status = logger.log_run_outcome(&store, &outcome).await;
    assert_eq!(status.status, "ok", "{:?}", status.warning);
    let queued = queued_attention(&pool).await.map(|(target, _)| target);
    assert_eq!(queued.as_deref(), Some("channel:1696981466667000000"));
    let owner = routine_thread_delivery_bot(&pool, &bots, 1696981466667000000).await;
    assert_eq!(
        owner.expect("routine thread").expect("readable parent"),
        "claude"
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn thread_attention_is_queued_while_discord_is_unavailable_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let outcome = failed_agy_cc_run(&pool, &store).await;
    let down = MockDiscord::start_with(Arc::new(|_, _| {
        Some((503, json!({"message": "Service Unavailable"})))
    }))
    .await;
    let bots = BotHttp(vec![
        ("antigravity", down.http.clone()),
        ("claude", down.http.clone()),
    ]);
    let bots = Arc::new(bots);
    let logger = RoutineDiscordLogger::new(Arc::new(pool.clone()), Some(bots.clone()));
    let status = logger.log_run_outcome(&store, &outcome).await;
    let queued = queued_attention(&pool).await;
    assert!(queued.is_some(), "{status:?}");
    let owner = routine_thread_delivery_bot(&pool, bots.as_ref(), 1696981466667000000).await;
    let unread = owner
        .expect("routine thread")
        .expect_err("parent unreadable");
    assert!(unread.transient, "{}", unread.message);

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn consecutive_failure_alert_fires_once_per_streak_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let routine = store
        .attach_routine(new_routine(
            "token-daily-report",
            None,
            Some("1479671300670000001"),
        ))
        .await
        .unwrap();
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    let past = Utc::now() - Duration::minutes(5);
    let alerts = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'routine_consecutive_failures'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let run = |fail: bool| {
        let (store, logger) = (&store, &logger);
        async move {
            let claimed = store
                .claim_due_runs(1)
                .await
                .unwrap()
                .pop()
                .expect("due run");
            let status = if fail {
                store
                    .fail_run(&claimed.run_id, "provider down", None, Some(past))
                    .await
                    .unwrap();
                "failed"
            } else {
                store
                    .finish_run(&claimed.run_id, None, None, None, Some(past))
                    .await
                    .unwrap();
                "succeeded"
            };
            let outcome = RoutineRunOutcome {
                run_id: claimed.run_id,
                routine_id: claimed.routine_id,
                script_ref: claimed.script_ref,
                action: "agent".to_string(),
                status: status.to_string(),
                result_json: None,
                error: fail.then(|| "provider down".to_string()),
            };
            logger.alert_consecutive_failures(store, &outcome, 3).await;
        }
    };

    for expected in [0, 0, 1, 1] {
        run(true).await;
        assert_eq!(alerts().await, expected);
    }
    run(false).await;
    for expected in [1, 1, 2] {
        run(true).await;
        assert_eq!(alerts().await, expected);
    }
    let content: String = sqlx::query_scalar(
        "SELECT content FROM message_outbox WHERE reason_code = 'routine_consecutive_failures' LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        content.contains(&routine.name)
            && content.contains("대시보드의 ‘루틴’ 화면")
            && !content.contains("provider down"),
        "{content}"
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn checkpoint_rejected_completion_counts_toward_the_failure_alert_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let temp = tempfile::tempdir().unwrap();
    let script_path = temp.path().join("oversized-checkpoint.js");
    std::fs::write(
        &script_path,
        r#"agentdesk.routines.register({
          name: "Oversized checkpoint",
          tick(ctx) { return { action: "complete", checkpoint: { blob: "x".repeat(512) } }; }
        });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let mut routine = new_routine("oversized-checkpoint", None, Some("1479671300670000002"));
    routine.script_ref = Some(loader.load_script(temp.path(), &script_path).unwrap());
    // A 64-byte checkpoint limit makes the store close the requested `complete` as `failed`.
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        64,
    );
    let routine = store.attach_routine(routine).await.unwrap();
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    let past = Utc::now() - Duration::minutes(5);
    let make_due = || async {
        sqlx::query("UPDATE routines SET next_due_at = $2 WHERE id = $1")
            .bind(&routine.id)
            .bind(past)
            .execute(&pool)
            .await
            .unwrap();
    };
    let alerts = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'routine_consecutive_failures'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let fail_once = || async {
        make_due().await;
        let claimed = store
            .claim_due_runs(1)
            .await
            .unwrap()
            .pop()
            .expect("due run");
        store
            .fail_run(&claimed.run_id, "provider down", None, None)
            .await
            .unwrap();
        let outcome = RoutineRunOutcome {
            run_id: claimed.run_id,
            routine_id: claimed.routine_id,
            script_ref: claimed.script_ref,
            action: "agent".to_string(),
            status: "failed".to_string(),
            result_json: None,
            error: Some("provider down".to_string()),
        };
        logger.alert_consecutive_failures(&store, &outcome, 3).await;
    };

    fail_once().await;
    fail_once().await;
    make_due().await;

    let (_, outcomes) = run_due_tick(&store, &loader, None, None, 10, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    let (status, _, _) = run_row(&pool, &outcomes[0].run_id).await;
    assert_eq!(
        status, "failed",
        "the store rejects the oversized checkpoint"
    );
    logger
        .alert_consecutive_failures(&store, &outcomes[0], 3)
        .await;
    assert_eq!(alerts().await, 1);
    fail_once().await;
    assert_eq!(alerts().await, 1);

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn latest_runs_return_each_routines_newest_run_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let ran = store
        .attach_routine(new_routine("ran-twice", None, None))
        .await
        .unwrap();
    let idle = store
        .attach_routine(new_routine("never-ran", None, None))
        .await
        .unwrap();
    for (run_id, minutes_ago) in [("run-old", 10), ("run-new", 1)] {
        sqlx::query(
            "INSERT INTO routine_runs (id, routine_id, status, started_at)
             VALUES ($1, $2, 'succeeded', NOW() - ($3::bigint * INTERVAL '1 minute'))",
        )
        .bind(run_id)
        .bind(&ran.id)
        .bind(minutes_ago)
        .execute(&pool)
        .await
        .unwrap();
    }

    let latest = store
        .latest_runs(&[ran.id.clone(), idle.id.clone()])
        .await
        .unwrap();
    assert_eq!(latest, store.list_runs(&ran.id, 1).await.unwrap());
    assert_eq!(latest[0].id, "run-new");

    pool.close().await;
    db.drop().await;
}

async fn asking_routine(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    dir: &std::path::Path,
    name: &str,
    ttl_ms: u64,
) -> String {
    let path = dir.join(format!("{name}.js"));
    let script = r#"agentdesk.routines.register({
        name: "NAME",
        tick(ctx) {
            if (ctx.trigger) return { action: "complete", result: { answer: ctx.trigger } };
            return { action: "pause", checkpoint: ctx.checkpoint, decision: {
                title: "야간 배포를 진행할까요",
                context: "검증은 끝났고 배포 창은 오늘 밤입니다",
                options: [{ label: "진행", key: "go" }, { label: "거절", key: "reject" }],
                expiresAt: new Date(Date.now() + ctx.checkpoint.ttl_ms).toISOString(),
            } };
        }
    });"#;
    std::fs::write(&path, script.replace("NAME", name)).unwrap();
    let mut routine = new_routine(name, Some("asker"), None);
    routine.script_ref = Some(loader.load_script(dir, &path).unwrap());
    routine.checkpoint = Some(json!({"ttl_ms": ttl_ms}));
    store.attach_routine(routine).await.unwrap().id
}

async fn waiting_run(pool: &PgPool, routine_id: &str) -> (String, Option<String>, uuid::Uuid) {
    sqlx::query_as(
        "SELECT status, result_json->>'reason', decision_request_id FROM routine_runs
         WHERE routine_id = $1 ORDER BY started_at LIMIT 1",
    )
    .bind(routine_id)
    .fetch_one(pool)
    .await
    .expect("the run that asked")
}

async fn owner_selects(pool: &PgPool, routine_id: &str, ordinal: i16) {
    use crate::db::decisions::{discussion, requests};
    let (_, _, id) = waiting_run(pool, routine_id).await;
    let thread = id.as_u128() as u64;
    assert!(
        requests::begin_publication(pool, id, 11, 12, 13, &[])
            .await
            .unwrap()
    );
    let posted = requests::PublicationOutcome::Disabled {
        thread_id: thread,
        message_id: thread,
    };
    assert!(
        requests::settle_publication(pool, id, posted)
            .await
            .unwrap()
    );
    let request = requests::load(pool, id).await.unwrap().unwrap();
    assert!(request.record_only);
    assert!(
        discussion::admit(pool, &request, (7001, thread), Some(ordinal), "")
            .await
            .unwrap()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn decision_pause_resumes_once_and_ends_on_reject_or_expiry_pg() {
    use crate::db::decisions::requests;
    use crate::services::routines::execute_claimed_script_run;
    use crate::test_support::wait::{WAIT_CAP, poll_within};

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('asker', 'asker', 'claude', '6553001')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let first = store(&pool);
    let hour = 3_600_000;

    let chosen = asking_routine(&first, &loader, temp.path(), "chosen", hour).await;
    let (_, asked) = run_due_tick(&first, &loader, None, None, 10, false)
        .await
        .unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].status, "paused", "{asked:?}");
    let requests: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(requests, 1);
    let held = first.get_routine(&chosen).await.unwrap().unwrap();
    assert_eq!(
        (held.status.as_str(), held.pause_reason.as_deref()),
        ("paused", Some("decision"))
    );
    assert_eq!(first.settle_decision_waits().await.unwrap(), 0);
    owner_selects(&pool, &chosen, 1).await;
    let restarted = store(&pool);
    assert_eq!(restarted.settle_decision_waits().await.unwrap(), 1);
    assert_eq!(restarted.settle_decision_waits().await.unwrap(), 0);
    let (_, resumed) = run_due_tick(&restarted, &loader, None, None, 10, false)
        .await
        .unwrap();
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0].status, "succeeded");
    let answer = &resumed[0].result_json.as_ref().unwrap()["answer"];
    let (_, reason, request_id) = waiting_run(&pool, &chosen).await;
    assert_eq!(reason.as_deref(), Some("decision_selected"));
    assert_eq!(
        *answer,
        json!({"source": "decision", "outcome": "selected", "option_key": "go",
               "label": "진행", "request_id": request_id})
    );
    let (_, again) = run_due_tick(&restarted, &loader, None, None, 10, false)
        .await
        .unwrap();
    assert!(again.is_empty(), "{again:?}");
    assert_eq!(restarted.list_runs(&chosen, 5).await.unwrap().len(), 2);

    let refused = asking_routine(&restarted, &loader, temp.path(), "refused", hour).await;
    let (_, asked) = run_due_tick(&restarted, &loader, None, None, 10, false)
        .await
        .unwrap();
    assert_eq!(asked[0].status, "paused", "{asked:?}");
    owner_selects(&pool, &refused, 2).await;
    assert_eq!(restarted.settle_decision_waits().await.unwrap(), 1);
    let (status, reason, _) = waiting_run(&pool, &refused).await;
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("skipped", Some("decision_rejected"))
    );
    restarted.seed_due_schedules().await.unwrap();
    let back = restarted.get_routine(&refused).await.unwrap().unwrap();
    assert_eq!((back.status.as_str(), back.pause_reason), ("enabled", None));
    assert!(back.next_due_at.is_some_and(|due| due > Utc::now()));
    let manual = restarted.claim_run_now(&refused).await.unwrap().unwrap();
    let told = execute_claimed_script_run(&restarted, &loader, None, manual, false, None)
        .await
        .unwrap()
        .expect("the run after the rejection");
    assert_eq!(
        told.result_json.unwrap()["answer"]["outcome"],
        "rejected",
        "the next run learns the rejection"
    );

    let lapsed = asking_routine(&restarted, &loader, temp.path(), "lapsed", 3_000).await;
    let late = asking_routine(&restarted, &loader, temp.path(), "late", 3_000).await;
    let (_, asked) = run_due_tick(&restarted, &loader, None, None, 10, false)
        .await
        .unwrap();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|run| run.status == "paused"), "{asked:?}");
    owner_selects(&pool, &late, 1).await;
    poll_within(
        async || {
            let past: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM decision_requests WHERE expires_at <= NOW()",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            (past == 2)
                .then_some(())
                .ok_or_else(|| format!("{past} of 2 deadlines passed"))
        },
        WAIT_CAP,
        "both short deadlines pass",
    )
    .await
    .unwrap();
    assert_eq!(restarted.settle_decision_waits().await.unwrap(), 2);
    let (status, reason, expired) = waiting_run(&pool, &lapsed).await;
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("skipped", Some("decision_expired"))
    );
    let expired = requests::load(&pool, expired).await.unwrap().unwrap();
    assert_eq!(expired.conclusion.as_deref(), Some("decision_expired"));
    let back = restarted.get_routine(&lapsed).await.unwrap().unwrap();
    assert_eq!((back.status.as_str(), back.pause_reason), ("enabled", None));
    let (status, reason, kept) = waiting_run(&pool, &late).await;
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("succeeded", Some("decision_selected"))
    );
    let kept = requests::load(&pool, kept).await.unwrap().unwrap();
    assert_eq!((kept.selected_option, kept.closed_at), (Some(1), None));

    let tight = RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        8,
    );
    let oversized = asking_routine(&restarted, &loader, temp.path(), "oversized", hour).await;
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests")
        .fetch_one(&pool)
        .await
        .unwrap();
    let manual = tight.claim_run_now(&oversized).await.unwrap().unwrap();
    execute_claimed_script_run(&tight, &loader, None, manual, false, None)
        .await
        .unwrap();
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after, before, "a rejected checkpoint stores no request");
    let stopped = tight.get_routine(&oversized).await.unwrap().unwrap();
    assert_eq!(stopped.pause_reason.as_deref(), Some("manual"));
    assert_eq!(
        tight.list_runs(&oversized, 1).await.unwrap()[0].status,
        "failed"
    );

    pool.close().await;
    db.drop().await;
}

#[path = "reliability_pg_tests/run_diagnostics_tests.rs"]
mod run_diagnostics_tests;
