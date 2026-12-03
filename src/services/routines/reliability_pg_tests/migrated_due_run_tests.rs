//! #2827: a scheduled run of a migrated-launchd routine whose shell entrypoint is gone is
//! blocked after the claim — its tick never runs, only that routine is paused — while the
//! other due routine in the same tick still runs.
use super::*;

#[tokio::test(flavor = "current_thread")]
async fn i2827_due_tick_blocks_migrated_run_without_entrypoint_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let temp = tempfile::tempdir().unwrap();
    let migrated_dir = temp.path().join("migrated-launchd");
    std::fs::create_dir_all(&migrated_dir).unwrap();
    let migrated_path = migrated_dir.join("missing-entrypoint.js");
    std::fs::write(
        &migrated_path,
        r#"agentdesk.routines.register({
          name: "Missing entrypoint",
          metadata: { migrated_launchd: {
            entrypoint: "scripts/launchd-migrated/missing-entrypoint.sh"
          } },
          tick(ctx) { return { action: "complete", result: { ran: true } }; }
        });"#,
    )
    .unwrap();
    let plain_path = temp.path().join("plain.js");
    std::fs::write(
        &plain_path,
        r#"agentdesk.routines.register({
          name: "Plain",
          tick(ctx) { return { action: "complete", result: { ran: true } }; }
        });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let store = store(&pool);
    let mut migrated = new_routine("missing-entrypoint", None, None);
    migrated.script_ref = loader.load_script(temp.path(), &migrated_path).unwrap();
    assert!(migrated.script_ref.starts_with("migrated-launchd/"));
    let migrated = store.attach_routine(migrated).await.unwrap();
    let mut plain = new_routine("plain", None, None);
    plain.script_ref = loader.load_script(temp.path(), &plain_path).unwrap();
    let plain = store.attach_routine(plain).await.unwrap();

    let dirs = [temp.path().to_path_buf()];
    let outcomes = run_due_tick(&store, &loader, &dirs, None, None, 10, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");

    let blocked = outcomes
        .iter()
        .find(|outcome| outcome.routine_id == migrated.id)
        .expect("migrated outcome");
    assert_eq!(blocked.status, "failed", "{blocked:?}");
    let (status, _, result) = run_row(&pool, &blocked.run_id).await;
    assert_eq!(status, "failed");
    let result = result.expect("blocked result");
    assert_eq!(result["blocked_by"], "migrated_launchd_validation");
    assert!(result.get("ran").is_none(), "tick must not run: {result}");
    let migrated = store.get_routine(&migrated.id).await.unwrap().unwrap();
    assert_eq!(migrated.status, "paused");
    assert_eq!(migrated.pause_reason.as_deref(), Some("migration_invalid"));

    let ran = outcomes
        .iter()
        .find(|outcome| outcome.routine_id == plain.id)
        .expect("plain outcome");
    assert_eq!(ran.status, "succeeded", "{ran:?}");
    let plain = store.get_routine(&plain.id).await.unwrap().unwrap();
    assert_eq!(plain.status, "enabled");

    pool.close().await;
    db.drop().await;
}
