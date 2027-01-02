use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::domain::ids::ChannelId;
use chrono::{Duration, Utc};
use futures::future::BoxFuture;
use poise::serenity_prelude::Http;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
use crate::services::routines::discord_port::{
    RoutineAiRequest, RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartOutcome, RoutineTurnStartRequest, RoutineTurnStartStatus,
};
use crate::services::routines::execution_mode::{
    ExecutionDefinition, ProviderChoice, RoutineExecutionMode, RunnerSpec,
    is_definition_constraint_violation,
};
use crate::services::routines::provider_choice::{
    AgentProviderChannels, RunAi, RunAiMode, RunPick,
};
use crate::services::routines::store::{
    NewRoutine, RoutineLifecycle, RoutinePatch, RoutineStore, bind_run_turn, run_ai_for_turn,
};
use crate::services::routines::test_support::{elapse_start_retry, run_due_tick};
use crate::services::routines::{RoutineDiscordLogger, RoutineScriptLoader};

fn store(pool: &PgPool) -> RoutineStore {
    RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    )
}

fn routine(script_ref: &str, strategy: &str, thread: Option<&str>) -> NewRoutine {
    NewRoutine {
        description: None,
        is_test: false,
        agent_id: Some("boot-agent".into()),
        fallback_agent_id: None,
        max_retries: Some(0),
        script_ref: Some(script_ref.into()),
        name: script_ref.trim_end_matches(".js").into(),
        status: None,
        execution_strategy: strategy.into(),
        schedule: None,
        next_due_at: Some(Utc::now() - Duration::minutes(1)),
        checkpoint: None,
        discord_thread_id: thread.map(str::to_string),
        timeout_secs: None,
        post_prompt: None,
        source_message_url: None,
    }
}

fn thread_definition(script_ref: &str) -> ExecutionDefinition {
    ExecutionDefinition {
        mode: RoutineExecutionMode::Thread,
        runner: RunnerSpec::quickjs(&script_ref),
    }
}

async fn insert_boot_agent(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc)
         VALUES ('boot-agent', 'boot agent', 'claude', '6551001')",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn run_spec(pool: &PgPool, run_id: &str) -> Value {
    sqlx::query_scalar("SELECT run_spec FROM routine_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn in_flight_run_keeps_its_claim_snapshot_while_the_definition_changes_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name, provider) VALUES ('fallback-agent', 'fb', 'codex')")
        .execute(&pool)
        .await
        .unwrap();
    let store = store(&pool);
    let routine = store
        .attach_routine(routine("legacy.js", "persistent", Some("111")))
        .await
        .unwrap();
    let claimed = store
        .claim_due_runs(1)
        .await
        .unwrap()
        .pop()
        .expect("due run");
    let run_id = claimed.run_id.clone();
    let spec = run_spec(&pool, &run_id).await;
    assert_eq!(spec["execution_mode"], Value::Null, "{spec}");
    assert_eq!(spec["effective_execution_mode"], "thread");
    for key in [
        "execution_compatibility",
        "execution_strategy",
        "headless_failure_notice_limit",
        "timeout_secs",
        "max_retries",
        "fallback_agent_id",
        "provider",
        "model",
    ] {
        assert!(spec.get(key).is_none(), "{key}: {spec}");
    }

    assert!(
        store
            .update_choice_discord_thread_id(
                &routine.id,
                "333",
                "boot-agent",
                &ProviderChoice::default()
            )
            .await
            .unwrap()
    );
    let patched = store
        .patch_routine(
            &routine.id,
            RoutinePatch {
                fallback_agent_id: Some(Some("fallback-agent".into())),
                max_retries: Some(3),
                discord_thread_id: Some(Some("222".into())),
                timeout_secs: Some(Some(77)),
                execution_definition: Some(thread_definition("legacy.js")),
                headless_failure_notice_limit: Some(9),
                ..RoutinePatch::default()
            },
        )
        .await
        .unwrap()
        .expect("patched routine");
    assert_eq!(patched.execution_strategy, "fresh");

    assert_eq!(run_spec(&pool, &run_id).await["discord_thread_id"], "333");

    assert!(
        store
            .fail_run(
                &run_id,
                "done",
                None,
                Some(Utc::now() - Duration::minutes(1))
            )
            .await
            .unwrap()
    );
    let next = store
        .claim_due_runs(1)
        .await
        .unwrap()
        .pop()
        .expect("next run");
    assert_eq!(
        (
            next.execution_strategy.as_str(),
            next.discord_thread_id.as_deref(),
            next.timeout_secs
        ),
        ("fresh", Some("222"), Some(77))
    );
    let spec = run_spec(&pool, &next.run_id).await;
    assert_eq!(spec["execution_mode"], "thread", "{spec}");
    assert_eq!(spec["effective_execution_mode"], "thread");
    assert!(spec.get("headless_failure_notice_limit").is_none());

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_and_legacy_modes_reject_dynamic_dm_before_launch_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let temp = tempfile::tempdir().unwrap();
    let script_path = temp.path().join("dm.js");
    std::fs::write(
        &script_path,
        r#"agentdesk.routines.register({
          name: "DM",
          tick(ctx) { return { action: "agent", prompt: "brief", dmUserId: "4242" }; }
        });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script_ref = loader.load_script(temp.path(), &script_path).unwrap();
    let store = store(&pool);
    let legacy = store
        .attach_routine(routine(&script_ref, "fresh", None))
        .await
        .unwrap();
    let explicit = store
        .attach_routine_with_execution(
            routine(&script_ref, "fresh", None),
            Some(&thread_definition(&script_ref)),
            3,
        )
        .await
        .unwrap();

    let (_, outcomes) = run_due_tick(&store, &loader, None, None, 10, false)
        .await
        .unwrap();
    for routine in [&legacy, &explicit] {
        let outcome = outcomes
            .iter()
            .find(|outcome| outcome.routine_id == routine.id)
            .expect("outcome per routine");
        assert_eq!(outcome.status, "failed");
        assert_eq!(outcome.action, "error");
        let result = serde_json::to_string(&(&outcome.error, &outcome.result_json)).unwrap();
        assert!(!result.contains("brief") && !result.contains("4242"));
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox WHERE reason_code='routine_input'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn definition_constraints_reject_writes_that_race_past_the_api_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let explicit = store
        .attach_routine_with_execution(
            routine("explicit.js", "persistent", None),
            Some(&thread_definition("explicit.js")),
            3,
        )
        .await
        .unwrap();
    assert_eq!(explicit.execution_strategy, "fresh");

    let error = store
        .patch_routine(
            &explicit.id,
            RoutinePatch {
                execution_strategy: Some("persistent".into()),
                ..RoutinePatch::default()
            },
        )
        .await
        .expect_err("explicit mode stays fresh");
    assert!(is_definition_constraint_violation(&error), "{error}");
    let error = store
        .patch_routine(
            &explicit.id,
            RoutinePatch {
                headless_failure_notice_limit: Some(0),
                ..RoutinePatch::default()
            },
        )
        .await
        .expect_err("limit below range");
    assert!(is_definition_constraint_violation(&error), "{error}");

    sqlx::query(
        "INSERT INTO routines (id, script_ref, name, execution_strategy)
         VALUES ('old-client', 'old.js', 'old', 'fresh')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let projection = store
        .load_execution_definitions(&["old-client".to_string()])
        .await
        .unwrap()
        .remove("old-client")
        .expect("old row")
        .projection();
    assert_eq!(
        (
            projection.execution_mode,
            projection.effective_execution_mode,
            projection.execution_compatibility,
        ),
        (None, Some("thread"), "legacy_fresh")
    );

    let cases = [
        ("{}", None, false),
        (r#"{"kind": null}"#, None, false),
        (r#"{"kind": "command"}"#, None, false),
        (r#"{"kind": "command"}"#, Some("thread"), false),
        (r#"{"kind": "quickjs"}"#, Some("thread"), true),
        (r#"{"kind": "command"}"#, Some("script"), true),
    ];
    for (index, (runner, mode, accepted)) in cases.into_iter().enumerate() {
        let inserted = sqlx::query(
            "INSERT INTO routines (id, script_ref, name, status, execution_strategy, execution_mode, runner)
             VALUES ($1, 'm.js', 'm', 'paused', 'fresh', $2, $3::jsonb)",
        )
        .bind(format!("runner-{index}"))
        .bind(mode)
        .bind(runner)
        .execute(&pool)
        .await;
        match inserted {
            Ok(_) => assert!(accepted, "{runner} / {mode:?} must be refused"),
            Err(error) => {
                assert!(!accepted, "{runner} / {mode:?}: {error}");
                assert!(
                    error.to_string().contains("routines_runner_shape_check"),
                    "{error}"
                );
            }
        }
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn session_cleanup_reads_the_routine_as_its_run_was_claimed_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let claim = || {
        let store = store.clone();
        async move {
            store
                .claim_due_runs(1)
                .await
                .unwrap()
                .pop()
                .expect("due run")
        }
    };

    let persistent = store
        .attach_routine(routine("persistent.js", "persistent", Some("1001")))
        .await
        .unwrap();
    let persistent_run = claim().await;
    let fresh_patch = RoutinePatch {
        execution_strategy: Some("fresh".into()),
        ..RoutinePatch::default()
    };
    store
        .patch_routine(&persistent.id, fresh_patch)
        .await
        .unwrap();

    let fresh = store
        .attach_routine(routine("fresh.js", "fresh", Some("2001")))
        .await
        .unwrap();
    let fresh_run = claim().await;
    let retarget = |thread: &str| RoutinePatch {
        discord_thread_id: Some(Some(thread.into())),
        ..RoutinePatch::default()
    };
    store
        .patch_routine(&fresh.id, retarget("2002"))
        .await
        .unwrap();

    let legacy = store
        .attach_routine(routine("legacy.js", "fresh", Some("3001")))
        .await
        .unwrap();
    let legacy_run = claim().await;
    sqlx::query("UPDATE routine_runs SET run_spec = NULL WHERE id = $1")
        .bind(&legacy_run.run_id)
        .execute(&pool)
        .await
        .unwrap();
    store
        .patch_routine(&legacy.id, retarget("3002"))
        .await
        .unwrap();

    let expected = [
        (&persistent.id, &persistent_run.run_id, "1001"),
        (&fresh.id, &fresh_run.run_id, "2001"),
        (&legacy.id, &legacy_run.run_id, "3002"),
    ];
    for (run, thread) in [(&persistent_run, "1001"), (&fresh_run, "2001")] {
        assert_eq!(
            run_spec(&pool, &run.run_id).await["discord_thread_id"],
            thread
        );
    }

    sqlx::query("UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    let recovered = store.recover_stale_running_runs().await.unwrap();
    assert_eq!(recovered.len(), 3, "{recovered:?}");
    for (routine_id, run_id, thread) in expected {
        let row = recovered
            .iter()
            .find(|row| &row.run_id == run_id)
            .expect("recovered run");
        assert_eq!(
            row.discord_thread_id.as_deref(),
            Some(thread),
            "{routine_id}"
        );
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn retired_stored_command_does_not_block_due_quickjs_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quick.js");
    std::fs::write(
        &path,
        r#"agentdesk.routines.register({
             name: "quick",
             tick() { return { action: "complete" }; }
           });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script_ref = loader.load_script(dir.path(), &path).unwrap();
    for (id, stored_script_ref, runner) in [
        ("retired-no-script", None, json!({"kind": "command"})),
        (
            "retired-with-script",
            Some(script_ref.as_str()),
            json!({
                "kind": "command", "program": dir.path().join("absent"), "args": [], "cwd": dir.path()
            }),
        ),
    ] {
        sqlx::query(
            "INSERT INTO routines (
                 id, name, script_ref, execution_strategy, execution_mode, runner, next_due_at
             ) VALUES ($1, 'retired', $2, 'fresh', 'script', $3, NOW() - INTERVAL '2 minutes')",
        )
        .bind(id)
        .bind(stored_script_ref)
        .bind(runner)
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut record = routine(&script_ref, "fresh", None);
    record.agent_id = None;
    let quick = store.attach_routine(record).await.unwrap();
    let (claimed, outcomes) = run_due_tick(&store, &loader, None, None, 3, false)
        .await
        .unwrap();
    assert_eq!(claimed, 3);
    assert_eq!(outcomes.len(), 3, "{outcomes:?}");
    assert!(outcomes.iter().any(|row| {
        row.routine_id == quick.id && row.action == "complete" && row.status == "succeeded"
    }));
    for id in ["retired-no-script", "retired-with-script"] {
        assert!(outcomes.iter().any(|row| {
            row.routine_id == id && row.action == "error" && row.status == "failed"
        }));
        let recorded: (String, Option<String>) =
            sqlx::query_as("SELECT status, turn_id FROM routine_runs WHERE routine_id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(recorded, ("failed".into(), None));
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn script_run_boot_recovery_interrupts_without_dispatch_or_notice_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let loader = RoutineScriptLoader::new().unwrap();
    let logger = crate::services::chat::status::routine_ports::build_routine_discord_logger(
        Arc::new(pool.clone()),
        None,
    );
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Script,
        runner: RunnerSpec::quickjs("stale.js"),
    };
    let mut record = routine("stale.js", "fresh", Some("1450000000000000001"));
    record.agent_id = None;
    record.next_due_at = None;
    let stale = store
        .attach_routine_with_execution(record, Some(&definition), 3)
        .await
        .unwrap()
        .id;
    let claimed = store.claim_run_now(&stale).await.unwrap().unwrap();
    sqlx::query(
        "UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 minute' WHERE id = $1",
    )
    .bind(&claimed.run_id)
    .execute(&pool)
    .await
    .unwrap();

    let recovered = store.recover_stale_running_runs().await.unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].run_id, claimed.run_id);
    let status: String = sqlx::query_scalar("SELECT status FROM routine_runs WHERE id = $1")
        .bind(&claimed.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "interrupted");
    let stored = store.get_routine(&stale).await.unwrap().unwrap();
    logger
        .log_stale_paused(&store, &stored, 86_400, 3_600)
        .await;
    let posted: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        posted, 0,
        "script failures and recoveries stay on the dashboard"
    );
    let (claimed_count, outcomes) = run_due_tick(&store, &loader, None, None, 5, false)
        .await
        .unwrap();
    assert_eq!(claimed_count, 0);
    assert!(outcomes.is_empty(), "{outcomes:?}");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM routine_runs WHERE routine_id = $1")
        .bind(&stale)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 1);

    insert_boot_agent(&pool).await;
    let mut record = routine("stale-thread.js", "fresh", Some("1450000000000000002"));
    record.next_due_at = None;
    let stale_thread = store
        .attach_routine_with_execution(record, Some(&thread_definition("stale-thread.js")), 3)
        .await
        .unwrap();
    let claimed = store
        .claim_run_now(&stale_thread.id)
        .await
        .unwrap()
        .unwrap();
    sqlx::query(
        "UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 minute' WHERE id = $1",
    )
    .bind(&claimed.run_id)
    .execute(&pool)
    .await
    .unwrap();
    let recovered = store.recover_stale_running_runs().await.unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].run_id, claimed.run_id);
    let status: String = sqlx::query_scalar("SELECT status FROM routine_runs WHERE id = $1")
        .bind(&claimed.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "interrupted");
    let outcome = crate::services::routines::runtime::RoutineRunOutcome {
        run_id: claimed.run_id,
        routine_id: claimed.routine_id,
        script_ref: claimed.script_ref,
        action: "recovery".into(),
        status,
        result_json: None,
        error: None,
    };
    assert_eq!(
        logger.log_run_outcome(&store, &outcome).await.status,
        "skipped"
    );
    assert_no_outbox(&pool).await;

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn script_mode_quickjs_agent_action_fails_as_forbidden_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.js");
    std::fs::write(
        &path,
        r#"agentdesk.routines.register({
             name: "agent",
             tick() { return { action: "agent", prompt: "do it" }; }
           });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &path).unwrap();
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Script,
        runner: RunnerSpec::quickjs("agent.js"),
    };
    let mut record = routine("agent.js", "fresh", None);
    record.agent_id = None;
    store
        .attach_routine_with_execution(record, Some(&definition), 3)
        .await
        .unwrap();

    let (_, outcomes) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "failed");
    assert_eq!(outcomes[0].error.as_deref(), Some("agent_action_forbidden"));
    let turn_id: Option<String> =
        sqlx::query_scalar("SELECT turn_id FROM routine_runs WHERE id = $1")
            .bind(&outcomes[0].run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(turn_id, None);

    pool.close().await;
    db.drop().await;
}

