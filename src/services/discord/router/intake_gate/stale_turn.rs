use super::*;

crate::router_upper_measure_visibility! { [
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
], , enum StaleActiveTurnProofClassification {
    LiveOrUnclear,
    RelayStalled,
    QueueBlockedOrphan,
    ExplicitBackgroundStatus,
}
}

crate::router_upper_measure_visibility! { [], , struct StaleActiveTurnProof {
    classification: StaleActiveTurnProofClassification,
    snapshot: crate::services::discord::health::WatcherStateSnapshot,
    /// The row the verdict was computed from.
    inflight: crate::services::discord::inflight::InflightTurnState,
    /// Taken before every evidence read.
    observed_before: std::time::Instant,
}
}

#[path = "thread_guard_release.rs"]
#[cfg(not(feature = "test-support"))]
mod thread_guard_release;
#[path = "thread_guard_release.rs"]
#[cfg(feature = "test-support")]
pub mod thread_guard_release;
use thread_guard_release::{ThreadGuardStaleWitness, thread_guard_force_clean_stale_thread};

/// Non-unix builds have no tmux reachability evidence source: every warrant
/// operand is absent, so the warrant abstains and the structural
/// classification alone decides (the pre-warrant behavior of both stale-turn
/// release paths).
#[cfg(not(unix))]
fn stale_turn_axis_b_warrants(provider: &ProviderKind, proof: &StaleActiveTurnProof) -> bool {
    let _ = provider;
    matches!(
        proof.classification,
        StaleActiveTurnProofClassification::RelayStalled
            | StaleActiveTurnProofClassification::QueueBlockedOrphan
    )
}

#[cfg(unix)]
fn stale_turn_axis_b_warrants(provider: &ProviderKind, proof: &StaleActiveTurnProof) -> bool {
    let structural_candidate_apply =
        crate::services::discord::relay_recovery::structural_candidate_apply(matches!(
            proof.classification,
            StaleActiveTurnProofClassification::RelayStalled
                | StaleActiveTurnProofClassification::QueueBlockedOrphan
        ));
    let action =
        crate::services::discord::relay_recovery::RelayRecoveryActionKind::ClearStaleThreadProof;
    let destructive_warrant_bind =
        crate::services::discord::relay_recovery::destructive_warrant_bind(
            structural_candidate_apply,
            action,
            provider,
            Some(&proof.snapshot),
            false,
        );
    destructive_warrant_bind.eligible
}

crate::router_upper_measure_visibility! { [], , fn classify_stale_active_turn_proof(
    inflight: &crate::services::discord::inflight::InflightTurnState,
    snapshot: &crate::services::discord::health::WatcherStateSnapshot,
    now_unix_secs: i64,
) -> StaleActiveTurnProofClassification {
    if !crate::services::discord::inflight::inflight_state_is_stale(
        inflight,
        now_unix_secs,
        crate::services::discord::inflight::INFLIGHT_STALENESS_THRESHOLD_SECS,
    ) {
        return StaleActiveTurnProofClassification::LiveOrUnclear;
    }

    if inflight.long_running_placeholder_active {
        return StaleActiveTurnProofClassification::ExplicitBackgroundStatus;
    }

    if snapshot.desynced {
        return StaleActiveTurnProofClassification::RelayStalled;
    }

    if !snapshot.inflight_state_present {
        return StaleActiveTurnProofClassification::LiveOrUnclear;
    }

    if snapshot.mailbox_active_user_msg_id.is_some()
        && snapshot.mailbox_active_user_msg_id != Some(inflight.user_msg_id)
    {
        return StaleActiveTurnProofClassification::LiveOrUnclear;
    }

    if !snapshot.attached && snapshot.tmux_session_alive != Some(true) {
        return StaleActiveTurnProofClassification::QueueBlockedOrphan;
    }

    StaleActiveTurnProofClassification::LiveOrUnclear
}
}

crate::router_upper_measure_visibility! { [], , fn bind_stale_active_turn_proof(
    inflight: &crate::services::discord::inflight::InflightTurnState,
    snapshot: crate::services::discord::health::WatcherStateSnapshot,
    now_unix_secs: i64,
    observed_before: std::time::Instant,
) -> StaleActiveTurnProof {
    StaleActiveTurnProof {
        classification: classify_stale_active_turn_proof(inflight, &snapshot, now_unix_secs),
        snapshot,
        inflight: inflight.clone(),
        observed_before,
    }
}
}

