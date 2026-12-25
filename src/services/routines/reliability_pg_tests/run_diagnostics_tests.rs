use super::*;
use crate::services::discord::health::routine_ports::build_routine_discord_logger;
use crate::services::routines::DueTickOptions;
use serde_json::json;

const COMPLETE_SCRIPT: &str = "agentdesk.routines.register({name:'fixture',tick(ctx){return {action:'complete',result:{ok:true}};}});";

fn routine_api_state(
    pool: &PgPool,
    root: &std::path::Path,
    cluster_instance_id: Option<&str>,
) -> crate::server::routes::AppState {
    let mut config = crate::config::Config::default();
    config.routines.enabled = true;
    config.routines.dir = root.into();
    config.routines.additional_dirs.clear();
    config.routines.max_consecutive_failures = 0;
    let broadcast_tx = crate::eventbus::new_broadcast();
    crate::app_state::AppState {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: cluster_instance_id.map(str::to_owned),
    }
}

async fn manual_json(response: axum::response::Response) -> Value {
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 128 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()
}

fn assert_run_start(section: &Value, run_id: &str, entry_path: &str, node: &str) {
    let started = section.as_str().unwrap();
    for field in [
        format!("instance_id: {node}"),
        format!("run_id: {run_id}"),
        format!("entry_path: {entry_path}"),
    ] {
        assert!(
            started.lines().any(|line| line == field.as_str()),
            "missing {field}: {started}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn manual_run_history_records_processing_node_pg() {
    use crate::server::routes::routines::{ListRunsQuery, list_routine_runs, run_routine_now};
    use axum::extract::{Path, Query, State};

    crate::services::discord::outbound::install_engine_ports();
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let definition = new_routine("placement-observe", None, Some("8484999"));
    std::fs::write(
        root.path().join(definition.script_ref.as_deref().unwrap()),
        COMPLETE_SCRIPT,
    )
    .unwrap();
    let routine = store(&pool).attach_routine(definition).await.unwrap();

    let node = "fixture-manual-instance";
    let state = routine_api_state(&pool, root.path(), Some(node));
    let response = run_routine_now(
        State(state.clone()),
        Path(routine.id.clone()),
        Default::default(),
        None,
    )
    .await
    .unwrap();
    let response = manual_json(response).await;
    let axum::Json(history) = list_routine_runs(
        State(state),
        Path(routine.id),
        Query(ListRunsQuery { limit: None }),
    )
    .await
    .unwrap();
    pool.close().await;
    db.drop().await;

    assert_eq!(response["outcome"]["status"], "succeeded");
    let history = serde_json::json!(history);
    let runs = history["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(response["outcome"]["run_id"], run["id"]);
    assert_run_start(
        &run["discord_log_sections"]["started"],
        run["id"].as_str().unwrap(),
        "manual",
        node,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn i8117_attention_survives_expiry_and_concurrent_loggers_pg() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let routine = store
        .attach_routine(new_routine("attention-expiry", None, Some("6551999")))
        .await
        .unwrap();
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    for run in 0..2 {
        let claimed = store.claim_run_now(&routine.id).await.unwrap().unwrap();
        store
            .fail_run(&claimed.run_id, "failure fixture", None, None)
            .await
            .unwrap();
        let outcome = RoutineRunOutcome {
            run_id: claimed.run_id,
            routine_id: routine.id.clone(),
            script_ref: routine.script_ref.clone().unwrap(),
            action: "error".into(),
            status: "failed".into(),
            result_json: None,
            error: Some("failure fixture".into()),
        };
        logger.log_run_outcome(&store, &outcome).await;
        sqlx::query("UPDATE message_outbox SET created_at=NOW()-INTERVAL '10 minutes', dedupe_expires_at=CASE WHEN dedupe_expires_at IS NULL THEN NULL ELSE NOW()-INTERVAL '1 second' END WHERE source='routine-runtime'")
            .execute(&pool).await.unwrap();
        let fresh = build_routine_discord_logger(Arc::new(pool.clone()), None);
        let (left, right) = tokio::join!(
            fresh.log_run_outcome(&store, &outcome),
            logger.log_run_outcome(&store, &outcome)
        );
        assert_eq!(left.status, "ok");
        assert_eq!(right.status, "ok");
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_outbox WHERE source='routine-runtime'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            count,
            run + 1,
            "same run attention survives TTL expiry; a new run gets its own row"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn i8117_loggerless_actions_keep_run_api_diagnostics_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let root = tempfile::tempdir().unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    for (name, body, expected, action_section) in [
        (
            "complete",
            "return {action:'complete',result:{ok:true}}",
            "succeeded",
            true,
        ),
        (
            "skip",
            "return {action:'skip',reason:'fixture'}",
            "skipped",
            true,
        ),
        (
            "pause",
            "return {action:'pause',reason:'fixture'}",
            "paused",
            true,
        ),
        (
            "eval-error",
            "throw new Error('raw-secret-fixture')",
            "failed",
            false,
        ),
    ] {
        let path = root.path().join(format!("{name}.js"));
        std::fs::write(
            &path,
            format!("agentdesk.routines.register({{name:'fixture',tick(ctx){{{body};}}}});"),
        )
        .unwrap();
        let mut routine = new_routine(name, None, None);
        routine.script_ref = Some(loader.load_script(root.path(), &path).unwrap());
        let routine = store.attach_routine(routine).await.unwrap();
        let (_, outcomes) = run_due_tick(&store, &loader, None, None, 1, false)
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, expected);
        let runs = store.list_runs(&routine.id, 10).await.unwrap();
        assert_eq!(runs.len(), 1);
        let sections = &runs[0].discord_log_sections;
        for key in ["started", "js_inputs", "outcome"] {
            assert!(
                sections[key].is_string(),
                "{name}: missing {key}: {sections}"
            );
        }
        assert_eq!(
            sections["js_action"].is_string(),
            action_section,
            "{sections}"
        );
        assert!(
            !serde_json::to_string(&runs)
                .unwrap()
                .contains("raw-secret-fixture")
        );
        assert!(runs[0].discord_message_id.is_none());
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn i8117_failed_paused_notices_are_safe_and_nonturn_pg() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    for status in ["failed", "paused"] {
        let routine = store
            .attach_routine(new_routine(status, None, Some("6551999")))
            .await
            .unwrap();
        let claimed = store.claim_run_now(&routine.id).await.unwrap().unwrap();
        if status == "failed" {
            store
                .fail_run(&claimed.run_id, "raw-error-fixture", None, None)
                .await
                .unwrap();
        } else {
            store
                .pause_after_run(&claimed.run_id, None, None, Some("raw-error-fixture"))
                .await
                .unwrap();
        }
        let outcome = RoutineRunOutcome {
            run_id: claimed.run_id,
            routine_id: routine.id.clone(),
            script_ref: routine.script_ref.clone().unwrap(),
            action: "error".into(),
            status: status.into(),
            result_json: Some(json!({"assistant_message_preview":"raw-preview-fixture"})),
            error: Some("raw-error-fixture".into()),
        };
        logger.log_run_outcome(&store, &outcome).await;
        logger.log_run_outcome(&store, &outcome).await;
        let notices: Vec<(String, Option<String>)> = sqlx::query_as("SELECT content, reason_code FROM message_outbox WHERE source = 'routine-runtime' ORDER BY id")
            .fetch_all(&pool).await.unwrap();
        assert_eq!(
            notices.len(),
            if status == "failed" { 1 } else { 2 },
            "one notice per run"
        );
        let (text, reason) = notices.last().unwrap();
        assert!(text.contains("대시보드의 ‘루틴’ 화면"), "{text}");
        for raw in [
            "raw-error-fixture",
            "raw-preview-fixture",
            "checkpoint-fixture",
            routine.script_ref.as_deref().unwrap(),
        ] {
            assert!(!text.contains(raw), "{text}");
        }
        assert!(
            crate::services::message_outbox::is_non_turn_operational_alert(
                "routine-runtime",
                reason.as_deref()
            )
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn i8117_due_and_manual_store_without_diagnostic_wire_pg() {
    crate::services::discord::outbound::install_engine_ports();
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let app = axum::Router::new().fallback(move || {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            axum::Json(json!({"id":"8117001"}))
        }
    });
    let (base, server) =
        crate::services::discord::test_fixtures::discord_http::serve_recording_rest(app).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    let _api = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_DISCORD_API_BASE_URL",
        std::ffi::OsStr::new(&base),
    );
    let token = crate::runtime_layout::credential_token_path(root.path(), "notify");
    std::fs::create_dir_all(token.parent().unwrap()).unwrap();
    std::fs::write(token, "fixture-token").unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    sqlx::raw_sql("CREATE TABLE diagnostic_updates(run_id text); CREATE FUNCTION capture_diagnostics() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO diagnostic_updates VALUES(NEW.id); RETURN NEW; END $$; CREATE TRIGGER capture_diagnostics AFTER UPDATE OF discord_log_sections ON routine_runs FOR EACH ROW EXECUTE FUNCTION capture_diagnostics();")
        .execute(&pool).await.unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let nested = root.path().join("migrated-launchd");
    std::fs::create_dir(&nested).unwrap();
    let path = nested.join("diagnostics.js");
    std::fs::write(&path, COMPLETE_SCRIPT).unwrap();
    let script = loader.load_script(root.path(), &path).unwrap();
    let logger = build_routine_discord_logger(Arc::new(pool.clone()), None);
    let scheduled_node = "fixture-scheduled-instance";
    for manual in [false, true] {
        let mut definition =
            new_routine(if manual { "manual" } else { "due" }, None, Some("8117999"));
        definition.script_ref = Some(script.clone());
        let routine = store.attach_routine(definition).await.unwrap();
        if manual {
            let state = routine_api_state(&pool, root.path(), None);
            let response = crate::server::routes::routines::run_routine_now(
                axum::extract::State(state),
                axum::extract::Path(routine.id.clone()),
                Default::default(),
                None,
            )
            .await
            .unwrap();
            let response = manual_json(response).await;
            assert_eq!(response["outcome"]["status"], "succeeded");
        } else {
            assert_eq!(
                run_due_tick(
                    &store,
                    &loader,
                    None,
                    Some(&logger),
                    DueTickOptions {
                        max_due_per_tick: 1,
                        instance_id: Some(scheduled_node),
                    },
                    false
                )
                .await
                .unwrap()
                .1
                .len(),
                1
            );
        }
        let runs = store.list_runs(&routine.id, 10).await.unwrap();
        let updates: i64 =
            sqlx::query_scalar("SELECT count(*) FROM diagnostic_updates WHERE run_id=$1")
                .bind(&runs[0].id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(updates, 4, "each diagnostic section is stored once");
        let sections = runs[0].discord_log_sections.as_object().unwrap();
        assert_eq!(sections.len(), 4, "{sections:?}");
        let (entry_path, node) = if manual {
            ("manual", "unknown")
        } else {
            ("scheduled", scheduled_node)
        };
        assert_run_start(&sections["started"], &runs[0].id, entry_path, node);
        assert!(
            runs[0].discord_message_id.is_none(),
            "diagnostics have no Discord message"
        );
        let outbox: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(outbox, 0, "successful diagnostics must enqueue no notice");
    }
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no diagnostic send/edit/resolve HTTP"
    );
    server.abort();
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn i8117_diagnostic_storage_failure_is_sticky_in_run_api_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let root = tempfile::tempdir().unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let path = root.path().join("storage-failure.js");
    std::fs::write(&path, "agentdesk.routines.register({name:'fixture',tick(ctx){return {action:'complete',result:{ok:true}};}});").unwrap();
    let mut definition = new_routine("storage-failure", None, None);
    definition.script_ref = Some(loader.load_script(root.path(), &path).unwrap());
    let routine = store.attach_routine(definition).await.unwrap();
    sqlx::raw_sql("CREATE FUNCTION reject_diagnostics() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.discord_log_sections IS DISTINCT FROM OLD.discord_log_sections THEN RAISE EXCEPTION 'fixture diagnostics unavailable'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_diagnostics BEFORE UPDATE ON routine_runs FOR EACH ROW EXECUTE FUNCTION reject_diagnostics();")
        .execute(&pool).await.unwrap();
    let (_, outcomes) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    let runs = store.list_runs(&routine.id, 10).await.unwrap();
    assert_eq!(runs[0].discord_log_status.as_deref(), Some("failed"));
    assert!(runs[0].discord_log_error.is_some());
    store
        .record_discord_log_result(&runs[0].id, "stored", None)
        .await
        .unwrap();
    assert_eq!(
        store.list_runs(&routine.id, 10).await.unwrap()[0]
            .discord_log_status
            .as_deref(),
        Some("failed")
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_archive_kst_date_boundary_pg() {
    use crate::server::routes::routines::{RoutineRunArchiveQuery, routine_run_archive};
    use axum::extract::{Query, State};
    use chrono::NaiveDate;

    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let late = store
        .attach_routine(new_routine("archive-late", None, None))
        .await
        .unwrap();
    let early = store
        .attach_routine(new_routine("archive-early", None, None))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, status, error, started_at) VALUES
         ('kst-late-ok', $1, 'succeeded', NULL, '2026-12-01T23:55:00+09:00'),
         ('kst-late-fail', $2, 'failed', 'late boom', '2026-12-01T23:55:00+09:00'),
         ('kst-early-int', $1, 'interrupted', NULL, '2026-12-02T00:05:00+09:00'),
         ('kst-early-err', $2, 'error', 'early boom', '2026-12-02T00:05:00+09:00'),
         ('kst-early-pause', $2, 'paused', NULL, '2026-12-02T00:05:30+09:00')",
    )
    .bind(&late.id)
    .bind(&early.id)
    .execute(&pool)
    .await
    .unwrap();
    for statement in [
        "INSERT INTO routines (id, script_ref, name)
         SELECT 'bulk-' || r, 'bulk-' || r || '.js', 'bulk ' || r FROM generate_series(1, 40) r",
        "INSERT INTO routine_runs (id, routine_id, status, started_at)
         SELECT 'bulk-' || r || '-' || n, 'bulk-' || r, 'succeeded',
                TIMESTAMPTZ '2025-01-01T00:00:00Z' + n * INTERVAL '3 hours'
         FROM generate_series(1, 40) r, generate_series(1, 2500) n",
        "ANALYZE routines",
        "ANALYZE routine_runs",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }

    let state = routine_api_state(&pool, root.path(), None);
    let date = |value: &str| NaiveDate::parse_from_str(value, "%Y-%m-%d").unwrap();
    let archive = |from: &str, to: &str, day: Option<&str>| {
        routine_run_archive(
            State(state.clone()),
            Query(RoutineRunArchiveQuery {
                from: date(from),
                to: date(to),
                date: day.map(date),
                limit: None,
            }),
        )
    };
    let axum::Json(body) = archive("2026-11-30", "2026-12-03", Some("2026-12-02"))
        .await
        .unwrap();
    let too_long = archive("2026-11-01", "2026-12-02", None).await;
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN {}",
        crate::services::routines::store::RUNS_STARTED_BETWEEN_SQL
    )))
    .bind(date("2026-12-02").and_hms_opt(0, 0, 0).unwrap().and_utc() - Duration::hours(9))
    .bind(date("2026-12-03").and_hms_opt(0, 0, 0).unwrap().and_utc() - Duration::hours(9))
    .bind(100_i64)
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    db.drop().await;

    let body = serde_json::json!(body);
    let counts: Vec<_> = body["days"]
        .as_array()
        .unwrap()
        .iter()
        .map(|day| {
            (
                day["date"].as_str().unwrap().to_owned(),
                ["total", "succeeded", "failed", "interrupted", "paused"]
                    .map(|key| day[key].as_i64().unwrap()),
            )
        })
        .collect();
    assert_eq!(
        counts,
        [
            ("2026-11-30".to_owned(), [0, 0, 0, 0, 0]),
            ("2026-12-01".to_owned(), [2, 1, 1, 0, 0]),
            ("2026-12-02".to_owned(), [3, 0, 1, 1, 1]),
            ("2026-12-03".to_owned(), [0, 0, 0, 0, 0]),
        ]
    );
    let runs: Vec<_> = body["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| {
            (
                run["id"].as_str().unwrap(),
                run["name"].as_str().unwrap(),
                run["error"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        runs,
        [
            ("kst-early-pause", "archive-early", None),
            ("kst-early-int", "archive-late", None),
            ("kst-early-err", "archive-early", Some("early boom")),
        ]
    );
    assert_eq!(body["timezone"], "Asia/Seoul");
    assert!(too_long.is_err(), "32 KST days must be refused");
    assert!(
        plan.iter()
            .any(|line| line.contains("idx_routine_runs_routine_newest")),
        "{plan:#?}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn check_and_wake_diagnostics_show_only_bounded_safe_output_pg() {
    use crate::services::routines::execution_mode::{
        ExecutionDefinition, RoutineExecutionMode, RunnerSpec,
    };
    use crate::services::routines::store::RoutineLifecycle;
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let secret = format!("fixture-private-value-{}", uuid::Uuid::new_v4());
    crate::utils::redact::register_known_secret(&secret);
    let loader = RoutineScriptLoader::new().unwrap();
    let regular = root.path().join("regular.js");
    std::fs::write(&regular, r#"agentdesk.routines.register({name:"fixture", metadata:{check:{entrypoint:"probe"}}, tick(ctx){return {action:"complete"};}});"#).unwrap();
    let probe = root.path().join("probe");
    std::fs::write(&probe, format!("#!/bin/sh\nprintf 'visible stdout %s' '{secret}'\nprintf 'visible stderr %s' '{secret}' >&2\nexit 3\n")).unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut definition = new_routine("regular", None, None);
    definition.script_ref = Some(loader.load_script(root.path(), &regular).unwrap());
    let regular = store.attach_routine(definition).await.unwrap();

    let (_, outcomes) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].routine_id, regular.id);
    assert_eq!(outcomes[0].status, "succeeded");
    let rows = store.list_runs(&regular.id, 10).await.unwrap();
    let section = rows[0].discord_log_sections["js_inputs"].as_str().unwrap();
    assert!(section.contains("exitCode: 3"));
    assert!(section.contains("stdout: visible stdout ***"));
    assert!(section.contains("stderr: visible stderr ***"));
    assert!(!section.contains(&secret));

    for source in ["hook", "human_gate"] {
        let claim = store.claim_run_now(&regular.id).await.unwrap().unwrap();
        let fake = json!({"source":source,"body":"private payload","stdout":"private payload",
            "stderr":"private payload","exitCode":99});
        crate::services::routines::run_diagnostics::inputs(&store, &claim, 0, 0, None, Some(&fake))
            .await;
        let rows = store.list_runs(&regular.id, 10).await.unwrap();
        let row = rows.iter().find(|row| row.id == claim.run_id).unwrap();
        let section = row.discord_log_sections["js_inputs"].as_str().unwrap();
        assert!(section.contains(&format!("trigger: {source}")));
        assert!(!section.contains("private payload"));
        assert!(!section.contains("exitCode:"));
        store
            .finish_run(&claim.run_id, None, None, None, None)
            .await
            .unwrap();
    }

    let claim = store.claim_run_now(&regular.id).await.unwrap().unwrap();
    let oversized = json!({"source":"check","status":"exited","exitCode":3,
        "stdout":"한".repeat(4096),"stderr":"한".repeat(1024)});
    crate::services::routines::run_diagnostics::inputs(
        &store,
        &claim,
        0,
        0,
        None,
        Some(&oversized),
    )
    .await;
    let rows = store.list_runs(&regular.id, 10).await.unwrap();
    let row = rows.iter().find(|row| row.id == claim.run_id).unwrap();
    let section = row.discord_log_sections["js_inputs"].as_str().unwrap();
    assert!(section.contains("stdout: [truncated output omitted]"));
    assert!(section.contains("stderr: [truncated output omitted]"));
    store
        .finish_run(&claim.run_id, None, None, None, None)
        .await
        .unwrap();

    assert!(store.pause_routine(&regular.id).await.unwrap());
    sqlx::query("INSERT INTO agents (id,name,provider,discord_channel_id) VALUES ('watch-agent','watch agent','claude','6551999')")
        .execute(&pool).await.unwrap();
    let wake = root.path().join("wake.js");
    std::fs::write(&wake, r#"agentdesk.routines.register({metadata:{check:{wake_on_check:true,entrypoint:"probe",prompt:"Inspect."}}});"#).unwrap();
    std::fs::write(&probe, format!("#!/bin/sh\nprintf 'hidden wake stdout'\nprintf 'visible wake stderr %s' '{secret}' >&2\nexit 1\n")).unwrap();
    let script_ref = loader.load_script(root.path(), &wake).unwrap();
    let mut definition = new_routine("wake", Some("watch-agent"), None);
    definition.script_ref = Some(script_ref.clone());
    let wake = store
        .attach_routine_with_choice(
            definition,
            Some(&ExecutionDefinition {
                mode: RoutineExecutionMode::Channel,
                runner: RunnerSpec::quickjs(&script_ref),
            }),
            3,
            &Default::default(),
            None,
            RoutineLifecycle {
                wake_on_check: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (_, outcomes) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].routine_id, wake.id);
    assert_eq!(outcomes[0].status, "skipped");
    let rows = store.list_runs(&wake.id, 10).await.unwrap();
    assert_eq!(rows.len(), 1);
    let result = rows[0].result_json.as_ref().unwrap();
    assert_eq!(result["reason"], "check_not_met");
    assert_eq!(result["exitCode"], 1);
    assert_eq!(result["stderr"], "visible wake stderr ***");
    assert!(result.get("stdout").is_none());
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("hidden wake stdout")
    );
    assert!(!serde_json::to_string(&rows).unwrap().contains(&secret));
    pool.close().await;
    db.drop().await;
}
