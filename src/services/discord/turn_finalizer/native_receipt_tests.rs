use super::*;

#[tokio::test]
async fn a_restored_queued_command_opens_the_boot_gate_after_its_turn_ends_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::native_prepare;
    use serde_json::json;
    use std::io::Write;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(8289004);
    let namespace = format!("claude/{}", shared.token_hash);
    let f = Fixture::at_namespace(
        root.join("injected_frames.json"),
        channel.get(),
        channel.get() + 1,
        false,
        json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":"incarnation-1"}),
        &namespace,
    );
    let source = f.ticket.source.as_ref().unwrap();
    let frame = f.input["payload"]["frame"].as_str().unwrap();
    let pasted = format!("<pasted_content id=\"abcd\">\n{frame}\n</pasted_content id=\"abcd\">");
    let answer = |id, text| {
        json!({
            "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                       "content":[{"type":"text", "text":text}]}
        })
    };
    let close = json!({"type":"system", "subtype":"turn_duration"});
    let mut transcript = std::fs::File::create(&source.transcript).unwrap();
    let rows = [
        json!({"type":"attachment", "uuid":"note", "attachment":{
            "type":"queued_command", "prompt":pasted, "commandMode":"task-notification",
            "origin":{"kind":"task-notification"}
        }}),
        answer("note-answer", "task done"),
        close.clone(),
        json!({"type":"queue-operation", "operation":"enqueue", "content":pasted}),
        json!({"type":"queue-operation", "operation":"remove", "content":pasted}),
    ];
    for row in rows {
        writeln!(transcript, "{row}").unwrap();
    }
    f.history
        .note_native_any_key(&namespace, &f.ticket)
        .unwrap();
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
    assert!(!native_prepare::boot_ready(&shared, channel).await);

    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    capture.poll(&shared).await;
    let removal = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    assert_eq!(
        removal.outcome, None,
        "bare remove at EOF must remain unsettled"
    );
    assert!(!native_prepare::boot_ready(&shared, channel).await);

    let command = json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
        "type":"queued_command", "prompt":pasted, "commandMode":"prompt"
    }});
    writeln!(
        transcript,
        "{command}\n{}",
        answer("own-answer", "the queued answer")
    )
    .unwrap();
    capture.poll(&shared).await;
    assert!(
        !native_prepare::boot_ready(&shared, channel).await,
        "an open command still holds boot"
    );
    let registration = &f.history.native_classification_registrations().unwrap()[0];
    assert_eq!(registration.receipts, ["own-command"]);

    writeln!(transcript, "{close}").unwrap();
    capture.poll(&shared).await;
    let settled = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    let outcome = settled.outcome.expect("the queued command's turn ended");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert_eq!(
        outcome.extra["native_proof"]["membership_row"],
        "own-command"
    );
    assert!(settled.cleanup_complete);
    assert!(native_prepare::boot_ready(&shared, channel).await);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_busy_paste_absorbed_after_a_contentless_enqueue_is_delivered_across_restart_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::native_prepare;
    use crate::services::tui_input::human_frame::history::v2::native_delivery::Delivered;
    use serde_json::json;
    use std::io::Write;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(8487004);
    let namespace = format!("claude/{}", shared.token_hash);
    let frames = root.join("injected_frames.json");
    let f = Fixture::at_namespace(
        frames.clone(),
        channel.get(),
        channel.get() + 1,
        false,
        json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":"incarnation-1"}),
        &namespace,
    );
    let source = f.ticket.source.as_ref().unwrap();
    let frame = f.input["payload"]["frame"].as_str().unwrap();
    let pasted = format!("<pasted_content id=\"abcd\">\n{frame}\n</pasted_content id=\"abcd\">");
    let user = |id, text| json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}});
    let answer = |id, text| {
        json!({
            "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                       "content":[{"type":"text", "text":text}]}
        })
    };
    let queue =
        |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
    let close = json!({"type":"system", "subtype":"turn_duration"});
    let mut absorbed = queue("remove");
    absorbed["content"] = json!(pasted);
    absorbed["reason"] = json!("absorbed_mid_turn");
    let mut enqueue = queue("enqueue");
    enqueue["content"] = json!(pasted);
    let slot = [
        queue("enqueue"),
        queue("dequeue"),
        user("slot-turn", "slot turn"),
    ];
    let absorption = [
        enqueue,
        absorbed,
        json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
            "type":"queued_command", "prompt":pasted, "commandMode":"prompt",
            "origin":{"kind":"human"}
        }}),
        answer("own-answer", "the absorbed answer"),
        close,
    ];
    let mut transcript = std::fs::File::create(&source.transcript).unwrap();
    for row in slot {
        writeln!(transcript, "{row}").unwrap();
    }
    f.history
        .note_native_any_key(&namespace, &f.ticket)
        .unwrap();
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
    capture.poll(&shared).await;
    for row in absorption {
        writeln!(transcript, "{row}").unwrap();
    }
    capture.poll(&shared).await;
    let settled = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    let outcome = settled.outcome.expect("the absorbed input's turn ended");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert!(
        Delivered::read(&frames, "claude")
            .unwrap()
            .contains(channel.get(), channel.get() + 1),
        "the delivered message carries the evidence boot custody reads"
    );
    pool.close().await;
    db.drop().await;
}