const PARENT: u64 = 6551001;
const FIRST_THREAD: u64 = 6552001;
const OWNER: u64 = 410;
const TURN_ID: &str = "test-admitted-turn";
const HEAD: &str = r#"SECRET_PROMPT_BODY <@410> https://example.invalid/test decision ask recipient={"dm_only":"owner"} PRIVATE_DECISION_FIXTURE 시작😀"#;
const FENCE_HEAD: &str = "코드앞";
const FENCE_TAIL: &str = "코드뒤";
const TAIL: &str = "본문끝🚀";

struct InputBotHttp {
    http: Arc<Http>,
    route: (&'static str, u64),
    starts: Mutex<Vec<RoutineTurnStartRequest>>,
    interrupt_after_accept: AtomicBool,
    accepted: tokio::sync::Notify,
    reject_start: AtomicBool,
    refuse_preflight: Option<(PgPool, String)>,
    choices: Mutex<Vec<&'static str>>,
}

impl InputBotHttp {
    fn new(http: Arc<Http>) -> Self {
        Self {
            http,
            route: ("claude", PARENT),
            starts: Mutex::default(),
            interrupt_after_accept: AtomicBool::default(),
            accepted: tokio::sync::Notify::new(),
            reject_start: AtomicBool::default(),
            refuse_preflight: None,
            choices: Mutex::default(),
        }
    }

    fn assert_start(&self, channel: u64, prompt: &str, routine_id: &str, run_id: &str) {
        let mut starts = self.starts.lock().unwrap();
        assert_eq!(starts.len(), 1, "one handoff per run");
        let request = starts.pop().unwrap();
        assert_eq!(
            (request.provider.as_str(), request.parent_channel_id),
            self.route
        );
        assert_eq!(request.channel_id, channel);
        assert_eq!(request.prompt.as_bytes(), prompt.as_bytes());
        let origin_id = format!("routine:{routine_id}:run:{run_id}");
        assert_eq!(request.origin_id, origin_id);
        assert_eq!(
            request.metadata(),
            json!({"human_input": {"origin_id": origin_id}}),
            "no routine_id, routine_run_id, or routine_run_mode metadata"
        );
    }
}

impl RoutineBotHttpPort for InputBotHttp {
    fn choose_ai<'a>(
        &'a self,
        request: RoutineAiRequest<'a>,
    ) -> BoxFuture<'a, anyhow::Result<RunAi>> {
        Box::pin(async move {
            assert_eq!(request.usual.as_str(), "claude");
            assert_eq!(request.text, "brief\n매일 용어를 정리해요.");
            let provider = self.choices.lock().unwrap().remove(0);
            Ok(RunAi {
                mode: RunAiMode::Auto,
                provider: provider.into(),
                model: Some(format!("{provider}-model")),
                effort: Some("high".into()),
                reason: Some("selected:상:most".into()),
            })
        })
    }

    fn previous_input<'a>(
        &'a self,
        _: &'a PgPool,
        provider: &'a str,
        channel_id: u64,
        origin: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<bool>> {
        Box::pin(async move {
            Ok(self.starts.lock().unwrap().iter().any(|input| {
                input.channel_id == channel_id
                    && input.origin_id == origin
                    && input.provider == provider
            }))
        })
    }

    fn resolve<'a>(&'a self, _: &'a str, _: u64) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(async {
            Ok(crate::services::chat::routine_delivery::routine_http_target(self.http.clone()))
        })
    }

    fn input_target<'a>(
        &'a self,
        provider: &'a str,
        parent_channel_id: u64,
        _: bool,
    ) -> BoxFuture<'a, anyhow::Result<RoutineInputTarget>> {
        Box::pin(async move {
            assert_eq!((provider, parent_channel_id), self.route);
            if let Some((pool, run_id)) = &self.refuse_preflight {
                let action: Option<String> =
                    sqlx::query_scalar("SELECT action FROM routine_runs WHERE id = $1")
                        .bind(run_id)
                        .fetch_one(pool)
                        .await?;
                assert_eq!(action, None, "preflight precedes input claim");
                anyhow::bail!("test preflight refused");
            }
            Ok(crate::services::chat::routine_delivery::routine_http_target(self.http.clone()))
        })
    }

    fn post_notice<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        channel: u64,
        content: RoutineNotice,
    ) -> BoxFuture<'a, anyhow::Result<u64>> {
        Box::pin(async move {
            assert!(target.owns(self.http.clone()));
            if channel != self.route.1 {
                assert_eq!(
                    crate::services::channel_roles::config_projection::known_thread_parent(
                        ChannelId::new(channel)
                    ),
                    Some(self.route.1),
                    "parent must be available for the first notice before the turn starts",
                );
            }
            crate::services::chat::outbound::registry::new_registry()
                .post_notice(target, channel, content)
                .await
        })
    }

    fn start_agent_turn<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, anyhow::Result<RoutineTurnStartOutcome>> {
        Box::pin(async move {
            assert!(target.owns(self.http.clone()));
            request.admission.check().await?;
            self.starts.lock().unwrap().push(request);
            if self.reject_start.load(Ordering::SeqCst) {
                anyhow::bail!("test turn start refused");
            }
            if self.interrupt_after_accept.swap(false, Ordering::SeqCst) {
                self.accepted.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(RoutineTurnStartOutcome {
                turn_id: TURN_ID.into(),
                status: RoutineTurnStartStatus::Accepted,
            })
        })
    }
}

async fn input_discord(failure: Option<(usize, u16)>) -> MockDiscord {
    input_discord_at(PARENT, FIRST_THREAD, failure, vec![]).await
}

async fn input_discord_at(
    parent: u64,
    first_thread: u64,
    failure: Option<(usize, u16)>,
    history: Vec<Value>,
) -> MockDiscord {
    use axum::http::Method;

    let threads = AtomicUsize::new(0);
    let posts = AtomicUsize::new(0);
    MockDiscord::start_with(Arc::new(move |method, path| {
        if *method == Method::GET {
            if path == "/api/v10/users/@me" {
                return Some((200, message_json(1,parent,OWNER,"","2026-10-02T00:00:00Z")["author"].clone()));
            }
            if path.ends_with("/messages") {
                return Some((200,json!(history)));
            }
            let channel: u64 = path.strip_prefix("/api/v10/channels/")?.parse().ok()?;
            return Some((200,json!({"id":channel.to_string(),"type":if channel==parent {0}else{11},
                "name":"fixture","guild_id":"1234","parent_id":(channel!=parent).then(||parent.to_string())})));
        }
        if *method == Method::PATCH {
            let (channel, message) = path.strip_prefix("/api/v10/channels/")?.split_once("/messages/")?;
            return Some((200,message_json(message.parse().ok()?,channel.parse().ok()?,OWNER,"","2026-10-02T00:00:00Z")));
        }
        if *method != Method::POST {
            return None;
        }
        if path == format!("/api/v10/channels/{parent}/threads") {
            let id = first_thread + threads.fetch_add(1, Ordering::SeqCst) as u64;
            return Some((
                200,
                json!({
                    "id": id.to_string(), "type": 11, "name": "input",
                    "guild_id": "1234", "parent_id": parent.to_string()
                }),
            ));
        }
        let channel: u64 = path
            .strip_prefix("/api/v10/channels/")?
            .strip_suffix("/messages")?
            .parse()
            .ok()?;
        let index = posts.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some((fail_at, status)) = failure
            && fail_at == index
        {
            return Some((
                status,
                json!({"message": "test Discord refused", "code": 50013}),
            ));
        }
        Some((
            200,
            message_json(
                900_000 + index as u64,
                channel,
                OWNER,
                "",
                "2026-10-02T00:00:00Z",
            ),
        ))
    }))
    .await
}

fn long_prompt() -> String {
    let fill = "한😀";
    let core = format!("{HEAD}\n\n```text\n{FENCE_HEAD}\n{FENCE_TAIL}\n```\n\n{TAIL}");
    let pad = 3200 - core.chars().count();
    let filler = format!("{}{}", fill.repeat(pad / 2), "한".repeat(pad % 2));
    let (before, after) = filler.split_at(fill.len() * 700);
    let prompt = core.replace(
        &format!("{FENCE_HEAD}\n{FENCE_TAIL}"),
        &format!("{FENCE_HEAD}{before}\n{after}{FENCE_TAIL}"),
    );
    assert_eq!(prompt.chars().count(), 3200);
    assert!(prompt.len() >= 9600);
    prompt
}

