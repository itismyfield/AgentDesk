use std::sync::Arc;

use chrono::{Duration, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::decision_options::Recipient;
use crate::services::chat::status::routine_ports::build_routine_discord_logger;
use crate::services::chat::test_fixtures::discord_http::MockDiscord;
use crate::services::routines::RoutineDiscordLogger;
use crate::services::routines::discord_log::routine_thread_delivery_bot;
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartOutcome, RoutineTurnStartRequest,
};
use crate::services::routines::store::{NewRoutine, RoutineStore};
use crate::services::routines::test_support::run_due_tick;
use crate::services::routines::{
    RoutineScriptLoader, after_startup_grace, runtime::RoutineRunOutcome,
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
        description: None,
        is_test: false,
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
    fn decision_recipient<'a>(
        &'a self,
        _: &'a str,
        _: u64,
        recipient: &'a Recipient,
    ) -> BoxFuture<'a, anyhow::Result<Recipient>> {
        Box::pin(async move {
            recipient
                .resolve(Some(100), &[101])
                .map_err(anyhow::Error::msg)
        })
    }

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
        _: RoutineNotice,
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

    fn resolve<'a>(&'a self, bot: &'a str, _channel: u64) -> BoxFuture<'a, RoutineBotHttpResult> {
        let found = self.0.iter().find(|(name, _)| *name == bot);
        let found = found.map(|(_, http)| http.clone());
        Box::pin(async move {
            found
                .map(crate::services::chat::routine_delivery::routine_http_target)
                .ok_or(("404 Not Found", format!("no bot {bot}")))
        })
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
    let mut routine = new_routine("agy-cc-routine", Some("agy-agent"), thread);
    routine.schedule = None;
    store.attach_routine(routine).await.unwrap();
    let claimed = store
        .claim_due_runs(1)
        .await
        .unwrap()
        .pop()
        .expect("due run");
    let error = "웹 페이지를 열 수 없어요. (HTTP 503)";
    let failed = store.fail_run(&claimed.run_id, error, None, None);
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

async fn routine_notices(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT content FROM message_outbox WHERE source = 'routine-runtime' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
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
    let notices = routine_notices(&pool).await;
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("실패 이유: 웹 페이지를 열 수 없어요."));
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
        let mut new = new_routine("channel-alert", Some("alert-agent"), Some(saved_thread));
        new.name = format!("날씨\n{}", "가".repeat(90));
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

        let check = async |expected: &[&str]| {
            let rows: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT target, source, reason_code FROM message_outbox
                 WHERE session_key LIKE $1 ORDER BY id",
            )
            .bind(format!("routine:{}:%", routine.id))
            .fetch_all(&pool)
            .await
            .unwrap();
            for (target, source, reason) in &rows {
                assert_eq!(target, &format!("channel:{channel}"));
                assert!(
                    crate::services::message_outbox::is_non_turn_operational_alert(
                        source,
                        Some(reason)
                    )
                );
            }
            let reasons: Vec<&str> = rows.iter().map(|row| row.2.as_str()).collect();
            assert_eq!(reasons, expected);
            assert!(
                mock.every_write().is_empty(),
                "alert must only enqueue to the outbox"
            );
        };
        let outcome = |run_id: &str, status: &str| RoutineRunOutcome {
            run_id: run_id.to_owned(),
            routine_id: routine.id.clone(),
            script_ref: "channel-alert.js".into(),
            action: "agent".into(),
            status: status.into(),
            result_json: None,
            error: None,
        };
        let claim = async || store.claim_run_now(&routine.id).await.unwrap().unwrap();
        let fail = async |result: Option<Value>, pause: bool| {
            let run_id = claim().await.run_id;
            let error = if pause {
                "fixture failure"
            } else {
                "웹 페이지를 열 수 없어요. (HTTP 503)"
            };
            let failed = store.fail_run(&run_id, error, result, None);
            assert!(failed.await.unwrap());
            let failed = outcome(&run_id, "failed");
            if pause {
                assert!(
                    store
                        .pause_routine(&routine.id, Default::default())
                        .await
                        .unwrap()
                );
            }
            let logged = logger.log_run_outcome(&store, &failed).await;
            assert_ne!(logged.status, "failed", "{:?}", logged.warning);
        };
        let threshold = "routine_consecutive_failures";
        let first = "routine_run_attention";
        let sent = [first, threshold, first, threshold];
        for cards in [1, 1, 2, 2] {
            fail(None, false).await;
            check(&sent[..cards]).await;
        }
        let succeeded = claim().await.run_id;
        let finished = store.finish_run(&succeeded, None, None, None, None);
        assert!(finished.await.unwrap());
        for _ in 0..3 {
            fail(Some(json!({"delivery": "turn_start"})), false).await;
            check(&sent[..2]).await;
        }
        for cards in [3, 3, 4] {
            fail(None, cards == 4).await;
            check(&sent[..cards]).await;
        }

        let messages: Vec<String> = sqlx::query_scalar("SELECT content FROM message_outbox WHERE session_key LIKE $1 AND reason_code = $2 ORDER BY id")
            .bind(format!("routine:{}:%", routine.id)).bind(threshold).fetch_all(&pool).await.unwrap();
        let retry = "예약은 켜져 있고 다음 시각에 다시 해요";
        let reason = "웹 페이지를 열 수 없어요. (HTTP 503)";
        assert!(messages[0].contains(reason) && messages[0].contains(retry));
        assert!(!messages[0].contains("실행 기록"));
        assert!(messages[1].contains("예약 작업이 멈췄어요."));
        assert!(!messages[1].contains(retry) && !messages[1].contains("fixture failure"));
        assert!(
            store
                .resume_routine(&routine.id, None, Default::default())
                .await
                .unwrap()
        );

        let running = claim().await.run_id;
        assert!(
            store
                .pause_routine(&routine.id, Default::default())
                .await
                .unwrap()
        );
        for (event, status) in [
            (RoutineLifecycleEvent::Attached, "skipped"),
            (RoutineLifecycleEvent::Resumed, "skipped"),
            (RoutineLifecycleEvent::Detached, "skipped"),
            (RoutineLifecycleEvent::Paused, "ok"),
        ] {
            let logged = logger.log_routine_event_by_id(&store, &routine.id, event);
            assert_eq!(logged.await.status, status);
        }
        let mut expected = [&sent[..], &["routine_paused"]].concat();
        check(&expected).await;
        let failed = store.fail_run(&running, "fixture failure", None, None);
        assert!(failed.await.unwrap());
        logger
            .log_run_outcome(&store, &outcome(&running, "failed"))
            .await;
        check(&expected).await;

        expected.push("routine_paused_stale");
        for thread in [Some(saved_thread), None] {
            sqlx::query("UPDATE routines SET discord_thread_id = $2 WHERE id = $1")
                .bind(&routine.id)
                .bind(thread)
                .execute(&pool)
                .await
                .unwrap();
            let stored = store.get_routine(&routine.id).await.unwrap().unwrap();
            let logged = logger.log_stale_paused(&store, &stored, 86_400, 3_600);
            assert_eq!(logged.await.status, "ok");
            check(&expected).await;
        }

        assert!(
            store
                .resume_routine(&routine.id, None, Default::default())
                .await
                .unwrap()
        );
        let paused = claim().await.run_id;
        let closed = store.pause_after_run(&paused, None, None, None);
        assert!(closed.await.unwrap());
        let logged = logger
            .log_run_outcome(&store, &outcome(&paused, "paused"))
            .await;
        assert_eq!(logged.status, "ok");
        expected.push("routine_run_attention");
        check(&expected).await;

        assert!(
            store
                .resume_routine(&routine.id, None, Default::default())
                .await
                .unwrap()
        );
        let loader = RoutineScriptLoader::new().unwrap();
        let failed = crate::services::routines::execute_claimed_script_run(
            &store,
            &loader,
            None,
            claim().await,
            true,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(failed.status, "failed");
        let logged = logger.log_run_outcome(&store, &failed).await;
        assert_eq!(logged.status, "ok");
        expected.push("routine_run_attention");
        check(&expected).await;
        let notices = routine_notices(&pool).await;
        let stopped = notices.last().unwrap();
        let heading = format!("### 날씨 / {}...\n실행에 실패했어요.\n", "가".repeat(75));
        assert!(stopped.starts_with(&heading), "{stopped}");
        assert!(stopped.ends_with("멈췄어요."));
        assert!(stopped.contains("실패 이유: 예약 조건을"));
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
        logger.log_run_outcome(&store, &outcome).await;
    };

    fail_once().await;
    fail_once().await;
    let notices = routine_notices(&pool).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("\n실행에 실패했어요.\n실패 이유: 알 수 없어요."));
    make_due().await;

    let (_, outcomes) = run_due_tick(&store, &loader, None, Some(&logger), 10, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    let (status, _, _) = run_row(&pool, &outcomes[0].run_id).await;
    assert_eq!(
        status, "failed",
        "the store rejects the oversized checkpoint"
    );
    fail_once().await;
    let notices = routine_notices(&pool).await;
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        notices[1].contains("\n3번 연속 실패했어요.\n") && notices[1].contains("마지막 실패 이유:")
    );

    make_due().await;
    let run = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    let finished = store.finish_run(&run.run_id, None, None, None, None);
    assert!(finished.await.unwrap());
    fail_once().await;
    assert_eq!(routine_notices(&pool).await.len(), 3);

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
    let default_scope: (String, Option<String>) =
        sqlx::query_as("SELECT scope, recipient_user_id FROM decision_requests")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(default_scope, ("forum".into(), None));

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

