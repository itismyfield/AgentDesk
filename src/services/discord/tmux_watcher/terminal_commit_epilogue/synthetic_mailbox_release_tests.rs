//! #5704: a TUI-direct synthetic turn claimed while the watcher waits on the
//! terminal relay ack is invisible to the pre-relay snapshot. The terminal commit
//! that clears its row must release its exact mailbox episode in the same pass.
use crate::services::discord::tmux::tmux_watcher::TuiCompletionGateOutcome;
use crate::services::discord::tmux::tmux_watcher::commit_decisions::mark_watcher_terminal_delivery_committed;
use crate::services::discord::tmux::tmux_watcher::terminal_commit_epilogue::*;
use crate::services::discord::tmux::tmux_watcher::turn_identity::{
    committed_anchor_cleanup_is_stale_for_newer_turn, committed_completion_is_stale_for_newer_turn,
};
use crate::services::discord::tmux::{HostSnapshot, WatchHost};
use crate::services::discord::{InflightTurnState, SharedData, TmuxRelayCoord};
use crate::services::provider::ProviderKind;
use crate::services::tui_prompt_dedupe::{
    ExternalInputRelayLease, ExternalInputRelayOwner, TuiRuntimeBinding,
};
use poise::serenity_prelude as serenity;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const WATCHER_SESSION: &str = "synthetic-mailbox-release-5704";

#[derive(Clone, Copy, PartialEq, Eq)]
enum LateRow {
    /// The row is this committed range's turn (the live 07:30:32 shape).
    InRange,
    NativeHeld,
    LegacyAfterNative,
    /// The row belongs to another tmux session than the committing watcher.
    OtherSession,
    /// The row starts after this committed range (a newer turn).
    Newer,
    /// The on-disk row was re-stamped after the late read, so the guarded clear
    /// refuses: this pass clears nothing and must release nothing.
    Replaced,
}

