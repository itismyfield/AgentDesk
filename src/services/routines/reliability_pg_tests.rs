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
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineTurnStartOutcome,
    RoutineTurnStartRequest,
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
        post_prompt: None,
        source_message_url: None,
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
async fn paused_routine_queries_preserve_post_prompt_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let mut definition = new_routine("quiet-failure", None, None);
    definition.post_prompt = Some(false);
    let routine = store.attach_routine(definition).await.unwrap();
    let no_scripts = RoutineScriptLoader::new().unwrap();
    let (_, failed) = run_due_tick(&store, &no_scripts, None, None, 1, true)
        .await
        .unwrap();
    assert_eq!(failed[0].status, "failed", "{failed:?}");

    let cutoff = Utc::now() + Duration::minutes(1);
    for rows in [
        store.list_stale_paused_routines(cutoff).await.unwrap(),
        store.list_failure_paused_routines(cutoff).await.unwrap(),
    ] {
        let [row] = rows.as_slice() else {
            panic!("expected one paused routine, found {}", rows.len());
        };
        assert_eq!(row.id, routine.id);
        assert!(!row.post_prompt);
    }

    pool.close().await;
    db.drop().await;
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
        panic!("failure attention must not resolve a routine input target")
    }

    fn post_notice<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        _: u64,
        _: String,
    ) -> BoxFuture<'a, anyhow::Result<u64>> {
        panic!("failure attention must not post a routine input notice")
    }

    fn start_agent_turn<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        _: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, anyhow::Result<RoutineTurnStartOutcome>> {
        panic!("failure attention must not start an agent turn")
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
async fn channel_attention_is_pre_delivery_only_and_uses_the_selected_channel_pg() {
    use crate::services::routines::RoutineLifecycleEvent;
    use crate::services::routines::execution_mode::{
        ExecutionDefinition, ProviderChoice, RoutineExecutionMode, RunnerSpec,
    };

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc, provider_channels)
         VALUES ('alert-agent', 'alert agent', 'claude', '6553001', $1)",
    )
    .bind(json!({"antigravity": "6553002", "codex": "6553003"}))
    .execute(&pool)
    .await
    .unwrap();
    let mock = MockDiscord::start().await;
    let bots = BotHttp(vec![
        ("claude", mock.http.clone()),
        ("codex", mock.http.clone()),
        ("antigravity", mock.http.clone()),
    ]);
    let logger = RoutineDiscordLogger::new(Arc::new(pool.clone()), Some(Arc::new(bots)));

    for (selected, channel) in [
        (None, "6553001"),
        (Some("antigravity"), "6553002"),
        (Some("codex"), "6553003"),
    ] {
        let saved_thread = "1696981466667000001";
        let new = new_routine("channel-alert", Some("alert-agent"), Some(saved_thread));
        let definition = ExecutionDefinition {
            mode: RoutineExecutionMode::Channel,
            runner: RunnerSpec::quickjs(new.script_ref.as_deref().unwrap()),
        };
        let choice = ProviderChoice {
            provider: selected.map(str::to_owned),
            model: None,
        };
        let routine = store
            .attach_routine_with_choice(
                new,
                Some(&definition),
                3,
                &choice,
                None,
                Default::default(),
            )
            .await
            .unwrap();

        let check = |expected: Vec<&'static str>| {
            let (pool, routine, mock) = (&pool, &routine, &mock);
            async move {
                let mut rows: Vec<(String, String, String)> = sqlx::query_as(
                    "SELECT target, source, reason_code FROM message_outbox WHERE session_key LIKE $1",
                )
                .bind(format!("routine:{}:%", routine.id))
                .fetch_all(pool)
                .await
                .unwrap();
                assert_eq!(rows.len(), expected.len(), "{rows:?}");
                for (target, source, reason) in &rows {
                    assert_eq!(target, &format!("channel:{channel}"));
                    assert!(
                        crate::services::message_outbox::is_non_turn_operational_alert(
                            source,
                            Some(reason)
                        )
                    );
                }
                rows.sort_by(|a, b| a.2.cmp(&b.2));
                let mut expected = expected;
                expected.sort_unstable();
                assert_eq!(
                    rows.iter().map(|r| r.2.as_str()).collect::<Vec<_>>(),
                    expected
                );
                assert!(
                    mock.every_write().is_empty(),
                    "alert must only enqueue to the outbox"
                );
            }
        };
        let run = |result: Option<Value>, failed: bool| {
            let (store, logger, routine) = (&store, &logger, &routine);
            async move {
                let claimed = store.claim_run_now(&routine.id).await.unwrap().unwrap();
                if failed {
                    assert!(
                        store
                            .fail_run(&claimed.run_id, "fixture failure", result.clone(), None)
                            .await
                            .unwrap()
                    );
                } else {
                    assert!(
                        store
                            .finish_run(&claimed.run_id, None, None, None, None)
                            .await
                            .unwrap()
                    );
                }
                let outcome = RoutineRunOutcome {
                    run_id: claimed.run_id,
                    routine_id: claimed.routine_id,
                    script_ref: claimed.script_ref,
                    action: "agent".into(),
                    status: if failed { "failed" } else { "succeeded" }.into(),
                    result_json: None,
                    error: failed.then(|| "fixture failure".into()),
                };
                assert_eq!(
                    logger.log_run_outcome(store, &outcome).await.status,
                    "skipped"
                );
                let alert = logger.alert_consecutive_failures(store, &outcome, 3).await;
                assert_ne!(alert.status, "failed", "{:?}", alert.warning);
            }
        };
        let threshold = "routine_consecutive_failures";
        for expected in [vec![], vec![], vec![threshold], vec![threshold]] {
            run(None, true).await;
            check(expected).await;
        }
        run(None, false).await;
        for _ in 0..3 {
            run(Some(json!({"delivery": "turn_start"})), true).await;
            check(vec![threshold]).await;
        }
        for expected in [vec![threshold], vec![threshold], vec![threshold, threshold]] {
            run(None, true).await;
            check(expected).await;
        }

        for event in [
            RoutineLifecycleEvent::Attached,
            RoutineLifecycleEvent::Resumed,
            RoutineLifecycleEvent::Detached,
        ] {
            assert_eq!(
                logger
                    .log_routine_event_by_id(&store, &routine.id, event)
                    .await
                    .status,
                "skipped"
            );
        }
        assert!(store.pause_routine(&routine.id).await.unwrap());
        assert_eq!(
            logger
                .log_routine_event_by_id(&store, &routine.id, RoutineLifecycleEvent::Paused)
                .await
                .status,
            "ok"
        );
        check(vec![threshold, threshold, "routine_paused"]).await;
        let stored = store.get_routine(&routine.id).await.unwrap().unwrap();
        assert_eq!(stored.discord_thread_id.as_deref(), Some(saved_thread));
        assert_eq!(
            logger
                .log_stale_paused(&store, &stored, 86_400, 3_600)
                .await
                .status,
            "ok"
        );
        check(vec![
            threshold,
            threshold,
            "routine_paused",
            "routine_paused_stale",
        ])
        .await;
        assert!(store.resume_routine(&routine.id, None).await.unwrap());
        let claim = store.claim_run_now(&routine.id).await.unwrap().unwrap();
        assert!(
            store
                .pause_after_run(&claim.run_id, None, None, None)
                .await
                .unwrap()
        );
        let outcome = RoutineRunOutcome {
            run_id: claim.run_id,
            routine_id: routine.id.clone(),
            script_ref: claim.script_ref,
            action: "pause".into(),
            status: "paused".into(),
            result_json: None,
            error: None,
        };
        assert_eq!(logger.log_run_outcome(&store, &outcome).await.status, "ok");
        check(vec![
            threshold,
            threshold,
            "routine_paused",
            "routine_paused_stale",
            "routine_run_attention",
        ])
        .await;

        sqlx::query("UPDATE routines SET discord_thread_id = NULL WHERE id = $1")
            .bind(&routine.id)
            .execute(&pool)
            .await
            .unwrap();
        let stored = store.get_routine(&routine.id).await.unwrap().unwrap();
        assert_eq!(
            logger
                .log_stale_paused(&store, &stored, 86_400, 3_600)
                .await
                .status,
            "ok"
        );
        check(vec![
            threshold,
            threshold,
            "routine_paused",
            "routine_paused_stale",
            "routine_run_attention",
        ])
        .await;

        assert!(store.resume_routine(&routine.id, None).await.unwrap());
        let claim = store.claim_run_now(&routine.id).await.unwrap().unwrap();
        let loader = RoutineScriptLoader::new().unwrap();
        let failed = crate::services::routines::execute_claimed_script_run(
            &store, &loader, None, claim, true, None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(failed.status, "failed");
        assert_eq!(
            store
                .get_routine(&routine.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "paused"
        );
        assert_eq!(logger.log_run_outcome(&store, &failed).await.status, "ok");
        check(vec![
            threshold,
            threshold,
            "routine_paused",
            "routine_paused_stale",
            "routine_run_attention",
            "routine_run_attention",
        ])
        .await;
    }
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

const DECISION_SCRIPT: &str = r#"agentdesk.routines.register({
  name: "Decision wait",
  tick(ctx) {
    if (ctx.trigger?.source === "decision") {
      return { action: "complete", result: { trigger: ctx.trigger } };
    }
    return { action: "pause", decision: {
      title: "Ship it?",
      context: "The build is ready.",
      options: [{ label: "Ship", key: "ship" }, { label: "Stop", key: "reject" }],
      expiresAt: new Date(Date.parse(ctx.now) + 3600000).toISOString(),
    }};
  }
});"#;

