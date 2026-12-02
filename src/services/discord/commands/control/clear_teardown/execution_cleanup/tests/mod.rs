use super::*;
use crate::services::cluster::intake_router_hook::owner_record::cleanup::tests::Fixture;
use crate::services::tui_o::cutover;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use serde_json::json;

pub(crate) fn native(channel: u64) -> serde_json::Value {
    native_for(channel, "claude")
}
fn native_for(channel: u64, provider: &str) -> serde_json::Value {
    let owner = format!("cleanup-fixture-{channel}");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let root = crate::services::tmux_common::current_tmux_owner_marker();
    PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: provider.into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: owner.clone(),
        channel_id: Some(channel),
        owner_runtime_root: root.clone(),
        host: Some("mac-a".into()),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    let marker = crate::services::tmux_common::session_temp_path(&owner, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    json!({"host":"tmux","endpoint":"mac-a","owner":owner,"root":root,"execution_nonce":nonce})
}

#[cfg(unix)]
#[tokio::test]
async fn owner_cleanup_completed_inflight_restart_archives_exact_source_before_fresh_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_completed_inflight_restart_archives_exact_source_before_fresh_pg"
    )) {
        return;
    }
    use crate::services::provider_teardown::test_support::FakeTmux;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 73369308;
    let binding = native(channel);
    let owner = binding["owner"].as_str().unwrap();
    let fx = Fixture::with_native(channel, Some(binding.clone())).await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let fake = FakeTmux::install(owner);
    fake.mark_missing();
    let receipt:i64=sqlx::query_scalar("SELECT r.id FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id WHERE d.channel_id=$1 AND d.owner_generation=0 ORDER BY d.id LIMIT 1").bind(channel.to_string()).fetch_one(&fx.pool).await.unwrap();
    let text: String = sqlx::query_scalar("SELECT user_text FROM intake_outbox WHERE id=$1")
        .bind(receipt)
        .fetch_one(&fx.pool)
        .await
        .unwrap();
    let mut state = discord::inflight::InflightTurnState::new(
        crate::services::provider::ProviderKind::Claude,
        channel,
        Some("completed-source".into()),
        100,
        90100,
        9001,
        text,
        None,
        Some(owner.into()),
        None,
        None,
        0,
    );
    state.replay_receipt_id = Some(receipt);
    state.terminal_delivery_committed = true;
    let root = discord::inflight::inflight_runtime_root().unwrap();
    let path = discord::inflight::inflight_state_path(&root, &shared.provider, channel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = serde_json::to_vec_pretty(&state).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let row = cleanup::claim(&fx.pool, &fx.row().await)
        .await
        .unwrap()
        .unwrap();
    let transcript = root.join("completed-large.jsonl");
    let mut large = String::new();
    for index in 0..2500 {
        large.push_str(&json!({"type":"assistant","uuid":format!("large-{index}"),"apiBlockIndex":0,
            "message":{"id":format!("large-{index}"),"content":[{"type":"text","text":"x".repeat(512)}]}}).to_string());
        large.push('\n');
    }
    std::fs::write(
        &transcript,
        format!("{large}{{\"type\":\"result\",\"subtype\":\"success\"}}\n"),
    )
    .unwrap();
    let source = crate::services::tui_o::shadow::binding_reader::source_id_for(
        "completed-source",
        &transcript,
    )
    .unwrap();
    let mut observed = state.clone();
    observed.terminal_delivery_committed = false;
    observed.session_id = Some("completed-source".into());
    observed.output_path = Some(transcript.to_string_lossy().into());
    observed.turn_start_offset = Some(0);
    observed.tui_terminal_source_file_identity = Some((source.dev, source.ino));
    observed.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    std::fs::write(&path, serde_json::to_vec(&observed).unwrap()).unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    sqlx::query("UPDATE intake_session_owners SET status='superseded' WHERE id=$1")
        .bind(row.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    crate::db::replay_disposition::write::withhold_owner_loss_on_tx(&mut tx, receipt)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fake.mark_present();
    assert_eq!(native_completed(&shared, &observed), Ok(true));
    let completed = inflight_ready(&shared, &row).await;
    assert!(
        completed.is_ok(),
        "a fenced completed large turn must escape Busy: {completed:?}"
    );
    std::fs::write(&transcript, &large).unwrap();
    assert!(
        matches!(inflight_ready(&shared, &row).await, Err(Response::Busy)),
        "no strict completion still retains the old turn"
    );
    fake.mark_missing();
    sqlx::query("UPDATE intake_session_owners SET status='active' WHERE id=$1")
        .bind(row.id)
        .execute(&fx.pool)
        .await
        .unwrap();
    state.terminal_delivery_committed = false;
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(
        run(&shared, &row).await,
        Response::Busy,
        "uncommitted live generation is retained"
    );
    state.terminal_delivery_committed = true;
    state.replay_receipt_id = None;
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(
        run(&shared, &row).await,
        Response::NeedsOperator,
        "old format cannot fabricate receipt authority"
    );
    state.replay_receipt_id = Some(receipt);
    let mut protected = serde_json::to_value(&state).unwrap();
    protected["herdr_before_start_stop"] = json!({"unknown":"receipt"});
    std::fs::write(&path, serde_json::to_vec(&protected).unwrap()).unwrap();
    assert_eq!(
        archive_completed(&shared, &row).await,
        Response::Retry,
        "existing before-start receipt protection must survive cleanup"
    );
    let selected = std::env::var("ADK_PCD_ARCHIVE_CASE").ok();
    let mut exercised = 0;
    for fault in ["generation", "malformed", "eio"] {
        if selected.as_deref().is_some_and(|chosen| chosen != fault) {
            continue;
        }
        exercised += 1;
        std::fs::write(&path, &bytes).unwrap();
        let mut barrier = fx.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE intake_outbox IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *barrier)
            .await
            .unwrap();
        let task_shared = shared.clone();
        let task_row = row.clone();
        let archived =
            tokio::spawn(async move { archive_completed(&task_shared, &task_row).await });
        tokio::time::timeout(std::time::Duration::from_secs(5),async {
        loop {
            let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE wait_event_type='Lock' AND query LIKE 'SELECT r.replay_disposition%')").fetch_one(&fx.pool).await.unwrap();
            if blocked {break}
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("archive must load the original snapshot before its PG authority read");
        state.save_generation += 1;
        let updated = match fault {
            "malformed" => b"{not valid json".to_vec(),
            "eio" => bytes.clone(),
            _ => serde_json::to_vec(&state).unwrap(),
        };
        let _read_error =
            (fault == "eio").then(|| discord::inflight::inject_archive_read_error(&path));
        std::fs::write(&path, &updated).unwrap();
        barrier.rollback().await.unwrap();
        assert_eq!(
            archived.await.unwrap(),
            Response::Retry,
            "a changed or unreadable final snapshot must make archive a no-op"
        );
        assert_eq!(std::fs::read(&path).unwrap(), updated);
        assert!(!root.join("archive").exists());
    }
    assert!(exercised > 0);
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        run(&shared, &row).await,
        Response::Ended,
        "a completed source left by a restart is not a live Busy turn"
    );
    assert!(
        cleanup::respond(&fx.pool, &row, Response::Ended)
            .await
            .unwrap()
    );
    assert!(cleanup::advance(&fx.pool, row.id).await.unwrap());
    assert!(
        !path.exists(),
        "the old sidecar cannot block the next fresh generation"
    );
    let archives: Vec<_> = std::fs::read_dir(root.join("archive"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(archives.len(), 1);
    assert_eq!(
        std::fs::read(&archives[0]).unwrap(),
        bytes,
        "raw source data is retained, never cleared or rewritten"
    );
    assert!(
        !fake
            .take_calls()
            .iter()
            .any(|line| line.starts_with("kill-session"))
    );
    fx.pool.close().await;
}

