use super::*;
pub(super) use retire_tests::run_worker;

/// The presence index (`PRESENT`) and the durable store root are PROCESS-WIDE
/// statics. Any test that calls `persist` / `delete` / `reset_present_for_tests`
/// / drives `run_worker` mutates them, so concurrent tests would stomp each
/// other (e.g. one test's `reset_present_for_tests` clearing another's gate).
/// Serialize all such tests on this module-local lock.
pub(super) fn worker_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
    LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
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

struct EnvReset(Option<std::ffi::OsString>);

impl Drop for EnvReset {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

/// Wrap a pure view into the worker's per-poll observation (no foreign
/// identity — the common already-finalized case).
fn obs(view: PriorTurnView) -> PriorTurnObservation {
    PriorTurnObservation {
        view,
        foreign_inflight_identity: None,
    }
}

fn base_view() -> PriorTurnView {
    PriorTurnView {
        inflight_present: false,
        inflight_is_own_anchor: false,
        mailbox_blocking_turn_present: false,
        mailbox_turn_is_own_anchor: false,
        runtime_binding_present: true,
    }
}

/// #3296 codex r3 (RED ③ — pure): the ABORT cleanup pins the worker's
/// LAST-VIEW identity, never the cleanup-instant row, when both exist.
/// RED pre-r3: the relay hook preferred the live row — when the final
/// poll's foreign row terminal-committed (tombstone + clear) and a
/// SUCCESSOR row appeared before the cleanup's read, the marker pinned
/// the successor: the genuine prior commit's tombstone never matched (no
/// `✅` from the real answer, bounded `⚠` instead) and the successor's own
/// commit could false-`✅` the possibly-unanswered anchor.
#[test]
fn abort_pin_prefers_last_view_identity_over_successor_row() {
    let last_view = Some((777_u64, "2026-06-10 12:00:00".to_string()));
    let successor = Some((888_u64, "2026-06-10 12:01:00".to_string()));
    assert_eq!(
        pin_abort_foreign_identity(last_view.clone(), || successor.clone()),
        last_view,
        "last-view is PRIMARY: a successor row must never repoint the pin (RED ③)"
    );
    // The primary path must not even READ the current row — the
    // cleanup-instant read is exactly what races the successor.
    let row_read = std::cell::Cell::new(false);
    assert_eq!(
        pin_abort_foreign_identity(last_view.clone(), || {
            row_read.set(true);
            successor.clone()
        }),
        last_view
    );
    assert!(
        !row_read.get(),
        "the row read must be skipped when a last-view identity exists"
    );
    // No-view fallback: the cleanup-instant row is the only evidence left
    // (conservative best-effort — see `pin_abort_foreign_identity`).
    assert_eq!(
        pin_abort_foreign_identity(None, || successor.clone()),
        successor
    );
    assert_eq!(pin_abort_foreign_identity(None, || None), None);
}

#[test]
fn abandoned_presence_clear_keeps_durable_record() {
    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };

    reset_present_for_tests();
    let mut rec = record("claude", 70, 700);
    rec.attempt_count = PENDING_START_MAX_CLAIM_ATTEMPTS;
    persist(&rec).unwrap();

    assert!(pending_synthetic_start_present("claude", 70));
    assert!(
        pending_synthetic_start_abandoned("claude", 70),
        "a capped durable attempt_count with no active worker is an abandoned claim"
    );
    assert!(clear_abandoned_synthetic_start_presence("claude", 70));
    assert!(
        !pending_synthetic_start_present("claude", 70),
        "the #3333 clear removes only the in-memory gate"
    );
    assert_eq!(
        load_all()
            .into_iter()
            .filter(|record| record.provider == "claude" && record.channel_id == 70)
            .count(),
        1,
        "the durable record must remain for restart retry"
    );

    reset_present_for_tests();
}

/// #3282 test double for the ABORT-path anchor `⏳` cleanup, following the
/// `ViewFn`/`ClaimFn` boxed-closure convention. Records each invocation —
/// and the last-view foreign identity it received (codex r2) — so a test
/// can pin WHEN the cleanup fires (terminal backstop ABORT only) and what
/// identity the worker threaded, and when it must NOT fire (successful
/// claim — the normal `⏳ → ✅` completion owns the anchor; retry
/// exhaustion — the record is retained for restart).
type RecordedForeignIdentity = Arc<Mutex<Option<Option<(u64, String)>>>>;
fn recording_abort_cleanup() -> (
    AbortCleanupFn,
    Arc<std::sync::atomic::AtomicU32>,
    RecordedForeignIdentity,
) {
    use std::sync::atomic::{AtomicU32, Ordering};
    let calls = Arc::new(AtomicU32::new(0));
    let identity: RecordedForeignIdentity = Arc::new(Mutex::new(None));
    let calls_for_fn = calls.clone();
    let identity_for_fn = identity.clone();
    let cleanup: AbortCleanupFn = Box::new(move |_shared, _record, foreign| {
        let calls = calls_for_fn.clone();
        let identity = identity_for_fn.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            *identity.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(foreign);
        })
    });
    (cleanup, calls, identity)
}

/// A [`ReclaimOrphanFn`] that never reclaims. Preserves the
/// pre-#3982 backstop behavior for every test that does not exercise the
/// orphan-reclaim path — the worker escalates/aborts exactly as before.
fn never_reclaim_orphan() -> ReclaimOrphanFn {
    Box::new(|_shared, _record| Box::pin(async move { ReclaimStaleForeignOutcome::None }))
}

fn record(provider: &str, channel_id: u64, anchor: u64) -> TuiDirectPendingStart {
    TuiDirectPendingStart {
        hosted_source: None,
        hosted_source_checked: false,
        provider: provider.to_string(),
        channel_id,
        tmux_session_name: format!("tmux-{channel_id}"),
        prompt_text: "/loop tick".to_string(),
        anchor_message_id: anchor,
        lease_relay_owner: "bridge_adapter".to_string(),
        lease_runtime_kind: Some("claude_tui".to_string()),
        lease_turn_id: None,
        lease_session_key: None,
        generation: 0,
        created_at_ms: 0,
        observed_at_ms: 0,
        state: PendingStartState::Waiting,
        attempt_count: 0,
        captured_source: None,
        native_turn_id: None,
    }
}

fn local_timestamp_age_secs(age_secs: i64) -> String {
    (chrono::Local::now() - chrono::Duration::seconds(age_secs))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn inflight_fixture_path(
    root: &std::path::Path,
    provider: &crate::services::provider::ProviderKind,
    channel_id: u64,
) -> std::path::PathBuf {
    root.join("runtime")
        .join("discord_inflight")
        .join(provider.as_str())
        .join(format!("{channel_id}.json"))
}

fn write_inflight_fixture(
    root: &std::path::Path,
    provider: &crate::services::provider::ProviderKind,
    state: &super::super::inflight::InflightTurnState,
) {
    let path = inflight_fixture_path(root, provider, state.channel_id);
    std::fs::create_dir_all(path.parent().expect("inflight parent"))
        .expect("create inflight fixture dir");
    let existing_generation = std::fs::read_to_string(&path)
        .ok()
        .and_then(|content| {
            serde_json::from_str::<super::super::inflight::InflightTurnState>(&content).ok()
        })
        .map(|state| state.save_generation)
        .unwrap_or(0);
    let mut state = state.clone();
    state.save_generation = existing_generation.saturating_add(1);
    std::fs::write(
        path,
        serde_json::to_string_pretty(&state).expect("serialize inflight fixture"),
    )
    .expect("write inflight fixture");
}

fn stale_foreign_state(
    provider: crate::services::provider::ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
    tmux_session_name: &str,
    output_path: &std::path::Path,
) -> super::super::inflight::InflightTurnState {
    let mut state = super::super::inflight::InflightTurnState::new(
        provider,
        channel_id,
        None,
        1,
        user_msg_id,
        user_msg_id + 1,
        "stale foreign turn".to_string(),
        None,
        Some(tmux_session_name.to_string()),
        Some(output_path.to_string_lossy().to_string()),
        None,
        0,
    );
    let stale_at = local_timestamp_age_secs(STALE_FOREIGN_INFLIGHT_MIN_AGE_SECS + 1);
    state.started_at = stale_at.clone();
    state.updated_at = stale_at;
    state.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
    state
}

fn stamp_claude_ready_for_input_evidence(
    state: &mut super::super::inflight::InflightTurnState,
    output_path: &std::path::Path,
) {
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    state.last_offset = std::fs::metadata(output_path)
        .expect("ready output metadata")
        .len();
}

fn restart_orphan_state(
    current_generation: u64,
    committed_age_secs: i64,
) -> super::super::inflight::InflightTurnState {
    let mut state = super::super::inflight::InflightTurnState::new(
        crate::services::provider::ProviderKind::Claude,
        4_805_001,
        None,
        1,
        4_805_101,
        4_805_102,
        "committed restart orphan".to_string(),
        None,
        Some("tmux-4805".to_string()),
        None,
        None,
        0,
    );
    state.terminal_delivery_committed = true;
    state.born_generation = current_generation.saturating_sub(1);
    state.updated_at = local_timestamp_age_secs(committed_age_secs);
    state
}

#[test]
fn restart_orphan_claude_tui_without_runtime_output_path_stays_not_ready() {
    let mut state = restart_orphan_state(17, RESTART_ORPHAN_COMMITTED_GRACE_SECS + 1);
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    assert!(claude_tui_output_path_missing(&state));
    assert!(
        !restart_orphan_independent_pane_ready(
            &state,
            crate::services::tmux_turn_liveness::IndependentTmuxReadiness::ReadyForInput,
        ),
        "missing ClaudeTui runtime output must override independent pane readiness"
    );
}

#[test]
fn restart_request_window_sidecar_keeps_old_process_epoch() {
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::TempDir::new().expect("runtime root");
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };

    let old_process_generation = super::super::runtime_store::allocate_process_generation();
    assert_eq!(old_process_generation, 1);
    super::super::runtime_store::set_process_generation_for_tests(Some(old_process_generation));
    let previewed_replacement_generation = super::super::runtime_store::next_process_generation();
    assert_eq!(previewed_replacement_generation, 2);
    assert_eq!(
        super::super::runtime_store::process_generation(),
        old_process_generation,
        "restart request preview must not advance the durable counter during quiesce"
    );

    let state = super::super::inflight::InflightTurnState::new(
        crate::services::provider::ProviderKind::Claude,
        4_805_003,
        None,
        1,
        4_805_103,
        4_805_104,
        "born while restart request is quiescing".to_string(),
        None,
        Some("tmux-4805-request-window".to_string()),
        None,
        None,
        0,
    );
    assert_eq!(state.born_generation, old_process_generation);
    assert!(inflight_generation_precedes_current(
        &state,
        previewed_replacement_generation
    ));
    super::super::runtime_store::set_process_generation_for_tests(None);
}

