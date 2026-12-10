//! A paused turn attach on a Herdr pane skips the tmux wait and commits only under the
//! reconcile's admission; a withheld attach leaves the inflight row and the registry as they were.

use super::cold_start_retry_tests::RetryTestGuard;
use super::*;
use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};

fn http() -> Arc<serenity::Http> {
    Arc::new(serenity::Http::new("Bot test-token"))
}

// The turn-start attach on a pane only its sessions row puts on Herdr, never admitted, sets no
// owner, saves nothing and schedules no tmux retry; a legacy row still defers to tmux as before.
#[tokio::test]
async fn a_withheld_paused_attach_leaves_the_row_registry_and_retries_untouched_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _retry = RetryTestGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let root = crate::services::discord::inflight::inflight_runtime_root().unwrap();
    // (row, channel, attach result, tmux retries scheduled)
    let cases = [
        (Stored::Hosted, 534_031, false, 0),
        (Stored::Legacy, 534_032, true, 1),
    ];
    for (stored, channel, attached, retries) in cases {
        let name = format!("AgentDesk-claude-p8c6-{channel}");
        let output = format!("/tmp/{name}.jsonl");
        seed(&pool, &channel_key(&shared, &name), &name, channel, stored).await;
        let (claude, tmux) = (ProviderKind::Claude, Some(name.clone()));
        let (text, out) = ("p8".to_string(), Some(output.clone()));
        let mut row = InflightTurnState::new(
            claude.clone(),
            channel,
            None,
            1,
            2,
            3,
            text,
            None,
            tmux,
            out,
            None,
            0,
        );
        row.watcher_owner_channel_id = None;
        crate::services::discord::inflight::save_inflight_state_create_new(&row).unwrap();
        let path = crate::services::discord::inflight::inflight_state_path(&root, &claude, channel);
        let before = std::fs::read(&path).unwrap();
        let channel_id = serenity::ChannelId::new(channel);
        let owner = attach_paused_turn_watcher_for_inflight(
            &shared,
            http(),
            &claude,
            channel_id,
            Some(name.clone()),
            Some(output),
            0,
            "turn_start_message",
            None,
            &mut row,
        )
        .await;
        let pending = pending_paused_watcher_attach_count_for_tests();
        clear_pending_paused_watcher_attaches_for_tests();
        assert_eq!(
            owner,
            attached.then_some(channel_id),
            "{stored:?}: attach result"
        );
        let recorded = attached.then_some(channel);
        assert_eq!(
            row.watcher_owner_channel_id, recorded,
            "{stored:?}: owner setter"
        );
        let kept = std::fs::read(&path).unwrap() == before;
        assert!(
            attached || kept,
            "{stored:?}: a withheld attach saves nothing"
        );
        assert_eq!(pending, retries, "{stored:?}: tmux retries scheduled");
        assert!(
            !shared.tmux_watchers.contains_key(&channel_id),
            "{stored:?}"
        );
    }
    pool.close().await;
    db.drop().await;
}