fn register_binding(tmux: &str, output: &std::path::Path) {
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        tmux,
        TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: output.to_str().unwrap().into(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
}

async fn claim(
    shared: &Arc<SharedData>,
    channel: serenity::ChannelId,
    tmux: &str,
    output: &std::path::Path,
    anchor: serenity::MessageId,
) -> bool {
    register_binding(tmux, output);
    let mut lease = ExternalInputRelayLease::unassigned(Some(channel.get()));
    lease.turn_id = Some(format!("external-5704-{}", anchor.get()));
    lease.relay_owner = ExternalInputRelayOwner::BridgeAdapter;
    lease.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    let lease =
        crate::services::tui_prompt_dedupe::record_external_input_turn_lease("claude", tmux, lease);
    crate::services::discord::tui_prompt_relay::synthetic_start::claim::claim_tui_direct_synthetic_turn_for_tests(
        shared,
        &ProviderKind::Claude,
        channel,
        tmux,
        "tui-direct prompt",
        anchor,
        &lease,
    )
    .await
}

async fn commit(
    shared: &Arc<SharedData>,
    channel: serenity::ChannelId,
    output: &str,
    inflight_before_relay: &Option<InflightTurnState>,
    inflight_state: &Option<InflightTurnState>,
    (data_start_offset, current_offset): (u64, u64),
    (channel_effects, native_held): (
        crate::services::discord::scheduled_turn::ChannelEffects,
        (bool, bool),
    ),
) {
    let tmux = WATCHER_SESSION.to_string();
    let output = output.to_string();
    let completion_is_stale_for_newer_turn = committed_completion_is_stale_for_newer_turn(
        inflight_before_relay.as_ref(),
        inflight_state.as_ref(),
        &tmux,
        current_offset,
    );
    let anchor_cleanup_is_stale_for_newer_turn = committed_anchor_cleanup_is_stale_for_newer_turn(
        inflight_before_relay.as_ref(),
        inflight_state.as_ref(),
        &tmux,
        current_offset,
    );
    let context = TerminalCommitEpilogueContext {
        shared,
        channel_id: channel,
        watcher_provider: &ProviderKind::Claude,
        provider_kind: &ProviderKind::Claude,
        tmux_session_name: &tmux,
        output_path: &output,
        relay_coord: &Arc::new(TmuxRelayCoord::new(channel)),
        turn_delivered: &Arc::new(AtomicBool::new(false)),
        host: &HostSnapshot::new(WatchHost::Legacy),
    };
    run_terminal_commit_epilogue(
        &context,
        TerminalCommitEpilogueLocals {
            terminal_output_committed: true,
            lifecycle_stage_paused: false,
            relay_suppressed: false,
            has_assistant_response: true,
            receipt_kept: false,
            native_held,
            completion_is_stale_for_newer_turn,
            anchor_cleanup_is_stale_for_newer_turn,
            inflight_state,
            inflight_before_relay,
            full_response: &"synthetic terminal body".to_string(),
            channel_effects,
            // The watcher attached before the synthetic row existed: no nonce.
            watcher_turn_nonce: &None,
            resolved_did: &None,
            dispatch_ok: true,
            terminal_delivery_committed: true,
            watcher_tui_gate_outcome: TuiCompletionGateOutcome::NotGated,
            tui_direct_anchor_terminal_body_visible: false,
            terminal_kind: None,
            terminal_evidence_offset: Some(current_offset.saturating_sub(1)),
            finish_mailbox_on_completion: false,
            pre_panel_release_drove_finalize: false,
            current_offset,
            data_start_offset,
        },
        &mut TerminalCommitEpilogueState {
            turn_result_relayed: &mut false,
            watcher_direct_terminal_idle_committed: &mut true,
            monitor_auto_turn_claimed: &mut false,
            monitor_auto_turn_finished: &mut false,
            monitor_auto_turn_synthetic_msg_id: &mut None,
            monitor_auto_turn_ledger_generation: &mut None,
        },
    )
    .await;
}

/// Returns (row still on disk, mailbox active id after commit, follow-up claimed).
fn run(late_row: LateRow, snapshot_has_row: bool) -> (bool, Option<serenity::MessageId>, bool) {
    let _env = crate::services::observability::lock_env_then_runtime();
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let channel = serenity::ChannelId::new(570_400_001);
            let anchor = serenity::MessageId::new(1_552_447_036_652_134_502);
            let output = temp.path().join("transcript.jsonl");
            // Prior turns already filled the transcript: the synthetic turn starts mid-file.
            std::fs::write(&output, "{}\n".repeat(512)).unwrap();
            let row_session = if late_row == LateRow::OtherSession {
                "synthetic-mailbox-release-5704-other"
            } else {
                WATCHER_SESSION
            };
            for tmux in [WATCHER_SESSION, row_session] {
                let generation =
                    crate::services::tmux_common::session_temp_path(tmux, "generation");
                std::fs::write(generation, b"1").unwrap();
            }

            // Terminal preflight snapshot: taken before the synthetic row exists.
            let preflight = crate::services::discord::inflight::load_inflight_state(
                &ProviderKind::Claude,
                channel.get(),
            );
            assert!(preflight.is_none());
            // TUI-direct prompt claims the synthetic turn during the relay ack wait.
            assert!(claim(&shared, channel, row_session, &output, anchor).await);
            assert_eq!(
                crate::services::discord::mailbox_snapshot(&shared, channel)
                    .await
                    .active_user_message_id,
                Some(anchor)
            );
            // Late re-read after the relay: the synthetic row is now on disk.
            let late = crate::services::discord::inflight::load_inflight_state(
                &ProviderKind::Claude,
                channel.get(),
            );
            let row = late.clone().expect("synthetic claim persisted its row");
            assert_eq!(row.user_msg_id, anchor.get());
            let start = row.turn_start_offset.unwrap_or(row.last_offset);
            let (data_start_offset, current_offset) = if late_row == LateRow::Newer {
                (start.saturating_sub(64), start)
            } else {
                (start + 1, start + 64)
            };
            let inflight_before_relay = if late_row == LateRow::LegacyAfterNative {
                let mut previous = row.clone();
                previous.user_msg_id -= 1;
                Some(previous)
            } else if snapshot_has_row {
                late.clone()
            } else {
                preflight
            };
            if late_row == LateRow::Replaced {
                let mut restamped = row.clone();
                restamped.started_at = "2026-09-24 07:30:31".into();
                crate::services::discord::inflight::save_inflight_state(&restamped).unwrap();
            }
            commit(
                &shared,
                channel,
                output.to_str().unwrap(),
                &inflight_before_relay,
                &late,
                (data_start_offset, current_offset),
                (
                    crate::services::discord::scheduled_turn::ChannelEffects::Allowed,
                    (
                        late_row == LateRow::LegacyAfterNative
                            || (snapshot_has_row && late_row == LateRow::NativeHeld),
                        late_row == LateRow::NativeHeld,
                    ),
                ),
            )
            .await;

            let row_on_disk = crate::services::discord::inflight::load_inflight_state(
                &ProviderKind::Claude,
                channel.get(),
            )
            .is_some();
            let active = crate::services::discord::mailbox_snapshot(&shared, channel)
                .await
                .active_user_message_id;
            // The next TUI prompt must be able to claim the mailbox.
            let follow_up = if row_on_disk {
                false
            } else {
                claim(
                    &shared,
                    channel,
                    WATCHER_SESSION,
                    &output,
                    serenity::MessageId::new(1_552_447_044_399_009_824),
                )
                .await
            };
            (row_on_disk, active, follow_up)
        })
}

