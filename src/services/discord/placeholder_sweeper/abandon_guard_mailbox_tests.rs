use poise::serenity_prelude as serenity;

use crate::services::discord::inflight::{InflightTurnState, RelayOwnerKind};
use crate::services::discord::placeholder_sweeper::abandon_guard::{
    AbandonedCleanupEvidence, AbandonedTmuxCleanupDecision, finalize_abandoned_mailbox,
    finalize_owner_dead_cleanup_if_same_turn,
};
use crate::services::discord::turn_completion_events::subscribe_turn_completion_events;
use crate::services::discord::turn_finalizer::{CompletionAdmissionPlan, TurnKey};
use crate::services::provider::{CancelToken, ProviderKind};

fn sweep_state() -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Claude,
        4242,
        None,
        7,
        9101,
        9102,
        "prompt".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-claude-adk".to_string()),
        Some("/tmp/recovery.jsonl".to_string()),
        None,
        0,
    )
}

#[tokio::test(flavor = "current_thread")]
async fn destructive_finalize_records_only_mailbox_edge_for_strict_plan_4888_pg() {
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
    use crate::services::session_host::test_support::InjectedLivenessGuard;
    use crate::services::session_host::{HostLiveness, HostSessionRef};
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = tempfile::tempdir().expect("runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let state = sweep_state();
    // A found legacy row whose pane tmux confirms dead: the owner-death cleanup is admitted.
    let name = state.tmux_session_name.clone().expect("tmux name");
    let key = channel_key(&shared, &name);
    seed(&pool, &key, &name, state.channel_id, Stored::Legacy).await;
    let dead = HostLiveness::DeadOrAbsent;
    let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), dead);
    let channel_id = serenity::ChannelId::new(state.channel_id);
    let turn_id = state.effective_finalizer_turn_id();
    let key = TurnKey::new(channel_id, turn_id, shared.restart.current_generation)
        .with_episode_nonce(state.turn_nonce.as_deref());
    shared
        .turn_finalizer
        .register_start_with_completion_admission(
            key,
            provider.clone(),
            RelayOwnerKind::Watcher,
            CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
            &shared,
        );
    let token = std::sync::Arc::new(CancelToken::from_persisted_turn_nonce(
        state.turn_nonce.clone(),
    ));
    shared
        .mailbox(channel_id)
        .restore_active_turn(
            token,
            serenity::UserId::new(state.request_owner_user_id),
            serenity::MessageId::new(state.user_msg_id),
        )
        .await;
    let mut events = subscribe_turn_completion_events(&shared);
    let sweep_started_before = std::time::Instant::now();

    let outcome = finalize_abandoned_mailbox(
        &shared,
        &provider,
        &state,
        sweep_started_before,
        AbandonedCleanupEvidence::OwnerDeath,
    )
    .await;
    assert_eq!(outcome.decision, AbandonedTmuxCleanupDecision::Kill);
    let _ = shared
        .turn_finalizer
        .has_live_watcher_pending(channel_id, shared.restart.current_generation)
        .await;

    assert!(
        events.try_recv().is_err(),
        "the sweeper owns mailbox release, not strict projection or retry disposition"
    );
    shared
        .turn_finalizer
        .note_terminal_projection_settled(key, true, shared.clone());
    shared
        .turn_finalizer
        .note_terminal_disposition_settled(key, true, shared.clone());
    let _ = shared
        .turn_finalizer
        .has_live_watcher_pending(channel_id, shared.restart.current_generation)
        .await;
    let eligible = events
        .try_recv()
        .expect("explicit strict producer edges must release admission");
    assert!(eligible.queue_is_eligible());
    assert_eq!(eligible.turn_id, Some(turn_id));
    assert!(events.try_recv().is_err(), "admission must publish once");
    pool.close().await;
    db.drop().await;
}

// The owner-death cleanup reads the stored rows before it finishes the mailbox or deletes
// the row: only a found legacy row, or no row with no other-host trace, loses its turn.
#[tokio::test]
async fn owner_death_cleanup_runs_only_after_the_host_guard_admits_a_dead_pane_pg() {
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{
        Stored, busy_turn, channel_key, seed, turn_kept,
    };
    use crate::services::session_host::test_support::InjectedLivenessGuard;
    use crate::services::session_host::{HostLiveness, HostSessionRef};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let probe_error = (Stored::Legacy, HostLiveness::ProbeError);
    let cases = Stored::ALL
        .into_iter()
        .map(|stored| (stored, HostLiveness::DeadOrAbsent))
        .chain([probe_error]);
    for (n, (stored, pane)) in cases.enumerate() {
        let channel = serenity::ChannelId::new(1_479_671_301_387_090_000 + n as u64);
        let name = provider.build_tmux_session_name(&format!("p4b1-abandon-{n}"));
        seed(
            &pool,
            &channel_key(&shared, &name),
            &name,
            channel.get(),
            stored,
        )
        .await;
        let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), pane);
        let token = busy_turn(&shared, channel, &name).await;
        let state =
            crate::services::discord::inflight::load_inflight_state(&provider, channel.get())
                .expect("seeded row");

        let before = std::time::Instant::now();
        let deleted =
            finalize_owner_dead_cleanup_if_same_turn(&shared, &provider, &state, 0, before, false)
                .await;
        let admitted = pane == HostLiveness::DeadOrAbsent
            && matches!(stored, Stored::Legacy | Stored::Missing);
        let label = format!("{stored:?} {pane:?}");
        assert_eq!(deleted, admitted, "{label}");
        assert_eq!(
            turn_kept(&shared, channel, &token).await,
            !admitted,
            "{label}"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn s3act_b3b_placeholder_stops_before_mailbox_finish_pg() {
    #[cfg(unix)]
    crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE.set(false);
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{busy_turn, turn_kept};
    use std::sync::atomic::Ordering;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    for protected in [true, false] {
        let channel = serenity::ChannelId::new(1_479_671_301_387_270_000 + u64::from(protected));
        let name = provider.build_tmux_session_name("b3b2-placeholder");
        let token = busy_turn(&shared, channel, &name).await;
        shared.restart.global_active.store(1, Ordering::Relaxed);
        let path = crate::services::discord::inflight::inflight_state_path(
            &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
            &provider,
            channel.get(),
        );
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        raw["turn_nonce"] = serde_json::to_value(token.turn_nonce()).unwrap();
        if protected {
            raw["herdr_before_start_stop"] = serde_json::Value::Null;
        }
        let before = serde_json::to_vec_pretty(&raw).unwrap();
        std::fs::write(&path, &before).unwrap();
        let state = serde_json::from_value(raw).unwrap();
        let mut rx = subscribe_turn_completion_events(shared.as_ref());
        let result = finalize_abandoned_mailbox(
            &shared,
            &provider,
            &state,
            std::time::Instant::now(),
            AbandonedCleanupEvidence::TerminalDelivered,
        )
        .await;
        assert_eq!(result.state_delete_authorized, !protected);
        if protected {
            assert!(turn_kept(&shared, channel, &token).await);
            assert_eq!(std::fs::read(path).unwrap(), before);
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
            assert!(rx.try_recv().is_err());
        } else {
            assert!(!turn_kept(&shared, channel, &token).await);
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        }
    }
    pool.close().await;
}
