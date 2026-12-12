use super::{
    RelaySlotGuard, RestoredWatcherTurn, SessionBoundRelayAckOutcome,
    WATCHER_RELAY_EMISSION_TIMEOUT, WatcherTerminalKind, WatcherTerminalRewindSeedInput,
    committed_anchor_cleanup_is_stale_for_newer_turn,
    discard_restored_response_seed_before_no_inflight_terminal_relay, local_cmd_no_output,
    mark_watcher_terminal_delivery_committed, merge_persisted_rollover_frozen_msg_ids,
    reacquire_watcher_inflight_for_active_stream, refresh_watcher_turn_identity,
    terminal_relay_decision, watcher_batch_contains_assistant_event,
    watcher_batch_contains_relayable_response,
    watcher_fallback_edit_failure_can_delete_original_placeholder,
    watcher_fresh_idle_session_bound_retry_plan, watcher_handle_no_dispatch_post_work_idle_body,
    watcher_relay_emission_timeout_failure_plan, watcher_relay_emission_with_timeout,
    watcher_should_direct_send_after_session_bound_ack,
    watcher_should_reclaim_orphan_turn_placeholder,
    watcher_stream_seed_after_restored_seed_discard, watcher_terminal_response_for_direct_send,
    watcher_terminal_rewind_seed,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::InflightTurnState;
use crate::services::discord::inflight::{InflightTurnIdentity, RelayOwnerKind, TurnSource};
use crate::services::discord::replace_outcome_policy::{
    WatcherRewindAttemptDisposition, WatcherSendFailureClass,
    classify_watcher_send_failure_message, watcher_full_send_failure_retry_plan,
    watcher_rewind_attempt_disposition, watcher_send_failure_retry_plan,
};
use crate::services::discord::{mailbox_snapshot, mailbox_try_start_turn};
use crate::services::provider::{CancelToken, ProviderKind};
use serenity::all::{ChannelId, Http, MessageId, UserId};

struct AgentdeskRootGuard(Option<std::ffi::OsString>);

impl AgentdeskRootGuard {
    fn set(path: &std::path::Path) -> Self {
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", path) };
        Self(previous)
    }
}

impl Drop for AgentdeskRootGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

#[test]
fn persisted_bridge_frozen_prefix_ids_merge_into_watcher_cleanup_list() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let tmux_session_name = "AgentDesk-claude-adk-cc";
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        42,
        Some("adk-cc".to_string()),
        7,
        1001,
        1002,
        "prompt".to_string(),
        Some("session".to_string()),
        Some(tmux_session_name.to_string()),
        Some("/tmp/out.jsonl".to_string()),
        None,
        64,
    );
    state.streaming_rollover_frozen_msg_ids = vec![10, 11];
    let mut local = vec![MessageId::new(10)];

    merge_persisted_rollover_frozen_msg_ids(&mut local, Some(&state), tmux_session_name);

    assert_eq!(local, vec![MessageId::new(10), MessageId::new(11)]);
}

// #3169 P1: a self-paced loop turn (`user_msg_id == 0`) must now set
// `terminal_delivery_committed` on a fully-anchored completion. The original
// guard rejected every `user_msg_id == 0` turn, so loop sessions never got the
// architectural signal the #3126 stall-watchdog guard relies on (death #1).
#[test]
fn watcher_terminal_delivery_commit_marks_loop_turn_with_zero_user_msg_id() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(987_3169);
    let tmux_session_name = "AgentDesk-claude-adk-cc";
    let mut state = InflightTurnState::new(
        provider.clone(),
        channel_id.get(),
        Some("adk-cc".to_string()),
        42,
        0, // user_msg_id == 0 -> self-paced loop turn (no anchored Discord message)
        1002,
        "loop prompt".to_string(),
        Some("session-3169".to_string()),
        Some(tmux_session_name.to_string()),
        Some("/tmp/agentdesk-3169-output.jsonl".to_string()),
        None,
        64,
    );
    state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    state.turn_start_offset = Some(64);
    crate::services::discord::inflight::save_inflight_state(&state).expect("save inflight");
    let identity = crate::services::discord::inflight::InflightTurnIdentity::from_state(&state);
    assert_eq!(identity.user_msg_id, 0, "fixture is a loop turn");

    assert!(
        mark_watcher_terminal_delivery_committed(
            &provider,
            channel_id,
            tmux_session_name,
            (Some(&identity), false, false),
            "loop delivered response",
            64,
            Some(7),
            128,
            None,
        ),
        "a fully-anchored loop turn (user_msg_id == 0) must commit"
    );

    let persisted =
        crate::services::discord::inflight::load_inflight_state(&provider, channel_id.get())
            .expect("load inflight");
    assert!(
        persisted.terminal_delivery_committed,
        "loop turn must set terminal_delivery_committed for the #3126 guard"
    );

    // A loop turn whose frame-carried `turn_start_offset` is missing cannot be
    // safely disambiguated from a sibling same-second loop turn, so it is still
    // skipped (NOT a blanket relaxation).
    crate::services::discord::inflight::clear_inflight_state(&provider, channel_id.get());
    crate::services::discord::inflight::save_inflight_state(&state).expect("re-save inflight");
    let mut unanchored_identity = identity.clone();
    unanchored_identity.turn_start_offset = None;
    assert!(
        !mark_watcher_terminal_delivery_committed(
            &provider,
            channel_id,
            tmux_session_name,
            (Some(&unanchored_identity), false, false),
            "loop delivered response",
            64,
            Some(7),
            128,
            None,
        ),
        "a loop turn without a known turn_start_offset must NOT commit"
    );
}

// #3107 codex re-review (P1): the re-acquire must NOT clobber a REAL inflight
// that the intake path created on the same (provider, channel) between the
// (now removed) preflight check and the write. With the atomic
// compare-and-set save the concurrent intake inflight always wins and the
// re-acquire degrades to a no-op.
#[test]
fn reacquire_watcher_inflight_does_not_clobber_concurrent_intake_inflight() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(987_31071);
    let tmux_session_name = "AgentDesk-claude-adk-cc";
    let output_path = "/tmp/agentdesk-3107-cas-output.jsonl";

    // Simulate the intake path having already created a REAL user-authored
    // inflight (non-zero user_msg_id) for a brand new turn on this channel.
    let real = InflightTurnState::new(
        provider.clone(),
        channel_id.get(),
        Some("adk-cc".to_string()),
        777,    // request_owner_user_id
        12_345, // user_msg_id — a REAL Discord user turn
        54_321, // current_msg_id
        "real turn".to_string(),
        None,
        Some(tmux_session_name.to_string()),
        Some(output_path.to_string()),
        None,
        999,
    );
    crate::services::discord::inflight::save_inflight_state(&real)
        .expect("seed real intake inflight");

    // The watcher-owned re-acquire must see the row and no-op (intake wins).
    assert!(
        !reacquire_watcher_inflight_for_active_stream(
            &provider,
            channel_id,
            tmux_session_name,
            output_path,
            128,
            Some(MessageId::new(5_555)),
            Some(MessageId::new(6_666)),
            None,
        ),
        "re-acquire must no-op when a concurrent intake inflight exists"
    );

    let persisted =
        crate::services::discord::inflight::load_inflight_state(&provider, channel_id.get())
            .expect("intake inflight must survive");
    assert_eq!(
        persisted.user_msg_id, 12_345,
        "the legitimate intake turn must NOT be overwritten by the synthetic re-acquire"
    );
    assert_eq!(persisted.current_msg_id, 54_321);
}

// #3419 R3 (codex HIGH): the turn-stealing regression. A STALE turn A times
// out while a NEWER turn B is the LIVE mailbox active-turn (token) owner. The
// production timeout guard now consults `watcher_timeout_finalize_decision`
// with A's PINNED `startup_inflight_snapshot` and the mailbox's CURRENT
// `active_user_message_id` (= B): they MISMATCH, so the decision is `Skip` and
// the guard NEVER calls the finalizer — B's cancel_token and inflight survive.
// Then the POSITIVE case: the watcher's OWN pinned turn (still the mailbox
// token holder) times out → `Finalize` releases its token + drains the queue.
//
// This is the real-state regression: we start B in the mailbox (token live)
// and assert via the production decision that A's timeout does not steal B.

// #3419 R3 (codex HIGH — the re-acquire id-0 wedge drain): turn A is the live
// mailbox token holder, but `reacquire_watcher_inflight_for_active_stream`
// minted a `user_msg_id == 0` synthetic inflight on disk (A lost its row
// mid-stream). R2 keyed the decision on the on-disk row → pinned A (nonzero)
// mismatched id-0 → Skip → A's token stayed WEDGED. R3 keys on the mailbox
// active id (still A) → Finalize: A drains (token released, queued follow-up
// admitted) and a DIFFERENT turn is never stolen.

// #3419 R3 (codex HIGH): the id-0 escape — a synthetic / re-acquired
// watcher-owned PINNED turn (user_msg_id == 0, no mailbox token) must NEVER
// drive an id-0 finalize from the timeout path. The decision is always `Skip`
// regardless of the mailbox active id.