async fn classify_channel_stale_active_turn_proof(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    now_unix_secs: i64,
) -> Option<StaleActiveTurnProof> {
    let observed_before = std::time::Instant::now();
    let inflight =
        crate::services::discord::inflight::load_inflight_state(provider, channel_id.get())?;
    let registry = crate::services::discord::health::registry_for(shared)?;
    let snapshot = registry
        .snapshot_watcher_state_for_provider(provider, channel_id.get())
        .await?;
    Some(bind_stale_active_turn_proof(
        &inflight,
        snapshot,
        now_unix_secs,
        observed_before,
    ))
}

crate::router_upper_measure_visibility! { [
/// #1446 / #1456 — full force-clean predicate. Requires stale persisted
/// inflight state plus either:
///   1. the watcher-state snapshot for the thread reports `desynced == true`
///      (capture-lag, cross-owner mismatch, or live-tmux orphan with no
///      relay heartbeat — the same conjunction the stall-watchdog uses), or
///   2. the mailbox active-turn proof has no live owner (`attached == false`
///      and no live tmux session), which is the queue-blocked fail-open path.
///
/// Without the snapshot's desync corroboration we would force-clean a
/// healthy long-running turn whose `updated_at` simply has not advanced
/// because no chunk hit the bridge in the last 5 minutes. The no-owner path
/// is intentionally narrower: live tmux sessions and explicit background
/// placeholder status are preserved. Returning `false` when the registry is
/// unreachable is the conservative default — a missing registry happens
/// during startup before the stall-watchdog would also be running, so
/// deferring cleanup costs nothing. A session whose host is not a confirmed
/// legacy tmux one is never force-cleaned either.
/// The verdict is the witness of the one episode the clean may release.
], pub(super), async fn thread_guard_should_force_clean_stale_thread(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    thread_id: serenity::ChannelId,
    now_unix_secs: i64,
) -> Option<ThreadGuardStaleWitness> {
    if !stale_turn_release_admitted(shared, provider, thread_id).await {
        return None;
    }
    let proof =
        classify_channel_stale_active_turn_proof(shared, provider, thread_id, now_unix_secs)
            .await?;
    if !stale_turn_axis_b_warrants(provider, &proof) {
        return None;
    }
    ThreadGuardStaleWitness::bind(shared, thread_id, &proof)
}
}

/// The THREAD-GUARD's stale-thread release: `true` when the witnessed episode was released and
/// intake proceeds, `false` when the bot message queues behind the thread.
pub(super) async fn thread_guard_release_stale_thread(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    thread_id: serenity::ChannelId,
    now_unix_secs: i64,
) -> bool {
    let witness =
        thread_guard_should_force_clean_stale_thread(shared, provider, thread_id, now_unix_secs);
    match witness.await {
        Some(witness) => thread_guard_force_clean_stale_thread(shared, provider, witness).await,
        None => false,
    }
}