#[tokio::test(flavor = "current_thread")]
async fn decision_pause_private_recipient_never_claims_a_forum_pg() {
    use crate::db::decisions::requests;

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
    let loader = RoutineScriptLoader::new().unwrap();
    let store = store(&pool);
    let bot = BotHttp(Vec::new());
    for (i, (recipient, available, accepted)) in [
        (json!({"dm_only": "owner"}), true, true),
        (json!({"dm_only": "101"}), true, true),
        (json!({"dm_only": "102"}), true, false),
        (json!({"dm_only": ""}), true, false),
        (json!({"dm_only": "owner", "extra": true}), true, false),
        (json!({"dm_only": "owner"}), false, false),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("private-{i}");
        let path = temp.path().join(format!("{name}.js"));
        let script =
            DECISION_SCRIPT.replace("expiresAt:", &format!("recipient: {recipient}, expiresAt:"));
        std::fs::write(&path, script).unwrap();
        let script_ref = loader.load_script(temp.path(), &path).unwrap();
        let mut routine = new_routine(&name, Some("decision-agent"), None);
        routine.script_ref = Some(script_ref);
        routine.schedule = None;
        store.attach_routine(routine).await.unwrap();
        let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests")
            .fetch_one(&pool)
            .await
            .unwrap();
        let port = available.then_some(&bot as &dyn RoutineBotHttpPort);
        let (_, outcomes) = run_due_tick(&store, &loader, port, None, 1, false)
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        assert_eq!(
            outcomes[0].status,
            if accepted { "paused" } else { "failed" }
        );
        let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after, before + i64::from(accepted));
        if !accepted {
            continue;
        }
        let (id, scope, user, record_only): (uuid::Uuid, String, String, bool) = sqlx::query_as(
            "SELECT request_id, scope, recipient_user_id, record_only
             FROM decision_requests JOIN routine_runs ON decision_request_id=request_id WHERE id=$1",
        ).bind(&outcomes[0].run_id).fetch_one(&pool).await.unwrap();
        assert_eq!(
            (scope.as_str(), user.as_str(), record_only),
            ("dm", if i == 0 { "100" } else { "101" }, true)
        );
        assert!(
            !requests::claim(&pool, id, Some(11), None, (55, 66), &[])
                .await
                .unwrap()
        );
        assert!(
            requests::claim(&pool, id, None, Some(22), (55, 66), &[])
                .await
                .unwrap()
        );
        assert!(
            !requests::claim(&pool, id, None, Some(22), (55, 66), &[])
                .await
                .unwrap()
        );
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM decision_publications WHERE place='forum'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    pool.close().await;
    db.drop().await;
}