// #3016 test helper: a real, non-stale watcher handle so the registry slot
// exists for the finalize. Mirrors the `live_watcher_handle` builder in
// mod.rs's registry tests. (#3016 phase-5b2: the `mailbox_finalize_owed`
// field has been removed, so the helper no longer carries that flag.)
fn test_watcher_handle(tmux_session_name: &str) -> crate::services::discord::TmuxWatcherHandle {
    crate::services::discord::TmuxWatcherHandle {
        tmux_session_name: tmux_session_name.to_string(),
        output_path: format!("/tmp/{tmux_session_name}.jsonl"),
        paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        resume_offset: std::sync::Arc::new(std::sync::Mutex::new(None)),
        cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        pause_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        turn_delivered: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        last_heartbeat_ts_ms: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(
            crate::services::discord::tmux_watcher_now_ms(),
        )),
    }
}

#[test]
fn pre_panel_release_decrements_before_same_channel_followup_claims() {
    use std::sync::atomic::Ordering;

    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    runtime.block_on(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(987_4106);
        let tmux_session_name = "AgentDesk-claude-adk-cc-9874106";
        let turn_a = 4_106_001;
        let turn_b = 4_106_002;

        shared
            .tmux_watchers
            .insert(channel_id, test_watcher_handle(tmux_session_name));

        assert!(
            mailbox_try_start_turn(
                &shared,
                channel_id,
                std::sync::Arc::new(CancelToken::new()),
                UserId::new(42),
                MessageId::new(turn_a),
            )
            .await
        );
        crate::services::discord::increment_global_active(&shared, "test_turn_a_start");
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);

        assert!(super::should_submit_restored_watcher_finalize(
            false, turn_a
        ));
        // #4106 review-fix: the early release must ALSO run the finalizer's
        // D-side channel cleanup (the late do_finalize will guarded-miss and skip
        // it). Seed a channel role override and assert the hoist clears it.
        shared
            .dispatch
            .role_overrides
            .insert(channel_id, ChannelId::new(555_4106));
        assert!(
            super::release_restored_watcher_active_turn_before_panel_edit(
                &shared, &provider, Some(crate::services::discord::turn_finalizer::TurnKey::new(
                    channel_id, turn_a, shared.restart.current_generation)),
            )
            .await,
            "the pre-panel hoist must release and decrement turn A before the awaited edit"
        );
        assert_eq!(
            shared.restart.global_active.load(Ordering::Relaxed),
            0,
            "turn A's global_active count is gone before the panel edit can race"
        );
        assert!(
            !shared.dispatch.role_overrides.contains_key(&channel_id),
            "the pre-panel hoist must run turn A's D-side channel cleanup (role override removed), not just the decrement"
        );

        // Test double for the awaited Discord status-panel edit: while it is
        // suspended, a same-channel follow-up claims the mailbox slot.
        let (panel_started_tx, panel_started_rx) = tokio::sync::oneshot::channel();
        let (panel_done_tx, panel_done_rx) = tokio::sync::oneshot::channel();
        let panel_edit = tokio::spawn(async move {
            let _ = panel_started_tx.send(());
            panel_done_rx.await.expect("panel edit released");
        });
        panel_started_rx.await.expect("panel edit started");

        assert!(
            mailbox_try_start_turn(
                &shared,
                channel_id,
                std::sync::Arc::new(CancelToken::new()),
                UserId::new(43),
                MessageId::new(turn_b),
            )
            .await,
            "the follow-up should be able to claim the mailbox during the panel await"
        );
        crate::services::discord::increment_global_active(&shared, "test_turn_b_start");
        assert_eq!(
            shared.restart.global_active.load(Ordering::Relaxed),
            1,
            "only the follow-up turn should be counted while the panel edit is in flight"
        );
        panel_done_tx.send(()).expect("release panel edit");
        panel_edit.await.expect("panel edit task");

        let drove_late_a = super::finish_restored_watcher_active_turn(
            &shared,
            &provider,
            channel_id,
            turn_a,
            false,
            true,
            false,
            None,
            "pre_panel_release_race_late_turn_a_finalize",
        )
        .await;
        assert!(drove_late_a);
        assert_eq!(
            shared.restart.global_active.load(Ordering::Relaxed),
            1,
            "turn A's late finalizer must not double-decrement turn B's active count"
        );
        assert!(
            mailbox_snapshot(&shared, channel_id)
                .await
                .cancel_token
                .is_some(),
            "turn B remains the live active mailbox owner after turn A's late finalize"
        );

        super::finish_restored_watcher_active_turn(
            &shared,
            &provider,
            channel_id,
            turn_b,
            false,
            true,
            false,
            None,
            "pre_panel_release_race_turn_b_finalize",
        )
        .await;
        assert_eq!(
            shared.restart.global_active.load(Ordering::Relaxed),
            0,
            "after the follow-up finalizes, global_active returns to zero with no permanent leak"
        );
    });
}

// #3016 codex R1 (wrong-turn finalize guard). Companion to the decouple
// test above. Exercises the SAFETY PROPERTY the Issue-1 call-site fix
// depends on: once `normal_completion = true` finalizes UNCONDITIONALLY,
// the id handed to the finalizer must name the SAME turn the watcher just
// completed — otherwise a stale/follow-up id would `finish_turn_if_matches`
// and release the WRONG (newer) live turn.
//
// Scenario: turn A (id 3001) is finalized correctly; then a NEWER turn B
// (id 4002) becomes the live active turn; a stale normal-completion submit
// that mistakenly carries turn A's id (3001) must NOT release turn B. The
// call site avoids this by deriving the id from the turn-PINNED pre-relay
// snapshot (falling back to 0), but the finalizer's exact-id match is the
// backstop this asserts.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn stale_normal_completion_does_not_release_newer_active_turn() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(987_3017);
    let tmux_session_name = "AgentDesk-claude-adk-cc-9873017";

    // Real watcher handle so the finalize acts on an actual registry slot.
    shared
        .tmux_watchers
        .insert(channel_id, test_watcher_handle(tmux_session_name));

    // Turn A is the live active turn (id 3001).
    assert!(
        mailbox_try_start_turn(
            &shared,
            channel_id,
            std::sync::Arc::new(CancelToken::new()),
            UserId::new(42),
            MessageId::new(3001),
        )
        .await
    );

    crate::services::discord::inflight::clear_inflight_state(&provider, channel_id.get());
    // Finalize turn A with its OWN id — releases turn A.
    let drove_a = super::finish_restored_watcher_active_turn(
        &shared,
        &provider,
        channel_id,
        3001,
        false,
        true,
        false,
        None,
        "stale_guard_turn_a",
    )
    .await;
    assert!(drove_a, "correct-turn finalize must drive");
    assert!(
        mailbox_snapshot(&shared, channel_id)
            .await
            .cancel_token
            .is_none(),
        "turn A must be released by its matching finalize"
    );

    // A NEWER turn B (id 4002) becomes the live active turn.
    let token_b = std::sync::Arc::new(CancelToken::new());
    assert!(
        mailbox_try_start_turn(
            &shared,
            channel_id,
            token_b.clone(),
            UserId::new(42),
            MessageId::new(4002),
        )
        .await
    );

    // A STALE normal-completion submit mistakenly carrying turn A's id
    // (3001) must NOT release turn B (4002). It drove the finalizer (past
    // the gate) but the exact-id match misses, so turn B stays live.
    let drove_stale = super::finish_restored_watcher_active_turn(
        &shared,
        &provider,
        channel_id,
        3001, // STALE id (turn A), while turn B (4002) is live
        false,
        true, // normal_completion fires unconditionally
        false,
        None,
        "stale_guard_stale_id",
    )
    .await;
    assert!(
        drove_stale,
        "the stale submit still passes the gate (normal_completion = true)"
    );
    let snapshot_b = mailbox_snapshot(&shared, channel_id).await;
    assert!(
        snapshot_b.cancel_token.is_some(),
        "a stale id MUST NOT release the newer active turn B (wrong-turn guard)"
    );

    // Sanity: turn B finalizes correctly when handed its OWN id.
    super::finish_restored_watcher_active_turn(
        &shared,
        &provider,
        channel_id,
        4002,
        false,
        true,
        false,
        None,
        "stale_guard_turn_b",
    )
    .await;
    assert!(
        mailbox_snapshot(&shared, channel_id)
            .await
            .cancel_token
            .is_none(),
        "turn B is released by its matching finalize"
    );
}

// #3016 S3 test helper: build an inflight snapshot with explicit
// turn_start_offset / last_offset so the fresh-idle decision's OUTPUT-RANGE
// gate (`pinned_finalize_user_msg_id` /
// `committed_completion_is_stale_for_newer_turn`) can be exercised against
// current vs. newer turns.
fn fresh_idle_inflight(
    provider: ProviderKind,
    channel_id: u64,
    tmux_session_name: &str,
    user_msg_id: u64,
    turn_start_offset: u64,
) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        provider,
        channel_id,
        Some("adk-cc".to_string()),
        42,
        user_msg_id,
        user_msg_id + 1,
        "prompt".to_string(),
        Some("session".to_string()),
        Some(tmux_session_name.to_string()),
        Some("/tmp/out.jsonl".to_string()),
        None,
        turn_start_offset,
    );
    // `InflightTurnState::new` sets turn_start_offset == last_offset; keep
    // them equal (the registration invariant) so the range tests behave like
    // production.
    state.last_offset = turn_start_offset;
    state.turn_start_offset = Some(turn_start_offset);
    state
}

/// #3293: the `fresh_idle_inflight` fixtures below resolve the runtime store
/// root, so these tests pin `AGENTDESK_ROOT_DIR` to a tempdir under the shared
/// env lock and clear it on drop like every other env-touching watcher test.
struct RootEnvGuard;

