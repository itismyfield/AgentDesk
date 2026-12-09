use super::*;

#[tokio::test]
async fn a_restored_queued_command_opens_the_boot_gate_after_its_turn_ends_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::discord::{inflight, turn_finalizer::native_prepare};
    use serde_json::json;
    use std::io::Write;

    for with_enqueue in [false, true] {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = runtime.path().join("runtime");
        let f = Fixture::at(
            root.join("injected_frames.json"),
            8289004 + u64::from(with_enqueue),
            true,
        );
        let channel = ChannelId::new(f.ticket.channel_id);
        let source = f.ticket.source.as_ref().unwrap();
        let namespace = "native-fixture";
        let frame = &f.input["payload"]["frame"];
        let mut transcript = std::fs::File::create(&source.transcript).unwrap();
        let command = |id, kind, mode| {
            json!({
                "type":"attachment", "uuid":id, "sessionId":"native",
                "attachment":{"type":"queued_command", "prompt":frame,
                              "origin":{"kind":kind}, "commandMode":mode}
            })
        };
        let answer = |id, text| {
            json!({
                "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                           "content":[{"type":"text", "text":text}]}
            })
        };
        let close = json!({"type":"system", "subtype":"turn_duration"});

        f.history.note_native_any_key(namespace, &f.ticket).unwrap();
        b2b_row(&f);
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
            .await
            .unwrap()
            .restore(&shared)
            .await
            .unwrap();
        let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);

        // A background notification with the same body cannot take the restored ticket.
        writeln!(
            transcript,
            "{}",
            command("note", "task-notification", "task-notification")
        )
        .unwrap();
        writeln!(
            transcript,
            "{}\n{close}",
            answer("note-answer", "task done")
        )
        .unwrap();
        capture.poll(&shared).await;
        assert!(!native_prepare::boot_ready(&shared, channel).await);

        if with_enqueue {
            let enqueue = json!({"type":"queue-operation", "operation":"enqueue", "content":frame});
            let dequeue = json!({"type":"queue-operation", "operation":"dequeue"});
            writeln!(transcript, "{enqueue}\n{dequeue}").unwrap();
        }
        writeln!(transcript, "{}", command("own-command", "human", "prompt")).unwrap();
        writeln!(transcript, "{}", answer("own-answer", "the queued answer")).unwrap();
        capture.poll(&shared).await;
        assert_eq!(
            f.history.native_classification_registrations().unwrap()[0].receipts,
            ["own-command"]
        );
        assert!(!native_prepare::boot_ready(&shared, channel).await);

        writeln!(transcript, "{close}").unwrap();
        capture.poll(&shared).await;
        let settled = f.history.native_settlement(namespace, &f.ticket).unwrap();
        let outcome = settled.outcome.expect("the queued command's turn ended");
        assert_eq!(outcome.disposition, Disposition::Executed);
        assert_eq!(
            outcome.extra["native_proof"]["membership_row"],
            "own-command"
        );
        assert!(settled.cleanup_complete);
        assert!(
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).is_none()
        );
        assert!(native_prepare::boot_ready(&shared, channel).await);
        pool.close().await;
        db.drop().await;
    }
}

/// A native completion commits its row's terminal with the origin it consumed, kept through a
/// rewrite of the row, before the cleanup removes the row.
#[tokio::test]
async fn native_completion_commits_the_row_origin_before_removing_it_pg() {
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(dir.path().join("frames.json"), 8289001, true);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.input_origin_ids = vec!["dlg:8289:native".into()];
    inflight::save_inflight_state(&row).unwrap();
    let mut row = inflight::load_inflight_state(&ProviderKind::Claude, row.channel_id).unwrap();
    row.full_response = "streamed".into();
    inflight::save_inflight_state(&row).unwrap();
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor),
        &shared,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let (batch, target) = (b2b_batch(&f), &f.ticket.source.as_ref().unwrap().target);
    let cleanup = prepared
        .admit(&batch, &batch, 0, target, &f.history, &shared)
        .await
        .unwrap();
    assert!(b2b_submit(&shared, cleanup, &f.history).await.unwrap());
    assert!(inflight::load_inflight_state(&ProviderKind::Claude, row.channel_id).is_none());
    let receipt: (Vec<String>, Option<String>) = sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
    )
    .bind(format!("discord:{}:{}", key.channel_id, key.user_msg_id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        receipt,
        (vec!["dlg:8289:native".into()], Some("completed".into()))
    );
    pool.close().await;
    db.drop().await;
}