// An intake turn whose body tui_o gives to O makes no legacy watcher or cold retry, pauses a
// live same-session watcher and keeps the input row; a headless turn keeps its paused handoff.
#[tokio::test]
async fn intake_on_an_o_body_makes_no_legacy_watcher_and_keeps_the_input_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use std::sync::atomic::Ordering::Relaxed;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _retry = RetryTestGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let root = crate::services::discord::inflight::inflight_runtime_root().unwrap();
    let (c_live, c_cold, c_held, c_headless, parent) =
        (765_101, 765_102, 765_103, 765_104, 765_190);
    let (c_other, restored) = (765_105, 765_191);
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[
        (c_live, ClaudeTui),
        (c_cold, CodexTui),
        (c_held, CodexTui),
        (c_headless, ClaudeTui),
        (c_other, CodexTui),
    ]);
    // (channel, provider, kind, pane live, live watcher owner, intake?, expected owner)
    let cases = [
        (
            c_live,
            ProviderKind::Claude,
            ClaudeTui,
            true,
            None,
            true,
            c_live,
        ),
        (
            c_cold,
            ProviderKind::Codex,
            CodexTui,
            false,
            None,
            true,
            c_cold,
        ),
        (
            c_held,
            ProviderKind::Codex,
            CodexTui,
            true,
            Some(parent),
            true,
            parent,
        ),
        (
            c_headless,
            ProviderKind::Claude,
            ClaudeTui,
            true,
            Some(c_headless),
            false,
            c_headless,
        ),
    ];
    for (channel, provider, kind, live, existing, intake, expected) in cases {
        let name = format!("AgentDesk-{}-d12-{channel}", provider.as_str());
        let output = format!("/tmp/{name}.jsonl");
        seed(
            &pool,
            &channel_key(&shared, &name),
            &name,
            channel,
            Stored::Legacy,
        )
        .await;
        let live_names = [name.as_str()];
        set_test_paused_watcher_tmux_live_override(Some(&live_names[..usize::from(live)]));
        let held = existing.map(|owner| {
            let handle = super::cold_start_retry_tests::test_watcher_handle(&name, &output, false);
            let flags = (handle.paused.clone(), handle.pause_epoch.clone());
            let owner = serenity::ChannelId::new(owner);
            let claim = crate::services::discord::tmux::claim_or_reuse_watcher(
                &shared.tmux_watchers,
                owner,
                handle,
                &provider,
                "d12_live_run",
            );
            assert!(claim.should_spawn(), "{channel}: fixture watcher installed");
            flags
        });
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            1,
            2,
            3,
            "d12 input".to_string(),
            None,
            Some(name.clone()),
            Some(output.clone()),
            None,
            0,
        );
        row.runtime_kind = Some(kind);
        crate::services::discord::inflight::save_inflight_state_create_new(&row).unwrap();
        let channel_id = serenity::ChannelId::new(channel);
        let args = (Some(name.clone()), Some(output.clone()));
        let owner = if intake {
            attach_intake_turn_watcher(&shared, channel_id, Some(name.as_str()), true, &mut row)
        } else {
            attach_paused_turn_watcher_for_inflight(
                &shared,
                http(),
                &provider,
                channel_id,
                args.0,
                args.1,
                0,
                "turn_start_headless",
                None,
                &mut row,
            )
            .await
        };
        let pending = pending_paused_watcher_attach_count_for_tests();
        clear_pending_paused_watcher_attaches_for_tests();
        let expected = serenity::ChannelId::new(expected);
        assert_eq!(owner, Some(expected), "{channel}: owner");
        assert_eq!(
            row.watcher_owner_channel_id,
            Some(expected.get()),
            "{channel}"
        );
        assert_eq!(pending, 0, "{channel}: no cold retry scheduled");
        assert_eq!(
            shared.tmux_watchers.len(),
            usize::from(held.is_some()),
            "{channel}: no new watcher"
        );
        if let Some((paused, epoch)) = held {
            let watcher = shared
                .tmux_watchers
                .get(&expected)
                .expect("live watcher kept");
            assert!(
                Arc::ptr_eq(&watcher.paused, &paused),
                "{channel}: same watcher"
            );
            assert!(paused.load(Relaxed), "{channel}: paused for the turn");
            assert_eq!(epoch.load(Relaxed), 1, "{channel}: one pause window");
            drop(watcher);
            shared.tmux_watchers.remove(&expected);
        }
        let path =
            crate::services::discord::inflight::inflight_state_path(&root, &provider, channel);
        let kept: InflightTurnState =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            (kept.user_msg_id, kept.user_text.as_str()),
            (2, "d12 input"),
            "{channel}: input"
        );
    }
    // A restored owner that now runs another session's live watcher is not paused for this run.
    let (name, other) = ("AgentDesk-codex-d12-restored", "AgentDesk-codex-d12-other");
    let output = format!("/tmp/{name}.jsonl");
    seed(
        &pool,
        &channel_key(&shared, name),
        name,
        c_other,
        Stored::Legacy,
    )
    .await;
    set_test_paused_watcher_tmux_live_override(Some(&[name, other]));
    shared
        .tmux_watchers
        .restore_owner_channel_for_tmux_session(name, serenity::ChannelId::new(restored));
    let handle = super::cold_start_retry_tests::test_watcher_handle(other, "/tmp/o.jsonl", false);
    let (paused, epoch) = (handle.paused.clone(), handle.pause_epoch.clone());
    let claim = crate::services::discord::tmux::claim_or_reuse_watcher(
        &shared.tmux_watchers,
        serenity::ChannelId::new(restored),
        handle,
        &ProviderKind::Codex,
        "d12_other_run",
    );
    assert!(claim.should_spawn(), "other-session watcher installed");
    let mut row = InflightTurnState::new(
        ProviderKind::Codex,
        c_other,
        None,
        1,
        2,
        3,
        "d12 input".to_string(),
        None,
        Some(name.to_string()),
        Some(output.clone()),
        None,
        0,
    );
    row.runtime_kind = Some(CodexTui);
    crate::services::discord::inflight::save_inflight_state_create_new(&row).unwrap();
    let owner = attach_intake_turn_watcher(
        &shared,
        serenity::ChannelId::new(c_other),
        Some(name),
        true,
        &mut row,
    );
    clear_pending_paused_watcher_attaches_for_tests();
    assert_eq!(owner, Some(serenity::ChannelId::new(c_other)));
    assert_eq!(row.watcher_owner_channel_id, Some(c_other));
    assert!(!paused.load(Relaxed), "other session's watcher not paused");
    assert_eq!(epoch.load(Relaxed), 0, "other session's epoch untouched");
    pool.close().await;
    db.drop().await;
}
