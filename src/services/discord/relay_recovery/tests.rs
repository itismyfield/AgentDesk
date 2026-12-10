use super::super::relay_health::RelayStallClassifier;
use super::*;
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[path = "tests/circuit_breaker_apply.rs"]
mod circuit_breaker_apply;
#[path = "tests/incarnation_follow_up.rs"]
pub(in crate::services::discord) mod incarnation_follow_up;
#[path = "tests/input_fence.rs"]
mod input_fence;
#[path = "tests/orphan_token_finish.rs"]
pub(in crate::services::discord) mod orphan_token_finish;

pub(in crate::services::discord) fn isolated_agentdesk_root()
-> (AgentdeskRootGuard, tempfile::TempDir) {
    let temp = tempfile::TempDir::new().unwrap();
    // Canonical acquisition path: locking `shared_test_env_lock` directly
    // skipped both the re-entry tripwire and the `E`-after-`P` order tripwire,
    // and this helper is on the blast radius of the #5305 ABBA cycle.
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let guard = AgentdeskRootGuard {
        previous: std::env::var_os("AGENTDESK_ROOT_DIR"),
        _lock: lock,
    };
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    (guard, temp)
}

async fn registry_with_shared(provider: ProviderKind) -> (HealthRegistry, Arc<SharedData>) {
    let registry = HealthRegistry::new();
    let shared = super::super::make_shared_data_for_tests();
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    (registry, shared)
}

async fn start_test_turn(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    message: MessageId,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let started = super::super::mailbox_try_start_turn(
        shared,
        channel,
        token.clone(),
        UserId::new(1),
        message,
    )
    .await;
    assert!(started, "test mailbox turn should start on an idle channel");
    token
}

fn test_watcher_handle(
    tmux_session_name: &str,
    output_path: &std::path::Path,
) -> (
    super::super::TmuxWatcherHandle,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    (
        super::super::TmuxWatcherHandle {
            tmux_session_name: tmux_session_name.to_string(),
            output_path: output_path.to_string_lossy().to_string(),
            paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resume_offset: Arc::new(std::sync::Mutex::new(None)),
            cancel: cancel.clone(),
            pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(
                super::super::tmux_watcher_now_ms(),
            )),
        },
        cancel,
    )
}

fn snapshot() -> RelayHealthSnapshot {
    RelayHealthSnapshot {
        provider: "codex".to_string(),
        channel_id: 42,
        active_turn: RelayActiveTurn::None,
        tmux_session: None,
        tmux_alive: None,
        watcher_attached: false,
        watcher_attached_stale: false,
        watcher_owner_channel_id: None,
        watcher_owns_live_relay: false,
        bridge_inflight_present: false,
        bridge_current_msg_id: None,
        mailbox_has_cancel_token: false,
        mailbox_active_user_msg_id: None,
        mailbox_turn_started_at_ms: None,
        mailbox_turn_age_secs: None,
        queue_depth: 0,
        pending_discord_callback_msg_id: None,
        pending_thread_proof: false,
        parent_channel_id: None,
        thread_channel_id: None,
        last_relay_ts_ms: None,
        last_relay_age_secs: None,
        last_outbound_activity_ms: None,
        last_capture_offset: None,
        last_relay_offset: 0,
        unread_bytes: None,
        desynced: false,
        stale_thread_proof: false,
        unpaired_active_token_reconfirmed: false,
    }
}

#[test]
fn relay_recovery_takeover_forgets_registered_completion_footer_target() {
    let channel_id = ChannelId::new(3_089_203);
    let shared = super::super::make_shared_data_for_tests();
    super::super::footer_view_reconciler::completion_footer_forget_registered_target(channel_id);
    let _ = super::super::footer_view_reconciler::register_completion_footer_target(
        channel_id,
        MessageId::new(3_089_303),
        &ProviderKind::Codex,
        1_800_000_000,
        "Final answer",
        None,
        true,
    );

    assert!(completion_footer::forget_if_message(
        channel_id,
        Some(3_089_303),
    ));

    assert_eq!(
        super::super::footer_view_reconciler::completion_footer_edit_for_registered_target_at(
            shared.as_ref(),
            channel_id,
            "⠸",
            1_800_000_005,
        ),
        None
    );
}

#[test]
fn relay_recovery_takeover_keeps_different_completion_footer_target() {
    let channel_id = ChannelId::new(3_089_213);
    let shared = super::super::make_shared_data_for_tests();
    super::super::footer_view_reconciler::completion_footer_forget_registered_target(channel_id);
    let _ = super::super::footer_view_reconciler::register_completion_footer_target(
        channel_id,
        MessageId::new(3_089_313),
        &ProviderKind::Codex,
        1_800_000_000,
        "Final answer",
        None,
        true,
    );

    assert!(!completion_footer::forget_if_message(
        channel_id,
        Some(3_089_314),
    ));

    assert!(
        super::super::footer_view_reconciler::completion_footer_edit_for_registered_target_at(
            shared.as_ref(),
            channel_id,
            "⠸",
            1_800_000_005,
        )
        .is_some()
    );
    super::super::footer_view_reconciler::completion_footer_forget_registered_target(channel_id);
}

#[test]
fn dry_run_plans_safe_stale_thread_proof_cleanup() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            pending_thread_proof: true,
            stale_thread_proof: true,
            thread_channel_id: Some(99),
            ..snapshot()
        },
        RelayStallState::StaleThreadProof,
        1_000,
    );

    assert_eq!(
        decision.action,
        RelayRecoveryActionKind::ClearStaleThreadProof
    );
    assert!(decision.auto_heal.eligible);
    assert_eq!(decision.affected.thread_channel_id, Some(99));
    assert_eq!(
        decision.auto_heal.remaining_attempts,
        AUTO_HEAL_DEFAULT_MAX_ATTEMPTS_PER_WINDOW
    );
}

#[test]
fn active_foreground_stream_is_observe_only() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            active_turn: RelayActiveTurn::Foreground,
            mailbox_has_cancel_token: true,
            bridge_inflight_present: true,
            ..snapshot()
        },
        RelayStallState::ActiveForegroundStream,
        1_000,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::ObserveOnly);
    assert!(!decision.auto_heal.eligible);
    assert_eq!(
        decision.auto_heal.skipped_reason,
        Some("live_foreground_turn")
    );
}

#[test]
fn unpaired_active_token_is_observe_only() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            active_turn: RelayActiveTurn::Foreground,
            mailbox_has_cancel_token: true,
            mailbox_turn_age_secs: Some(601),
            unpaired_active_token_reconfirmed: true,
            ..snapshot()
        },
        RelayStallState::UnpairedActiveToken,
        1_000,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::ObserveOnly);
    assert!(!decision.auto_heal.eligible);
    assert_eq!(
        decision.auto_heal.skipped_reason,
        Some("unpaired_active_token_observe_only")
    );
}

#[test]
fn queue_blocked_schedules_bounded_pending_queue_drain_when_idle() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            queue_depth: 2,
            ..snapshot()
        },
        RelayStallState::QueueBlocked,
        1_000,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::DrainPendingQueue);
    assert_eq!(
        decision.reason,
        "queued work is stranded behind an idle mailbox; bounded queue drain can restore delivery"
    );
    assert!(decision.auto_heal.eligible);
    assert_eq!(decision.auto_heal.skipped_reason, None);
}

#[test]
fn queue_blocked_allows_disk_backed_queue_to_reach_drain_helper() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            queue_depth: 0,
            ..snapshot()
        },
        RelayStallState::QueueBlocked,
        1_000,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::DrainPendingQueue);
    assert!(
        decision.auto_heal.eligible,
        "disk-backed pending queues are hydrated by the drain helper"
    );
    assert_eq!(decision.auto_heal.skipped_reason, None);
}

#[test]
fn queue_blocked_does_not_drain_when_live_turn_evidence_remains() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            active_turn: RelayActiveTurn::Foreground,
            mailbox_has_cancel_token: true,
            queue_depth: 2,
            ..snapshot()
        },
        RelayStallState::QueueBlocked,
        1_000,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::DrainPendingQueue);
    assert!(!decision.auto_heal.eligible);
    assert_eq!(
        decision.auto_heal.skipped_reason,
        Some("queue_blocked_has_live_turn_evidence")
    );
}

#[test]
fn live_agentdesk_tmux_relay_dead_can_reattach_watcher_when_evidence_is_complete() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            tmux_session: Some("AgentDesk-codex-42".to_string()),
            tmux_alive: Some(true),
            desynced: true,
            bridge_inflight_present: true,
            mailbox_has_cancel_token: true,
            ..snapshot()
        },
        RelayStallState::TmuxAliveRelayDead,
        1_000,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::ReattachWatcher);
    assert!(decision.auto_heal.eligible);
    assert_eq!(decision.auto_heal.skipped_reason, None);
}

