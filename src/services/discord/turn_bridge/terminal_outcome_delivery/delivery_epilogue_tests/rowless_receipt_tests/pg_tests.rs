//! PostgreSQL-backed terminal obligation and cancellation witnesses.

use super::*;

#[tokio::test]
async fn exact_receipt_rowless_terminal_custody_ack_survives_dispatch_failure_5521() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "receipt_cleanup_retry",
        "custody transport ack survives dispatch failure",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(pool.clone());
    let dispatch_id = "receipt-custody-cancel-5521";
    crate::dispatch::test_support::seed_pg_dispatch(&pool, dispatch_id, "custody cancel").await;
    let (mut ctx, mut state, _) = receipt_parts(&driver, ProviderKind::Codex);
    state.inflight_state.runtime_kind = Some(RuntimeHandoffKind::ProcessBackend);
    ctx.cancelled = true;
    ctx.codex_tui_terminal_range = None;
    state.dispatch_id = Some(dispatch_id.into());
    let mut successor = state.inflight_state.clone();
    successor.turn_nonce = Some("successor".into());
    inflight::save_inflight_state(&successor).unwrap();
    let output = run(ctx, state).await;
    run_postlude(&driver, output, false, true).await;
    sqlx::query("ALTER TABLE task_dispatches RENAME TO custody_dispatches_unavailable")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(drain_custody(&driver).await.unwrap(), 0);
    let records = custody_records(&driver);
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0]["payload"]["delivery_receipts"][0],
        DRIVER_FALLBACK_ANCHOR_MSG_ID
    );
    assert_eq!(driver.completed_publications(), 1);
    assert_eq!(drain_custody(&driver).await.unwrap(), 0);
    assert_eq!(
        driver.completed_publications(),
        1,
        "cleanup retry must not POST again"
    );
    sqlx::query("ALTER TABLE custody_dispatches_unavailable RENAME TO task_dispatches")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(drain_custody(&driver).await.unwrap(), 1);
    assert_eq!(driver.completed_publications(), 1);
    let status: String = sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id=$1")
        .bind(dispatch_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "cancelled");
    let fresh =
        inflight::load_inflight_state_read_only(&ProviderKind::Codex, DRIVER_CHANNEL_ID).unwrap();
    assert_eq!(fresh.turn_nonce, successor.turn_nonce);
    assert!(
        driver
            .observations()
            .iter()
            .all(|o| o.call == DriverCall::Send)
    );
    pool.close().await;
    db.drop().await;
}