/// Whether the turn's session is confirmed legacy, judged before the classification whose
/// inflight load may rewrite the row; on `false`, logged, the intake queues and the guard keeps.
async fn stale_turn_release_admitted(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> bool {
    let refusal = crate::services::discord::admin_host_guard::turn_release_refusal;
    let Some(reason) = refusal(shared, provider, channel_id).await else {
        return true;
    };
    tracing::warn!(channel_id = channel_id.get(), %reason, "stale turn release refused");
    false
}

crate::router_upper_measure_visibility! { [
/// #2044 F7 (P3 — documentation): invariant note.
///
/// This recovery path delegates the `cancelled` flag + `global_active`
/// decrement to `stall_recovery::finalize_orphaned_clear`, which has
/// owned both side-effects since #1446 (see `stall_recovery.rs:65-89`):
///   1. it calls `turn_bridge::cancel_active_token` on the removed
///      token — that helper sets `token.cancelled = true` so any
///      watchdog/voice-barge-in holding an Arc to the same token sees
///      the cancellation;
///   2. it calls `saturating_decrement_global_active`, mirroring what
///      the normal `turn_bridge::mod.rs:3132-3141` and
///      `tmux.rs:2052-2061` cleanup sites do inline.
///
/// Therefore this site MUST NOT also poke `cancelled` / `global_active`
/// — doing so would double-decrement the counter (already saturating
/// in `finalize_orphaned_clear`, but the duplicate is still a smell)
/// and confuse audit logs. If a future change splits
/// `finalize_orphaned_clear` or makes either side-effect conditional,
/// this comment and the comments in the bridge/tmux peer sites must
/// move in lockstep.
], , async fn release_queue_blocked_stale_active_turn(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    now_unix_secs: i64,
) -> bool {
    if !stale_turn_release_admitted(shared, provider, channel_id).await {
        return false;
    }
    let Some(proof) =
        classify_channel_stale_active_turn_proof(shared, provider, channel_id, now_unix_secs).await
    else {
        return false;
    };
    if proof.classification != StaleActiveTurnProofClassification::QueueBlockedOrphan {
        return false;
    }

    if !stale_turn_axis_b_warrants(provider, &proof) {
        return false;
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] 🔓 QUEUE-GUARD: stale active-turn proof for channel {} has no live owner; releasing mailbox and proceeding",
        channel_id
    );
    // #4198: snapshot before the yielding watchdog/finish awaits so the remove
    // below cannot clobber a same-channel follow-up's freshly inserted override.
    let owned_role_override =
        crate::services::discord::turn_finalizer::cleanup::snapshot_role_override(
            shared, channel_id,
        );
    if crate::services::discord::inflight::delete_inflight_state_file_checked(
        provider,
        channel_id.get(),
    ) == crate::services::discord::inflight::InflightDeleteOutcome::ProtectedReceipt
    {
        return false;
    }
    let finish = mailbox_finish_turn(shared, provider, channel_id).await;
    // #2044 F7: `finalize_orphaned_clear` owns both `cancelled.store(true)`
    // and the saturating `global_active` decrement — do not duplicate them here.
    crate::services::discord::stall_recovery::finalize_orphaned_clear(
        shared,
        channel_id,
        finish.removed_token,
        "1456_queue_blocked_stale_proof",
    );
    let thread_parent_kickoffs =
        crate::services::discord::turn_finalizer::cleanup::collect_and_clear_thread_parents(
            shared, channel_id,
        );
    crate::services::discord::turn_finalizer::cleanup::kickoff_thread_parents_after_finalize(
        shared,
        provider,
        thread_parent_kickoffs,
    );
    if !finish.has_pending {
        crate::services::discord::turn_finalizer::cleanup::remove_owned_role_override(
            shared,
            channel_id,
            owned_role_override,
        );
    }
    true
}
}

