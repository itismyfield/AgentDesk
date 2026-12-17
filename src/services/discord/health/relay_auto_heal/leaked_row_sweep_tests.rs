use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use poise::serenity_prelude::ChannelId;
use serde_json::json;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::queue_io::cancel_backstop_test_support as support;
use crate::services::discord::{self as discord, inflight};
use crate::services::provider::ProviderKind;
use crate::test_support::wait::WAIT_CAP;

struct WakeHook(ChannelId);

impl Drop for WakeHook {
    fn drop(&mut self) {
        support::set_owner_wake_for_tests(self.0, None);
    }
}

async fn orphan_after_watchdog(channel_id: u64, finished: bool) -> (bool, bool) {
    let root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let channel = ChannelId::new(channel_id);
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

    let woken = Arc::new(AtomicBool::new(false));
    let seen = woken.clone();
    support::set_owner_wake_for_tests(
        channel,
        Some(Arc::new(move || seen.store(true, Ordering::SeqCst))),
    );
    let _unhook = WakeHook(channel);
    let kickoff = support::KickoffCompletion::install(channel);
    discord::health::run_stall_watchdog_pass(&registry, &provider).await;
    kickoff.processed(0, WAIT_CAP).await;
    (path.exists(), woken.load(Ordering::SeqCst))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_frees_the_queue_behind_a_finished_turns_orphan_row() {
    assert_eq!(orphan_after_watchdog(7_753_290, true).await, (false, true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_keeps_the_row_of_a_silent_running_turn() {
    assert_eq!(orphan_after_watchdog(7_753_300, false).await, (true, false));
}