#[test]
fn synthetic_row_born_after_preflight_releases_its_mailbox_on_terminal_commit() {
    let (row_on_disk, active, follow_up) = run(LateRow::InRange, false);
    assert!(!row_on_disk, "the terminal commit clears the synthetic row");
    assert_eq!(
        active, None,
        "clearing the synthetic row must also finish its mailbox episode (#5704)"
    );
    assert!(
        follow_up,
        "the next TUI-direct prompt must not see 'mailbox already owns a different turn'"
    );
}

#[test]
fn synthetic_row_pinned_by_preflight_still_releases_its_mailbox() {
    let (row_on_disk, active, follow_up) = run(LateRow::InRange, true);
    assert!(!row_on_disk);
    assert_eq!(active, None);
    assert!(follow_up);
}

#[test]
fn native_held_row_survives_the_watcher_epilogue_with_its_mailbox() {
    for pin in [false, true] {
        let (row_on_disk, active, _) = run(LateRow::NativeHeld, pin);
        assert!(row_on_disk);
        assert_eq!(
            active.map(|anchor| anchor.get()),
            Some(1_552_447_036_652_134_502)
        );
    }
    let (row_on_disk, active, _) = run(LateRow::LegacyAfterNative, true);
    assert!(
        !row_on_disk,
        "the late legacy row has its own cleanup authority"
    );
    assert_eq!(active, None);
}

#[test]
fn late_row_from_another_session_is_never_finished_by_this_watcher() {
    let (_, active, _) = run(LateRow::OtherSession, false);
    assert_eq!(
        active,
        Some(serenity::MessageId::new(1_552_447_036_652_134_502)),
        "a watcher must not finish another session's mailbox episode"
    );
}

#[test]
fn newer_late_row_keeps_its_row_and_mailbox() {
    let (row_on_disk, active, _) = run(LateRow::Newer, false);
    assert!(
        row_on_disk,
        "a newer turn's row is not this range's to clear"
    );
    assert_eq!(
        active,
        Some(serenity::MessageId::new(1_552_447_036_652_134_502)),
        "a newer turn's mailbox episode is never finished by an older range"
    );
}

#[test]
fn refused_guarded_clear_releases_nothing() {
    let (row_on_disk, active, _) = run(LateRow::Replaced, false);
    assert!(
        row_on_disk,
        "the re-stamped row is not the row this pass read"
    );
    assert_eq!(
        active,
        Some(serenity::MessageId::new(1_552_447_036_652_134_502)),
        "release is tied to this pass's own clear, never to a row it did not clear"
    );
}

/// An isolated scheduled turn's terminal commit adds nothing to the channel's
/// in-memory history; an ordinary turn still pushes its pair.
#[test]
fn an_isolated_scheduled_commit_adds_nothing_to_the_channel_history() {
    use crate::services::discord::scheduled_turn::ChannelEffects;
    for (effects, pushed) in [
        (ChannelEffects::Allowed, 2),
        (ChannelEffects::Suppressed, 0),
    ] {
        let _env = crate::services::observability::lock_env_then_runtime();
        let temp = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );
        let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let history = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let shared = crate::services::discord::make_shared_data_for_tests();
                let channel = serenity::ChannelId::new(570_400_101);
                let output = temp.path().join("transcript.jsonl");
                std::fs::write(&output, "{}\n".repeat(8)).unwrap();
                let generation =
                    crate::services::tmux_common::session_temp_path(WATCHER_SESSION, "generation");
                std::fs::write(generation, b"1").unwrap();
                shared.core.lock().await.sessions.insert(
                    channel,
                    crate::services::discord::DiscordSession {
                        session_id: Some("live-sid".to_string()),
                        memento_context_loaded: false,
                        memento_reflected: false,
                        current_path: None,
                        history: Vec::new(),
                        pending_uploads: Vec::new(),
                        cleared: false,
                        channel_id: Some(channel.get()),
                        channel_name: None,
                        category_name: None,
                        last_active: tokio::time::Instant::now(),
                        worktree: None,
                        born_generation: 0,
                    },
                );
                let mut row = InflightTurnState::new(
                    ProviderKind::Claude,
                    channel.get(),
                    None,
                    7,
                    1_552_447_036_652_134_777,
                    1_552_447_036_652_134_778,
                    "scheduled prompt".to_string(),
                    None,
                    Some(WATCHER_SESSION.to_string()),
                    Some(output.display().to_string()),
                    None,
                    0,
                );
                row.turn_start_offset = Some(0);
                crate::services::discord::inflight::save_inflight_state(&row).unwrap();
                let row = Some(row);
                commit(
                    &shared,
                    channel,
                    output.to_str().unwrap(),
                    &row,
                    &row,
                    (1, 16),
                    (effects, (false, false)),
                )
                .await;
                shared.core.lock().await.sessions[&channel].history.len()
            });
        assert_eq!(history, pushed, "{effects:?}");
    }
}