#[test]
fn watcher_owned_live_relay_with_unread_bytes_and_zero_relay_offset_is_actionable() {
    let snapshot = RelayHealthSnapshot {
        provider: "claude".to_string(),
        channel_id: 100_000_000_000_000_073,
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some("AgentDesk-claude-adk-claude-pipe-e2e".to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(100_000_000_000_000_073),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(9001),
        mailbox_turn_started_at_ms: None,
        bridge_current_msg_id: Some(9002),
        last_capture_offset: Some(7968),
        last_relay_offset: 0,
        unread_bytes: Some(7968),
        desynced: true,
        ..snapshot()
    };
    let relay_stall_state = RelayStallClassifier::classify(&snapshot);
    let decision = plan_relay_recovery(&snapshot, relay_stall_state, 1_000);

    assert_eq!(relay_stall_state, RelayStallState::TmuxAliveRelayDead);
    assert_ne!(decision.action, RelayRecoveryActionKind::ObserveOnly);
    assert_eq!(decision.action, RelayRecoveryActionKind::ReattachWatcher);
    assert!(
        decision.auto_heal.eligible,
        "zero-frontier unread relay-dead turns must be eligible for bounded reattach"
    );
    assert_eq!(decision.auto_heal.skipped_reason, None);
    assert!(
        decision.auto_heal.bounded,
        "relay-dead foreground turns must surface bounded recovery metadata"
    );
    assert_eq!(decision.provider, "claude");
    assert_eq!(decision.channel_id, 100_000_000_000_000_073);
    assert_eq!(
        decision.affected.tmux_session.as_deref(),
        Some("AgentDesk-claude-adk-claude-pipe-e2e")
    );
    assert_eq!(decision.evidence.unread_bytes, Some(7968));
    assert_eq!(decision.evidence.last_capture_offset, Some(7968));
    assert_eq!(decision.evidence.last_relay_offset, 0);
    assert_eq!(
        decision.evidence.watcher_owner_channel_id,
        Some(100_000_000_000_000_073)
    );
    assert!(decision.evidence.watcher_owns_live_relay);
    assert_eq!(decision.evidence.active_turn, RelayActiveTurn::Foreground);
    assert_eq!(
        relay_frontier_dead_reattach_owner(&decision),
        Some(ChannelId::new(100_000_000_000_000_073))
    );
}

#[test]
fn watcher_owned_live_relay_with_relay_progress_is_not_destructive_cancel_candidate() {
    let snapshot = RelayHealthSnapshot {
        provider: "claude".to_string(),
        channel_id: 100_000_000_000_000_073,
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some("AgentDesk-claude-adk-claude-pipe-e2e".to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(100_000_000_000_000_073),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(9001),
        mailbox_turn_started_at_ms: None,
        bridge_current_msg_id: Some(9002),
        last_relay_ts_ms: Some(1_777_001_234_000),
        last_capture_offset: Some(7968),
        last_relay_offset: 4096,
        unread_bytes: Some(3872),
        desynced: true,
        ..snapshot()
    };
    let relay_stall_state = RelayStallClassifier::classify(&snapshot);
    let decision = plan_relay_recovery(&snapshot, relay_stall_state, 1_000);

    assert_eq!(relay_stall_state, RelayStallState::ActiveForegroundStream);
    assert_eq!(decision.action, RelayRecoveryActionKind::ObserveOnly);
    assert_eq!(relay_frontier_dead_reattach_owner(&decision), None);

    let forced_dead_decision =
        plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    assert_eq!(
        relay_frontier_dead_reattach_owner(&forced_dead_decision),
        None,
        "a nonzero relay frontier is progress evidence; even if a later snapshot is \
             relay-dead, recovery must use non-destructive rebind instead of destructive cancel"
    );
}

/// #3277 (Defect D) + deploy-preserved ownerless restore eligibility table:
/// a DEAD attached watcher handle (`watcher_attached_stale`) no longer
/// blocks the bounded reattach; a genuinely-live watcher that already owns
/// the relay still does; and a live-but-ownerless watcher is eligible
/// because rebind only needs to restamp ownership and reuse the incumbent.
#[test]
fn reattach_eligibility_distinguishes_stale_attached_watcher_from_live() {
    let base = || RelayHealthSnapshot {
        tmux_session: Some("AgentDesk-claude-adk-cc".to_string()),
        tmux_alive: Some(true),
        desynced: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        ..snapshot()
    };

    // attached + stale handle → dead-handle evidence → eligible.
    let stale_attached = plan_relay_recovery(
        &RelayHealthSnapshot {
            watcher_attached: true,
            watcher_attached_stale: true,
            ..base()
        },
        RelayStallState::TmuxAliveRelayDead,
        1_000,
    );
    assert_eq!(
        stale_attached.action,
        RelayRecoveryActionKind::ReattachWatcher
    );
    assert!(
        stale_attached.auto_heal.eligible,
        "a cancelled/heartbeat-stale attached watcher must not block reattach"
    );
    assert_eq!(stale_attached.auto_heal.skipped_reason, None);

    // attached + LIVE ownerless handle → eligible; this is the
    // post-deploy `watcher_attached=true` / `watcher_owns_live_relay=false`
    // gap where the handle exists but cannot relay the current inflight.
    let live_ownerless_attached = plan_relay_recovery(
        &RelayHealthSnapshot {
            watcher_attached: true,
            watcher_attached_stale: false,
            ..base()
        },
        RelayStallState::TmuxAliveRelayDead,
        1_000,
    );
    assert!(
        live_ownerless_attached.auto_heal.eligible,
        "a live but ownerless watcher should be reused and restamped by reattach"
    );
    assert_eq!(live_ownerless_attached.auto_heal.skipped_reason, None);

    // attached + LIVE owner → never auto-replace a live relay owner.
    let live_owned_attached = plan_relay_recovery(
        &RelayHealthSnapshot {
            watcher_attached: true,
            watcher_attached_stale: false,
            watcher_owns_live_relay: true,
            ..base()
        },
        RelayStallState::TmuxAliveRelayDead,
        1_000,
    );
    assert!(
        !live_owned_attached.auto_heal.eligible,
        "a fresh-heartbeat live watcher that owns relay must keep reattach operator-gated"
    );
    assert_eq!(
        live_owned_attached.auto_heal.skipped_reason,
        Some("reattach_missing_required_live_evidence")
    );

    // detached (legacy case) → still eligible, unchanged.
    let detached = plan_relay_recovery(&base(), RelayStallState::TmuxAliveRelayDead, 1_000);
    assert!(detached.auto_heal.eligible);
}

/// #3277 verify-2: the reattach apply reports HONESTLY whether a watcher
/// was actually spawned (dead incumbent replaced / fresh claim) or a live
/// same-session incumbent was reused untouched — the latter must not be
/// labelled "reattached_watcher".
#[test]
fn reattach_status_reports_live_incumbent_reuse_honestly() {
    assert_eq!(reattach_apply_status(true), "reattached_watcher");
    assert_eq!(reattach_apply_status(false), "reuse_existing_live_watcher");
}

/// #5021 allowlist gate: reusing a live incumbent transitions nothing, so its
/// status must stay out of `relay_recovery_status_counts_as_applied`. Putting
/// the literal back into that allowlist fails here.
#[test]
fn reused_live_watcher_status_is_not_counted_applied() {
    assert!(!relay_recovery_status_counts_as_applied(
        reattach_apply_status(false)
    ));
    assert!(relay_recovery_status_counts_as_applied(
        reattach_apply_status(true)
    ));
    assert!(relay_recovery_status_reused_live_watcher(
        reattach_apply_status(false)
    ));
    assert!(!relay_recovery_status_reused_live_watcher(
        reattach_apply_status(true)
    ));
}

#[test]
fn live_agentdesk_tmux_relay_dead_without_mailbox_token_can_adopt_ownerless_inflight() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            tmux_session: Some("AgentDesk-codex-42".to_string()),
            tmux_alive: Some(true),
            desynced: true,
            bridge_inflight_present: true,
            mailbox_has_cancel_token: false,
            ..snapshot()
        },
        RelayStallState::TmuxAliveRelayDead,
        1_000,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::ReattachWatcher);
    assert!(decision.auto_heal.eligible);
    assert_eq!(decision.auto_heal.skipped_reason, None);
}

#[tokio::test]
async fn dead_frontier_watcher_cancel_finalizes_owner_and_releases_inflight() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_001);
    let user_msg = MessageId::new(4_030_101);
    let tmux = "AgentDesk-codex-4030-dead-frontier";
    let output_path = root_dir.path().join("watcher-output.jsonl");
    std::fs::write(&output_path, r#"{"type":"thread.started","thread_id":"t"}"#)
        .expect("write output fixture");
    let output_len = std::fs::metadata(&output_path)
        .expect("output fixture metadata")
        .len();
    let token = start_test_turn(&shared, channel, user_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        4_030_201,
        "watcher-owned turn".to_string(),
        None,
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        output_len,
    );
    state.turn_nonce = token.turn_nonce().map(str::to_owned);
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui);
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("save watcher inflight");
    shared.turn_finalizer.register_start(
        super::super::turn_finalizer::TurnKey::new(
            channel,
            state.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        ),
        provider.clone(),
        super::super::inflight::RelayOwnerKind::Watcher,
        &shared,
    );
    let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
    watcher.last_heartbeat_ts_ms.store(1, Ordering::Release);
    shared.tmux_watchers.insert(channel, watcher);

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(channel.get()),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(user_msg.get()),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(128),
        last_relay_offset: 0,
        unread_bytes: Some(128),
        desynced: true,
        ..snapshot()
    };
    let mut decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    decision.affected.finalizer_turn_id = Some(state.effective_finalizer_turn_id());

    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;

    assert!(
        watcher_cancel.load(Ordering::Relaxed),
        "relay recovery must still cancel the dead-frontier watcher"
    );
    assert!(
        token.cancelled.load(Ordering::Relaxed),
        "watcher cancel must release the owning mailbox token through the finalizer"
    );
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_none(),
        "finalizer-routed watcher cancel must clear active mailbox ownership"
    );
    assert!(
        super::super::inflight::load_inflight_state(&provider, channel.get()).is_none(),
        "finalizer-routed watcher cancel must clear the owning inflight row"
    );
}

#[tokio::test]
async fn dead_frontier_gate_pass_then_generation_mismatch_preserves_turn() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_004);
    let user_msg = MessageId::new(4_030_104);
    let tmux = "AgentDesk-codex-4030-generation-race";
    let output_path = root_dir.path().join("generation-race.jsonl");
    std::fs::write(
        &output_path,
        r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}"#,
    )
    .expect("write terminal output fixture");
    let token = start_test_turn(&shared, channel, user_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        4_030_204,
        "watcher-owned generation race".to_string(),
        None,
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        0,
    );
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui);
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("save watcher inflight");
    let persisted = super::super::inflight::load_inflight_state(&provider, channel.get())
        .expect("load watcher inflight");
    shared.turn_finalizer.register_start(
        super::super::turn_finalizer::TurnKey::new(
            channel,
            persisted.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        ),
        provider.clone(),
        super::super::inflight::RelayOwnerKind::Watcher,
        &shared,
    );
    let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
    watcher.last_heartbeat_ts_ms.store(1, Ordering::Release);
    shared.tmux_watchers.insert(channel, watcher);

    let hook_provider = provider.clone();
    let _hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move || {
        let root = super::super::inflight::inflight_runtime_root().expect("inflight root");
        let path =
            super::super::inflight::inflight_state_path(&root, &hook_provider, channel.get());
        let _lock = super::super::lock_inflight_state_path(&path).expect("lock post-gate row");
        let body = std::fs::read_to_string(&path).expect("read post-gate inflight");
        let mut value: serde_json::Value =
            serde_json::from_str(&body).expect("parse post-gate inflight");
        let next = value["save_generation"]
            .as_u64()
            .expect("save generation")
            .saturating_add(1);
        value["save_generation"] = serde_json::Value::from(next);
        super::super::runtime_store::atomic_write(
            &path,
            &serde_json::to_string_pretty(&value).expect("serialize post-gate inflight"),
        )
        .expect("advance save generation after gate");
    }));
    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_attached_stale: true,
        watcher_owner_channel_id: Some(channel.get()),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(user_msg.get()),
        last_capture_offset: Some(1),
        last_relay_offset: 0,
        unread_bytes: Some(1),
        desynced: true,
        ..snapshot()
    };
    let mut decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    decision.affected.finalizer_turn_id = Some(persisted.effective_finalizer_turn_id());
    assert_eq!(
        relay_frontier_dead_reattach_owner(&decision),
        Some(channel),
        "fixture must reach the destructive dead-frontier branch"
    );
    assert!(decision.affected.finalizer_turn_id.is_some());

    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;

    assert!(!watcher_cancel.load(Ordering::Acquire));
    assert!(shared.tmux_watchers.contains_key(&channel));
    assert!(!token.cancelled.load(Ordering::Relaxed));
    assert!(super::super::inflight::load_inflight_state(&provider, channel.get()).is_some());
}

/// Shared fixture for the #5071 T3-A1 dead-frontier destructive-cancel tests: a
/// watcher-owned stalled turn whose planned decision reaches the destructive
/// branch in `apply_relay_recovery_decision`.
struct DeadFrontierFixture {
    decision: RelayRecoveryDecision,
    token: Arc<CancelToken>,
    watcher_cancel: Arc<std::sync::atomic::AtomicBool>,
    output_path: std::path::PathBuf,
}

async fn dead_frontier_fixture(
    shared: &Arc<SharedData>,
    root_dir: &tempfile::TempDir,
    provider: &ProviderKind,
    channel: ChannelId,
    user_msg: MessageId,
    tmux: &str,
    label: &str,
) -> DeadFrontierFixture {
    let output_path = root_dir.path().join(format!("{label}.jsonl"));
    std::fs::write(&output_path, r#"{"type":"thread.started","thread_id":"t"}"#)
        .expect("write output fixture");
    let output_len = std::fs::metadata(&output_path)
        .expect("output fixture metadata")
        .len();
    let token = start_test_turn(shared, channel, user_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        user_msg.get() + 100,
        format!("watcher-owned {label}"),
        None,
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        output_len,
    );
    state.turn_nonce = token.turn_nonce().map(str::to_owned);
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui);
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("save watcher inflight");
    shared.turn_finalizer.register_start(
        super::super::turn_finalizer::TurnKey::new(
            channel,
            state.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        ),
        provider.clone(),
        super::super::inflight::RelayOwnerKind::Watcher,
        shared,
    );
    let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
    watcher.last_heartbeat_ts_ms.store(1, Ordering::Release);
    shared.tmux_watchers.insert(channel, watcher);

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(channel.get()),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(user_msg.get()),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(128),
        last_relay_offset: 0,
        unread_bytes: Some(128),
        desynced: true,
        ..snapshot()
    };
    let mut decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    decision.affected.finalizer_turn_id = Some(state.effective_finalizer_turn_id());
    assert_eq!(
        relay_frontier_dead_reattach_owner(&decision),
        Some(channel),
        "fixture must reach the destructive dead-frontier branch"
    );
    DeadFrontierFixture {
        decision,
        token,
        watcher_cancel,
        output_path,
    }
}