#[tokio::test(flavor = "current_thread")]
async fn decision_pause_resumes_once_and_ends_on_reject_or_expiry_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id, discord_channel_cc)
         VALUES ('decision-agent', 'decision agent', 'claude', '6553001', '6553001')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("decision-wait.js");
    std::fs::write(&path, DECISION_SCRIPT).unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script_ref = loader.load_script(temp.path(), &path).unwrap();
    let store = store(&pool);
    let mut routine = new_routine("decision-wait", Some("decision-agent"), None);
    routine.script_ref = Some(script_ref);
    routine.schedule = None;
    store.attach_routine(routine).await.unwrap();

    let (_, asked) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(asked[0].status, "paused", "{asked:?}");
    let requests: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(requests, 1);

    let restarted = || self::store(&pool);
    let select = |run: String, ordinal: i16| {
        let pool = &pool;
        async move {
            sqlx::query(
                "INSERT INTO decision_input_events (event_id, kind, source_key, origin,
                     requester_agent_id, logical_channel_id, actor_user_id, text_sha256,
                     request_id, option_ordinals)
                 SELECT request_id, 'selection', request_id::TEXT, request_id::TEXT,
                        'decision-agent', '6553001', '1', 's', request_id, ARRAY[$2]
                 FROM decision_requests JOIN routine_runs ON decision_request_id = request_id
                 WHERE id = $1",
            )
            .bind(run)
            .bind(ordinal)
            .execute(pool)
            .await
            .unwrap();
        }
    };
    let expire = |run: String| {
        let pool = &pool;
        async move {
            sqlx::query(
                "UPDATE decision_requests SET expires_at = NOW() - INTERVAL '1 second'
                 WHERE request_id = (SELECT decision_request_id FROM routine_runs WHERE id = $1)",
            )
            .bind(run)
            .execute(pool)
            .await
            .unwrap();
        }
    };
    let settle = |run: String| {
        let pool = &pool;
        async move {
            let before: chrono::DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(restarted().settle_decision_waits().await.unwrap(), 1);
            let finished: chrono::DateTime<Utc> =
                sqlx::query_scalar("SELECT finished_at FROM routine_runs WHERE id = $1")
                    .bind(run)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert!(finished >= before, "{finished} < {before}");
        }
    };
    let tick_now = || async {
        sqlx::query("UPDATE routines SET next_due_at = NOW() WHERE status = 'enabled'")
            .execute(&pool)
            .await
            .unwrap();
        let (_, asked) = run_due_tick(&restarted(), &loader, None, None, 1, false)
            .await
            .unwrap();
        asked[0].clone()
    };
    assert_eq!(store.settle_decision_waits().await.unwrap(), 0);
    let routine_id = asked[0].routine_id.clone();

    let first = asked[0].run_id.clone();
    select(first.clone(), 1).await;
    expire(first.clone()).await;
    settle(first.clone()).await;
    assert_eq!(restarted().settle_decision_waits().await.unwrap(), 0);
    assert_eq!(run_row(&pool, &first).await.0, "succeeded");
    let interrupted = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    sqlx::query(
        "UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 second' WHERE id = $1",
    )
    .bind(&interrupted.run_id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(store.recover_stale_running_runs().await.unwrap().len(), 1);
    let (_, resumed) = run_due_tick(&restarted(), &loader, None, None, 5, false)
        .await
        .unwrap();
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    let result = run_row(&pool, &resumed[0].run_id).await.2.unwrap();
    assert_eq!(result["trigger"]["option_key"], "ship");
    assert_eq!(result["trigger"]["outcome"], "selected");
    let (_, again) = run_due_tick(&restarted(), &loader, None, None, 5, false)
        .await
        .unwrap();
    assert!(again.is_empty(), "{again:?}");

    for (reject, outcome) in [(true, "rejected"), (false, "expired")] {
        let waiting = tick_now().await;
        assert_eq!(waiting.status, "paused", "{waiting:?}");
        match reject {
            true => select(waiting.run_id.clone(), 2).await,
            false => expire(waiting.run_id.clone()).await,
        }
        settle(waiting.run_id.clone()).await;
        let (status, _, result) = run_row(&pool, &waiting.run_id).await;
        assert_eq!(status, "skipped");
        assert_eq!(result.unwrap()["reason"], format!("decision_{outcome}"));
        let routine = store.get_routine(&routine_id).await.unwrap().unwrap();
        assert_eq!(routine.status, "enabled");
        assert_eq!((routine.pause_reason, routine.next_due_at), (None, None));
        let told = run_row(&pool, &tick_now().await.run_id).await.2.unwrap();
        assert_eq!(told["trigger"]["outcome"], outcome);
    }
    let closed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests WHERE closed_at IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(closed, 1);

    pool.close().await;
    db.drop().await;
}