impl Drop for RootEnvGuard {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") };
    }
}

/// #4210: tuple fields drop in declaration order, so the guard (which removes
/// the env var) and the tempdir MUST come before the lock — otherwise the lock
/// releases first and the deferred `remove_var` can delete a var another test
/// (already holding the freed lock) just set.
fn pin_runtime_root_for_test() -> (
    RootEnvGuard,
    tempfile::TempDir,
    std::sync::MutexGuard<'static, ()>,
) {
    let lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::tempdir().expect("runtime root");
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    (RootEnvGuard, root, lock)
}

#[test]
fn fresh_idle_done_uncommitted_session_bound_tail_rewinds_before_finalize_4169() {
    let _env = pin_runtime_root_for_test();
    let provider = ProviderKind::Claude;
    let session = "AgentDesk-claude-adk-cc-9874169";
    let channel_id = 987_4169u64;
    let turn_start_offset = 100u64;
    let committed_offset = 150u64;
    let consumed_end = 240u64;
    let mut current_turn =
        fresh_idle_inflight(provider, channel_id, session, 9169, turn_start_offset);
    current_turn.set_relay_owner_kind(RelayOwnerKind::SessionBoundRelay);
    current_turn.session_bound_delivered = false;

    let plan = watcher_fresh_idle_session_bound_retry_plan(
        Some(&current_turn),
        session,
        consumed_end,
        committed_offset,
    )
    .expect("uncommitted session-bound tail must block fresh-idle finalize");
    assert_eq!(plan.turn_start_offset, turn_start_offset);
    assert_eq!(
        plan.retry_offset, committed_offset,
        "retry resumes at the committed floor, preserving the undelivered tail"
    );

    let mut all_data = b"{\"type\":\"system\",\"ready_for_input\":true}\n".to_vec();
    let current_offset = plan.retry_offset;
    all_data.clear();
    let all_data_start_offset = current_offset;

    assert!(
        current_offset < consumed_end,
        "fresh-idle guard must not advance the watcher watermark past the undelivered body"
    );
    assert_eq!(all_data_start_offset, committed_offset);
    assert!(all_data.is_empty());
    assert_eq!(
        current_turn.effective_relay_owner_kind(),
        RelayOwnerKind::SessionBoundRelay,
        "the inflight row remains retry evidence instead of being identity-cleared"
    );
    assert!(!current_turn.session_bound_delivered);
}

#[test]
fn committed_clear_with_captured_turn_nonce_preserves_id0_followup_saved_before_late_reread() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let provider = ProviderKind::Claude;
    let session = "AgentDesk-claude-adk-cc-4184";
    let channel_id = 4_184_000u64;

    let mut pinned_current = fresh_idle_inflight(provider.clone(), channel_id, session, 0, 10);
    pinned_current.turn_nonce = Some("turn-4184-current".to_string());
    let captured_turn_nonce = pinned_current.turn_nonce.clone();
    crate::services::discord::inflight::save_inflight_state(&pinned_current)
        .expect("save original id-0 inflight before follow-up replacement");

    let mut late_followup = fresh_idle_inflight(provider.clone(), channel_id, session, 0, 50);
    late_followup.turn_nonce = Some("turn-4184-followup".to_string());
    crate::services::discord::inflight::save_inflight_state(&late_followup)
        .expect("save id-0 follow-up inflight before late re-read");

    let late_reread_identity =
        crate::services::discord::inflight::InflightTurnIdentity::from_state(&late_followup);
    let outcome =
        crate::services::discord::inflight::clear_inflight_state_if_matches_identity_turn_nonce(
            &provider,
            channel_id,
            &late_reread_identity,
            captured_turn_nonce.as_deref(),
        );

    assert_eq!(
        outcome,
        crate::services::discord::inflight::GuardedClearOutcome::UserMsgMismatch,
        "captured nonce from the finalizing id-0 turn must not clear a newer id-0 follow-up"
    );
    let survived = crate::services::discord::inflight::load_inflight_state(&provider, channel_id)
        .expect("follow-up inflight must survive");
    assert_eq!(survived.user_msg_id, 0);
    assert_eq!(survived.turn_start_offset, Some(50));
    assert_eq!(survived.turn_nonce.as_deref(), Some("turn-4184-followup"));
}

#[test]
fn fresh_idle_clear_uses_pinned_nonce_to_preserve_id0_full_identity_alias_followup() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tmp.path(),
    );

    let provider = ProviderKind::Claude;
    let session = "AgentDesk-claude-adk-cc-4273-fresh-idle";
    let channel_id = 4_273_000u64;

    let mut pinned_current = fresh_idle_inflight(provider.clone(), channel_id, session, 0, 50);
    pinned_current.started_at = "2026-07-08 01:33:00".to_string();
    pinned_current.turn_nonce = Some("turn-4273-pinned".to_string());
    crate::services::discord::inflight::save_inflight_state(&pinned_current)
        .expect("save pinned pre-cleanup id-0 inflight");

    let pinned_pre_cleanup_inflight =
        crate::services::discord::inflight::load_inflight_state(&provider, channel_id)
            .expect("load pinned pre-cleanup snapshot");
    let pinned_clear_identity = InflightTurnIdentity::from_state(&pinned_pre_cleanup_inflight);
    let pinned_clear_turn_nonce = pinned_pre_cleanup_inflight.turn_nonce.as_deref();

    let mut alias_followup = fresh_idle_inflight(provider.clone(), channel_id, session, 0, 50);
    alias_followup.started_at = pinned_pre_cleanup_inflight.started_at.clone();
    alias_followup.turn_nonce = Some("turn-4273-followup".to_string());
    assert!(
        pinned_clear_identity.matches_state(&alias_followup),
        "test fixture must alias the pinned full identity"
    );
    assert_ne!(
        pinned_clear_turn_nonce,
        alias_followup.turn_nonce.as_deref(),
        "only the observed-turn nonce distinguishes the follow-up"
    );
    crate::services::discord::inflight::save_inflight_state(&alias_followup)
        .expect("save id-0 full-identity-alias follow-up");

    let outcome =
        crate::services::discord::inflight::clear_inflight_state_if_matches_identity_turn_nonce(
            &provider,
            channel_id,
            &pinned_clear_identity,
            pinned_clear_turn_nonce,
        );
    assert_eq!(
        outcome,
        crate::services::discord::inflight::GuardedClearOutcome::UserMsgMismatch,
        "fresh-idle clear must not delete an id-0 full-identity alias with a different nonce"
    );
    let survived = crate::services::discord::inflight::load_inflight_state(&provider, channel_id)
        .expect("different-nonce follow-up must survive");
    assert_eq!(survived.user_msg_id, 0);
    assert_eq!(survived.started_at, pinned_pre_cleanup_inflight.started_at);
    assert_eq!(survived.turn_start_offset, Some(50));
    assert_eq!(survived.turn_nonce.as_deref(), Some("turn-4273-followup"));

    let mut same_nonce_row = fresh_idle_inflight(provider.clone(), channel_id, session, 0, 50);
    same_nonce_row.started_at = pinned_current.started_at.clone();
    same_nonce_row.turn_nonce = Some("turn-4273-pinned".to_string());
    assert!(
        pinned_clear_identity.matches_state(&same_nonce_row),
        "same-nonce fixture must still match the pinned full identity"
    );
    crate::services::discord::inflight::save_inflight_state(&same_nonce_row)
        .expect("save id-0 full-identity row with matching nonce");

    let outcome =
        crate::services::discord::inflight::clear_inflight_state_if_matches_identity_turn_nonce(
            &provider,
            channel_id,
            &pinned_clear_identity,
            pinned_clear_turn_nonce,
        );
    assert_eq!(
        outcome,
        crate::services::discord::inflight::GuardedClearOutcome::Cleared,
        "fresh-idle clear should still delete the same id-0 row when the nonce matches"
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state(&provider, channel_id).is_none(),
        "same-nonce matching row should be cleared"
    );
}

#[test]
fn post_terminal_continuation_probe_ignores_result_only_batches() {
    assert!(!watcher_batch_contains_assistant_event(
        br#"{"provider":"codex","type":"ready_for_input"}"#
    ));
    assert!(watcher_batch_contains_assistant_event(
        br#"{"type":"assistant","message":{"content":[{"type":"tool_use"}]}}"#
    ));
    assert!(!watcher_batch_contains_assistant_event(
        br#"{"type":"result","result":"duplicate terminal text"}"#
    ));
}

/// #3351: orphan-reclaim decision for the same turn's relay placeholder.
#[test]
fn orphan_turn_placeholder_reclaim_decision() {
    let id = Some(MessageId::new(42));
    // The leaked-spinner case from the issue: reclaim.
    assert!(watcher_should_reclaim_orphan_turn_placeholder(
        true,
        id,
        false,
        "⠸ 계속 처리 중"
    ));
    // Empty body = still-placeholder (sweeper semantics inherited).
    assert!(watcher_should_reclaim_orphan_turn_placeholder(
        true, id, false, ""
    ));
    // Already edited into a real response body: never delete.
    assert!(!watcher_should_reclaim_orphan_turn_placeholder(
        true,
        id,
        false,
        "실제 응답 본문"
    ));
    // Turn produced assistant text: owned by the existing arms.
    assert!(!watcher_should_reclaim_orphan_turn_placeholder(
        true,
        id,
        true,
        "⠸ 계속 처리 중"
    ));
    // Bridge-owned turn: hands off.
    assert!(!watcher_should_reclaim_orphan_turn_placeholder(
        false,
        id,
        false,
        "⠸ 계속 처리 중"
    ));
    assert!(!watcher_should_reclaim_orphan_turn_placeholder(
        true,
        None,
        false,
        "⠸ 계속 처리 중"
    ));
}