/// A native completion commits its row's terminal with the origin it consumed, kept through a
/// rewrite of the row, before the cleanup removes the row.
#[tokio::test]
async fn native_completion_commits_the_row_origin_before_removing_it_pg() {
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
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

#[tokio::test]
async fn an_old_receipt_beside_a_not_sent_sibling_does_not_hold_the_next_turn_open_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::native_prepare;
    use crate::services::tui_input::human_frame::history::v2::native::{Episode, Ticket};
    use serde_json::json;
    use std::io::Write;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(9_054_401);
    let namespace = format!("claude/{}", shared.token_hash);
    let frames = root.join("injected_frames.json");
    let target =
        |execution| json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":execution});
    let sibling = Fixture::at_namespace(
        frames.clone(),
        channel.get(),
        channel.get() + 1,
        false,
        target("incarnation-0"),
        &namespace,
    );
    sibling
        .history
        .native_not_sent_blocking(&namespace, &sibling.ticket)
        .unwrap();
    let old = Fixture::at_namespace(
        frames.clone(),
        channel.get(),
        channel.get() + 1,
        false,
        target("incarnation-1"),
        &namespace,
    );
    let source = old.ticket.source.as_ref().unwrap().clone();
    let frame = old.input["payload"]["frame"].as_str().unwrap();
    let pasted = format!("<pasted_content id=\"abcd\">\n{frame}\n</pasted_content id=\"abcd\">");
    let user = |id, text| json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}});
    let answer = |id, text| {
        json!({
            "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                       "content":[{"type":"text", "text":text}]}
        })
    };
    let queue =
        |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
    let close = json!({"type":"system", "subtype":"turn_duration"});
    let mut absorbed = queue("remove");
    absorbed["content"] = json!(pasted);
    absorbed["reason"] = json!("absorbed_mid_turn");
    let mut enqueue = queue("enqueue");
    enqueue["content"] = json!(pasted);
    let mut transcript = std::fs::File::create(&source.transcript).unwrap();
    for row in [
        queue("enqueue"),
        queue("dequeue"),
        user("slot-turn", "slot turn"),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
    old.history
        .note_native_any_key(&namespace, &old.ticket)
        .unwrap();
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
    let mut capture = SupplyCapture::new(&old, &root.join("writer"), true);
    capture.poll(&shared).await;
    for row in [
        enqueue,
        absorbed,
        json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
            "type":"queued_command", "prompt":pasted, "commandMode":"prompt",
            "origin":{"kind":"human"}
        }}),
        answer("own-answer", "the absorbed answer"),
        close.clone(),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }

    let message = 1_430_000_000_009_054_404;
    let body = "새 턴 입력";
    let key = json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
        "attempt":{"nonce":format!("attempt-{message}"),"provider":"claude","target":target("incarnation-1"),
            "source":{"kind":"existing","session_id":"native","transcript":source.transcript,
                "file":source.file,"offset":0}}});
    let input = json!({"identity":key["identity"],"attempt":key["attempt"],
        "original":{"author_id":7},"payload":{"frame":body}});
    old.history.prepare(&namespace, &input).unwrap();
    let ticket = Ticket {
        key: key.clone(),
        channel_id: channel.get(),
        source: Some(old.history.source(&namespace, &key).unwrap()),
        extra: Default::default(),
        owning_episode: Some(Episode {
            user_message_id: message,
            turn_nonce: format!("episode-{message}"),
            generation: 2,
            extra: Default::default(),
        }),
    };
    old.history.prepare_native(&namespace, &ticket).unwrap();
    let next = Fixture {
        history: old.history.clone(),
        ticket,
        input,
    };
    let (turn, actor) = b2b_active(&next, &shared).await;
    assert!(
        crate::services::discord::turn_view_reconciler::note_intake_turn_started_current(
            &shared,
            &Arc::new(poise::serenity_prelude::Http::new("test-token")),
            channel,
            poise::serenity_prelude::MessageId::new(message),
            "native_input_turn_started",
        )
        .await
    );
    b2b_row(&next);
    supply_register_in(&next, &shared, turn, Some(actor.clone()), &namespace).await;
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    for row in [
        user("next-turn", body),
        answer("next-answer", "the next answer"),
        close,
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
    for _ in 0..4 {
        capture.poll(&shared).await;
    }

    let old_settled = old
        .history
        .native_settlement(&namespace, &old.ticket)
        .unwrap();
    let settled = next
        .history
        .native_settlement(&namespace, &next.ticket)
        .unwrap();
    let cancel_token = shared.mailbox(channel).snapshot().await.cancel_token;
    let checks: Vec<u64> = shared
        .turn_view_reconciler
        .ops()
        .iter()
        .filter(|op| op.add && op.emoji == '✅')
        .map(|op| op.target.message_id.get())
        .collect();
    control_next_head(shared.mailbox(channel), channel.get(), runtime.path()).await;
    pool.close().await;
    db.drop().await;
    let old_outcome = old_settled
        .outcome
        .expect("the old receipt beside the NotSent sibling is accepted");
    assert_eq!(old_outcome.disposition, Disposition::Executed);
    assert_eq!(
        old_outcome.extra["native_proof"]["membership_row"],
        "own-command"
    );
    let outcome = settled
        .outcome
        .expect("the next turn completes behind the old receipt");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert!(settled.cleanup_complete);
    assert!(cancel_token.is_none());
    assert_eq!(checks, [message]);
    assert!(events.try_recv().unwrap().queue_is_eligible());
}