/// #3154 interleave integration test (design point: tokio interleave with
/// `tokio::time::pause()`):
///   - channel A's wakeup DEFERS while a seeded turn1 inflight is undrained;
///   - channel B relays FIRST (no cross-channel starvation: B's worker is on
///     a different channel lock and finishes immediately);
///   - A claims ONLY after turn1's inflight clears, and the EOF offset the
///     claim reads at THAT moment is recorded (asserting the claim is seeded
///     post-drain, never from the stale prior cursor).
// SAFETY (await_holding_lock): `worker_test_lock()` serializes tests that
// mutate the process-wide PRESENT index / durable store root; the guard is
// held across `tokio::time::advance` awaits that drive `run_worker`.
// Releasing before the awaits would let concurrent tests stomp the statics.
// Test-only.
#[allow(clippy::await_holding_lock)]
#[tokio::test(start_paused = true)]
async fn channel_a_defers_until_prior_clears_while_channel_b_does_not_starve() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    reset_present_for_tests();
    let shared = super::super::make_shared_data_for_tests();

    // ---- Channel A: prior turn1 inflight is UNDRAINED at first. ----
    let a_prior_undrained = Arc::new(AtomicBool::new(true));
    // The "EOF offset" the claim would read: starts at the stale prior
    // cursor (100) and only advances to the post-drain frontier (250) once
    // turn1's inflight clears. The claim must capture 250, not 100.
    let a_eof_when_claimed = Arc::new(AtomicU64::new(0));

    let a_undrained_for_view = a_prior_undrained.clone();
    let a_view: ViewFn = Box::new(move |_shared, _record| {
        let undrained = a_undrained_for_view.clone();
        Box::pin(async move {
            Some(obs(PriorTurnView {
                // turn1 inflight present until drained.
                inflight_present: undrained.load(Ordering::SeqCst),
                inflight_is_own_anchor: false,
                mailbox_blocking_turn_present: false,
                mailbox_turn_is_own_anchor: false,
                runtime_binding_present: true,
            }))
        })
    });
    let a_undrained_for_claim = a_prior_undrained.clone();
    let a_eof_for_claim = a_eof_when_claimed.clone();
    let a_claim: ClaimFn = Box::new(move |_shared, _record| {
        let undrained = a_undrained_for_claim.clone();
        let eof = a_eof_for_claim.clone();
        Box::pin(async move {
            // The relay cursor is the stale 100 while undrained, EOF 250 once
            // drained. The claim reads it FRESH at claim time.
            let offset = if undrained.load(Ordering::SeqCst) {
                100
            } else {
                250
            };
            eof.store(offset, Ordering::SeqCst);
            true
        })
    });

    let rec_a = record("claude", 1, 11);
    persist(&rec_a).unwrap();
    assert!(
        pending_synthetic_start_present("claude", 1),
        "A's pending start gates the watcher/idle-queue immediately"
    );
    let (a_cleanup, a_cleanup_calls, _) = recording_abort_cleanup();
    let a_handle = tokio::spawn(run_worker(
        shared.clone(),
        rec_a,
        a_view,
        a_claim,
        a_cleanup,
        never_reclaim_orphan(),
    ));

    // ---- Channel B: prior turn already finalized → relays immediately. ----
    let b_claimed = Arc::new(AtomicBool::new(false));
    let b_view: ViewFn = Box::new(move |_shared, _record| {
        Box::pin(async move {
            Some(obs(PriorTurnView {
                inflight_present: false,
                inflight_is_own_anchor: false,
                mailbox_blocking_turn_present: false,
                mailbox_turn_is_own_anchor: false,
                runtime_binding_present: true,
            }))
        })
    });
    let b_claimed_for_claim = b_claimed.clone();
    let b_claim: ClaimFn = Box::new(move |_shared, _record| {
        let claimed = b_claimed_for_claim.clone();
        Box::pin(async move {
            claimed.store(true, Ordering::SeqCst);
            true
        })
    });
    let rec_b = record("claude", 2, 22);
    persist(&rec_b).unwrap();
    let (b_cleanup, b_cleanup_calls, _) = recording_abort_cleanup();
    let b_handle = tokio::spawn(run_worker(
        shared.clone(),
        rec_b,
        b_view,
        b_claim,
        b_cleanup,
        never_reclaim_orphan(),
    ));

    // B is on a DIFFERENT channel lock; it must finish without waiting for A.
    b_handle.await.unwrap();
    assert!(
        b_claimed.load(Ordering::SeqCst),
        "channel B must NOT be starved by channel A's deferral (no inline cross-channel wait)"
    );
    assert!(
        a_eof_when_claimed.load(Ordering::SeqCst) == 0,
        "channel A must STILL be waiting (its prior turn1 inflight has not drained)"
    );
    assert!(
        pending_synthetic_start_present("claude", 1),
        "A's pending start still gates while it waits"
    );

    // Now drain turn1 (the prior user turn's relay completes).
    a_prior_undrained.store(false, Ordering::SeqCst);
    // Let the ~100ms poll elapse under paused time.
    tokio::time::advance(PENDING_START_POLL * 2).await;
    a_handle.await.unwrap();

    assert_eq!(
        a_eof_when_claimed.load(Ordering::SeqCst),
        250,
        "channel A claimed ONLY after turn1 drained, seeding the FRESH post-drain EOF (250), \
         never the stale prior cursor (100) — this is what prevents the response_sent_offset \
         collision"
    );
    assert!(
        !pending_synthetic_start_present("claude", 1),
        "A's pending start cleared after the claim (gate releases)"
    );
    assert_eq!(
        a_cleanup_calls.load(Ordering::SeqCst) + b_cleanup_calls.load(Ordering::SeqCst),
        0,
        "#3282: a SUCCESSFUL claim must never run the abort reaction cleanup — \
         the normal watcher/recovery ⏳ → ✅ completion owns these anchors"
    );
    reset_present_for_tests();
}

// ====================================================================
// #3154 P2-2 — codex P1/P2 regression coverage for the deferred-claim
// safety properties. Each test drives the REAL `run_worker` (or the REAL
// durable `load_all` restore path) and is RED→GREEN: a comment on each
// assertion names the neutralization that makes it fail.
// ====================================================================

#[test]
fn stale_foreign_inflight_dead_frontier_is_demoted_via_finalizer_cancel() {
    let _guard = worker_test_lock();
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::TempDir::new().expect("runtime root");
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    current_thread_rt().block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let provider = crate::services::provider::ProviderKind::Claude;
        let channel_id = 4_030_110;
        let channel = poise::serenity_prelude::ChannelId::new(channel_id);
        let stale_msg = 4_030_210;
        let anchor = 4_030_310;
        let tmux = "tmux-4030-stale-foreign";
        let output_path = root.path().join("stale-foreign.jsonl");
        std::fs::write(
            &output_path,
            r#"{"type":"system","subtype":"init","session_id":"s"}"#,
        )
        .expect("write output");
        let token = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            super::super::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                poise::serenity_prelude::UserId::new(1),
                poise::serenity_prelude::MessageId::new(stale_msg),
            )
            .await
        );
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let mut state =
            stale_foreign_state(provider.clone(), channel_id, stale_msg, tmux, &output_path);
        state.turn_nonce = token.turn_nonce().map(str::to_owned);
        stamp_claude_ready_for_input_evidence(&mut state, &output_path);
        write_inflight_fixture(root.path(), &provider, &state);
        let mut rec = record("claude", channel_id, anchor);
        rec.tmux_session_name = tmux.to_string();

        assert!(
            stale_foreign_inflight_is_reclaimable_at(&state, &rec, chrono::Utc::now().timestamp(),),
            "fixture must satisfy the #4030 age + dead-frontier cutoff"
        );
        assert!(demote_stale_foreign_inflight_if_current(&shared, &rec).await);

        assert!(
            super::super::inflight::load_inflight_state(&provider, channel_id).is_none(),
            "stale foreign inflight must be cleared through the finalizer"
        );
        assert!(
            token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
            "stale foreign finalizer cancel must release the owning mailbox token"
        );
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    });
}