#[test]
fn no_inflight_user_boundary_without_fresh_text_preserves_body_bearing_seed_for_relay() {
    let restored = "undelivered body";
    let mut full_response = restored.to_string();
    let mut response_sent_offset = 0;
    let mut last_edit_text = String::new();

    assert!(
        !discard_restored_response_seed_before_no_inflight_terminal_relay(
            &mut full_response,
            &mut response_sent_offset,
            &mut last_edit_text,
            restored,
            false,
            false,
            false,
            false,
        )
    );
    assert_eq!(full_response, restored);
    assert_eq!(response_sent_offset, 0);
    assert!(last_edit_text.is_empty());

    let has_assistant_response = !full_response.trim().is_empty();
    let current_response = full_response.get(response_sent_offset..).unwrap_or("");
    let has_current_response = !current_response.trim().is_empty();
    let relay_decision = terminal_relay_decision(has_assistant_response, None, true);
    let watcher_direct_send = watcher_should_direct_send_after_session_bound_ack(
        relay_decision.should_direct_send,
        // #3579: the non-attempt sentinel folds to `Unknown` exactly like the
        // old `MissingTarget` init, so the watcher-direct gate is unchanged.
        SessionBoundRelayAckOutcome::NotAttempted,
        false,
    );

    assert!(has_assistant_response);
    assert!(has_current_response);
    assert!(relay_decision.should_direct_send);
    assert!(watcher_direct_send);
    assert_eq!(
        watcher_terminal_response_for_direct_send(&full_response, response_sent_offset, false),
        restored
    );
}

#[test]
fn placeholderless_full_send_failure_rewinds_then_retries_body_once_4115() {
    struct FailOnceSender {
        attempts: usize,
        delivered: Vec<String>,
    }

    impl FailOnceSender {
        fn send(&mut self, body: &str) -> Result<(), &'static str> {
            self.attempts += 1;
            if self.attempts == 1 {
                Err("discord 5xx")
            } else {
                self.delivered.push(body.to_string());
                Ok(())
            }
        }
    }

    let turn_data_start_offset = 128;
    let turn_end_offset = 384;
    let body = "placeholder-less terminal body";
    let mut next_read_offset = turn_data_start_offset;
    let mut sender = FailOnceSender {
        attempts: 0,
        delivered: Vec::new(),
    };

    for _ in 0..2 {
        let mut current_offset = turn_end_offset;
        let mut all_data = b"{\"type\":\"result\",\"result\":\"body\"}\n".to_vec();
        let mut all_data_start_offset = next_read_offset;
        assert_eq!(
            all_data_start_offset, turn_data_start_offset,
            "retry pass must re-read the same turn body"
        );
        assert_eq!(current_offset, turn_end_offset);
        assert!(!all_data.is_empty());

        if sender.send(body).is_ok() {
            break;
        }

        let plan = watcher_full_send_failure_retry_plan();
        assert!(!plan.relay_ok);
        assert!(plan.retry_offset);
        current_offset = turn_data_start_offset;
        all_data.clear();
        assert!(all_data.is_empty());
        all_data_start_offset = current_offset;
        next_read_offset = all_data_start_offset;
    }

    assert_eq!(sender.attempts, 2);
    assert_eq!(sender.delivered, vec![body.to_string()]);
}

#[test]
fn placeholderless_rollback_sender_cleans_prefix_before_rewind_4154() {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    runtime.block_on(async {
        let http = Http::new("test-token");
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel_id = ChannelId::new(9_154_154);
        let anchor_id = MessageId::new(41_540);
        let active_messages: Arc<Mutex<Vec<(MessageId, String)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let send_calls = Arc::new(AtomicUsize::new(0));
        let delete_calls = Arc::new(AtomicUsize::new(0));
        let next_message_id = Arc::new(AtomicU64::new(1000));

        let send_active = Arc::clone(&active_messages);
        let send_count = Arc::clone(&send_calls);
        let send_next_id = Arc::clone(&next_message_id);
        let delete_active = Arc::clone(&active_messages);
        let delete_count = Arc::clone(&delete_calls);
        let _hook = crate::services::discord::formatting::rollback_transport_test_hook::install(
            Box::new(
                move |seen_channel, content, _reference, _nonce, _enforce_nonce| {
                    if seen_channel != channel_id {
                        return None;
                    }
                    let call = send_count.fetch_add(1, Ordering::SeqCst) + 1;
                    if call == 2 {
                        return Some(Err("Error while sending HTTP request.".to_string()));
                    }
                    let id = MessageId::new(send_next_id.fetch_add(1, Ordering::SeqCst));
                    send_active
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push((id, content.to_string()));
                    Some(Ok((seen_channel, id)))
                },
            ),
            Box::new(move |seen_channel, message_id| {
                if seen_channel != channel_id {
                    return None;
                }
                delete_count.fetch_add(1, Ordering::SeqCst);
                let mut active = delete_active
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                active.retain(|(id, _)| *id != message_id);
                Some(Ok(()))
            }),
        );

        let body = "x".repeat(crate::domain::message_split::DISCORD_MSG_LIMIT + 32);
        assert!(
            body.len() > crate::domain::message_split::DISCORD_MSG_LIMIT,
            "test body must force multi-chunk send"
        );

        let first =
            crate::services::discord::formatting::send_long_message_raw_with_reference_rollback(
                &http, channel_id, anchor_id, &body, &shared, None,
            )
            .await;
        let first_err = first.expect_err("first pass fails on chunk 2");
        assert_eq!(
            classify_watcher_send_failure_message(&first_err.to_string()),
            WatcherSendFailureClass::Transient,
            "rollback sender must carry the retryable class through its flattened error"
        );
        assert_eq!(
            delete_calls.load(Ordering::SeqCst),
            1,
            "rollback deletes the already-posted prefix"
        );
        assert!(
            active_messages
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .is_empty(),
            "failed rollback pass must leave no delivered prefix behind"
        );

        let delivered =
            crate::services::discord::formatting::send_long_message_raw_with_reference_rollback(
                &http, channel_id, anchor_id, &body, &shared, None,
            )
            .await
            .expect("second pass delivers");
        assert_eq!(delivered.len(), 2, "body should split into two chunks");
        assert_eq!(send_calls.load(Ordering::SeqCst), 4);

        let active = active_messages
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(active.len(), 2);
        let joined = active
            .iter()
            .map(|(_, content)| content.as_str())
            .collect::<String>();
        assert_eq!(
            joined, body,
            "retry should deliver exactly one copy of the multi-chunk body"
        );
    });
}