fn input_script(path: &std::path::Path, prompt: &str) -> (RoutineScriptLoader, String) {
    let script = path.join("input.js");
    std::fs::write(
        &script,
        format!(
            "agentdesk.routines.register({{name:'input',tick(){{return {{action:'agent',prompt:{},checkpoint:{{checkpointAfterDelivery:{{cursor:'advanced'}}}}}};}}}});",
            json!(prompt),
        ),
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script_ref = loader.load_script(path, &script).unwrap();
    (loader, script_ref)
}

async fn attach_input(
    store: &RoutineStore,
    script_ref: &str,
    mode: Option<RoutineExecutionMode>,
    post_prompt: Option<bool>,
) -> String {
    let definition = mode.map(|mode| ExecutionDefinition {
        mode,
        runner: RunnerSpec::quickjs(script_ref),
    });
    let mut routine = routine(script_ref, "fresh", Some("9999"));
    routine.description = Some("Stored routine description\nsecond line".into());
    routine.post_prompt = post_prompt;
    let record = store
        .attach_routine_with_execution(routine, definition.as_ref(), 3)
        .await
        .unwrap();
    assert_eq!(record.post_prompt, post_prompt.unwrap_or(true));
    record.id
}

fn posted_messages(mock: &MockDiscord, channel: u64) -> Vec<Value> {
    let path = format!("POST /api/v10/channels/{channel}/messages ");
    mock.requests_for(channel)
        .iter()
        .filter_map(|request| request.strip_prefix(&path))
        .map(|body| serde_json::from_str(body).unwrap())
        .collect()
}

fn posted_bodies(mock: &MockDiscord, channel: u64) -> Vec<String> {
    posted_messages(mock, channel)
        .into_iter()
        .map(|body| {
            body["content"]
                .as_str()
                .or_else(|| body["components"][0]["components"][0]["content"].as_str())
                .unwrap()
                .to_owned()
        })
        .collect()
}

pub(crate) async fn assert_source_handoff(
    store: &RoutineStore,
    run: crate::services::routines::store::ClaimedRoutineRun,
    dir: &std::path::Path,
    thread: bool,
    source: Option<&str>,
) {
    let spec = run_spec(store.pool(), &run.run_id).await;
    assert_eq!(spec["post_prompt"], thread);
    assert_eq!(
        spec.get("source_message_url").cloned(),
        source.map(Value::from)
    );
    let body = "  점검 본문\n다음 줄  ";
    let expected = source.map_or_else(|| body.to_string(), |url| format!("{url}\n{body}"));
    let (loader, script_ref) = input_script(dir, body);
    assert_eq!(script_ref, run.script_ref);
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    let outcome = crate::services::routines::execute_claimed_script_run(
        store,
        &loader,
        Some(&bot),
        run.clone(),
        false,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.status, "succeeded", "{:?}", outcome.error);
    let channel = if thread { FIRST_THREAD } else { PARENT };
    let posts = posted_bodies(&mock, channel);
    assert_eq!(posts.len(), 1);
    assert!(!posts[0].contains("점검 본문"));
    assert!(!posts[0].contains("https://discord.com/channels/"));
    if thread {
        assert!(posted_bodies(&mock, PARENT).is_empty());
    }
    bot.assert_start(channel, &expected, &run.routine_id, &run.run_id);
}

fn assert_non_turn(body: &str) {
    use crate::domain::message_split::discord_message_units;
    use adk_chat::services::chat::turn_admission::{
        has_non_turn_provenance, is_allowed_turn_sender,
    };

    assert!(discord_message_units(body) <= 1990);
    assert!(has_non_turn_provenance(body));
    for announce in [None, Some(OWNER)] {
        assert!(!is_allowed_turn_sender(
            &[OWNER],
            announce,
            OWNER,
            true,
            body
        ));
    }
}

async fn assert_no_outbox(pool: &PgPool) {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

async fn assert_success_post(
    store: &RoutineStore,
    routine_id: &str,
    run_id: &str,
    mode: &str,
    expected_messages: usize,
) {
    let runs = store.list_runs(routine_id, 1).await.unwrap();
    let run = &runs[0];
    assert_eq!(run.id, run_id);
    assert_eq!(run.status, "succeeded");
    assert_eq!(run.turn_id.as_deref(), Some(TURN_ID));
    let result = run.result_json.as_ref().unwrap();
    assert_eq!(result["delivery"], "turn_start");
    assert_eq!(result["start_status"], "accepted");
    assert_eq!(result["turn_id"], TURN_ID);
    let post = &result["prompt_post"];
    assert_eq!(post["mode"], mode);
    assert_eq!(post["status"], "ok");
    assert_eq!(post["chunk_count"], expected_messages);
    assert_eq!(post["posted_chunks"], expected_messages);
    assert_eq!(
        post["message_ids"].as_array().unwrap().len(),
        expected_messages
    );
}

#[tokio::test(flavor = "current_thread")]
async fn scheduled_card_and_input_show_the_original_time_only_after_ten_minutes_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let prompt = "예정된 일을 시작해 줘.";
    let (loader, script) = input_script(temp.path(), prompt);
    for (minutes, manual) in [(0, false), (10, false), (11, false), (11, true)] {
        let id = attach_input(&store, &script, Some(RoutineExecutionMode::Channel), None).await;
        let due: chrono::DateTime<Utc> = sqlx::query_scalar("UPDATE routines SET next_due_at=date_trunc('second', NOW()) - $2 * interval '1 minute' WHERE id=$1 RETURNING next_due_at")
            .bind(&id).bind(minutes as f64).fetch_one(&pool).await.unwrap();
        let run = if manual {
            store.claim_run_now(&id).await.unwrap().unwrap()
        } else {
            store.claim_due_runs(1).await.unwrap().pop().unwrap()
        };
        let run_id = run.run_id.clone();
        let started: chrono::DateTime<Utc> = sqlx::query_scalar("UPDATE routine_runs SET started_at=$2::timestamptz + $3 * interval '1 minute' WHERE id=$1 RETURNING started_at")
            .bind(&run_id).bind(due).bind(minutes as f64).fetch_one(&pool).await.unwrap();
        let mock = input_discord(None).await;
        let bot = InputBotHttp::new(mock.http.clone());
        let output = crate::services::routines::execute_claimed_script_run(
            &store,
            &loader,
            Some(&bot),
            run,
            false,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(output.status, "succeeded");
        let late = minutes > 10 && !manual;
        let expected = if late {
            format!(
                "원래 예약 시각은 {}였어요. 늦게 시작했어요.\n{prompt}",
                due.to_rfc3339()
            )
        } else {
            prompt.into()
        };
        bot.assert_start(PARENT, &expected, &id, &run_id);
        let payload = posted_messages(&mock, PARENT);
        assert_eq!(payload.len(), 1);
        let due_line = if late {
            format!("\n원래 예약 시각: <t:{}:f>", due.timestamp())
        } else {
            String::new()
        };
        let text = format!(
            "### input\n**실행 중** · <t:{}:t>{due_line}\nStored routine description / second line",
            started.timestamp()
        );
        let expected = crate::domain::outbound::alert_origin::mailbox_content(
            &text,
            payload[0]["nonce"].as_str().unwrap(),
        );
        assert_eq!(posted_bodies(&mock, PARENT), [expected]);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_card_recovers_old_and_new_posts_without_a_discord_nonce_pg() {
    use crate::domain::outbound::alert_origin::encode_origin_marker;
    use crate::services::chat::delegation_card::post_routine_card;
    use crate::services::routines::discord_port::RoutineCardNotice;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for legacy in [true, false] {
        let started = Utc::now().timestamp();
        let notice = || RoutineCardNotice {
            pool: pool.clone(),
            run_id: format!("run-{legacy}"),
            origin_id: format!("routine:input:run:{legacy}"),
            agent_id: "boot-agent".into(),
            provider: "claude".into(),
            parent: PARENT,
            name: "알림".into(),
            description: None,
            task_detail: None,
            detection: None,
            started,
            scheduled_for: None,
        };
        let lost = input_discord(Some((1, 200))).await;
        assert!(
            post_routine_card(&lost.http, PARENT, notice())
                .await
                .is_err()
        );
        let post = &posted_messages(&lost, PARENT)[0];
        let mut message = message_json(900001, PARENT, OWNER, "", &Utc::now().to_rfc3339());
        message["components"] = post["components"].clone();
        if legacy {
            let origin = encode_origin_marker("[origin=operational_alert]");
            let nonce = encode_origin_marker(post["nonce"].as_str().unwrap());
            message["components"][0]["components"][0]["content"] = json!(format!(
                "{origin}### 알림\n**실행 중** · <t:{started}:f>{nonce}"
            ));
        }
        let retry = input_discord_at(PARENT, FIRST_THREAD, None, vec![message]).await;
        assert_eq!(
            post_routine_card(&retry.http, PARENT, notice())
                .await
                .unwrap(),
            900001
        );
        assert!(posted_messages(&retry, PARENT).is_empty());
        assert!(
            post["components"][0]["components"][0]["content"]
                .as_str()
                .unwrap()
                .starts_with("### ")
        );
    }
    pool.close().await;
    db.drop().await;
}

fn task_fold(payload: &Value, detection: bool) -> Vec<String> {
    let components = payload["components"][0]["components"].as_array().unwrap();
    let folds: Vec<_> = components
        .iter()
        .filter(|part| part["type"] == 24)
        .collect();
    assert_eq!(folds.len(), 1, "{payload}");
    let items = folds[0]["items"].as_array().unwrap();
    assert_eq!(items.len(), if detection { 2 } else { 1 });
    let labels = ["무엇을 하기로 했나요", "감지 내용"];
    let mut texts = Vec::new();
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["label"], labels[index]);
        assert_eq!(item["expanded"], false);
        let parts = item["components"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], 10);
        let body = parts[0]["content"].as_str().unwrap();
        assert!(!body.is_empty() && body.encode_utf16().count() <= 2400);
        texts.push(body.to_owned());
    }
    assert!(
        texts
            .iter()
            .map(|body| body.encode_utf16().count())
            .sum::<usize>()
            <= 3976
    );
    let header = components[0]["content"].as_str().unwrap();
    assert!(
        header.encode_utf16().count()
            + texts
                .iter()
                .map(|body| body.encode_utf16().count())
                .sum::<usize>()
            <= 3976
    );
    texts
}

async fn complete_task_card(pool: &PgPool, mock: &MockDiscord, origin: &str) -> Value {
    let saved: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_logs WHERE entity_type='routine_card' AND entity_id=$1",
    )
    .bind(origin)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(saved["post"], "posted");
    let edits = || {
        mock.requests_for(PARENT)
            .into_iter()
            .filter(|line| {
                line.starts_with(&format!(
                    "PATCH /api/v10/channels/{PARENT}/messages/900001 "
                ))
            })
            .collect::<Vec<_>>()
    };
    let edits_before = edits().len();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    registry.register("claude".into(), shared).await;
    let _rest = crate::services::chat::state::test_rest::install(mock.http.clone());
    let terminal = format!("routine-task-detail-{origin}");
    let finish =
        chrono::DateTime::<Utc>::from_timestamp(saved["start"].as_i64().unwrap() + 120, 0).unwrap();
    sqlx::query("INSERT INTO turns(turn_id,session_key,channel_id,agent_id,provider,session_id,
        started_at,finished_at,duration_ms,input_tokens,consumed_origin_ids,terminal_outcome,terminal_confirmed_at)
        VALUES($1,$1,$2,'boot-agent','claude',$1,$4::timestamptz-INTERVAL '120 seconds',$4,120000,0,ARRAY[$3]::text[],'completed',$4)")
        .bind(&terminal).bind(PARENT.to_string()).bind(origin).bind(finish)
        .execute(pool).await.unwrap();
    for _ in 0..2 {
        assert!(
            !crate::services::chat::delegation_card::refresh_routine_cards(&registry, pool)
                .await
                .unwrap()
        );
    }
    let edits = edits();
    assert_eq!(edits.len(), edits_before + 1);
    let edited: Value =
        serde_json::from_str(edits.last().unwrap().splitn(3, ' ').nth(2).unwrap()).unwrap();
    assert!(
        edited["components"][0]["components"][0]["content"]
            .as_str()
            .unwrap()
            .contains("끝남")
    );
    assert_eq!(posted_messages(mock, PARENT).len(), 1);
    edited
}