/// #5071 T3-A1 fixed mutation gate (c), fence site 2 of 2: the #5067 in-flight
/// emission read is GONE from this call site, so re-adding it as a post-gate
/// skip fails this test. The design keeps the same-incarnation emission race as
/// a declared non-guarantee instead of restoring the fence; site 1 of 2 is
/// pinned by `health::relay_dead_reattach::tests::relay_dead_reattach_no_longer_fences_on_live_relay_emission`.
///
/// #5071 relay-tail S4 (I-1) NARROWED this pin rather than repealing it. What
/// stays retired is the #5067 shape: an unexpiring, identity-free "is any relay
/// emission slot open on this channel?" veto, which is what `relay_slot` is and
/// what this test still opens. What S4 adds back is a strictly narrower one —
/// an identity-matched, deadline-bounded delivery LEASE — pinned by
/// `post_gate_identity_matched_live_delivery_lease_blocks_dead_frontier_watcher_cancel`
/// below. The two are not the same fence and this test does not cover that one.
#[tokio::test]
async fn post_gate_relay_emission_no_longer_blocks_dead_frontier_watcher_cancel() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_005);
    let fixture = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(4_030_105),
        "AgentDesk-codex-4030-post-gate-emission",
        "post-gate-emission",
    )
    .await;

    let hook_shared = Arc::clone(&shared);
    let _hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move || {
        hook_shared
            .tmux_relay_coord(channel)
            .relay_slot
            .store(1, Ordering::Release);
    }));

    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &fixture.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;

    assert!(
        shared.relay_emission_in_flight(channel),
        "the hook must have opened a relay emission slot before the CAS"
    );
    assert!(
        fixture.watcher_cancel.load(Ordering::Acquire),
        "an in-flight relay emission must no longer veto the committed watcher cancel"
    );
    assert!(!shared.tmux_watchers.contains_key(&channel));
    assert!(fixture.token.cancelled.load(Ordering::Relaxed));
}

/// The delivery-lease key of the turn currently persisted on `channel`, built
/// the same way `DestructiveCancelProbeSnapshot::from_pinned_state` builds the
/// one the production fence re-reads against.
fn live_turn_delivery_lease_key(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> super::super::DeliveryLeaseKey {
    let state = super::super::inflight::load_inflight_state(provider, channel.get())
        .expect("post-gate inflight row");
    state.delivery_lease_key(
        channel,
        shared.restart.current_generation,
        "s4_delivery_fence_test",
    )
}

/// #5071 relay-tail S4 (I-1) — the deliberate PARTIAL retraction of #5398's
/// "nothing vetoes after the gate" rule, at the same post-gate / pre-CAS window
/// `post_gate_relay_emission_no_longer_blocks_dead_frontier_watcher_cancel`
/// opens. A veto returns to that window, but only the EXPIRING, KEY-MATCHED one.
///
///   * arm A — the channel's delivery lease is `Leased` for THIS turn's key with
///     an unelapsed deadline, i.e. a terminal delivery for the very turn being
///     destroyed is in flight. The registry CAS must refuse and leave the
///     watcher registered, uncancelled, and the turn intact.
///   * arm B — same key, deadline already elapsed. A DEAD holder must not strand
///     the watcher, so the cancel proceeds. This is what bounds the veto and is
///     the property #5067's unexpiring fence lacked.
///   * arm C — a live lease under a DIFFERENT turn key. Irrelevant to this
///     destruction, so the cancel proceeds. Without the key comparison the fence
///     would be channel-wide and a later turn's lease would block stale-watcher
///     cleanup indefinitely.
///
/// Neutering the delivery conjunct in `tmux_watcher_registry` fails arm A;
/// widening it to "any lease held" fails arm C; dropping the deadline
/// comparison fails arm B.
#[tokio::test]
async fn post_gate_identity_matched_live_delivery_lease_blocks_dead_frontier_watcher_cancel() {
    let _guard = auto_heal_test_lock().lock().await;
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;

    // Arm A: identity-matched lease, deadline in the future -> CAS refuses.
    clear_auto_heal_attempts_for_tests();
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(5_071_010);
    let fixture = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(5_071_110),
        "AgentDesk-codex-5071-lease-live",
        "lease-live",
    )
    .await;
    let hook_shared = Arc::clone(&shared);
    let hook_provider = provider.clone();
    let hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move || {
        let key = live_turn_delivery_lease_key(&hook_shared, &hook_provider, channel);
        assert!(
            hook_shared.delivery_lease(channel).try_acquire(
                key,
                super::super::LeaseHolder::Sink,
                0,
                128,
                super::super::lease_now_ms()
                    .saturating_add(super::super::DELIVERY_LEASE_DEADLINE_MS),
            ),
            "the post-gate window must be able to take this turn's delivery lease"
        );
    }));
    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &fixture.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;
    drop(hook);
    assert!(
        !fixture.watcher_cancel.load(Ordering::Acquire),
        "a live identity-matched delivery lease must veto the committed watcher cancel"
    );
    assert!(shared.tmux_watchers.contains_key(&channel));
    assert!(!fixture.token.cancelled.load(Ordering::Relaxed));
    assert!(super::super::inflight::load_inflight_state(&provider, channel.get()).is_some());

    // Arm B: identity-matched lease whose deadline already elapsed -> proceeds.
    clear_auto_heal_attempts_for_tests();
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(5_071_011);
    let fixture = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(5_071_111),
        "AgentDesk-codex-5071-lease-expired",
        "lease-expired",
    )
    .await;
    let hook_shared = Arc::clone(&shared);
    let hook_provider = provider.clone();
    let hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move || {
        let key = live_turn_delivery_lease_key(&hook_shared, &hook_provider, channel);
        assert!(hook_shared.delivery_lease(channel).try_acquire(
            key,
            super::super::LeaseHolder::Sink,
            0,
            128,
            // Strictly in the past on the same monotonic clock the fence reads,
            // which only moves forward from here.
            super::super::lease_now_ms().saturating_sub(1),
        ));
    }));
    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &fixture.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;
    drop(hook);
    assert!(
        fixture.watcher_cancel.load(Ordering::Acquire),
        "an expired lease is a dead holder and must not strand the watcher"
    );
    assert!(!shared.tmux_watchers.contains_key(&channel));
    assert!(fixture.token.cancelled.load(Ordering::Relaxed));

    // Arm C: a live lease belonging to a DIFFERENT turn key -> proceeds.
    clear_auto_heal_attempts_for_tests();
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(5_071_012);
    let fixture = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(5_071_112),
        "AgentDesk-codex-5071-lease-foreign",
        "lease-foreign",
    )
    .await;
    let hook_shared = Arc::clone(&shared);
    let hook_provider = provider.clone();
    let hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move || {
        let live = live_turn_delivery_lease_key(&hook_shared, &hook_provider, channel);
        let foreign = super::super::DeliveryLeaseKey::new_for_site(
            channel,
            hook_shared.restart.current_generation,
            5_071_912,
            None,
            None,
            "s4_delivery_fence_test.foreign",
        );
        assert_ne!(live, foreign, "arm C needs a genuinely different turn key");
        assert!(hook_shared.delivery_lease(channel).try_acquire(
            foreign,
            super::super::LeaseHolder::Sink,
            0,
            128,
            super::super::lease_now_ms().saturating_add(super::super::DELIVERY_LEASE_DEADLINE_MS),
        ));
    }));
    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &fixture.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;
    drop(hook);
    assert!(
        fixture.watcher_cancel.load(Ordering::Acquire),
        "another turn's delivery lease is not this destruction's business"
    );
    assert!(!shared.tmux_watchers.contains_key(&channel));
    assert!(fixture.token.cancelled.load(Ordering::Relaxed));
}

/// #5071 T3-A1 fixed mutation gates (a), (b) and (e) for the canceling helper.
/// Both races land between the pin capture and the registry CAS, and both must
/// leave every watcher uncancelled and the turn intact:
///   * the registry slot is replaced (stale cancel pointer), and
///   * the session is respawned under `Enforce` (fresh `.spawn_nonce`).
/// Restoring the pre-A1 store inside the flock callback, or dropping the nonce
/// conjunct from the CAS, fails here.
#[cfg(unix)]
#[tokio::test]
async fn dead_frontier_registry_cas_fails_closed_on_replacement_and_respawn() {
    let _guard = auto_heal_test_lock().lock().await;
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;

    // Race 1: a replacement watcher claims the slot before the CAS.
    clear_auto_heal_attempts_for_tests();
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_006);
    let tmux = "AgentDesk-codex-4030-post-gate-replacement";
    let fixture = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(4_030_106),
        tmux,
        "post-gate-replacement",
    )
    .await;
    let (fresh, fresh_cancel) = test_watcher_handle(tmux, &fixture.output_path);
    fresh.last_heartbeat_ts_ms.store(1, Ordering::Release);
    let hook_shared = Arc::clone(&shared);
    let fresh_slot = std::sync::Mutex::new(Some(fresh));
    let hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move || {
        if let Some(fresh) = fresh_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            hook_shared.tmux_watchers.insert(channel, fresh);
        }
    }));
    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &fixture.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;
    drop(hook);
    assert!(
        !fixture.watcher_cancel.load(Ordering::Acquire),
        "the pinned watcher must stay uncancelled once its registry slot was replaced"
    );
    assert!(
        !fresh_cancel.load(Ordering::Acquire),
        "the replacement watcher must not inherit the stale pin's destruction"
    );
    assert!(shared.tmux_watchers.contains_key(&channel));
    assert!(!fixture.token.cancelled.load(Ordering::Relaxed));
    assert!(super::super::inflight::load_inflight_state(&provider, channel.get()).is_some());

    // Race 2: the same tmux NAME is respawned with a fresh nonce under Enforce.
    clear_auto_heal_attempts_for_tests();
    let _mode = super::super::tmux_watcher_registry::set_execution_identity_mode_for_tests(
        crate::config::ExecutionIdentityMode::Enforce,
    );
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_007);
    let tmux = "AgentDesk-codex-4030-post-gate-respawn";
    let fixture = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(4_030_107),
        tmux,
        "post-gate-respawn",
    )
    .await;
    let first_nonce = crate::services::tmux_common::spawn_markers::write_spawn_nonce(tmux)
        .expect("first spawn nonce");
    let _hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move || {
        let respawned = crate::services::tmux_common::spawn_markers::write_spawn_nonce(tmux)
            .expect("respawn nonce");
        assert_ne!(first_nonce, respawned, "each spawn mints a fresh nonce");
    }));
    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &fixture.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;
    assert!(
        !fixture.watcher_cancel.load(Ordering::Acquire),
        "Enforce must refuse to cancel across a respawn of the same tmux session name"
    );
    assert!(shared.tmux_watchers.contains_key(&channel));
    assert!(!fixture.token.cancelled.load(Ordering::Relaxed));
    assert!(super::super::inflight::load_inflight_state(&provider, channel.get()).is_some());
}