#[test]
fn watcher_full_send_rewind_cap_degrades_after_three_attempts_4154() {
    for attempts in [1, 2, 3] {
        assert_eq!(
            watcher_rewind_attempt_disposition(attempts),
            WatcherRewindAttemptDisposition::Retry
        );
    }
    assert_eq!(
        watcher_rewind_attempt_disposition(4),
        WatcherRewindAttemptDisposition::GiveUp
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn relay_emission_timeout_rewinds_and_releases_slot_4194() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let slot = Arc::new(AtomicU64::new(4_194));
    let slot_for_task = slot.clone();
    let timeout_task = tokio::spawn(async move {
        let mut slot_guard = RelaySlotGuard::new(slot_for_task);
        let result = watcher_relay_emission_with_timeout(std::future::pending::<()>()).await;
        assert!(
            result.is_err(),
            "never-resolving emission must trip the watchdog timeout"
        );

        let plan = watcher_relay_emission_timeout_failure_plan(
            &ProviderKind::Claude,
            ChannelId::new(4_194),
            "AgentDesk-claude-adk-cc",
            128,
            256,
        );
        assert!(!plan.relay_ok, "timeout is never treated as delivered");
        assert!(
            plan.retry_offset,
            "timeout must enter the rewind retry path"
        );

        let placeholder = MessageId::new(41_940);
        let status_panel = MessageId::new(41_941);
        let seed = watcher_terminal_rewind_seed(WatcherTerminalRewindSeedInput {
            placeholder_msg_id: Some(placeholder),
            status_panel_msg_id: Some(status_panel),
            response_sent_offset: 64,
            last_edit_text: "streamed prefix before hung emission",
            task_notification_kind: None,
            finish_mailbox_on_completion: true,
            injected_prompt_message_id: Some(7),
            streaming_rollover_frozen_msg_ids: &[MessageId::new(41_942)],
        })
        .expect("timeout retry must preserve the original delivery row context");
        assert_eq!(seed.current_msg_id, placeholder);
        assert_eq!(seed.status_message_id, Some(status_panel));
        assert_eq!(seed.response_sent_offset, 64);
        assert_eq!(seed.last_edit_text, "streamed prefix before hung emission");
        assert!(
            seed.same_turn_rewind,
            "timeout retry evidence must survive restored-seed guards"
        );

        slot_guard.release();
        plan
    });

    tokio::task::yield_now().await;
    assert_eq!(
        slot.load(Ordering::Acquire),
        4_194,
        "slot stays held while the emission future is hung"
    );

    tokio::time::advance(WATCHER_RELAY_EMISSION_TIMEOUT + std::time::Duration::from_millis(1))
        .await;
    tokio::task::yield_now().await;
    let plan = timeout_task.await.expect("timeout task joins");
    assert_eq!(
        plan,
        watcher_send_failure_retry_plan(WatcherSendFailureClass::Transient),
        "timeout must use the existing transient send-failure retry disposition"
    );
    assert_eq!(
        slot.load(Ordering::Acquire),
        0,
        "timeout retry branch releases the relay slot"
    );
}

#[test]
fn tui_direct_rewind_seed_with_prompt_anchor_reuses_placeholder_4115() {
    let placeholder = MessageId::new(6_115);
    let seed = watcher_terminal_rewind_seed(WatcherTerminalRewindSeedInput {
        placeholder_msg_id: Some(placeholder),
        status_panel_msg_id: None,
        response_sent_offset: 64,
        last_edit_text: "streamed prefix",
        task_notification_kind: None,
        finish_mailbox_on_completion: false,
        injected_prompt_message_id: Some(6_114),
        streaming_rollover_frozen_msg_ids: &[],
    })
    .expect("placeholder context should seed retry");

    let discard = super::super::should_discard_restored_seed_for_idle_direct_prompt(
        true,
        true,
        false,
        seed.same_turn_rewind,
        false,
    );
    assert!(
        !discard,
        "same-turn rewind seed must survive the idle direct-prompt anchor guard"
    );

    let stream_seed = super::super::watcher_stream_seed(Some(seed));
    assert_eq!(
        stream_seed.placeholder_msg_id,
        Some(placeholder),
        "retry pass edits the original placeholder instead of POSTing a second one"
    );
}

#[test]
fn cross_turn_watcher_reuse_discards_restored_seed_through_watcher_wiring_4105() {
    let seed_identity = InflightTurnIdentity {
        user_msg_id: 0,
        started_at: "2026-07-07T01:00:00Z".to_string(),
        tmux_session_name: Some("AgentDesk-claude-adk".to_string()),
        turn_start_offset: Some(100),
    };
    let current_identity = InflightTurnIdentity {
        started_at: "2026-07-07T01:00:10Z".to_string(),
        turn_start_offset: Some(240),
        ..seed_identity.clone()
    };
    let restored = RestoredWatcherTurn {
        current_msg_id: MessageId::new(4105),
        status_message_id: None,
        response_sent_offset: 0,
        full_response: "WARMUP".to_string(),
        last_edit_text: String::new(),
        task_notification_kind: None,
        finish_mailbox_on_completion: false,
        injected_prompt_message_id: Some(9001),
        turn_identity: Some(seed_identity),
        streaming_rollover_frozen_msg_ids: Vec::new(),
        same_turn_rewind: false,
        delivery_source: None,
        body_source: None,
        producer_turn_nonce: None,
    };

    let disposition = watcher_stream_seed_after_restored_seed_discard(
        Some(restored),
        Some(&current_identity),
        Some(9001),
    );

    assert!(disposition.seed_reassigned_to_different_turn);
    assert!(disposition.discard_restored_seed);
    assert!(disposition.stream_seed.full_response.is_empty());
    assert_eq!(disposition.stream_seed.response_sent_offset, 0);
}

#[test]
fn compact_local_only_boundary_without_seed_delivery_fingerprint_preserves_restored_seed_4096() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(9_874_096_001);
    let tmux_session_name = "AgentDesk-claude-adk-cc-4096-missing-fingerprint";
    let restored = "queued turn terminal body that failed delivery";
    let mut full_response = restored.to_string();
    let mut response_sent_offset = 0;
    let mut last_edit_text = restored.to_string();
    let compact_tail =
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"/compact\"}}\n";

    let tool_state = crate::services::discord::tmux::WatcherToolState::new();
    let force_discard = local_cmd_no_output(
        compact_tail,
        Some(WatcherTerminalKind::SoftUserBoundary),
        false,
        &tool_state,
    );

    assert!(force_discard);
    crate::services::discord::outbound::delivery_record::record_delivered_content_fingerprint(
        &provider,
        channel_id,
        tmux_session_name,
        "same-session tui-direct turn that really delivered",
    );
    let restored_seed_delivery_confirmed =
        crate::services::discord::outbound::delivery_record::recent_delivered_content_matches(
            &provider,
            channel_id,
            tmux_session_name,
            restored,
        );
    assert!(
        !restored_seed_delivery_confirmed,
        "a competing same-session delivery must not authorize dropping the failed seed"
    );
    assert!(
        !discard_restored_response_seed_before_no_inflight_terminal_relay(
            &mut full_response,
            &mut response_sent_offset,
            &mut last_edit_text,
            restored,
            false,
            false,
            force_discard,
            restored_seed_delivery_confirmed,
        )
    );
    assert_eq!(full_response, restored);
    assert_eq!(response_sent_offset, 0);
    assert_eq!(last_edit_text, restored);
}

fn make_post_work_idle_inflight(
    tmux_session_name: &str,
    turn_source: TurnSource,
    relay_owner: RelayOwnerKind,
    turn_start_offset: Option<u64>,
    last_offset: u64,
) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Codex,
        9_874_102_001,
        None,
        42,
        1001,
        1002,
        "external prompt".to_string(),
        None,
        Some(tmux_session_name.to_string()),
        Some("/tmp/agentdesk-4102-output.jsonl".to_string()),
        None,
        last_offset,
    );
    state.turn_source = turn_source;
    state.set_relay_owner_kind(relay_owner);
    state.turn_start_offset = turn_start_offset;
    state
}

#[test]
fn tui_direct_watcher_synthetic_post_work_idle_preserves_fresh_body_4102() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let tmux_session_name = "AgentDesk-codex-adk-cc-4102";
    let state = make_post_work_idle_inflight(
        tmux_session_name,
        TurnSource::ExternalInput,
        RelayOwnerKind::Watcher,
        Some(64),
        64,
    );

    let mut full_response = "provider body accumulated before idle timeout".to_string();
    let mut terminal_kind = None;

    assert!(watcher_handle_no_dispatch_post_work_idle_body(
        &mut full_response,
        &mut terminal_kind,
        Some(&state),
        false,
        tmux_session_name,
        true,
        128,
    ));
    assert_eq!(
        full_response,
        "provider body accumulated before idle timeout"
    );
    assert_eq!(terminal_kind, None);
}

#[test]
fn compact_local_only_boundary_without_output_drops_restored_seed_4081() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(9_874_096_002);
    let tmux_session_name = "AgentDesk-claude-adk-cc-4096-confirmed-fingerprint";
    let restored = "prior delivered response";
    let mut full_response = restored.to_string();
    let mut response_sent_offset = 0;
    let mut last_edit_text = restored.to_string();
    let compact_tail =
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"/compact\"}}\n";

    let tool_state = crate::services::discord::tmux::WatcherToolState::new();
    let force_discard = local_cmd_no_output(
        compact_tail,
        Some(WatcherTerminalKind::SoftUserBoundary),
        false,
        &tool_state,
    );

    assert!(force_discard);
    crate::services::discord::outbound::delivery_record::record_delivered_content_fingerprint(
        &provider,
        channel_id,
        tmux_session_name,
        restored,
    );
    let restored_seed_delivery_confirmed =
        crate::services::discord::outbound::delivery_record::recent_delivered_content_matches(
            &provider,
            channel_id,
            tmux_session_name,
            restored,
        );
    assert!(restored_seed_delivery_confirmed);
    assert!(
        discard_restored_response_seed_before_no_inflight_terminal_relay(
            &mut full_response,
            &mut response_sent_offset,
            &mut last_edit_text,
            restored,
            false,
            false,
            force_discard,
            restored_seed_delivery_confirmed,
        )
    );
    assert_eq!(full_response, "");
    assert_eq!(response_sent_offset, 0);
    assert!(last_edit_text.is_empty());
}

#[test]
fn watcher_streaming_suppression_stops_at_bridge_committed_frontier() {
    let committed_terminal_range = Some((100, 200));

    assert!(
        super::streaming_status_tick::watcher_should_suppress_streaming_after_bridge_delivery(
            true,
            true,
            (100, 200),
            committed_terminal_range,
        )
    );
    assert!(
        !super::streaming_status_tick::watcher_should_suppress_streaming_after_bridge_delivery(
            true,
            true,
            (200, 240),
            committed_terminal_range,
        )
    );
    assert!(
        !super::streaming_status_tick::watcher_should_suppress_streaming_after_bridge_delivery(
            true,
            true,
            (180, 240),
            committed_terminal_range,
        )
    );
    assert!(
        !super::streaming_status_tick::watcher_should_suppress_streaming_after_bridge_delivery(
            true,
            false,
            (100, 200),
            committed_terminal_range,
        )
    );
    assert!(
        !super::streaming_status_tick::watcher_should_suppress_streaming_after_bridge_delivery(
            false,
            true,
            (100, 200),
            committed_terminal_range,
        )
    );
    assert!(
        !super::streaming_status_tick::watcher_should_suppress_streaming_after_bridge_delivery(
            true,
            true,
            (100, 200),
            None,
        )
    );
}