/// Path B keeps a Herdr row, mailbox and token, with no completion mark a later claim reclaims on,
/// until its own end is proven against the current Bound execution; that end releases them once.
#[test]
fn herdr_row_path_b_clear_waits_for_its_own_proven_end_pg() {
    use crate::services::discord::inflight::herdr_turn_evidence_test_support::{
        HELD, OWN, mark_herdr,
    };
    use crate::services::discord::inflight::{InflightTurnIdentity, herdr_turn_held};
    let _env = crate::services::observability::lock_env_then_runtime();
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let generation =
            crate::services::tmux_common::session_temp_path(WATCHER_SESSION, "generation");
        std::fs::write(generation, b"1").unwrap();
        for (n, case) in HELD.into_iter().chain([OWN]).enumerate() {
            let mut shared = crate::services::discord::make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().pg_pool = Some(pool.clone());
            let channel = serenity::ChannelId::new(570_400_201 + n as u64);
            let anchor = serenity::MessageId::new(1_552_447_036_652_134_600 + n as u64);
            let output = temp.path().join(format!("transcript-{n}.jsonl"));
            std::fs::write(&output, "{}\n".repeat(512)).unwrap();
            assert!(claim(&shared, channel, WATCHER_SESSION, &output, anchor).await);
            let load = || {
                crate::services::discord::inflight::load_inflight_state(
                    &ProviderKind::Claude,
                    channel.get(),
                )
            };
            let mut row = load().expect("synthetic claim persisted its row");
            let source = temp.path().join(format!("herdr-{n}.jsonl"));
            mark_herdr(&pool, &shared.token_hash, &mut row, &source, case).await;
            crate::services::discord::inflight::save_inflight_state(&row).unwrap();
            let (owner, turn) = (row.request_owner_user_id, row.effective_finalizer_turn_id());
            let claude = ProviderKind::Claude;
            shared.record_readopted_mailbox_owner_for_episode(
                &claude,
                channel.get(),
                owner,
                turn,
                &row,
            );
            let token = crate::services::discord::mailbox_snapshot(&shared, channel).await;
            let start = row.turn_start_offset.unwrap_or(row.last_offset);
            // The watcher's terminal delivery commit, with the hold Path B judges.
            let held = herdr_turn_held(&shared, &claude, Some(&row), WATCHER_SESSION).await;
            mark_watcher_terminal_delivery_committed(
                &claude,
                channel,
                WATCHER_SESSION,
                (Some(&InflightTurnIdentity::from_state(&row)), false, held),
                "synthetic terminal body",
                start + 1,
                None,
                start + 64,
                None,
            );
            let row = Some(row);
            let effects = crate::services::discord::scheduled_turn::ChannelEffects::Allowed;
            let offsets = (start + 1, start + 64);
            let path = output.to_str().unwrap();
            commit(
                &shared,
                channel,
                path,
                &row,
                &row,
                offsets,
                (effects, (false, false)),
            )
            .await;
            let next = serenity::MessageId::new(1_552_447_044_399_009_900 + n as u64);
            let claimed = claim(&shared, channel, WATCHER_SESSION, &output, next).await;
            let active = crate::services::discord::mailbox_snapshot(&shared, channel).await;
            let finished = shared.is_readopted_mailbox_owner(&claude, channel.get(), owner, turn);
            let own_row = load().is_some_and(|row| row.user_msg_id == anchor.get());
            let kept = (own_row, active.active_user_message_id == Some(anchor));
            let own = case == OWN;
            assert_eq!(
                (kept, finished, claimed),
                ((!own, !own), own, own),
                "{case:?}"
            );
            let cancelled = token
                .cancel_token
                .unwrap()
                .cancelled
                .load(Ordering::Relaxed);
            assert!(own || !cancelled, "{case:?}");
        }
        db.drop().await;
    });
}