#[tokio::test(flavor = "current_thread")]
async fn registered_routine_task_detail_stays_folded_across_completion_pg() {
    use crate::services::routines::builtin_check::prepare;
    use crate::services::routines::execution_mode::PROMPT;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let (script_loader, script_ref) = input_script(temp.path(), "runtime-script-result-marker");
    let prompt_loader = RoutineScriptLoader::new().unwrap();
    let registered = "  Registered task\npassword=fixture-fold-nonsecret-value\n다음 줄  ";
    let source = format!("https://discord.com/channels/1/{PARENT}/42");
    let long_description = format!("Stored description\n{}", "설😀".repeat(900));
    for (one_shot, is_prompt, description) in [
        (true, true, Some("Stored description".to_owned())),
        (false, true, Some("Other description".to_owned())),
        (false, false, Some(long_description.clone())),
        (false, false, None),
    ] {
        let script = if is_prompt { PROMPT } else { &script_ref };
        let loader = if is_prompt {
            &prompt_loader
        } else {
            &script_loader
        };
        let mut new = routine(script, "fresh", None);
        new.description = description.clone();
        new.schedule = (!one_shot).then(|| "@every 1h".to_owned());
        new.post_prompt = Some(!one_shot);
        new.source_message_url = Some(source.clone());
        new.next_due_at = Some(Utc::now() - Duration::minutes(12));
        let lifecycle = RoutineLifecycle {
            one_shot,
            check_state: if is_prompt {
                prepare(script, Some(json!({"prompt":registered})), false, one_shot)
                    .await
                    .unwrap()
            } else {
                None
            },
            ..Default::default()
        };
        let row = store
            .attach_routine_with_choice(
                new,
                Some(&ExecutionDefinition {
                    mode: RoutineExecutionMode::Channel,
                    runner: RunnerSpec::quickjs(script),
                }),
                3,
                &Default::default(),
                None,
                lifecycle,
            )
            .await
            .unwrap();
        let claimed = store.claim_due_runs(1).await.unwrap().pop().unwrap();
        assert_eq!(claimed.routine_id, row.id);
        let mock = input_discord(None).await;
        let bot = InputBotHttp::new(mock.http.clone());
        let outcome = crate::services::routines::execute_claimed_script_run(
            &store,
            loader,
            Some(&bot),
            claimed,
            false,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(outcome.status, "succeeded");
        let request = bot.starts.lock().unwrap().pop().unwrap();
        assert!(request.prompt.contains(&source) && request.prompt.contains("늦게 시작했어요."));
        assert!(request.prompt.contains(if is_prompt {
            registered
        } else {
            "runtime-script-result-marker"
        }));
        let posts = posted_messages(&mock, PARENT);
        assert_eq!(posts.len(), 1);
        let posted = &posts[0];
        let parts = posted["components"][0]["components"].as_array().unwrap();
        assert!(
            parts[0]["content"]
                .as_str()
                .unwrap()
                .contains("원래 예약 시각")
        );
        for marker in [
            source.as_str(),
            "runtime-script-result-marker",
            "fixture-fold-nonsecret-value",
        ] {
            assert!(!posted.to_string().contains(marker));
        }
        let edited = complete_task_card(&pool, &mock, &request.origin_id).await;
        if is_prompt || description.is_some() {
            let before = task_fold(posted, false);
            assert_eq!(task_fold(&edited, false), before);
            let text = &before[0];
            assert!(!text.contains("늦게 시작했어요.") && !text.contains(&source));
            if is_prompt {
                assert!(text.starts_with("Registered task\n") && text.ends_with("다음 줄"));
                assert!(!text.contains("fixture-fold-nonsecret-value"));
                assert!(!text.contains("description"));
            } else {
                assert!(text.starts_with("Stored description\n"));
                assert!(text.ends_with("…"));
            }
        } else {
            for message in [posted, &edited] {
                assert!(
                    !message["components"][0]["components"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|part| part["type"] == 24)
                );
            }
        }
        if !one_shot {
            store.stop_routine(&row.id).await.unwrap();
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn task_and_detection_share_one_fold_and_utf16_budget_pg() {
    use crate::services::chat::delegation_card::post_routine_card;
    use crate::services::routines::discord_port::RoutineCardNotice;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let mock = input_discord(None).await;
    let origin = "routine:fold-budget:run:sample";
    let started = Utc::now().timestamp();
    let notice = |run_id: &str, task_detail: String| RoutineCardNotice {
        pool: pool.clone(),
        run_id: run_id.into(),
        origin_id: origin.into(),
        agent_id: "boot-agent".into(),
        provider: "claude".into(),
        parent: PARENT,
        name: "합성 예산".into(),
        description: Some("기존 미리 보기".into()),
        task_detail: Some(task_detail),
        detection: Some(format!("발견한 일\n{}", "글😀".repeat(1600))),
        started,
        scheduled_for: None,
    };
    let task = format!("등록한 일\n{}", "한😀".repeat(1600));
    assert_eq!(
        post_routine_card(&mock.http, PARENT, notice("fold-budget", task))
            .await
            .unwrap(),
        900001
    );
    let posts = posted_messages(&mock, PARENT);
    assert_eq!(posts.len(), 1);
    let before = task_fold(&posts[0], true);
    assert!(before[0].starts_with("등록한 일\n"));
    assert!(before[1].starts_with("발견한 일\n"));
    assert!(before.iter().all(|text| text.ends_with('…')));
    let audit = || async {
        sqlx::query_scalar::<_, Value>(
            "SELECT detail FROM audit_logs WHERE entity_type='routine_card' AND entity_id=$1",
        )
        .bind(origin)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let saved = audit().await;
    let retry = "바뀐 등록 본문";
    assert_eq!(
        post_routine_card(
            &mock.http,
            PARENT,
            notice("fold-budget-retry", retry.into())
        )
        .await
        .unwrap(),
        900001
    );
    let retried = audit().await;
    assert_eq!(retried["run_id"], "fold-budget-retry");
    assert_eq!(retried["task_detail"], saved["task_detail"]);
    assert_eq!(posted_messages(&mock, PARENT).len(), 1);
    let patches: Vec<_> = mock
        .requests_for(PARENT)
        .into_iter()
        .filter(|line| {
            line.starts_with(&format!(
                "PATCH /api/v10/channels/{PARENT}/messages/900001 "
            ))
        })
        .collect();
    assert_eq!(patches.len(), 1);
    let retry_message: Value =
        serde_json::from_str(patches[0].splitn(3, ' ').nth(2).unwrap()).unwrap();
    assert_eq!(task_fold(&retry_message, true), before);
    assert!(!retry_message.to_string().contains(retry));
    let edited = complete_task_card(&pool, &mock, origin).await;
    assert_eq!(task_fold(&edited, true), before);
    pool.close().await;
    db.drop().await;
}

async fn check_prompt_posts_pg(post_prompt: Option<bool>) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let prompt = long_prompt();
    let (loader, script_ref) = input_script(temp.path(), &prompt);
    for (mode, channels) in [
        (Some(RoutineExecutionMode::Channel), &[PARENT][..]),
        (
            Some(RoutineExecutionMode::Thread),
            &[FIRST_THREAD, FIRST_THREAD + 1][..],
        ),
        (None, &[FIRST_THREAD, FIRST_THREAD + 1][..]),
    ] {
        let mock = input_discord(None).await;
        let bot = InputBotHttp::new(mock.http.clone());
        let id = attach_input(&store, &script_ref, mode, post_prompt).await;
        for (index, &channel) in channels.iter().enumerate() {
            let claimed = store.claim_run_now(&id).await.unwrap().unwrap();
            let run_id = &claimed.run_id;
            let full = post_prompt.unwrap_or(true);
            assert_eq!(run_spec(&pool, run_id).await["post_prompt"], full);
            let outcome = crate::services::routines::execute_claimed_script_run(
                &store,
                &loader,
                Some(&bot),
                claimed.clone(),
                false,
                None,
            )
            .await
            .unwrap()
            .unwrap();
            let result = outcome.result_json.unwrap();
            if channel == PARENT {
                assert!(result.get("input_thread_id").is_none());
            } else {
                assert_eq!(result["input_thread_id"], channel.to_string());
                assert_eq!(posted_bodies(&mock, PARENT), Vec::<String>::new());
            }
            assert_eq!(
                mock.calls_for(PARENT)
                    .iter()
                    .filter(|call| call.ends_with("/threads"))
                    .count(),
                if channel == PARENT { 0 } else { index + 1 }
            );
            let posts = posted_bodies(&mock, channel);
            bot.assert_start(channel, &prompt, &id, run_id);
            for post in &posts {
                assert_non_turn(post);
            }
            assert_eq!(posts.len(), 1);
            let payload = posted_messages(&mock, channel);
            assert_eq!(payload[0]["allowed_mentions"]["parse"], json!([]));
            assert_eq!(payload[0]["enforce_nonce"], true);
            for marker in [
                HEAD,
                FENCE_HEAD,
                FENCE_TAIL,
                TAIL,
                "SECRET_PROMPT_BODY",
                "PRIVATE_DECISION_FIXTURE",
                "dm_only",
            ] {
                assert!(
                    !payload[0].to_string().contains(marker),
                    "prompt marker leaked"
                );
            }
            assert!(posts[0].contains("실행 중") && posts[0].contains("input"));
            assert!(posts[0].contains("Stored routine description / second line"));
            assert_success_post(&store, &id, run_id, "card", 1).await;
            if index == 0 {
                let origin = format!("routine:{id}:run:{run_id}");
                let saved: Value = sqlx::query_scalar("SELECT detail FROM audit_logs WHERE entity_type='routine_card' AND entity_id=$1")
                    .bind(&origin).fetch_one(&pool).await.unwrap();
                assert_eq!(saved["post"], "posted");
                assert_eq!(saved["message_id"], 900001);
                let registry = crate::services::chat::outbound::registry::new_registry();
                let shared =
                    crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                        Some(pool.clone()),
                    );
                registry.register("claude".into(), shared).await;
                let _rest = crate::services::chat::state::test_rest::install(mock.http.clone());
                assert!(
                    !crate::services::chat::delegation_card::refresh_routine_cards(
                        &registry, &pool
                    )
                    .await
                    .unwrap()
                );
                assert!(
                    !mock
                        .every_write()
                        .iter()
                        .any(|call| call.starts_with("PATCH"))
                );
                let terminal = format!("routine-card-fixture-{run_id}");
                let start = saved["start"].as_i64().unwrap();
                let finish = chrono::DateTime::<Utc>::from_timestamp(start + 533, 0).unwrap();
                let outcome = if channel != PARENT {
                    "cancelled"
                } else if full {
                    "completed"
                } else {
                    "failed"
                };
                sqlx::query("INSERT INTO turns(turn_id,session_key,channel_id,agent_id,provider,session_id,
                    started_at,finished_at,duration_ms,input_tokens,consumed_origin_ids,terminal_outcome,terminal_confirmed_at)
                    VALUES($1,$1,$2,'boot-agent','claude',$1,$5::timestamptz-INTERVAL '533 seconds',$5,533000,0,ARRAY[$3]::text[],$4,$5)")
                    .bind(&terminal).bind(channel.to_string()).bind(&origin)
                    .bind(outcome).bind(finish).execute(&pool).await.unwrap();
                if outcome == "failed" {
                    crate::services::chat::delegation_card::refresh_routine_cards(&registry, &pool)
                        .await
                        .unwrap();
                    assert!(
                        !mock
                            .every_write()
                            .iter()
                            .any(|call| call.starts_with("PATCH"))
                    );
                }
                assert_eq!(store.settle_agent_answers().await.unwrap(), 1);
                assert_eq!(store.settle_agent_answers().await.unwrap(), 0);
                crate::services::chat::delegation_card::refresh_routine_cards(&registry, &pool)
                    .await
                    .unwrap();
                crate::services::chat::delegation_card::refresh_routine_cards(&registry, &pool)
                    .await
                    .unwrap();
                let edits: Vec<_> = mock
                    .requests_for(channel)
                    .into_iter()
                    .filter(|line| {
                        line.starts_with(&format!(
                            "PATCH /api/v10/channels/{channel}/messages/900001 "
                        ))
                    })
                    .collect();
                assert_eq!(edits.len(), 1, "{edits:?}");
                let edited: Value =
                    serde_json::from_str(edits[0].splitn(3, ' ').nth(2).unwrap()).unwrap();
                let container = &edited["components"][0];
                let body = container["components"][0]["content"].as_str().unwrap();
                assert!(posts[0].starts_with("### ") && body.starts_with("### "));
                assert!(posts[0].contains(&format!("<t:{start}:t>")) && !posts[0].contains("분 "));
                assert!(body.contains(&format!(" · <t:{start}:t> · 8분 53초")));
                if channel != PARENT {
                    assert!(body.contains("**중단**") && !body.contains("실패"));
                    assert_eq!(container["accent_color"], 0x95A5A6);
                } else if full {
                    assert!(edits[0].contains("끝남"));
                } else {
                    assert!(
                        edits[0].contains("실패")
                            && edits[0].contains("답을 만들지 못했어요. 이미 실행된 일이 있을 수 있어 자동으로 다시 하지 않았어요. 끝난 일을 확인하고 답만 다시 요청해 주세요.")
                    );
                }
                assert!(!edits[0].contains("SECRET_PROMPT_BODY"));
                assert_eq!(posted_messages(&mock, channel).len(), 1);
                let post: String = sqlx::query_scalar("SELECT detail->>'post' FROM audit_logs WHERE entity_type='routine_card' AND entity_id=$1")
                    .bind(&origin).fetch_one(&pool).await.unwrap();
                assert_eq!(post, "done");
            }
            assert!(
                store
                    .get_routine(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .in_flight_run_id
                    .is_none()
            );
            let stale = crate::services::routines::execute_claimed_script_run(
                &store,
                &loader,
                Some(&bot),
                claimed,
                false,
                None,
            )
            .await
            .unwrap();
            assert!(stale.is_none());
            assert!(bot.starts.lock().unwrap().is_empty());
            assert_eq!(posted_bodies(&mock, channel), posts);
            assert_no_outbox(&pool).await;
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn auto_routine_keeps_one_choice_across_a_restart_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let (loader, script_ref) = input_script(temp.path(), "collected-mail");
    let row = store
        .attach_routine_with_choice(
            NewRoutine {
                name: "brief".into(),
                description: Some("매일 용어를 정리해요.".into()),
                ..routine(&script_ref, "fresh", None)
            },
            Some(&ExecutionDefinition {
                mode: RoutineExecutionMode::Channel,
                runner: RunnerSpec::quickjs(&script_ref),
            }),
            3,
            &ProviderChoice {
                provider: Some(ProviderChoice::AUTO.into()),
                model: None,
            },
            None,
            RoutineLifecycle {
                one_shot: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mock = input_discord(None).await;
    let mut bot = InputBotHttp::new(mock.http.clone());
    bot.route = ("antigravity", PARENT);
    bot.choices = Mutex::new(vec!["antigravity", "claude"]);
    bot.interrupt_after_accept.store(true, Ordering::SeqCst);
    tokio::select! {
        _ = bot.accepted.notified() => {}
        _ = run_due_tick(&store, &loader, Some(&bot), None, 1, false) => panic!("expected interrupted delivery"),
    }
    let origin = bot.starts.lock().unwrap().remove(0).origin_id;
    sqlx::query("UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(store.recover_stale_running_runs().await.unwrap().len(), 1);
    bot.interrupt_after_accept.store(true, Ordering::SeqCst);
    tokio::select! {
        _ = bot.accepted.notified() => {}
        outcome = run_due_tick(&store, &loader, Some(&bot), None, 1, false) => panic!("{outcome:?}"),
    }
    assert_eq!(bot.starts.lock().unwrap()[0].provider, "antigravity");
    assert_eq!(*bot.choices.lock().unwrap(), ["claude"]);
    bind_run_turn(&pool, &origin, "discord:1:2").await.unwrap();
    let ai = run_ai_for_turn(&pool, "discord:1:2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ai.model.as_deref(), Some("antigravity-model"));
    let run = &store.list_runs(&row.id, 1).await.unwrap()[0];
    let spec = run.run_spec.as_ref().unwrap();
    assert_eq!(spec["ai"], json!(ai));
    sqlx::query("UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 second' WHERE status = 'running'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(store.recover_stale_running_runs().await.unwrap().len(), 1);
    let (_, recovered) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    assert_eq!(recovered[0].status, "succeeded");
    assert_eq!(bot.starts.lock().unwrap().len(), 1);
    let run = &store.list_runs(&row.id, 1).await.unwrap()[0];
    assert_eq!(run.run_spec.as_ref().unwrap()["ai"], json!(ai));
    crate::db::agents::set_auto_channel_mode(&pool, FIRST_THREAD, PARENT, true)
        .await
        .unwrap();
    let channels = AgentProviderChannels::load(&pool, "boot-agent")
        .await
        .unwrap();
    for (thread, auto) in [(None, false), (Some(FIRST_THREAD), true)] {
        let choice = ProviderChoice::default();
        let route = channels
            .run_route(&pool, "boot-agent", &choice, thread)
            .await;
        assert_eq!(matches!(route.unwrap().pick, RunPick::Auto { .. }), auto);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_thread_uses_saved_non_primary_provider_channel() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let agy_parent = 8_484_201_u64;
    sqlx::query("UPDATE agents SET provider_channels=$1 WHERE id='boot-agent'")
        .bind(json!({"antigravity": agy_parent.to_string()}))
        .execute(&pool)
        .await
        .unwrap();
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let (loader, script_ref) = input_script(temp.path(), "brief");
    for (chosen, expected, parent, thread) in [
        (Some("antigravity"), "antigravity", agy_parent, 8_484_202),
        (None, "claude", PARENT, 8_484_203),
        (Some("codex"), "codex", PARENT, 8_484_204),
    ] {
        let choice = ProviderChoice {
            provider: chosen.map(str::to_owned),
            model: chosen.map(|_| "fixture-model".to_owned()),
        };
        let row = store
            .attach_routine_with_choice(
                routine(&script_ref, "fresh", None),
                Some(&thread_definition(&script_ref)),
                3,
                &choice,
                None,
                Default::default(),
            )
            .await
            .unwrap();
        let saved: ProviderChoice =
            sqlx::query_as("SELECT provider, model FROM routines WHERE id=$1")
                .bind(&row.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(saved, choice);
        let placement = store.run_placement(&row.id, None).await.unwrap().unwrap();
        let claimed = store
            .claim_placed_run_now(&row.id, &placement, Some(Default::default()))
            .await
            .unwrap()
            .unwrap();
        let run = claimed.run_id.clone();
        let mock = input_discord_at(parent, thread, None, vec![]).await;
        let mut bot = InputBotHttp::new(mock.http.clone());
        bot.route = (expected, parent);
        let outcome = crate::services::routines::execute_claimed_script_run(
            &store,
            &loader,
            Some(&bot),
            claimed,
            false,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        if expected == "codex" {
            assert_eq!(outcome.status, "failed");
            assert_eq!(
                outcome.error.as_deref(),
                Some("agent boot-agent has no codex provider channel for this routine")
            );
            assert!(bot.starts.lock().unwrap().is_empty());
            assert!(mock.every_write().is_empty());
        } else {
            assert_eq!(outcome.status, "succeeded", "{:?}", outcome.error);
            let result = outcome.result_json.unwrap();
            assert_eq!(result["provider"], expected);
            assert_eq!(result["input_thread_id"], thread.to_string());
            bot.assert_start(thread, "brief", &row.id, &run);
            assert_eq!(
                mock.calls_for(parent),
                vec![format!("POST /api/v10/channels/{parent}/threads")]
            );
            assert_eq!(posted_bodies(&mock, thread).len(), 1);
        }
        let audit_channel: Option<String> =
            sqlx::query_scalar("SELECT detail->>'channel_id' FROM audit_logs WHERE action='run_now' AND detail->>'run_id'=$1")
                .bind(&run)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            audit_channel,
            (expected != "codex").then(|| parent.to_string())
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn post_prompt_on_shows_one_card_without_long_prompt_and_starts_intact_turn_pg() {
    check_prompt_posts_pg(None).await;
}

#[tokio::test(flavor = "current_thread")]
async fn post_prompt_off_shows_one_card_while_delivering_full_prompt_pg() {
    check_prompt_posts_pg(Some(false)).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn agent_input_settles_the_checkpoint_and_suppresses_the_next_check_inside_the_window_pg() {
    use std::os::unix::fs::PermissionsExt;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let check = temp.path().join("check");
    std::fs::write(
        &check,
        "#!/bin/sh\nprintf 'x' >> checks\nprintf 'first\\nsecond\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&check, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = temp.path().join("window.js");
    std::fs::write(&path, r#"agentdesk.routines.register({
        name: "window",
        metadata: { check: { entrypoint: "check", oncePerWindow: true,
            window: {days: ["Fri"], start: "10:00", end: "14:00"} } },
        tick(ctx) {
            const seen = ctx.trigger.stdout.trim();
            return {action:"agent",prompt:`brief\n\n[감지 내용]\n${seen}`,checkpoint:{checkpointAfterDelivery:{seen}}};
        }
    });"#).unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script_ref = loader.load_script(temp.path(), &path).unwrap();
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Channel,
        runner: RunnerSpec::quickjs(&script_ref),
    };
    let routine = store
        .attach_routine_with_execution(routine(&script_ref, "fresh", None), Some(&definition), 3)
        .await
        .unwrap();
    let now = "2026-12-18T02:00:00Z"
        .parse::<chrono::DateTime<Utc>>()
        .unwrap();
    for expected in ["failed", "succeeded", "skipped"] {
        bot.reject_start
            .store(expected == "failed", Ordering::SeqCst);
        sqlx::query("UPDATE routines SET next_due_at = NOW() - INTERVAL '1 second' WHERE id = $1")
            .bind(&routine.id)
            .execute(&pool)
            .await
            .unwrap();
        let (_, outcomes) = crate::services::routines::CHECK_NOW
            .scope(
                now,
                run_due_tick(&store, &loader, Some(&bot), None, 1, false),
            )
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, expected, "{outcomes:?}");
        if expected != "skipped" {
            let prompt = "brief\n\n[감지 내용]\nfirst\nsecond";
            bot.assert_start(PARENT, prompt, &routine.id, &outcomes[0].run_id);
        }
        if expected == "failed" {
            let unchanged = store.get_routine(&routine.id).await.unwrap().unwrap();
            assert_eq!(
                unchanged.checkpoint, None,
                "do not consume quiet_until on refusal"
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(temp.path().join("checks")).unwrap(),
        "xx"
    );
    let checkpoint = store
        .get_routine(&routine.id)
        .await
        .unwrap()
        .unwrap()
        .checkpoint
        .unwrap();
    assert_eq!(checkpoint["seen"], "first\nsecond");
    assert_eq!(
        checkpoint["$adk"]["quiet_until"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<Utc>>()
            .unwrap(),
        now + Duration::hours(3)
    );
    let posts = posted_messages(&mock, PARENT);
    assert_eq!(posts.len(), 2);
    for post in posts {
        assert!(post.get("content").is_none(), "{post}");
        let body = post.to_string();
        assert!(body.contains("window") && body.contains("first") && body.contains("second"));
        assert!(body.contains("감지 내용"));
        assert!(!body.contains("brief"));
    }
    assert_no_outbox(&pool).await;
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn tick_keeps_unselected_check_lines_out_of_discord_pg() {
    use std::os::unix::fs::PermissionsExt;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let check = dir.path().join("check");
    std::fs::write(&check, "#!/bin/sh\necho first\necho internal-only\n").unwrap();
    std::fs::set_permissions(&check, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("selected.js");
    std::fs::write(
        &path,
        r#"agentdesk.routines.register({
        name: "selected", metadata: {check: {entrypoint: "check"}},
        tick(ctx) {
            return {action:"agent", prompt:ctx.trigger.stdout.split("\n")[0]};
        }
    });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script = loader.load_script(dir.path(), &path).unwrap();
    let id = attach_input(
        &store,
        &script,
        Some(RoutineExecutionMode::Channel),
        Some(true),
    )
    .await;
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    let (_, runs) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    assert_eq!(runs[0].status, "succeeded");
    bot.assert_start(PARENT, "first", &id, &runs[0].run_id);
    let posts = posted_messages(&mock, PARENT);
    assert_eq!(posts.len(), 1);
    let sent = posts[0].to_string();
    pool.close().await;
    db.drop().await;
    assert!(!sent.contains("first"));
    assert!(!sent.contains("internal-only"), "{sent}");
}

async fn assert_post_failure(
    store: &RoutineStore,
    routine_id: &str,
    expected_posts: usize,
    expected_mode: &str,
) {
    let runs = store.list_runs(routine_id, 1).await.unwrap();
    let run = &runs[0];
    assert_eq!(run.status, "succeeded");
    assert_eq!(run.turn_id.as_deref(), Some(TURN_ID));
    assert_eq!(run.discord_log_status.as_deref(), Some("failed"));
    assert!(
        run.discord_log_error
            .as_deref()
            .unwrap()
            .starts_with("prompt_post_failed:")
    );
    assert!(
        run.discord_log_sections.get("outcome").is_some(),
        "later diagnostics recorded"
    );
    let report = &run.result_json.as_ref().unwrap()["prompt_post"];
    assert_eq!(report["mode"], expected_mode);
    assert_eq!(report["status"], "failed");
    assert_eq!(report["posted_chunks"], expected_posts);
    assert!(report["chunk_count"].as_u64().unwrap() > expected_posts as u64);
    assert_eq!(
        report["message_ids"].as_array().unwrap().len(),
        expected_posts
    );
    assert!(!report["error"].as_str().unwrap().is_empty());
    let routine = store.get_routine(routine_id).await.unwrap().unwrap();
    assert_eq!(routine.checkpoint, Some(json!({"cursor":"advanced"})));
    assert!(routine.in_flight_run_id.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_post_failure_keeps_routine_succeeded_and_records_run_error_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let prompt = long_prompt();
    let (loader, script_ref) = input_script(temp.path(), &prompt);
    for (full, attempt, code) in [(true, 1_usize, 500), (true, 1, 403), (false, 1, 500)] {
        let mock = input_discord(Some((attempt, code))).await;
        let bot = InputBotHttp::new(mock.http.clone());
        let id = attach_input(
            &store,
            &script_ref,
            Some(RoutineExecutionMode::Channel),
            Some(full),
        )
        .await;
        let claimed = store.claim_run_now(&id).await.unwrap().unwrap();
        let run_id = claimed.run_id.clone();
        let (_, outcomes) = crate::services::routines::execute_due_runs(
            &store,
            &loader,
            Some(&bot),
            None,
            None,
            false,
            vec![claimed],
        )
        .await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, "succeeded");
        assert_eq!(outcomes[0].run_id, run_id);
        bot.assert_start(PARENT, &prompt, &id, &run_id);
        assert_eq!(posted_bodies(&mock, PARENT).len(), attempt);
        assert_post_failure(&store, &id, attempt - 1, "card").await;
    }
    assert_no_outbox(&pool).await;
    let logger = crate::services::chat::status::routine_ports::build_routine_discord_logger(
        Arc::new(pool.clone()),
        None,
    );
    enum Delivery {
        Stop,
        Interrupt,
        Reject,
        RefusePost,
    }
    use Delivery::*;
    for delivery in [Stop, Interrupt, Reject, RefusePost] {
        let interrupt = matches!(delivery, Stop | Interrupt);
        let refused = matches!(delivery, RefusePost);
        let mock = input_discord(refused.then_some((1, 403))).await;
        let bot = InputBotHttp::new(mock.http.clone());
        bot.interrupt_after_accept
            .store(interrupt, Ordering::SeqCst);
        bot.reject_start.store(!interrupt, Ordering::SeqCst);
        let id = attach_input(
            &store,
            &script_ref,
            Some(RoutineExecutionMode::Channel),
            None,
        )
        .await;
        let claimed = store.claim_run_now(&id).await.unwrap().unwrap();
        let run = claimed.run_id.clone();
        let execute = crate::services::routines::execute_due_runs(
            &store,
            &loader,
            Some(&bot),
            Some(&logger),
            None,
            true,
            vec![claimed],
        );
        if interrupt {
            tokio::select! {
                _ = bot.accepted.notified() => {}
                _ = execute => panic!("expected interrupted delivery"),
            }
            if matches!(delivery, Stop) {
                store.stop_routine(&id).await.unwrap();
            } else {
                sqlx::query("UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 second' WHERE id=$1")
                    .bind(&run).execute(&pool).await.unwrap();
                store.recover_stale_running_runs().await.unwrap();
                assert!(
                    store
                        .get_routine(&id)
                        .await
                        .unwrap()
                        .unwrap()
                        .next_due_at
                        .is_some()
                );
            }
        } else {
            assert_eq!(execute.await.1[0].status, "failed");
        }
        let notices: Vec<String> = sqlx::query_scalar(
            "SELECT content FROM message_outbox WHERE reason_code='routine_run_attention'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        if refused {
            assert_eq!(notices.len(), 1);
            assert!(notices[0].contains("예약 작업이 멈췄어요"));
            assert!(!notices[0].contains("SECRET_PROMPT_BODY"));
            continue;
        }
        assert!(notices.is_empty());
        let registry = crate::services::chat::outbound::registry::new_registry();
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        registry.register("claude".into(), shared).await;
        let _rest = crate::services::chat::state::test_rest::install(mock.http.clone());
        assert!(
            !crate::services::chat::delegation_card::refresh_routine_cards(&registry, &pool)
                .await
                .unwrap()
        );
        let edit = mock
            .requests_for(PARENT)
            .into_iter()
            .find(|line| line.starts_with("PATCH"))
            .unwrap();
        assert!(
            edit.contains("분 ") && edit.contains("초") && !edit.contains("SECRET_PROMPT_BODY")
        );
        if matches!(delivery, Stop) {
            assert!(edit.contains("**중단**") && !edit.contains("실패"));
            continue;
        }
        assert!(edit.contains("실패"));
        if interrupt {
            assert!(edit.contains("중간에 끊김"));
        } else {
            assert!(edit.contains("예약 실행을 시작하거나 마치지 못했어요."));
            assert!(edit.contains("예약 작업이 멈췄어요.") && !edit.contains("다시 켜 달라고"));
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_post_uses_one_deadline_and_timeout_does_not_block_turn_start_pg() {
    use crate::services::chat::test_fixtures::discord_http::serve_recording_rest;
    use poise::serenity_prelude::HttpBuilder;
    use tokio::time::{self, Duration as StdDuration, Instant};

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let prompt = long_prompt();
    let (loader, script_ref) = input_script(temp.path(), &prompt);
    let received = Arc::new(AtomicUsize::new(0));
    let counter = received.clone();
    let app = axum::Router::new()
        .route(
            "/api/v10/users/@me",
            axum::routing::get(|| async {
                axum::Json(
                    message_json(1, PARENT, OWNER, "", "2026-10-02T00:00:00Z")["author"].clone(),
                )
            }),
        )
        .route(
            &format!("/api/v10/channels/{PARENT}"),
            axum::routing::get(|| async {
                axum::Json(
                    json!({"id":PARENT.to_string(),"type":0,"name":"fixture","guild_id":"1234"}),
                )
            }),
        )
        .route(
            &format!("/api/v10/channels/{PARENT}/messages"),
            axum::routing::post(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    time::pause();
                    time::advance(StdDuration::from_secs(11)).await;
                    time::resume();
                    std::future::pending::<axum::Json<Value>>().await
                }
            }),
        );
    let (base, server) = serve_recording_rest(app).await;
    let bot = InputBotHttp::new(Arc::new(
        HttpBuilder::new("test-token")
            .proxy(base)
            .ratelimiter_disabled(true)
            .build(),
    ));
    let id = attach_input(
        &store,
        &script_ref,
        Some(RoutineExecutionMode::Channel),
        None,
    )
    .await;
    let started = Instant::now();
    let (_, outcomes) = time::timeout(
        StdDuration::from_secs(14),
        run_due_tick(&store, &loader, Some(&bot), None, 1, false),
    )
    .await
    .expect("10-second total posting deadline, not 10 seconds per message")
    .unwrap();
    server.abort();
    assert!(started.elapsed() >= StdDuration::from_secs(10));
    assert_eq!(received.load(Ordering::SeqCst), 1);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "succeeded");
    bot.assert_start(PARENT, &prompt, &id, &outcomes[0].run_id);
    assert_post_failure(&store, &id, 0, "card").await;
    assert_no_outbox(&pool).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_turn_start_passes_stable_run_origin_id_without_forbidden_keys_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let prompt = "brief";
    let (loader, script_ref) = input_script(temp.path(), prompt);
    let mock = input_discord(None).await;
    let mut bot = InputBotHttp::new(mock.http.clone());
    let id = attach_input(
        &store,
        &script_ref,
        Some(RoutineExecutionMode::Channel),
        None,
    )
    .await;
    let refused = store.claim_run_now(&id).await.unwrap().unwrap();
    bot.refuse_preflight = Some((pool.clone(), refused.run_id.clone()));
    let (_, outcomes) = crate::services::routines::execute_due_runs(
        &store,
        &loader,
        Some(&bot),
        None,
        None,
        false,
        vec![refused],
    )
    .await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "failed");
    assert!(
        outcomes[0]
            .error
            .as_deref()
            .unwrap()
            .contains("test preflight refused")
    );
    assert!(mock.calls_for(PARENT).is_empty());
    assert!(bot.starts.lock().unwrap().is_empty());
    bot.refuse_preflight = None;
    let claimed = store.claim_run_now(&id).await.unwrap().unwrap();
    let input_once = || {
        crate::services::routines::execute_claimed_script_run(
            &store,
            &loader,
            Some(&bot),
            claimed.clone(),
            false,
            None,
        )
    };
    let (a, b) = tokio::join!(input_once(), input_once());
    let outcomes: Vec<_> = [a.unwrap(), b.unwrap()].into_iter().flatten().collect();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "succeeded");
    bot.assert_start(PARENT, prompt, &id, &claimed.run_id);
    assert_eq!(posted_bodies(&mock, PARENT).len(), 1);
    let closed = store.get_routine(&id).await.unwrap().unwrap();
    assert!(closed.in_flight_run_id.is_none());
    assert_eq!(closed.checkpoint, Some(json!({"cursor":"advanced"})));
    assert_no_outbox(&pool).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn stopped_thread_input_skips_schedules_until_direct_run_pg() {
    use crate::services::routines::store::{RunRequest, UserStopped};
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let temp = tempfile::tempdir().unwrap();
    let (loader, script) = input_script(temp.path(), "check");
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    let mut spec = routine(&script, "fresh", Some("9999"));
    spec.schedule = Some("@every 5m".into());
    let routines = store(&pool);
    let row = routines
        .attach_routine_with_execution(spec, Some(&thread_definition(&script)), 3)
        .await
        .unwrap();
    let start = routines.claim_due_runs(1).await.unwrap().pop().unwrap();
    let outcome = crate::services::routines::execute_claimed_script_run(
        &routines,
        &loader,
        Some(&bot),
        start,
        false,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.status, "succeeded");
    let origin = bot.starts.lock().unwrap().pop().unwrap().origin_id;
    let overlap = routines.claim_run_now(&row.id).await.unwrap().unwrap();
    let before = Utc::now();
    RoutineStore::stopped_input(&pool, "Asia/Seoul", &origin, 7)
        .await
        .unwrap();
    let skipped = crate::services::routines::execute_claimed_script_run(
        &routines,
        &loader,
        Some(&bot),
        overlap,
        false,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(skipped.status, "skipped");
    assert!(bot.starts.lock().unwrap().is_empty());
    let reopened = store(&pool);
    let resting = reopened.get_routine(&row.id).await.unwrap().unwrap();
    let deadline = resting.user_stopped_until.unwrap();
    assert!(
        (deadline - before - Duration::hours(24))
            .num_seconds()
            .abs()
            < 5
    );
    assert!(resting.next_due_at.unwrap() >= deadline);
    assert!(reopened.claim_due_runs(1).await.unwrap().is_empty());
    let mut placement = reopened
        .run_placement(&row.id, None)
        .await
        .unwrap()
        .unwrap();
    placement.request = RunRequest::Message(before);
    let error = reopened
        .claim_placed_run_now(&row.id, &placement, None)
        .await
        .err()
        .unwrap();
    assert!(error.is::<UserStopped>(), "{error}");
    placement.request = RunRequest::Card(deadline - Duration::seconds(1));
    assert!(
        reopened
            .claim_placed_run_now(&row.id, &placement, None)
            .await
            .unwrap()
            .is_none()
    );
    placement.request = RunRequest::Card(deadline);
    let immediate = reopened
        .claim_placed_run_now(&row.id, &placement, None)
        .await
        .unwrap()
        .unwrap();
    crate::services::routines::execute_claimed_script_run(
        &reopened,
        &loader,
        Some(&bot),
        immediate,
        false,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(bot.starts.lock().unwrap().len(), 1);
    assert!(
        reopened
            .claim_placed_run_now(&row.id, &placement, None)
            .await
            .unwrap()
            .is_none()
    );
    let active = reopened.get_routine(&row.id).await.unwrap().unwrap();
    assert!(active.user_stopped_until.is_none());
    assert!(active.next_due_at.unwrap() < deadline);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn command_watch_consumes_only_the_first_committed_input_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let (loader, attached_id) =
        attach_command_watch(&store, dir.path(), RoutineExecutionMode::Channel, true).await;
    let probe = dir.path().join("probe");
    let mock = input_discord(Some((2, 403))).await;
    let bot = InputBotHttp::new(mock.http.clone());
    assert!(store.claim_run_now(&attached_id).await.unwrap().is_none());

    let (_, skipped) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    assert_eq!(skipped[0].status, "skipped");
    assert_eq!(
        store
            .get_routine(&attached_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "enabled"
    );
    let detected = "new result @everyone\nsecond https://example.invalid";
    std::fs::write(dir.path().join("detected"), detected).unwrap();
    let make_due = || RoutinePatch {
        next_due_at: Some(Some(Utc::now() - Duration::minutes(1))),
        ..Default::default()
    };
    store
        .patch_routine(&attached_id, make_due())
        .await
        .unwrap()
        .unwrap();
    let hidden = dir.path().join("missing");
    std::fs::rename(&probe, &hidden).unwrap();
    let (_, missing) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    assert_eq!(missing[0].status, "failed");
    assert!(
        store
            .get_routine(&attached_id)
            .await
            .unwrap()
            .unwrap()
            .in_flight_run_id
            .is_none()
    );
    std::fs::rename(hidden, &probe).unwrap();
    store
        .patch_routine(&attached_id, make_due())
        .await
        .unwrap()
        .unwrap();
    bot.reject_start.store(true, Ordering::SeqCst);
    let (_, failed) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    assert_eq!(failed[0].status, "failed");
    let rolled_back = store.get_routine(&attached_id).await.unwrap().unwrap();
    assert_eq!(rolled_back.status, "enabled");
    assert!(rolled_back.in_flight_run_id.is_none());
    bot.reject_start.store(false, Ordering::SeqCst);
    store
        .patch_routine(&attached_id, make_due())
        .await
        .unwrap()
        .unwrap();
    let (_, completed) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    assert_eq!(
        completed[0].result_json.as_ref().unwrap()["reason"],
        "input_enqueued"
    );
    let final_row = store.get_routine(&attached_id).await.unwrap().unwrap();
    assert_eq!(final_row.pause_reason.as_deref(), Some("completed"));
    assert_eq!(final_row.next_due_at, None);
    assert!(
        !store
            .resume_routine(
                &attached_id,
                Some(make_due().next_due_at.unwrap()),
                Default::default()
            )
            .await
            .unwrap()
    );
    assert!(
        store
            .patch_routine(&attached_id, make_due())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        completed[0].result_json.as_ref().unwrap()["prompt_post"]["status"],
        "ok"
    );
    let posts = posted_messages(&mock, PARENT);
    assert_eq!(posts.len(), 1, "one-shot retry keeps its first card");
    for post in &posts {
        assert!(post.get("content").is_none());
        assert_eq!(post["allowed_mentions"]["parse"], json!([]));
        let suppress = poise::serenity_prelude::MessageFlags::SUPPRESS_EMBEDS.bits();
        assert_ne!(post["flags"].as_u64().unwrap() & suppress, 0);
        let body = post.to_string();
        assert!(
            body.contains("watch")
                && body.contains("new result")
                && body.contains("second https://example.invalid")
        );
        assert!(!body.contains("Inspect the result."));
    }
    {
        let starts = bot.starts.lock().unwrap();
        assert_eq!(starts.len(), 2);
        for request in starts.iter() {
            assert_eq!(
                request.prompt,
                format!("Inspect the result.\n[감지 내용]\n{detected}")
            );
        }
    }
    assert_no_outbox(&pool).await;

    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn attach_command_watch(
    store: &RoutineStore,
    dir: &std::path::Path,
    mode: RoutineExecutionMode,
    one_shot: bool,
) -> (RoutineScriptLoader, String) {
    use std::os::unix::fs::PermissionsExt;
    let manifest = dir.join("watch.js");
    std::fs::write(
        &manifest,
        r#"agentdesk.routines.register({metadata: {check: {
          wake_on_check: true, entrypoint: "probe", prompt: "Inspect the result."
        }}});"#,
    )
    .unwrap();
    let probe = dir.join("probe");
    std::fs::write(&probe, "#!/bin/sh\ncat detected\n").unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let script_ref = loader.load_script(dir, &manifest).unwrap();
    let definition = ExecutionDefinition {
        mode,
        runner: RunnerSpec::quickjs(&script_ref),
    };
    let mut scheduled = routine(&script_ref, "fresh", None);
    scheduled.post_prompt = Some(true);
    scheduled.schedule = Some("@every 60s".into());
    let attached = store
        .attach_routine_with_choice(
            scheduled,
            Some(&definition),
            3,
            &Default::default(),
            None,
            crate::services::routines::store::RoutineLifecycle {
                wake_on_check: true,
                one_shot,
                expires_at: Some(Utc::now() + Duration::hours(if one_shot { 1 } else { 48 })),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    (loader, attached.id)
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn stopped_watch_restarts_only_as_a_scheduled_check_pg() {
    use crate::services::routines::store::{RunRequest, UserStopped};
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let (loader, id) =
        attach_command_watch(&store, dir.path(), RoutineExecutionMode::Channel, false).await;
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    std::fs::write(dir.path().join("detected"), "new result").unwrap();
    run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    let origin = bot.starts.lock().unwrap().pop().unwrap().origin_id;
    let until = RoutineStore::stopped_input(&pool, "Asia/Seoul", &origin, 7)
        .await
        .unwrap()
        .unwrap();
    let row = store.get_routine(&id).await.unwrap().unwrap();
    assert!(row.next_due_at.unwrap() >= until);
    assert!(store.claim_due_runs(1).await.unwrap().is_empty());
    let error = store
        .restart_watch(&id, &RunRequest::Automatic)
        .await
        .unwrap_err();
    assert!(error.is::<UserStopped>());
    assert!(store.restart_watch(&id, &RunRequest::Direct).await.unwrap());
    assert!(!store.restart_watch(&id, &RunRequest::Direct).await.unwrap());
    std::fs::write(dir.path().join("detected"), "second result").unwrap();
    run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    let second_origin = bot.starts.lock().unwrap().pop().unwrap().origin_id;
    assert_ne!(second_origin, origin);
    RoutineStore::stopped_input(&pool, "Asia/Seoul", &second_origin, 7)
        .await
        .unwrap()
        .unwrap();
    let peer = db.connect_and_migrate().await;
    let reopened = self::store(&peer);
    let old = Utc::now() - Duration::hours(25);
    sqlx::query("UPDATE routine_runs SET result_json=jsonb_set(result_json,'{user_stopped_at}',to_jsonb($2::timestamptz))
        WHERE routine_id=$1 AND result_json ? 'user_stopped_at' AND NOT result_json ? 'user_released_at'")
        .bind(&id).bind(old).execute(&pool).await.unwrap();
    assert!(
        reopened
            .get_routine(&id)
            .await
            .unwrap()
            .unwrap()
            .user_stopped_until
            .is_none()
    );
    let latest = reopened
        .latest_runs(std::slice::from_ref(&id))
        .await
        .unwrap();
    let key = latest[0].result_json.as_ref().unwrap()["restart_key"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let card = RunRequest::Card(key);
    assert!(
        !reopened
            .restart_watch(&id, &RunRequest::Automatic)
            .await
            .unwrap()
    );
    assert!(
        !reopened
            .restart_watch(&id, &RunRequest::Message(old - Duration::seconds(1)))
            .await
            .unwrap()
    );
    let (first, second) = tokio::try_join!(
        store.restart_watch(&id, &card),
        reopened.restart_watch(&id, &card)
    )
    .unwrap();
    assert_ne!(first, second);
    assert!(!store.restart_watch(&id, &RunRequest::Direct).await.unwrap());
    peer.close().await;
    assert!(store.claim_run_now(&id).await.unwrap().is_none());
    let (count, _) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    assert_eq!(count, 1);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn watch_once_restart_after_accept_opens_one_turn_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let (loader, id) =
        attach_command_watch(&store, dir.path(), RoutineExecutionMode::Channel, true).await;
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    std::fs::write(dir.path().join("detected"), "new result").unwrap();
    let claims = store.claim_due_runs(1).await.unwrap();
    assert_eq!(claims.len(), 1);
    assert!(store.pause_routine(&id, Default::default()).await.unwrap());
    let (_, paused) = crate::services::routines::execute_due_runs(
        &store,
        &loader,
        Some(&bot),
        None,
        None,
        false,
        claims,
    )
    .await;
    assert_eq!(paused[0].status, "skipped");
    assert!(bot.starts.lock().unwrap().is_empty());
    let paused = store.get_routine(&id).await.unwrap().unwrap();
    assert!(paused.in_flight_run_id.is_none());
    assert_eq!(paused.pause_reason.as_deref(), Some("manual"));
    assert!(
        store
            .resume_routine(
                &id,
                Some(Some(Utc::now() - Duration::minutes(1))),
                Default::default()
            )
            .await
            .unwrap()
    );
    bot.interrupt_after_accept.store(true, Ordering::SeqCst);
    tokio::select! {
        _ = bot.accepted.notified() => {}
        _ = run_due_tick(&store, &loader, Some(&bot), None, 1, false) => panic!("expected interrupted delivery"),
    }
    let run = store
        .get_routine(&id)
        .await
        .unwrap()
        .unwrap()
        .in_flight_run_id
        .unwrap();
    sqlx::query(
        "UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 second' WHERE id = $1",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(store.recover_stale_running_runs().await.unwrap().len(), 1);
    let (_, uncertain) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(
        uncertain[0].result_json.as_ref().unwrap()["reason"],
        "delivery_unconfirmed"
    );
    store
        .patch_routine(
            &id,
            RoutinePatch {
                next_due_at: Some(Some(Utc::now() - Duration::minutes(1))),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(dir.path().join("detected")).unwrap();
    run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    {
        let starts = bot.starts.lock().unwrap();
        assert_eq!(starts.len(), 1, "duplicate watch input after recovery");
        assert_eq!(starts[0].origin_id, format!("routine:{id}:once"));
    }
    let row = store.get_routine(&id).await.unwrap().unwrap();
    assert_eq!(row.pause_reason.as_deref(), Some("completed"));
    assert!(row.in_flight_run_id.is_none());
    pool.close().await;
    db.drop().await;
}

async fn attach_web_watch(store: &RoutineStore, mode: RoutineExecutionMode) -> String {
    use crate::services::routines::builtin_check::{WATCH_PAGE_FOR_TEST, prepare};
    let script = "builtin/watch-web";
    let mut new = routine(script, "fresh", None);
    new.schedule = Some("@every 5m".into());
    let input = json!({"url":"https://watch.example/?key=private-query","expect":{"changed":true}});
    let check_state = WATCH_PAGE_FOR_TEST
        .scope("A", prepare(script, Some(input), true, false))
        .await
        .unwrap();
    store
        .attach_routine_with_choice(
            new,
            Some(&ExecutionDefinition {
                mode,
                runner: RunnerSpec::quickjs(script),
            }),
            3,
            &Default::default(),
            None,
            crate::services::routines::store::RoutineLifecycle {
                wake_on_check: true,
                check_state,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
}

async fn web_watch_tick(
    store: &RoutineStore,
    id: &str,
    page: &'static str,
    port: Option<&dyn RoutineBotHttpPort>,
) -> crate::services::routines::runtime::RoutineRunOutcome {
    let patch = RoutinePatch {
        next_due_at: Some(Some(Utc::now() - Duration::seconds(1))),
        ..Default::default()
    };
    store.patch_routine(id, patch).await.unwrap().unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let (count, outcomes) = crate::services::routines::builtin_check::WATCH_PAGE_FOR_TEST
        .scope(page, run_due_tick(store, &loader, port, None, 1, false))
        .await
        .unwrap();
    assert_eq!(count, 1);
    outcomes.into_iter().next().unwrap()
}

struct FirstComputer {
    receipt: Arc<Mutex<Option<bool>>>,
    server: tokio::task::JoinHandle<()>,
    _loopback: crate::services::session_forwarding::loopback_seam::LoopbackGuard,
    _live: crate::config_live_reload::TestLiveGuard,
}

impl FirstComputer {
    const NAME: &str = "first-computer";

    async fn start(pool: &PgPool) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        config.cluster.nodes.insert(
            Self::NAME.into(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some(origin.clone()),
                allow_private_forwarding: true,
                allow_insecure_http_forwarding: true,
            },
        );
        crate::config_live_reload::install(config);
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,capabilities,last_heartbeat_at) VALUES ($1,'online',$2,now())")
            .bind(Self::NAME)
            .bind(json!({"agentdesk_api":{"base_url":origin,"session_forwarding":true}}))
            .execute(pool).await.unwrap();
        let receipt = Arc::new(Mutex::new(None));
        let answer = receipt.clone();
        let route = axum::routing::get(move || {
            let answer: Option<bool> = *answer.lock().unwrap();
            async move {
                match answer {
                    Some(answer) => axum::Json(answer),
                    None => std::future::pending().await,
                }
            }
        });
        let app = axum::Router::new().route("/api/routines/runs/{run}/receipt", route);
        Self {
            receipt,
            server: tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
            _loopback: crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(
                address,
            ),
            _live: live,
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn recurring_web_changes_open_one_turn_each_across_restart_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let original = store(&pool);
    let id = attach_web_watch(&original, RoutineExecutionMode::Channel).await;
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    let tick = async |current: &RoutineStore,
                      page: &'static str,
                      port: Option<&dyn RoutineBotHttpPort>| {
        web_watch_tick(current, &id, page, port).await
    };
    assert_eq!(tick(&original, "A", Some(&bot)).await.status, "skipped");
    bot.interrupt_after_accept.store(true, Ordering::SeqCst);
    tokio::select! {
        _=bot.accepted.notified()=>{}
        _=tick(&original,"B",Some(&bot))=>panic!("expected interrupted delivery"),
    }
    let origin = bot.starts.lock().unwrap()[0].origin_id.clone();
    bind_run_turn(&pool, &origin, "discord:1:2").await.unwrap();
    let ai = run_ai_for_turn(&pool, "discord:1:2").await.unwrap();
    assert!(ai.is_some(), "watch turn lost its run AI");
    let peer = db.connect_and_migrate().await;
    let reopened = store(&peer);
    sqlx::query("UPDATE routine_runs SET lease_expires_at=NOW()-interval '1 second' WHERE routine_id=$1 AND status='running'")
        .bind(&id).execute(&peer).await.unwrap();
    assert_eq!(
        reopened.recover_stale_running_runs().await.unwrap().len(),
        1
    );
    let uncertain = tick(&reopened, "A", None).await;
    assert_eq!(
        uncertain.result_json.unwrap()["reason"],
        "delivery_unconfirmed"
    );
    let recovered = tick(&reopened, "A", Some(&bot)).await;
    assert!(recovered.result_json.unwrap()["recovered_run"].is_string());
    let run = &reopened.list_runs(&id, 1).await.unwrap()[0];
    assert_eq!(run.run_spec.as_ref().unwrap()["ai"], json!(ai));
    for (page, status) in [
        ("A", "succeeded"),
        ("A", "skipped"),
        ("B", "succeeded"),
        ("B", "skipped"),
    ] {
        assert_eq!(tick(&reopened, page, Some(&bot)).await.status, status);
    }
    let origins = bot
        .starts
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.origin_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        origins,
        (1..=3)
            .map(|seq| format!("routine:{id}:seq:{seq}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(posted_messages(&mock, PARENT).len(), 3);
    assert!(
        reopened
            .get_routine(&id)
            .await
            .unwrap()
            .unwrap()
            .checkpoint
            .is_some_and(|p| p["seq"] == 3)
    );
    let first = FirstComputer::start(&peer).await;
    let on = |name| root.set_value("AGENTDESK_INSTANCE_ID", name);
    for (receipt, page, next_page) in [
        (Some(true), "C", "D"),
        (Some(false), "E", "F"),
        (None, "G", "H"),
    ] {
        {
            let _node = on(FirstComputer::NAME);
            bot.interrupt_after_accept.store(true, Ordering::SeqCst);
            tokio::select! {
                _=bot.accepted.notified()=>{}
                _=tick(&original,page,Some(&bot))=>panic!("expected interrupted delivery"),
            }
        }
        let _node = on("second-computer");
        sqlx::query("UPDATE routine_runs SET lease_expires_at=NOW()-interval '1 second' WHERE routine_id=$1 AND status='running'")
            .bind(&id).execute(&peer).await.unwrap();
        assert_eq!(
            reopened.recover_stale_running_runs().await.unwrap().len(),
            1
        );
        if receipt == Some(false) {
            bot.starts.lock().unwrap().pop();
        }
        *first.receipt.lock().unwrap() = receipt;
        let before = bot.starts.lock().unwrap().len();
        let taken = tick(&reopened, page, Some(&bot)).await;
        let result = taken.result_json.unwrap();
        let sent = bot.starts.lock().unwrap().len() - before;
        match receipt {
            Some(true) => assert!(result["recovered_run"].is_string() && sent == 0, "{result}"),
            Some(false) => assert!(result["recovered_run"].is_null() && sent == 1, "{result}"),
            None => {
                assert_eq!(
                    (&result["reason"], sent),
                    (&json!("delivery_unconfirmed"), 0)
                );
                *first.receipt.lock().unwrap() = Some(true);
                let back = tick(&reopened, page, Some(&bot)).await;
                assert!(back.result_json.unwrap()["recovered_run"].is_string());
            }
        }
        for (page, status) in [
            (page, "skipped"),
            (next_page, "succeeded"),
            (next_page, "skipped"),
        ] {
            assert_eq!(tick(&reopened, page, Some(&bot)).await.status, status);
        }
    }
    let origins = std::mem::take(&mut *bot.starts.lock().unwrap())
        .into_iter()
        .map(|input| input.origin_id)
        .collect::<Vec<_>>();
    assert_eq!(
        origins,
        (1..=9)
            .map(|seq| format!("routine:{id}:seq:{seq}"))
            .collect::<Vec<_>>()
    );
    first.server.abort();
    peer.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn recurring_web_failure_after_accept_keeps_the_next_change_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let id = attach_web_watch(&store, RoutineExecutionMode::Channel).await;
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    bot.reject_start.store(true, Ordering::SeqCst);
    let failed = web_watch_tick(&store, &id, "B", Some(&bot)).await;
    assert_eq!(failed.status, "failed");
    bot.reject_start.store(false, Ordering::SeqCst);
    let recovered = web_watch_tick(&store, &id, "C", Some(&bot)).await;
    assert_eq!(
        recovered.result_json.unwrap()["recovered_run"],
        failed.run_id
    );
    let next = web_watch_tick(&store, &id, "C", Some(&bot)).await;
    assert_eq!(next.status, "succeeded");
    let starts = std::mem::take(&mut *bot.starts.lock().unwrap());
    assert_eq!(
        starts.iter().map(|r| &r.origin_id).collect::<Vec<_>>(),
        [
            &format!("routine:{id}:seq:1"),
            &format!("routine:{id}:seq:2")
        ]
    );

    bot.reject_start.store(true, Ordering::SeqCst);
    let lost = web_watch_tick(&store, &id, "D", Some(&bot)).await;
    assert_eq!(lost.status, "failed");
    bot.starts.lock().unwrap().clear();
    bot.reject_start.store(false, Ordering::SeqCst);
    let resent = web_watch_tick(&store, &id, "D", Some(&bot)).await;
    assert_eq!(resent.status, "succeeded");
    assert!(resent.result_json.unwrap()["recovered_run"].is_null());
    assert_eq!(bot.starts.lock().unwrap().len(), 1);

    let file = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(Mutex::new(file.reopen().unwrap()))
        .finish();
    let _logs = tracing::subscriber::set_default(subscriber);
    let tick_log = || {
        let logs = std::fs::read_to_string(file.path()).unwrap();
        logs.lines()
            .rfind(|line| line.contains("routine tick evaluation failed"))
            .unwrap()
            .to_owned()
    };
    let logger = RoutineDiscordLogger::new(Arc::new(pool.clone()), None);
    let reason = "웹 페이지를 열 수 없어요. (HTTP 403)";
    for sent in [1, 1, 2, 2] {
        let blocked = crate::services::routines::builtin_check::WATCH_STATUS_FOR_TEST
            .scope(403, web_watch_tick(&store, &id, "private-body", Some(&bot)))
            .await;
        let (status, error, result): (String, String, Value) =
            sqlx::query_as("SELECT status, error, result_json FROM routine_runs WHERE id = $1")
                .bind(&blocked.run_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((status.as_str(), error.as_str()), ("failed", reason));
        assert_eq!(result["reason"], reason);
        assert!(!result.to_string().contains("private"), "{result}");
        let log = tick_log();
        assert!(log.contains(" WARN ") && log.contains(reason), "{log}");
        assert!(!log.contains("private"), "{log}");

        logger.log_run_outcome(&store, &blocked).await;
        let notices: Vec<String> = sqlx::query_scalar(
            "SELECT content FROM message_outbox WHERE source = 'routine-runtime' ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(notices.len(), sent, "{notices:?}");
        assert!(notices.iter().all(|notice| notice.contains(reason)));
        if sent == 2 {
            let third = format!("3번 연속 실패했어요.\n마지막 실패 이유: {reason}");
            assert!(notices[1].contains(&third), "{}", notices[1]);
        }
    }

    sqlx::query("UPDATE routines SET runner = runner #- '{$adk,check_input,expect}' WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let broken = web_watch_tick(&store, &id, "D", Some(&bot)).await;
    assert_eq!(broken.error.as_deref(), Some("routine_tick_exception"));
    assert!(tick_log().contains(" ERROR "));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn recurring_web_thread_retry_keeps_its_thread_and_card_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let id = attach_web_watch(&store, RoutineExecutionMode::Thread).await;
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    bot.reject_start.store(true, Ordering::SeqCst);
    let failed = web_watch_tick(&store, &id, "B", Some(&bot)).await;
    assert_eq!(failed.status, "failed");
    bot.starts.lock().unwrap().clear();
    bot.reject_start.store(false, Ordering::SeqCst);
    for (page, thread) in [("B", FIRST_THREAD), ("C", FIRST_THREAD + 1)] {
        let sent = web_watch_tick(&store, &id, page, Some(&bot)).await;
        let result = sent.result_json.unwrap();
        assert_eq!(result["prompt_post"]["status"], "ok", "{result}");
        assert_eq!(result["input_thread_id"], thread.to_string());
        assert_eq!(bot.starts.lock().unwrap().pop().unwrap().channel_id, thread);
        assert_eq!(posted_messages(&mock, thread).len(), 1);
    }
    pool.close().await;
    db.drop().await;
}

async fn attach_start_retry(
    store: &RoutineStore,
    script: &str,
    mode: RoutineExecutionMode,
    schedule: Option<&str>,
) -> (String, chrono::DateTime<Utc>) {
    let mut new = routine(script, "fresh", None);
    new.schedule = schedule.map(str::to_owned);
    let id = store
        .attach_routine_with_choice(
            new,
            Some(&ExecutionDefinition {
                mode,
                runner: RunnerSpec::quickjs(script),
            }),
            3,
            &Default::default(),
            None,
            crate::services::routines::store::RoutineLifecycle {
                one_shot: schedule.is_none(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;
    let due = sqlx::query_scalar(
        "UPDATE routines SET next_due_at=date_trunc('second', NOW()) - interval '2 seconds' WHERE id=$1 RETURNING next_due_at",
    )
    .bind(&id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    (id, due)
}

async fn start_retry_wait(pool: &PgPool, id: &str) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT ROUND(EXTRACT(EPOCH FROM r.next_due_at - rr.finished_at))::bigint
         FROM routines r JOIN routine_runs rr ON rr.routine_id=r.id
         WHERE r.id=$1 ORDER BY rr.started_at DESC LIMIT 1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn attention_notices(pool: &PgPool, id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT content FROM message_outbox WHERE session_key LIKE $1 ORDER BY id")
        .bind(format!("routine:{id}:%"))
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn failed_one_shot_start_backs_off_three_times_then_stops_with_one_notice_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let temp = tempfile::tempdir().unwrap();
    let (loader, script) = input_script(temp.path(), "brief");
    for (mode, pause) in [
        (RoutineExecutionMode::Channel, false),
        (RoutineExecutionMode::Thread, false),
        (RoutineExecutionMode::Thread, true),
    ] {
        let thread = mode == RoutineExecutionMode::Thread;
        let (id, due) = attach_start_retry(&store(&pool), &script, mode, None).await;
        let mock = input_discord(None).await;
        let bot = Arc::new(InputBotHttp::new(mock.http.clone()));
        bot.reject_start.store(true, Ordering::SeqCst);
        let mut waits = Vec::new();
        for attempt in 0..6 {
            let restarted = db.connect_and_migrate().await;
            let current = store(&restarted);
            let logger = RoutineDiscordLogger::new(Arc::new(restarted.clone()), Some(bot.clone()));
            let tick = async || {
                run_due_tick(
                    &current,
                    &loader,
                    Some(bot.as_ref()),
                    Some(&logger),
                    1,
                    pause,
                )
                .await
                .unwrap()
                .0
            };
            let claimed = tick().await;
            assert_eq!(claimed, usize::from(attempt < 4), "attempt {attempt}");
            if claimed == 0 {
                restarted.close().await;
                break;
            }
            let last = current
                .latest_runs(std::slice::from_ref(&id))
                .await
                .unwrap();
            assert_eq!(last[0].status, "failed");
            assert_eq!(
                last[0].result_json.as_ref().unwrap()["reason"],
                "test turn start refused"
            );
            assert_eq!(
                tick().await,
                0,
                "a failed start is not claimed again at once"
            );
            let notices = attention_notices(&restarted, &id).await;
            assert_eq!(notices.len(), usize::from(attempt == 3), "{notices:?}");
            waits.push(start_retry_wait(&restarted, &id).await);
            elapse_start_retry(&restarted, &id).await;
            restarted.close().await;
        }
        assert_eq!(waits, [Some(30), Some(60), Some(120), None]);
        assert_eq!(bot.starts.lock().unwrap().len(), 4);
        let opened = mock
            .requests_for(PARENT)
            .iter()
            .filter(|line| line.contains(&format!("/channels/{PARENT}/threads ")))
            .count();
        assert_eq!(opened, usize::from(thread));
        let room = if thread { FIRST_THREAD } else { PARENT };
        assert_eq!(posted_messages(&mock, room).len(), 1);
        for start in bot.starts.lock().unwrap().iter() {
            assert_eq!(start.channel_id, room);
            assert_eq!(start.origin_id, format!("routine:{id}:once"));
        }
        let runs: Vec<(i32, bool, f64)> = sqlx::query_as(
            "SELECT retry_count, next_retry_at IS NOT NULL, (run_spec->>'scheduled_for')::float8
             FROM routine_runs WHERE routine_id=$1 ORDER BY started_at",
        )
        .bind(&id)
        .fetch_all(&pool)
        .await
        .unwrap();
        let at = due.timestamp() as f64;
        assert_eq!(
            runs,
            [(0, true, at), (1, true, at), (2, true, at), (3, false, at)]
        );
        let ended = store(&pool).get_routine(&id).await.unwrap().unwrap();
        assert_eq!(ended.status, if pause { "paused" } else { "enabled" });
        assert_eq!(ended.next_due_at, None);
        let notices = attention_notices(&pool, &id).await;
        assert!(notices[0].contains("여러 번 다시 해 봤지만 시작하지 못했어요."));
        assert!(notices[0].contains("예약 작업이 멈췄어요."));
    }
    let (id, _) =
        attach_start_retry(&store(&pool), &script, RoutineExecutionMode::Thread, None).await;
    let mock = MockDiscord::start_with(Arc::new(|_, path| {
        path.ends_with("/threads").then(|| {
            (
                403,
                json!({"code": 50013, "message": "Missing Permissions"}),
            )
        })
    }))
    .await;
    let bot = InputBotHttp::new(mock.http.clone());
    let logger = RoutineDiscordLogger::new(Arc::new(pool.clone()), None);
    let (claimed, _) = run_due_tick(&store(&pool), &loader, Some(&bot), Some(&logger), 1, false)
        .await
        .unwrap();
    assert_eq!(claimed, 1);
    assert_eq!(start_retry_wait(&pool, &id).await, None);
    assert_eq!(attention_notices(&pool, &id).await.len(), 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn accepted_routine_answer_failure_is_settled_once_without_restarting_the_work_pg() {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let codex_parent = 6_551_002_u64;
    let agy_parent = 6_551_003_u64;
    sqlx::query("UPDATE agents SET provider_channels=$1 WHERE id='boot-agent'")
        .bind(json!({"codex":codex_parent.to_string(),"antigravity":agy_parent.to_string()}))
        .execute(&pool)
        .await
        .unwrap();
    let routines = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let (loader, script) = input_script(temp.path(), HEAD);
    for (provider, parent, mode, thread, failed) in [
        (
            "claude",
            PARENT,
            RoutineExecutionMode::Channel,
            6_552_010,
            true,
        ),
        (
            "claude",
            PARENT,
            RoutineExecutionMode::Thread,
            6_552_011,
            true,
        ),
        (
            "codex",
            codex_parent,
            RoutineExecutionMode::Channel,
            6_552_012,
            true,
        ),
        (
            "codex",
            codex_parent,
            RoutineExecutionMode::Thread,
            6_552_013,
            true,
        ),
        (
            "antigravity",
            agy_parent,
            RoutineExecutionMode::Channel,
            6_552_014,
            true,
        ),
        (
            "antigravity",
            agy_parent,
            RoutineExecutionMode::Thread,
            6_552_015,
            true,
        ),
        (
            "claude",
            PARENT,
            RoutineExecutionMode::Channel,
            6_552_016,
            false,
        ),
    ] {
        let mut new = routine(&script, "fresh", None);
        new.schedule = Some("@every 1h".into());
        let row = routines
            .attach_routine_with_choice(
                new,
                Some(&ExecutionDefinition {
                    mode,
                    runner: RunnerSpec::quickjs(&script),
                }),
                3,
                &ProviderChoice {
                    provider: Some(provider.into()),
                    model: None,
                },
                None,
                Default::default(),
            )
            .await
            .unwrap();
        let mock = input_discord_at(parent, thread, None, vec![]).await;
        let mut bot = InputBotHttp::new(mock.http.clone());
        bot.route = (provider, parent);
        let (_, outcomes) = run_due_tick(&routines, &loader, Some(&bot), None, 1, true)
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, "succeeded", "{:?}", outcomes[0].error);
        let run = routines.list_runs(&row.id, 1).await.unwrap().pop().unwrap();
        assert_eq!(run.turn_id.as_deref(), Some(TURN_ID));
        let result = run.result_json.as_ref().unwrap();
        assert_eq!(result["answer_state"], "pending");
        let due = routines
            .get_routine(&row.id)
            .await
            .unwrap()
            .unwrap()
            .next_due_at;
        assert!(due.is_some());
        let (channel, origin) = {
            let starts = bot.starts.lock().unwrap();
            assert_eq!(starts.len(), 1);
            (starts[0].channel_id, starts[0].origin_id.clone())
        };
        let expected = if mode == RoutineExecutionMode::Thread {
            thread
        } else {
            parent
        };
        assert_eq!(channel, expected);
        assert_eq!(
            result["answer_tracking"],
            json!({"origin":origin,"agent":"boot-agent",
            "provider":provider,"parent":parent.to_string(),"channel":channel.to_string()})
        );
        assert!(
            !result["answer_tracking"]
                .to_string()
                .contains("SECRET_PROMPT_BODY")
        );
        let confirmed = Utc::now();
        let started = (confirmed - Duration::seconds(1)).to_rfc3339();
        let logical = channel.to_string();
        let origins = [origin.clone()];
        let unrelated = format!("wrong-provider-{}", run.id);
        let actual = format!("actual-answer-{}", run.id);
        let other_provider = if provider == "codex" {
            "claude"
        } else {
            "codex"
        };
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id: &unrelated,
                channel_id: &logical,
                agent_id: Some("boot-agent"),
                provider: other_provider,
                session_key: Some("test-answer-session"),
                started_at: Some(&started),
                consumed_origin_ids: &origins,
                outcome: TerminalOutcome::Failed,
                confirmed_at: confirmed,
            },
        )
        .await
        .unwrap();
        assert_eq!(routines.settle_agent_answers().await.unwrap(), 0);
        assert_eq!(routines.list_runs(&row.id, 1).await.unwrap()[0], run);
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id: &actual,
                channel_id: &logical,
                agent_id: Some("boot-agent"),
                provider,
                session_key: Some("test-answer-session"),
                started_at: Some(&started),
                consumed_origin_ids: &origins,
                outcome: if failed {
                    TerminalOutcome::Failed
                } else {
                    TerminalOutcome::Completed
                },
                confirmed_at: confirmed,
            },
        )
        .await
        .unwrap();
        let restarted = store(&pool);
        assert_eq!(restarted.settle_agent_answers().await.unwrap(), 1);
        let settled = restarted
            .list_runs(&row.id, 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(settled.status, if failed { "failed" } else { "succeeded" });
        assert_eq!(
            settled.error.as_deref(),
            failed.then_some("routine_answer_failed")
        );
        assert_eq!(settled.turn_id.as_deref(), Some(actual.as_str()));
        let result = settled.result_json.as_ref().unwrap();
        assert_eq!(
            result["answer_state"],
            if failed { "failed" } else { "completed" }
        );
        assert_eq!(result["answer_turn_id"], actual);
        assert!(!result.to_string().contains("SECRET_PROMPT_BODY"));
        assert_eq!(settled.retry_count, run.retry_count);
        assert_eq!(settled.next_retry_at, None);
        let closed = settled.attempts.as_array().unwrap().last().unwrap();
        assert_eq!(closed["event"], "closed");
        assert_eq!(closed["outcome"], settled.status);
        if failed {
            assert_eq!(closed["error"], "routine_answer_failed");
        }
        let current = restarted.get_routine(&row.id).await.unwrap().unwrap();
        assert_eq!(current.next_due_at, due);
        assert_eq!(current.status, "enabled");
        assert_eq!(current.checkpoint, Some(json!({"cursor":"advanced"})));
        assert_eq!(restarted.settle_agent_answers().await.unwrap(), 0);
        assert_eq!(restarted.list_runs(&row.id, 1).await.unwrap()[0], settled);
        assert!(
            run_due_tick(&restarted, &loader, Some(&bot), None, 1, true)
                .await
                .unwrap()
                .1
                .is_empty()
        );
        assert_eq!(bot.starts.lock().unwrap().len(), 1);
        assert_eq!(posted_messages(&mock, channel).len(), 1);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_answer_retry_and_prestart_retained_and_oneshot_settle_pg() {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::routines::store::RoutineLifecycle;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let routines = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let (loader, script) = input_script(temp.path(), HEAD);

    for (case, one_shot, retried, before_start, retained, outcome) in [
        (
            "retry-ok",
            false,
            true,
            false,
            false,
            TerminalOutcome::Completed,
        ),
        (
            "retry-cancel",
            false,
            true,
            false,
            false,
            TerminalOutcome::Cancelled,
        ),
        (
            "retry-fail",
            false,
            true,
            false,
            false,
            TerminalOutcome::Failed,
        ),
        (
            "prestart-fail",
            false,
            false,
            true,
            false,
            TerminalOutcome::Failed,
        ),
        (
            "retained-fail",
            false,
            false,
            false,
            true,
            TerminalOutcome::Failed,
        ),
        (
            "oneshot-fail",
            true,
            true,
            false,
            false,
            TerminalOutcome::Failed,
        ),
    ] {
        let mut new = routine(&script, "fresh", None);
        if !one_shot {
            new.schedule = Some("@every 1h".into());
        }
        let row = routines
            .attach_routine_with_choice(
                new,
                Some(&ExecutionDefinition {
                    mode: RoutineExecutionMode::Channel,
                    runner: RunnerSpec::quickjs(&script),
                }),
                3,
                &ProviderChoice {
                    provider: Some("claude".into()),
                    model: None,
                },
                None,
                RoutineLifecycle {
                    one_shot,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mock = input_discord_at(PARENT, 6_553_000, None, vec![]).await;
        let mut bot = InputBotHttp::new(mock.http.clone());
        bot.route = ("claude", PARENT);
        let (_, outcomes) = run_due_tick(&routines, &loader, Some(&bot), None, 1, true)
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1, "{case}");
        assert_eq!(
            outcomes[0].status, "succeeded",
            "{case}: {:?}",
            outcomes[0].error
        );
        let run = routines.list_runs(&row.id, 1).await.unwrap().pop().unwrap();
        let origin = bot.starts.lock().unwrap()[0].origin_id.clone();
        let confirmed = Utc::now();
        let started = (!before_start).then(|| (confirmed - Duration::seconds(1)).to_rfc3339());
        let mut origins = vec![origin.clone()];
        if retried {
            origins.push(format!("{origin}#answer-retry"));
        }
        let actual = format!("answer-{case}-{}", run.id);
        let logical = PARENT.to_string();
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id: &actual,
                channel_id: &logical,
                agent_id: Some("boot-agent"),
                provider: "claude",
                session_key: (!before_start).then_some("test-answer-session"),
                started_at: started.as_deref(),
                consumed_origin_ids: &origins,
                outcome,
                confirmed_at: confirmed,
            },
        )
        .await
        .unwrap();
        if retained {
            sqlx::query(
                "UPDATE turns SET retained_reason = 'start_rejected: fixture' WHERE turn_id = $1",
            )
            .bind(&actual)
            .execute(&pool)
            .await
            .unwrap();
        }
        let restarted = store(&pool);
        assert_eq!(restarted.settle_agent_answers().await.unwrap(), 1, "{case}");
        let settled = restarted
            .list_runs(&row.id, 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
        let failed = outcome == TerminalOutcome::Failed || retained;
        assert_eq!(
            settled.status,
            if failed { "failed" } else { "succeeded" },
            "{case}"
        );
        assert_eq!(
            settled.error.as_deref(),
            failed.then_some("routine_answer_failed"),
            "{case}"
        );
        let result = settled.result_json.as_ref().unwrap();
        let expected_state = if outcome == TerminalOutcome::Cancelled {
            "cancelled"
        } else if retained {
            "retained"
        } else if before_start {
            "prestart_failed"
        } else if failed {
            "failed"
        } else {
            "completed"
        };
        assert_eq!(result["answer_state"], expected_state, "{case}");
        if retried {
            assert_eq!(result["answer_retry_count"], 1, "{case}");
        }
        assert_eq!(settled.retry_count, i32::from(retried), "{case}");
        let attempts = settled.attempts.as_array().unwrap();
        if retried {
            let last = attempts.last().unwrap();
            assert_eq!(last["event"], "answer_retry", "{case} {attempts:?}");
            assert_eq!(last["kind"], "answer_retry", "{case} {attempts:?}");
            let expected = if outcome == TerminalOutcome::Cancelled {
                "cancelled"
            } else {
                settled.status.as_str()
            };
            assert_eq!(last["outcome"], expected, "{case} {attempts:?}");
        }
        let current = restarted.get_routine(&row.id).await.unwrap().unwrap();
        if failed {
            assert_eq!(
                current.last_result.as_deref(),
                Some("routine_answer_failed"),
                "{case}"
            );
        }
        if one_shot {
            assert_eq!(current.status, "paused", "{case}");
            assert_eq!(current.pause_reason.as_deref(), Some("failure"), "{case}");
            assert!(
                restarted
                    .resume_routine(
                        &row.id,
                        Some(Some(Utc::now() + Duration::hours(1))),
                        Default::default(),
                    )
                    .await
                    .unwrap(),
                "{case}"
            );
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn second_start_answers_once_and_recurring_failure_waits_for_the_regular_time_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let temp = tempfile::tempdir().unwrap();
    let (loader, script) = input_script(temp.path(), "brief");
    let logger = crate::services::chat::status::routine_ports::build_routine_discord_logger(
        Arc::new(pool.clone()),
        None,
    );
    for schedule in [None, Some("@every 1h")] {
        for mode in [RoutineExecutionMode::Channel, RoutineExecutionMode::Thread] {
            let room = if mode == RoutineExecutionMode::Thread {
                FIRST_THREAD
            } else {
                PARENT
            };
            let (id, due) = attach_start_retry(&store, &script, mode, schedule).await;
            let mock = input_discord(None).await;
            let bot = InputBotHttp::new(mock.http.clone());
            let tick = async || {
                run_due_tick(&store, &loader, Some(&bot), Some(&logger), 1, true)
                    .await
                    .unwrap()
                    .1
                    .pop()
                    .map(|outcome| outcome.status)
            };
            bot.reject_start.store(true, Ordering::SeqCst);
            assert_eq!(tick().await.as_deref(), Some("failed"));
            assert_eq!(start_retry_wait(&pool, &id).await, Some(30));
            elapse_start_retry(&pool, &id).await;
            bot.reject_start.store(false, Ordering::SeqCst);
            assert_eq!(tick().await.as_deref(), Some("succeeded"));
            assert_eq!(tick().await, None);
            let channels: Vec<u64> = bot
                .starts
                .lock()
                .unwrap()
                .iter()
                .map(|s| s.channel_id)
                .collect();
            assert_eq!(channels, [room, room]);
            assert_eq!(posted_messages(&mock, room).len(), 1);
            assert!(attention_notices(&pool, &id).await.is_empty());
            let next = store.get_routine(&id).await.unwrap().unwrap().next_due_at;
            assert_eq!(next, schedule.map(|_| due + Duration::hours(1)));
            if schedule.is_none() {
                continue;
            }
            elapse_start_retry(&pool, &id).await;
            let regular = store
                .get_routine(&id)
                .await
                .unwrap()
                .unwrap()
                .next_due_at
                .unwrap();
            bot.reject_start.store(true, Ordering::SeqCst);
            for wait in [30, 60, 120] {
                assert_eq!(tick().await.as_deref(), Some("failed"));
                assert_eq!(start_retry_wait(&pool, &id).await, Some(wait));
                elapse_start_retry(&pool, &id).await;
            }
            assert_eq!(tick().await.as_deref(), Some("failed"));
            let ended = store.get_routine(&id).await.unwrap().unwrap();
            assert_eq!(ended.status, "enabled");
            let off = ended.next_due_at.unwrap() - (regular + Duration::hours(1));
            assert!(off.num_milliseconds().abs() < 1000, "{off}");
            let notices = attention_notices(&pool, &id).await;
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert!(notices[0].contains("예약은 켜져 있고 다음 시각에 다시 해요."));
            elapse_start_retry(&pool, &id).await;
            bot.reject_start.store(false, Ordering::SeqCst);
            assert_eq!(tick().await.as_deref(), Some("succeeded"));
            let opened = mock
                .requests_for(PARENT)
                .iter()
                .filter(|line| line.contains(&format!("/channels/{PARENT}/threads ")))
                .count();
            assert_eq!(opened, if room == PARENT { 0 } else { 3 });
        }
    }
    let (id, _) = attach_start_retry(
        &store,
        &script,
        RoutineExecutionMode::Channel,
        Some("@every 20s"),
    )
    .await;
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    bot.reject_start.store(true, Ordering::SeqCst);
    run_due_tick(&store, &loader, Some(&bot), Some(&logger), 1, false)
        .await
        .unwrap();
    assert!(start_retry_wait(&pool, &id).await.unwrap() < 20);
    let waiting: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT next_retry_at FROM routine_runs WHERE routine_id=$1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(waiting, None, "the regular time replaces a later retry");
    sqlx::query("UPDATE routines SET next_due_at=NULL WHERE id=$1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let (id, _) = attach_start_retry(
        &store,
        &script,
        RoutineExecutionMode::Channel,
        Some("@every 1h"),
    )
    .await;
    bot.starts.lock().unwrap().clear();
    run_due_tick(&store, &loader, Some(&bot), None, 1, false)
        .await
        .unwrap();
    elapse_start_retry(&pool, &id).await;
    bot.reject_start.store(false, Ordering::SeqCst);
    bot.interrupt_after_accept.store(true, Ordering::SeqCst);
    tokio::select! {
        _ = bot.accepted.notified() => {}
        outcome = run_due_tick(&store, &loader, Some(&bot), None, 1, false) => panic!("{outcome:?}"),
    }
    let origins: Vec<String> = bot
        .starts
        .lock()
        .unwrap()
        .iter()
        .map(|start| start.origin_id.clone())
        .collect();
    assert_eq!(origins[0], origins[1]);
    bind_run_turn(&pool, &origins[1], "discord:1:3")
        .await
        .unwrap();
    let ai = run_ai_for_turn(&pool, "discord:1:3").await.unwrap();
    assert!(ai.is_some(), "retried turn lost its run AI");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_display_edits_preserve_due_input_and_screen_wait_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    insert_boot_agent(&pool).await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quick.js");
    std::fs::write(
        &path,
        r#"agentdesk.routines.register({
        name: "quick", tick(ctx) {
            if (ctx.routine.name !== "quick") throw new Error("changed input");
            if (ctx.checkpoint && ctx.checkpoint.once) {
                return {action:"agent", prompt:ctx.routine.name};
            }
            if (ctx.routine.agent_id === "boot-agent") {
                return {action:"pause", human_gate:{type:"screen"}};
            }
            return {action:"complete"};
        }
    });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &path).unwrap();
    let rename = || RoutinePatch {
        name: Some("다음 작업".into()),
        description: Some(Some("예약 시각에 작업을 확인해요.".into())),
        ..Default::default()
    };
    let mock = input_discord(None).await;
    let bot = InputBotHttp::new(mock.http.clone());
    for schedule in [Some("20 * * * *"), Some("@every 1h"), None] {
        let mut new = routine("quick.js", "fresh", None);
        new.schedule = schedule.map(str::to_owned);
        new.next_due_at = Some(Utc::now() + Duration::hours(1));
        let row = if schedule.is_none() {
            new.checkpoint = Some(json!({"once": true}));
            new.post_prompt = Some(false);
            let channel = ExecutionDefinition {
                mode: RoutineExecutionMode::Channel,
                runner: RunnerSpec::quickjs("quick.js"),
            };
            store
                .attach_routine_with_choice(
                    new,
                    Some(&channel),
                    3,
                    &ProviderChoice::default(),
                    None,
                    crate::services::routines::store::RoutineLifecycle {
                        one_shot: true,
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
        } else {
            new.agent_id = None;
            store.attach_routine(new).await.unwrap()
        };
        let edited = store
            .patch_routine(&row.id, rename())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edited.next_due_at, row.next_due_at);
        assert_eq!(edited.updated_at, row.updated_at);
        assert!(store.claim_due_runs(1).await.unwrap().is_empty());
        sqlx::query("UPDATE routines SET next_due_at = NOW() - interval '1 second' WHERE id = $1")
            .bind(&row.id)
            .execute(&pool)
            .await
            .unwrap();
        let (count, outcomes) = run_due_tick(&store, &loader, Some(&bot), None, 1, false)
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(outcomes[0].status, "succeeded", "{outcomes:?}");
        assert_eq!(outcomes[0].routine_id, row.id);
        let after = store.get_routine(&row.id).await.unwrap().unwrap();
        if schedule.is_none() {
            assert_eq!(after.pause_reason.as_deref(), Some("completed"));
            assert_eq!(after.next_due_at, None);
            let starts = bot.starts.lock().unwrap();
            assert_eq!(starts.len(), 1);
            assert_eq!(starts[0].prompt, "quick");
            assert_eq!(starts[0].channel_id, PARENT);
        } else {
            assert!(after.next_due_at.is_some_and(|due| due > Utc::now()));
        }
        assert!(
            store.claim_due_runs(1).await.unwrap().is_empty(),
            "{schedule:?}"
        );
    }
    let row = store
        .attach_routine_with_execution(
            routine("quick.js", "fresh", None),
            Some(&thread_definition("quick.js")),
            3,
        )
        .await
        .unwrap();
    let claim = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    let spec = run_spec(&pool, &claim.run_id).await;
    store
        .patch_routine(&row.id, rename())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(spec, run_spec(&pool, &claim.run_id).await);
    let paused = crate::services::routines::execute_claimed_script_run(
        &store, &loader, None, claim, false, None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(paused.status, "paused", "{paused:?}");
    assert_eq!(
        store
            .get_routine(&row.id)
            .await
            .unwrap()
            .unwrap()
            .pause_reason
            .as_deref(),
        Some("screen")
    );
    assert!(
        store
            .patch_routine(&row.id, rename())
            .await
            .unwrap()
            .is_none()
    );
    pool.close().await;
    db.drop().await;
}