/// #5399 item 6: the `Enforce` PERMIT side of the dead-frontier cancel, end to
/// end. Until now only the deny side reached this call site — the mode x
/// observation matrix in `tmux::execution_identity` covers permitting, but as a
/// direct call on the predicate, not through
/// `apply_relay_recovery_decision` -> gate -> commit -> fenced registry CAS.
///
/// Both arms run the same fixture under `Enforce` and differ only in whether the
/// session has a `.spawn_nonce` marker when the decision starts, so the nonce is
/// the only thing that can decide them. The marker-less arm is the control: it
/// fails closed (`Unknown` is a deny, T3-R2), which is what makes the second
/// arm's success attributable to the matching nonce rather than to a fence that
/// was never consulted.
#[cfg(unix)]
#[tokio::test]
async fn enforce_permits_the_dead_frontier_cancel_when_the_spawn_nonce_still_matches() {
    let _guard = auto_heal_test_lock().lock().await;
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let _mode = super::super::tmux_watcher_registry::set_execution_identity_mode_for_tests(
        crate::config::ExecutionIdentityMode::Enforce,
    );

    // Control: no marker was ever written for this session, so the captured and
    // live sides are both unreadable and `Enforce` refuses.
    clear_auto_heal_attempts_for_tests();
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(5_399_006);
    let unmarked = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(5_399_106),
        "AgentDesk-codex-5399-enforce-unmarked",
        "enforce-unmarked",
    )
    .await;
    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &unmarked.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;
    assert!(
        !unmarked.watcher_cancel.load(Ordering::Acquire),
        "Enforce must refuse a session whose incarnation no marker can prove"
    );
    assert!(shared.tmux_watchers.contains_key(&channel));

    // The permit: one spawn, no respawn, so the marker the fence captures is
    // still the marker it re-reads inside the registry lock.
    clear_auto_heal_attempts_for_tests();
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(5_399_007);
    let tmux = "AgentDesk-codex-5399-enforce-matching";
    let fixture = dead_frontier_fixture(
        &shared,
        &root_dir,
        &provider,
        channel,
        MessageId::new(5_399_107),
        tmux,
        "enforce-matching",
    )
    .await;
    crate::services::tmux_common::spawn_markers::write_spawn_nonce(tmux).expect("spawn nonce");

    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &fixture.decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;

    assert!(
        fixture.watcher_cancel.load(Ordering::Acquire),
        "a matching nonce must let the committed watcher cancel through under Enforce"
    );
    assert!(
        !shared.tmux_watchers.contains_key(&channel),
        "the permitted CAS must remove the watcher slot it cancelled"
    );
    assert!(
        fixture.token.cancelled.load(Ordering::Relaxed),
        "the turn behind the dead frontier must be cancelled once the CAS commits"
    );
    assert!(
        super::super::inflight::load_inflight_state(&provider, channel.get()).is_none(),
        "the permitted repair must clear the inflight row the denied arm keeps"
    );
}

#[tokio::test]
async fn reattach_idle_tmux_clear_release_publishes_completion_event() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Claude;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_048_410);
    let user_msg = MessageId::new(4_048_411);
    let tmux = "AgentDesk-claude-4048-reattach-idle-clear";
    let output_path = root_dir.path().join("idle-clear-ready.jsonl");
    let body = "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"session_id\":\"s\"}\n";
    std::fs::write(&output_path, body).expect("write ready output fixture");
    let output_len = std::fs::metadata(&output_path)
        .expect("output fixture metadata")
        .len();
    let token = start_test_turn(&shared, channel, user_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        4_048_412,
        "idle tmux cleanup".to_string(),
        None,
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        output_len,
    );
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("save idle-clear inflight");

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(user_msg.get()),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(output_len),
        last_relay_offset: output_len,
        unread_bytes: Some(0),
        desynced: true,
        ..snapshot()
    };
    let decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    assert_eq!(decision.action, RelayRecoveryActionKind::ReattachWatcher);
    assert!(idle_tmux_repair_ready_for_input(
        &provider,
        channel.get(),
        tmux
    ));
    assert!(
        !idle_tmux_repair_has_unrelayed_tail_answer(&state),
        "consumed-at-EOF terminal JSONL must not block idle-tmux cleanup"
    );

    let mut rx =
        super::super::turn_completion_events::subscribe_turn_completion_events(shared.as_ref());
    let result = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;

    assert_eq!(result.status, "cleared_idle_tmux_stale_turn");
    assert!(result.removed_mailbox_token);
    assert!(token.cancelled.load(Ordering::Relaxed));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
    let event = rx
        .try_recv()
        .expect("reattach idle-clear mailbox release must publish completion event");
    assert_eq!(event.channel_id, channel);
    assert_eq!(
        shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
        0,
        "release primitive publishes only; the queue listener owns drain/backstop policy"
    );
    assert!(
        super::super::inflight::load_inflight_state(&provider, channel.get()).is_none(),
        "idle-tmux cleanup must clear stale inflight after publishing the release edge"
    );
}

/// #5071 relay-tail S2: the destructive idle-clear gate's three-valued reading
/// of `unread_bytes`, at the predicate both lanes share.
#[test]
fn unread_tail_is_proven_drained_only_for_a_measured_zero() {
    assert!(
        unread_tail_is_proven_drained(Some(0)),
        "a measured empty tail is the only proof the gates accept"
    );
    assert!(
        !unread_tail_is_proven_drained(None),
        "an unmeasured tail is unknown, not drained"
    );
    assert!(
        !unread_tail_is_proven_drained(Some(1)),
        "a measured non-empty tail is live relay evidence"
    );
}

/// `decided_by` names why a tail is UNMEASURED from the published coordinates;
/// a measured tail has no reason at all.
#[test]
fn unmeasured_tail_reason_derives_from_the_published_coordinates() {
    assert_eq!(unmeasured_tail_reason(Some(0), Some(8), 8), None);
    assert_eq!(unmeasured_tail_reason(Some(4), Some(12), 8), None);
    let reason = |capture| unmeasured_tail_reason(None, capture, 8);
    assert_eq!(reason(None), Some("tail_not_measured"));
    assert_eq!(reason(Some(4)), Some("saturated_tail"));
    assert_eq!(reason(Some(8)), Some("zero_not_attributable"));
    assert_eq!(reason(Some(12)), Some("unattributed_tail"));
}

/// #5071 relay-tail S2: the same table driven through the whole
/// `ReattachWatcher` legacy manual lane, because the polarity that matters is
/// whether the DESTRUCTIVE branch opens — not what the predicate returns.
///
/// `None` is the added row. It reaches this lane whenever the tail could not be
/// measured against the row's frontier, and the companion
/// `idle_tmux_repair_has_unrelayed_tail_answer` is blind in the same conditions,
/// so an opened branch here would retire the mailbox token and the inflight row
/// with neither witness having measured anything.
#[tokio::test]
async fn reattach_idle_tmux_clear_requires_a_measured_drained_tail() {
    let cases: Vec<(&str, Option<u64>, bool)> = vec![
        ("measured drained tail retires the idle turn", Some(0), true),
        ("unmeasured tail must not retire the idle turn", None, false),
        (
            "measured waiting tail must not retire the idle turn",
            Some(128),
            false,
        ),
    ];
    for (index, (label, unread_bytes, expect_cleared)) in cases.into_iter().enumerate() {
        let _guard = auto_heal_test_lock().lock().await;
        clear_auto_heal_attempts_for_tests();
        let (_root_guard, root_dir) = isolated_agentdesk_root();
        let provider = ProviderKind::Claude;
        let (registry, shared) = registry_with_shared(provider.clone()).await;
        let offset = index as u64;
        let channel = ChannelId::new(4_099_100 + offset);
        let user_msg = MessageId::new(4_099_200 + offset);
        let tmux = format!("AgentDesk-claude-4099-s2-unread-{index}");
        let output_path = root_dir.path().join(format!("s2-unread-{index}.jsonl"));
        let body = "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"session_id\":\"s\"}\n";
        std::fs::write(&output_path, body).expect("write ready output fixture");
        let output_len = std::fs::metadata(&output_path)
            .expect("output fixture metadata")
            .len();
        let token = start_test_turn(&shared, channel, user_msg).await;
        shared.restart.global_active.store(1, Ordering::Relaxed);

        let mut state = super::super::inflight::InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            1,
            user_msg.get(),
            4_099_300 + offset,
            "idle tmux cleanup".to_string(),
            None,
            Some(tmux.clone()),
            Some(output_path.to_string_lossy().to_string()),
            None,
            output_len,
        );
        state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
        super::super::inflight::save_inflight_state(&state).expect("save idle-clear inflight");
        // A legacy row without a finalizer id: a refusal must not backfill it.
        let row_path = unread_tail_seed::edit_persisted_row(&provider, channel.get(), |row| {
            if !expect_cleared {
                row.as_object_mut().unwrap().remove("finalizer_turn_id");
            }
        });
        let legacy_row = std::fs::read_to_string(&row_path).expect("read legacy row");

        let snapshot = RelayHealthSnapshot {
            provider: provider.as_str().to_string(),
            channel_id: channel.get(),
            active_turn: RelayActiveTurn::Foreground,
            tmux_session: Some(tmux.clone()),
            tmux_alive: Some(true),
            bridge_inflight_present: true,
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(user_msg.get()),
            mailbox_turn_started_at_ms: None,
            last_capture_offset: Some(output_len),
            last_relay_offset: output_len,
            unread_bytes,
            desynced: true,
            ..snapshot()
        };
        let decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
        assert_eq!(
            decision.action,
            RelayRecoveryActionKind::ReattachWatcher,
            "{label}: the tail term must not move the planned action"
        );
        // The tail guard objects in none of the three rows, so `unread_bytes` is
        // the only term that differs between them.
        assert!(
            !idle_tmux_repair_has_unrelayed_tail_answer(&state),
            "{label}: fixture must keep the companion tail guard silent"
        );

        let result = apply_relay_recovery_decision(
            &registry,
            &shared,
            &provider,
            &decision,
            None,
            RelayRecoveryApplySource::ProbeAutoHeal,
        )
        .await;

        if expect_cleared {
            assert_eq!(result.status, "cleared_idle_tmux_stale_turn", "{label}");
            assert!(result.removed_mailbox_token, "{label}");
            assert!(token.cancelled.load(Ordering::Relaxed), "{label}");
            assert!(
                super::super::inflight::load_inflight_state(&provider, channel.get()).is_none(),
                "{label}: the destructive lane clears the row it retired"
            );
        } else {
            let row = std::fs::read_to_string(&row_path).expect("read refused row");
            assert_eq!(row, legacy_row, "{label}: a refused clear must not write");
            assert_ne!(
                result.status, "cleared_idle_tmux_stale_turn",
                "{label}: the destructive lane must stay closed"
            );
            assert!(
                !result.removed_mailbox_token,
                "{label}: no mailbox token may be retired"
            );
            assert!(
                !token.cancelled.load(Ordering::Relaxed),
                "{label}: the turn behind the unproven tail must survive"
            );
            assert!(
                super::super::inflight::load_inflight_state(&provider, channel.get()).is_some(),
                "{label}: the inflight row must survive for the non-destructive path"
            );
        }
        // Only the UNMEASURED refusal is a recorded wedge, once per episode
        // however often the manual lane runs again.
        let refusals = || unread_tail_seed::unmeasured_tail_refusals(channel.get());
        assert_eq!(
            refusals().len(),
            usize::from(unread_bytes.is_none()),
            "{label}: {:?}",
            refusals()
        );
        if unread_bytes.is_none() {
            assert_eq!(refusals()[0]["site"], UNREAD_TAIL_SITE_MANUAL_REATTACH);
            assert_eq!(refusals()[0]["decided_by"], "zero_not_attributable");
            assert_eq!(refusals()[0]["retired"], false);
            let source = RelayRecoveryApplySource::ProbeAutoHeal;
            apply_relay_recovery_decision(&registry, &shared, &provider, &decision, None, source)
                .await;
            assert_eq!(refusals().len(), 1, "{label}: one episode is graded once");
        }
    }
}

