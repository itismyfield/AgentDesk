use super::*;
use crate::services::discord::health::routine_ports::build_routine_discord_logger;

#[tokio::test(flavor = "current_thread")]
async fn due_tick_blocks_migrated_run_without_entrypoint_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("migrated-launchd")).unwrap();
    let loader = RoutineScriptLoader::new().unwrap();

    let mut routines = Vec::new();
    for (name, script_ref, metadata) in [
        (
            "missing-entrypoint",
            "migrated-launchd/missing-entrypoint.js",
            r#"metadata: { migrated_launchd: {
                entrypoint: "scripts/launchd-migrated/missing-entrypoint.sh"
            } },"#,
        ),
        ("plain", "plain.js", ""),
    ] {
        let path = root.path().join(script_ref);
        std::fs::write(
            &path,
            format!(
                r#"agentdesk.routines.register({{
                    name: "{name}",
                    {metadata}
                    tick() {{ return {{ action: "complete", result: {{ ran: true }} }}; }}
                }});"#
            ),
        )
        .unwrap();
        let mut definition = new_routine(name, None, None);
        definition.script_ref = loader.load_script(root.path(), &path).unwrap();
        assert_eq!(definition.script_ref, script_ref);
        routines.push(store.attach_routine(definition).await.unwrap());
    }

    let outcomes = run_due_tick(&store, &loader, &[root.path().into()], None, None, 2, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");

    let migrated = store.get_routine(&routines[0].id).await.unwrap().unwrap();
    assert_eq!(migrated.status, "paused");
    assert_eq!(migrated.pause_reason.as_deref(), Some("migration_invalid"));
    let runs = store.list_runs(&migrated.id, 2).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "failed");
    let result = runs[0].result_json.as_ref().unwrap();
    assert_eq!(result["blocked_by"], "migrated_launchd_validation");
    assert!(result.get("ran").is_none(), "{result}");

    let plain = store.get_routine(&routines[1].id).await.unwrap().unwrap();
    assert_eq!(plain.status, "enabled");
    let runs = store.list_runs(&plain.id, 2).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "succeeded");
    assert_eq!(runs[0].result_json.as_ref().unwrap()["ran"], true);

    pool.close().await;
    db.drop().await;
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
            script_ref: routine.script_ref.clone(),
            action: "error".into(),
            status: "failed".into(),
            result_json: None,
            error: Some("failure fixture".into()),
            fresh_context_guaranteed: false,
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
async fn i8117_diagnostic_storage_failure_is_sticky_in_run_api_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let root = tempfile::tempdir().unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let path = root.path().join("storage-failure.js");
    std::fs::write(&path, "agentdesk.routines.register({name:'fixture',tick(ctx){return {action:'complete',result:{ok:true}};}});").unwrap();
    let mut definition = new_routine("storage-failure", None, None);
    definition.script_ref = loader.load_script(root.path(), &path).unwrap();
    let routine = store.attach_routine(definition).await.unwrap();
    sqlx::raw_sql("CREATE FUNCTION reject_diagnostics() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.discord_log_sections IS DISTINCT FROM OLD.discord_log_sections THEN RAISE EXCEPTION 'fixture diagnostics unavailable'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_diagnostics BEFORE UPDATE ON routine_runs FOR EACH ROW EXECUTE FUNCTION reject_diagnostics();")
        .execute(&pool).await.unwrap();
    let outcomes = run_due_tick(&store, &loader, &[root.path().into()], None, None, 1, false)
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
