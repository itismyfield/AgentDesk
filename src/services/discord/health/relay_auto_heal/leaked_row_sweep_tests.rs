use serde_json::json;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::{self as discord, inflight};
use crate::services::provider::ProviderKind;

async fn row_left_after_watchdog(channel_id: u64, finished: bool) -> bool {
    let root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let registry = discord::health::HealthRegistry::new();
    registry
        .register(
            provider.as_str().to_string(),
            discord::make_shared_data_for_tests(),
        )
        .await;

    let mut rollout = format!(
        "{}\n",
        json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": "orphan"}})
    );
    if finished {
        rollout += &format!(
            "{}\n",
            json!({"type": "event_msg", "payload": {"type": "task_complete",
                "turn_id": "orphan", "last_agent_message": "done"}})
        );
    }
    let output = root.path().join(format!("rollout-{channel_id}.jsonl"));
    std::fs::write(&output, &rollout).unwrap();
    let silent = discord::placeholder_sweeper::ABANDON_THRESHOLD_SECS as i64 + 1;
    let last_write = chrono::Local::now() - chrono::Duration::seconds(silent);
    filetime::set_file_mtime(
        &output,
        filetime::FileTime::from_unix_time(last_write.timestamp(), 0),
    )
    .unwrap();

    let mut row = inflight::InflightTurnState::new(
        provider.clone(),
        channel_id,
        None,
        1,
        channel_id + 100,
        channel_id + 101,
        "orphan".to_string(),
        None,
        Some(format!("leaked-row-{channel_id}")),
        Some(output.to_string_lossy().to_string()),
        None,
        rollout.len() as u64,
    );
    row.started_at = last_write.format("%Y-%m-%d %H:%M:%S").to_string();
    row.updated_at = row.started_at.clone();
    row.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    row.set_relay_owner_kind(inflight::RelayOwnerKind::Watcher);
    row.save_generation = 1;
    let inflight_root = discord::runtime_store::discord_inflight_root().unwrap();
    let path = inflight::inflight_state_path(&inflight_root, &provider, channel_id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec_pretty(&row).unwrap()).unwrap();

    discord::health::run_stall_watchdog_pass(&registry, &provider).await;
    path.exists()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_clears_a_finished_turns_orphan_row() {
    assert!(!row_left_after_watchdog(7_753_290, true).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_keeps_the_row_of_a_silent_running_turn() {
    assert!(row_left_after_watchdog(7_753_300, false).await);
}