#[test]
fn reattach_idle_tmux_clear_generation_guard_preserves_concurrent_inflight_update() {
    let _guard = auto_heal_test_lock().blocking_lock();
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(4_111_003);
    let user_msg = MessageId::new(4_111_103);
    let tmux = "AgentDesk-claude-4111-idle-clear-generation";
    let output_path = root_dir.path().join("idle-clear-generation.jsonl");
    let body = "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"session_id\":\"s\"}\n";
    std::fs::write(&output_path, body).expect("write ready output fixture");

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        4_111_203,
        "idle tmux guarded cleanup".to_string(),
        Some("session-4111-idle-clear".to_string()),
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        body.len() as u64,
    );
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("seed stale idle-clear row");

    let pin = capture_idle_tmux_reattach_inflight_clear_pin(&state)
        .expect("capture clear pin before concurrent writer");
    let mut concurrent = super::super::inflight::load_inflight_state(&provider, channel.get())
        .expect("seeded row for concurrent update");
    concurrent.last_watcher_relayed_offset = Some(8_192);
    concurrent.last_watcher_relayed_generation_mtime_ns = Some(77_777);
    concurrent.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::SessionBoundRelay);
    super::super::inflight::save_inflight_state(&concurrent)
        .expect("save concurrent generation-advancing update");

    assert_eq!(
        clear_idle_tmux_reattach_inflight_if_pinned(&provider, channel.get(), Some(&pin)),
        super::super::inflight::GuardedClearOutcome::UserMsgMismatch,
        "auto reattach idle clear must fail closed when the row save_generation advanced"
    );
    let persisted = super::super::inflight::load_inflight_state(&provider, channel.get())
        .expect("advanced row must survive stale generation clear");
    assert_eq!(persisted.last_watcher_relayed_offset, Some(8_192));
    assert_eq!(
        persisted.last_watcher_relayed_generation_mtime_ns,
        Some(77_777)
    );
    assert_eq!(
        persisted.effective_relay_owner_kind(),
        super::super::inflight::RelayOwnerKind::SessionBoundRelay
    );
}

#[tokio::test]
async fn reattach_idle_tmux_clear_refuses_newer_idle_row_between_predicate_and_pin() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Claude;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_111_004);
    let channel_id = channel.get();
    let stale_user_msg_id = 4_111_104;
    let newer_user_msg_id = 4_111_204;
    let user_msg = MessageId::new(stale_user_msg_id);
    let tmux = "AgentDesk-claude-4111-idle-clear-predicate-pin";
    let output_path = root_dir.path().join("idle-clear-predicate-pin.jsonl");
    let body = "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"session_id\":\"s\"}\n";
    std::fs::write(&output_path, body).expect("write ready output fixture");
    let output_len = std::fs::metadata(&output_path)
        .expect("output fixture metadata")
        .len();
    let token = start_test_turn(&shared, channel, user_msg).await;
    orphan_token_finish::v2_attempted_front(&shared, &provider, channel, true).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut stale = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel_id,
        None,
        1,
        stale_user_msg_id,
        4_111_304,
        "stale idle tmux cleanup".to_string(),
        Some("session-4111-idle-clear-stale".to_string()),
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        output_len,
    );
    stale.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&stale).expect("seed stale idle-clear row");

    let hook_provider = provider.clone();
    let hook_tmux = tmux.to_string();
    let hook_output_path = output_path.to_string_lossy().to_string();
    let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
    shared.tmux_watchers.insert(channel, watcher);
    let footer_msg = MessageId::new(4_111_704);
    super::super::footer_view_reconciler::completion_footer_forget_registered_target(channel);
    let _ = super::super::footer_view_reconciler::register_completion_footer_target(
        channel,
        footer_msg,
        &provider,
        1_800_000_000,
        "Final answer",
        None,
        true,
    );

    let _hook = set_idle_tmux_reattach_inflight_candidate_hook_for_tests(Arc::new(
        move |predicate_snapshot| {
            assert_eq!(
                predicate_snapshot.user_msg_id, stale_user_msg_id,
                "hook must receive the stale readiness snapshot before pin capture"
            );
            let mut newer = super::super::inflight::InflightTurnState::new(
                hook_provider.clone(),
                channel_id,
                None,
                1,
                newer_user_msg_id,
                4_111_404,
                "newer idle tmux cleanup".to_string(),
                Some("session-4111-idle-clear-newer".to_string()),
                Some(hook_tmux.clone()),
                Some(hook_output_path.clone()),
                None,
                output_len,
            );
            newer.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
            super::super::inflight::save_inflight_state(&newer)
                .expect("write newer idle-shaped row before pin capture");
        },
    ));

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id,
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(stale_user_msg_id),
        mailbox_turn_started_at_ms: None,
        bridge_current_msg_id: Some(footer_msg.get()),
        last_capture_offset: Some(output_len),
        last_relay_offset: output_len,
        unread_bytes: Some(0),
        desynced: true,
        ..snapshot()
    };
    let decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    assert_eq!(decision.action, RelayRecoveryActionKind::ReattachWatcher);

    let result = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;

    assert_eq!(
        result.status, "skipped_idle_tmux_stale_turn_pin_mismatch",
        "a refused generation-pinned clear must not report the applied clear status"
    );
    assert!(!relay_recovery_status_counts_as_applied(result.status));
    assert_ne!(result.status, "cleared_idle_tmux_stale_turn");
    assert!(!result.removed_mailbox_token);
    assert_eq!(result.post_mailbox_has_cancel_token, Some(true));
    assert_eq!(
        result.post_mailbox_queue_depth,
        Some(1),
        "the V2 owner's waiting depth"
    );
    assert!(!token.cancelled.load(Ordering::Relaxed));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
    assert!(
        shared.tmux_watchers.contains_key(&channel),
        "skipped clear must preserve the watcher binding for the next watchdog pass"
    );
    assert!(
        !watcher_cancel.load(Ordering::Relaxed),
        "skipped clear must not cancel the watcher binding"
    );
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_some(),
        "skipped clear must preserve the active mailbox token"
    );
    let persisted = super::super::inflight::load_inflight_state(&provider, channel_id)
        .expect("newer idle-shaped row must survive stale pinned clear");
    assert_eq!(persisted.user_msg_id, newer_user_msg_id);
    assert_eq!(
        persisted.session_id.as_deref(),
        Some("session-4111-idle-clear-newer")
    );
    assert_eq!(
        persisted.effective_relay_owner_kind(),
        super::super::inflight::RelayOwnerKind::Watcher
    );
    assert!(
        super::super::footer_view_reconciler::completion_footer_edit_for_registered_target_at(
            shared.as_ref(),
            channel,
            "progress",
            1_800_000_005,
        )
        .is_some(),
        "skipped clear must preserve the registered completion footer target"
    );
    super::super::footer_view_reconciler::completion_footer_forget_registered_target(channel);
}

#[tokio::test]
async fn reattach_idle_tmux_clear_success_tears_down_after_guarded_clear() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Claude;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_111_005);
    let user_msg = MessageId::new(4_111_105);
    let tmux = "AgentDesk-claude-4111-idle-clear-success";
    let output_path = root_dir.path().join("idle-clear-success.jsonl");
    let body = "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"session_id\":\"s\"}\n";
    std::fs::write(&output_path, body).expect("write ready output fixture");
    let output_len = std::fs::metadata(&output_path)
        .expect("output fixture metadata")
        .len();
    let token = start_test_turn(&shared, channel, user_msg).await;
    orphan_token_finish::v2_attempted_front(&shared, &provider, channel, true).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        4_111_305,
        "idle tmux guarded cleanup success".to_string(),
        Some("session-4111-idle-clear-success".to_string()),
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        output_len,
    );
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("seed idle-clear row");
    let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
    shared.tmux_watchers.insert(channel, watcher);

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_attached_stale: true,
        watcher_owner_channel_id: Some(channel.get()),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(user_msg.get()),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(output_len),
        last_relay_offset: output_len,
        unread_bytes: Some(0),
        desynced: true,
        ..snapshot()
    };
    let decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    assert_eq!(decision.action, RelayRecoveryActionKind::ReattachWatcher);

    let result = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;

    assert_eq!(result.status, "cleared_idle_tmux_stale_turn");
    assert!(relay_recovery_status_counts_as_applied(result.status));
    assert!(result.removed_mailbox_token);
    assert_eq!(result.post_mailbox_has_cancel_token, Some(false));
    assert_eq!(
        result.post_mailbox_queue_depth,
        Some(1),
        "the V2 owner's waiting depth"
    );
    assert_eq!(result.reattach_watcher_replaced, Some(true));
    assert!(token.cancelled.load(Ordering::Relaxed));
    assert!(watcher_cancel.load(Ordering::Relaxed));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
    assert!(
        !shared.tmux_watchers.contains_key(&channel),
        "successful guarded clear must remove the retired watcher binding"
    );
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_none(),
        "successful guarded clear must release the mailbox token"
    );
    assert!(
        super::super::inflight::load_inflight_state(&provider, channel.get()).is_none(),
        "successful guarded clear must remove the pinned inflight row before teardown completes"
    );
}

#[tokio::test]
async fn stale_watcher_with_jsonl_progress_rebinds_without_canceling_turn() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_004);
    let user_msg = MessageId::new(4_030_104);
    let tmux = "AgentDesk-codex-4030-jsonl-progress";
    let output_path = root_dir.path().join("jsonl-progress.jsonl");
    std::fs::write(&output_path, "chunk-1").expect("write output fixture");
    let token = start_test_turn(&shared, channel, user_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        4_030_204,
        "watcher-owned active turn".to_string(),
        None,
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        0,
    );
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("save watcher inflight");
    shared.turn_finalizer.register_start(
        super::super::turn_finalizer::TurnKey::new(
            channel,
            state.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        ),
        provider.clone(),
        super::super::inflight::RelayOwnerKind::Watcher,
        &shared,
    );
    let (watcher, _) = test_watcher_handle(tmux, &output_path);
    watcher.last_heartbeat_ts_ms.store(1, Ordering::Release);
    shared.tmux_watchers.insert(channel, watcher);

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(channel.get()),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(user_msg.get()),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(128),
        last_relay_offset: 0,
        unread_bytes: Some(128),
        desynced: true,
        ..snapshot()
    };
    let mut decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    decision.affected.finalizer_turn_id = Some(state.effective_finalizer_turn_id());

    let output_for_task = output_path.clone();
    let progress = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        std::fs::write(&output_for_task, "chunk-1\nchunk-2").expect("append output fixture");
    });
    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await;
    progress.await.expect("jsonl progress task");

    assert!(
        !token.cancelled.load(Ordering::Relaxed),
        "watcher-heartbeat stale plus active JSONL progress is not turn-death evidence"
    );
    let current = super::super::inflight::load_inflight_state(&provider, channel.get())
        .expect("active turn inflight must survive watcher rebind");
    assert_eq!(current.user_msg_id, user_msg.get());
}