#[path = "reliability_pg_tests/run_diagnostics_tests.rs"]
mod run_diagnostics_tests;

#[tokio::test]
async fn builtin_watch_registration_accepts_check_input() {
    use crate::services::routines::builtin_check::{WATCH_PAGE_FOR_TEST, prepare};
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
        let body = serde_json::from_value::<crate::services::routines::AttachRoutineBody>(json!({
            "agent_id":"boot-agent", "script_ref":script, "execution_mode":"channel",
            "schedule":"@every 5m", "wake_on_check":true, "one_shot":true, "check_input":input
        }))
        .unwrap();
        assert_eq!(body.check_input.as_ref(), Some(&input));
        if script == "builtin/watch-web" {
            assert!(
                WATCH_PAGE_FOR_TEST
                    .scope("initial", prepare(script, body.check_input, true, false))
                    .await
                    .unwrap()
                    .unwrap()["initial_progress"]["baseline"]
                    .is_string()
            );
        } else if script == "builtin/watch-build" {
            assert!(
                prepare(script, body.check_input, true, false)
                    .await
                    .is_err()
            );
        } else {
            assert!(
                prepare(script, body.check_input, false, false)
                    .await
                    .is_err()
            );
        }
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
        WATCH_PAGE_FOR_TEST
            .scope(
                "",
                prepare(
                    "builtin/watch-web",
                    Some(web("https://example.com")),
                    true,
                    false
                )
            )
            .await
            .unwrap()
            .unwrap()["initial_progress"]["matched"]
            == true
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
