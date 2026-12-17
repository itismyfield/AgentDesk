use std::time::Duration;

use poise::serenity_prelude::ChannelId;
use serde_json::json;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::{self as discord, inflight};
use crate::services::provider::ProviderKind;

#[derive(Clone, Copy)]
enum Actor {
    None,
    Silent,
    Closed,
    BlockedAfterEnumeration,
}

async fn row_left_after_watchdog(
    channel_id: u64,
    finished: bool,
    actor: Actor,
    edit: impl FnOnce(&mut inflight::InflightTurnState),
) -> Option<inflight::InflightTurnState> {
    let root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let registry = discord::health::HealthRegistry::new();
    let shared = discord::make_shared_data_for_tests();
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    let channel = ChannelId::new(channel_id);
    let barrier = match actor {
        Actor::None => None,
        Actor::Silent => {
            shared.mailboxes.insert_silent_for_test(channel);
            None
        }
        Actor::Closed => {
            shared.mailboxes.insert_reply_dropping_for_test(channel);
            None
        }
        Actor::BlockedAfterEnumeration => {
            shared.mailbox(channel);
            Some(shared.mailboxes.install_health_barrier_for_test(channel))
        }
    };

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
    edit(&mut row);
    let inflight_root = discord::runtime_store::discord_inflight_root().unwrap();
    let path = inflight::inflight_state_path(&inflight_root, &provider, channel_id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec_pretty(&row).unwrap()).unwrap();

    let pass = discord::health::run_stall_watchdog_pass(&registry, &provider);
    tokio::time::timeout(Duration::from_secs(120), pass)
        .await
        .expect("the pass ends instead of waiting on the mailbox actor");
    drop(barrier);
    shared.mailboxes.remove_fixture_for_test(channel);
    inflight::load_inflight_state(&provider, channel_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_clears_a_finished_turns_orphan_row() {
    let left = row_left_after_watchdog(7_753_290, true, Actor::None, |_| {}).await;
    assert!(left.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_keeps_the_row_of_a_silent_running_turn() {
    let left = row_left_after_watchdog(7_753_300, false, Actor::None, |_| {}).await;
    assert!(left.is_some());
}

#[tokio::test(start_paused = true)]
async fn watchdog_keeps_the_orphan_row_of_an_unreachable_mailbox_actor() {
    for (channel_id, actor) in [
        (7_753_310, Actor::Silent),
        (7_753_320, Actor::Closed),
        (7_753_330, Actor::BlockedAfterEnumeration),
    ] {
        let left = row_left_after_watchdog(channel_id, true, actor, |_| {}).await;
        assert!(left.is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_keeps_a_row_whose_terminal_receipt_is_unsettled() {
    let stamp = inflight::TerminalReceiptStamp {
        outcome: crate::db::turns::TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    let left = row_left_after_watchdog(7_753_340, true, Actor::None, |row| {
        row.terminal_receipt = Some(stamp);
        row.restart_mode = Some(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
        row.rebind_origin = true;
    });
    assert_eq!(left.await.and_then(|row| row.terminal_receipt), Some(stamp));
}