#[test]
fn committed_leaked_foreign_row_clears_then_pending_start_claims() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    reset_present_for_tests();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("test runtime");
    rt.block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let provider = crate::services::provider::ProviderKind::Claude;
        let channel_id = 4_035_020;
        let channel = poise::serenity_prelude::ChannelId::new(channel_id);
        let stale_msg = 4_035_120;
        let anchor = 4_035_220;
        let tmux = "tmux-4035-committed-leak";
        let stale_output = temp.path().join("committed-leak.jsonl");
        std::fs::write(
            &stale_output,
            r#"{"type":"result","result":"delivered","session_id":"s"}"#,
        )
        .expect("write terminal jsonl");
        let stale_token = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            super::super::mailbox_try_start_turn(
                &shared,
                channel,
                stale_token.clone(),
                poise::serenity_prelude::UserId::new(1),
                poise::serenity_prelude::MessageId::new(stale_msg),
            )
            .await
        );
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::Relaxed);

        let mut stale_state =
            stale_foreign_state(provider.clone(), channel_id, stale_msg, tmux, &stale_output);
        stale_state.turn_nonce = stale_token.turn_nonce().map(str::to_owned);
        stale_state.full_response = "delivered".to_string();
        stale_state.response_sent_offset = stale_state.full_response.len();
        stale_state.last_offset = std::fs::metadata(&stale_output)
            .expect("terminal jsonl metadata")
            .len();
        write_inflight_fixture(temp.path(), &provider, &stale_state);

        let mut rec = record("claude", channel_id, anchor);
        rec.tmux_session_name = tmux.to_string();
        let (watcher, watcher_cancel) = test_watcher_handle(tmux, &stale_output);
        shared.tmux_watchers.insert(channel, watcher);
        assert!(!demote_stale_foreign_inflight_if_current(&shared, &rec).await);
        assert!(!watcher_cancel.load(Ordering::Acquire));
        assert!(!stale_token.cancelled.load(Ordering::Acquire));

        use super::super::outbound::delivery_record::{
            ExactJsonlSourceIdentity, record_historical_pinned_delivery,
            record_pinned_delivery_metadata,
        };
        let mut source = ExactJsonlSourceIdentity {
            provider: "claude".into(),
            tmux_session_name: tmux.into(),
            turn_nonce: "another-episode".into(),
            range: (0, stale_state.last_offset),
            generation_mtime_ns: 1,
            offset_authority_channel_id: channel_id,
            delivery_channel_id: channel_id,
        };
        record_pinned_delivery_metadata(&source, "delivered", stale_msg);
        assert!(!demote_stale_foreign_inflight_if_current(&shared, &rec).await);
        source.turn_nonce = stale_token.turn_nonce().unwrap().to_owned();
        record_historical_pinned_delivery(&source, stale_state.current_msg_id).unwrap();
        record_pinned_delivery_metadata(&source, "delivered", stale_msg);
        persist(&rec).unwrap();
        assert!(pending_synthetic_start_present("claude", channel_id));

        let provider_for_view = provider.clone();
        let view: ViewFn = Box::new(move |_shared, record| {
            let provider = provider_for_view.clone();
            Box::pin(async move {
                let inflight =
                    super::super::inflight::load_inflight_state(&provider, record.channel_id);
                let inflight_is_own_anchor = inflight.as_ref().is_some_and(|state| {
                    state.turn_source == super::super::inflight::TurnSource::ExternalInput
                        && state.tmux_session_name.as_deref()
                            == Some(record.tmux_session_name.as_str())
                        && state.user_msg_id == record.anchor_message_id
                });
                let foreign_inflight_identity = inflight
                    .as_ref()
                    .filter(|_| !inflight_is_own_anchor)
                    .map(|state| (state.user_msg_id, state.started_at.clone()));
                Some(PriorTurnObservation {
                    view: PriorTurnView {
                        inflight_present: inflight.is_some(),
                        inflight_is_own_anchor,
                        mailbox_blocking_turn_present: false,
                        mailbox_turn_is_own_anchor: false,
                        runtime_binding_present: true,
                    },
                    foreign_inflight_identity,
                })
            })
        });

        let claim_calls = Arc::new(AtomicU32::new(0));
        let claim_calls_for_fn = claim_calls.clone();
        let provider_for_claim = provider.clone();
        let root_for_claim = temp.path().to_path_buf();
        let claim: ClaimFn = Box::new(move |shared, record| {
            let calls = claim_calls_for_fn.clone();
            let provider = provider_for_claim.clone();
            let root = root_for_claim.clone();
            Box::pin(async move {
                let channel = poise::serenity_prelude::ChannelId::new(record.channel_id);
                let token = Arc::new(crate::services::provider::CancelToken::new());
                let started = super::super::mailbox_try_start_turn(
                    shared,
                    channel,
                    token,
                    poise::serenity_prelude::UserId::new(1),
                    poise::serenity_prelude::MessageId::new(record.anchor_message_id),
                )
                .await;
                if !started {
                    return false;
                }
                let fresh_output = root.join("fresh-claim.jsonl");
                std::fs::write(&fresh_output, "").expect("write fresh output");
                let mut fresh = super::super::inflight::InflightTurnState::new(
                    provider.clone(),
                    record.channel_id,
                    None,
                    1,
                    record.anchor_message_id,
                    record.anchor_message_id + 1,
                    record.prompt_text.clone(),
                    None,
                    Some(record.tmux_session_name.clone()),
                    Some(fresh_output.to_string_lossy().to_string()),
                    None,
                    0,
                );
                fresh.turn_source = super::super::inflight::TurnSource::ExternalInput;
                fresh.injected_prompt_message_id = Some(record.anchor_message_id);
                fresh.set_relay_owner_kind(super::super::inflight::RelayOwnerKind::Watcher);
                write_inflight_fixture(&root, &provider, &fresh);
                calls.fetch_add(1, Ordering::SeqCst);
                true
            })
        });
        let reclaim: ReclaimOrphanFn = Box::new(|shared, record| {
            Box::pin(async move {
                if demote_stale_foreign_inflight_if_current(shared, record).await {
                    ReclaimStaleForeignOutcome::StaleForeignDemoted
                } else {
                    ReclaimStaleForeignOutcome::None
                }
            })
        });

        let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
        let handle = tokio::spawn(run_worker(
            shared.clone(),
            rec,
            view,
            claim,
            abort_cleanup,
            reclaim,
        ));
        tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
        tokio::task::yield_now().await;
        handle.await.unwrap();

        assert_eq!(
            claim_calls.load(Ordering::SeqCst),
            1,
            "committed leaked row must clear before the new pending start claims"
        );
        assert_eq!(
            abort_cleanup_calls.load(Ordering::SeqCst),
            0,
            "committed delivery self-heal is a completion clear, not an abort"
        );
        assert!(
            stale_token
                .cancelled
                .load(std::sync::atomic::Ordering::Relaxed),
            "finalizer Complete must release the stale committed mailbox token"
        );
        let current = super::super::inflight::load_inflight_state(&provider, channel_id)
            .expect("fresh claimed inflight must exist");
        assert_eq!(current.user_msg_id, anchor);
        assert_eq!(
            current.turn_source,
            super::super::inflight::TurnSource::ExternalInput
        );
        assert!(
            !pending_synthetic_start_present("claude", channel_id),
            "successful fresh claim must release the pending-start gate"
        );
        assert!(!watcher_cancel.load(Ordering::Acquire));
        reset_present_for_tests();
    });
}

#[test]
fn stale_foreign_gate_pass_then_generation_mismatch_preserves_turn() {
    let _guard = worker_test_lock();
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::TempDir::new().expect("runtime root");
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    current_thread_rt().block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let provider = crate::services::provider::ProviderKind::Claude;
        let channel_id = 4_030_118;
        let channel = poise::serenity_prelude::ChannelId::new(channel_id);
        let stale_msg = 4_030_218;
        let tmux = "tmux-4030-generation-race";
        let output_path = root.path().join("ready-generation-race.jsonl");
        std::fs::write(
            &output_path,
            r#"{"type":"result","result":"done","session_id":"s"}"#,
        )
        .expect("write terminal output");
        let token = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            super::super::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                poise::serenity_prelude::UserId::new(1),
                poise::serenity_prelude::MessageId::new(stale_msg),
            )
            .await
        );
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let state =
            stale_foreign_state(provider.clone(), channel_id, stale_msg, tmux, &output_path);
        write_inflight_fixture(root.path(), &provider, &state);
        let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
        watcher
            .last_heartbeat_ts_ms
            .store(1, std::sync::atomic::Ordering::Release);
        shared.tmux_watchers.insert(channel, watcher);
        let mut rec = record("claude", channel_id, 4_030_318);
        rec.tmux_session_name = tmux.to_string();

        let hook_root = root.path().to_path_buf();
        let hook_provider = provider.clone();
        let _hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move |point| {
            if point != DestructiveCancelHookPoint::PostGate {
                return;
            }
            let current = super::super::inflight::load_inflight_state(&hook_provider, channel_id)
                .expect("load post-gate inflight");
            write_inflight_fixture(&hook_root, &hook_provider, &current);
        }));

        assert!(!demote_stale_foreign_inflight_if_current(&shared, &rec).await);
        assert!(!watcher_cancel.load(std::sync::atomic::Ordering::Acquire));
        assert!(shared.tmux_watchers.has_live_watcher_handle(tmux));
        assert!(!token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
        assert!(super::super::inflight::load_inflight_state(&provider, channel_id).is_some());
    });
}

/// #5071 T3-A1 fixed mutation gates (a) and (e) for the non-canceling
/// helper: under `Enforce`, a respawn of the same tmux NAME between the pin
/// capture and the registry CAS must leave the new incarnation's watcher
/// running. This helper does not cancel internally, so restoring the pre-A1
/// store inside the flock callback, or dropping the nonce conjunct from the
/// CAS, both fail here.
#[cfg(unix)]
#[test]
fn enforce_mode_stale_foreign_demote_refuses_across_a_respawn() {
    let _guard = worker_test_lock();
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::TempDir::new().expect("runtime root");
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    let _mode = super::super::tmux_watcher_registry::set_execution_identity_mode_for_tests(
        crate::config::ExecutionIdentityMode::Enforce,
    );
    current_thread_rt().block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let provider = crate::services::provider::ProviderKind::Claude;
        let channel_id = 4_030_119;
        let channel = poise::serenity_prelude::ChannelId::new(channel_id);
        let stale_msg = 4_030_219;
        let tmux = "tmux-4030-a1-respawn";
        let output_path = root.path().join("ready-a1-respawn.jsonl");
        std::fs::write(
            &output_path,
            r#"{"type":"system","subtype":"init","session_id":"s"}"#,
        )
        .expect("write ready output");
        let token = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            super::super::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                poise::serenity_prelude::UserId::new(1),
                poise::serenity_prelude::MessageId::new(stale_msg),
            )
            .await
        );
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let mut state =
            stale_foreign_state(provider.clone(), channel_id, stale_msg, tmux, &output_path);
        stamp_claude_ready_for_input_evidence(&mut state, &output_path);
        write_inflight_fixture(root.path(), &provider, &state);
        let (watcher, watcher_cancel) = test_watcher_handle(tmux, &output_path);
        watcher
            .last_heartbeat_ts_ms
            .store(1, std::sync::atomic::Ordering::Release);
        shared.tmux_watchers.insert(channel, watcher);
        let mut rec = record("claude", channel_id, 4_030_319);
        rec.tmux_session_name = tmux.to_string();
        let first_nonce = crate::services::tmux_common::spawn_markers::write_spawn_nonce(tmux)
            .expect("first spawn nonce");

        let _hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move |point| {
            if point != DestructiveCancelHookPoint::PreRegistryCas {
                return;
            }
            let respawned = crate::services::tmux_common::spawn_markers::write_spawn_nonce(tmux)
                .expect("respawn nonce");
            assert_ne!(first_nonce, respawned, "each spawn mints a fresh nonce");
        }));

        assert!(!demote_stale_foreign_inflight_if_current(&shared, &rec).await);
        assert!(
            !watcher_cancel.load(std::sync::atomic::Ordering::Acquire),
            "Enforce must refuse to cancel across a respawn of the same tmux session name"
        );
        assert!(shared.tmux_watchers.has_live_watcher_handle(tmux));
        assert!(!token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
    });
}

/// Which delivery lease the pre-CAS window takes in one run of
/// [`stale_foreign_demote_under_delivery_lease`].
#[derive(Clone, Copy)]
enum DeliveryLeaseArm {
    /// This turn's own key, deadline in the future: a terminal delivery for
    /// the very turn being destroyed is in flight.
    LiveMatched,
    /// This turn's own key, deadline already elapsed: a DEAD holder.
    ExpiredMatched,
    /// A live lease under some OTHER turn's key.
    LiveForeign,
}

/// What one run of [`stale_foreign_demote_under_delivery_lease`] left behind.
struct DeliveryFenceOutcome {
    demoted: bool,
    cancelled: bool,
    session_still_registered: bool,
    turn_cancelled: bool,
    inflight_present: bool,
}