/// A native completion whose receipt could not commit keeps its row marked through a restart:
/// boot proceeds while PG is still down, and the next boot settles the receipt and the row.
#[tokio::test]
async fn native_receipt_debt_survives_restart_without_holding_boot_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 8289002, true);
    let live = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &live).await;
    let mut row = b2b_row(&f);
    row.input_origin_ids = vec!["dlg:8289:restart".into()];
    inflight::save_inflight_state(&row).unwrap();
    let outage = "CREATE OR REPLACE FUNCTION i8289_down() RETURNS trigger LANGUAGE plpgsql AS
        $$ BEGIN RAISE EXCEPTION 'pg down'; END $$;
        CREATE TRIGGER i8289_down BEFORE INSERT OR UPDATE ON turns
        FOR EACH ROW EXECUTE FUNCTION i8289_down();";
    sqlx::raw_sql(outage).execute(&pool).await.unwrap();
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor),
        &live,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let (batch, target) = (b2b_batch(&f), &f.ticket.source.as_ref().unwrap().target);
    let cleanup = prepared
        .admit(&batch, &batch, 0, target, &f.history, &live)
        .await
        .unwrap();
    assert!(!b2b_submit(&live, cleanup, &f.history).await.unwrap());
    inflight::mark_restart_mode_blocking(
        ProviderKind::Claude,
        crate::domain::lifecycle::InflightRestartMode::DrainRestart,
    )
    .await;
    let on_disk = || inflight::load_inflight_state_read_only(&ProviderKind::Claude, row.channel_id);
    assert!(on_disk().is_some_and(|row| row.terminal_receipt.is_some()));
    for (generation, down) in [(2, true), (3, false)] {
        if !down {
            sqlx::raw_sql("DROP TRIGGER i8289_down ON turns")
                .execute(&pool)
                .await
                .unwrap();
        }
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = generation;
        let plan =
            crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare_off_worker(root.clone(), generation)
                .await
                .unwrap();
        let reaped = inflight::reap_inflight_rows_at_boot_blocking(
            &ProviderKind::Claude,
            Some(pool.clone()),
        )
        .await;
        assert!(reaped.native_preparation_complete());
        plan.restore(&shared).await.unwrap();
        assert_eq!(on_disk().is_some(), down, "boot {generation}");
    }
    let receipt: (Vec<String>, Option<String>) = sqlx::query_as(
        "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
    )
    .bind(format!("discord:{}:{}", key.channel_id, key.user_msg_id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        receipt,
        (vec!["dlg:8289:restart".into()], Some("completed".into()))
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .cleanup_complete
    );
    pool.close().await;
    db.drop().await;
}

/// A native result that lands after shutdown marked its row DrainRestart: once the receipt
/// commits (live, or at boot after PG recovers), the next generation boots and removes the row.
#[tokio::test]
async fn native_result_after_restart_mark_settles_at_next_boot_pg() {
    use crate::services::discord::{inflight, runtime_store::set_process_generation_for_tests};
    for down in [false, true] {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        set_process_generation_for_tests(Some(1));
        let root = runtime.path().join("runtime");
        let f = Fixture::at(root.join("injected_frames.json"), 8289003, true);
        let live = b2b_shared(Some(pool.clone()));
        let (key, actor) = b2b_active(&f, &live).await;
        let mut row = b2b_row(&f);
        row.input_origin_ids = vec!["dlg:8289:marked".into()];
        inflight::save_inflight_state(&row).unwrap();
        let prepared = NativePrepared::capture(
            &f.history,
            "native-fixture",
            f.ticket.clone(),
            key,
            Some(actor),
            &live,
        )
        .await
        .unwrap();
        prepared.any_key(&f.history).unwrap();
        let (batch, target) = (b2b_batch(&f), &f.ticket.source.as_ref().unwrap().target);
        let cleanup = prepared
            .admit(&batch, &batch, 0, target, &f.history, &live)
            .await
            .unwrap();
        inflight::mark_restart_mode_blocking(
            ProviderKind::Claude,
            crate::domain::lifecycle::InflightRestartMode::DrainRestart,
        )
        .await;
        let on_disk =
            || inflight::load_inflight_state_read_only(&ProviderKind::Claude, row.channel_id);
        assert!(on_disk().is_some_and(|row| row.restart_mode.is_some()));
        let outage = "CREATE FUNCTION i8289_down() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RAISE EXCEPTION 'pg down'; END $$;
            CREATE TRIGGER i8289_down BEFORE INSERT OR UPDATE ON turns
            FOR EACH ROW EXECUTE FUNCTION i8289_down();";
        if down {
            sqlx::raw_sql(outage).execute(&pool).await.unwrap();
        }
        assert!(!b2b_submit(&live, cleanup, &f.history).await.unwrap());
        assert!(on_disk().is_some_and(|row| row.terminal_receipt.is_some() == down));
        if down {
            sqlx::raw_sql("DROP TRIGGER i8289_down ON turns")
                .execute(&pool)
                .await
                .unwrap();
        }
        set_process_generation_for_tests(Some(2));
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        let plan = crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
            .await
            .unwrap();
        let reaped = inflight::reap_inflight_rows_at_boot_blocking(
            &ProviderKind::Claude,
            Some(pool.clone()),
        )
        .await;
        assert!(reaped.native_preparation_complete());
        let booted = plan.restore(&shared).await;
        set_process_generation_for_tests(None);
        booted.unwrap();
        assert!(on_disk().is_none(), "down={down}");
        let receipts: Vec<(Vec<String>, Option<String>)> = sqlx::query_as(
            "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
        )
        .bind(format!("discord:{}:{}", key.channel_id, key.user_msg_id))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            receipts,
            vec![(vec!["dlg:8289:marked".into()], Some("completed".into()))]
        );
        assert!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .cleanup_complete
        );
        pool.close().await;
        db.drop().await;
    }
}