#[tokio::test]
async fn fresh_watcher_heartbeat_blocks_destructive_cancel_before_reattach() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_002);
    let user_msg = MessageId::new(4_030_102);
    let tmux = "AgentDesk-codex-4030-fresh-heartbeat";
    let output_path = root_dir.path().join("fresh-heartbeat.jsonl");
    std::fs::write(&output_path, "still growing soon").expect("write output fixture");
    let token = start_test_turn(&shared, channel, user_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        4_030_202,
        "watcher-owned live turn".to_string(),
        None,
        Some(tmux.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        0,
    );
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&state).expect("save watcher inflight");
    shared.turn_finalizer.register_start(
        super::super::turn_finalizer::TurnKey::new(
            channel,
            state.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        ),
        provider.clone(),
        super::super::inflight::RelayOwnerKind::Watcher,
        &shared,
    );
    let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
    shared.tmux_watchers.insert(channel, watcher);

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(channel.get()),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(user_msg.get()),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(128),
        last_relay_offset: 0,
        unread_bytes: Some(128),
        desynced: true,
        ..snapshot()
    };
    let mut decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    decision.affected.finalizer_turn_id = Some(state.effective_finalizer_turn_id());

    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::Manual,
    )
    .await;

    assert!(
        !watcher_cancel.load(Ordering::Relaxed),
        "a fresh heartbeat watcher must never be destructively cancelled"
    );
    assert!(
        !token.cancelled.load(Ordering::Relaxed),
        "fresh-heartbeat gate must preserve the live turn's mailbox token"
    );
    let current = super::super::inflight::load_inflight_state(&provider, channel.get())
        .expect("fresh-heartbeat gate must preserve inflight");
    assert_eq!(current.user_msg_id, user_msg.get());
}

#[tokio::test]
async fn relay_recovery_identity_pin_preserves_t2_started_after_t1_snapshot() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(4_030_003);
    let t1_msg = MessageId::new(4_030_103);
    let t2_msg = MessageId::new(4_030_104);
    let tmux = "AgentDesk-codex-4030-t1-t2";
    let t1_output = root_dir.path().join("t1.jsonl");
    let t2_output = root_dir.path().join("t2.jsonl");
    std::fs::write(&t1_output, "turn one tail").expect("write t1 output fixture");
    std::fs::write(&t2_output, "turn two tail").expect("write t2 output fixture");
    let _t1_token = start_test_turn(&shared, channel, t1_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let mut t1_state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        t1_msg.get(),
        4_030_203,
        "turn one".to_string(),
        None,
        Some(tmux.to_string()),
        Some(t1_output.to_string_lossy().to_string()),
        None,
        0,
    );
    t1_state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&t1_state).expect("save t1 inflight");
    shared.turn_finalizer.register_start(
        super::super::turn_finalizer::TurnKey::new(
            channel,
            t1_state.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        ),
        provider.clone(),
        super::super::inflight::RelayOwnerKind::Watcher,
        &shared,
    );
    let (watcher, _) = test_watcher_handle(tmux, &t1_output);
    watcher.last_heartbeat_ts_ms.store(1, Ordering::Release);
    shared.tmux_watchers.insert(channel, watcher);

    let snapshot = RelayHealthSnapshot {
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some(tmux.to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(channel.get()),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(t1_msg.get()),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(64),
        last_relay_offset: 0,
        unread_bytes: Some(64),
        desynced: true,
        ..snapshot()
    };
    let mut decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    decision.affected.finalizer_turn_id = Some(t1_state.effective_finalizer_turn_id());

    let _ = mailbox_finish_turn(&shared, &provider, channel).await;
    let t2_token = start_test_turn(&shared, channel, t2_msg).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);
    let mut t2_state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        t2_msg.get(),
        4_030_204,
        "turn two".to_string(),
        None,
        Some(tmux.to_string()),
        Some(t2_output.to_string_lossy().to_string()),
        None,
        0,
    );
    t2_state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    super::super::inflight::save_inflight_state(&t2_state).expect("save t2 inflight");
    shared.turn_finalizer.register_start(
        super::super::turn_finalizer::TurnKey::new(
            channel,
            t2_state.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        ),
        provider.clone(),
        super::super::inflight::RelayOwnerKind::Watcher,
        &shared,
    );

    let _ = apply_relay_recovery_decision(
        &registry,
        &shared,
        &provider,
        &decision,
        None,
        RelayRecoveryApplySource::Manual,
    )
    .await;

    assert!(
        !t2_token.cancelled.load(Ordering::Relaxed),
        "T1's pinned recovery decision must no-op instead of canceling T2"
    );
    let current = super::super::inflight::load_inflight_state(&provider, channel.get())
        .expect("T2 inflight must survive the stale T1 recovery apply");
    assert_eq!(current.user_msg_id, t2_msg.get());
    assert_eq!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .active_user_message_id
            .map(|id| id.get()),
        Some(t2_msg.get())
    );
}

#[test]
fn fresh_orphan_shape_is_guarded_by_admission_grace() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(9001),
            mailbox_turn_started_at_ms: Some(1_000),
            ..snapshot()
        },
        RelayStallState::OrphanPendingToken,
        10_000,
    );

    assert_eq!(
        decision.action,
        RelayRecoveryActionKind::ClearOrphanPendingToken
    );
    assert!(!decision.auto_heal.eligible);
    assert_eq!(
        decision.auto_heal.skipped_reason,
        Some("orphan_token_within_admission_grace")
    );
    assert_eq!(decision.evidence.mailbox_turn_started_at_ms, Some(1_000));
}

#[test]
fn old_orphan_shape_remains_auto_heal_eligible() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(9001),
            mailbox_turn_started_at_ms: Some(1_000),
            tmux_alive: Some(false),
            ..snapshot()
        },
        RelayStallState::OrphanPendingToken,
        1_000 + ORPHAN_PENDING_TOKEN_ADMISSION_GRACE.as_millis() as i64,
    );

    assert_eq!(
        decision.action,
        RelayRecoveryActionKind::ClearOrphanPendingToken
    );
    assert!(decision.auto_heal.eligible);
    assert_eq!(decision.auto_heal.skipped_reason, None);

    // Without a reachability ledger only the operator lane keeps this verdict.
    use RelayRecoveryApplySource::{Manual, ProbeAutoHeal, StallWatchdog};
    for (source, kept) in [
        (Manual, true),
        (ProbeAutoHeal, false),
        (StallWatchdog, false),
    ] {
        let mut withheld = decision.clone();
        withhold_orphan_token_clear_without_ledger(&mut withheld, source);
        let reason = (!kept).then_some("axis_b_orphan_token_reachability_unobserved");
        let got = (
            withheld.auto_heal.eligible,
            withheld.auto_heal.skipped_reason,
        );
        assert_eq!(got, (kept, reason), "{source:?}");
    }
}

#[test]
fn unmeasured_non_agentdesk_orphan_token_is_not_retired_after_grace() {
    for tmux_session in [None, Some("plain-shell".to_string())] {
        let decision = plan_relay_recovery(
            &RelayHealthSnapshot {
                mailbox_has_cancel_token: true,
                mailbox_active_user_msg_id: Some(9001),
                mailbox_turn_started_at_ms: Some(1_000),
                tmux_session,
                tmux_alive: None,
                queue_depth: 3,
                ..snapshot()
            },
            RelayStallState::OrphanPendingToken,
            1_000 + ORPHAN_PENDING_TOKEN_ADMISSION_GRACE.as_millis() as i64 + 1_000,
        );

        assert!(!decision.auto_heal.eligible);
        assert_eq!(
            decision.auto_heal.skipped_reason,
            Some("orphan_token_producer_liveness_unmeasured")
        );
    }
}

#[test]
fn token_only_agentdesk_tmux_with_unknown_liveness_stays_protected_after_grace() {
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(9001),
            mailbox_turn_started_at_ms: Some(1_000),
            tmux_session: Some("AgentDesk-codex-token-only".to_string()),
            tmux_alive: None,
            ..snapshot()
        },
        RelayStallState::OrphanPendingToken,
        1_000 + ORPHAN_PENDING_TOKEN_ADMISSION_GRACE.as_millis() as i64,
    );

    assert!(!decision.auto_heal.eligible);
    assert_eq!(
        decision.auto_heal.skipped_reason,
        Some("orphan_token_producer_liveness_unmeasured")
    );
}

#[test]
fn token_only_agentdesk_tmux_confirmed_dead_is_reclaimed_after_grace() {
    // #4569 review regression guard: the AgentDesk-name protection must NOT
    // shield a token whose tmux the probe positively confirmed dead. Removing
    // the `tmux_alive == Some(false)` escape in
    // `eligible_orphan_pending_token_without_admission_grace` re-protects this
    // token forever and wedges the mailbox.
    let decision = plan_relay_recovery(
        &RelayHealthSnapshot {
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(9001),
            mailbox_turn_started_at_ms: Some(1_000),
            tmux_session: Some("AgentDesk-codex-token-only-dead".to_string()),
            tmux_alive: Some(false),
            ..snapshot()
        },
        RelayStallState::OrphanPendingToken,
        1_000 + ORPHAN_PENDING_TOKEN_ADMISSION_GRACE.as_millis() as i64,
    );

    assert_eq!(
        decision.action,
        RelayRecoveryActionKind::ClearOrphanPendingToken
    );
    assert!(decision.auto_heal.eligible);
    assert_eq!(decision.auto_heal.skipped_reason, None);
}

#[test]
fn orphan_token_live_evidence_and_agentdesk_tmux_stay_protected() {
    let live = plan_relay_recovery(
        &RelayHealthSnapshot {
            mailbox_has_cancel_token: true,
            mailbox_turn_started_at_ms: Some(1_000),
            watcher_attached: true,
            ..snapshot()
        },
        RelayStallState::OrphanPendingToken,
        60_000,
    );
    assert!(!live.auto_heal.eligible);
    assert_eq!(
        live.auto_heal.skipped_reason,
        Some("orphan_token_has_live_evidence")
    );

    let protected_tmux = plan_relay_recovery(
        &RelayHealthSnapshot {
            mailbox_has_cancel_token: true,
            mailbox_turn_started_at_ms: Some(1_000),
            tmux_session: Some("AgentDesk-codex-protected".to_string()),
            ..snapshot()
        },
        RelayStallState::OrphanPendingToken,
        60_000,
    );
    assert!(!protected_tmux.auto_heal.eligible);
    assert_eq!(
        protected_tmux.auto_heal.skipped_reason,
        Some("orphan_token_producer_liveness_unmeasured")
    );
}

#[tokio::test]
async fn auto_heal_attempts_are_rate_limited_per_window() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let key = auto_heal_key(
        "codex",
        42,
        RelayRecoveryActionKind::ClearOrphanPendingToken,
        RelayRecoveryApplySource::ProbeAutoHeal,
    );

    assert_eq!(
        reserve_auto_heal_attempt(&key, 1_000, AUTO_HEAL_DEFAULT_MAX_ATTEMPTS_PER_WINDOW),
        Ok(0)
    );
    assert_eq!(
        reserve_auto_heal_attempt(&key, 2_000, AUTO_HEAL_DEFAULT_MAX_ATTEMPTS_PER_WINDOW),
        Err("auto_heal_rate_limited")
    );
    assert_eq!(
        reserve_auto_heal_attempt(
            &key,
            1_000 + AUTO_HEAL_WINDOW_SECS * 1000,
            AUTO_HEAL_DEFAULT_MAX_ATTEMPTS_PER_WINDOW
        ),
        Ok(0)
    );
}