/// Drive one stale-FOREIGN demote in which the post-gate / pre-CAS window
/// takes the channel's delivery lease under `arm`.
///
/// The identity conjuncts cannot be what decides any of these runs: the
/// session is never respawned and the registry row never moves, so the
/// session key, the cancel pointer, the owner channel and the output path
/// all still match at the CAS. Only the S4 delivery conjunct differs
/// between the arms.
async fn stale_foreign_demote_under_delivery_lease(
    root: &std::path::Path,
    channel_id: u64,
    label: &str,
    arm: DeliveryLeaseArm,
) -> DeliveryFenceOutcome {
    let shared = super::super::make_shared_data_for_tests();
    let provider = crate::services::provider::ProviderKind::Claude;
    let channel = poise::serenity_prelude::ChannelId::new(channel_id);
    let stale_msg = channel_id + 100;
    let tmux = format!("tmux-5071-s4r2-{label}");
    let output_path = root.join(format!("ready-s4r2-{label}.jsonl"));
    std::fs::write(
        &output_path,
        r#"{"type":"system","subtype":"init","session_id":"s"}"#,
    )
    .expect("write ready output");
    let token = Arc::new(crate::services::provider::CancelToken::new());
    assert!(
        super::super::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            poise::serenity_prelude::UserId::new(1),
            poise::serenity_prelude::MessageId::new(stale_msg),
        )
        .await
    );
    shared
        .restart
        .global_active
        .store(1, std::sync::atomic::Ordering::Relaxed);
    let mut state =
        stale_foreign_state(provider.clone(), channel_id, stale_msg, &tmux, &output_path);
    state.turn_nonce = token.turn_nonce().map(str::to_owned);
    stamp_claude_ready_for_input_evidence(&mut state, &output_path);
    write_inflight_fixture(root, &provider, &state);
    let (watcher, watcher_cancel) = test_watcher_handle(&tmux, &output_path);
    watcher
        .last_heartbeat_ts_ms
        .store(1, std::sync::atomic::Ordering::Release);
    shared.tmux_watchers.insert(channel, watcher);
    let mut rec = record("claude", channel_id, channel_id + 200);
    rec.tmux_session_name = tmux.clone();

    // The key the production fence re-reads against, derived exactly the way
    // `DestructiveCancelProbeSnapshot::from_pinned_state` derives it — from
    // the same inflight row this fixture just wrote.
    let matched_key = state.delivery_lease_key(
        channel,
        shared.restart.current_generation,
        "s4_r2_tui_delivery_fence_test",
    );
    let (lease_key, deadline_ms) = match arm {
        DeliveryLeaseArm::LiveMatched => (
            matched_key,
            super::super::lease_now_ms().saturating_add(super::super::DELIVERY_LEASE_DEADLINE_MS),
        ),
        // Strictly in the past on the same monotonic clock the fence reads,
        // which only moves forward from here.
        DeliveryLeaseArm::ExpiredMatched => {
            (matched_key, super::super::lease_now_ms().saturating_sub(1))
        }
        DeliveryLeaseArm::LiveForeign => {
            let foreign = super::super::DeliveryLeaseKey::new_for_site(
                channel,
                shared.restart.current_generation,
                stale_msg + 5_000,
                None,
                None,
                "s4_r2_tui_delivery_fence_test.foreign",
            );
            assert_ne!(
                matched_key, foreign,
                "the foreign arm needs a genuinely different turn key"
            );
            (
                foreign,
                super::super::lease_now_ms()
                    .saturating_add(super::super::DELIVERY_LEASE_DEADLINE_MS),
            )
        }
    };

    let hook_shared = Arc::clone(&shared);
    let lease_slot = Mutex::new(Some((lease_key, deadline_ms)));
    let _hook = set_destructive_cancel_post_gate_hook_for_tests(Arc::new(move |point| {
        if point != DestructiveCancelHookPoint::PreRegistryCas {
            return;
        }
        if let Some((key, deadline_ms)) = lease_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            assert!(
                hook_shared.delivery_lease(channel).try_acquire(
                    key,
                    super::super::LeaseHolder::Sink,
                    0,
                    128,
                    deadline_ms,
                ),
                "the pre-CAS window must be able to take this channel's delivery lease"
            );
        }
    }));

    let demoted = demote_stale_foreign_inflight_if_current(&shared, &rec).await;
    DeliveryFenceOutcome {
        demoted,
        cancelled: watcher_cancel.load(std::sync::atomic::Ordering::Acquire),
        session_still_registered: shared.tmux_watchers.has_live_watcher_handle(&tmux),
        turn_cancelled: token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
        inflight_present: super::super::inflight::load_inflight_state(&provider, channel_id)
            .is_some(),
    }
}

/// #5071 relay-tail S4 r2 (P1-2 ③): the TUI-direct half of the delivery
/// fence, symmetric with the relay-recovery sibling
/// `relay_recovery::tests::post_gate_identity_matched_live_delivery_lease_blocks_dead_frontier_watcher_cancel`.
///
/// Both production call sites bind `TerminalDeliveryFence`, but until this
/// slice only the relay one had a behavioural test — the TUI site's conjunct
/// was asserted by nothing at all, so detaching it there was invisible. The
/// three arms are the relay test's three, driven through
/// `demote_stale_foreign_inflight_if_current`:
///
///   * arm A — this turn's lease is live: the registry CAS must refuse, and
///     because this helper stores `cancel` only AFTER a successful CAS, the
///     watcher must be left registered, uncancelled and still relaying.
///   * arm B — the same key, deadline elapsed. A dead holder must not strand
///     the watcher; this is what bounds the veto.
///   * arm C — a live lease under a DIFFERENT turn key, which is not this
///     destruction's business. Without the key comparison the veto would be
///     channel-wide and a later turn's lease would block stale-watcher
///     cleanup forever.
///
/// Dropping `.with_terminal_delivery_fence(..)` from the TUI call site fails
/// arm A; widening the conjunct to "any lease held" fails arm C; dropping the
/// deadline comparison fails arm B.
#[test]
fn stale_foreign_demote_refuses_only_a_live_identity_matched_delivery_lease() {
    let _guard = worker_test_lock();
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::TempDir::new().expect("runtime root");
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    current_thread_rt().block_on(async {
        let live = stale_foreign_demote_under_delivery_lease(
            root.path(),
            4_030_140,
            "lease-live",
            DeliveryLeaseArm::LiveMatched,
        )
        .await;
        assert!(!live.demoted);
        assert!(
            !live.cancelled,
            "a live identity-matched delivery lease must veto the committed watcher cancel"
        );
        assert!(live.session_still_registered);
        assert!(!live.turn_cancelled);
        assert!(live.inflight_present);

        let expired = stale_foreign_demote_under_delivery_lease(
            root.path(),
            4_030_141,
            "lease-expired",
            DeliveryLeaseArm::ExpiredMatched,
        )
        .await;
        assert!(expired.demoted);
        assert!(
            expired.cancelled,
            "an expired lease is a dead holder and must not strand the watcher"
        );
        assert!(!expired.session_still_registered);
        assert!(expired.turn_cancelled);

        let foreign = stale_foreign_demote_under_delivery_lease(
            root.path(),
            4_030_142,
            "lease-foreign",
            DeliveryLeaseArm::LiveForeign,
        )
        .await;
        assert!(foreign.demoted);
        assert!(
            foreign.cancelled,
            "another turn's delivery lease is not this destruction's business"
        );
        assert!(!foreign.session_still_registered);
        assert!(foreign.turn_cancelled);
    });
}

#[test]
fn stale_foreign_same_identity_revival_blocks_destructive_cancel() {
    let _guard = worker_test_lock();
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::TempDir::new().expect("runtime root");
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    current_thread_rt().block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let provider = crate::services::provider::ProviderKind::Claude;
        let channel_id = 4_030_114;
        let channel = poise::serenity_prelude::ChannelId::new(channel_id);
        let stale_msg = 4_030_214;
        let anchor = 4_030_314;
        let tmux = "tmux-4030-revival";
        let output_path = root.path().join("revival.jsonl");
        std::fs::write(&output_path, "halted").expect("write output");
        let token = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            super::super::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                poise::serenity_prelude::UserId::new(1),
                poise::serenity_prelude::MessageId::new(stale_msg),
            )
            .await
        );
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let state =
            stale_foreign_state(provider.clone(), channel_id, stale_msg, tmux, &output_path);
        write_inflight_fixture(root.path(), &provider, &state);
        let mut rec = record("claude", channel_id, anchor);
        rec.tmux_session_name = tmux.to_string();

        let root_path = root.path().to_path_buf();
        let provider_for_task = provider.clone();
        let mut revived = state.clone();
        let revival = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            revived.updated_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            write_inflight_fixture(&root_path, &provider_for_task, &revived);
        });
        // The skip warning names the channel's open Legacy body send and the stage it reached.
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::tui_o::cutover;
        let _candidates = cutover::test_override::force_candidates(&[(channel_id, ClaudeTui)]);
        let open = cutover::o_owns_tui_output_for_channel_reserving(channel_id, Some(ClaudeTui));
        let open = open
            .unwrap()
            .send
            .expect("Legacy sends on a pending channel");
        let log = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log.reopen().unwrap());
        let tracing = tracing::subscriber::set_default(subscriber.finish());

        assert!(
            !demote_stale_foreign_inflight_if_current(&shared, &rec).await,
            "same identity with refreshed updated_at is revival evidence, not death evidence"
        );
        drop(tracing);
        let warned = std::fs::read_to_string(log.path()).unwrap();
        let skip = warned
            .lines()
            .find(|line| line.contains("(#4030)"))
            .expect(&warned);
        // The tracing formatter escapes backslashes in string fields.
        let (_, report) = skip.split_once("legacy_sends=\"").expect(skip);
        assert!(
            report.contains("finished=0 oldest_open=seq=1,origin="),
            "{skip}"
        );
        cutover::test_override::assert_first_open_send(
            &report.replace("\\\\", "\\"),
            std::path::Path::new(file!()),
            "before_send",
        );
        drop(open);
        revival.await.expect("revival task");
        let current = super::super::inflight::load_inflight_state(&provider, channel_id)
            .expect("revived inflight must remain");
        assert_eq!(current.user_msg_id, stale_msg);
        assert!(
            current.save_generation > state.save_generation,
            "same-second revival must be observed via save_generation"
        );
        assert!(
            !token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
            "revived same-identity turn must not be canceled"
        );
    });
}

#[test]
fn stale_foreign_demote_racing_fresh_claim_does_not_clear_fresh_row() {
    let _guard = worker_test_lock();
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::TempDir::new().expect("runtime root");
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    current_thread_rt().block_on(async {
        let shared = super::super::make_shared_data_for_tests();
        let provider = crate::services::provider::ProviderKind::Claude;
        let channel_id = 4_030_111;
        let channel = poise::serenity_prelude::ChannelId::new(channel_id);
        let tmux = "tmux-4030-race";
        let stale_output = root.path().join("stale.jsonl");
        let fresh_output = root.path().join("fresh.jsonl");
        std::fs::write(&stale_output, "stale captured").expect("write stale output");
        std::fs::write(&fresh_output, "fresh captured").expect("write fresh output");
        let stale_state =
            stale_foreign_state(provider.clone(), channel_id, 4_030_211, tmux, &stale_output);

        let fresh_msg = 4_030_212;
        let fresh_token = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            super::super::mailbox_try_start_turn(
                &shared,
                channel,
                fresh_token.clone(),
                poise::serenity_prelude::UserId::new(1),
                poise::serenity_prelude::MessageId::new(fresh_msg),
            )
            .await
        );
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let fresh_state =
            stale_foreign_state(provider.clone(), channel_id, fresh_msg, tmux, &fresh_output);
        write_inflight_fixture(root.path(), &provider, &fresh_state);

        let stale_probe =
            crate::services::discord::destructive_cancel_gate::DestructiveCancelProbeSnapshot::from_state(
                &shared,
                &stale_state,
                Some(4_030_211),
                channel,
            );
        assert!(
            !submit_stale_foreign_inflight_cancel(&shared, &provider, channel, &stale_probe, ForeignRecoverySource::PendingStart).await.cleared,
            "identity mismatch is a no-op; the fresh turn must remain live"
        );
        let current = super::super::inflight::load_inflight_state(&provider, channel_id)
            .expect("fresh inflight must remain");
        assert_eq!(current.user_msg_id, fresh_msg);
        assert!(
            !fresh_token
                .cancelled
                .load(std::sync::atomic::Ordering::Relaxed),
            "identity-guarded finalizer cancel must not release a fresh claim's token"
        );
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    });
}

