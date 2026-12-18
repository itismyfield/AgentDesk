#![cfg(unix)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use poise::serenity_prelude::ChannelId;
use serde_json::json;

use super::tests::{clear_redrive_test_state, watcher_handle};
use super::{HealthRegistry, redrive_observation, stall_liveness};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::relay_health::DurableFrontierObservation;
use crate::services::discord::{self as discord, inflight};
use crate::services::provider::ProviderKind;

const GRACE_SECS: i64 = stall_liveness::STALL_WATCHDOG_BACKLOG_NO_PROGRESS_GRACE_SECS as i64;

fn stop_tmux_fixture(session: &str) {
    let _ = std::process::Command::new("tmux")
        .args(["kill-session", "-t", session])
        .status();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn redrive_entrypoint_counts_a_durable_zero_frontier_refusal_5986() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let tmp = tempfile::tempdir().expect("temp runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tmp.path(),
    );
    let provider = ProviderKind::Codex;
    let channel_id = ChannelId::new(5_986_030);
    let tmux_session = "AgentDesk-codex-5986-refused-frontier";
    let output_path = tmp.path().join("agentdesk-5986-refused-frontier.jsonl");
    std::fs::File::create(&output_path)
        .expect("create capture fixture")
        .set_len(301_613)
        .expect("size capture fixture");
    let output_path = output_path.to_string_lossy().into_owned();
    stop_tmux_fixture(tmux_session);
    assert!(
        std::process::Command::new("tmux")
            .args(["new-session", "-d", "-s", tmux_session])
            .status()
            .expect("start tmux fixture")
            .success(),
        "production snapshot must observe a live producer tmux session"
    );

    let shared = crate::services::discord::make_shared_data_for_tests();
    let resume_offset = Arc::new(Mutex::new(None));
    let turn_delivered = Arc::new(AtomicBool::new(true));
    shared.tmux_watchers.insert(
        channel_id,
        watcher_handle(
            tmux_session,
            &output_path,
            resume_offset.clone(),
            turn_delivered.clone(),
        ),
    );
    let started_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let mut inflight = InflightTurnState::new(
        provider.clone(),
        channel_id.get(),
        None,
        0,
        5_986_031,
        0,
        "test".to_string(),
        None,
        Some(tmux_session.to_string()),
        Some(output_path.clone()),
        None,
        128,
    );
    inflight.started_at = started_at.clone();
    inflight.updated_at = started_at;
    inflight.last_watcher_relayed_offset = Some(128);
    crate::services::discord::inflight::save_inflight_state(&inflight)
        .expect("seed authoritative relayed row");
    clear_redrive_test_state(&shared, &provider, channel_id, tmux_session);

    let registry = HealthRegistry::new();
    let snapshot = registry
        .snapshot_watcher_state_for_shared(&provider, shared.clone(), channel_id.get())
        .await
        .expect("pre-refusal production snapshot");
    assert_eq!(snapshot.last_relay_offset, 0);
    assert!(matches!(
        snapshot.durable_frontier,
        DurableFrontierObservation::GenerationUnresolved {
            relayed_start: 128,
            ..
        }
    ));
    let base = chrono::Utc::now().timestamp();
    assert!(
        !registry
            .redrive_undelivered_backlog_at(
                &provider,
                shared.clone(),
                channel_id,
                base - GRACE_SECS,
            )
            .await,
        "initial observation only seeds the no-progress grace"
    );
    assert!(
        !registry
            .redrive_undelivered_backlog_at(&provider, shared.clone(), channel_id, base)
            .await,
        "zero in-memory frontier contradicted by the durable row must refuse"
    );
    assert_eq!(
        *resume_offset.lock().unwrap(),
        None,
        "a refused frontier must never be sent to the live watcher"
    );
    assert!(
        turn_delivered.load(Ordering::Acquire),
        "the refusal must not disarm the bridge delivery marker"
    );

    assert_eq!(
        shared
            .redrive_attempt_decision(
                &provider,
                channel_id,
                redrive_observation(&snapshot),
                base + 30,
            )
            .attempt,
        Some(2),
        "the refusal dispatch arm must advance the bounded retry schedule"
    );

    crate::services::discord::inflight::clear_inflight_state(&provider, channel_id.get());
    clear_redrive_test_state(&shared, &provider, channel_id, tmux_session);
    stop_tmux_fixture(tmux_session);
}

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