#[tokio::test]
async fn dead_frontier_reattach_gets_one_bounded_retry_only() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let snapshot = RelayHealthSnapshot {
        provider: "codex".to_string(),
        channel_id: 3_779_001,
        active_turn: RelayActiveTurn::Foreground,
        tmux_session: Some("AgentDesk-codex-retry-dead-frontier".to_string()),
        tmux_alive: Some(true),
        watcher_attached: true,
        watcher_owner_channel_id: Some(3_779_001),
        watcher_owns_live_relay: true,
        bridge_inflight_present: true,
        mailbox_has_cancel_token: true,
        mailbox_active_user_msg_id: Some(3_779_101),
        mailbox_turn_started_at_ms: None,
        last_capture_offset: Some(2_048),
        last_relay_offset: 0,
        unread_bytes: Some(2_048),
        desynced: true,
        ..snapshot()
    };
    let decision = plan_relay_recovery(&snapshot, RelayStallState::TmuxAliveRelayDead, 1_000);
    let key = auto_heal_key(
        &decision.provider,
        decision.channel_id,
        decision.action,
        RelayRecoveryApplySource::Manual,
    );

    assert_eq!(decision.action, RelayRecoveryActionKind::ReattachWatcher);
    assert!(decision.auto_heal.eligible);
    assert_eq!(
        decision.auto_heal.max_attempts_per_window,
        AUTO_HEAL_DEAD_FRONTIER_REATTACH_MAX_ATTEMPTS_PER_WINDOW
    );
    assert_eq!(decision.auto_heal.remaining_attempts, 2);
    assert_eq!(
        reserve_auto_heal_attempt(&key, 1_000, decision.auto_heal.max_attempts_per_window),
        Ok(1)
    );
    assert_eq!(
        reserve_auto_heal_attempt(&key, 2_000, decision.auto_heal.max_attempts_per_window),
        Ok(0),
        "a still-dead relay frontier gets one bounded non-destructive reattach retry"
    );
    assert_eq!(
        reserve_auto_heal_attempt(&key, 3_000, decision.auto_heal.max_attempts_per_window),
        Err("auto_heal_rate_limited")
    );

    let progressed = plan_relay_recovery(
        &RelayHealthSnapshot {
            last_relay_ts_ms: Some(2_500),
            last_relay_offset: 512,
            unread_bytes: Some(1_536),
            ..snapshot.clone()
        },
        RelayStallState::TmuxAliveRelayDead,
        3_000,
    );
    assert_eq!(
        progressed.auto_heal.max_attempts_per_window, AUTO_HEAL_DEFAULT_MAX_ATTEMPTS_PER_WINDOW,
        "once the relay frontier advances, reattach returns to the default limiter"
    );
    assert_eq!(progressed.auto_heal.remaining_attempts, 0);
    // Primary planning and actual admission use the same captured request time.
    let window_ms = AUTO_HEAL_WINDOW_SECS * 1_000;
    let max = decision.auto_heal.max_attempts_per_window;
    let state = RelayStallState::TmuxAliveRelayDead;
    for (boundary_ms, reason) in [
        (1_000 + window_ms, "auto_heal_rate_limited"),
        (1_001 + 2 * window_ms, "auto_heal_failure_backoff"),
    ] {
        let before = plan_relay_recovery(&snapshot, state, boundary_ms - 1);
        assert_eq!(before.action, RelayRecoveryActionKind::ReattachWatcher);
        assert!(before.auto_heal.eligible);
        assert_eq!(before.auto_heal.remaining_attempts, 0);
        assert_eq!(before.auto_heal.skipped_reason, None);
        assert_eq!(
            reserve_auto_heal_attempt(&key, boundary_ms - 1, max),
            Err(reason)
        );
        let after = plan_relay_recovery(&snapshot, state, boundary_ms);
        assert_eq!(after.action, RelayRecoveryActionKind::ReattachWatcher);
        assert!(after.auto_heal.eligible);
        assert_eq!(after.auto_heal.remaining_attempts, max);
        assert_eq!(reserve_auto_heal_attempt(&key, boundary_ms, max), Ok(1));
        if boundary_ms == 1_000 + window_ms {
            super::auto_heal_attempts::record_auto_heal_confirm_failure(&key, boundary_ms + 1);
        }
    }
}

#[tokio::test]
async fn auto_apply_preserves_fresh_admission_token() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, _root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(3_360_001);
    let token = start_test_turn(&shared, channel, MessageId::new(91)).await;
    shared.restart.global_active.store(1, Ordering::Relaxed);

    let response = auto_apply_relay_recovery_for_shared(
        &registry,
        shared.clone(),
        &provider,
        channel.get(),
        RelayRecoveryActionKind::ClearOrphanPendingToken,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await
    .expect("fresh admission auto-heal should evaluate");

    assert!(!response.applied);
    assert!(response.skipped);
    assert_eq!(
        response.decision.action,
        RelayRecoveryActionKind::ClearOrphanPendingToken
    );
    assert_eq!(
        response.decision.auto_heal.skipped_reason,
        Some("orphan_token_within_admission_grace")
    );
    assert_eq!(response.decision.evidence.tmux_alive, None);
    assert!(
        response
            .decision
            .evidence
            .mailbox_turn_started_at_ms
            .is_some()
    );
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_some()
    );
    assert!(!token.cancelled.load(Ordering::Relaxed));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);

    let manual = auto_apply_relay_recovery_for_shared(
        &registry,
        shared.clone(),
        &provider,
        channel.get(),
        RelayRecoveryActionKind::ClearOrphanPendingToken,
        RelayRecoveryApplySource::Manual,
    )
    .await
    .expect("fresh manual recovery should evaluate");
    assert!(!manual.applied);
    assert_eq!(
        manual.decision.auto_heal.skipped_reason,
        Some("orphan_token_within_admission_grace")
    );
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_some()
    );
    assert!(!token.cancelled.load(Ordering::Relaxed));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_redrive_reattach_stays_eligible_with_unreadable_reachability_operand() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, root_dir) = isolated_agentdesk_root();
    if !crate::services::platform::tmux::is_available() {
        eprintln!("skipping axis-B redrive witness: tmux unavailable");
        return;
    }

    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(5_464_501);
    let user_msg = MessageId::new(5_464_502);
    let tmux = format!("AgentDesk-codex-5464-redrive-{}", std::process::id());
    let _ =
        crate::services::platform::tmux::kill_session(&tmux, "#5464 axis-B redrive fixture reset");
    assert!(
        crate::services::platform::tmux::create_session(&tmux, None, "sleep 60")
            .expect("start redrive tmux fixture")
            .status
            .success()
    );
    let output = root_dir.path().join("axis-b-redrive.jsonl");
    std::fs::write(
        &output,
        "{\"type\":\"thread.started\",\"thread_id\":\"axis-b-redrive\"}\n",
    )
    .expect("write redrive transcript fixture");
    let output_len = std::fs::metadata(&output)
        .expect("redrive transcript metadata")
        .len();
    let token = start_test_turn(&shared, channel, user_msg).await;
    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        user_msg.get(),
        user_msg.get() + 1,
        "axis-B redrive".to_string(),
        Some("axis-b-redrive-session".to_string()),
        Some(tmux.clone()),
        Some(output.to_string_lossy().to_string()),
        None,
        output_len,
    );
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    state.turn_nonce = token.turn_nonce().map(str::to_string);
    let stale_at = (chrono::Local::now() - chrono::Duration::minutes(30))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    state.started_at = stale_at.clone();
    state.updated_at = stale_at;
    super::super::inflight::save_inflight_state(&state).expect("seed redrive inflight row");
    let (watcher, _) = test_watcher_handle(&tmux, &output);
    watcher
        .last_heartbeat_ts_ms
        .store(0, std::sync::atomic::Ordering::Relaxed);
    shared.tmux_watchers.insert(channel, watcher);
    let ledger_path = root_dir
        .path()
        .join("runtime")
        .join("discord_reachability_ledger")
        .join(provider.as_str())
        .join(format!("{}.json", channel.get()));
    std::fs::create_dir_all(ledger_path.parent().expect("ledger parent"))
        .expect("create reachability ledger directory");
    std::fs::write(&ledger_path, "{}")
        .expect("seed present but unreadable reachability ledger operand");

    let response = auto_apply_relay_recovery_for_shared_at(
        &registry,
        shared.clone(),
        &provider,
        channel.get(),
        RelayRecoveryActionKind::ReattachWatcher,
        RelayRecoveryApplySource::ProbeAutoHeal,
        chrono::Utc::now().timestamp_millis(),
    )
    .await
    .expect("probe redrive should evaluate");
    assert_eq!(
        response.decision.action,
        RelayRecoveryActionKind::ReattachWatcher
    );
    assert!(
        response.decision.auto_heal.eligible,
        "the actual redrive fixture must reach reattach eligibility"
    );
    assert!(!token.cancelled.load(Ordering::Relaxed));

    let _ = crate::services::platform::tmux::kill_session(
        &tmux,
        "#5464 axis-B redrive fixture cleanup",
    );
    super::super::inflight::clear_inflight_state(&provider, channel.get());
}

#[tokio::test]
async fn manual_relay_recovery_plans_and_admits_on_one_captured_instant() {
    // #5464 P2-1: `run_relay_recovery` hands ONE captured instant to both
    // planning and admission. The retired axis-B observer re-read the clock
    // between them and refreshed the Manual auto-heal window against the later
    // time. Every instant here is passed explicitly and sits AHEAD of the wall
    // clock, so a re-read would land ~30s behind the first reservation instead
    // of a full window past it: the window would not roll and the third request
    // would be refused. That is what makes this behavioral, not lexical.
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, _root_dir) = isolated_agentdesk_root();
    #[cfg(unix)]
    let _tmux = crate::services::discord::relay_recovery::tests::orphan_token_finish::MissingSessionTmux::new_after_shared_test_env_lock();
    #[cfg(not(unix))]
    if !crate::services::platform::tmux::is_available() {
        eprintln!("skipping manual plan/admit instant: tmux unavailable");
        return;
    }
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let channel = ChannelId::new(3_360_010);
    let window_ms = AUTO_HEAL_WINDOW_SECS * 1_000;
    let reg = &registry;
    let who = Some(provider.as_str());
    let dead_session = format!("plain-shell-3360010-dead-{}", std::process::id());

    start_test_turn(&shared, channel, MessageId::new(96))
        .await
        .bind_unmanaged_session_name(&dead_session);
    // ORDER MATTERS: capture `base_ms` only AFTER the turn exists. The mailbox
    // stamps `turn_started_at` from the wall clock, and admission refuses while
    // `base_ms - turn_started_at_ms < ORPHAN_PENDING_TOKEN_ADMISSION_GRACE`.
    // Reading the clock first lets any millisecond tick between the two make
    // the age fall one below the grace and turn the first reclaim into a skip,
    // which would look exactly like a plan/admit instant-split regression.
    let base_ms = chrono::Utc::now().timestamp_millis()
        + ORPHAN_PENDING_TOKEN_ADMISSION_GRACE.as_millis() as i64;
    let first = run_relay_recovery_at(reg, who, channel.get(), true, base_ms)
        .await
        .expect("first manual recovery should evaluate");
    assert!(first.applied, "a fresh-window manual reclaim must apply");

    // Still inside the window the first reservation opened at `base_ms`.
    start_test_turn(&shared, channel, MessageId::new(97))
        .await
        .bind_unmanaged_session_name(&dead_session);
    let inside = run_relay_recovery_at(reg, who, channel.get(), true, base_ms + window_ms - 1)
        .await
        .expect("in-window manual recovery should evaluate");
    assert!(!inside.applied);
    assert_eq!(
        inside.decision.auto_heal.skipped_reason,
        Some("auto_heal_rate_limited"),
        "the Manual lane budget is one attempt per window"
    );

    // Exactly one window later: this admits only because planning and admission
    // both read the instant passed in.
    let rolled = run_relay_recovery_at(reg, who, channel.get(), true, base_ms + window_ms)
        .await
        .expect("rolled-window manual recovery should evaluate");
    assert_eq!(rolled.decision.auto_heal.skipped_reason, None);
    assert!(
        rolled.applied,
        "a request planned in the next window must be admitted in that window"
    );
}