/// P2-2 (a): backstop expires while a FOREIGN prior inflight stays live
/// across the WHOLE escalation budget. The worker must NEVER claim (no
/// overwrite) and, after the budget, ABORT safely WITHOUT resubmitting —
/// proven by the claim closure never running.
// Sync test + explicit block_on: the std-mutex test-env guards live only in
// this sync scope and never span an await, so no await_holding_lock allow is
// needed (#3034 ratchet stays frozen at its baseline).
#[test]
fn backstop_foreign_inflight_live_aborts_without_claim() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    reset_present_for_tests();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("test runtime");
    rt.block_on(async {
        let shared = super::super::make_shared_data_for_tests();

        // A foreign prior inflight is live FOREVER (never drains, never ours).
        // Every poll observes its identity — the worker must thread the
        // LAST-VIEW identity into the abort cleanup (codex r2).
        let view: ViewFn = Box::new(move |_shared, _record| {
            Box::pin(async move {
                Some(PriorTurnObservation {
                    view: PriorTurnView {
                        inflight_present: true,
                        inflight_is_own_anchor: false,
                        mailbox_blocking_turn_present: true,
                        mailbox_turn_is_own_anchor: false,
                        runtime_binding_present: true,
                    },
                    foreign_inflight_identity: Some((777, "2026-06-10 12:00:00".to_string())),
                })
            })
        });

        let claim_calls = Arc::new(AtomicU32::new(0));
        let claim_calls_for_fn = claim_calls.clone();
        let claim: ClaimFn = Box::new(move |_shared, _record| {
            let calls = claim_calls_for_fn.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                true
            })
        });

        let rec = record("claude", 10, 100);
        persist(&rec).unwrap();
        assert!(pending_synthetic_start_present("claude", 10));

        let (abort_cleanup, abort_cleanup_calls, abort_cleanup_identity) =
            recording_abort_cleanup();
        let handle = tokio::spawn(run_worker(
            shared.clone(),
            rec,
            view,
            claim,
            abort_cleanup,
            never_reclaim_orphan(),
        ));

        // Advance through the full escalation budget of backstop windows.
        for _ in 0..(PENDING_START_MAX_BACKSTOP_CYCLES + 1) {
            tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
            tokio::task::yield_now().await;
        }
        handle.await.unwrap();

        assert_eq!(
            claim_calls.load(Ordering::SeqCst),
            0,
            "the claim must NEVER run while a foreign inflight is live — claiming \
         would overwrite the live prior turn (the #3154 regression). RED if the \
         backstop reverts to 'claim anyway' on expiry."
        );
        assert!(
            !pending_synthetic_start_present("claude", 10),
            "after the escalation budget the worker ABORTS and drops only the \
         ownership record (no prompt resubmit). RED if abort leaks the record \
         or never fires."
        );
        assert_eq!(
            abort_cleanup_calls.load(Ordering::SeqCst),
            1,
            "#3282/#3296: the terminal backstop ABORT must run the abort \
         reconcile hook EXACTLY ONCE (records the aborted-anchor marker — \
         no claim will ever drive the normal ⏳ → ✅ completion for this \
         anchor). RED if the ABORT branch skips abort_cleanup_fn (the \
         hourglass would linger with no reconcile owner)."
        );
        assert_eq!(
            abort_cleanup_identity
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone(),
            Some(Some((777, "2026-06-10 12:00:00".to_string()))),
            "codex r2: the worker must thread the LAST-VIEW foreign inflight \
         identity into the cleanup, so a row that vanishes before the \
         cleanup's own read still yields an identity-pinned marker — RED \
         if the hook receives None (the marker would be sweep-only and \
         tombstone 대조 could never ✅ it)"
        );
        reset_present_for_tests();
    });
}

/// #3982: the orphan-at-birth reclaim trigger on the synthetic-start backstop
/// path. A producer-dead `SessionBoundRelay` orphan (born with a stale
/// `get_producer` `Some`, never commits) is perpetually misread as a live
/// FOREIGN inflight, so pre-#3982 EVERY later TUI-direct turn escalated to the
/// terminal abort and never relayed. The worker must, on the backstop, attempt
/// the orphan downgrade; once it reclaims (owner → `None`), the next view drops
/// the now-ownerless row and the deferred claim PROCEEDS. Proven by: the
/// reclaim runs, the claim runs exactly once, and the abort cleanup NEVER runs.
// SAFETY (await_holding_lock): `worker_test_lock()` serializes tests that
// mutate the process-wide PRESENT index / durable store root; the guard is
// held across `tokio::time::advance` awaits that drive `run_worker`.
// Releasing before the awaits would let concurrent tests stomp the statics.
// Test-only.
#[allow(clippy::await_holding_lock)]
#[tokio::test(start_paused = true)]
async fn backstop_orphan_reclaim_downgrades_then_claims() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    reset_present_for_tests();
    let shared = super::super::make_shared_data_for_tests();

    // The orphan blocks (a live FOREIGN inflight, never own-anchor) until the
    // reclaim downgrades it; the reclaim then flips `reclaimed` so the next
    // view reports the row gone — exactly what the production view builder's
    // ownerless-stale filter does once the owner is `None`.
    let reclaimed = Arc::new(AtomicBool::new(false));
    let reclaimed_for_view = reclaimed.clone();
    let view: ViewFn = Box::new(move |_shared, _record| {
        let reclaimed = reclaimed_for_view.clone();
        Box::pin(async move {
            if reclaimed.load(Ordering::SeqCst) {
                // Post-downgrade the row is owner=None but KEEPS its old,
                // already-stale `updated_at` (#3982 preserves it rather than
                // bumping), so the real view builder's
                // `ownerless_external_input_inflight_is_stale` filter drops it
                // on the very next fresh read → no prior inflight → finalized.
                // This mock models that IMMEDIATE, preserved-`updated_at`-driven
                // drop (it is immediate BECAUSE the timestamp was not reset; a
                // bumped `updated_at` would keep the row ~0 s "fresh" → not
                // stale → kept → the turn would abort again).
                Some(obs(base_view()))
            } else {
                Some(PriorTurnObservation {
                    view: PriorTurnView {
                        inflight_present: true,
                        inflight_is_own_anchor: false,
                        mailbox_blocking_turn_present: true,
                        mailbox_turn_is_own_anchor: false,
                        runtime_binding_present: true,
                    },
                    foreign_inflight_identity: Some((777, "2026-06-10 12:00:00".to_string())),
                })
            }
        })
    });

    let claim_calls = Arc::new(AtomicU32::new(0));
    let claim_calls_for_fn = claim_calls.clone();
    let claim: ClaimFn = Box::new(move |_shared, _record| {
        let calls = claim_calls_for_fn.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            true
        })
    });

    // The reclaim downgrades the orphan on the first backstop attempt.
    let reclaim_calls = Arc::new(AtomicU32::new(0));
    let reclaim_calls_for_fn = reclaim_calls.clone();
    let reclaimed_for_fn = reclaimed.clone();
    let reclaim_orphan: ReclaimOrphanFn = Box::new(move |_shared, _record| {
        let calls = reclaim_calls_for_fn.clone();
        let reclaimed = reclaimed_for_fn.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            reclaimed.store(true, Ordering::SeqCst);
            ReclaimStaleForeignOutcome::SessionBoundOrphanReclaimed // downgraded
        })
    });

    let rec = record("claude", 15, 150);
    persist(&rec).unwrap();
    assert!(pending_synthetic_start_present("claude", 15));

    let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
    let handle = tokio::spawn(run_worker(
        shared.clone(),
        rec,
        view,
        claim,
        abort_cleanup,
        reclaim_orphan,
    ));

    // One backstop window to hit `BackstopForeignInflightLive` + reclaim, then
    // a poll for the re-evaluated (now-finalized) view to claim. Advancing a
    // few windows is harmless once the worker has claimed and returned.
    for _ in 0..3 {
        tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
        tokio::task::yield_now().await;
    }
    handle.await.unwrap();

    assert!(
        reclaim_calls.load(Ordering::SeqCst) >= 1,
        "the worker MUST attempt the orphan reclaim on the backstop before \
         aborting — RED if the BackstopForeignInflightLive branch never calls \
         reclaim_orphan_fn (#3982)"
    );
    assert_eq!(
        claim_calls.load(Ordering::SeqCst),
        1,
        "after the orphan is downgraded the deferred claim PROCEEDS (the row is \
         no longer a live foreign inflight) — RED if the worker aborts instead \
         of re-evaluating + claiming (#3982)"
    );
    assert_eq!(
        abort_cleanup_calls.load(Ordering::SeqCst),
        0,
        "#3982: a reclaimed orphan must NEVER reach the terminal backstop abort \
         — the successful claim owns the ⏳ → ✅ completion. RED if the worker \
         escalates to the abort despite a successful downgrade."
    );
    assert!(
        !pending_synthetic_start_present("claude", 15),
        "the successful claim deletes the durable record (gate releases)"
    );
    reset_present_for_tests();
}

/// #3982 — a FAILED downgrade (the reclaim returns `false`: not orphan-shaped,
/// identity mismatch, or I/O) must fall back to the EXISTING bounded escalation
/// + terminal abort, exactly as pre-#3982. Proven by: the reclaim is attempted
/// every cycle, the claim NEVER runs (no overwrite of the live foreign turn),
/// and the abort cleanup runs exactly once. Guards the "no new infinite spin"
/// invariant — a reclaim that never succeeds cannot dodge the escalation cap.
// SAFETY (await_holding_lock): see `backstop_orphan_reclaim_downgrades_then_claims`.
#[allow(clippy::await_holding_lock)]
#[tokio::test(start_paused = true)]
async fn backstop_failed_reclaim_falls_back_to_bounded_abort() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    reset_present_for_tests();
    let shared = super::super::make_shared_data_for_tests();

    // A genuinely live foreign inflight forever (never orphan-shaped).
    let view: ViewFn = Box::new(move |_shared, _record| {
        Box::pin(async move {
            Some(PriorTurnObservation {
                view: PriorTurnView {
                    inflight_present: true,
                    inflight_is_own_anchor: false,
                    mailbox_blocking_turn_present: true,
                    mailbox_turn_is_own_anchor: false,
                    runtime_binding_present: true,
                },
                foreign_inflight_identity: Some((888, "2026-06-10 12:00:00".to_string())),
            })
        })
    });

    let claim_calls = Arc::new(AtomicU32::new(0));
    let claim_calls_for_fn = claim_calls.clone();
    let claim: ClaimFn = Box::new(move |_shared, _record| {
        let calls = claim_calls_for_fn.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            true
        })
    });

    // The reclaim is always attempted but never succeeds (live turn).
    let reclaim_calls = Arc::new(AtomicU32::new(0));
    let reclaim_calls_for_fn = reclaim_calls.clone();
    let reclaim_orphan: ReclaimOrphanFn = Box::new(move |_shared, _record| {
        let calls = reclaim_calls_for_fn.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            ReclaimStaleForeignOutcome::None // never orphan-shaped → no downgrade
        })
    });

    let rec = record("claude", 16, 160);
    persist(&rec).unwrap();
    assert!(pending_synthetic_start_present("claude", 16));

    let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
    let handle = tokio::spawn(run_worker(
        shared.clone(),
        rec,
        view,
        claim,
        abort_cleanup,
        reclaim_orphan,
    ));

    for _ in 0..(PENDING_START_MAX_BACKSTOP_CYCLES + 1) {
        tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
        tokio::task::yield_now().await;
    }
    handle.await.unwrap();

    assert!(
        reclaim_calls.load(Ordering::SeqCst) >= 1,
        "the reclaim is attempted on the backstop before escalating (#3982)"
    );
    assert_eq!(
        claim_calls.load(Ordering::SeqCst),
        0,
        "a failed reclaim must NOT claim over a genuinely live foreign inflight \
         (the #3154 overwrite regression) — RED if a false reclaim still claims"
    );
    assert_eq!(
        abort_cleanup_calls.load(Ordering::SeqCst),
        1,
        "a reclaim that never succeeds falls back to the bounded terminal abort \
         exactly once (#3982 — no new infinite spin)"
    );
    assert!(
        !pending_synthetic_start_present("claude", 16),
        "the terminal abort still drops the ownership record (gate releases)"
    );
    reset_present_for_tests();
}