crate::router_upper_measure_visibility! { [], pub(super), async fn mailbox_has_live_active_turn_or_cleanup_stale_proof(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> bool {
    if !mailbox_has_active_turn(shared, channel_id).await {
        return restarted_row_holds(shared, provider, channel_id).await;
    }
    if release_queue_blocked_stale_active_turn(
        shared,
        provider,
        channel_id,
        chrono::Utc::now().timestamp(),
    )
    .await
    {
        return mailbox_has_active_turn(shared, channel_id).await
            || restarted_row_holds(shared, provider, channel_id).await;
    }
    true
}
}

/// A prior process's Herdr row, or a row on a replaced herdr server, would refuse a start, so
/// intake queues behind it as behind a turn; the queue's hold then asks its owner to end it.
async fn restarted_row_holds(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> bool {
    #[cfg(unix)]
    let held = {
        use crate::services::discord::recovery_engine::{
            herdr_row_end::owner, herdr_server_replaced,
        };
        let current = shared.restart.current_generation;
        if owner::restarted_herdr_hold(provider, channel_id.get(), current).is_some() {
            // Start the server while the input waits for its drain; the hold stays as it is.
            herdr_server_replaced::demand(shared, channel_id.get());
            true
        } else {
            owner::server_replaced_hold(shared, provider, channel_id)
                .await
                .is_some()
        }
    };
    #[cfg(not(unix))]
    let held = {
        let _ = (shared, provider, channel_id);
        false
    };
    held
}

#[cfg(all(test, unix))]
#[path = "stale_turn_host_tests.rs"]
mod host_tests;

#[cfg(test)]
#[path = "stale_turn_witness_tests.rs"]
mod witness_tests;

/// The THREAD-GUARD verdict and clean, and the QUEUE-GUARD, as intake runs them, for tests
/// outside intake.
#[cfg(test)]
pub(in crate::services::discord) mod thread_guard_test_api {
    use super::*;

    pub(in crate::services::discord) use super::thread_guard_release::pause;

    /// What the verdict hands the clean.
    pub(in crate::services::discord) type Witness = ThreadGuardStaleWitness;

    /// Whether the QUEUE-GUARD reads the channel's turn as active, after releasing a stale one.
    pub(in crate::services::discord) async fn queue_guard_active(
        shared: &std::sync::Arc<SharedData>,
        provider: &ProviderKind,
        channel: serenity::ChannelId,
    ) -> bool {
        mailbox_has_live_active_turn_or_cleanup_stale_proof(shared, provider, channel).await
    }

    pub(in crate::services::discord) async fn witness(
        shared: &std::sync::Arc<SharedData>,
        provider: &ProviderKind,
        thread: serenity::ChannelId,
    ) -> Option<Witness> {
        let now = chrono::Utc::now().timestamp();
        thread_guard_should_force_clean_stale_thread(shared, provider, thread, now).await
    }

    /// Whether the clean released the thread's turn.
    pub(in crate::services::discord) async fn clean(
        shared: &std::sync::Arc<SharedData>,
        provider: &ProviderKind,
        parent: serenity::ChannelId,
        thread: serenity::ChannelId,
        witness: Witness,
    ) -> bool {
        let _ = (parent, thread);
        thread_guard_force_clean_stale_thread(shared, provider, witness).await
    }
}

/// #1446 Layer 2 — these cases read inflight files via the runtime root
/// override, so we keep the always-on slice that needs no `SharedData`
/// construction. The `thread_guard_force_clean_stale_thread` integration
/// test that drives mailbox cancel / dispatch_thread_parents removal is
/// still not in the default suite because it depends on `TestHealthHarness`.
#[cfg(test)]
mod thread_guard_stale_pure_tests {
    use super::*;
    use chrono::TimeZone;
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use std::sync::{Arc, atomic::Ordering};

    use crate::services::provider::CancelToken;

    /// Anchor `now` and produce a stale `updated_at` literal using the
    /// production `now_string` encoding.
    fn local_at_offset(now_unix: i64, offset_secs: i64) -> String {
        chrono::Local
            .timestamp_opt(now_unix + offset_secs, 0)
            .single()
            .expect("valid local time")
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    fn seed_inflight_with_updated_at(provider: &ProviderKind, channel_id: u64, updated_at: &str) {
        seed_inflight_with_nonce(provider, channel_id, updated_at, None);
    }

    fn seed_inflight_with_nonce(
        provider: &ProviderKind,
        channel_id: u64,
        updated_at: &str,
        turn_nonce: Option<String>,
    ) {
        let mut state = crate::services::discord::inflight::InflightTurnState::new(
            provider.clone(),
            channel_id,
            Some("test-thread-guard".to_string()),
            42,
            8_001,
            8_002,
            "test-input".to_string(),
            Some("test-session".to_string()),
            Some("test-tmux".to_string()),
            None,
            None,
            0,
        );
        state.updated_at = updated_at.to_string();
        state.started_at = updated_at.to_string();
        state.turn_nonce = turn_nonce;
        let root = crate::services::discord::inflight::inflight_runtime_root()
            .expect("inflight runtime root must be available under test override");
        let provider_dir = root.join(provider.as_str());
        std::fs::create_dir_all(&provider_dir).expect("create provider dir");
        let path = provider_dir.join(format!("{channel_id}.json"));
        let json = serde_json::to_string_pretty(&state).expect("serialize seeded inflight");
        std::fs::write(&path, json).expect("write seeded inflight");
    }

    pub(super) fn inflight_with_updated_at(
        provider: &ProviderKind,
        channel_id: u64,
        updated_at: &str,
    ) -> crate::services::discord::inflight::InflightTurnState {
        let mut state = crate::services::discord::inflight::InflightTurnState::new(
            provider.clone(),
            channel_id,
            Some("test-thread-guard".to_string()),
            42,
            8_001,
            8_002,
            "test-input".to_string(),
            Some("test-session".to_string()),
            Some("stale-proof-tmux".to_string()),
            None,
            None,
            0,
        );
        state.updated_at = updated_at.to_string();
        state.started_at = updated_at.to_string();
        state
    }

    pub(super) fn watcher_snapshot(
        provider: &ProviderKind,
        channel_id: u64,
        user_msg_id: u64,
        attached: bool,
        tmux_session_alive: Option<bool>,
        desynced: bool,
    ) -> crate::services::discord::health::WatcherStateSnapshot {
        let relay_health = crate::services::discord::relay_health::RelayHealthSnapshot {
            provider: provider.as_str().to_string(),
            channel_id,
            active_turn: crate::services::discord::relay_health::RelayActiveTurn::Foreground,
            tmux_session: Some("stale-proof-tmux".to_string()),
            tmux_alive: tmux_session_alive,
            watcher_attached: attached,
            watcher_attached_stale: false,
            watcher_owner_channel_id: attached.then_some(channel_id),
            watcher_owns_live_relay: false,
            bridge_inflight_present: true,
            bridge_current_msg_id: Some(8_002),
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(user_msg_id),
            mailbox_turn_started_at_ms: None,
            mailbox_turn_age_secs: None,
            queue_depth: 0,
            pending_discord_callback_msg_id: Some(8_002),
            pending_thread_proof: false,
            parent_channel_id: None,
            thread_channel_id: None,
            last_relay_ts_ms: None,
            last_relay_age_secs: None,
            last_outbound_activity_ms: None,
            last_capture_offset: None,
            last_relay_offset: 0,
            unread_bytes: None,
            desynced,
            stale_thread_proof: false,
            unpaired_active_token_reconfirmed: false,
        };
        let relay_stall_state =
            crate::services::discord::relay_health::RelayStallClassifier::classify(&relay_health);
        crate::services::discord::health::WatcherStateSnapshot {
            tail_observation: Default::default(),
            provider: provider.as_str().to_string(),
            attached,
            tmux_session: Some("stale-proof-tmux".to_string()),
            watcher_owner_channel_id: attached.then_some(channel_id),
            last_relay_offset: 0,
            durable_frontier:
                crate::services::discord::relay_health::DurableFrontierObservation::RowAbsent,
            inflight_state_present: true,
            last_relay_ts_ms: 0,
            last_capture_offset: None,
            capture_coordinate:
                crate::services::discord::health::liveness_authority::CaptureCoordinateObservation {
                    offset: None,
                    path_hash: 0,
                    file_id: None,
                    status: crate::services::discord::health::liveness_authority::CoordinateStatus::Missing,
                },
            unread_bytes: None,
            desynced,
            reconnect_count: 0,
            inflight_started_at: None,
            inflight_updated_at: None,
            inflight_user_msg_id: Some(user_msg_id),
            inflight_current_msg_id: Some(8_002),
            tmux_session_alive,
            has_pending_queue: false,
            mailbox_active_user_msg_id: Some(user_msg_id),
            mailbox_active_turn_nonce: None,
            bound_output_path: None,
            bound_session_id: None,
            transcript_binding_stall: "none",
            inflight_terminal_delivery_committed: false,
            inflight_identity: None,
            inflight_finalizer_turn_id: None,
            inflight_output_path: Some("/tmp/stale-proof-tmux.jsonl".to_string()),
            #[cfg(unix)]
            reachability_observation: None,
            relay_stall_state,
            relay_health,
        }
    }

    /// Scoped env-var override for `AGENTDESK_ROOT_DIR`. Restores the
    /// previous value (or removes the var) on drop. Used so the always-on
    /// test does not leak state into adjacent test runs that may also rely
    /// on the runtime root.
    ///
    /// #2444 follow-up: acquires `shared_test_env_lock()` so this writer
    /// serializes with every other AGENTDESK_ROOT_DIR mutator in the test
    /// binary (claude_tui::hook_relay, credential, integration tests etc),
    /// closing the cross-module env race that survived the wave-D fix.
    struct EnvRootGuard {
        previous: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }
    impl EnvRootGuard {
        fn set(path: &std::path::Path) -> Self {
            let lock = crate::config::shared_test_env_lock()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
            unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", path) };
            Self {
                previous,
                _lock: lock,
            }
        }
    }
    impl Drop for EnvRootGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
            }
        }
    }

    /// #1456: a stale active-turn proof with no attached watcher and no live
    /// tmux owner must be classified as queue-blocked orphan state. The intake
    /// gate uses this to release the mailbox before the new user message takes
    /// the normal streaming path instead of being queued forever.
    #[test]
    fn stale_active_turn_proof_classifies_no_owner_as_queue_blocked_orphan() {
        let temp = tempfile::tempdir().expect("create temp runtime root");
        let _guard = EnvRootGuard::set(temp.path());

        let provider = ProviderKind::Codex;
        let channel_id = 900_000_000_000_910u64;
        let now_unix = chrono::Utc::now().timestamp();
        let stale_at = local_at_offset(
            now_unix,
            -(crate::services::discord::inflight::INFLIGHT_STALENESS_THRESHOLD_SECS as i64) - 5,
        );
        let inflight = inflight_with_updated_at(&provider, channel_id, &stale_at);
        let mut snapshot = watcher_snapshot(
            &provider,
            channel_id,
            inflight.user_msg_id,
            false,
            Some(false),
            false,
        );
        #[cfg(unix)]
        let observation = (
            crate::services::discord::health::reachability::verdict::ReachabilityVerdict::Reachable,
            54_641,
        );
        #[cfg(unix)]
        {
            snapshot.reachability_observation = Some(observation.clone());
        }
        let observed_before = std::time::Instant::now();
        let proof =
            super::bind_stale_active_turn_proof(&inflight, snapshot, now_unix, observed_before);

        assert_eq!(
            proof.classification,
            super::StaleActiveTurnProofClassification::QueueBlockedOrphan
        );
        #[cfg(unix)]
        assert_eq!(
            proof.snapshot.reachability_observation,
            Some(observation),
            "the proof must retain the exact snapshot that authorized cleanup"
        );
    }

    #[tokio::test]
    async fn queue_blocked_stale_active_turn_release_publishes_completion_event() {
        let temp = tempfile::tempdir().expect("create temp runtime root");
        let _guard = EnvRootGuard::set(temp.path());

        let provider = ProviderKind::Codex;
        let channel_id = ChannelId::new(900_000_000_000_912);
        let user_msg_id = MessageId::new(8_001);
        let now_unix = chrono::Utc::now().timestamp();
        let stale_at = local_at_offset(
            now_unix,
            -(crate::services::discord::inflight::INFLIGHT_STALENESS_THRESHOLD_SECS as i64) - 5,
        );
        let cancel_token = Arc::new(CancelToken::new());
        seed_inflight_with_nonce(
            &provider,
            channel_id.get(),
            &stale_at,
            cancel_token.turn_nonce().map(str::to_string),
        );

        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .expect("fresh shared data should be uniquely owned before registry install")
            .health_registry = (&registry).into();
        registry
            .register(provider.as_str().to_string(), shared.clone())
            .await;
        assert!(
            crate::services::discord::mailbox_try_start_turn(
                &shared,
                channel_id,
                cancel_token,
                UserId::new(7),
                user_msg_id,
            )
            .await,
            "seed stale active mailbox owner"
        );
        shared.restart.global_active.store(1, Ordering::Relaxed);

        let mut rx =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                shared.as_ref(),
            );
        assert!(
            super::release_queue_blocked_stale_active_turn(
                &shared, &provider, channel_id, now_unix,
            )
            .await,
            "queue-blocked stale active proof should release the mailbox"
        );

        let event = rx
            .try_recv()
            .expect("stale active-turn release must publish a completion event");
        assert_eq!(event.channel_id, channel_id);
        assert_eq!(
            shared.restart.deferred_hook_backlog.load(Ordering::Relaxed),
            0,
            "release primitive publishes only; the listener owns immediate drain/backstop policy"
        );
    }

    /// #1456: explicit background placeholders are a visible status surface,
    /// not disposable stale proof. Even if their inflight timestamp is old,
    /// the fail-open classifier must preserve them instead of taking the
    /// cleanup path that would cancel the owning session.
    #[test]
    fn stale_active_turn_proof_preserves_explicit_background_status() {
        let temp = tempfile::tempdir().expect("create temp runtime root");
        let _guard = EnvRootGuard::set(temp.path());

        let provider = ProviderKind::Codex;
        let channel_id = 900_000_000_000_911u64;
        let now_unix = chrono::Utc::now().timestamp();
        let stale_at = local_at_offset(
            now_unix,
            -(crate::services::discord::inflight::INFLIGHT_STALENESS_THRESHOLD_SECS as i64) - 5,
        );
        let mut inflight = inflight_with_updated_at(&provider, channel_id, &stale_at);
        inflight.long_running_placeholder_active = true;
        let snapshot = watcher_snapshot(
            &provider,
            channel_id,
            inflight.user_msg_id,
            false,
            Some(false),
            false,
        );

        assert_eq!(
            super::classify_stale_active_turn_proof(&inflight, &snapshot, now_unix),
            super::StaleActiveTurnProofClassification::ExplicitBackgroundStatus
        );
    }
}