#[path = "reliability_pg_tests/run_diagnostics_tests.rs"]
mod run_diagnostics_tests;

#[tokio::test]
async fn builtin_watch_registration_accepts_check_input() {
    use crate::services::routines::builtin_check::prepare;
    for (script, input) in [
        (
            "builtin/watch-web",
            json!({"url":"https://example.com/notice","expect":{"changed":true}}),
        ),
        (
            "builtin/watch-build",
            json!({"repo":"example/project","run_id":123}),
        ),
        (
            "builtin/watch-mail",
            json!({"from_contains":"example","subject_contains":"release"}),
        ),
    ] {
        let body =
            serde_json::from_value::<crate::server::routes::routines::AttachRoutineBody>(json!({
                "agent_id":"boot-agent", "script_ref":script, "execution_mode":"channel",
                "schedule":"@every 5m", "wake_on_check":true, "one_shot":true, "check_input":input
            }))
            .unwrap();
        assert_eq!(body.check_input.as_ref(), Some(&input));
        assert!(
            prepare(script, body.check_input, true, false)
                .await
                .is_err()
        );
    }
    let web = |url: &str| json!({"url":url, "expect":{"status":200}});
    for url in [
        "http://example.com",
        "https://user@example.com",
        "https://[::1]/",
        "https://127.0.0.1",
        "https://169.254.1.1",
        "https://10.0.0.5",
        "https://[::ffff:127.0.0.1]",
    ] {
        assert!(
            prepare("builtin/watch-web", Some(web(url)), true, true)
                .await
                .is_err()
        );
    }
    assert!(
        prepare(
            "builtin/watch-web",
            Some(web("https://example.com")),
            true,
            false
        )
        .await
        .is_ok()
    );
    assert!(
        prepare(
            "builtin/watch-build",
            Some(json!({"repo":"example/project","run_id":123})),
            true,
            true
        )
        .await
        .is_ok()
    );
    for invalid in [
        json!({"url":"https://example.com","expect":{"contains":"a".repeat(2048)}}),
        json!({"url":"https://example.com","expect":{"contains":"x","status":200}}),
    ] {
        assert!(
            prepare("builtin/watch-web", Some(invalid), true, true)
                .await
                .is_err()
        );
    }
}