/// #3540 (B′ — NO-EVICT queue promote): after the terminal backstop ABORT
/// the worker must kick the EXISTING mailbox dispatch ONCE so a follow-up
/// parked behind a QUEUE-ACK promotes promptly — WITHOUT touching any
/// inflight. Proven by: (1) the claim (the ONLY inflight-write seam in the
/// worker) NEVER runs, so no row is created/cleared/reset/deleted; (2) the
/// promote seam fires EXACTLY ONCE; (3) it fires AFTER abort_cleanup +
/// record-delete (the pending gate is released first). This is the
/// defense-in-depth that breaks the phantom-inflight → infinite QUEUE-ACK
/// stall while structurally guaranteeing zero live-turn loss (worst case in
/// production is a normal merge inside `mailbox_try_start_turn_kinded`).
// Sync test + explicit block_on: the std-mutex test-env guards live only in
// this sync scope and never span an await, so no await_holding_lock allow is
// needed (#3034 ratchet stays frozen at its baseline).
#[test]
fn backstop_abort_promotes_queued_follow_up_without_evicting_inflight() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let _guard = worker_test_lock();
    // Isolate the durable store root to a per-test temp dir (under the crate
    // env lock) so this test's persist/delete never races other tests'
    // store reads on the shared default root.
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    reset_present_for_tests();
    POST_ABORT_PROMOTE_CALLS.store(0, Ordering::SeqCst);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("test runtime");
    rt.block_on(async move {
        let shared = super::super::make_shared_data_for_tests();

        // FOREIGN prior inflight stays live across the WHOLE budget (the #3540
        // phantom: a watermark-reset re-claim whose commit never arrives — but
        // observationally indistinguishable from a slow live turn, so we must
        // NOT evict it).
        let view: ViewFn = Box::new(move |_shared, _record| {
            Box::pin(async move {
                Some(PriorTurnObservation {
                    view: PriorTurnView {
                        inflight_present: true,
                        inflight_is_own_anchor: false,
                        mailbox_blocking_turn_present: true,
                        mailbox_turn_is_own_anchor: false,
                        runtime_binding_present: true,
                    },
                    foreign_inflight_identity: Some((
                        1516634295270117460,
                        "2026-06-17 11:43:13".to_string(),
                    )),
                })
            })
        });

        // The claim is the ONLY inflight-write seam in the worker; if the B′
        // promote ever reached for an evict/clear it would have to go through a
        // claim-like write. We assert it stays at zero — structural no-evict.
        let claim_calls = Arc::new(AtomicU32::new(0));
        let claim_calls_for_fn = claim_calls.clone();
        let claim: ClaimFn = Box::new(move |_shared, _record| {
            let calls = claim_calls_for_fn.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                true
            })
        });

        let rec = record("claude", 14, 140);
        persist(&rec).unwrap();
        assert!(pending_synthetic_start_present("claude", 14));

        let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
        let handle = tokio::spawn(run_worker(
            shared.clone(),
            rec,
            view,
            claim,
            abort_cleanup,
            never_reclaim_orphan(),
        ));

        for _ in 0..(PENDING_START_MAX_BACKSTOP_CYCLES + 1) {
            tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
            tokio::task::yield_now().await;
        }
        handle.await.unwrap();

        assert_eq!(
            claim_calls.load(Ordering::SeqCst),
            0,
            "#3540 B′: the claim (the worker's only inflight-write seam) must \
         NEVER run on the ABORT path — the foreign/phantom row is left \
         untouched (NO evict). RED if the promote path tries to overwrite/clear \
         an inflight to make room for the follow-up."
        );
        assert_eq!(
            abort_cleanup_calls.load(Ordering::SeqCst),
            1,
            "#3540 B′: the abort reconcile hook still runs exactly once (the \
         #3282/#3296 marker), preserving the existing ⏳ reconcile path."
        );
        assert!(
            !pending_synthetic_start_present("claude", 14),
            "#3540 B′: the pending gate is released (record deleted) so the \
         follow-up is no longer blocked by intake_gate."
        );
        assert_eq!(
            POST_ABORT_PROMOTE_CALLS.load(Ordering::SeqCst),
            1,
            "#3540 B′: the post-abort queue promote must fire EXACTLY ONCE after \
         the record is deleted, so a follow-up parked behind a QUEUE-ACK is \
         dispatched promptly instead of waiting out the bounded ⏳ sweep. RED \
         if the ABORT branch returns without kicking the mailbox dispatch."
        );
    });

    POST_ABORT_PROMOTE_CALLS.store(0, Ordering::SeqCst);
    reset_present_for_tests();
}

/// P2-2 (b): the claim returns `false` (transient — another turn briefly
/// owns the mailbox). The worker MUST retain the durable record (never lose a
/// Discord-submitted prompt) and retry; once the claim later succeeds it
/// deletes. Proves the record is RETAINED across the false returns.
// SAFETY (await_holding_lock): `worker_test_lock()` serializes tests that
// mutate the process-wide PRESENT index / durable store root; the guard is
// held across `tokio::time::advance` awaits that drive `run_worker`.
// Releasing before the awaits would let concurrent tests stomp the statics.
// Test-only.
#[allow(clippy::await_holding_lock)]
#[tokio::test(start_paused = true)]
async fn claim_false_retains_record_and_retries() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let _guard = worker_test_lock();
    // Isolate the durable store root to a per-test temp dir under the crate
    // env lock — mirrors the sibling `claim_false_exhausted_still_retains_record`.
    // Without it this test reads the ambient `AGENTDESK_ROOT_DIR`, so a
    // concurrent env-mutating test in ANOTHER module under the combined CI
    // filter (e.g. `tui_prompt_relay::tests`'s `EnvRootGuard`) racing
    // `set_var`/`var_os` — which is not thread-safe — tears the path and this
    // test's `persist` fails (a pre-existing isolation gap).
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    reset_present_for_tests();
    let shared = super::super::make_shared_data_for_tests();

    // Prior turn is finalized immediately — the wait window is not the point.
    let view: ViewFn =
        Box::new(move |_shared, _record| Box::pin(async move { Some(obs(base_view())) }));

    // First two claims fail (transient), the third succeeds.
    let attempts = Arc::new(AtomicU32::new(0));
    let attempts_for_fn = attempts.clone();
    let claim: ClaimFn = Box::new(move |_shared, _record| {
        let attempts = attempts_for_fn.clone();
        Box::pin(async move {
            let n = attempts.fetch_add(1, Ordering::SeqCst);
            n >= 2
        })
    });

    let rec = record("claude", 11, 111);
    persist(&rec).unwrap();
    let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
    let handle = tokio::spawn(run_worker(
        shared.clone(),
        rec,
        view,
        claim,
        abort_cleanup,
        never_reclaim_orphan(),
    ));

    // Drive the retry backoffs. After the first false, assert the record is
    // STILL present (RETAINED) before the eventual success deletes it.
    tokio::task::yield_now().await;
    tokio::time::advance(PENDING_START_CLAIM_RETRY_BACKOFF + PENDING_START_POLL).await;
    tokio::task::yield_now().await;
    assert!(
        pending_synthetic_start_present("claude", 11),
        "a transient claim==false MUST NOT delete the durable record (the \
         turn-loss bug). RED if the worker deletes on claim==false."
    );

    // Let the remaining retries elapse and the third claim succeed.
    for _ in 0..PENDING_START_MAX_CLAIM_ATTEMPTS {
        tokio::time::advance(PENDING_START_CLAIM_RETRY_BACKOFF + PENDING_START_POLL).await;
        tokio::task::yield_now().await;
    }
    handle.await.unwrap();

    assert!(
        attempts.load(Ordering::SeqCst) >= 3,
        "the worker retried the claim after the false returns (did not bail)"
    );
    assert!(
        !pending_synthetic_start_present("claude", 11),
        "after the claim finally succeeded the record is deleted (gate releases)"
    );
    assert_eq!(
        abort_cleanup_calls.load(Ordering::SeqCst),
        0,
        "#3282: transient claim retries that eventually SUCCEED must not run \
         the abort reaction cleanup — the anchor's ⏳ → ✅ completes normally"
    );
    reset_present_for_tests();
}

/// P2-2 (b'): the claim returns `false` ACROSS THE WHOLE retry budget. The
/// worker exhausts attempts but STILL must NOT delete the record (it is left
/// for a restart re-attempt — never silently lose the prompt).
// SAFETY (await_holding_lock): `worker_test_lock()` serializes tests that
// mutate the process-wide PRESENT index / durable store root; the guard is
// held across `tokio::time::advance` awaits that drive `run_worker`.
// Releasing before the awaits would let concurrent tests stomp the statics.
// Test-only.
#[allow(clippy::await_holding_lock)]
#[tokio::test(start_paused = true)]
async fn claim_false_exhausted_still_retains_record() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };

    reset_present_for_tests();
    let shared = super::super::make_shared_data_for_tests();
    let view: ViewFn =
        Box::new(move |_shared, _record| Box::pin(async move { Some(obs(base_view())) }));

    let attempts = Arc::new(AtomicU32::new(0));
    let attempts_for_fn = attempts.clone();
    let claim: ClaimFn = Box::new(move |_shared, _record| {
        let attempts = attempts_for_fn.clone();
        Box::pin(async move {
            attempts.fetch_add(1, Ordering::SeqCst);
            false // never succeeds
        })
    });

    let rec = record("claude", 12, 122);
    persist(&rec).unwrap();
    let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
    let handle = tokio::spawn(run_worker(
        shared.clone(),
        rec,
        view,
        claim,
        abort_cleanup,
        never_reclaim_orphan(),
    ));

    for _ in 0..(PENDING_START_MAX_CLAIM_ATTEMPTS + 2) {
        tokio::time::advance(PENDING_START_CLAIM_RETRY_BACKOFF + PENDING_START_POLL).await;
        tokio::task::yield_now().await;
    }
    handle.await.unwrap();

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        PENDING_START_MAX_CLAIM_ATTEMPTS,
        "the worker bounds the retries at PENDING_START_MAX_CLAIM_ATTEMPTS (no spin)"
    );
    assert!(
        pending_synthetic_start_present("claude", 12),
        "on retry exhaustion the record is RETAINED for restart re-attempt — \
         RED if the worker deletes after exhausting claims (turn-loss)."
    );
    assert!(
        pending_synthetic_start_abandoned("claude", 12),
        "after the worker exits with retry exhaustion, the durable capped \
         attempt_count plus no active worker identifies the record as abandoned"
    );
    let retained = records_for_channel("claude", 12);
    assert_eq!(retained.len(), 1);
    assert_eq!(
        retained[0].attempt_count, PENDING_START_MAX_CLAIM_ATTEMPTS,
        "retry exhaustion must be persisted so queue_io can distinguish \
         abandoned claims from live workers"
    );
    assert_eq!(
        abort_cleanup_calls.load(Ordering::SeqCst),
        0,
        "#3282: claim-retry exhaustion RETAINS the record for a restart \
         re-attempt — the anchor's ⏳ must stay (the restored worker may still \
         claim and complete it normally), so the abort cleanup must NOT fire"
    );
    reset_present_for_tests();
}