#[test]
fn carry_forward_uses_proven_frontier_not_local_consumption() {
    use crate::services::discord::tui_prompt_relay::synthetic_start_offset_carry_forward;
    assert_eq!(synthetic_start_offset_carry_forward(3, Some(7)), 7);
    assert_eq!(synthetic_start_offset_carry_forward(80, Some(7)), 80);
}

mod task_response_authority {
    use crate::services::discord::tmux::tmux_watcher::task_response_authority::{
        PrepareWatcherTaskResponseError, watcher_card_clients,
    };
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude as serenity;
    use std::sync::Arc;

    #[tokio::test]
    async fn persisted_notify_recovery_keeps_the_known_provider_client_for_replacement() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let provider_http = Arc::new(serenity::Http::new("offline-provider"));
        let notify_http = Arc::new(serenity::Http::new("offline-notify"));
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        registry
            .set_utility_bot_http_for_tests(
                crate::domain::bot_role::UtilityBotRole::Notify,
                notify_http.clone(),
            )
            .await;
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
        let clients = watcher_card_clients(
            &provider_http,
            &shared,
            &ProviderKind::Claude,
            Some("notify"),
        )
        .await
        .expect("persisted notify recovery must retain both original and replacement owners");
        assert!(Arc::ptr_eq(
            &clients
                .by_key("notify")
                .expect("original notify owner")
                .http,
            &notify_http
        ));
        assert!(Arc::ptr_eq(
            &clients
                .by_key("provider:claude")
                .expect("the known provider must be available for a canonical replacement")
                .http,
            &provider_http
        ));
        assert!(matches!(
            watcher_card_clients(
                &provider_http,
                &shared,
                &ProviderKind::Claude,
                Some("provider:codex"),
            )
            .await,
            Err(PrepareWatcherTaskResponseError::Permanent(_))
        ));
    }
}

mod continuation_marker {
    use poise::serenity_prelude as serenity;
    use crate::services::discord::tmux::tmux_watcher::terminal_commit_epilogue::continuation_marker_test_support::{guard_with_stale, handle};
    use crate::services::discord::tmux::tmux_watcher::pre_emit_guard::PreEmitGuardOutcome;
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::provider::ProviderKind;
    use std::sync::atomic::Ordering;

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_watcher_fence_precedes_legacy_reset_and_preserves_the_buffer_pg() {
        use crate::services::discord::inflight;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::host_teardown_gate::test_support::shared_on(&pool).await;
        let channel = serenity::ChannelId::new(1_479_671_301_387_183_000);
        let _active =
            crate::services::discord::replay_policy::activation::test_activation::activate(
                channel.get(),
            );
        let h = handle("p3-watcher-only-fixture", "p3-output-unused");
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            channel.get(),
            None,
            7,
            channel.get() + 1,
            channel.get() + 2,
            "original".into(),
            Some("old-provider-session".into()),
            Some(h.tmux_session_name.clone()),
            None,
            None,
            0,
        );
        state.born_generation = 0;
        state.runtime_kind =
            Some(crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper);
        inflight::save_inflight_state_create_new(&state).unwrap();
        sqlx::query("INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,user_text,provider,status,replay_only,replay_disposition,replay_source_message_ids,request_owner_id,turn_kind,agent_id)
        VALUES('worker','leader',$1,$2,'original','claude','unknown',TRUE,'withheld',ARRAY[$2],'7','standard','agent')")
            .bind(channel.get().to_string()).bind(state.user_msg_id.to_string()).execute(&pool).await.unwrap();
        let mut buffer = "captured partial output".to_string();
        assert_eq!(
            guard_with_stale(&shared, channel, &h, &mut buffer, false).await,
            PreEmitGuardOutcome::Proceed,
            "healthy non-stale control reaches the normal continuation"
        );
        assert_eq!(
            guard_with_stale(&shared, channel, &h, &mut buffer, true).await,
            PreEmitGuardOutcome::ContinueWatcherLoop
        );
        assert_eq!(buffer, "captured partial output");
        let kept = inflight::load_inflight_state(&ProviderKind::Claude, channel.get()).unwrap();
        assert_eq!(kept.session_id, state.session_id);
        assert!(!h.cancel.load(Ordering::Acquire));
        assert!(
            shared
                .mailbox(channel)
                .snapshot()
                .await
                .intervention_queue
                .is_empty()
        );
        pool.close().await;
        db.drop().await;
    }
}