/// #3041 P1-1 (§3, codex R2 Issue-1): heartbeat-renew lifecycle for the
/// in-flight watcher delivery lease. These tests use the GATED Tokio clock
/// (`start_paused`) to drive the heartbeat's `tokio::time::interval` WITHOUT
/// real sleeps; `lease_now_ms()` is a separate real monotonic clock, so we
/// assert reclaim behaviour with EXPLICIT `now_ms` arguments anchored to the
/// observed `lease_now_ms()` baseline.
mod delivery_lease_heartbeat {
    use super::super::{DeliveryLeaseHeartbeat, WATCHER_DELIVERY_LEASE_HEARTBEAT_MS};
    use crate::services::discord::turn_finalizer::TurnKey;
    use crate::services::discord::{
        DeliveryLeaseCell, DeliveryLeaseKey, LeaseHolder, LeaseOutcome, LeaseSnapshot, lease_now_ms,
    };
    use serenity::model::id::ChannelId;
    use std::sync::Arc;

    fn watcher(id: u64) -> LeaseHolder {
        LeaseHolder::Watcher { instance_id: id }
    }

    fn deadline_of(cell: &DeliveryLeaseCell) -> Option<u64> {
        match cell.read() {
            LeaseSnapshot::Leased { deadline_ms, .. } => Some(deadline_ms),
            _ => None,
        }
    }

    fn lease_turn(ch: ChannelId, user_msg_id: u64) -> DeliveryLeaseKey {
        DeliveryLeaseKey::from(TurnKey::new(ch, user_msg_id, 0))
    }

    /// (a) A send that runs LONGER than the (short) deadline, but with the
    /// heartbeat renewing every interval, is NEVER reclaimed mid-send: the
    /// ORIGINAL holder's commit SUCCEEDS and advances the offset exactly once.
    /// We acquire with a deliberately SHORT deadline (would expire almost
    /// immediately), then let the heartbeat push it far forward, and confirm a
    /// reclaim attempt well past the original deadline is a no-op.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn long_send_heartbeat_renew_prevents_midsend_reclaim() {
        let ch = ChannelId::new(7101);
        let cell = Arc::new(DeliveryLeaseCell::new(ch));
        let turn = lease_turn(ch, 11);
        let h = watcher(1);

        // Acquire with a TINY deadline relative to lease_now_ms(): without a
        // heartbeat it would be reclaimable almost immediately.
        let acquire_now = lease_now_ms();
        let short_deadline = acquire_now.saturating_add(100);
        assert!(cell.try_acquire(turn.clone(), h, 0, 64, short_deadline));
        assert_eq!(deadline_of(&cell), Some(short_deadline));

        // Start the heartbeat (owned by this "watcher" frame).
        let hb = DeliveryLeaseHeartbeat::spawn(cell.clone(), h, turn.clone());

        // Drive the gated clock across SEVERAL heartbeat intervals — i.e. a
        // long multi-chunk send. Each crossed interval fires one renew.
        for _ in 0..6 {
            tokio::time::advance(std::time::Duration::from_millis(
                WATCHER_DELIVERY_LEASE_HEARTBEAT_MS,
            ))
            .await;
            tokio::task::yield_now().await;
        }

        // The heartbeat has pushed the deadline far beyond the original short
        // one: it is now lease_now_ms()+DEADLINE_MS (a much larger value).
        let renewed_deadline = deadline_of(&cell).expect("still Leased mid-send");
        assert!(
            renewed_deadline > short_deadline,
            "heartbeat must have renewed the deadline forward (was {short_deadline}, now {renewed_deadline})"
        );

        // A reclaim attempt at a time PAST the ORIGINAL short deadline (but
        // before the renewed one) is a no-op — the live holder is protected.
        assert!(
            !cell.reclaim_if_expired(short_deadline.saturating_add(1)),
            "a renewed (live) lease must NOT be reclaimed past its original deadline"
        );

        // Stop the heartbeat (as the watcher does before committing), then the
        // ORIGINAL holder commits successfully and advances exactly once.
        hb.stop();
        tokio::task::yield_now().await;
        assert!(
            cell.commit(h, turn, 0, 64, LeaseOutcome::Delivered),
            "the original holder's own commit must succeed (lease never lost)"
        );
        match cell.read() {
            LeaseSnapshot::Committed { outcome, end, .. } => {
                assert_eq!(outcome, LeaseOutcome::Delivered);
                assert_eq!(end, 64);
            }
            other => panic!("expected Committed, got {other:?}"),
        }
    }
}