// ---------------------------------------------------------------------------
// #5833 S6 — the shared prompt-anchor slot must be released when a deferred
// synthetic start is ABANDONED.
//
// `record_prompt_anchor` stamps ONE slot per `(provider, tmux)` for both the
// inline and the deferred submit paths, but only a COMPLETED lifecycle clears
// it. E11: a deferred start that exhausted its claim retry budget left its
// anchor id parked there, and 93s later another turn's adapter inherited that
// stale placeholder id and edited the wrong message. The four tests below pin
// the release, its identity guard, and the paths that must NOT release.
// ---------------------------------------------------------------------------

/// Shared rig for the anchor-slot tests: isolates the durable store root AND
/// the process-global dedupe state. Lock order is env -> dedupe (the order
/// `tui_prompt_dedupe::TEST_LOCK`'s doc pins globally).
struct AnchorSlotRig {
    _dedupe_lock: std::sync::MutexGuard<'static, ()>,
    _root: crate::config::TestRuntimeRootGuard,
}

impl AnchorSlotRig {
    fn new() -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let dedupe_lock = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
        reset_present_for_tests();
        Self {
            _dedupe_lock: dedupe_lock,
            _root: root,
        }
    }
}

impl Drop for AnchorSlotRig {
    fn drop(&mut self) {
        reset_present_for_tests();
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
    }
}

fn anchor_slot(record: &TuiDirectPendingStart) -> Option<TuiPromptAnchor> {
    crate::services::tui_prompt_dedupe::prompt_anchor_for_response(
        &record.provider,
        &record.tmux_session_name,
        record.channel_id,
    )
}

fn paused_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("test runtime")
}

fn claim_always_false() -> ClaimFn {
    Box::new(|_shared, _record| Box::pin(async move { false }))
}

/// Drive the whole bounded claim-retry budget to exhaustion.
async fn drive_claim_retries_to_exhaustion() {
    for _ in 0..(PENDING_START_MAX_CLAIM_ATTEMPTS + 2) {
        tokio::time::advance(PENDING_START_CLAIM_RETRY_BACKOFF + PENDING_START_POLL).await;
        tokio::task::yield_now().await;
    }
}

/// S6T1 (#5833 E11): after the claim retry budget is exhausted the worker
/// abandons the synthetic ownership claim, so the `(provider, tmux)` prompt
/// anchor slot must no longer hold the abandoned record's `anchor_message_id`
/// — `prompt_anchor_for_response` resolves `None`. RED pre-#5833: the slot kept
/// the abandoned anchor forever (only a COMPLETED lifecycle ever cleared it) and
/// a later turn's adapter inherited the stale placeholder id.
/// Also pins mutant 3: the durable record is STILL retained for restart retry.
// Sync test + explicit block_on: the std-mutex test-env guards live only in
// this sync scope and never span an await, so no await_holding_lock allow is
// needed (#3034 ratchet stays frozen at its baseline).
#[test]
fn claim_retry_exhaustion_releases_the_abandoned_prompt_anchor_slot() {
    let _guard = worker_test_lock();
    let _rig = AnchorSlotRig::new();

    let rec = record("claude", 31, 310);
    crate::services::tui_prompt_dedupe::record_prompt_anchor(
        &rec.provider,
        &rec.tmux_session_name,
        rec.channel_id,
        rec.anchor_message_id,
    );
    assert_eq!(
        anchor_slot(&rec),
        Some(TuiPromptAnchor {
            channel_id: 31,
            message_id: 310,
        }),
        "precondition: the deferred submit stamped the shared slot"
    );
    persist(&rec).unwrap();

    let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
    let for_worker = rec.clone();
    paused_rt().block_on(async move {
        let shared = super::super::make_shared_data_for_tests();
        let handle = tokio::spawn(run_worker(
            shared,
            for_worker,
            finalized_view(),
            claim_always_false(),
            abort_cleanup,
            never_reclaim_orphan(),
        ));
        drive_claim_retries_to_exhaustion().await;
        handle.await.unwrap();
    });

    assert_eq!(
        anchor_slot(&rec),
        None,
        "RED pre-#5833 (E11): the abandoned deferred start left its anchor id \
         parked in the shared per-pane slot, so the NEXT response without a \
         pinned anchor of its own inherited that stale placeholder"
    );
    assert!(
        pending_synthetic_start_present("claude", 31),
        "the release is PROCESS-LOCAL only — the durable record must still be \
         retained for the restart re-attempt (RED if the abandon also deletes it)"
    );
    assert_eq!(records_for_channel("claude", 31).len(), 1);
    assert_eq!(
        abort_cleanup_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "#3282: retry exhaustion still must not run the abort reaction cleanup"
    );
}

/// S6T2 (identity guard): if a NEWER turn already overwrote the shared slot
/// before this deferred start is abandoned, the abandon must LEAVE the newer
/// anchor in place — `clear_prompt_anchor_for_response` only removes the slot
/// while it still equals the anchor handed to it. RED if the abandon clears the
/// slot unconditionally by `(provider, tmux)` key: that would strand the newer
/// live turn's `⏳` exactly the way E11 stranded the older one.
// Sync test + explicit block_on: see the note on the sibling test above.
#[test]
fn claim_retry_exhaustion_leaves_a_newer_turns_prompt_anchor_in_place() {
    let _guard = worker_test_lock();
    let _rig = AnchorSlotRig::new();

    let rec = record("claude", 32, 320);
    let newer = TuiPromptAnchor {
        channel_id: rec.channel_id,
        message_id: 3299,
    };
    crate::services::tui_prompt_dedupe::record_prompt_anchor(
        &rec.provider,
        &rec.tmux_session_name,
        rec.channel_id,
        rec.anchor_message_id,
    );
    // A NEWER turn on the same pane overwrites the single shared slot.
    crate::services::tui_prompt_dedupe::record_prompt_anchor(
        &rec.provider,
        &rec.tmux_session_name,
        newer.channel_id,
        newer.message_id,
    );
    persist(&rec).unwrap();

    let (abort_cleanup, _, _) = recording_abort_cleanup();
    let for_worker = rec.clone();
    paused_rt().block_on(async move {
        let shared = super::super::make_shared_data_for_tests();
        let handle = tokio::spawn(run_worker(
            shared,
            for_worker,
            finalized_view(),
            claim_always_false(),
            abort_cleanup,
            never_reclaim_orphan(),
        ));
        drive_claim_retries_to_exhaustion().await;
        handle.await.unwrap();
    });

    assert_eq!(
        anchor_slot(&rec),
        Some(newer),
        "the abandon must clear ONLY its own anchor. RED if it clears the slot \
         unconditionally by key — the newer live turn would lose its ⏳ owner"
    );
}

/// S6T4 (design-review P2-G): the terminal backstop ABORT — a FOREIGN prior
/// inflight stayed live across the whole escalation budget — is the OTHER
/// abandon. No claim ever runs for this anchor, and the prior owner's own
/// identity-guarded completion can never clear OUR anchor out of the shared
/// slot, so it leaks exactly like the exhaustion branch. The abort must release
/// it while leaving the #3296 marker/reconcile contract untouched.
// Sync test + explicit block_on: see the note on the sibling tests above.
#[test]
fn backstop_abort_releases_the_abandoned_prompt_anchor_slot() {
    use std::sync::atomic::Ordering;

    let _guard = worker_test_lock();
    let _rig = AnchorSlotRig::new();

    let rec = record("claude", 34, 340);
    crate::services::tui_prompt_dedupe::record_prompt_anchor(
        &rec.provider,
        &rec.tmux_session_name,
        rec.channel_id,
        rec.anchor_message_id,
    );
    persist(&rec).unwrap();

    // A genuinely live FOREIGN prior inflight, forever.
    let view: ViewFn = Box::new(move |_shared, _record| {
        Box::pin(async move {
            Some(PriorTurnObservation {
                view: PriorTurnView {
                    inflight_present: true,
                    inflight_is_own_anchor: false,
                    mailbox_blocking_turn_present: true,
                    mailbox_turn_is_own_anchor: false,
                    runtime_binding_present: true,
                },
                foreign_inflight_identity: Some((888, "2026-06-10 12:00:00".to_string())),
            })
        })
    });

    let (abort_cleanup, abort_cleanup_calls, _) = recording_abort_cleanup();
    let for_worker = rec.clone();
    paused_rt().block_on(async move {
        let shared = super::super::make_shared_data_for_tests();
        let handle = tokio::spawn(run_worker(
            shared,
            for_worker,
            view,
            claim_succeeds(),
            abort_cleanup,
            never_reclaim_orphan(),
        ));
        for _ in 0..(PENDING_START_MAX_BACKSTOP_CYCLES + 1) {
            tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
            tokio::task::yield_now().await;
        }
        handle.await.unwrap();
    });

    assert_eq!(
        anchor_slot(&rec),
        None,
        "P2-G: the terminal backstop ABORT leaked the shared slot the same way \
         the retry-exhaustion abandon did — RED if the clear is missing here"
    );
    assert_eq!(
        abort_cleanup_calls.load(Ordering::SeqCst),
        1,
        "#3296: the durable aborted-anchor marker hook still runs exactly once \
         (the anchor keeps its ⏳; the watcher drain / TTL sweep reconcile it)"
    );
    assert!(
        !pending_synthetic_start_present("claude", 34),
        "#3282: the terminal abort still drops the ownership record"
    );
}