#[tokio::test]
async fn automatic_orphan_token_reclaim_refuses_an_unmeasured_producer() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, _root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;

    // The watchdog lane nulls the probed liveness before planning, so it now
    // lands on the same unmeasured refusal as the probe lane.
    for (channel, message, source) in [
        (3_360_002, 92, RelayRecoveryApplySource::ProbeAutoHeal),
        (3_360_005, 94, RelayRecoveryApplySource::StallWatchdog),
    ] {
        let channel = ChannelId::new(channel);
        let token = start_test_turn(&shared, channel, MessageId::new(message)).await;
        shared.restart.global_active.store(1, Ordering::Relaxed);
        for attempt in 0..2 {
            let response = auto_apply_relay_recovery_for_shared_at(
                &registry,
                shared.clone(),
                &provider,
                channel.get(),
                RelayRecoveryActionKind::ClearOrphanPendingToken,
                source,
                chrono::Utc::now().timestamp_millis()
                    + ORPHAN_PENDING_TOKEN_ADMISSION_GRACE.as_millis() as i64,
            )
            .await
            .expect("orphan token auto-heal should evaluate");

            assert!(response.skipped, "{source:?} attempt {attempt}");
            assert!(!response.applied);
            assert_eq!(
                response.decision.auto_heal.skipped_reason,
                Some("orphan_token_producer_liveness_unmeasured"),
                "a refusal spends no budget, so a repeat is refused, not rate-limited"
            );
        }
        assert!(
            super::super::mailbox_snapshot(&shared, channel)
                .await
                .cancel_token
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &token)),
            "{source:?} must leave the unmeasured token untouched"
        );
        assert!(!token.cancelled.load(Ordering::Relaxed));
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn auto_apply_is_limited_to_requested_action_kind() {
    let _guard = auto_heal_test_lock().lock().await;
    clear_auto_heal_attempts_for_tests();
    let (_root_guard, _root_dir) = isolated_agentdesk_root();
    let provider = ProviderKind::Codex;
    let (registry, shared) = registry_with_shared(provider.clone()).await;
    let parent = ChannelId::new(3_360_003);
    let thread = ChannelId::new(3_360_004);
    shared.dispatch.thread_parents.insert(parent, thread);

    let response = auto_apply_relay_recovery_for_shared(
        &registry,
        shared.clone(),
        &provider,
        parent.get(),
        RelayRecoveryActionKind::ClearOrphanPendingToken,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await
    .expect("stale thread proof decision should evaluate");

    assert!(response.skipped);
    assert_eq!(
        response.decision.action,
        RelayRecoveryActionKind::ClearStaleThreadProof
    );
    assert_eq!(
        response.decision.auto_heal.skipped_reason,
        Some("auto_heal_action_not_allowed")
    );
    assert!(
        shared.dispatch.thread_parents.contains_key(&parent),
        "auto orphan cleanup must not apply other recovery action kinds"
    );
}

// #3668 F2: the destructive idle-tmux clear must not drop a final answer that
// is still persisted in JSONL after `last_offset`. The guard reads the same
// offset slice via `extract_response_from_output_pub`; when it yields
// non-empty text the caller skips the destructive clear (rebind fall-
// through). When the tail is genuinely empty the guard is silent and the
// existing clear behavior is preserved.
pub(in crate::services::discord) struct AgentdeskRootGuard {
    previous: Option<std::ffi::OsString>,
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}
impl Drop for AgentdeskRootGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn write_inflight_with_output(
    provider: &ProviderKind,
    channel_id: u64,
    output_path: &std::path::Path,
    last_offset: u64,
    jsonl_body: &str,
) {
    std::fs::write(output_path, jsonl_body).expect("write output jsonl");
    let state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel_id,
        Some("adk-cdx".to_string()),
        7,
        777,
        7777,
        "hello".to_string(),
        None,
        Some(format!("AgentDesk-codex-adk-cdx-{channel_id}")),
        Some(output_path.to_string_lossy().to_string()),
        None,
        last_offset,
    );
    // full_response stays empty (streaming guard would pass): F2 reproduces
    // the empty-stream + JSONL-terminal-answer asymmetry exactly.
    assert!(state.full_response.is_empty());
    super::super::inflight::save_inflight_state(&state).expect("save inflight");
}

fn set_output_mtime_age(output_path: &std::path::Path, age: std::time::Duration) {
    let modified = std::time::SystemTime::now()
        .checked_sub(age)
        .expect("mtime before now");
    filetime::set_file_mtime(output_path, filetime::FileTime::from_system_time(modified))
        .expect("set output mtime");
}

#[test]
fn idle_tmux_snapshot_missing_output_path_denies_claude_tui_but_keeps_legacy_pane_fallback() {
    let provider = ProviderKind::Claude;
    let channel_id = 4_997_004;
    let mut state = super::super::inflight::InflightTurnState::new(
        provider.clone(),
        channel_id,
        None,
        1,
        4_997_005,
        4_997_006,
        "freshly seeded ClaudeTui turn".to_string(),
        None,
        Some("AgentDesk-claude-4997-idle-tmux".to_string()),
        None,
        None,
        0,
    );
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    assert!(state.full_response.is_empty());
    assert_eq!(state.last_offset, 0);
    assert!(
        !idle_tmux_repair_snapshot_ready_for_input(
            &provider,
            channel_id,
            "AgentDesk-claude-4997-idle-tmux",
            &state,
            |_tmux, _provider| true,
        ),
        "missing ClaudeTui runtime output must override a ready pane fallback"
    );

    for blank_output_path in ["", "   "] {
        state.output_path = Some(blank_output_path.to_string());
        assert!(
            !idle_tmux_repair_snapshot_ready_for_input(
                &provider,
                channel_id,
                "AgentDesk-claude-4997-idle-tmux",
                &state,
                |_tmux, _provider| true,
            ),
            "blank ClaudeTui runtime output must override a ready pane fallback: {blank_output_path:?}"
        );
    }

    state.runtime_kind =
        Some(crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper);
    for blank_output_path in [None, Some(""), Some("   ")] {
        state.output_path = blank_output_path.map(str::to_string);
        assert!(
            idle_tmux_repair_snapshot_ready_for_input(
                &provider,
                channel_id,
                "AgentDesk-claude-4997-idle-tmux",
                &state,
                |_tmux, _provider| true,
            ),
            "non-ClaudeTui blank output must retain the existing ready pane fallback: {blank_output_path:?}"
        );
    }
}

#[test]
fn frozen_busy_jsonl_never_becomes_idle_merely_from_elapsed_time() {
    let _guard = auto_heal_test_lock().blocking_lock();
    let (_root_guard, temp) = isolated_agentdesk_root();

    let provider = ProviderKind::Claude;
    let channel_id = 4_030_501;
    let output_path = temp.path().join("frozen-busy-ready.jsonl");
    let body = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"streaming tail without terminator\"}]}}\n";
    write_inflight_with_output(&provider, channel_id, &output_path, body.len() as u64, body);
    set_output_mtime_age(&output_path, std::time::Duration::from_secs(20 * 60));

    assert!(
        !idle_tmux_repair_ready_for_input_with_pane_probe(
            &provider,
            channel_id,
            "tmux-4030-frozen-ready",
            |_tmux, _provider| true,
        ),
        "a quiet long-running provider must survive even if its pane looks ready"
    );
}

#[tokio::test]
async fn rowless_claude_idle_repair() {
    orphan_token_finish::check_rowless_claude_idle_repair().await;
}

#[test]
fn frozen_busy_jsonl_keeps_deny_when_pane_still_busy() {
    let _guard = auto_heal_test_lock().blocking_lock();
    let (_root_guard, temp) = isolated_agentdesk_root();

    let provider = ProviderKind::Claude;
    let channel_id = 4_030_502;
    let output_path = temp.path().join("frozen-busy-pane-busy.jsonl");
    let body = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"live long-running tool call\"}]}}\n";
    write_inflight_with_output(&provider, channel_id, &output_path, body.len() as u64, body);
    set_output_mtime_age(&output_path, std::time::Duration::from_secs(20 * 60));

    assert!(
        !idle_tmux_repair_ready_for_input_with_pane_probe(
            &provider,
            channel_id,
            "tmux-4030-frozen-busy",
            |_tmux, _provider| false,
        ),
        "a frozen Busy JSONL still denies while the live pane is not ready"
    );
}

#[test]
fn idle_tmux_repair_guard_detects_tail_answer_after_offset() {
    let _guard = auto_heal_test_lock().blocking_lock();
    let (_root_guard, temp) = isolated_agentdesk_root();

    let provider = ProviderKind::Codex;
    let channel_id = 3_668_001;
    let output_path = temp.path().join("out.jsonl");

    // A leading pre-offset record (consumed) followed by a terminal answer
    // record after `last_offset`. `last_offset` points past the first line so
    // only the final answer remains in the extracted slice.
    let pre = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"old\"}]}}\n";
    let post = "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"FINAL ANSWER\"}\n";
    let last_offset = pre.len() as u64;
    write_inflight_with_output(
        &provider,
        channel_id,
        &output_path,
        last_offset,
        &format!("{pre}{post}"),
    );
    let state = super::super::inflight::load_inflight_state(&provider, channel_id)
        .expect("tail-answer guard fixture must save an inflight row");

    assert!(
        idle_tmux_repair_has_unrelayed_tail_answer(&state),
        "JSONL terminal answer after last_offset must block destructive clear"
    );
}

#[test]
fn idle_tmux_repair_guard_silent_when_tail_empty() {
    let _guard = auto_heal_test_lock().blocking_lock();
    let (_root_guard, temp) = isolated_agentdesk_root();

    let provider = ProviderKind::Codex;
    let channel_id = 3_668_002;
    let output_path = temp.path().join("out.jsonl");

    // Only a pre-offset record exists; nothing relayable remains after
    // `last_offset`, so the guard stays silent and the existing destructive
    // clear behavior is preserved (behavior-preserving regression guard).
    let body = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"old\"}]}}\n";
    let last_offset = body.len() as u64;
    write_inflight_with_output(&provider, channel_id, &output_path, last_offset, body);
    let state = super::super::inflight::load_inflight_state(&provider, channel_id)
        .expect("empty-tail guard fixture must save an inflight row");

    assert!(
        !idle_tmux_repair_has_unrelayed_tail_answer(&state),
        "empty JSONL tail must not block the existing destructive clear path"
    );
}

#[test]
fn idle_tmux_repair_guard_silent_when_partial_text_has_no_terminal_result() {
    // #3668 codex r3: a hung/desynced turn that emitted partial assistant
    // text after `last_offset` but NO terminal `result` record must NOT
    // suppress the destructive clear — otherwise the watchdog would skip it
    // every tick forever (recovery only advances the offset on terminal
    // success). The guard requires success-result completion evidence.
    let _guard = auto_heal_test_lock().blocking_lock();
    let (_root_guard, temp) = isolated_agentdesk_root();

    let provider = ProviderKind::Codex;
    let channel_id = 3_668_003;
    let output_path = temp.path().join("out.jsonl");

    let pre = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"old\"}]}}\n";
    let post = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"partial, still streaming...\"}]}}\n";
    let last_offset = pre.len() as u64;
    write_inflight_with_output(
        &provider,
        channel_id,
        &output_path,
        last_offset,
        &format!("{pre}{post}"),
    );
    let state = super::super::inflight::load_inflight_state(&provider, channel_id)
        .expect("partial-tail guard fixture must save an inflight row");

    assert!(
        !idle_tmux_repair_has_unrelayed_tail_answer(&state),
        "partial assistant text without a terminal success result must not block force-clean"
    );
}
