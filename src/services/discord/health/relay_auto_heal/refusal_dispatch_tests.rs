#![cfg(unix)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::tests::{clear_redrive_test_state, watcher_handle};
use super::{HealthRegistry, redrive_observation, stall_liveness};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::relay_health::DurableFrontierObservation;
use crate::services::discord::relay_recovery::tests::orphan_token_finish::queued;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::queue_holds_source;

const GRACE_SECS: i64 = stall_liveness::STALL_WATCHDOG_BACKLOG_NO_PROGRESS_GRACE_SECS as i64;

fn stop_tmux_fixture(session: &str) {
    let _ = std::process::Command::new("tmux")
        .args(["kill-session", "-t", session])
        .status();
}

#[tokio::test(flavor = "current_thread")]
async fn probe_does_not_reattach_retired_body_watcher() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let tmp = tempfile::tempdir().expect("temp runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tmp.path(),
    );
    let registry = HealthRegistry::new();
    let mut dispositions = Vec::new();
    // The last row has no runtime kind or FIFO; only the tmux marker says Codex TUI.
    for (provider, runtime_kind, marker, channel_id) in [
        (
            ProviderKind::Claude,
            Some(RuntimeHandoffKind::ClaudeTui),
            None,
            7_651_220,
        ),
        (
            ProviderKind::Codex,
            Some(RuntimeHandoffKind::CodexTui),
            None,
            7_651_230,
        ),
        (
            ProviderKind::Codex,
            None,
            Some(RuntimeHandoffKind::CodexTui),
            7_651_240,
        ),
    ] {
        let channel = ChannelId::new(channel_id);
        let anchor = MessageId::new(channel_id + 1);
        let next = MessageId::new(channel_id + 2);
        let session = format!(
            "AgentDesk-{}-{channel_id}-{}",
            provider.as_str(),
            std::process::id()
        );
        assert!(
            crate::services::platform::tmux::create_session(&session, None, "sleep 60")
                .expect("start producer")
                .status
                .success()
        );
        if let Some(marker) = marker {
            crate::services::tmux_common::write_tmux_runtime_kind_marker(&session, marker)
                .expect("runtime kind marker");
        }
        let output = tmp.path().join(format!("{channel_id}.jsonl"));
        std::fs::write(&output, [b'x'; 128]).expect("unread capture");
        let output = output.to_string_lossy();
        let shared = discord::make_shared_data_for_tests();
        let token = Arc::new(CancelToken::new());
        assert!(
            discord::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                UserId::new(7),
                anchor
            )
            .await
        );
        let enqueued =
            discord::mailbox_enqueue_intervention(&shared, &provider, channel, queued(next.get()))
                .await;
        assert!(enqueued.enqueued && enqueued.persistence_error.is_none());
        assert!(
            queue_holds_source(&provider, &shared.token_hash, channel, next)
                .expect("persisted waiting source")
        );

        // The watcher already has this frontier pending and cannot accept another nudge.
        let resume = Arc::new(Mutex::new(Some(0)));
        let watcher = watcher_handle(
            &session,
            &output,
            resume.clone(),
            Arc::new(AtomicBool::new(true)),
        );
        shared.tmux_watchers.insert(channel, watcher);
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel_id,
            None,
            1,
            anchor.get(),
            channel_id + 3,
            "legacy turn".into(),
            Some(format!("legacy-{channel_id}")),
            Some(session.clone()),
            Some(output.into_owned()),
            None,
            0,
        );
        row.started_at = (chrono::Local::now() - chrono::Duration::minutes(10))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        row.updated_at = row.started_at.clone();
        row.turn_nonce = token.turn_nonce().map(str::to_string);
        row.runtime_kind = runtime_kind;
        row.set_relay_owner_kind(discord::inflight::RelayOwnerKind::Watcher);
        discord::inflight::save_inflight_state(&row).expect("persist legacy body row");

        let snapshot = registry
            .snapshot_watcher_state_for_shared(&provider, shared.clone(), channel_id)
            .await
            .expect("production backlog snapshot");
        assert_eq!(snapshot.tmux_session_alive, Some(true));
        assert_eq!(snapshot.unread_bytes, Some(128));
        let now = chrono::Utc::now().timestamp();
        assert!(
            !registry
                .redrive_undelivered_backlog_at(
                    &provider,
                    shared.clone(),
                    channel,
                    now - GRACE_SECS
                )
                .await
                .expect("observe initial frontier")
        );
        let applied = registry
            .redrive_undelivered_backlog_at(&provider, shared.clone(), channel, now)
            .await
            .expect("dispatch past backlog grace");
        assert!(
            discord::relay_health::redrive::test_support::attempt(&shared, &provider, channel)
                .is_some(),
            "{provider:?}: the dispatcher must admit the stalled backlog"
        );
        assert_eq!(
            super::retired_body_reattach::test_support::take(channel),
            0,
            "{provider:?}: a TUI body turn must not request ProbeAutoHeal ReattachWatcher"
        );
        // Before D22, the reattach response either counted as applied or cooled the lane down.
        let next_attempt = shared
            .redrive_attempt_decision(&provider, channel, redrive_observation(&snapshot), now + 1)
            .attempt;
        dispositions.push((provider.clone(), applied, next_attempt));
        assert_eq!(*resume.lock().unwrap(), Some(0));
        assert!(
            queue_holds_source(&provider, &shared.token_hash, channel, next)
                .expect("waiting source after probe")
        );

        clear_redrive_test_state(&shared, &provider, channel, &session);
        stop_tmux_fixture(&session);
    }
    assert_eq!(
        dispositions,
        [
            (ProviderKind::Claude, false, Some(1)),
            (ProviderKind::Codex, false, Some(1)),
            (ProviderKind::Codex, false, Some(1))
        ],
        "a refused nudge must leave the first attempt available without requesting automatic reattach"
    );
}

/// A durable zero-frontier refusal must use the production dispatcher.
/// Its counted retry distinguishes refusal from falling through to auto-reattach.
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
            .await
            .expect("seed redrive grace"),
        "initial observation only seeds the no-progress grace"
    );
    assert!(
        !registry
            .redrive_undelivered_backlog_at(&provider, shared.clone(), channel_id, base)
            .await
            .expect("production redrive refusal"),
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