/// P2-2 (d): durable restore roundtrip. Several same-channel records are
/// persisted out of order on disk; `load_all` must return them in FIFO order
/// (observed_at, created_at, anchor tiebreak) so the respawned workers drain
/// in submission order. Drives the REAL durable store under a temp root.
#[test]
fn durable_restore_roundtrip_loads_fifo_order() {
    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    struct EnvReset(Option<std::ffi::OsString>);
    impl Drop for EnvReset {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
            }
        }
    }
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    std::fs::create_dir_all(root().expect("durable root configured under temp")).unwrap();

    reset_present_for_tests();

    // Persist three same-channel records whose observed_at order is the
    // REVERSE of their filesystem-key order, so an unsorted read_dir would
    // not yield FIFO by accident.
    let mut first = record("claude", 50, 9003);
    first.observed_at_ms = 100;
    first.created_at_ms = 100;
    let mut second = record("claude", 50, 9002);
    second.observed_at_ms = 200;
    second.created_at_ms = 200;
    let mut third = record("claude", 50, 9001);
    third.observed_at_ms = 300;
    third.created_at_ms = 300;
    // Persist in a scrambled order.
    persist(&second).unwrap();
    persist(&third).unwrap();
    persist(&first).unwrap();

    let loaded = load_all();
    let same_channel: Vec<u64> = loaded
        .iter()
        .filter(|r| r.channel_id == 50)
        .map(|r| r.observed_at_ms)
        .collect();
    assert_eq!(
        same_channel,
        vec![100, 200, 300],
        "load_all must return same-channel records in FIFO (observed_at) order \
         so respawned workers drain in submission order — RED if the sort is \
         removed (filesystem order would scramble them)."
    );

    // The roundtrip preserves field fidelity (no resubmit-losing the prompt).
    let restored_first = loaded
        .iter()
        .find(|r| r.anchor_message_id == 9003)
        .expect("first record survives the durable roundtrip");
    assert_eq!(restored_first.prompt_text, first.prompt_text);
    assert_eq!(restored_first.channel_id, 50);

    reset_present_for_tests();
}

// ====================================================================
// #3303 — DeferredClaim marker hook on the SUCCESSFUL claim path.
// Each test drives the REAL `run_worker` on a current-thread runtime via
// `block_on` on THIS thread (so the marker store's thread-local test root
// resolves inside the worker, and no lock guard is held across an await
// point — the await_holding_lock ratchet stays frozen), against a REAL
// on-disk inflight row under a temp AGENTDESK_ROOT_DIR and a REAL
// in-memory relay lease.
// ====================================================================

/// RAII rig: AGENTDESK_ROOT_DIR → tempdir (real inflight store) + the
/// marker store's thread-local root override. Construct ONLY while
/// holding `worker_test_lock()` AND the crate env lock (in that order —
/// the `durable_restore_roundtrip_loads_fifo_order` convention).
struct DeferredClaimMarkerRig {
    _temp: tempfile::TempDir,
    prev_env: Option<std::ffi::OsString>,
}

impl DeferredClaimMarkerRig {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let prev_env = std::env::var_os("AGENTDESK_ROOT_DIR");
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
        super::super::tui_direct_abort_marker::set_test_root_override(Some(
            temp.path().to_path_buf(),
        ));
        Self {
            _temp: temp,
            prev_env,
        }
    }
}

impl Drop for DeferredClaimMarkerRig {
    fn drop(&mut self) {
        super::super::tui_direct_abort_marker::set_test_root_override(None);
        match self.prev_env.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn finalized_view() -> ViewFn {
    Box::new(|_shared, _record| Box::pin(async move { Some(obs(base_view())) }))
}

fn claim_succeeds() -> ClaimFn {
    Box::new(|_shared, _record| Box::pin(async move { true }))
}

fn record_lease(
    provider: &str,
    tmux: &str,
    channel_id: u64,
    owner: crate::services::tui_prompt_dedupe::ExternalInputRelayOwner,
) {
    let mut lease =
        crate::services::tui_prompt_dedupe::ExternalInputRelayLease::unassigned(Some(channel_id));
    lease.relay_owner = owner;
    let _ =
        crate::services::tui_prompt_dedupe::record_external_input_turn_lease(provider, tmux, lease);
}

/// Save the freshly-claimed OWN synthetic inflight row (the state the
/// claim leaves behind: `user_msg_id == anchor`). Returns its
/// `started_at` — the identity component the marker must pin.
fn save_own_inflight_row(channel_id: u64, anchor: u64, tmux: &str) -> String {
    let state = super::super::inflight::InflightTurnState::new(
        crate::services::provider::ProviderKind::Claude,
        channel_id,
        None,
        0,
        anchor,
        0,
        "/loop tick".to_string(),
        None,
        Some(tmux.to_string()),
        None,
        None,
        0,
    );
    super::super::inflight::save_inflight_state(&state).unwrap();
    state.started_at
}

fn current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// #3303 R1 (the bug): a SUCCESSFUL watcher-owned deferred claim must
/// record a `DeferredClaim` marker pinned to the OWN synthetic turn
/// identity (anchor id + the claimed row's `started_at`) before the
/// durable record is deleted. RED pre-#3303: the success path recorded
/// NOTHING — a claimed turn whose commit pass never ran (EOF-seeded
/// cursor after a prior drain consumed the bytes, or relay failure +
/// watchdog clear) kept its `⏳` forever with no reconcile owner. The
/// success path must STILL never run the abort cleanup (#3282 contract).
#[test]
fn successful_watcher_owned_claim_records_own_identity_marker() {
    use std::sync::atomic::Ordering;

    let _guard = worker_test_lock();
    // The watcher-owned marker decision reads the PROCESS-GLOBAL dedupe lease
    // (`record_lease` → `external_input_relay_lease`); hold `TEST_LOCK` so a
    // concurrent dedupe-state test cannot wipe the lease mid-claim and turn
    // the watcher-owned marker into a no-op (cross-lock race, #3540).
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _rig = DeferredClaimMarkerRig::new();
    reset_present_for_tests();
    let shared = super::super::make_shared_data_for_tests();

    let rec = record("claude", 21, 2100);
    record_lease(
        "claude",
        &rec.tmux_session_name,
        21,
        crate::services::tui_prompt_dedupe::ExternalInputRelayOwner::TmuxWatcher,
    );
    let own_started_at = save_own_inflight_row(21, 2100, &rec.tmux_session_name);
    persist(&rec).unwrap();

    let (cleanup, cleanup_calls, _) = recording_abort_cleanup();
    current_thread_rt().block_on(run_worker(
        shared,
        rec,
        finalized_view(),
        claim_succeeds(),
        cleanup,
        never_reclaim_orphan(),
    ));

    let markers = super::super::tui_direct_abort_marker::load_for_channel("claude", 21);
    assert_eq!(
        markers.len(),
        1,
        "RED pre-#3303: the success path recorded no marker — the anchor's \
         ⏳ had no reconcile owner when the commit pass never ran"
    );
    let marker = &markers[0];
    assert_eq!(
        marker.origin,
        super::super::tui_direct_abort_marker::MarkerOrigin::DeferredClaim
    );
    assert_eq!(marker.anchor_message_id, 2100);
    assert_eq!(
        marker.foreign_user_msg_id,
        Some(2100),
        "the pin is the OWN synthetic turn — never the foreign prior (SC1)"
    );
    assert_eq!(
        marker.foreign_started_at.as_deref(),
        Some(own_started_at.as_str()),
        "started_at must be re-read from the freshly-claimed row"
    );
    assert_eq!(marker.tmux_session_name, "tmux-21");
    assert_eq!(marker.covered_at_ms, None);
    assert_eq!(
        cleanup_calls.load(Ordering::SeqCst),
        0,
        "#3282: a successful claim must never run the abort cleanup"
    );
    assert!(
        !pending_synthetic_start_present("claude", 21),
        "the durable record is still deleted after the marker hook (fail-open ordering)"
    );
    reset_present_for_tests();
}

/// #3303 R8 (restart idempotence, SC2): an abnormal restart can leave a
/// stale ABORT marker on this anchor's stem; the successful re-claim must
/// OVERWRITE it with the refreshed own-identity DeferredClaim marker (the
/// turn is adopted and live — one stem can never hold two markers).
#[test]
fn reclaim_overwrites_stale_abort_marker_with_own_identity() {
    let _guard = worker_test_lock();
    // Holds the dedupe `TEST_LOCK` because this test seeds + reads the
    // process-global relay lease (#3540 cross-lock race guard).
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _rig = DeferredClaimMarkerRig::new();
    reset_present_for_tests();
    let shared = super::super::make_shared_data_for_tests();

    let rec = record("claude", 23, 2300);
    super::super::tui_direct_abort_marker::record_for_abort(
        "claude".into(),
        23,
        2300,
        rec.tmux_session_name.clone(),
        Some((999, "2026-06-10 12:00:00".into())),
    )
    .unwrap();
    record_lease(
        "claude",
        &rec.tmux_session_name,
        23,
        crate::services::tui_prompt_dedupe::ExternalInputRelayOwner::TmuxWatcher,
    );
    let own_started_at = save_own_inflight_row(23, 2300, &rec.tmux_session_name);
    persist(&rec).unwrap();

    let (cleanup, _calls, _) = recording_abort_cleanup();
    current_thread_rt().block_on(run_worker(
        shared,
        rec,
        finalized_view(),
        claim_succeeds(),
        cleanup,
        never_reclaim_orphan(),
    ));

    let markers = super::super::tui_direct_abort_marker::load_for_channel("claude", 23);
    assert_eq!(markers.len(), 1, "one stem, one marker (SC2)");
    assert_eq!(
        markers[0].origin,
        super::super::tui_direct_abort_marker::MarkerOrigin::DeferredClaim,
        "the re-claim must replace the stale abort marker"
    );
    assert_eq!(markers[0].foreign_user_msg_id, Some(2300));
    assert_eq!(
        markers[0].foreign_started_at.as_deref(),
        Some(own_started_at.as_str())
    );
    reset_present_for_tests();
}

/// #3350: the generalized helper with a watcher lease + matching own row
/// records the SAME own-identity DeferredClaim marker the deferred worker
/// records — the inline claim path inherits #3303's guards verbatim (the
/// existing worker tests stay green through the thin delegation wrapper).
#[test]
fn generalized_helper_records_marker_for_watcher_lease_and_own_row() {
    let _guard = worker_test_lock();
    // Holds the dedupe `TEST_LOCK` because this test seeds + reads the
    // process-global relay lease (#3540 cross-lock race guard).
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _rig = DeferredClaimMarkerRig::new();

    let tmux = "tmux-3350-25";
    record_lease(
        "claude",
        tmux,
        25,
        crate::services::tui_prompt_dedupe::ExternalInputRelayOwner::TmuxWatcher,
    );
    let own_started_at = save_own_inflight_row(25, 2500, tmux);

    record_claim_marker_if_watcher_owned("claude", 25, 2500, tmux);

    let markers = super::super::tui_direct_abort_marker::load_for_channel("claude", 25);
    assert_eq!(
        markers.len(),
        1,
        "RED pre-#3350: the inline claim recorded nothing — a turn whose \
         output never commits kept an eternal anchor ⏳"
    );
    assert_eq!(
        markers[0].origin,
        super::super::tui_direct_abort_marker::MarkerOrigin::DeferredClaim
    );
    assert_eq!(markers[0].anchor_message_id, 2500);
    assert_eq!(markers[0].foreign_user_msg_id, Some(2500));
    assert_eq!(
        markers[0].foreign_started_at.as_deref(),
        Some(own_started_at.as_str()),
        "the pin is the freshly-claimed row's identity (SC1)"
    );
    assert_eq!(markers[0].covered_at_ms, None);
}

#[test]
fn anchor_slot_rig_teardown_preserves_present_root() {
    let _worker = worker_test_lock();
    crate::config::test_env::teardown_probe::assert_isolated(
        concat!(
            module_path!(),
            "::anchor_slot_rig_teardown_preserves_present_root"
        ),
        AnchorSlotRig::new,
        true,
    );
}

mod headless_row_tests;
#[cfg(unix)]
mod restarted_herdr_sweep_tests;
mod retire_tests;