// #3089 A4 — controller-path characterization for the watcher short-replace
// cutover. Drives the REAL `toc::deliver_turn_output` + a real per-channel
// `DeliveryLeaseCell` with a fake `TurnGateway` (mirrors the A2b sink suite), so
// the ctx the production `deliver_short_replace_via_controller` builds
// (holder=Watcher, Transient, Replace{Active}, PreserveAlways, CommitOnFallback,
// identity-gated advance, heartbeat) is exercised end-to-end. Pinned inline in
// this `#[cfg(test)] mod tests` block of the FROZEN file => ZERO production LoC.
mod watcher_short_replace_controller {
    use super::super::loop_poll_prologue::WatcherSourceAuthority;
    use super::super::terminal_long_chunks::{
        WatcherLongChunksLocals, apply_watcher_long_chunks_result,
        deliver_long_chunks_via_controller,
    };
    use super::super::terminal_send::{
        WatcherShortReplaceResult, deliver_short_replace_via_controller,
    };
    use crate::services::discord::formatting::ReplaceLongMessageOutcome;
    use crate::services::discord::gateway::{GatewayFuture, TurnGateway};
    use crate::services::discord::outbound::turn_output_controller as toc;
    use crate::services::discord::replace_outcome_policy::{
        WatcherSendFailureClass, watcher_send_failure_classified_message,
    };
    use crate::services::discord::turn_finalizer::TurnKey;
    use crate::services::discord::{DeliveryLeaseCell, DeliveryLeaseKey};
    use crate::services::provider::ProviderKind;
    use serenity::all::{ChannelId, Http, MessageId};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // A fake `TurnGateway` whose `replace_message_with_outcome` returns a fixed
    // outcome (or `Err`) and counts transport calls. All other methods panic — the
    // short-replace path must touch ONLY `replace_message_with_outcome` (the
    // `Active` lifecycle keeps `post_send_finalize` a no-op, so no `edit_message`).
    struct ShortReplaceFakeGateway {
        outcome: ReplaceLongMessageOutcome,
        ok: bool,
        failure_class: WatcherSendFailureClass,
        replace_calls: AtomicUsize,
        on_replace: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl TurnGateway for ShortReplaceFakeGateway {
        fn replace_message_with_outcome<'a>(
            &'a self,
            _c: ChannelId,
            _m: MessageId,
            _content: &'a str,
        ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
            Box::pin(async move {
                self.replace_calls.fetch_add(1, Ordering::SeqCst);
                if let Some(on_replace) = &self.on_replace {
                    on_replace();
                }
                if self.ok {
                    Ok(self.outcome.clone())
                } else {
                    Err(watcher_send_failure_classified_message(
                        self.failure_class,
                        "fake transport failure",
                    ))
                }
            })
        }
        fn send_message<'a>(
            &'a self,
            _c: ChannelId,
            _x: &'a str,
        ) -> GatewayFuture<'a, Result<MessageId, String>> {
            panic!("short-replace never sends a new message")
        }
        fn edit_message<'a>(
            &'a self,
            _c: ChannelId,
            _m: MessageId,
            _x: &'a str,
        ) -> GatewayFuture<'a, Result<(), String>> {
            panic!("Active lifecycle → post_send_finalize no-op → no edit")
        }

        fn schedule_retry_with_history<'a>(
            &'a self,
            _c: ChannelId,
            _u: MessageId,
            _t: &'a str,
        ) -> GatewayFuture<'a, ()> {
            panic!("unused on the short-replace path")
        }
        fn dispatch_queued_turn<'a>(
            &'a self,
            _c: ChannelId,
            _i: &'a crate::services::discord::Intervention,
            _o: &'a str,
            _h: bool,
            _dispatch_lease: Option<
                std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>,
            >,
        ) -> GatewayFuture<'a, Result<(), String>> {
            panic!("unused on the short-replace path")
        }
        fn validate_live_routing<'a>(
            &'a self,
            _c: ChannelId,
        ) -> GatewayFuture<'a, Result<(), String>> {
            panic!("unused on the short-replace path")
        }
        fn requester_mention(&self) -> Option<String> {
            None
        }
        fn can_chain_locally(&self) -> bool {
            false
        }
        fn bot_owner_provider(&self) -> Option<ProviderKind> {
            None
        }
    }

    struct LongChunksFakeGateway {
        send_ok: bool,
        delete_ok: bool,
        send_calls: AtomicUsize,
        delete_calls: AtomicUsize,
        clock: AtomicUsize,
        send_step: AtomicUsize,
        delete_step: AtomicUsize,
        on_send: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl TurnGateway for LongChunksFakeGateway {
        fn send_long_message_with_rollback<'a>(
            &'a self,
            _c: ChannelId,
            _a: MessageId,
            _content: &'a str,
        ) -> GatewayFuture<'a, Result<Vec<MessageId>, String>> {
            Box::pin(async move {
                self.send_calls.fetch_add(1, Ordering::SeqCst);
                if let Some(on_send) = &self.on_send {
                    on_send();
                }
                self.send_step
                    .store(self.clock.fetch_add(1, Ordering::SeqCst), Ordering::SeqCst);
                if self.send_ok {
                    Ok(vec![MessageId::new(9100), MessageId::new(9101)])
                } else {
                    Err("chunk send failed after rollback".to_string())
                }
            })
        }
        fn delete_message<'a>(
            &'a self,
            _c: ChannelId,
            _m: MessageId,
        ) -> GatewayFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.delete_calls.fetch_add(1, Ordering::SeqCst);
                self.delete_step
                    .store(self.clock.fetch_add(1, Ordering::SeqCst), Ordering::SeqCst);
                if self.delete_ok {
                    Ok(())
                } else {
                    Err("delete failed".to_string())
                }
            })
        }
        fn replace_message_with_outcome<'a>(
            &'a self,
            _c: ChannelId,
            _m: MessageId,
            _content: &'a str,
        ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
            panic!("long chunks never replace")
        }
        fn send_message<'a>(
            &'a self,
            _c: ChannelId,
            _x: &'a str,
        ) -> GatewayFuture<'a, Result<MessageId, String>> {
            panic!("long chunks use send_long_message_with_rollback")
        }
        fn edit_message<'a>(
            &'a self,
            _c: ChannelId,
            _m: MessageId,
            _x: &'a str,
        ) -> GatewayFuture<'a, Result<(), String>> {
            panic!("long chunks never edit")
        }

        fn schedule_retry_with_history<'a>(
            &'a self,
            _c: ChannelId,
            _u: MessageId,
            _t: &'a str,
        ) -> GatewayFuture<'a, ()> {
            panic!("unused on long chunks")
        }
        fn dispatch_queued_turn<'a>(
            &'a self,
            _c: ChannelId,
            _i: &'a crate::services::discord::Intervention,
            _o: &'a str,
            _h: bool,
            _dispatch_lease: Option<
                std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>,
            >,
        ) -> GatewayFuture<'a, Result<(), String>> {
            panic!("unused on long chunks")
        }
        fn validate_live_routing<'a>(
            &'a self,
            _c: ChannelId,
        ) -> GatewayFuture<'a, Result<(), String>> {
            panic!("unused on long chunks")
        }
        fn requester_mention(&self) -> Option<String> {
            None
        }
        fn can_chain_locally(&self) -> bool {
            true
        }
        fn bot_owner_provider(&self) -> Option<ProviderKind> {
            None
        }
    }

    const CH: u64 = 8_141;
    const MSG: u64 = 99;
    const START: u64 = 10;
    const END: u64 = 42;
    const INSTANCE: u64 = 7;

    fn ch() -> ChannelId {
        ChannelId::new(CH)
    }
    fn turn() -> TurnKey {
        TurnKey::new(ch(), 11, 0)
    }
    fn lease_key() -> DeliveryLeaseKey {
        DeliveryLeaseKey::from(turn())
    }
    fn gateway(outcome: ReplaceLongMessageOutcome, ok: bool) -> ShortReplaceFakeGateway {
        gateway_with_failure_class(outcome, ok, WatcherSendFailureClass::Transient)
    }

    fn gateway_with_failure_class(
        outcome: ReplaceLongMessageOutcome,
        ok: bool,
        failure_class: WatcherSendFailureClass,
    ) -> ShortReplaceFakeGateway {
        ShortReplaceFakeGateway {
            outcome,
            ok,
            failure_class,
            replace_calls: AtomicUsize::new(0),
            on_replace: None,
        }
    }

    fn long_gateway(send_ok: bool, delete_ok: bool) -> LongChunksFakeGateway {
        LongChunksFakeGateway {
            send_ok,
            delete_ok,
            send_calls: AtomicUsize::new(0),
            delete_calls: AtomicUsize::new(0),
            clock: AtomicUsize::new(1),
            send_step: AtomicUsize::new(0),
            delete_step: AtomicUsize::new(0),
            on_send: None,
        }
    }

    // Drive the REAL controller through the production helper with a fresh cell.
    // `advance_returns` is irrelevant to the PRODUCTION advance (which calls the
    // real `advance_watcher_confirmed_end`); the test cell + a make_shared driver is
    // used in the offset-advance test instead. Here we observe the result + lease.
    async fn run(
        gw: &ShortReplaceFakeGateway,
        shared: &Arc<crate::services::discord::SharedData>,
        cell: &Arc<DeliveryLeaseCell>,
    ) -> WatcherShortReplaceResult {
        deliver_short_replace_via_controller(
            gw,
            shared,
            &ProviderKind::Claude,
            ch(),
            "AgentDesk-claude-8141",
            MessageId::new(MSG),
            "answer",
            "answer",
            cell,
            turn(),
            Some(lease_key()),
            INSTANCE,
            WatcherSourceAuthority {
                source_file: crate::services::cluster::stream_relay::SourceFileIdentity::Unavailable,
                generation_mtime_ns: crate::services::discord::outbound::delivery_record::current_generation_mtime_ns("AgentDesk-claude-8141"),
                reset_incarnation: shared.relay_frontier_token(ch()).reset_incarnation,
                source_stamp: None, claude_read: None,
            },
            START,
            END,
            None,
        )
        .await
    }

    async fn run_long(
        gw: &LongChunksFakeGateway,
        shared: &Arc<crate::services::discord::SharedData>,
        cell: &Arc<DeliveryLeaseCell>,
    ) -> super::super::terminal_long_chunks::WatcherLongChunksResult {
        deliver_long_chunks_via_controller(
            gw,
            shared,
            &ProviderKind::Claude,
            ch(),
            "AgentDesk-claude-8141",
            MessageId::new(MSG),
            &"x".repeat(crate::domain::message_split::DISCORD_MSG_LIMIT + 10),
            &"x".repeat(crate::domain::message_split::DISCORD_MSG_LIMIT + 10),
            cell,
            turn(),
            Some(lease_key()),
            INSTANCE,
            WatcherSourceAuthority {
                source_file: crate::services::cluster::stream_relay::SourceFileIdentity::Unavailable,
                generation_mtime_ns: crate::services::discord::outbound::delivery_record::current_generation_mtime_ns("AgentDesk-claude-8141"),
                reset_incarnation: shared.relay_frontier_token(ch()).reset_incarnation,
                source_stamp: None, claude_read: None,
            },
            START,
            END,
            None,
        )
        .await
    }

    fn set_generation(session: &str, unix_secs: i64, body: &str) -> i64 {
        let path = crate::services::session_host::session_temp_path(session, "generation");
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(unix_secs, 123))
            .unwrap();
        crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(session)
    }

    #[test]
    fn watcher_short_controller_current_authority_persists_pinned_ledger_4911() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::tempdir().expect("runtime root");
        let _root = super::AgentdeskRootGuard::set(temp.path());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let session = "AgentDesk-claude-8141";
            let generation = set_generation(session, 1_700_491_810, "short-current");
            shared
                .tmux_relay_coord(ch())
                .confirmed_end_generation_mtime_ns
                .store(generation, Ordering::Release);
            let cell = Arc::new(DeliveryLeaseCell::new(ch()));
            let gw = gateway(ReplaceLongMessageOutcome::EditedOriginal, true);
            assert_eq!(
                run(&gw, &shared, &cell).await,
                WatcherShortReplaceResult::Delivered
            );

            let record =
                crate::services::discord::outbound::delivery_record::read_record(&provider, CH)
                    .expect("current short delivery record");
            assert_eq!(record.delivered_frontier.unwrap().range, (START, END));
            assert_eq!(record.recent_delivered_contents.len(), 1);
            assert!(
                crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
                    &provider, CH,
                )
                .contains(&turn().user_msg_id)
            );
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn watcher_long_chunks_controller_registers_tail_footer_target_4822() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(Http::new("test-token"));
        let mut relay_ok = true;
        let mut direct = false;
        let mut visible = false;
        let mut external = false;
        let mut placeholder = Some(MessageId::new(MSG));
        let mut restored = true;
        let mut last_edit = String::from("streamed");
        let mut frozen = Vec::new();
        let mut footer_target = None;
        let relay_text = format!("{}tail", "a".repeat(2_000));
        let outcome = toc::DeliveryOutcome::Delivered {
            committed_to: END,
            replace_kind: None,
            new_chunks: Some(toc::NewChunksDelivery {
                first_message_id: Some(MessageId::new(9100)),
                tail_message_id: Some(MessageId::new(9101)),
                anchor_delete_error: None,
            }),
        };

        apply_watcher_long_chunks_result(
            outcome,
            &http,
            &shared,
            &ProviderKind::Claude,
            ch(),
            "AgentDesk-claude-8141",
            MessageId::new(MSG),
            &relay_text,
            true,
            &mut frozen,
            None,
            WatcherLongChunksLocals {
                relay_ok: &mut relay_ok,
                direct_send_delivered: &mut direct,
                tui_direct_anchor_terminal_body_visible: &mut visible,
                external_input_lease_consumed_by_relay: &mut external,
                placeholder_msg_id: &mut placeholder,
                placeholder_from_restored_inflight: &mut restored,
                last_edit_text: &mut last_edit,
                single_message_panel_footer_mode: true,
                completion_footer_terminal_target: &mut footer_target,
            },
        )
        .await;

        assert!(
            footer_target.is_some(),
            "ordered chunks must register footer tail"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn watcher_long_chunks_send_failure_not_delivered_and_preserved() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let cell = Arc::new(DeliveryLeaseCell::new(ch()));
        let gw = long_gateway(false, true);
        let outcome = run_long(&gw, &shared, &cell).await;
        assert!(
            matches!(
                outcome,
                super::super::terminal_long_chunks::WatcherLongChunksResult::Outcome(
                    toc::DeliveryOutcome::NotDelivered { .. }
                )
            ),
            "send failure maps to NotDelivered"
        );
        assert_eq!(gw.delete_calls.load(Ordering::SeqCst), 0);
        assert_eq!(shared.committed_relay_offset(ch()), 0);

        let http = Arc::new(Http::new("test-token"));
        let mut relay_ok = true;
        let mut direct = false;
        let mut visible = false;
        let mut external = false;
        let mut placeholder = Some(MessageId::new(MSG));
        let mut restored = true;
        let mut last_edit = String::from("streamed");
        let mut frozen = Vec::new();
        let super::super::terminal_long_chunks::WatcherLongChunksResult::Outcome(outcome) = outcome
        else {
            panic!("send failure must remain an ordinary controller outcome");
        };
        apply_watcher_long_chunks_result(
            outcome,
            &http,
            &shared,
            &ProviderKind::Claude,
            ch(),
            "AgentDesk-claude-8141",
            MessageId::new(MSG),
            "ordered response",
            true,
            &mut frozen,
            None,
            WatcherLongChunksLocals {
                relay_ok: &mut relay_ok,
                direct_send_delivered: &mut direct,
                tui_direct_anchor_terminal_body_visible: &mut visible,
                external_input_lease_consumed_by_relay: &mut external,
                placeholder_msg_id: &mut placeholder,
                placeholder_from_restored_inflight: &mut restored,
                last_edit_text: &mut last_edit,
                single_message_panel_footer_mode: false,
                completion_footer_terminal_target: &mut None,
            },
        )
        .await;
        assert!(
            !relay_ok,
            "failure maps back to retry-preserving relay_ok=false"
        );
        assert_eq!(placeholder, Some(MessageId::new(MSG)));
        assert!(restored);
        assert_eq!(last_edit, "streamed");
    }
}

#[cfg(unix)]
#[path = "streaming_harness_tests.rs"]
pub mod streaming_harness_tests;

#[cfg(test)]
#[cfg(unix)]
mod s2a1_frontier_tests {
    use crate::services::cluster::stream_relay::source_read_proof::tests::seal;
    use crate::services::tmux_common as tc;
    #[cfg(unix)]
    #[test]
    fn s2a1_watcher_entry_invalidates_movement_preserves_noop_and_generation_tuple() {
        let _host = crate::config::pin_runtime_host_for_test();
        use crate::services::{discord, provider::ProviderKind};
        use poise::serenity_prelude::ChannelId;
        let shared = discord::make_shared_data_for_tests();
        let channel = ChannelId::new(59_960_101);
        let session = "s2a1-watcher-entry";
        let coord = shared.tmux_relay_coord(channel);
        let (_dir, proof) = seal(session, 200);
        assert_eq!(
            format!(
                "{:?}",
                coord.publish_confirmed_for_tests(200, 7, 0, Some(&proof))
            ),
            "Published"
        );
        discord::tmux::advance_watcher_confirmed_end(
            &shared,
            &ProviderKind::Claude,
            channel,
            session,
            100,
            "s2a1_noop",
        );
        assert_eq!(coord.frontier_tuple_for_tests(), (200, 7, 0, true));
        let reached = std::rc::Rc::new(std::cell::Cell::new(false));
        let observed = reached.clone();
        let watched = coord.clone();
        coord.before_generation_for_tests(move || {
            observed.set(true);
            assert!(matches!(
                watched.reset_state.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
        });
        crate::services::tmux_common::spawn_markers::stamp_session_generation_marker(session)
            .expect("generation");
        discord::tmux::advance_watcher_confirmed_end(
            &shared,
            &ProviderKind::Claude,
            channel,
            session,
            300,
            "s2a1_move",
        );
        assert!(
            reached.get(),
            "the real writer reaches the centralized commit"
        );
        assert_eq!(
            coord.frontier_tuple_for_tests(),
            (
                300,
                crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(session),
                0,
                false
            )
        );
        tc::cleanup_session_temp_files(session);
    }
}

#[test]
fn legacy_wrapper_prompt_observation_accepts_spaced_json_type_forms() {
    assert!(watcher_batch_contains_relayable_response(
        br#"{"type": "assistant","message":{"content":[{"text":"ok"}]}}"#
    ));
    assert!(watcher_batch_contains_relayable_response(
        br#"{"type": "result","result":"ok"}"#
    ));
}

#[test]
fn orphan_reclaim_preserves_actual_panel_footer_answers() {
    use crate::services::discord::single_message_panel::compose_footer_status_block as compose;
    let multiline =
        crate::services::discord::placeholder_live_events::multiline_panels_for_probe_tests()
            .into_iter()
            .map(|panel| format!("실제 답변\n{}", compose("⠸", &panel)));
    for answer in
        crate::services::discord::placeholder_live_events::rendered_answers_for_probe_tests()
            .into_iter()
            .chain(multiline)
    {
        assert!(
            !watcher_should_reclaim_orphan_turn_placeholder(
                true,
                Some(MessageId::new(5305)),
                false,
                &answer
            ),
            "real answer must not authorize placeholder deletion: {answer:?}"
        );
    }
}

#[test]
fn terminal_readiness_stale_newer_frozen_prefix_ids_do_not_merge() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let tmux_session_name = "AgentDesk-claude-adk-cc";
    let current_offset = 100;
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        42,
        Some("adk-cc".to_string()),
        7,
        1001,
        1002,
        "prompt".to_string(),
        Some("session".to_string()),
        Some(tmux_session_name.to_string()),
        Some("/tmp/out.jsonl".to_string()),
        None,
        150,
    );
    state.turn_start_offset = Some(150);
    state.streaming_rollover_frozen_msg_ids = vec![10, 11];
    let should_adopt = true;
    let stale_newer = committed_anchor_cleanup_is_stale_for_newer_turn(
        Some(&state),
        None,
        tmux_session_name,
        current_offset,
    );
    let mut local = Vec::new();

    if should_adopt && !stale_newer {
        merge_persisted_rollover_frozen_msg_ids(&mut local, Some(&state), tmux_session_name);
    }

    assert!(stale_newer);
    assert!(
        local.is_empty(),
        "stale newer frozen prefix ids must not enter the old turn cleanup list"
    );
}

#[test]
fn loop_top_nonce_refresh_keeps_observed_nonce_for_id0_followup_at_current_offset() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let _root_guard = AgentdeskRootGuard::set(tmp.path());

    let provider = ProviderKind::Claude;
    let session = "AgentDesk-claude-adk-cc-4184-loop-top";
    let channel_id = 4_184_003u64;
    let current_offset = 50;

    let mut observed = fresh_idle_inflight(provider.clone(), channel_id, session, 0, 10);
    observed.turn_nonce = Some("turn-4184-observed".to_string());
    crate::services::discord::inflight::save_inflight_state(&observed)
        .expect("save observed id-0 turn");
    let mut watcher_identity =
        Some(crate::services::discord::inflight::InflightTurnIdentity::from_state(&observed));
    let mut captured_turn_nonce = observed.turn_nonce.clone();

    let mut followup =
        fresh_idle_inflight(provider.clone(), channel_id, session, 0, current_offset);
    followup.turn_nonce = Some("turn-4184-followup".to_string());
    crate::services::discord::inflight::save_inflight_state(&followup)
        .expect("replace with id-0 follow-up before loop-top refresh");

    refresh_watcher_turn_identity(
        &mut watcher_identity,
        &mut captured_turn_nonce,
        &provider,
        ChannelId::new(channel_id),
        session,
        current_offset,
    );

    assert_eq!(
        captured_turn_nonce.as_deref(),
        Some("turn-4184-observed"),
        "follow-up row at the current consumed offset must not replace the observed turn nonce"
    );

    let followup_identity =
        crate::services::discord::inflight::InflightTurnIdentity::from_state(&followup);
    let outcome =
        crate::services::discord::inflight::clear_inflight_state_if_matches_identity_turn_nonce(
            &provider,
            channel_id,
            &followup_identity,
            captured_turn_nonce.as_deref(),
        );

    assert_eq!(
        outcome,
        crate::services::discord::inflight::GuardedClearOutcome::UserMsgMismatch,
        "pinned observed nonce must make the late-read follow-up identity fail the guarded clear"
    );
    let survived = crate::services::discord::inflight::load_inflight_state(&provider, channel_id)
        .expect("follow-up inflight must survive");
    assert_eq!(survived.user_msg_id, 0);
    assert_eq!(survived.turn_start_offset, Some(current_offset));
    assert_eq!(survived.turn_nonce.as_deref(), Some("turn-4184-followup"));
}

#[test]
fn fallback_edit_failure_never_deletes_original_without_placeholder_probe() {
    assert!(!watcher_fallback_edit_failure_can_delete_original_placeholder(12, "partial answer"));
    assert!(!watcher_fallback_edit_failure_can_delete_original_placeholder(0, "partial answer"));
    assert!(!watcher_fallback_edit_failure_can_delete_original_placeholder(0, "⠙ Processing..."));
}
